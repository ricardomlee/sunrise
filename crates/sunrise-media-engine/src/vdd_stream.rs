//! Private buffered IOCTL v2. One consumer, at most one completed access
//! unit. Never overwrite a reference picture, even for a refresh request.
use crate::bitstream;
use anyhow::{Context, Result, ensure};
use std::sync::Mutex;
use sunrise_types::VideoCodec;

pub const START: u32 = 1;
pub const READ: u32 = 2;
pub const STOP: u32 = 3;
pub const HEADER: usize = 32;
pub const LIMIT: usize = HEADER + 256 * 1024;

#[derive(Clone, Copy)]
pub struct Ticket {
    pub codec: VideoCodec,
    pub generation: u32,
    pub fps: u32,
    // Zero preserves the original 60/120 device gate and wire format.
    pub sample_hz: u32,
    pub bitrate: u32,
    pub refresh: bool,
}

impl Ticket {
    // Bit 0 is the original refresh request. Legacy drivers reject
    // any other bits before opening a lease. Never reinterpret them as IDR.
    pub fn flags(self) -> u32 {
        (self.sample_hz << 8) | (self.codec.wire_id() << 1) | u32::from(self.refresh)
    }

    pub fn from_request([_, generation, fps, bitrate, flags]: [u32; 5]) -> Option<Self> {
        Some(Self {
            codec: VideoCodec::from_wire_id((flags & 255) >> 1)?,
            sample_hz: flags >> 8,
            generation,
            fps,
            bitrate,
            refresh: flags & 1 != 0,
        })
    }

    pub fn validate(self) -> Result<()> {
        let max = match self.fps {
            60 => 24_000_000,
            120 => 45_000_000,
            _ => anyhow::bail!("unsupported VDD rate"),
        };
        ensure!(
            self.sample_hz == 0
                || (crate::modes::RATES.contains(&self.sample_hz)
                    && self.sample_hz > self.fps
                    && self.sample_hz % self.fps != 0),
            "invalid VDD sampling ratio"
        );
        ensure!(
            (2_000_000..=max).contains(&self.bitrate),
            "invalid VDD bitrate"
        );
        Ok(())
    }
}

pub struct Picture {
    pub sequence: u32,
    pub sampled: u64, // QPC in 100 ns units. Zero denotes a heartbeat.
    pub encode_us: u32,
    pub capture_us: u32,
    pub data: Vec<u8>,
}

struct Lease {
    desired: Ticket,
    ready: Option<Picture>,
}

#[derive(Default)]
pub struct Bridge(Mutex<Option<Lease>>);

impl Bridge {
    // Called on the control thread. The WDF shim checks the file owner.
    pub fn exchange(&self, action: u32, ticket: Ticket, out: &mut [u8]) -> Result<usize> {
        ensure!(out.len() == LIMIT, "wrong VDD buffer size");
        ticket.validate()?;
        let mut state = self.0.lock().unwrap();
        let frame = match action {
            START => {
                ensure!(state.is_none(), "stream already open");
                *state = Some(Lease {
                    desired: Ticket {
                        refresh: true,
                        ..ticket
                    },
                    ready: None,
                });
                None
            }
            READ | STOP => {
                let lease = state.as_mut().context("VDD is closed")?;
                ensure!(
                    lease.desired.generation == ticket.generation
                        && lease.desired.fps == ticket.fps
                        && lease.desired.sample_hz == ticket.sample_hz
                        && lease.desired.codec == ticket.codec,
                    "stale stream"
                );
                if action == STOP {
                    *state = None;
                    None
                } else {
                    lease.desired.bitrate = ticket.bitrate;
                    lease.desired.refresh |= ticket.refresh;
                    lease.ready.take()
                }
            }
            _ => anyhow::bail!("unknown VDD operation"),
        };
        drop(state);
        encode_reply(out, ticket.generation, ticket.codec, frame.as_ref())
    }

    pub fn cancel(&self) {
        *self.0.lock().unwrap() = None;
    }

    // The sole producer consumes refresh only after admission. No GPU
    // work or waiting for the client while holding the lock.
    pub fn current(&self) -> Option<Ticket> {
        self.0.lock().unwrap().as_ref().map(|s| s.desired)
    }

    pub fn ticket(&self, generation: u32, has_picture: bool, due: bool) -> Option<Ticket> {
        let mut state = self.0.lock().unwrap();
        let lease = state.as_mut()?;
        if lease.desired.generation != generation
            || lease.ready.is_some()
            || !has_picture
            || !(due || lease.desired.refresh)
        {
            return None;
        }
        let ticket = lease.desired;
        lease.desired.refresh = false;
        Some(ticket)
    }

