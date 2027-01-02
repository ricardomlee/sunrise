//! ICE-lite endpoint for a single receive-only browser. No STUN/TURN server or trickle API.
use crate::video::{Feed, Stream};
use anyhow::{Context, Result, bail, ensure};
use std::{
    net::{IpAddr, SocketAddr},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig,
    change::SdpOffer,
    media::{MediaKind, MediaTime},
    net::{Protocol, Receive},
    rtp::Extension,
};
use sunrise_types::VideoCodec;
use tokio::net::UdpSocket;
#[cfg(feature = "bench")]
mod trace;

fn allowed(local: IpAddr, peer: IpAddr, pinned: Option<IpAddr>) -> bool {
    if let Some(ip) = pinned {
        return ip == peer
            && matches!((local, peer), (IpAddr::V6(a), IpAddr::V6(b))
             if crate::public_v6::usable(a) && crate::public_v6::usable(b));
    }
    if local.is_loopback() {
        return peer.is_loopback() && local.is_ipv6() == peer.is_ipv6();
    }
    matches!((local,peer),(IpAddr::V4(addr), IpAddr::V4(ip)) if super::tailnet(addr) && super::tailnet(ip))
}

fn transport_config(
    local: IpAddr,
    immediate: bool,
    routed_mtu: bool,
    codec: VideoCodec,
) -> RtcConfig {
    let config = RtcConfig::new()
        .set_stats_interval(Some(Duration::from_millis(250)))
        .set_ice_lite(true)
        .clear_codecs();
    let config = match codec {
        VideoCodec::H264 => config.enable_h264(true),
        VideoCodec::Hevc => config.enable_h265(true),
        VideoCodec::Av1 => config.enable_av1(true),
    };
    if !immediate {
        return config;
    }
    // Local preference only. The SDP API negotiates the peer's actual ID.
    let config = config.set_extension(5, Extension::PlayoutDelay);
    // str0m's HEVC packetizer caps payloads at 1200 bytes. Advertising
    // larger loopback packets makes it clamp and log on every frame.
    if local.is_loopback() && !routed_mtu && codec != VideoCodec::Hevc {
        // Both the bound socket and every permitted destination are
        // loopback. Reduce fragment/receiver wakeups on high-rate games.
        // Keep the library's conservative MTU for every routed path.
        config.set_mtu(1440..=1500)
    } else {
        config
    }
}

fn viewer_offer(sdp: &str, paired: bool) -> bool {
    let mut media = sdp.lines().skip_while(|l| !l.starts_with("m="));
    if !media.next().is_some_and(|l| l.starts_with("m=video ")) {
        return false;
    }
    let mut recvonly = false;
    for line in media.by_ref() {
        if line.starts_with("m=") {
            return paired
                && recvonly
                && matches!(
                    line.split_ascii_whitespace().collect::<Vec<_>>().as_slice(),
                    ["m=application", _, "UDP/DTLS/SCTP", "webrtc-datachannel"]
                )
                && !media.any(|l| l.starts_with("m="));
        }
        recvonly |= line == "a=recvonly";
    }
    recvonly
}

pub fn accept(
    addr: SocketAddr,
    sdp: &str,
    immediate: bool,
    paired: bool,
    desktop: bool,
    codec: VideoCodec,
) -> Result<(Rtc, String)> {
    ensure!(
        viewer_offer(sdp, paired),
        "expected a single receive-only video transceiver"
    );
    let offer = SdpOffer::from_sdp_string(sdp)?;
    #[cfg(feature = "bench")]
    let routed_mtu = paired && addr.ip().is_loopback() && crate::benchmark::config().routed_mtu;
    #[cfg(not(feature = "bench"))]
    let routed_mtu = false;
    let mut config = transport_config(addr.ip(), immediate, routed_mtu, codec);
    if desktop {
        config = config.set_stats_interval(Some(crate::network::INTERVAL));
    }
    let mut rtc = config.build(Instant::now());
    rtc.add_local_candidate(Candidate::host(addr, "udp")?)
        .context("unusable WebRTC address")?;
    let answer = rtc.sdp_api().accept_offer(offer)?.to_sdp_string();
    ensure!(
        answer.lines().any(|l| l == "a=sendonly")
            && match codec {
                VideoCodec::H264 =>
                    answer.contains("H264/90000") && answer.contains("packetization-mode=1"),
                VideoCodec::Hevc => answer.contains("H265/90000"),
                VideoCodec::Av1 => answer.contains("AV1/90000"),
            },
        "no compatible {} payload",
        codec.name()
    );
    Ok((rtc, answer))
}

