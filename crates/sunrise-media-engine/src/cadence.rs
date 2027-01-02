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

// Used only for a faster display without an integral sampling ratio.
// Keep a QPC deadline independent of encode completion. Round each
// target to its nearest display arrival without sleeping in the IddCx pump.
#[derive(Default)]
pub struct Sampling {
    next: u64,
}

impl Sampling {
    pub fn due(&self, now: u64, sampled: u64, hz: u32) -> bool {
        let interval = SECOND / u64::from(hz);
        // Pending polls between real surfaces must not consume an early
        // sample. Deliver a final isolated update if the compositor went idle.
        sampled.saturating_add(interval / 2) >= self.next
            || (now >= self.next && now.saturating_sub(sampled) >= interval + SECOND / 500)
    }

    pub fn admitted(&mut self, now: u64, fps: u32, refresh: bool) {
        let period = SECOND / u64::from(fps);
        // A late reader, idle desktop or new IDR starts a fresh cadence.
        // No catch-up burst and no advance on a full encoded slot.
        let base = if refresh || self.next == 0 || now.saturating_sub(self.next) >= period {
            now
        } else {
            self.next
        };
        self.next = base.saturating_add(period);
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
    fn fractional_rates_follow_the_display_without_discarding_coded_frames() {
        for (hz, fps) in [
            (75, 60),
            (90, 60),
            (144, 60),
            (165, 60),
            (144, 120),
            (165, 120),
        ] {
            let mut gate = Sampling::default();
            let mut count = 0;
            let mut prev = None;
            for i in 0..hz * 60 {
                let now =
                    SECOND + u64::from(i) * SECOND / u64::from(hz) + (u64::from(i) * 4373 % 8500);
                if gate.due(now, now, hz) {
                    if let Some(p) = prev {
                        assert!((hz / fps..=hz.div_ceil(fps)).contains(&(i - p)));
                    }
                    gate.admitted(now, fps, false);
                    prev = Some(i);
                    count += 1;
                } else {
                    assert!(!gate.due(now + SECOND / 200, now, hz));
                }
            }
            assert_eq!(count, fps * 60);
        }
    }

    #[test]
    fn sampling_releases_a_final_change_and_never_replays_a_pause() {
        let mut gate = Sampling::default();
        gate.admitted(0, 60, true);
        let early = SECOND / 165;
        assert!(!gate.due(early, early, 165));
        assert!(gate.due(SECOND / 40, early, 165));
        gate.admitted(SECOND, 60, false);
        assert!(!gate.due(SECOND + early, SECOND + early, 165));
        gate.admitted(SECOND + early, 60, true);
        assert!(!gate.due(SECOND + early * 2, SECOND + early * 2, 165));
    }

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
