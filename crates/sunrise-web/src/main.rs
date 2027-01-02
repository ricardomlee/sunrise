//! Browser host. Input and speaker loopback require separate, explicit host grants.
#[cfg(any(test, all(windows, feature = "native-nvenc")))]
mod arrival;
mod auth;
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
#[cfg(all(windows, feature = "native-nvenc"))]
mod game;
mod gamepad;
mod identity;
#[allow(dead_code)]
#[path = "../../sunrise-daemon/src/media.rs"]
mod media;
#[cfg(all(windows, feature = "native-nvenc"))]
pub use sunrise_media_engine::modes;
#[cfg(not(all(windows, feature = "native-nvenc")))]
#[path = "../../sunrise-media-engine/src/modes.rs"]
pub mod modes;
mod network;
#[cfg(any(test, all(windows, feature = "capture-windows")))]
mod parsec;
mod performance;
mod public_v6;
mod route;
mod serve;
#[cfg(all(windows, feature = "capture-windows"))]
mod session;
mod sound;
mod stream;
mod stream_rate;
mod trial;
#[cfg(all(windows, feature = "native-nvenc"))]
mod vdd;
mod video;

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    serve::ListenerExt,
};
use std::{
    env,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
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
    owner: String,
    id: String,
    stop: oneshot::Sender<()>,
    companion: Option<oneshot::Sender<()>>,
    stats: Arc<video::Stats>,
}
struct Host {
    auth: Option<auth::Auth>,
    admin_password: bool,
    #[cfg(all(windows, feature = "native-nvenc"))]
    pad: Option<gamepad::xbox::Bus>,
    journal: Option<Arc<trial::Journal>>,
    origin: String,
    bearer: String,
    media_ip: IpAddr,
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
    PublicGame,
    PublicDesktop,
    BenchGpu,
    BenchWindow,
    BenchReplay,
    BenchVdd,
    BenchIddCx,
    BenchIddCxSplit,
    BenchIddCxGame,
    NativeVdd,
    Parsec,
    CheckParsec,
    ProbeParsec,
    ManageParsec,
    CheckManaged,
    ProbeManaged,
}

impl Mode {
    // These sources use a capture-only worker and support paired probes.
    fn paired_probe(self) -> bool {
        matches!(
            self,
            Self::PublicGame | Self::BenchIddCxGame | Self::PublicDesktop
        )
    }

    fn pinned_game(self) -> bool {
        matches!(self, Self::PublicGame | Self::BenchIddCxGame)
    }

