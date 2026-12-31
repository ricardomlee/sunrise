//! Browser host. Input and speaker loopback require separate, explicit host grants.
#[cfg(any(test, all(windows, feature = "native-nvenc")))]
mod arrival;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/capture.rs"]
mod capture;
mod companion;
mod controls;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/encoder.rs"]
mod encoder;
mod frames;
#[cfg(all(windows, feature = "native-nvenc"))]
mod game;
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/media.rs"]
mod media;
#[cfg(any(test, all(windows, feature = "capture-windows")))]
mod parsec;
mod performance;
mod route;
mod serve;
mod sound;
mod stream;
mod trial;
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
const TRIAL_TIME: std::time::Duration = std::time::Duration::from_secs(15 * 60);

struct Session {
    id: String,
    stop: oneshot::Sender<()>,
    companion: Option<oneshot::Sender<()>>,
    stats: Arc<video::Stats>,
}
struct Host {
    journal: Option<Arc<trial::Journal>>,
    origin: String,
    bearer: String,
    media_ip: Ipv4Addr,
    slot: Arc<Semaphore>,
    active: Mutex<Option<Session>>,
    source: video::Source,
    #[cfg(all(windows, feature = "capture-windows"))]
    displays: Option<parsec::managed::Client>,
    options: Options,
}

