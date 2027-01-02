use crate::{Options, auth, companion, network, public_v6, serve, stream, video};
#[cfg(all(windows, feature = "native-nvenc"))]
use crate::{gamepad, vdd};
use anyhow::Result;
use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::{
    net::UdpSocket,
    sync::{Semaphore, oneshot},
};
use tracing::{info, warn};
pub(crate) const JS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/viewer.js"));
pub(crate) const WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/viewer_bg.wasm"));

pub(crate) struct Session {
    pub(crate) owner: String,
    pub(crate) id: String,
    pub(crate) stop: oneshot::Sender<()>,
    pub(crate) companion: Option<oneshot::Sender<()>>,
    pub(crate) stats: Arc<video::Stats>,
}
pub(crate) struct Host {
    pub(crate) auth: Option<auth::Auth>,
    pub(crate) admin_password: bool,
    #[cfg(all(windows, feature = "native-nvenc"))]
    pub(crate) pad: Option<gamepad::xbox::Bus>,
    pub(crate) origin: String,
    pub(crate) bearer: String,
    pub(crate) media_ip: IpAddr,
    pub(crate) slot: Arc<Semaphore>,
    pub(crate) active: Mutex<Option<Session>>,
    pub(crate) source: video::Source,
    pub(crate) options: Options,
}

pub(super) fn router(host: Arc<Host>) -> Router {
    let named = host.auth.is_some();
    let options = host.options;
    Router::new()
        .route("/",get(move || async move {
            let base = include_str!("../public/index.html");
let page=base;
            if named {
                let flags=if options.mode.desktop() {" data-vdd data-paired-probe data-desktop"}else{""};
                Html(page.replacen("id=\"app\"", &format!("id=\"app\" data-passkey{flags}"),1)).into_response()
            } else if options.mode.desktop() {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd data-paired-probe data-desktop",1)).into_response()
            } else if options.mode.paired_probe() {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd data-paired-probe",1)).into_response()
            } else if options.mode.native() {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd data-local-display",1)).into_response()
} else if options.mode.display_fixture() {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd",1)).into_response()
            } else { Html(base).into_response() }
        }))
        .route("/app.css",get(async || ([(header::CONTENT_TYPE,"text/css")],include_str!("../public/app.css"))))
        .route("/sunrise.svg",get(async || ([(header::CONTENT_TYPE,"image/svg+xml")],include_str!("../public/sunrise.svg"))))
        .route("/favicon.ico",get(async || ([(header::CONTENT_TYPE,"image/x-icon")],include_bytes!("../public/favicon.ico").as_slice())))
        .route("/favicon.svg",get(async || ([(header::CONTENT_TYPE,"image/svg+xml")],include_str!("../public/favicon.svg"))))
        .route("/connect.webp",get(async || ([(header::CONTENT_TYPE,"image/webp")],include_bytes!("../public/connect.webp").as_slice())))
        .route("/boot.js",get(async || ([(header::CONTENT_TYPE,"text/javascript")],
            "import init from '/viewer.js'; init().catch(()=>{document.getElementById('hint').textContent='加载失败，请刷新页面。'});")))
        .route("/viewer.js",get(async || ([(header::CONTENT_TYPE,"text/javascript")],JS)))
        .route("/viewer_bg.wasm",get(async || ([(header::CONTENT_TYPE,"application/wasm")],WASM)))
        .route("/offer",post(offer))
        .route("/auth",post(auth::handle))
        .route("/stop",post(stop))
        .route("/media-idle",post(media_idle))
        .route("/companion",get(companion::upgrade))
        .layer(DefaultBodyLimit::max(64*1024))
        .layer(axum::middleware::map_response(async |mut r:Response| {
            let h=r.headers_mut();
            h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            h.insert(header::REFERRER_POLICY,"no-referrer".parse().unwrap());
            h.insert(header::X_CONTENT_TYPE_OPTIONS,"nosniff".parse().unwrap());
            h.insert(header::CONTENT_SECURITY_POLICY,"default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'; form-action 'none'".parse().unwrap());
            h.insert("permissions-policy","camera=(), microphone=(), geolocation=()".parse().unwrap());
            r
        }))
        .with_state(host)
}
pub(crate) fn bearer(h: &HeaderMap) -> &str {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}
pub(crate) fn authorized(host: &Host, h: &HeaderMap) -> Result<(), StatusCode> {
    if h.get(header::ORIGIN).map(|x| x.as_bytes()) != Some(host.origin.as_bytes()) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !host.permits(bearer(h)) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

// A port can be reserved on Windows even with no visible UDP listener.
// Let the OS pick a free port on exactly the same interface. SDP carries local_addr().
pub(crate) async fn media_socket(
    ip: impl Into<IpAddr>,
    preferred: u16,
) -> std::io::Result<UdpSocket> {
    let ip = ip.into();
    match UdpSocket::bind(SocketAddr::new(ip, preferred)).await {
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            let socket = UdpSocket::bind(SocketAddr::new(ip, 0)).await?;
            info!(
                preferred,
                selected = socket.local_addr()?.port(),
                "UDP port busy, using OS-assigned port"
            );
            Ok(socket)
        }
        other => other,
    }
}

