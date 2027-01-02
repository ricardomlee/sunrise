use super::*;
use crate::{app::*, cli::desktop_command};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use tokio::net::UdpSocket;
#[test]
fn package_accepts_normal_modes_and_rejects_fixture_switches() {
    for args in [
        &["--bench-iddcx-worker", "123"][..],
        &["--ipv6-desktop", "::1", "--rtc-immediate"],
        &["--ipv6-desktop", "::1", "--tailscale", "--native-vdd"],
        &["--desktop-worker", "123", "--game-pid", "123"],
    ] {
        assert!(!desktop_command(args));
    }
    for args in [
        &[][..],
        &["--tailscale"],
        &["--ipv6-desktop", "2408:abcd::12", "--tailscale"],
        &["--allow-input", "--audio"],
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
        assert!(desktop_command(args));
    }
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
            mode: Mode::Ipv6Desktop(None),
            loopback_v6: true,
            rtc_immediate: true,
            ..Default::default()
        })
    } else {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .try_init();
        vdd::split::worker(role.parse()?, None, true)
    }
}
#[test]
fn dedicated_desktop_has_explicit_grants() {
    let parse = |args: &[&str]| Options::parse(args.iter().map(|s| s.to_string()));
    let base = ["--ipv6-desktop", "2408:abcd::12"];
    let view = parse(&base).unwrap();
    assert!(view.mode.desktop());
    assert!(view.rtc_immediate && !view.input && !view.audio && !view.gamepad);
    assert!(view.mode.paired_probe());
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
    for flag in [
        "--admin-input",
        "--loopback-v6",
        "--native-vdd",
        "--gamepad",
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
#[tokio::test]
async fn ipv6_loopback_is_local_only_including_port_fallback() {
    let other = "--tailscale";
    assert!(Options::parse(["--loopback-v6", other].into_iter().map(String::from)).is_err());

    let options = Options::parse(
        ["--loopback-v6", "--native-vdd"]
            .into_iter()
            .map(String::from),
    )
    .unwrap();
    assert!(options.loopback_v6 && !options.mode.remote());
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
    for flags in [vec![], vec!["--tailscale"]] {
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
fn native_vdd_is_an_explicit_game_source_and_defaults_to_view_only() {
    let opts = Options::parse(["--native-vdd".into()].into_iter()).unwrap();
    assert_eq!(opts.mode, Mode::LocalDev { native: true });
    assert!(opts.rtc_immediate && !opts.mode.benchmark());
    assert!(!opts.input && !opts.audio && !opts.mode.remote());
    #[cfg(not(all(windows, feature = "native-nvenc")))]
    assert!(video::Source::configured(opts.mode).is_err());
}

fn test_host(options: Options) -> Host {
    Host {
        auth: None,
        admin_password: false,
        #[cfg(all(windows, feature = "native-nvenc"))]
        pad: None,
        origin: "http://localhost".into(),
        bearer: "Bearer test".into(),
        media_ip: Ipv4Addr::LOCALHOST.into(),
        slot: Arc::new(Semaphore::new(1)),
        active: Mutex::new(None),
        source: video::Source::File,
        options,
    }
}

#[test]
fn desktop_codec_and_display_requests_are_constrained() {
    use sunrise_types::VideoCodec;
    let host = test_host(Options {
        mode: Mode::Ipv6Desktop(None),
        ..Default::default()
    });
    let mut h = HeaderMap::new();
    for (key, value) in [
        ("x-sunrise-quality", "detail60"),
        ("x-sunrise-resolution", "1920x1080"),
        ("x-sunrise-hz", "120"),
        ("x-sunrise-display", "follow"),
    ] {
        h.insert(key, value.parse().unwrap());
    }
    let default = host.stream(&h).unwrap();
    assert!(default.follow_display);
    assert_eq!(default.codec, VideoCodec::H264);
    for codec in [VideoCodec::Hevc, VideoCodec::Av1] {
        h.insert("x-sunrise-codec", codec.name().parse().unwrap());
        assert_eq!(host.stream(&h).unwrap().codec, codec);
    }
    for profile in ["game60", "game120"] {
        h.insert("x-sunrise-quality", profile.parse().unwrap());
        for codec in [VideoCodec::Hevc, VideoCodec::Av1] {
            h.insert("x-sunrise-codec", codec.name().parse().unwrap());
            let stream = host.stream(&h).unwrap();
            assert_eq!(stream.codec, codec);
            assert!(stream.stats.game);
        }
    }
    h.insert("x-sunrise-quality", "detail60".parse().unwrap());
    h.insert("x-sunrise-codec", "vp9".parse().unwrap());
    assert!(host.stream(&h).is_err());
    h.insert("x-sunrise-codec", "h264".parse().unwrap());
    h.append("x-sunrise-codec", "av1".parse().unwrap());
    assert!(host.stream(&h).is_err());
    h.remove("x-sunrise-codec");
    h.insert("x-sunrise-display", "unknown".parse().unwrap());
    assert!(host.stream(&h).is_err());
}

#[tokio::test]
async fn only_current_authenticated_stop_can_end_a_display_lease() {
    use std::sync::atomic::Ordering;

    let host = Arc::new(test_host(Options::default()));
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

// Parse the launcher arguments without starting a listener, worker or dialog.
#[cfg(all(windows, feature = "native-nvenc"))]
#[test]
fn windows_launcher_dispatch() -> Result<()> {
    use std::path::Path;
    let parse = |args: &[&str]| cli::parse(args.iter().map(|arg| arg.to_string()).collect());
    assert!(
        matches!(parse(&[])?, Command::Serve(o) if !o.mode.remote() && !o.mode.desktop() && !o.input && !o.audio)
    );
    assert!(matches!(parse(&["--tailscale"])?, Command::Serve(o) if o.mode.remote()));
    let public = [
        "--ipv6-desktop",
        "2408:abcd::12",
        "--allow-input",
        "--admin-input",
        "--gamepad",
        "--audio",
        "--tailscale",
    ];
    assert!(
        matches!(parse(&public)?,Command::Serve(o) if o.share_tailnet && o.mode.public_ip().is_some() && o.input && o.admin_input && o.audio && o.gamepad)
    );
    assert!(matches!(
        parse(&["--desktop-worker", "42"])?,
        Command::Worker(42)
    ));
    let file = r"C:\Program Files\Sunrise-DesktopInput\sample.phc";
    assert!(
        matches!(parse(&["--desktop-input-worker","42","--password-file",file])?, Command::InputWorker(42,Some(path)) if path==Path::new(file))
    );
    assert!(matches!(
        parse(&["--desktop-input-worker", "42"])?,
        Command::InputWorker(42, None)
    ));
    assert!(
        matches!(parse(&["--set-admin-password",file])?,Command::SetPassword(path) if path==Path::new(file))
    );
    assert!(matches!(parse(&["--wake-vdd"])?, Command::Wake));
    for args in [
        &["--pair-device", "desk.example.com"][..],
        &["--cancel-pairing", "desk.example.com"],
        &["--trusted-devices", "desk.example.com"],
        &["--revoke-device", "desk.example.com", "example-id"],
    ] {
        assert!(matches!(parse(args)?,Command::DeviceAdmin(actual) if actual==args));
    }
    for invalid in [
        &["--desktop-worker", "42", "--game-pid", "12"][..],
        &["--desktop-input-worker", "42", "--password-file"],
        &["--set-admin-password"],
        &["--wake-vdd", "--allow-input"],
        &["--bench-iddcx-worker", "42"],
        &["--bench-gpu"],
        &["--bench-network"],
        &[
            "--ipv6-desktop",
            "2408:abcd::12",
            "--tailscale",
            "--loopback-v6",
        ],
    ] {
        assert!(parse(invalid).is_err());
    }
    Ok(())
}

#[test]
fn shared_tailnet_desktop_keeps_media_and_input_options_without_public_peer_pinning() {
    let primary = Options::parse(
        [
            "--ipv6-desktop",
            "2408:abcd::12",
            "--tailscale",
            "--audio",
            "--allow-input",
            "--gamepad",
            "--admin-input",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap();
    assert!(primary.share_tailnet && primary.mode.public_ip().is_some());
    let private = primary.tailnet_desktop();
    assert!(!private.share_tailnet && private.mode.public_ip().is_none());
    assert!(private.mode.desktop() && private.mode.paired_probe() && private.mode.remote());
    assert!(
        private.input
            && private.audio
            && private.admin_input
            && private.gamepad
            && private.rtc_immediate
    );
    assert!(!Mode::Tailscale { native: false }.desktop());
    assert!(
        Options::parse(
            ["--ipv6-desktop", "::1", "--tailscale"]
                .into_iter()
                .map(String::from)
        )
        .is_err()
    );
}