    pub fn publish(&self, generation: u32, frame: Picture) -> Result<()> {
        ensure!(
            !frame.data.is_empty() && frame.data.len() <= LIMIT - HEADER,
            "invalid VDD picture size"
        );
        let mut state = self.0.lock().unwrap();
        if let Some(lease) = state
            .as_mut()
            .filter(|s| s.desired.generation == generation)
        {
            ensure!(lease.ready.is_none(), "unread VDD frame");
            lease.ready = Some(frame);
        }
        Ok(())
    }
}

// Tag even empty START replies. A legacy H.264 acknowledgement must
// never be accepted on a connection negotiated for AV1 or HEVC.
fn reply_tag(codec: VideoCodec) -> u32 {
    2 | (codec.wire_id() << 16)
}

fn encode_reply(
    out: &mut [u8],
    generation: u32,
    codec: VideoCodec,
    frame: Option<&Picture>,
) -> Result<usize> {
    out[..HEADER].fill(0);
    out[..4].copy_from_slice(&reply_tag(codec).to_le_bytes());
    out[4..8].copy_from_slice(&generation.to_le_bytes());
    let Some(pic) = frame else { return Ok(HEADER) };
    let n = pic.data.len();
    ensure!((1..=LIMIT - HEADER).contains(&n), "oversize VDD frame");
    out[8..12].copy_from_slice(&pic.sequence.to_le_bytes());
    out[12..16].copy_from_slice(&(n as u32).to_le_bytes());
    out[16..24].copy_from_slice(&pic.sampled.to_le_bytes());
    out[24..28].copy_from_slice(&pic.encode_us.to_le_bytes());
    out[28..32].copy_from_slice(&pic.capture_us.to_le_bytes());
    out[HEADER..HEADER + n].copy_from_slice(&pic.data);
    Ok(HEADER + n)
}