pub async fn run(
    mut rtc: Rtc,
    socket: UdpSocket,
    source: Stream,
    pinned: Option<IpAddr>,
) -> Result<()> {
    let local = socket.local_addr()?;
    let mut buffer = [0; 4096];
    let start = Instant::now();
    #[cfg(feature = "bench")]
    let mut trace = trace::Trace::begin(source.source.label(), start);
    let mut deadline = start + Duration::from_secs(15);
    let mut track = None;
    let mut rtx_pt = None;
    let mut retransmits = 0u32;
    let mut identified = local.ip().is_loopback();
    let mut feed: Option<Feed> = None;
    let mut rate = crate::stream_rate::Rate::for_stream(
        source.stats.bitrate.load(Ordering::Relaxed),
        source.detail(),
    );
    let mut adaptive = source.stats.network.as_ref().map(|net| {
        (
            net,
            crate::network::Controller::new(source.stats.bitrate.load(Ordering::Relaxed), start),
        )
    });
    let mut last_request = None;
    let mut burst: Option<crate::stream_rate::Burst> = None;
    let mut wrote_frame = false;
    let mut probe_channel = None;
    let mut next_echo = start;
    while rtc.is_alive() {
        // Drain all RTC output before the next input, including writes.
        #[cfg(feature = "bench")]
        let polled = trace.as_ref().map(|_| Instant::now());
        let timeout = match rtc.poll_output()? {
            Output::Transmit(pkt) => {
                if allowed(local.ip(), pkt.destination.ip(), pinned) {
                    if !identified
                        && rtc.is_connected()
                        && pkt.contents.first().is_some_and(|byte| byte >> 6 == 2)
                    {
                        source.stats.route.identify(pkt.destination.ip());
                        identified = true;
                    }
                    let rtp = pkt.contents.len() >= 12
                        && pkt.contents[0] >> 6 == 2
                        && !(192..=223).contains(&pkt.contents[1]);
                    if rtp && rtx_pt == Some(pkt.contents[1] & 0x7f) {
                        retransmits = retransmits.saturating_add(1);
                    }
                    #[cfg(feature = "bench")]
                    let ready = polled.map(|_| Instant::now());
                    if rtp && let Some(b) = &mut burst {
                        let due = b.deadline(pkt.contents.len());
                        let remaining = due.saturating_duration_since(Instant::now());
                        if remaining >= Duration::from_micros(500) {
                            // Game RTC runs on a private OS thread (Host::start).
                            // The async timer can round a sub-ms wait up to an
                            // entire scheduler tick. Keep absolute deadlines.
                            if source.stats.game {
                                std::thread::sleep(remaining);
                            } else {
                                tokio::time::sleep_until(due.into()).await;
                            }
                        }
                    }
                    // The socket is normally writable. Avoid an async budget
                    // yield between fragments but never spin on backpressure.
                    #[cfg(feature = "bench")]
                    let sending = ready.map(|t| if burst.is_some() { Instant::now() } else { t });
                    #[cfg(feature = "bench")]
                    let mut blocked = false;
                    let result = match socket.try_send_to(&pkt.contents, pkt.destination) {
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            #[cfg(feature = "bench")]
                            {
                                blocked = true;
                            }
                            socket.send_to(&pkt.contents, pkt.destination).await
                        }
                        other => other,
                    };
                    let n = result?;
                    ensure!(n == pkt.contents.len(), "partial UDP datagram");
                    #[cfg(feature = "bench")]
                    if rtp
                        && let (Some(trace), Some(t0), Some(t1), Some(t2)) =
                            (&mut trace, polled, ready, sending)
                    {
                        trace.sent(&pkt.contents, t0, t1, t2, blocked);
                    }
                }
                continue;
            }
            Output::Event(event) => {
                match event {
                    Event::ChannelOpen(id, label)
                        if label == "sunrise-probe-v1" && probe_channel.is_none() =>
                    {
                        probe_channel = Some(id);
                    }
                    Event::ChannelClose(id) if probe_channel == Some(id) => {
                        probe_channel = None;
                    }
                    // The optional SCTP stream carries only an unsigned marker.
                    // No commands, session attachment, input or refresh requests.
                    Event::ChannelData(d)
                        if Some(d.id) == probe_channel
                            && !d.binary
                            && d.data.len() <= 10
                            && Instant::now() >= next_echo =>
                    {
                        if let Some(id) = std::str::from_utf8(&d.data)
                            .ok()
                            .and_then(|s| s.parse::<u32>().ok())
                            && source.stats.game
                        {
                            next_echo = Instant::now() + Duration::from_millis(300);
                            source.stats.meter.early_marker(id);
                            if let Some(mut channel) = rtc.channel(d.id)
                                && channel.buffered_amount() == 0
                            {
                                let _ = channel.write(false, id.to_string().as_bytes());
                            }
                        }
                    }
                    Event::MediaAdded(m) => {
                        ensure!(
                            m.kind == MediaKind::Video && m.direction.is_sending(),
                            "invalid direction"
                        );
                        let writer = rtc.writer(m.mid).context("missing outgoing track")?;
                        let payload = writer
                            .payload_params()
                            .find(|p| {
                                use str0m::format::Codec;
                                let spec = p.spec();
                                match source.codec {
                                    VideoCodec::H264 => {
                                        spec.codec == Codec::H264
                                            && spec.format.packetization_mode == Some(1)
                                    }
                                    VideoCodec::Hevc => spec.codec == Codec::H265,
                                    VideoCodec::Av1 => spec.codec == Codec::Av1,
                                }
                            })
                            .context("selected video payload missing")?;
                        let pt = payload.pt();
                        if adaptive.is_some() {
                            rtx_pt = payload.resend().map(|pt| *pt);
                        }
                        let immediate = source.stats.game
                            && rtc
                                .media(m.mid)
                                .and_then(|media| {
                                    media.remote_extmap().id_of(Extension::PlayoutDelay)
                                })
                                .is_some();
                        track = Some((m.mid, pt, immediate));
                    }
                    Event::Connected => {
                        tracing::info!("WebRTC connected");
                    }
                    Event::KeyframeRequest(_)
                        if last_request
                            .is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(200)) =>
                    {
                        last_request = Some(Instant::now());
                        source.stats.request_idr.store(true, Ordering::Relaxed);
                    }
                    Event::MediaEgressStats(s) => {
                        #[cfg(feature = "bench")]
                        let loss = if local.ip().is_loopback()
                            && trace.as_mut().is_some_and(|t| t.rate_step(s.timestamp))
                        {
                            Some(0.12)
                        } else {
                            s.loss
                        };
                        #[cfg(not(feature = "bench"))]
                        let loss = s.loss;
                        let mut refresh = false;
                        let next = if let Some((net, control)) = &mut adaptive {
                            let next = control.update(
                                net,
                                crate::network::Report {
                                    at: s.timestamp,
                                    bytes: s.bytes,
                                    nacks: s.nacks,
                                    retransmits: std::mem::take(&mut retransmits),
                                    plis: s.plis,
                                    loss,
                                    rtt: s.rtt,
                                },
                            );
                            // Ordinary rate changes preserve the reference picture.
                            // Only a real burst needs a new reference and makes
                            // retransmits from the previous GOP obsolete.
                            refresh = control.burst_cut(s.timestamp);
                            if refresh
                                && let Some((mid, _, _)) = track
                                && let Some(tx) = rtc.direct_api().stream_tx_by_mid(mid, None)
                            {
                                tx.set_rtx_cache(1000, Duration::from_secs(3), Some(0.15));
                            }
                            if control.repair_due(s.timestamp)
                                && last_request.is_none_or(|t| {
                                    s.timestamp.saturating_duration_since(t)
                                        >= Duration::from_millis(65)
                                })
                            {
                                refresh = true;
                            }
                            rate.set_desktop_pacing(control.target, control.pacing(s.timestamp));
                            next
                        } else {
                            rate.update(s.timestamp, s.nacks, s.plis, loss, s.rtt)
                        };
                        if let Some(bps) = next {
                            tracing::info!(bps, "RTCP game bitrate update");
                            source.stats.bitrate.store(bps, Ordering::Relaxed);
                        }
                        if refresh {
                            last_request = Some(s.timestamp);
                            source.stats.request_idr.store(true, Ordering::Release);
                        }
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        break;
                    }
                    _ => {}
                }
                continue;
            }
            Output::Timeout(t) => t,
        };
        if feed.is_none() && rtc.is_connected() && track.is_some() {
            feed = Some(Feed::start(source.clone()).await?);
            deadline = Instant::now() + Duration::from_secs(15);
        }
        if Instant::now() >= deadline {
            bail!("timeout waiting for ICE, DTLS or video");
        }
        // str0m queues an access unit on write and asks for an already
        // due timeout to packetize it. Hand it that input immediately.
        // Registering a timer here can defer the first fragment for an
        // entire scheduler tick, even with a writable loopback socket.
        // Only one bypass per write. Idle and future deadlines still yield.
        if std::mem::take(&mut wrote_frame) {
            let now = Instant::now();
            #[cfg(feature = "bench")]
            if let Some(log) = &mut trace {
                log.dispatch(timeout, now);
            }
            if timeout <= now {
                rtc.handle_input(Input::Timeout(now))?;
                continue;
            }
        }
        tokio::select! {
                    incoming=socket.recv_from(&mut buffer)=>{
                        let (n,peer)=incoming?;
                        if !allowed(local.ip(),peer.ip(),pinned){ continue; }
                        let Ok(contents)=(&buffer[..n]).try_into() else { continue };
                        let packet=Input::Receive(Instant::now(), Receive {
                            proto:Protocol::Udp,source:peer,destination:local,contents
                        });
                        if rtc.accepts(&packet){rtc.handle_input(packet)?;}
                    }
                    frame=async {feed.as_mut().unwrap().frames.recv().await}, if feed.is_some()=>{
                        let frame=frame.context("capture worker stopped")??;
                        let now=Instant::now();
                        let (mid,pt,immediate)=track.context("no track")?;
                        // Use the exact 32-bit RTP timestamp the browser sees for this access unit.
                        let ticks=(now.duration_since(start).as_micros()*90/1000) as u64;
        #[cfg(feature="bench")]
                        if let Some(trace)=&mut trace {
                            trace.frame(ticks as u32, now, &frame, source.stats.bitrate.load(Ordering::Relaxed));
                        }
                        source.stats.meter.record(frame.timing, frame.ready, u64::from(ticks as u32));
                        let mut writer=rtc.writer(mid).context("missing writer")?;
                        if immediate {
                            // Request no smoothing, including after an IDR or a lost first packet.
                            let zero = MediaTime::from_hundredths(0);
                            writer = writer.playout_delay(zero, zero);
                        }
                        burst=rate.burst(now, frame.data.len(), source.game120());
                        writer.write(pt,now,MediaTime::from_90khz(ticks),frame.data)?;
                        wrote_frame = true;
        #[cfg(feature="bench")]
                        if let Some(log) = &mut trace {
                            log.written();
                        }
                        deadline=now+Duration::from_secs(10);
                    }
                    _=tokio::time::sleep_until(timeout.min(deadline).into())=>{
                        rtc.handle_input(Input::Timeout(Instant::now()))?;
                    }
                }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn larger_fragments_are_only_for_immediate_loopback_games() {
        let default = RtcConfig::new().mtu();
        for local in ["127.0.0.1", "::1"] {
            let ip = local.parse().unwrap();
            assert_eq!(
                transport_config(ip, true, false, VideoCodec::H264).mtu(),
                1440
            );
            assert_eq!(
                transport_config(ip, true, false, VideoCodec::Av1).mtu(),
                1440
            );
            assert!(transport_config(ip, true, false, VideoCodec::Hevc).mtu() <= 1200);
            assert_eq!(
                transport_config(ip, false, false, VideoCodec::H264).mtu(),
                default
            );
            assert_eq!(
                transport_config(ip, true, true, VideoCodec::H264).mtu(),
                default
            );
        }
        for routed in ["100.66.0.1", "192.168.1.1", "fd7a:115c:a1e0::1", "::"] {
            assert_eq!(
                transport_config(routed.parse().unwrap(), true, false, VideoCodec::H264).mtu(),
                default
            );
        }
    }

    #[test]
    fn public_media_matches_the_actual_authenticated_https_peer() {
        let local = "2408:abcd::1".parse().unwrap();
        let peer = "2409:bcde::1".parse().unwrap();
        assert!(allowed(local, peer, Some(peer)));
        assert!(!allowed(local, peer, None));
        assert!(!allowed(local, "2409:bcde::2".parse().unwrap(), Some(peer)));
        for bad in ["::1", "127.0.0.1", "100.72.0.1", "fe80::2", "fd00::1"] {
            let addr = bad.parse().unwrap();
            assert!(!allowed(local, addr, Some(addr)));
            assert!(!allowed(addr, peer, Some(peer)));
        }
    }

    #[test]
    fn keep_udp_on_selected_network() {
        for (local, remote, ok) in [
            ("127.0.0.1", "127.0.0.1", true),
            ("::1", "::1", true),
            ("::1", "127.0.0.1", false),
            ("::1", "2001:db8::1", false),
            ("::1", "fd7a:115c:a1e0::1", false),
            ("127.0.0.1", "100.66.0.1", false),
            ("100.66.0.1", "100.125.4.1", true),
            ("100.66.0.1", "127.0.0.1", false),
            ("100.66.0.1", "192.168.1.3", false),
            ("100.66.0.1", "100.128.0.2", false),
        ] {
            assert_eq!(
                allowed(local.parse().unwrap(), remote.parse().unwrap(), None),
                ok
            );
        }
    }

    #[test]
    fn only_paired_bench_and_desktop_can_negotiate_one_marker_channel() {
        let base = "m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=recvonly\r\n";
        let data = "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";
        assert!(viewer_offer(base, false) && viewer_offer(base, true));
        assert!(viewer_offer(&format!("{base}{data}"), true));
        assert!(!viewer_offer(&format!("{base}{data}"), false));
        for extra in ["m=audio 9", "m=video 9", "m=application 9 other"] {
            assert!(!viewer_offer(&format!("{base}{extra}"), true));
            assert!(!viewer_offer(&format!("{base}{data}{extra}"), true));
        }
        assert!(!viewer_offer(
            &format!("m=video 9\r\n{data}a=recvonly"),
            true
        ));
    }

    #[test]
    fn reject_non_viewer_offers() {
        for sdp in [
            "garbage",
            "m=video 9\na=recvonly\nm=audio 9",
            "m=video 9\na=sendonly",
        ] {
            assert!(
                accept(
                    "127.0.0.1:1234".parse().unwrap(),
                    sdp,
                    false,
                    false,
                    false,
                    VideoCodec::H264
                )
                .is_err()
            );
        }
    }
}