async fn offer(
    State(host): State<Arc<Host>>,
    peer: Option<axum::Extension<public_v6::Peer>>,
    h: HeaderMap,
    sdp: String,
) -> Result<Response, StatusCode> {
    let guard = host.reserve(&h)?;
    let stream = host.stream(&h)?;
    #[cfg(all(windows, feature = "native-nvenc"))]
    if host.options.mode.desktop()
        && !stream.detail()
        && stream.codec != sunrise_types::VideoCodec::H264
        && !crate::vdd::split::direct_codecs()
    {
        // Let the browser retry H.264 before starting ICE or touching
        // the display on a host with a legacy driver.
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let port = if host.options.mode.benchmark() {
        0
    } else {
        serve::NORMAL.udp
    };
    let pinned = if host.options.mode.public_ip().is_some() {
        Some(peer.ok_or(StatusCode::FORBIDDEN)?.0.0)
    } else {
        None
    };
    let socket = if pinned.is_some() || host.options.mode == crate::Mode::TailnetDesktop {
        // Same port, distinct local addresses. Only public IPv6 uses peer pinning.
        UdpSocket::bind(SocketAddr::new(host.media_ip, public_v6::PORT)).await
    } else {
        media_socket(host.media_ip, port).await
    }
    .map_err(|e| {
        warn!("cannot bind media socket: {e}");
        StatusCode::SERVICE_UNAVAILABLE
    })?;
    let (rtc, answer) = stream::accept(
        socket
            .local_addr()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        &sdp,
        host.options.rtc_immediate && stream.stats.game,
        host.options.mode.paired_probe() && stream.stats.game,
        stream.stats.network.is_some(),
        stream.codec,
    )
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    // Bind the clock check to this lease before the companion can attach.
    // A host clock correction says nothing about an off-machine browser.
    stream.stats.local_viewer.store(
        host.media_ip.is_loopback() || pinned == Some(host.media_ip),
        std::sync::atomic::Ordering::Relaxed,
    );
    let codec = stream.codec.name();
    let id = host.start(
        bearer(&h),
        guard,
        stream.stats.clone(),
        stream::run(rtc, socket, stream, pinned),
    )?;
    Ok((
        [
            (header::CONTENT_TYPE.as_str(), "application/sdp"),
            ("x-sunrise-session", id.as_str()),
            ("x-sunrise-source", host.source_label()),
            ("x-sunrise-codec", codec),
        ],
        answer,
    )
        .into_response())
}

impl Host {
    pub(crate) fn permits(&self, token: &str) -> bool {
        match &self.auth {
            Some(a) => a.authorized(token),
            None => token == self.bearer,
        }
    }
    pub(crate) fn expire_revoked(&self) {
        let Some(auth) = &self.auth else { return };
        auth.refresh();
        if let Ok(mut active) = self.active.lock() {
            // Dropping both senders wakes the companion and video tasks.
            active.take_if(|s| !auth.authorized(&s.owner));
        }
    }
    pub(crate) fn source_label(&self) -> &'static str {
        if self.options.mode.public_ip().is_some() {
            "native-vdd"
        } else {
            self.source.label()
        }
    }

    pub(crate) fn route(&self, stats: &video::Stats) -> &'static str {
        if self.options.mode.public_ip().is_some() {
            "ipv6"
        } else {
            stats.route.label(self.options.mode.remote())
        }
    }

    pub(crate) fn stream(&self, headers: &HeaderMap) -> Result<video::Stream, StatusCode> {
        for name in [
            "x-sunrise-codec",
            "x-sunrise-display",
            "x-sunrise-hz",
            "x-sunrise-resolution",
            "x-sunrise-quality",
        ] {
            if headers.get_all(name).iter().count() > 1 {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        let quality = video::Quality::negotiate(
            headers
                .get("x-sunrise-quality")
                .map_or(b"host".as_slice(), |h| h.as_bytes()),
            headers.get("x-sunrise-resolution").map(|h| h.as_bytes()),
            headers.get("x-sunrise-hz").map(|h| h.as_bytes()),
            self.options.mode.desktop(),
        )
        .ok_or(StatusCode::BAD_REQUEST)?;
        #[cfg(all(windows, not(feature = "native-nvenc")))]
        if quality.game() && !self.source.is_file() {
            return Err(StatusCode::NOT_IMPLEMENTED);
        }
        if (self.options.mode.benchmark()
            || self.options.mode.native()
            || self.options.mode.desktop())
            && !quality.game()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let desktop = network::Settings::from_headers(headers, self.options.mode.desktop())
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        // Only dedicated desktops negotiate codecs. The selected format
        // survives a change of capture API for the same pinned target.
        use sunrise_types::VideoCodec;
        let codec = match headers.get("x-sunrise-codec").map(|h| h.as_bytes()) {
            None | Some(b"h264") => VideoCodec::H264,
            Some(b"av1") if self.options.mode.desktop() => VideoCodec::Av1,
            Some(b"hevc") if self.options.mode.desktop() => VideoCodec::Hevc,
            _ => return Err(StatusCode::BAD_REQUEST),
        };
        let mut stream = video::Stream::configured(self.source, quality, desktop, codec);
        stream.follow_display = match headers.get("x-sunrise-display").map(|h| h.as_bytes()) {
            None => false,
            Some(b"follow") if self.options.mode.desktop() => true,
            _ => return Err(StatusCode::BAD_REQUEST),
        };
        Ok(stream)
    }

    pub(crate) fn reserve(
        &self,
        h: &HeaderMap,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, StatusCode> {
        authorized(self, h)?;
        if self.source.disconnected() {
            warn!("cannot capture from a disconnected Windows session");
            return Err(StatusCode::LOCKED);
        }
        if let Err(e) = self.source.verify_display() {
            warn!("display unavailable: {e:#}");
            return Err(StatusCode::FAILED_DEPENDENCY);
        }
        self.slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::CONFLICT)
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        owner: &str,
        guard: tokio::sync::OwnedSemaphorePermit,
        stats: Arc<video::Stats>,
        task: impl Future<Output = Result<()>> + Send + 'static,
    ) -> Result<String, StatusCode> {
        let dedicated = stats.game;
        let id = hex::encode(rand::random::<[u8; 16]>());
        let (tx, rx) = oneshot::channel();
        let mut active = self.active.lock().unwrap();
        if !self.permits(owner) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        *active = Some(Session {
            owner: owner.to_owned(),
            id: id.clone(),
            stop: tx,
            stats: stats.clone(),
            companion: None,
        });
        drop(active);
        let host = self.clone();
        let session = async move {
            let _guard = guard;
            tokio::select! {_=rx=>info!("viewer stopped"), res=task=>if let Err(e)=res{warn!("stream ended: {e:#}");}}
            host.active.lock().unwrap().take();
        };
        if dedicated {
            // Poll the stop signal, RTC and timers together. The socket and
            // slot still drop on the same cancellation path as before.
            let runtime = tokio::runtime::Handle::current();
            std::thread::Builder::new()
                .name("sunrise-rtc".into())
                .spawn(move || {
                    #[cfg(all(windows, feature = "native-nvenc"))]
                    let _schedule = vdd::schedule_media_thread();
                    runtime.block_on(session);
                })
                .map_err(|e| {
                    warn!("cannot start RTC thread: {e}");
                    self.active.lock().unwrap().take_if(|s| s.id == id);
                    StatusCode::SERVICE_UNAVAILABLE
                })?;
        } else {
            tokio::spawn(session);
        }
        Ok(id)
    }
}

// Read-only. The active record can disappear before the dedicated
// transport thread has released the socket and single-viewer permit.
pub(crate) async fn media_idle(
    State(host): State<Arc<Host>>,
    h: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    authorized(&host, &h)?;
    Ok(
        if host.active.lock().unwrap().is_none() && host.slot.available_permits() == 1 {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::OK
        },
    )
}

pub(crate) async fn stop(
    State(host): State<Arc<Host>>,
    h: HeaderMap,
    id: String,
) -> Result<StatusCode, StatusCode> {
    authorized(&host, &h)?;
    let session = host
        .active
        .lock()
        .unwrap()
        .take_if(|s| s.id == id && s.owner == bearer(&h));
    if let Some(session) = session {
        // A media handoff releases the old capture, but keeps its display warm.
        if h.get("x-sunrise-reconnect").is_none_or(|v| v != "1") {
            session
                .stats
                .finish
                .store(true, std::sync::atomic::Ordering::Release);
        }
        // Revoke input before waiting for the previous video socket to close.
        drop(session.companion);
        let _ = session.stop.send(());
        // Do not acknowledge a transport switch until the old UDP socket is gone.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), host.slot.acquire()).await;
    }
    Ok(StatusCode::NO_CONTENT)
}