pub fn decode_reply(
    buf: &[u8],
    generation: u32,
    expected: u32,
    codec: VideoCodec,
) -> Result<Option<Picture>> {
    ensure!(
        (HEADER..=LIMIT).contains(&buf.len()),
        "bad VDD reply length"
    );
    let word = |i: usize| u32::from_le_bytes(buf[i..i + 4].try_into().unwrap());
    ensure!(
        word(0) == reply_tag(codec)
            && word(4) == generation
            && word(12) as usize == buf.len() - HEADER,
        "wrong VDD stream or length"
    );
    if buf.len() == HEADER {
        ensure!(buf[8..].iter().all(|b| *b == 0), "invalid pending frame");
        return Ok(None);
    }
    ensure!(word(8) == expected, "VDD sequence gap");
    bitstream::validate_web(&buf[HEADER..], expected == 0, codec)?;
    Ok(Some(Picture {
        sequence: expected,
        sampled: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
        encode_us: word(24),
        capture_us: word(28),
        data: buf[HEADER..].to_vec(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: Ticket = Ticket {
        sample_hz: 0,
        codec: VideoCodec::H264,
        generation: 7,
        fps: 120,
        bitrate: 45_000_000,
        refresh: false,
    };
    fn frame() -> Picture {
        Picture {
            sequence: 0,
            sampled: 42,
            encode_us: 2300,
            capture_us: 20,
            data: vec![0, 0, 1, 7, 0, 0, 1, 8, 0, 0, 1, 5, 0x88, 1],
        }
    }

    #[test]
    fn sampling_rate_is_validated_and_bound_to_the_lease() {
        let mut buf = vec![0; LIMIT];
        let bridge = Bridge::default();
        for hz in [60, 75, 120, 143, 166, 255, 256, 0xff_ffff] {
            let t = Ticket::from_request([START, 7, 120, T.bitrate, hz << 8]).unwrap();
            assert!(bridge.exchange(START, t, &mut buf).is_err());
        }
        for codec in [VideoCodec::H264, VideoCodec::Av1, VideoCodec::Hevc] {
            let t = Ticket {
                sample_hz: 165,
                codec,
                ..T
            };
            let req = Ticket::from_request([START, 7, 120, T.bitrate, t.flags()]).unwrap();
            assert_eq!((req.sample_hz, req.codec), (165, codec));
            bridge.exchange(START, req, &mut buf).unwrap();
            let other = Ticket {
                sample_hz: 144,
                ..t
            };
            assert!(bridge.exchange(READ, other, &mut buf).is_err());
            assert!(bridge.exchange(STOP, other, &mut buf).is_err());
            bridge.exchange(STOP, t, &mut buf).unwrap();
        }
    }

    #[test]
    fn codec_is_bound_to_lease_and_acknowledged_even_without_a_picture() {
        let mut buf = vec![0; LIMIT];
        for codec in [VideoCodec::H264, VideoCodec::Av1, VideoCodec::Hevc] {
            let bridge = Bridge::default();
            let t = Ticket { codec, ..T };
            for refresh in [false, true] {
                let flags = Ticket { refresh, ..t }.flags();
                let parsed = Ticket::from_request([START, 7, 120, 45_000_000, flags]).unwrap();
                assert_eq!((parsed.codec, parsed.refresh), (codec, refresh));
                if codec == VideoCodec::H264 {
                    assert_eq!(flags, u32::from(refresh));
                }
            }
            let n = bridge.exchange(START, t, &mut buf).unwrap();
            assert!(decode_reply(&buf[..n], 7, 0, codec).unwrap().is_none());
            for other in [VideoCodec::H264, VideoCodec::Av1, VideoCodec::Hevc] {
                if other == codec {
                    continue;
                }
                assert!(decode_reply(&buf[..n], 7, 0, other).is_err());
                for action in [READ, STOP] {
                    assert!(
                        bridge
                            .exchange(action, Ticket { codec: other, ..t }, &mut buf)
                            .is_err()
                    );
                }
            }
            let mut pic = frame();
            if codec == VideoCodec::Av1 {
                pic.data = vec![0x0a, 1, 1, 0x32, 1, 0];
            }
            if codec == VideoCodec::Hevc {
                pic.data = [32, 33, 34, 19]
                    .into_iter()
                    .flat_map(|kind| [0, 0, 1, kind << 1, 1, 128])
                    .collect();
            }
            bridge.publish(7, pic).unwrap();
            let n = bridge.exchange(READ, t, &mut buf).unwrap();
            assert!(decode_reply(&buf[..n], 7, 0, codec).unwrap().is_some());
            bridge.exchange(STOP, t, &mut buf).unwrap();
        }
        for flags in [6, 7, 8, u32::MAX] {
            assert!(Ticket::from_request([START, 7, 120, 45_000_000, flags]).is_none());
        }
    }

    #[test]
    fn backpressure_retains_first_picture_and_next_refresh() {
        let bridge = Bridge::default();
        let mut buf = vec![0; LIMIT];
        bridge.exchange(START, T, &mut buf).unwrap();
        assert!(bridge.exchange(START, T, &mut buf).is_err());
        assert!(bridge.ticket(7, false, true).is_none());
        assert!(
            bridge
                .ticket(bridge.current().unwrap().generation, true, false)
                .unwrap()
                .refresh
        );
        bridge.publish(7, frame()).unwrap();
        assert!(bridge.ticket(7, true, true).is_none());
        assert!(bridge.publish(7, frame()).is_err());
        let n = bridge
            .exchange(
                READ,
                Ticket {
                    refresh: true,
                    bitrate: 8_000_000,
                    ..T
                },
                &mut buf,
            )
            .unwrap();
        let p = decode_reply(&buf[..n], 7, 0, T.codec).unwrap().unwrap();
        assert_eq!((p.sampled, p.encode_us, p.data), (42, 2300, frame().data));
        let next = bridge.ticket(7, true, false).unwrap();
        assert!(next.refresh && next.bitrate == 8_000_000);
        bridge.exchange(STOP, T, &mut buf).unwrap();
        assert!(bridge.exchange(READ, T, &mut buf).is_err());
    }

    #[test]
    fn reconnect_abandons_old_inflight_output_and_rejects_stale_reads() {
        let bridge = Bridge::default();
        let mut buf = vec![0; LIMIT];
        bridge.exchange(START, T, &mut buf).unwrap();
        let old = bridge.ticket(7, true, true).unwrap();
        bridge.cancel();
        let new = Ticket { generation: 8, ..T };
        bridge.exchange(START, new, &mut buf).unwrap();
        bridge.publish(old.generation, frame()).unwrap();
        assert!(bridge.exchange(READ, T, &mut buf).is_err());
        let n = bridge.exchange(READ, new, &mut buf).unwrap();
        assert!(decode_reply(&buf[..n], 8, 0, T.codec).unwrap().is_none());
        assert!(
            bridge
                .ticket(bridge.current().unwrap().generation, true, false)
                .unwrap()
                .refresh
        );
    }

    #[test]
    fn only_complete_bounded_pictures_in_sequence() {
        let mut buf = vec![0; LIMIT];
        let n = encode_reply(&mut buf, 7, T.codec, Some(&frame())).unwrap();
        for i in 0..n {
            assert!(decode_reply(&buf[..i], 7, 0, T.codec).is_err());
        }
        assert!(decode_reply(&buf[..n], 8, 0, T.codec).is_err());
        assert!(decode_reply(&buf[..n], 7, 1, T.codec).is_err());
        buf[HEADER + 11] = 1;
        assert!(decode_reply(&buf[..n], 7, 0, T.codec).is_err());
        assert!(Ticket { fps: 60, ..T }.validate().is_err());
        assert!(Ticket { bitrate: 1, ..T }.validate().is_err());
        assert!(Ticket { fps: 0, ..T }.validate().is_err());
    }
}