#[cfg(test)]
mod rtc_smoke {
    use super::*;
    use crate::video::{Quality, Source};
    use str0m::{change::SdpAnswer, media::Direction};

    // The receiver only knows the SDP answer, never a local path to the file.
    #[tokio::test]
    #[ignore = "set SUNRISE_H264_PATH to an inspected Annex B file"]
    async fn udp_round_trip() -> Result<()> {
        str0m::crypto::from_feature_flags().install_process_default();
        round_trip(Source::File, false, true, VideoCodec::H264, false).await?;
        round_trip(Source::File, true, false, VideoCodec::H264, false).await?;
        round_trip(Source::File, true, true, VideoCodec::H264, false).await
    }

    // Check the actual console after an RDP handoff without pairing a test
    // device, serving HTTP, saving the desktop, or injecting input.
    #[cfg(all(windows, feature = "native-nvenc"))]
    #[tokio::test]
    #[ignore = "needs an idle, unlocked, dedicated Sunrise VDD and device access"]
    async fn native_console_round_trip() -> Result<()> {
        crate::session::ready()?;
        sunrise_media_engine::VddSource::wake_sole_output()?;
        crate::session::ready()?;
        let source = Source::configured(crate::Mode::LocalDev { native: true })?;
        str0m::crypto::from_feature_flags().install_process_default();
        round_trip(source, true, true, VideoCodec::H264, false).await
    }

