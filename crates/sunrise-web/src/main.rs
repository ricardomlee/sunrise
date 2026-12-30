//! Opt-in, read-only browser host. No GameStream listener or SendInput.
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/capture.rs"]
mod capture;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/encoder.rs"]
mod encoder;
mod frames;
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/media.rs"]
mod media;
mod serve;
mod stream;
mod video;

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use std::{
    env,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Mutex},
};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::{Semaphore, oneshot},
};
use tracing::{info, warn};

const JS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/viewer.js"));
const WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/viewer_bg.wasm"));
const LOCAL: &str = "127.0.0.1:18091";
const UDP_PORT: u16 = 48124;

struct Session {
    id: String,
    stop: oneshot::Sender<()>,
}
struct Host {
    origin: String,
    bearer: String,
    media_ip: Ipv4Addr,
    slot: Arc<Semaphore>,
    active: Mutex<Option<Session>>,
    source: video::Source,
}

fn tailnet(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn validate_endpoint(origin: &str, ip: Ipv4Addr) -> Result<()> {
    if ip.is_loopback() {
        ensure!(
            origin == format!("http://{LOCAL}"),
            "local mode requires the local origin"
        );
    } else {
        ensure!(tailnet(ip), "expected a Tailscale IPv4 address");
        let uri = origin.parse::<axum::http::Uri>()?;
        ensure!(
            uri.scheme_str() == Some("https")
                && uri.host().is_some_and(|h| h.ends_with(".ts.net"))
                && !origin.contains('@')
                && origin == format!("https://{}", uri.authority().context("missing authority")?),
            "use the exact Tailscale HTTPS origin, without a trailing slash"
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sunrise_web=info".into()),
        )
        .init();
    ensure!(
        !JS.is_empty() && WASM.starts_with(b"\0asm"),
        "viewer not embedded. Build using scripts/build-web.ps1"
    );
    let args = env::args().skip(1).collect::<Vec<_>>();
    let remote = match args.as_slice() {
        [] => false,
        [flag] if flag == "--tailscale" => true,
        _ => anyhow::bail!("usage: sunrise-web [--tailscale]"),
    };
    let source = video::Source::configured()?;
    let listener = TcpListener::bind(LOCAL)
        .await
        .context("local web port 18091 unavailable")?;
    let endpoint = serve::Endpoint::new(remote)?;
    let origin = endpoint.origin.clone();
    let media_ip = endpoint.ip;
    validate_endpoint(&origin, media_ip)?;
    let secret = hex::encode(rand::random::<[u8; 24]>());
    let host = Arc::new(Host {
        origin: origin.clone(),
        media_ip,
        bearer: format!("Bearer {secret}"),
        slot: Arc::new(Semaphore::new(1)),
        active: Mutex::new(None),
        source,
    });
    str0m::crypto::from_feature_flags().install_process_default();
    let app = Router::new()
        .route("/",get(async || Html(include_str!("../public/index.html"))))
        .route("/app.css",get(async || ([(header::CONTENT_TYPE,"text/css")],include_str!("../public/app.css"))))
        .route("/boot.js",get(async || ([(header::CONTENT_TYPE,"text/javascript")],
            "import init from '/viewer.js'; init().catch(()=>{document.getElementById('hint').textContent='加载失败，请刷新页面。'});")))
        .route("/viewer.js",get(async || ([(header::CONTENT_TYPE,"text/javascript")],JS)))
        .route("/viewer_bg.wasm",get(async || ([(header::CONTENT_TYPE,"application/wasm")],WASM)))
        .route("/offer",post(offer))
        .route("/stop",post(stop))
        .route("/frames",post(http_frames))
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
        .with_state(host);
    // Private console only. Do not put this link in tracing or access logs.
    println!(
        "Sunrise Web   |   Read only   |   {source:?}   |   Ctrl+C to close\nPrivate link (valid until exit)\n{origin}/#{secret}"
    );
    // A streaming HTTP response can stay open forever. Ctrl+C must revoke it too.
    tokio::select! {
        r=axum::serve(listener,app)=>r?,
        r=endpoint.wait()=>r?,
    }
    Ok(())
}

fn authorized(host: &Host, h: &HeaderMap) -> Result<(), StatusCode> {
    if h.get(header::ORIGIN).map(|x| x.as_bytes()) != Some(host.origin.as_bytes()) {
        return Err(StatusCode::FORBIDDEN);
    }
    if h.get(header::AUTHORIZATION).map(|x| x.as_bytes()) != Some(host.bearer.as_bytes()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

// A port can be reserved on Windows even with no visible UDP listener.
// Let the OS pick a free port on exactly the same interface. SDP carries local_addr().
async fn media_socket(ip: Ipv4Addr, preferred: u16) -> std::io::Result<UdpSocket> {
    match UdpSocket::bind(SocketAddrV4::new(ip, preferred)).await {
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            let socket = UdpSocket::bind(SocketAddrV4::new(ip, 0)).await?;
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
    h: HeaderMap,
    sdp: String,
) -> Result<Response, StatusCode> {
    let guard = host.reserve(&h)?;
    let socket = media_socket(host.media_ip, UDP_PORT).await.map_err(|e| {
        warn!("cannot bind media socket: {e}");
        StatusCode::SERVICE_UNAVAILABLE
    })?;
    let (rtc, answer) = stream::accept(
        socket
            .local_addr()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        &sdp,
    )
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let id = host.start(guard, stream::run(rtc, socket, host.source));
    Ok((
        [
            (header::CONTENT_TYPE.as_str(), "application/sdp"),
            ("x-sunrise-session", id.as_str()),
            ("x-sunrise-source", host.source.label()),
        ],
        answer,
    )
        .into_response())
}

async fn http_frames(State(host): State<Arc<Host>>, h: HeaderMap) -> Result<Response, StatusCode> {
    let guard = host.reserve(&h)?;
    let (tx, body) = frames::pipe();
    let id = host.start(guard, frames::run(host.source, tx));
    Ok((
        [
            (header::CONTENT_TYPE.as_str(), "application/octet-stream"),
            ("x-sunrise-session", id.as_str()),
            ("x-sunrise-source", host.source.label()),
        ],
        body,
    )
        .into_response())
}

impl Host {
    fn reserve(&self, h: &HeaderMap) -> Result<tokio::sync::OwnedSemaphorePermit, StatusCode> {
        authorized(self, h)?;
        if self.source.disconnected() {
            warn!("cannot capture from a disconnected Windows session");
            return Err(StatusCode::LOCKED);
        }
        self.slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::CONFLICT)
    }

    fn start(
        self: &Arc<Self>,
        guard: tokio::sync::OwnedSemaphorePermit,
        task: impl Future<Output = Result<()>> + Send + 'static,
    ) -> String {
        let id = hex::encode(rand::random::<[u8; 16]>());
        let (tx, rx) = oneshot::channel();
        *self.active.lock().unwrap() = Some(Session {
            id: id.clone(),
            stop: tx,
        });
        let host = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            tokio::select! {
                _=rx=>info!("viewer stopped"),
                res=task=>if let Err(e)=res{warn!("stream ended: {e:#}")}
            }
            host.active.lock().unwrap().take();
        });
        id
    }
}

async fn stop(
    State(host): State<Arc<Host>>,
    h: HeaderMap,
    id: String,
) -> Result<StatusCode, StatusCode> {
    authorized(&host, &h)?;
    let session = host.active.lock().unwrap().take_if(|s| s.id == id);
    if let Some(session) = session {
        let _ = session.stop.send(());
        // Do not acknowledge a transport switch until the old UDP socket is gone.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), host.slot.acquire()).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn busy_port_keeps_the_same_interface() -> Result<()> {
        let occupied = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = occupied.local_addr()?.port();
        let socket = media_socket(Ipv4Addr::LOCALHOST, port).await?;
        let addr = socket.local_addr()?;
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(addr.port(), port);
        assert_ne!(addr.port(), 0);
        drop(occupied);
        let preferred = media_socket(Ipv4Addr::LOCALHOST, port).await?;
        assert_eq!(preferred.local_addr()?.port(), port);
        Ok(())
    }

    #[test]
    fn restrict_endpoints() {
        assert!(validate_endpoint("http://127.0.0.1:18091", Ipv4Addr::LOCALHOST).is_ok());
        for (addr, url) in [
            ("0.0.0.0", "https://pc.example.ts.net"),
            ("100.80.1.3", "http://pc.example.ts.net"),
            ("100.80.1.3", "https://pc.example.ts.net.evil.com"),
            ("192.168.2.1", "https://pc.example.ts.net"),
            ("100.80.1.3", "https://pc.example.ts.net/"),
        ] {
            assert!(validate_endpoint(url, addr.parse().unwrap()).is_err());
        }
        assert!(
            validate_endpoint(
                "https://pc.example.ts.net:8444",
                "100.80.1.3".parse().unwrap()
            )
            .is_ok()
        );
    }
}
