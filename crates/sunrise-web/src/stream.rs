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
use tokio::net::UdpSocket;

fn allowed(local: IpAddr, peer: IpAddr) -> bool {
    if local.is_loopback() {
        return peer.is_loopback();
    }
    matches!(peer,IpAddr::V4(ip) if super::tailnet(ip))
}

pub fn accept(addr: SocketAddr, sdp: &str, immediate: bool) -> Result<(Rtc, String)> {
    let mut descriptions = sdp.lines().filter(|l| l.starts_with("m="));
    ensure!(
        descriptions
            .next()
            .is_some_and(|l| l.starts_with("m=video "))
            && descriptions.next().is_none()
            && sdp.lines().any(|l| l == "a=recvonly"),
        "expected a single receive-only video transceiver"
    );
    let offer = SdpOffer::from_sdp_string(sdp)?;
    let mut config = RtcConfig::new()
        .set_ice_lite(true)
        .clear_codecs()
        .enable_h264(true);
    if immediate {
        // Local preference only. The SDP API negotiates the peer's actual ID.
        config = config.set_extension(5, Extension::PlayoutDelay);
    }
    let mut rtc = config.build(Instant::now());
    rtc.add_local_candidate(Candidate::host(addr, "udp")?)
        .context("unusable WebRTC address")?;
    let answer = rtc.sdp_api().accept_offer(offer)?.to_sdp_string();
    ensure!(
        answer.lines().any(|l| l == "a=sendonly")
            && answer.contains("H264/90000")
            && answer.contains("packetization-mode=1"),
        "no compatible H264 payload"
    );
    Ok((rtc, answer))
}

