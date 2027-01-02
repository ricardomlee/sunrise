#[cfg(any(test, feature = "bench"))]
use crate::metrics::{allocations, distribution};
use anyhow::{Result, ensure};
#[cfg(any(test, feature = "bench"))]
use serde_json::json;
#[cfg(any(test, feature = "bench"))]
use std::{hint::black_box, time::Instant};

// Three- and four-byte Annex B prefixes. Do not scan the rest of an IDR
// once we have its NAL header.
fn headers(data: &[u8]) -> impl Iterator<Item = (usize, u8)> + '_ {
    data.windows(4)
        .enumerate()
        .filter(|(_, w)| w[..3] == [0, 0, 1])
        .map(move |(i, w)| (if i > 0 && data[i - 1] == 0 { i - 1 } else { i }, w[3] & 31))
}

pub fn validate_picture(data: &[u8], first: bool) -> Result<()> {
    ensure!(
        data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]),
        "missing Annex B prefix"
    );
    let (mut sps, mut pps) = (false, false);
    for (offset, kind) in headers(data) {
        match kind {
            7 => sps = true,
            8 => pps = true,
            1 | 5 => {
                ensure!(
                    !first || (kind == 5 && sps && pps),
                    "expected SPS and PPS before first IDR"
                );
                let header = offset + if data[offset + 2] == 1 { 3 } else { 4 };
                ensure!(
                    data[header] & 0x80 == 0 && data.len() > header + 2,
                    "invalid or truncated H.264 picture"
                );
                // The first slice starts at macroblock zero (ue(v) code 1).
                ensure!(data[header + 1] & 0x80 != 0, "missing first slice");
                return Ok(());
            }
            1..=5 => break,
            _ => {}
        }
    }
    anyhow::bail!("missing H.264 picture")
}

#[cfg(any(windows, test))]
pub fn validate_web(data: &[u8], first: bool, codec: sunrise_types::VideoCodec) -> Result<()> {
    use sunrise_types::VideoCodec::*;
    match codec {
        H264 => validate_picture(data, first),
        Hevc => {
            ensure!(
                data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]),
                "missing HEVC start code"
            );
            let mut parameters = 0u8;
            for (i, nal) in data
                .windows(6)
                .enumerate()
                .filter(|(_, w)| w[..3] == [0, 0, 1])
            {
                ensure!(
                    nal[3] & 128 == 0 && nal[4] & 7 != 0,
                    "invalid HEVC NAL at {i}"
                );
                let kind = (nal[3] >> 1) & 63;
                match kind {
                    32..=34 => parameters |= 1 << (kind - 32),
                    0..=31 => {
                        ensure!(nal[5] & 128 != 0, "missing first HEVC slice");
                        ensure!(
                            !first || (parameters == 7 && matches!(kind, 19 | 20)),
                            "missing HEVC headers or IDR"
                        );
                        return Ok(());
                    }
                    _ => {}
                }
            }
            anyhow::bail!("missing HEVC picture")
        }
        Av1 => {
            let mut bytes = data;
            let mut sequence = false;
            let mut frame = false;
            while let Some(&header) = bytes.first() {
                ensure!(header & 0x83 == 2, "invalid or unsized AV1 OBU");
                bytes = bytes
                    .get(1 + usize::from(header & 4 != 0)..)
                    .ok_or_else(|| anyhow::anyhow!("short AV1 extension"))?;
                let mut len = 0u64;
                for shift in (0..56).step_by(7) {
                    let Some((&b, rest)) = bytes.split_first() else {
                        anyhow::bail!("short AV1 length")
                    };
                    bytes = rest;
                    len |= u64::from(b & 127) << shift;
                    if b & 128 == 0 {
                        break;
                    }
                    ensure!(shift < 49, "AV1 length overflow");
                }
                ensure!(len <= bytes.len() as u64, "truncated AV1 OBU");
                match (header >> 3) & 15 {
                    1 if len > 0 => sequence = true,
                    3 | 6 if len > 0 => {
                        ensure!(
                            !first || (sequence && bytes[0] & 0xe0 == 0),
                            "missing AV1 sequence or keyframe"
                        );
                        frame = true;
                    }
                    _ => {}
                }
                bytes = &bytes[len as usize..];
            }
            ensure!(frame, "missing AV1 picture");
            Ok(())
        }
    }
}

// Same sink for the synchronous and asynchronous encoders. No packet
// may escape the lock. A transport retaining a packet needs its own storage.
#[cfg(any(test, feature = "bench"))]
pub fn consume(data: &[u8], copy: bool) -> usize {
    if copy {
        let packet = black_box(data.to_vec());
        black_box(packet.as_slice()).len()
    } else {
        black_box(data).len()
    }
}