    fn benchmark(self) -> bool {
        matches!(
            self,
            Self::BenchGpu
                | Self::BenchWindow
                | Self::BenchReplay
                | Self::BenchVdd
                | Self::BenchIddCx
                | Self::BenchIddCxSplit
                | Self::BenchIddCxGame
        )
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
    #[cfg(all(test, windows, feature = "native-nvenc"))]
    network_fixture: bool,
    loopback_v6: bool,
    public_v6: Option<Ipv6Addr>,
    remote: bool,
    audio: bool,
    input: bool,
    admin_input: bool,
    kart_controls: bool,
    game_controls: bool,
    gamepad: bool,
    game_audio: bool,
    rtc_immediate: bool,
    mode: Mode,
}

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opts = Self::default();
        let mut legacy_rtc_only = false;
        let mut args = args;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--ipv6-trial" | "--ipv6-desktop" => {
                    ensure!(opts.mode == Mode::Normal, "select one source mode");
                    let ip = args
                        .next()
                        .context("expected a public IPv6 literal")?
                        .parse()?;
                    ensure!(
                        public_v6::usable(ip),
                        "expected a global unicast IPv6 address"
                    );
                    opts.public_v6 = Some(ip);
                    opts.mode = if arg == "--ipv6-desktop" {
                        Mode::PublicDesktop
                    } else {
                        Mode::PublicGame
                    };
                }
                "--loopback-v6" => opts.loopback_v6 = true,
                "--tailscale" => opts.remote = true,
                "--audio" => opts.audio = true,
                "--allow-input" => opts.input = true,
                "--admin-input" => opts.admin_input = true,
                "--kart-controls" => opts.kart_controls = true,
                "--game-controls" => opts.game_controls = true,
                "--gamepad" => opts.gamepad = true,
                "--game-audio" => opts.game_audio = true,
                "--rtc-immediate" => opts.rtc_immediate = true,
                // Older trial scripts can still request the only video transport.
                "--rtc-only" => legacy_rtc_only = true,
                "--trial"
                | "--bench-gpu"
                | "--bench-window"
                | "--bench-replay"
                | "--bench-vdd"
                | "--bench-iddcx"
                | "--bench-iddcx-split"
                | "--bench-iddcx-game"
                | "--native-vdd"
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
                        "--bench-vdd" => Mode::BenchVdd,
                        "--bench-iddcx" => Mode::BenchIddCx,
                        "--bench-iddcx-split" => Mode::BenchIddCxSplit,
                        "--bench-iddcx-game" => Mode::BenchIddCxGame,
                        "--native-vdd" => Mode::NativeVdd,
                        "--parsec" => Mode::Parsec,
                        "--probe-parsec" => Mode::ProbeParsec,
                        "--manage-parsec" => Mode::ManageParsec,
                        "--check-managed-parsec" => Mode::CheckManaged,
                        "--probe-managed-parsec" => Mode::ProbeManaged,
                        _ => Mode::CheckParsec,
                    };
                }
                _ => anyhow::bail!(
                    "usage: sunrise-web [--trial] [--rtc-immediate] [--tailscale | --loopback-v6] [--audio] [--allow-input] [--parsec | --manage-parsec | --native-vdd] | --ipv6-desktop ADDRESS [--allow-input [--admin-input] [--gamepad]] [--audio] | --desktop-worker PID | --desktop-input-worker PID | --ipv6-trial ADDRESS [--kart-controls | --game-controls [--gamepad]] [--game-audio] | --check-parsec | --probe-parsec | --check-managed-parsec | --probe-managed-parsec | --bench-gpu | --bench-window | --bench-replay | --bench-vdd | --bench-iddcx | --bench-iddcx-split | --bench-iddcx-game [--kart-controls | --game-controls [--gamepad]] [--game-audio] | --bench-iddcx-worker PID [--game-pid PID] | --wake-vdd"
                ),
            }
        }
        ensure!(
            !legacy_rtc_only || opts.mode == Mode::Trial,
            "--rtc-only requires --trial"
        );
        ensure!(
            !opts.loopback_v6 || !(opts.remote || opts.mode.diagnostic()),
            "--loopback-v6 requires a local streaming mode"
        );
        ensure!(
            !opts.kart_controls || matches!(opts.mode, Mode::PublicGame | Mode::BenchIddCxGame),
            "--kart-controls requires a pinned IPv6 trial or local game benchmark"
        );
        ensure!(
            !opts.game_controls || (opts.mode.pinned_game() && !opts.kart_controls),
            "--game-controls requires a pinned game and cannot be combined with --kart-controls"
        );
        ensure!(
            !opts.gamepad || opts.game_controls || (opts.mode == Mode::PublicDesktop && opts.input),
            "--gamepad requires --game-controls or a dedicated IPv6 desktop with --allow-input"
        );
        ensure!(
            !opts.game_audio || opts.mode.pinned_game(),
            "--game-audio requires a pinned game"
        );
        if opts.mode == Mode::Trial {
            ensure!(!opts.audio, "trial mode is silent");
            opts.rtc_immediate = true;
        }
        if opts.mode == Mode::PublicGame {
            ensure!(
                !(opts.remote || opts.loopback_v6 || opts.input || opts.audio),
                "the IPv6 game trial cannot expose desktop input, system audio or other interfaces"
            );
            opts.rtc_immediate = true;
        }
        ensure!(
            !opts.admin_input || (opts.mode == Mode::PublicDesktop && opts.input),
            "administrator input requires --ipv6-desktop ADDRESS --allow-input"
        );
        if opts.mode == Mode::PublicDesktop {
            ensure!(
                !opts.remote && !opts.loopback_v6,
                "select a single desktop interface"
            );
            opts.rtc_immediate = true;
        }
        if opts.mode == Mode::NativeVdd {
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

const DESKTOP_HELP: &str = "Sunrise for Windows
  sunrise-web --ipv6-desktop ADDRESS [--allow-input [--admin-input] [--gamepad]] [--audio]
  sunrise-web --desktop-worker PID
  sunrise-web --desktop-input-worker PID [--password-file PATH]
  sunrise-web --pair-device DOMAIN | --cancel-pairing DOMAIN
  sunrise-web --trusted-devices DOMAIN | --revoke-device DOMAIN ID
  sunrise-web --wake-vdd
  sunrise-web --version

Start from a standard console with Start-Sunrise.ps1. The desktop needs
a dedicated Sunrise VDD. Set SUNRISE_DOMAIN for TLS and passkey sign-in.";

#[cfg(any(test, feature = "desktop-release"))]
fn desktop_command(args: &[&str]) -> bool {
    match args {
        ["--ipv6-desktop", _, options @ ..] => options.iter().all(|arg| {
            matches!(
                *arg,
                "--allow-input" | "--admin-input" | "--gamepad" | "--audio"
            )
        }),
        [
            "--desktop-worker" | "--desktop-input-worker" | "--set-admin-password",
            _,
        ]
        | ["--desktop-input-worker", _, "--password-file", _]
        | ["--wake-vdd"]
        | [
            "--pair-device" | "--cancel-pairing" | "--trusted-devices",
            _,
        ]
        | ["--revoke-device", _, _] => true,
        _ => false,
    }
}

fn main() -> Result<()> {
    if env::args_os().len() == 2 {
        match env::args().nth(1).as_deref() {
            Some("--version" | "-V") => {
                println!(
                    "Sunrise {} ({})",
                    env!("CARGO_PKG_VERSION"),
                    if cfg!(feature = "desktop-release") {
                        "desktop"
                    } else {
                        "development"
                    }
                );
                return Ok(());
            }
            Some("--help" | "-h") => {
                println!("{DESKTOP_HELP}");
                return Ok(());
            }
            _ => {}
        }
    }
    #[cfg(feature = "desktop-release")]
    {
        let args: Vec<_> = env::args().skip(1).collect();
        ensure!(
            desktop_command(&args.iter().map(String::as_str).collect::<Vec<_>>()),
            "{DESKTOP_HELP}"
        );
    }
    if matches!(
        env::args().nth(1).as_deref(),
        Some("--pair-device" | "--cancel-pairing" | "--trusted-devices" | "--revoke-device")
    ) {
        return auth::cli(&env::args().skip(1).collect::<Vec<_>>());
    }
    // Local workers run synchronously. Only the network process needs
    // the async runtime and its pool of I/O threads.
    #[cfg(all(windows, feature = "native-nvenc"))]
    if env::args().nth(1).as_deref() == Some("--set-admin-password") {
        let mut args = env::args_os().skip(2);
        let path = args.next().context("missing verifier path")?;
        ensure!(args.next().is_none(), "use the local password dialog");
        return controls::broker::set_password(std::path::Path::new(&path));
    }
    #[cfg(all(windows, feature = "native-nvenc"))]
    if env::args().nth(1).as_deref() == Some("--desktop-input-worker") {
        let mut args = env::args().skip(2);
        let pid = args.next().context("expected a local host PID")?.parse()?;
        let path = match args.next().as_deref() {
            Some("--password-file") => Some(args.next().context("missing verifier path")?.into()),
            None => None,
            _ => anyhow::bail!("expected --password-file PATH"),
        };
        ensure!(args.next().is_none(), "extra input worker argument");
        controls::initialize()?;
        return controls::broker::worker(pid, path);
    }
    #[cfg(all(windows, feature = "native-nvenc"))]
    if env::args().nth(1).as_deref() == Some("--wake-vdd") {
        ensure!(
            env::args().len() == 2,
            "--wake-vdd is a standalone local command"
        );
        session::ready()?;
        let woke = sunrise_media_engine::VddSource::wake_sole_output()?;
        session::ready()?;
        println!("Sunrise VDD ready, display-on requested={woke}");
        return Ok(());
    }
    #[cfg(all(windows, feature = "native-nvenc"))]
    if matches!(
        env::args().nth(1).as_deref(),
        Some("--bench-iddcx-worker" | "--ipv6-trial-worker" | "--desktop-worker")
    ) {
        let trial = env::args().nth(1).as_deref() == Some("--ipv6-trial-worker");
        let desktop = env::args().nth(1).as_deref() == Some("--desktop-worker");
        let mut args = env::args().skip(2);
        let host = args.next().context("missing local host PID")?.parse()?;
        let game = match args.next().as_deref() {
            None => None,
            Some("--game-pid") => Some(args.next().context("missing game PID")?.parse()?),
            _ => anyhow::bail!("expected --game-pid PID"),
        };
        ensure!(args.next().is_none(), "extra worker arguments");
        return vdd::split::worker(host, game, trial, desktop);
    }
    let options = Options::parse(env::args().skip(1))?;
    #[cfg(all(windows, feature = "native-nvenc"))]
    if options.public_v6.is_some() {
        controls::broker::require_standard_host()?;
    }
    run_web(options)
}

#[tokio::main]
async fn run_web(options: Options) -> Result<()> {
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
    if options.input
        || options.kart_controls
        || options.game_controls
        || options.game_audio
        || options.mode == Mode::PublicDesktop
    {
        // Select per-monitor DPI awareness before discovering any displays.
        controls::initialize()?;
    }
    // Some games enumerate controllers once, on launch. Make the neutral
    // target available before we wait for the operator to pin the game PID.
    #[cfg(all(windows, feature = "native-nvenc"))]
    let pad = if options.gamepad {
        session::ready()?;
        Some(gamepad::xbox::connect()?)
    } else {
        None
    };
    #[cfg(all(test, windows, feature = "native-nvenc"))]
    let source = if options.network_fixture {
        ensure!(
            options.loopback_v6 && options.public_v6.is_none() && !options.input && !options.audio,
            "isolated video test required"
        );
        video::Source::Benchmark { window: false }
    } else {
        video::Source::configured(options.mode)?
    };
    #[cfg(not(all(test, windows, feature = "native-nvenc")))]
    let source = video::Source::configured(options.mode)?;
    #[cfg(all(windows, feature = "native-nvenc"))]
    let admin_password = options.admin_input && controls::broker::prepare()?;
    #[cfg(not(all(windows, feature = "native-nvenc")))]
    let admin_password = false;
    #[cfg(all(windows, feature = "native-nvenc"))]
    if options.kart_controls || options.game_controls || options.game_audio {
        vdd::split::game_target(options.kart_controls)?;
    }
    #[cfg(all(windows, feature = "capture-windows"))]
    let mut manager = if options.mode == Mode::ManageParsec {
        Some(parsec::managed::start()?)
    } else {
        None
    };
    ensure!(
        !source.is_file()
            || !(options.input
                || options.audio
                || options.game_controls
                || options.game_audio
                || options.kart_controls),
        "file replay cannot access input or system audio"
    );
    let trial = matches!(options.mode, Mode::Trial | Mode::PublicGame);
    let ports = if trial { serve::TRIAL } else { serve::NORMAL };
    let mut bind: SocketAddr = ports.local.parse()?;
    if options.mode.benchmark() {
        bind.set_port(0);
    }
    if options.loopback_v6 {
        bind.set_ip(Ipv6Addr::LOCALHOST.into());
    }
    if let Some(ip) = options.public_v6 {
        bind = SocketAddr::new(ip.into(), public_v6::PORT);
    }
    let listener = TcpListener::bind(bind)
        .await
        .with_context(|| format!("{bind} unavailable"))?;
    let journal = trial
        .then(|| trial::Journal::create(std::path::Path::new("target/sunrise-trials")))
        .transpose()
        .context("cannot create the local trial report")?;
    // Absolute deadline for this host, shared by every viewer and reconnect.
    let expires = tokio::time::Instant::now() + TRIAL_TIME;
    let endpoint = serve::Endpoint::new(options.remote, ports)?;
    validate_endpoint(&endpoint.origin, endpoint.ip, ports)?;
    let site = env::var_os("SUNRISE_DOMAIN")
        .map(|s| identity::Site::new(s.to_str().context("invalid domain")?))
        .transpose()?;
    ensure!(
        !admin_password || (site.is_some() && options.mode == Mode::PublicDesktop),
        "a persistent input password requires a passkey desktop"
    );
    let (origin, media_ip) = if let Some(site) = &site {
        ensure!(
            options.mode == Mode::PublicDesktop
                || (source.is_file() && options.loopback_v6 && bind.ip().is_loopback() && !trial),
            "SUNRISE_DOMAIN requires an IPv6 desktop or isolated IPv6 file test"
        );
        (
            format!("https://{}", site.authority(bind.port())),
            bind.ip(),
        )
    } else if let Some(ip) = options.public_v6 {
        (format!("https://{bind}"), IpAddr::V6(ip))
    } else if options.mode.benchmark() || options.loopback_v6 {
        let local = listener.local_addr()?;
        ensure!(
            endpoint.ip.is_loopback() && local.ip().is_loopback(),
            "local streaming only"
        );
        (format!("http://{local}"), local.ip())
    } else {
        (endpoint.origin.clone(), IpAddr::V4(endpoint.ip))
    };
    let secret = hex::encode(rand::random::<[u8; 24]>());
    let host = Arc::new(Host {
        admin_password,
        auth: site
            .clone()
            .map(|s| auth::Auth::new(s, &origin))
            .transpose()?,
        #[cfg(all(windows, feature = "native-nvenc"))]
        pad,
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
    let named = site.is_some();
    let app = Router::new()
        .route("/",get(move || async move {
            let base = include_str!("../public/index.html");
            let page = if options.kart_controls {
                std::borrow::Cow::Owned(base.replacen("Sunrise · 远程桌面", "Sunrise · SuperTuxKart", 1)
                    .replacen("连接到桌面", "SuperTuxKart", 1))
            } else if options.game_controls {
                std::borrow::Cow::Owned(base.replacen("Sunrise · 远程桌面", "Sunrise · 游戏串流", 1)
                    .replacen("连接到桌面", "连接到游戏", 1))
            } else { std::borrow::Cow::Borrowed(base) };
            if named {
                let flags=if options.mode==Mode::PublicDesktop {" data-vdd data-paired-probe data-desktop"}else{""};
                Html(page.replacen("id=\"app\"", &format!("id=\"app\" data-passkey{flags}"),1)).into_response()
            } else if trial {
                let remaining = expires.saturating_duration_since(tokio::time::Instant::now()).as_millis();
                let vdd = if options.mode.paired_probe() { " data-vdd data-paired-probe" } else { "" };
                Html(page.replacen("id=\"app\"", &format!("id=\"app\" data-trial-ms=\"{remaining}\"{vdd}"),1)).into_response()
            } else if options.mode==Mode::PublicDesktop {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd data-paired-probe data-desktop",1)).into_response()
            } else if options.mode.paired_probe() {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd data-paired-probe",1)).into_response()
            } else if options.mode == Mode::NativeVdd {
                Html(page.replacen("id=\"app\"", "id=\"app\" data-vdd data-local-display",1)).into_response()
            } else if matches!(options.mode,Mode::BenchVdd|Mode::BenchIddCx|Mode::BenchIddCxSplit) {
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
        .with_state(host.clone());
    if trial {
        println!("Sunrise 120 fps trial | auto-stop in 15 minutes | Ctrl+C to end now");
    }
    if named {
        println!("Sunrise Passkey {origin}/");
        let weak = Arc::downgrade(&host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let Some(host) = weak.upgrade() else { break };
                if tokio::task::spawn_blocking(move || host.expire_revoked())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
    } else {
        // Private console only. Do not put this link in tracing or access logs.
        println!(
            "Sunrise Web   |   input={}   |   kart={}   |   game={}   |   xbox={}   |   game audio={}   |   speaker audio={}   |   {source:?}   |   Ctrl+C to close\nPrivate link (valid until exit)\n{origin}/#{secret}",
            options.input,
            options.kart_controls,
            options.game_controls,
            options.gamepad,
            options.game_audio,
            options.audio
        );
    }
    // Small WebSocket replies (including frame IDs) should not wait for an
    // earlier ACK. This socket is independent of the WebRTC UDP transport.
    let serving = async move {
        if let Some(ip) = options
            .public_v6
            .or_else(|| named.then_some(Ipv6Addr::LOCALHOST))
        {
            return public_v6::serve(listener, app, ip, options.mode == Mode::PublicDesktop, site)
                .await;
        }
        let listener = listener.tap_io(|tcp| {
            if let Err(e) = tcp.set_nodelay(true) {
                warn!("could not enable TCP_NODELAY: {e}");
            }
        });
        axum::serve(listener, app).await?;
        Ok(())
    };
    // A streaming HTTP response can stay open forever. Ctrl+C must revoke it too.
    tokio::select! {
        r=serving=>r?,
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

fn bearer(h: &HeaderMap) -> &str {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}
fn authorized(host: &Host, h: &HeaderMap) -> Result<(), StatusCode> {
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
async fn media_socket(ip: impl Into<IpAddr>, preferred: u16) -> std::io::Result<UdpSocket> {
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
    let port = if host.options.mode.benchmark() {
        0
    } else if host.options.mode == Mode::Trial {
        serve::TRIAL.udp
    } else {
        serve::NORMAL.udp
    };
    let pinned = if host.options.public_v6.is_some() {
        Some(peer.ok_or(StatusCode::FORBIDDEN)?.0.0)
    } else {
        None
    };
    let socket = if pinned.is_some() {
        // The public trial has exactly one authorized media port.
        UdpSocket::bind(SocketAddr::new(host.media_ip, public_v6::PORT)).await
    } else {
        media_socket(host.media_ip, port).await
    }
    .map_err(|e| {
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
        host.options.mode.paired_probe() && stream.stats.game,
        stream.stats.network.is_some(),
    )
    .map_err(|_| {
        stream.stats.event("offer_rejected");
        StatusCode::UNPROCESSABLE_ENTITY
    })?;
    // Bind the clock check to this lease before the companion can attach.
    // A host clock correction says nothing about an off-machine browser.
    stream.stats.local_viewer.store(
        host.media_ip.is_loopback() || pinned == Some(host.media_ip),
        std::sync::atomic::Ordering::Relaxed,
    );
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
        ],
        answer,
    )
        .into_response())
}

impl Host {
    fn permits(&self, token: &str) -> bool {
        match &self.auth {
            Some(a) => a.authorized(token),
            None => token == self.bearer,
        }
    }
    fn expire_revoked(&self) {
        let Some(auth) = &self.auth else { return };
        auth.refresh();
        if let Ok(mut active) = self.active.lock() {
            // Dropping both senders wakes the companion and video tasks.
            active.take_if(|s| !auth.authorized(&s.owner));
        }
    }
    fn source_label(&self) -> &'static str {
        if self.options.public_v6.is_some() {
            "native-vdd"
        } else {
            self.source.label()
        }
    }

    fn route(&self, stats: &video::Stats) -> &'static str {
        if self.options.public_v6.is_some() {
            "ipv6"
        } else {
            stats.route.label(self.options.remote)
        }
    }

    fn stream(&self, headers: &HeaderMap) -> Result<video::Stream, StatusCode> {
        for name in ["x-sunrise-hz", "x-sunrise-resolution", "x-sunrise-quality"] {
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
            self.options.mode == Mode::PublicDesktop,
        )
        .ok_or(StatusCode::BAD_REQUEST)?;
        #[cfg(all(windows, not(feature = "native-nvenc")))]
        if quality.game() && !self.source.is_file() {
            return Err(StatusCode::NOT_IMPLEMENTED);
        }
        if (self.options.mode.benchmark()
            || matches!(
                self.options.mode,
                Mode::NativeVdd | Mode::PublicGame | Mode::PublicDesktop
            ))
            && !quality.game()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let desktop =
            network::Settings::from_headers(headers, self.options.mode == Mode::PublicDesktop)
                .map_err(|_| StatusCode::BAD_REQUEST)?;
        let report = self.journal.as_ref().map(|log| log.connection(quality));
        let stream = video::Stream::configured(self.source, quality, report, desktop);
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
        owner: &str,
        guard: tokio::sync::OwnedSemaphorePermit,
        stats: Arc<video::Stats>,
        task: impl Future<Output = Result<()>> + Send + 'static,
    ) -> Result<String, StatusCode> {
        let dedicated = stats.game;
        let id = hex::encode(rand::random::<[u8; 16]>());
        if let Some(log) = &stats.trial {
            log.bind(&id);
        }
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
            let periodic = async {
                if let Some(log) = &stats.trial {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        if stats.game {
                            log.route(host.route(&stats));
                        }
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
async fn media_idle(State(host): State<Arc<Host>>, h: HeaderMap) -> Result<StatusCode, StatusCode> {
    authorized(&host, &h)?;
    Ok(
        if host.active.lock().unwrap().is_none() && host.slot.available_permits() == 1 {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::OK
        },
    )
}

async fn stop(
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
    #[test]
    fn packaged_host_accepts_only_desktop_and_operator_commands() {
        for args in [
            &[][..],
            &["--trial"],
            &["--bench-iddcx-worker", "123"],
            &["--ipv6-trial", "::1"],
            &["--ipv6-desktop", "::1", "--rtc-immediate"],
            &["--ipv6-desktop", "::1", "--tailscale"],
            &["--desktop-worker", "123", "--game-pid", "123"],
            &["--parsec"],
        ] {
            assert!(!super::desktop_command(args));
        }
        for args in [
            &[
                "--ipv6-desktop",
                "::1",
                "--allow-input",
                "--admin-input",
                "--audio",
                "--gamepad",
            ][..],
            &[
                "--desktop-input-worker",
                "123",
                "--password-file",
                "example.phc",
            ],
            &["--desktop-worker", "123"],
            &["--pair-device", "desk.example.com"],
            &["--revoke-device", "desk.example.com", "id"],
        ] {
            assert!(super::desktop_command(args));
        }
    }
    use super::*;
    #[cfg(all(windows, feature = "native-nvenc"))]
    #[test]
    #[ignore = "local IPv6 network test, requires a synthetic BGRA fixture and NVENC"]
    fn adaptive_video_loopback() -> Result<()> {
        ensure!(
            env::var_os("SUNRISE_DOMAIN").is_none() && env::var_os("SUNRISE_TEST_BGRA").is_some(),
            "expected isolated GPU fixture"
        );
        controls::broker::require_standard_host()?;
        run_web(Options {
            network_fixture: true,
            mode: Mode::PublicDesktop,
            loopback_v6: true,
            rtc_immediate: true,
            ..Default::default()
        })
    }
    // Exercise the real split worker and the embedded desktop UI without
    // a public endpoint, real credentials, input grants or audio.
    #[cfg(all(windows, feature = "native-nvenc"))]
    #[test]
    #[ignore = "private IPv6 loopback, requires an unlocked machine with a dedicated Sunrise VDD"]
    fn desktop_video_loopback() -> Result<()> {
        ensure!(
            env::var_os("SUNRISE_DOMAIN").is_none(),
            "test requires an isolated host"
        );
        let role = env::var("SUNRISE_TEST_DESKTOP_ROLE")?;
        if role == "viewer" {
            controls::broker::require_standard_host()?;
            run_web(Options {
                mode: Mode::PublicDesktop,
                loopback_v6: true,
                rtc_immediate: true,
                ..Default::default()
            })
        } else {
            vdd::split::worker(role.parse()?, None, false, true)
        }
    }
    #[test]
    fn pinned_controller_requires_separate_grants() {
        let parse = |args: &[&str]| Options::parse(args.iter().map(|s| s.to_string()));
        for mut args in [
            vec!["--ipv6-trial", "2408:abcd::12"],
            vec!["--bench-iddcx-game"],
        ] {
            assert!(parse(&[args.as_slice(), &["--gamepad"]].concat()).is_err());
            let sound_only = parse(&[args.as_slice(), &["--game-audio"]].concat()).unwrap();
            assert!(
                sound_only.game_audio
                    && !sound_only.audio
                    && !sound_only.input
                    && !sound_only.game_controls
            );
            args.push("--game-controls");
            let opts = parse(&args).unwrap();
            assert!(opts.game_controls && !opts.gamepad && !opts.input);
            args.push("--gamepad");
            assert!(parse(&args).unwrap().gamepad);
            args.push("--game-audio");
            let opt = parse(&args).unwrap();
            assert!(opt.game_audio && !opt.audio && opt.gamepad && !opt.input);
            for bad in ["--allow-input", "--kart-controls", "--tailscale", "--audio"] {
                assert!(parse(&[args.as_slice(), &[bad]].concat()).is_err());
            }
        }
        for mode in [
            "--native-vdd",
            "--trial",
            "--loopback-v6",
            "--bench-iddcx-split",
        ] {
            assert!(parse(&[mode, "--game-controls"]).is_err());
            assert!(parse(&[mode, "--gamepad"]).is_err());
            assert!(parse(&[mode, "--game-audio"]).is_err());
        }
    }
    #[test]
    fn kart_controls_require_explicit_game_mode_and_never_allow_desktop_control() {
        let parse = |args: &[&str]| Options::parse(args.iter().map(|s| s.to_string()));
        for mut args in [
            vec!["--ipv6-trial", "2408:abcd::12"],
            vec!["--bench-iddcx-game"],
        ] {
            assert!(!parse(&args).unwrap().kart_controls);
            args.push("--kart-controls");
            let opt = parse(&args).unwrap();
            assert!(opt.kart_controls && !opt.input && !opt.audio);
            for bad in ["--allow-input", "--audio", "--tailscale"] {
                assert!(parse(&[args.as_slice(), &[bad]].concat()).is_err());
            }
        }
        for mode in [
            "--trial",
            "--native-vdd",
            "--bench-iddcx-split",
            "--loopback-v6",
        ] {
            assert!(parse(&[mode, "--kart-controls"]).is_err());
        }
    }

    #[test]
    fn dedicated_desktop_and_trial_are_distinct_host_grants() {
        let parse = |args: &[&str]| Options::parse(args.iter().map(|s| s.to_string()));
        let base = ["--ipv6-desktop", "2408:abcd::12"];
        let view = parse(&base).unwrap();
        assert_eq!(view.mode, Mode::PublicDesktop);
        assert!(view.rtc_immediate && !view.input && !view.audio && !view.gamepad);
        assert!(!view.mode.pinned_game() && view.mode.paired_probe());
        let desktop =
            parse(&[base.as_slice(), &["--allow-input", "--audio", "--gamepad"]].concat()).unwrap();
        assert!(desktop.audio && desktop.input && desktop.gamepad);
        assert!(!desktop.admin_input);
        assert!(
            parse(&[base.as_slice(), &["--allow-input", "--admin-input"]].concat())
                .unwrap()
                .admin_input
        );
        assert!(parse(&["--allow-input", "--admin-input"]).is_err());
        assert!(parse(&["--ipv6-trial", "2408:abcd::12", "--admin-input"]).is_err());
        for flag in [
            "--admin-input",
            "--tailscale",
            "--loopback-v6",
            "--rtc-only",
            "--trial",
            "--native-vdd",
            "--kart-controls",
            "--gamepad",
            "--game-controls",
            "--game-audio",
        ] {
            assert!(parse(&[base.as_slice(), &[flag]].concat()).is_err());
        }
        for invalid in [
            "::",
            "::1",
            "fd7a:115c:a1e0::1",
            "2001::1",
            "fe80::1",
            "0.0.0.0",
        ] {
            assert!(parse(&["--ipv6-desktop", invalid]).is_err());
        }
    }
    #[test]
    fn public_trial_is_an_explicit_isolated_game_mode() {
        let parse = |args: &[&str]| Options::parse(args.iter().map(|s| s.to_string()));
        let ip = "2408:abcd::12";
        let opts = parse(&["--ipv6-trial", ip]).unwrap();
        assert_eq!(opts.mode, Mode::PublicGame);
        assert_eq!(opts.public_v6, Some(ip.parse().unwrap()));
        assert!(opts.rtc_immediate && !opts.remote && !opts.input && !opts.audio);
        for bad in [
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "2001:0::1",
            "2002::1",
            "example.org",
        ] {
            assert!(parse(&["--ipv6-trial", bad]).is_err());
        }
        assert!(parse(&["--ipv6-trial"]).is_err());
        for flag in [
            "--tailscale",
            "--loopback-v6",
            "--trial",
            "--native-vdd",
            "--allow-input",
            "--audio",
            "--bench-iddcx-game",
            "--rtc-only",
        ] {
            assert!(parse(&["--ipv6-trial", ip, flag]).is_err());
            assert!(parse(&[flag, "--ipv6-trial", ip]).is_err());
        }
    }
    #[tokio::test]
    async fn ipv6_loopback_is_local_only_including_port_fallback() {
        for other in ["--tailscale", "--probe-parsec"] {
            assert!(
                Options::parse(["--loopback-v6", other].into_iter().map(String::from)).is_err()
            );
        }
        let options = Options::parse(
            ["--loopback-v6", "--bench-iddcx-game"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert!(options.loopback_v6 && !options.remote);
        let bound = media_socket(Ipv6Addr::LOCALHOST, 0).await.unwrap();
        let busy = bound.local_addr().unwrap();
        let retry = media_socket(Ipv6Addr::LOCALHOST, busy.port())
            .await
            .unwrap();
        let local = retry.local_addr().unwrap();
        assert_ne!(local.port(), busy.port());
        assert_eq!(local.ip(), Ipv6Addr::LOCALHOST);
    }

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
        assert!(Options::parse(["--rtc-only".into()].into_iter()).is_err());
        let strict = Options::parse(["--trial".into(), "--rtc-only".into()].into_iter()).unwrap();
        assert_eq!(strict.mode, Mode::Trial);
        assert!(!strict.input && !strict.audio && !strict.remote);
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
    fn native_vdd_is_an_explicit_game_source_and_defaults_to_view_only() {
        let opts = Options::parse(["--native-vdd".into()].into_iter()).unwrap();
        assert_eq!(opts.mode, Mode::NativeVdd);
        assert!(opts.rtc_immediate && !opts.mode.benchmark());
        assert!(!opts.input && !opts.audio && !opts.remote);
        for other in ["--trial", "--parsec", "--manage-parsec", "--rtc-only"] {
            assert!(Options::parse(["--native-vdd".into(), other.into()].into_iter()).is_err());
        }
        #[cfg(not(all(windows, feature = "native-nvenc")))]
        assert!(video::Source::configured(opts.mode).is_err());
    }

    #[test]
    fn benchmarks_cannot_share_a_session_or_grant_access() {
        for flag in [
            "--bench-gpu",
            "--bench-window",
            "--bench-replay",
            "--bench-vdd",
            "--bench-iddcx",
            "--bench-iddcx-split",
            "--bench-iddcx-game",
        ] {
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
                "--bench-vdd",
                "--bench-iddcx",
                "--bench-iddcx-split",
                "--bench-iddcx-game",
                "--native-vdd",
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
            auth: None,
            admin_password: false,
            #[cfg(all(windows, feature = "native-nvenc"))]
            pad: None,
            journal: None,
            origin: "http://localhost".into(),
            bearer: "Bearer test".into(),
            media_ip: Ipv4Addr::LOCALHOST.into(),
            slot: Arc::new(Semaphore::new(1)),
            active: Mutex::new(None),
            source: video::Source::File,
            #[cfg(all(windows, feature = "capture-windows"))]
            displays: None,
            options: Options::default(),
        });
        for (handoff, finish) in [(Some("1"), false), (None, true), (Some("0"), true)] {
            let stats = Arc::new(video::Stats {
                game: handoff.is_some(),
                ..Default::default()
            });
            let id = host
                .start(
                    &host.bearer,
                    host.slot.clone().try_acquire_owned().unwrap(),
                    stats.clone(),
                    std::future::pending(),
                )
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(header::ORIGIN, host.origin.parse().unwrap());
            let state = State(host.clone());
            assert_eq!(
                stop(state.clone(), headers.clone(), id.clone()).await,
                Err(StatusCode::UNAUTHORIZED)
            );
            assert_eq!(
                media_idle(state.clone(), headers.clone()).await,
                Err(StatusCode::UNAUTHORIZED)
            );
            headers.insert(header::AUTHORIZATION, host.bearer.parse().unwrap());
            assert_eq!(
                media_idle(state.clone(), headers.clone()).await,
                Ok(StatusCode::OK)
            );
            stop(state.clone(), headers.clone(), "stale".into())
                .await
                .unwrap();
            assert!(!stats.finish.load(Ordering::Acquire));
            assert!(host.active.lock().unwrap().is_some());
            if let Some(value) = handoff {
                headers.insert("x-sunrise-reconnect", value.parse().unwrap());
            }
            stop(state.clone(), headers.clone(), id).await.unwrap();
            assert!(host.active.lock().unwrap().is_none());
            assert_eq!(
                media_idle(state.clone(), headers.clone()).await,
                Ok(StatusCode::NO_CONTENT)
            );
            let permit = host.slot.try_acquire().unwrap();
            assert_eq!(
                media_idle(state.clone(), headers.clone()).await,
                Ok(StatusCode::OK)
            );
            drop(permit);
            headers.remove(header::ORIGIN);
            assert_eq!(media_idle(state, headers).await, Err(StatusCode::FORBIDDEN));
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