pub async fn run(mut rtc: Rtc, socket: UdpSocket, source: Stream) -> Result<()> {
    let local = socket.local_addr()?;
    let mut buffer = [0; 4096];
    let start = Instant::now();
    let mut deadline = start + Duration::from_secs(15);
    let mut track = None;
    let mut identified = local.ip().is_loopback();
    let mut feed: Option<Feed> = None;
    while rtc.is_alive() {
        // Drain all RTC output before the next input, including writes.
        let timeout = match rtc.poll_output()? {
            Output::Transmit(pkt) => {
                if allowed(local.ip(), pkt.destination.ip()) {
                    if !identified
                        && rtc.is_connected()
                        && pkt.contents.first().is_some_and(|byte| byte >> 6 == 2)
                    {
                        source.stats.route.identify(pkt.destination.ip());
                        identified = true;
                    }
                    socket.send_to(&pkt.contents, pkt.destination).await?;
                    // Count actual sends, including retransmissions. Exclude
                    // STUN, DTLS and multiplexed RTCP (RFC 5761).
                    if let Some(log) = &source.stats.trial
                        && pkt.contents.len() >= 12
                        && pkt.contents[0] >> 6 == 2
                        && !(192..=223).contains(&pkt.contents[1])
                    {
                        log.sent_rtp();
                    }
                }
                continue;
            }
            Output::Event(event) => {
                match event {
                    Event::MediaAdded(m) => {
                        ensure!(
                            m.kind == MediaKind::Video && m.direction.is_sending(),
                            "invalid direction"
                        );
                        let writer = rtc.writer(m.mid).context("missing outgoing track")?;
                        let pt = writer
                            .payload_params()
                            .find(|p| p.spec().format.packetization_mode == Some(1))
                            .context("H264 mode 1 not negotiated")?
                            .pt();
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
                        source.stats.event("rtc_connected");
                        tracing::info!("WebRTC connected");
                    }
                    Event::KeyframeRequest(_) => {
                        source.stats.request_idr.store(true, Ordering::Relaxed);
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        source.stats.event("ice_disconnected");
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
            source.stats.event(if feed.is_some() {
                "video_timeout"
            } else {
                "rtc_setup_timeout"
            });
            bail!("timeout waiting for ICE, DTLS or video");
        }
        tokio::select! {
            incoming=socket.recv_from(&mut buffer)=>{
                let (n,peer)=incoming?;
                if !allowed(local.ip(),peer.ip()){ continue; }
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
                source.stats.meter.record(frame.timing, frame.ready, u64::from(ticks as u32));
                let mut writer=rtc.writer(mid).context("missing writer")?;
                if immediate {
                    // Request no smoothing, including after an IDR or a lost first packet.
                    let zero = MediaTime::from_hundredths(0);
                    writer = writer.playout_delay(zero, zero);
                }
                writer.write(pt,now,MediaTime::from_90khz(ticks),frame.data)?;
                if let Some(log) = &source.stats.trial {
                    log.submitted();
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
    fn keep_udp_on_selected_network() {
        for (local, remote, ok) in [
            ("127.0.0.1", "127.0.0.1", true),
            ("127.0.0.1", "100.66.0.1", false),
            ("100.66.0.1", "100.125.4.1", true),
            ("100.66.0.1", "127.0.0.1", false),
            ("100.66.0.1", "192.168.1.3", false),
            ("100.66.0.1", "100.128.0.2", false),
        ] {
            assert_eq!(allowed(local.parse().unwrap(), remote.parse().unwrap()), ok);
        }
    }

    #[test]
    fn reject_non_viewer_offers() {
        for sdp in [
            "garbage",
            "m=video 9\na=recvonly\nm=audio 9",
            "m=video 9\na=sendonly",
        ] {
            assert!(accept("127.0.0.1:1234".parse().unwrap(), sdp, false).is_err());
        }
    }
}

#[cfg(test)]
mod rtc_smoke {
    use super::*;
    use str0m::{change::SdpAnswer, media::Direction};

    // The receiver only knows the SDP answer, never a local path to the file.
    #[tokio::test]
    #[ignore = "set SUNRISE_H264_PATH to an inspected Annex B file"]
    async fn udp_round_trip() -> Result<()> {
        str0m::crypto::from_feature_flags().install_process_default();
        round_trip(false, true).await?;
        round_trip(true, false).await?;
        round_trip(true, true).await
    }

    async fn round_trip(immediate: bool, supports_delay: bool) -> Result<()> {
        let occupied = UdpSocket::bind("127.0.0.1:0").await?;
        let host =
            crate::media_socket(std::net::Ipv4Addr::LOCALHOST, occupied.local_addr()?.port())
                .await?;
        assert_ne!(host.local_addr()?, occupied.local_addr()?);
        let viewer = UdpSocket::bind("127.0.0.1:0").await?;
        let local = viewer.local_addr()?;
        let mut config = RtcConfig::new().clear_codecs().enable_h264(true);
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
        let (rtc, answer) = accept(host.local_addr()?, &sdp, immediate)?;
        let negotiated = immediate && supports_delay;
        assert_eq!(
            answer
                .contains("a=extmap:7 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay"),
            negotiated
        );
        peer.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer)?)?;
        tokio::select! {
            result=run(rtc,host,Stream::new(crate::video::Source::File,crate::video::Quality::Game60,None))=>{result?;bail!("host exited before 30 frames");}
            result=read_frames(peer,viewer,negotiated)=>result,
            _=tokio::time::sleep(Duration::from_secs(8))=>bail!("loopback timeout"),
        }
    }

    async fn read_frames(mut peer: Rtc, viewer: UdpSocket, negotiated: bool) -> Result<()> {
        let mut bytes = Vec::new();
        let mut frames = 0;
        let mut buffer = [0u8; 4096];
        while frames < 30 {
            match peer.poll_output()? {
                Output::Transmit(p) => {
                    viewer.send_to(&p.contents, p.destination).await?;
                }
                Output::Event(Event::MediaData(d)) => {
                    let expected = negotiated.then(|| MediaTime::from_hundredths(0));
                    assert_eq!(d.ext_vals.play_delay_min, expected);
                    assert_eq!(d.ext_vals.play_delay_max, expected);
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
        let report = crate::media::inspect_h264_annex_b(&bytes);
        assert!(report.parameter_sets_available_by_first_idr && report.idr_frame_count >= 1);
        assert_eq!(report.frame_count, 30);
        println!(
            "received {} H.264 frames after WebRTC depacketization, {} bytes",
            report.frame_count,
            bytes.len()
        );
        if let Ok(path) = std::env::var("SUNRISE_WEB_SMOKE_DUMP") {
            std::fs::write(path, bytes)?;
        }
        Ok(())
    }
}