    // Run with the same isolated desktop worker as desktop_video_loopback.
    // Decode the received stream in memory, never save desktop pixels.
    #[cfg(all(windows, feature = "native-nvenc"))]
    #[tokio::test]
    #[ignore = "needs a dedicated Sunrise VDD, matching desktop test worker, NVENC and ffprobe"]
    async fn desktop_web_codecs() -> Result<()> {
        crate::controls::broker::require_standard_host()?;
        crate::controls::initialize()?;
        crate::session::ready()?;
        let source = Source::configured(crate::Mode::Ipv6Desktop(None))?;
        str0m::crypto::from_feature_flags().install_process_default();
        for direct in [false, true] {
            for codec in [VideoCodec::Hevc, VideoCodec::Av1] {
                println!("WebRTC {codec:?}, direct={direct}");
                round_trip(source, true, true, codec, direct).await?;
            }
        }
        Ok(())
    }

    async fn round_trip(
        source: Source,
        immediate: bool,
        supports_delay: bool,
        codec: VideoCodec,
        direct: bool,
    ) -> Result<()> {
        let occupied = UdpSocket::bind("127.0.0.1:0").await?;
        let host =
            crate::app::media_socket(std::net::Ipv4Addr::LOCALHOST, occupied.local_addr()?.port())
                .await?;
        assert_ne!(host.local_addr()?, occupied.local_addr()?);
        let viewer = UdpSocket::bind("127.0.0.1:0").await?;
        let local = viewer.local_addr()?;
        let config = RtcConfig::new().clear_codecs();
        let mut config = match codec {
            VideoCodec::H264 => config.enable_h264(true),
            VideoCodec::Hevc => config.enable_h265(true),
            VideoCodec::Av1 => config.enable_av1(true),
        };
        if supports_delay {
            config = config.set_extension(7, Extension::PlayoutDelay);
        }
        let mut peer = config.build(Instant::now());
        peer.add_local_candidate(Candidate::host(local, "udp")?)
            .unwrap();
        let mut negotiation = peer.sdp_api();
        negotiation.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let (offer, pending) = negotiation.apply().unwrap();
        // Simulate the browser posting before it has gathered candidates.
        let sdp = offer
            .to_sdp_string()
            .lines()
            .filter(|l| !l.starts_with("a=candidate:") && *l != "a=end-of-candidates")
            .map(|s| format!("{s}\r\n"))
            .collect::<String>();
        let (rtc, answer) = accept(host.local_addr()?, &sdp, immediate, false, false, codec)?;
        let negotiated = immediate && supports_delay;
        assert_eq!(
            answer
                .contains("a=extmap:7 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay"),
            negotiated
        );
        peer.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer)?)?;
        // A static desktop only repeats a few frames per second.
        let (quality, count) = if codec != VideoCodec::H264 {
            (
                Quality::Native {
                    mode: crate::modes::Mode::from_id(0).unwrap(),
                    direct,
                    fps: if direct { 120 } else { 60 },
                },
                12,
            )
        } else if source.is_file() {
            (Quality::Local { fps: 60 }, 30)
        } else {
            (Quality::Local { fps: 120 }, 5)
        };
        let network =
            crate::network::Settings::from_headers(&Default::default(), codec != VideoCodec::H264)
                .unwrap();
        let mut stream = Stream::configured(source, quality, network, codec);
        stream.follow_display = true;
        let stats = stream.stats.clone();
        let bytes = tokio::select! {
            result=run(rtc,host,stream,None)=>{result?;bail!("host exited before {count} frames");}
            result=read_frames(peer,viewer,negotiated,count,codec)=>result?,
            _=tokio::time::sleep(Duration::from_secs(8))=>bail!("loopback timeout"),
        };
        if direct {
            #[cfg(all(windows, feature = "native-nvenc"))]
            ensure!(
                matches!(stats.display(),Some(crate::controls::Target::Vdd(out)) if !out.mode().needs_sampling(120)),
                "direct test needs a compatible refresh rate"
            );
            ensure!(
                !stats.desktop_fallback.load(Ordering::Relaxed),
                "unexpected WGC fallback"
            );
        }
        if codec != VideoCodec::H264 {
            use std::{
                io::Write,
                process::{Command, Stdio},
            };
            let mut process = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-f",
                    if codec == VideoCodec::Hevc {
                        "hevc"
                    } else {
                        "obu"
                    },
                    "-count_frames",
                    "-show_entries",
                    "stream=nb_read_frames,width,height,codec_name",
                    "pipe:0",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            process.stdin.take().unwrap().write_all(&bytes)?;
            let output = process.wait_with_output()?;
            let info = String::from_utf8(output.stdout)?;
            println!("{info}");
            ensure!(
                output.status.success()
                    && info.contains(&format!("codec_name={}", codec.name()))
                    && info.lines().any(|l| l == format!("nb_read_frames={count}")),
                "incomplete WebRTC decode"
            );
        } else {
            let report = sunrise_types::annex_b::inspect_h264_annex_b(&bytes);
            assert!(report.parameter_sets_available_by_first_idr && report.idr_frame_count >= 1);
            assert_eq!(report.frame_count, count);
        }
        if source.is_file()
            && let Ok(path) = std::env::var("SUNRISE_WEB_SMOKE_DUMP")
        {
            std::fs::write(path, bytes)?;
        }
        Ok(())
    }

    async fn read_frames(
        mut peer: Rtc,
        viewer: UdpSocket,
        negotiated: bool,
        count: usize,
        codec: VideoCodec,
    ) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut frames = 0;
        let mut buffer = [0u8; 4096];
        while frames < count {
            match peer.poll_output()? {
                Output::Transmit(p) => {
                    viewer.send_to(&p.contents, p.destination).await?;
                }
                Output::Event(Event::MediaData(d)) => {
                    let expected = negotiated.then(|| MediaTime::from_hundredths(0));
                    assert_eq!(d.ext_vals.play_delay_min, expected);
                    assert_eq!(d.ext_vals.play_delay_max, expected);
                    if codec == VideoCodec::Av1 {
                        // RTP omits temporal delimiters. Restore the boundary
                        // between access units for the raw OBU file demuxer.
                        bytes.extend_from_slice(&[0x12, 0]);
                    }
                    bytes.extend_from_slice(&d.data);
                    frames += 1;
                }
                Output::Event(_) => {}
                Output::Timeout(t) => {
                    tokio::select! {
                        received=viewer.recv_from(&mut buffer)=>{
                            let (len,source)=received?;
                            peer.handle_input(Input::Receive(Instant::now(),Receive{
                                source,destination:viewer.local_addr()?,proto:Protocol::Udp,
                                contents:(&buffer[..len]).try_into()?,
                            }))?;
                        }
                        _=tokio::time::sleep_until(t.into())=>peer.handle_input(Input::Timeout(Instant::now()))?,
                    }
                }
            }
        }
        Ok(bytes)
    }
}
