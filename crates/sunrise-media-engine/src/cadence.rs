//! Local QPC intervals in 100 ns units. Never count repeated desktop IDs.
use anyhow::{Result, ensure};
#[cfg(any(test, feature = "bench"))]
pub const HZ: u64 = 120;
pub const SECOND: u64 = 10_000_000;
#[cfg(any(test, feature = "bench"))]
pub const WINDOW: u64 = 6 * SECOND;
#[cfg(any(test, feature = "bench"))]
pub const WARMUP: u32 = 8;
#[cfg(any(test, feature = "bench"))]
pub const LIMIT: usize = 1200;

#[derive(Default)]
pub struct Sequence {
    last: Option<u32>,
    pub repeats: u32,
    pub gaps: u64,
}
impl Sequence {
    pub fn observe(&mut self, id: u32) -> Result<bool> {
        if let Some(previous) = self.last {
            let delta = id.wrapping_sub(previous);
            if delta == 0 {
                self.repeats += 1;
                return Ok(false);
            }
            ensure!(delta <= i32::MAX as u32, "presentation counter reversed");
            self.gaps += u64::from(delta - 1);
        }
        self.last = Some(id);
        Ok(true)
    }
}

// Integer deadlines avoid cumulative rounding. Missed periods are skipped.
#[cfg(any(test, feature = "bench"))]
pub fn tick(n: u64) -> u64 {
    n * SECOND / HZ
}
#[cfg(any(test, feature = "bench"))]
pub fn next_tick(n: u64, elapsed: u64) -> u64 {
    (n + 1).max(((elapsed + 1) * HZ).div_ceil(SECOND))
}
#[cfg(any(test, feature = "bench"))]
pub fn over_budget(ticks: u64) -> bool {
    ticks * HZ > SECOND
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_sequence_distinguishes_repeat_gap_wrap_and_reset() {
        let mut ids = Sequence::default();
        for n in [u32::MAX - 1, u32::MAX, 0] {
            assert!(ids.observe(n).unwrap());
        }
        assert!(!ids.observe(0).unwrap());
        assert!(ids.observe(3).unwrap());
        assert_eq!((ids.repeats, ids.gaps), (1, 2));
        assert!(ids.observe(2).is_err());
    }
    #[test]
    fn deadlines_skip_late_slots_without_accumulating_error() {
        assert_eq!(tick(720), WINDOW);
        assert_eq!(next_tick(3, tick(3) + 20_000), 4);
        assert_eq!(next_tick(3, tick(5)), 6);
        assert!(!over_budget(83_333));
        assert!(over_budget(83_334));
        const {
            assert!(WARMUP > 0);
        }
        assert!(LIMIT as u64 > WINDOW * HZ / SECOND);
    }
}
