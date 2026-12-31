use crate::metrics::{allocations, distribution};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{hint::black_box, time::Instant};

// Three- and four-byte Annex B prefixes. Do not scan the rest of an IDR
// once we have its NAL header.
fn headers(data: &[u8]) -> impl Iterator<Item = (usize, u8)> + '_ {
    data.windows(4)
        .enumerate()
        .filter(|(_, w)| w[..3] == [0, 0, 1])
        .map(move |(i, w)| (if i > 0 && data[i - 1] == 0 { i - 1 } else { i }, w[3] & 31))
}

pub fn validate_first(data: &[u8]) -> Result<()> {
    let (mut sps, mut pps) = (false, false);
    for (_, kind) in headers(data) {
        match kind {
            7 => sps = true,
            8 => pps = true,
            5 if sps && pps => return Ok(()),
            1..=5 => break,
            _ => {}
        }
    }
    anyhow::bail!("expected Annex B SPS and PPS before first IDR")
}

// Same sink for the synchronous and asynchronous encoders. No packet
// may escape the lock. A transport retaining a packet needs its own storage.
pub fn consume(data: &[u8], copy: bool) -> usize {
    if copy {
        let packet = black_box(data.to_vec());
        black_box(packet.as_slice()).len()
    } else {
        black_box(data).len()
    }
}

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
    validate_first(units[0])?;
    for unit in &units {
        ensure!(
            headers(unit).any(|(_, k)| matches!(k, 1 | 5)),
            "empty access unit"
        );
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
    fn first_picture_needs_parameter_sets_before_idr() {
        validate_first(&[0, 0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 1, 0x65, 1]).unwrap();
        assert!(validate_first(&[0, 0, 1, 5, 0, 0, 1, 7, 0, 0, 1, 8]).is_err());
        assert!(validate_first(&[0, 0, 1, 7, 0, 0, 1, 8, 0, 0, 1, 1]).is_err());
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