#[cfg(any(test, feature = "bench"))]
pub fn replay(data: &[u8], warmup: usize, frames: usize) -> Result<()> {
    let mut offsets: Vec<_> = headers(data)
        .filter_map(|(i, k)| (k == 9).then_some(i))
        .collect();
    ensure!(
        offsets.first() == Some(&0),
        "replay expects Annex B with access unit delimiters"
    );
    offsets.push(data.len());
    let units: Vec<_> = offsets.windows(2).map(|w| &data[w[0]..w[1]]).collect();
    for (i, unit) in units.iter().enumerate() {
        validate_picture(unit, i == 0)?;
    }
    for copy in [true, false] {
        for i in 0..warmup {
            consume(units[i % units.len()], copy);
        }
        let mut samples = Vec::with_capacity(frames);
        let before = allocations();
        let mut bytes = 0_u64;
        for i in 0..frames {
            let unit = black_box(units[i % units.len()]);
            let t = Instant::now();
            bytes += consume(unit, copy) as u64;
            samples.push(t.elapsed().as_nanos() as u64);
        }
        let allocs = allocations() - before;
        println!(
            "{}",
            json!({"benchmark":"cpu_replay_only","mode":if copy {"copy"} else {"borrow"},
            "units_in_file":units.len(),"frames":frames,"bytes":bytes,
            "rust_allocations":allocs,"copied_bytes":if copy {bytes} else {0},
            "consume_ns":distribution(samples,1.)})
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn web_keyframes_require_headers_and_complete_units() {
        use sunrise_types::VideoCodec::{Av1, Hevc};
        let mut obu = [0x12, 0, 0x0a, 1, 1, 0x32, 1, 0];
        assert!(validate_web(&obu, true, Av1).is_ok());
        assert!(validate_web(&obu[5..], true, Av1).is_err());
        obu[7] = 0x30;
        assert!(validate_web(&obu, true, Av1).is_err());
        assert!(validate_web(&obu[5..], false, Av1).is_ok());
        for bytes in [&obu[..7], &[0x36], &[0x32, 0x80], &[0x32, 0xff, 0x7f]] {
            assert!(validate_web(bytes, false, Av1).is_err());
        }
        let mut nal = vec![];
        for kind in [32, 33, 34, 19] {
            nal.extend_from_slice(&[0, 0, 1, kind << 1, 1, 128]);
        }
        assert!(validate_web(&nal, true, Hevc).is_ok());
        assert!(validate_web(&nal[6..], true, Hevc).is_err());
        nal[21] = 2;
        assert!(validate_web(&nal, true, Hevc).is_err());
        assert!(validate_web(&nal[18..], false, Hevc).is_ok());
        assert!(validate_web(&nal[..23], false, Hevc).is_err());
    }

    #[test]
    fn first_picture_needs_parameter_sets_before_idr() {
        validate_picture(
            &[0, 0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 1, 0x65, 0x88, 2],
            true,
        )
        .unwrap();
        assert!(validate_picture(&[0, 0, 1, 5, 0, 0, 1, 7, 0, 0, 1, 8], true).is_err());
        assert!(validate_picture(&[0, 0, 1, 7, 0, 0, 1, 8, 0, 0, 1, 1], true).is_err());
    }
    #[test]
    fn accepts_sliced_picture_and_rejects_damaged_output() {
        validate_picture(&[0, 0, 1, 0x41, 0x9a, 2, 0, 0, 1, 0x41, 0x1, 3], false).unwrap();
        for bad in [
            &[0, 0, 1, 0x41][..],
            &[0, 0, 1, 0x41, 3, 2],
            &[0, 0, 1, 0xc1, 0x80, 2],
            &[0, 0, 1, 7],
        ] {
            assert!(validate_picture(bad, false).is_err());
        }
    }
    #[test]
    fn borrowed_sink_has_no_rust_heap_allocation() {
        let input = &[9u8; 1234];
        let before = allocations();
        assert_eq!(consume(input, false), input.len());
        assert_eq!(allocations(), before);
        assert_eq!(consume(input, true), input.len());
        assert_eq!(allocations(), before + 1);
    }
    #[test]
    fn rejects_missing_or_empty_units() {
        assert!(replay(&[0, 0, 1, 5], 0, 3).is_err());
        assert!(replay(&[0, 0, 0, 1, 9], 0, 3).is_err());
    }
}