fn tailnet(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn validate_endpoint(origin: &str, ip: Ipv4Addr, ports: serve::Ports) -> Result<()> {
    if ip.is_loopback() {
        ensure!(
            origin == format!("http://{}", ports.local),
            "local mode requires the local origin"
        );
    } else {
        ensure!(tailnet(ip), "expected a Tailscale IPv4 address");
        let uri = origin.parse::<axum::http::Uri>()?;
        ensure!(
            uri.scheme_str() == Some("https")
                && uri.host().is_some_and(|h| h.ends_with(".ts.net"))
                && uri.port_u16() == Some(ports.https)
                && !origin.contains('@')
                && origin == format!("https://{}", uri.authority().context("missing authority")?),
            "use the exact Tailscale HTTPS origin, without a trailing slash"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Mode {
    #[default]
    Normal,
    Trial,
    BenchGpu,
    BenchWindow,
    BenchReplay,
    Parsec,
    CheckParsec,
    ProbeParsec,
    ManageParsec,
    CheckManaged,
    ProbeManaged,
}

impl Mode {
    fn benchmark(self) -> bool {
        matches!(self, Self::BenchGpu | Self::BenchWindow | Self::BenchReplay)
    }

    fn diagnostic(self) -> bool {
        matches!(
            self,
            Self::CheckParsec | Self::ProbeParsec | Self::CheckManaged | Self::ProbeManaged
        )
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Options {
    rtc_only: bool,
    remote: bool,
    audio: bool,
    input: bool,
    rtc_immediate: bool,
    mode: Mode,
}

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opts = Self::default();
        for arg in args {
            match arg.as_str() {
                "--tailscale" => opts.remote = true,
                "--audio" => opts.audio = true,
                "--allow-input" => opts.input = true,
                "--rtc-immediate" => opts.rtc_immediate = true,
                "--rtc-only" => opts.rtc_only = true,
                "--trial"
                | "--bench-gpu"
                | "--bench-window"
                | "--bench-replay"
                | "--parsec"
                | "--check-parsec"
                | "--probe-parsec"
                | "--manage-parsec"
                | "--check-managed-parsec"
                | "--probe-managed-parsec" => {
                    ensure!(opts.mode == Mode::Normal, "select one source mode");
                    opts.mode = match arg.as_str() {
                        "--trial" => Mode::Trial,
                        "--bench-gpu" => Mode::BenchGpu,
                        "--bench-window" => Mode::BenchWindow,
                        "--bench-replay" => Mode::BenchReplay,
                        "--parsec" => Mode::Parsec,
                        "--probe-parsec" => Mode::ProbeParsec,
                        "--manage-parsec" => Mode::ManageParsec,
                        "--check-managed-parsec" => Mode::CheckManaged,
                        "--probe-managed-parsec" => Mode::ProbeManaged,
                        _ => Mode::CheckParsec,
                    };
                }
                _ => anyhow::bail!(
                    "usage: sunrise-web [--trial [--rtc-only]] [--rtc-immediate] [--tailscale] [--audio] [--allow-input] [--parsec | --manage-parsec] | --check-parsec | --probe-parsec | --check-managed-parsec | --probe-managed-parsec | --bench-gpu | --bench-window | --bench-replay"
                ),
            }
        }
        ensure!(
            !opts.rtc_only || opts.mode == Mode::Trial,
            "--rtc-only requires --trial"
        );
        if opts.mode == Mode::Trial {
            ensure!(!opts.audio, "trial mode is silent");
            opts.rtc_immediate = true;
        }
        if opts.mode.diagnostic() || opts.mode.benchmark() {
            ensure!(
                !(opts.remote || opts.audio || opts.input),
                "run the local test alone"
            );
        }
        Ok(opts)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse(env::args().skip(1))?;
    if options.mode.diagnostic() {
        #[cfg(all(windows, feature = "capture-windows"))]
        return match options.mode {
            Mode::CheckManaged => parsec::managed::check(),
            Mode::ProbeManaged => parsec::managed::probe(),
            _ => parsec::check(options.mode == Mode::ProbeParsec),
        };
        #[cfg(not(all(windows, feature = "capture-windows")))]
        anyhow::bail!("Parsec VDD needs Windows with capture-windows enabled");
    }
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
    if options.input {
        // Select per-monitor DPI awareness before discovering any displays.
        controls::initialize()?;
    }
    let source = video::Source::configured(options.mode)?;
    #[cfg(all(windows, feature = "capture-windows"))]
    let mut manager = if options.mode == Mode::ManageParsec {
        Some(parsec::managed::start()?)
    } else {
        None
    };
    ensure!(
        !source.is_file() || !(options.input || options.audio),
        "file replay cannot access input or system audio"
    );
    let trial = options.mode == Mode::Trial;
    let ports = if trial { serve::TRIAL } else { serve::NORMAL };
    let listener = if options.mode.benchmark() {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?
    } else {
        TcpListener::bind(ports.local)
            .await
            .with_context(|| format!("{} unavailable", ports.local))?
    };
    let journal = trial
        .then(|| {
            trial::Journal::create(
                std::path::Path::new("target/sunrise-trials"),
                options.rtc_only,
            )
        })
        .transpose()
        .context("cannot create the local trial report")?;
    // Absolute deadline for this host, shared by every viewer and reconnect.
    let expires = tokio::time::Instant::now() + TRIAL_TIME;
    let endpoint = serve::Endpoint::new(options.remote, ports)?;
    let media_ip = endpoint.ip;
    validate_endpoint(&endpoint.origin, media_ip, ports)?;
    let origin = if options.mode.benchmark() {
        ensure!(
            media_ip.is_loopback() && listener.local_addr()?.ip().is_loopback(),
            "local test only"
        );
        format!("http://{}", listener.local_addr()?)
    } else {
        endpoint.origin.clone()
    };
    let secret = hex::encode(rand::random::<[u8; 24]>());
    let host = Arc::new(Host {
        journal,
        origin: origin.clone(),
        media_ip,
        bearer: format!("Bearer {secret}"),
        slot: Arc::new(Semaphore::new(1)),
        active: Mutex::new(None),
        source,
        #[cfg(all(windows, feature = "capture-windows"))]
        displays: manager.as_ref().map(|m| m.client.clone()),
        options,
    });
    str0m::crypto::from_feature_flags().install_process_default();
    let app = Router::new()
        .route("/",get(move || async move {
            let page=include_str!("../public/index.html");
            if trial {
                let remaining = expires.saturating_duration_since(tokio::time::Instant::now()).as_millis();
                let strict = if options.rtc_only { " data-rtc-only" } else { "" };
                Html(page.replacen("id=\"app\"", &format!("id=\"app\" data-trial-ms=\"{remaining}\"{strict}"),1)).into_response()
            } else { Html(page).into_response() }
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
        .route("/stop",post(stop))
        .route("/frames",post(http_frames))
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
        .with_state(host.clone());
    if trial {
        println!("Sunrise 120 fps trial | auto-stop in 15 minutes | Ctrl+C to end now");
    }
    // Private console only. Do not put this link in tracing or access logs.
    println!(
        "Sunrise Web   |   input={}   |   speaker audio={}   |   {source:?}   |   Ctrl+C to close\nPrivate link (valid until exit)\n{origin}/#{secret}",
        options.input, options.audio
    );
    // A streaming HTTP response can stay open forever. Ctrl+C must revoke it too.
    tokio::select! {
        r=axum::serve(listener,app)=>r?,
        r=endpoint.wait()=>r?,
        _=tokio::time::sleep_until(expires), if trial => info!("trial ended"),
    }
    // Revoke the session before removing the virtual output on Ctrl+C.
    drop(host.active.lock().unwrap().take());
    if trial {
        // The listener is gone. Give the media task a chance to flush the last interval.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), host.slot.acquire()).await;
    }
    #[cfg(all(windows, feature = "capture-windows"))]
    if let Some(owner) = &mut manager {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), host.slot.acquire()).await;
        owner.shutdown()?;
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
    let stream = host.stream(&h, "webrtc")?;
    let port = if host.options.mode.benchmark() {
        0
    } else if host.options.mode == Mode::Trial {
        serve::TRIAL.udp
    } else {
        serve::NORMAL.udp
    };
    let socket = media_socket(host.media_ip, port).await.map_err(|e| {
        stream.stats.event("udp_bind_failed");
        warn!("cannot bind media socket: {e}");
        StatusCode::SERVICE_UNAVAILABLE
    })?;
    let (rtc, answer) = stream::accept(
        socket
            .local_addr()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        &sdp,
        host.options.rtc_immediate && stream.stats.game,
    )
    .map_err(|_| {
        stream.stats.event("offer_rejected");
        StatusCode::UNPROCESSABLE_ENTITY
    })?;
    let id = host.start(
        guard,
        stream.stats.clone(),
        stream::run(rtc, socket, stream),
    );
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
    if host.options.rtc_only {
        return Err(StatusCode::FORBIDDEN);
    }
    let stream = host.stream(&h, "webcodecs")?;
    if let Some(log) = &stream.stats.trial {
        log.viewer_reason(&h);
    }
    // Serve sets one source IP on the loopback proxy request. No lookup
    // for ambiguous headers. WebRTC uses the actual outgoing media path.
    if host.options.remote && h.get_all("x-forwarded-for").iter().count() == 1 {
        if let Some(ip) = h
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
        {
            stream.stats.route.identify(ip);
        }
    }
    let (tx, body) = frames::pipe();
    let id = host.start(guard, stream.stats.clone(), frames::run(stream, tx));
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
    fn stream(
        &self,
        headers: &HeaderMap,
        transport: &'static str,
    ) -> Result<video::Stream, StatusCode> {
        let quality = video::Quality::parse(
            headers
                .get("x-sunrise-quality")
                .map_or(b"host".as_slice(), |h| h.as_bytes()),
        )
        .ok_or(StatusCode::BAD_REQUEST)?;
        #[cfg(all(windows, not(feature = "native-nvenc")))]
        if quality.game() && !self.source.is_file() {
            return Err(StatusCode::NOT_IMPLEMENTED);
        }
        if self.options.mode.benchmark() && !quality.game() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let report = self
            .journal
            .as_ref()
            .map(|log| log.connection(quality, transport));
        let stream = video::Stream::new(self.source, quality, report);
        #[cfg(all(windows, feature = "capture-windows"))]
        let stream = {
            let mut stream = stream;
            stream.displays = self.displays.clone();
            stream
        };
        Ok(stream)
    }

    fn reserve(&self, h: &HeaderMap) -> Result<tokio::sync::OwnedSemaphorePermit, StatusCode> {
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

    fn start(
        self: &Arc<Self>,
        guard: tokio::sync::OwnedSemaphorePermit,
        stats: Arc<video::Stats>,
        task: impl Future<Output = Result<()>> + Send + 'static,
    ) -> String {
        let id = hex::encode(rand::random::<[u8; 16]>());
        if let Some(log) = &stats.trial {
            log.bind(&id);
        }
        let (tx, rx) = oneshot::channel();
        *self.active.lock().unwrap() = Some(Session {
            id: id.clone(),
            stop: tx,
            stats: stats.clone(),
            companion: None,
        });
        let host = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let periodic = async {
                if let Some(log) = &stats.trial {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        log.sample("sample");
                    }
                }
                std::future::pending::<()>().await
            };
            let end = tokio::select! {
                _=rx=>{info!("viewer stopped"); "stopped"},
                res=task=>if let Err(e)=res{warn!("stream ended: {e:#}"); "error"}else{"ended"},
                _=periodic=>unreachable!(),
            };
            if let Some(log) = &stats.trial {
                log.sample(end);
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
    if let Some(journal) = &host.journal {
        journal.stop_reason(&id, &h);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_implicit_control_or_audio() {
        for flags in [
            vec![],
            vec!["--tailscale"],
            vec!["--tailscale", "--parsec"],
            vec!["--tailscale", "--manage-parsec"],
        ] {
            let opts = Options::parse(flags.into_iter().map(String::from)).unwrap();
            assert!(!opts.input && !opts.audio);
        }
        let input = Options::parse(["--allow-input".into()].into_iter()).unwrap();
        assert!(input.input && !input.audio);
        let audio = Options::parse(["--audio".into()].into_iter()).unwrap();
        assert!(audio.audio && !audio.input);
        assert!(Options::parse(["--input".into()].into_iter()).is_err());
    }
    #[test]
    fn managed_screen_can_explicitly_enable_control_without_audio() {
        let options = Options::parse(
            ["--manage-parsec", "--tailscale", "--allow-input"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert_eq!(options.mode, Mode::ManageParsec);
        assert!(options.remote && options.input && !options.audio);
    }
    #[test]
    fn trial_has_an_independent_endpoint_and_explicit_input() {
        let trial = Options::parse(["--trial".into()].into_iter()).unwrap();
        assert!(trial.mode == Mode::Trial && trial.rtc_immediate);
        assert!(!trial.rtc_only);
        assert!(Options::parse(["--rtc-only".into()].into_iter()).is_err());
        let strict = Options::parse(["--trial".into(), "--rtc-only".into()].into_iter()).unwrap();
        assert!(strict.rtc_only && !strict.input && !strict.audio && !strict.remote);
        assert!(!trial.audio && !trial.input && !trial.remote);
        let remote = Options::parse(
            ["--trial", "--tailscale", "--allow-input"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert!(remote.remote && remote.input && !remote.audio);
        for flag in [
            "--audio",
            "--parsec",
            "--manage-parsec",
            "--bench-replay",
            "--trial",
        ] {
            assert!(Options::parse(["--trial".into(), flag.into()].into_iter()).is_err());
        }
        assert_eq!(TRIAL_TIME.as_secs(), 900);
        assert!(
            validate_endpoint("http://127.0.0.1:18092", Ipv4Addr::LOCALHOST, serve::TRIAL).is_ok()
        );
        for port in [8444, 8445] {
            let url = format!("https://pc.example.ts.net:{port}");
            let ip = Ipv4Addr::new(100, 88, 0, 1);
            assert_eq!(
                validate_endpoint(&url, ip, serve::TRIAL).is_ok(),
                port == 8445
            );
            assert_eq!(
                validate_endpoint(&url, ip, serve::NORMAL).is_ok(),
                port == 8444
            );
        }
    }
    #[test]
    fn benchmarks_cannot_share_a_session_or_grant_access() {
        for flag in ["--bench-gpu", "--bench-window", "--bench-replay"] {
            let mode = Options::parse([flag.into()].into_iter()).unwrap().mode;
            assert!(mode.benchmark() && !mode.diagnostic());
            let opts = Options::parse([flag.into(), "--rtc-immediate".into()].into_iter()).unwrap();
            assert!(opts.rtc_immediate && opts.mode == mode);
            assert!(!opts.remote && !opts.audio && !opts.input);
            for other in [
                "--tailscale",
                "--allow-input",
                "--audio",
                "--parsec",
                "--manage-parsec",
                "--bench-window",
                "--bench-gpu",
                "--bench-replay",
            ] {
                for flags in [[flag, other], [other, flag]] {
                    assert!(Options::parse(flags.into_iter().map(String::from)).is_err());
                }
            }
            #[cfg(not(all(windows, feature = "native-nvenc")))]
            if mode != Mode::BenchReplay {
                assert!(video::Source::configured(mode).is_err());
            }
        }
    }
    #[test]
    fn display_checks_are_local_only() {
        for flag in [
            "--check-parsec",
            "--probe-parsec",
            "--check-managed-parsec",
            "--probe-managed-parsec",
        ] {
            let mode = Options::parse([flag.into()].into_iter()).unwrap().mode;
            assert!(mode.diagnostic());
            for other in [
                "--tailscale",
                "--audio",
                "--allow-input",
                "--parsec",
                "--manage-parsec",
                flag,
            ] {
                assert!(Options::parse([flag.into(), other.into()].into_iter()).is_err());
            }
        }
        let opts = Options::parse(["--parsec".into(), "--tailscale".into()].into_iter()).unwrap();
        assert!(opts.remote && opts.mode == Mode::Parsec);
    }
    #[tokio::test]
    async fn only_current_authenticated_stop_can_end_a_display_lease() {
        use std::sync::atomic::Ordering;

        let host = Arc::new(Host {
            journal: None,
            origin: "http://localhost".into(),
            bearer: "Bearer test".into(),
            media_ip: Ipv4Addr::LOCALHOST,
            slot: Arc::new(Semaphore::new(1)),
            active: Mutex::new(None),
            source: video::Source::File,
            #[cfg(all(windows, feature = "capture-windows"))]
            displays: None,
            options: Options::default(),
        });
        for (handoff, finish) in [(Some("1"), false), (None, true), (Some("0"), true)] {
            let stats = Arc::new(video::Stats::default());
            let id = host.start(
                host.slot.clone().try_acquire_owned().unwrap(),
                stats.clone(),
                std::future::pending(),
            );
            let mut headers = HeaderMap::new();
            headers.insert(header::ORIGIN, host.origin.parse().unwrap());
            let state = State(host.clone());
            assert_eq!(
                stop(state.clone(), headers.clone(), id.clone()).await,
                Err(StatusCode::UNAUTHORIZED)
            );
            headers.insert(header::AUTHORIZATION, host.bearer.parse().unwrap());
            stop(state.clone(), headers.clone(), "stale".into())
                .await
                .unwrap();
            assert!(!stats.finish.load(Ordering::Acquire));
            assert!(host.active.lock().unwrap().is_some());
            if let Some(value) = handoff {
                headers.insert("x-sunrise-reconnect", value.parse().unwrap());
            }
            stop(state, headers, id).await.unwrap();
            assert!(host.active.lock().unwrap().is_none());
            assert_eq!(stats.finish.load(Ordering::Acquire), finish);
        }
    }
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
        assert!(
            validate_endpoint("http://127.0.0.1:18091", Ipv4Addr::LOCALHOST, serve::NORMAL).is_ok()
        );
        for (addr, url) in [
            ("0.0.0.0", "https://pc.example.ts.net"),
            ("100.80.1.3", "http://pc.example.ts.net"),
            ("100.80.1.3", "https://pc.example.ts.net.evil.com"),
            ("192.168.2.1", "https://pc.example.ts.net"),
            ("100.80.1.3", "https://pc.example.ts.net/"),
        ] {
            assert!(validate_endpoint(url, addr.parse().unwrap(), serve::NORMAL).is_err());
        }
        assert!(
            validate_endpoint(
                "https://pc.example.ts.net:8444",
                "100.80.1.3".parse().unwrap(),
                serve::NORMAL
            )
            .is_ok()
        );
    }
}
