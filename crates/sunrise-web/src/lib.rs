//! Browser host. Input and speaker loopback require separate, explicit host grants.
#[cfg(any(test, all(windows, feature = "native-nvenc")))]
mod arrival;
mod auth;
mod companion;
mod controls;
#[cfg(all(windows, feature = "native-nvenc"))]
mod game;
mod gamepad;
mod identity;
mod media;
pub use sunrise_types::modes;
mod network;
mod performance;
mod public_v6;
mod route;
mod serve;
#[cfg(all(windows, feature = "capture-windows"))]
mod session;
mod sound;
mod stream;
mod stream_rate;
#[cfg(all(windows, feature = "native-nvenc"))]
mod vdd;
mod video;

use anyhow::{Context, Result, ensure};
#[cfg(feature = "bench")]
pub mod benchmark;

mod app;
mod cli;
#[cfg(test)]
mod tests;
use app::{Host, JS, WASM, bearer};
use axum::serve::ListenerExt;
use cli::{Command, Mode, Options};
use std::{
    env,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::Semaphore};
use tracing::warn;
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

pub fn run() -> Result<()> {
    match cli::parse(env::args().skip(1).collect())? {
        Command::Version => {
            println!(
                "Sunrise {} ({})",
                env!("CARGO_PKG_VERSION"),
                if cfg!(feature = "desktop-release") {
                    "desktop"
                } else {
                    "development"
                }
            );
            Ok(())
        }
        Command::Help => {
            println!("{}", cli::DESKTOP_HELP);
            Ok(())
        }
        Command::DeviceAdmin(args) => auth::cli(&args),
        #[cfg(all(windows, feature = "native-nvenc"))]
        Command::Worker(pid) => vdd::split::worker(pid, None, true),
        #[cfg(all(windows, feature = "native-nvenc"))]
        Command::InputWorker(pid, path) => {
            controls::initialize()?;
            controls::broker::worker(pid, path)
        }
        #[cfg(all(windows, feature = "native-nvenc"))]
        Command::SetPassword(path) => controls::broker::set_password(&path),
        #[cfg(all(windows, feature = "native-nvenc"))]
        Command::Wake => {
            session::ready()?;
            let woke = sunrise_media_engine::VddSource::wake_sole_output()?;
            session::ready()?;
            println!("Sunrise VDD ready, display-on requested={woke}");
            Ok(())
        }
        Command::Serve(options) => {
            #[cfg(all(windows, feature = "native-nvenc"))]
            if options.mode.public_ip().is_some() {
                controls::broker::require_standard_host()?;
            }
            run_web(options)
        }
    }
}
#[tokio::main]
async fn run_web(options: Options) -> Result<()> {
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
    if options.input || options.mode.desktop() {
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
    #[cfg(all(windows, feature = "bench"))]
    let source = if options.network_fixture {
        ensure!(
            options.loopback_v6
                && options.mode.public_ip().is_none()
                && !options.input
                && !options.audio,
            "isolated video test required"
        );
        video::Source::Benchmark { window: false }
    } else {
        video::Source::configured(options.mode)?
    };
    #[cfg(not(all(windows, feature = "bench")))]
    let source = video::Source::configured(options.mode)?;
    #[cfg(all(windows, feature = "native-nvenc"))]
    let admin_password = options.admin_input && controls::broker::prepare()?;
    #[cfg(not(all(windows, feature = "native-nvenc")))]
    let admin_password = false;
    ensure!(
        !source.is_file() || !(options.input || options.audio),
        "file replay cannot access input or system audio"
    );
    let ports = serve::NORMAL;
    let mut bind: SocketAddr = ports.local.parse()?;
    if options.mode.benchmark() {
        bind.set_port(0);
    }
    if options.loopback_v6 {
        bind.set_ip(Ipv6Addr::LOCALHOST.into());
    }
    if let Some(ip) = options.mode.public_ip() {
        bind = SocketAddr::new(ip.into(), public_v6::PORT);
    }
    let listener = TcpListener::bind(bind)
        .await
        .with_context(|| format!("{bind} unavailable"))?;
    let endpoint = serve::Endpoint::new(options.mode.remote(), ports)?;
    validate_endpoint(&endpoint.origin, endpoint.ip, ports)?;
    let site = env::var_os("SUNRISE_DOMAIN")
        .map(|s| identity::Site::new(s.to_str().context("invalid domain")?))
        .transpose()?;
    ensure!(
        !admin_password || (site.is_some() && options.mode.desktop()),
        "a persistent input password requires a passkey desktop"
    );
    let (origin, media_ip) = if let Some(site) = &site {
        ensure!(
            options.mode.desktop()
                || (source.is_file() && options.loopback_v6 && bind.ip().is_loopback()),
            "SUNRISE_DOMAIN requires an IPv6 desktop or isolated IPv6 file test"
        );
        (
            format!("https://{}", site.authority(bind.port())),
            bind.ip(),
        )
    } else if let Some(ip) = options.mode.public_ip() {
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
        origin: origin.clone(),
        media_ip,
        bearer: format!("Bearer {secret}"),
        slot: Arc::new(Semaphore::new(1)),
        active: Mutex::new(None),
        source,
        options,
    });
    str0m::crypto::from_feature_flags().install_process_default();
    let named = site.is_some();
    if options.share_tailnet {
        ensure!(named, "sharing a desktop requires a Passkey domain");
        let primary = host.clone();
        tokio::spawn(async move {
            loop {
                match tailnet_desktop(&primary).await {
                    Ok(()) => break,
                    Err(e) => warn!("Tailscale desktop unavailable, retrying in 15s: {e:#}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            }
        });
    }
    let app = app::router(host.clone());
    if named {
        println!("Sunrise Passkey {origin}/");
        watch_devices(&host);
    } else {
        // Private console only. Do not put this link in tracing or access logs.
        println!(
            "Sunrise Web | input={} | xbox={} | speaker audio={} | {source:?} | Ctrl+C to close\nPrivate link (valid until exit)\n{origin}/#{secret}",
            options.input, options.gamepad, options.audio
        );
    }
    // Small WebSocket replies (including frame IDs) should not wait for an
    // earlier ACK. This socket is independent of the WebRTC UDP transport.
    let serving = async move {
        if let Some(ip) = options
            .mode
            .public_ip()
            .or_else(|| named.then_some(Ipv6Addr::LOCALHOST))
        {
            return public_v6::serve(listener, app, ip, options.mode.desktop(), site).await;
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
    }
    drop(host.active.lock().unwrap().take());
    Ok(())
}

fn watch_devices(host: &Arc<Host>) {
    let weak = Arc::downgrade(host);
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
}

// Share hardware and the one viewer permit, never cookies, device stores,
// active session handles, or the public listener’s peer/UDP policy.
async fn tailnet_desktop(primary: &Host) -> Result<()> {
    let ports = serve::NORMAL;
    let listener = TcpListener::bind(ports.local).await?;
    let endpoint = tokio::task::spawn_blocking(move || serve::Endpoint::new(true, ports)).await??;
    validate_endpoint(&endpoint.origin, endpoint.ip, ports)?;
    ensure!(tailnet(endpoint.ip), "missing private interface");
    let uri = endpoint.origin.parse::<axum::http::Uri>()?;
    let authority = uri
        .authority()
        .context("missing Tailscale authority")?
        .clone();
    let site = identity::Site::new(authority.host())?;
    let host = Arc::new(Host {
        auth: Some(auth::Auth::new(site, &endpoint.origin)?),
        admin_password: primary.admin_password,
        #[cfg(all(windows, feature = "native-nvenc"))]
        pad: primary.pad.clone(),
        origin: endpoint.origin.clone(),
        bearer: String::new(),
        media_ip: endpoint.ip.into(),
        slot: primary.slot.clone(),
        active: Mutex::new(None),
        source: primary.source,
        options: primary.options.tailnet_desktop(),
    });
    watch_devices(&host);
    // Serve terminates TLS. Treat its loopback backend as one rate-limit
    // bucket. Never infer login or public ICE permissions from proxy headers.
    let app = app::router(host.clone())
        .layer(axum::Extension(public_v6::Peer(Ipv4Addr::LOCALHOST.into())))
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                use axum::http::{StatusCode, header::HOST};
                let valid = req.headers().get_all(HOST).iter().count() == 1
                    && req
                        .headers()
                        .get(HOST)
                        .is_some_and(|h| h.as_bytes() == authority.as_str().as_bytes());
                async move {
                    if !valid {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    Ok(next.run(req).await)
                }
            },
        ));
    println!("Sunrise Passkey {}/", host.origin);
    let result = tokio::select! {
        r = axum::serve(listener.tap_io(|tcp| { let _ = tcp.set_nodelay(true); }), app) => r.map_err(Into::into),
        r = endpoint.wait() => r,
    };
    drop(host.active.lock().unwrap().take());
    result
}
