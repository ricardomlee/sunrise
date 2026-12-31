//! A fixed number of 120 Hz opportunities, independent of encoder speed.
//! A missed period never turns into a burst of stale frames.
use crate::{
    cadence::{HZ, SECOND, WINDOW, over_budget, tick},
    metrics::{self, Frame, distribution},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub const SLOTS: u64 = WINDOW * HZ / SECOND;

#[derive(Default)]
pub struct Schedule {
    next: u64,
    missed: u64,
    busy: u64,
}

impl Schedule {
    pub fn next(&self) -> Option<u64> {
        (self.next < SLOTS).then(|| tick(self.next))
    }

    // Return the newest due slot, or discard it if both lanes are busy.
    pub fn take(&mut self, elapsed: u64, busy: bool) -> Option<u64> {
        if elapsed < self.next()? {
            return None;
        }
        // tick(n) rounds down, so floor(elapsed * HZ / SECOND) can be one
        // period behind exactly on a fractional boundary.
        let slot = ((elapsed.min(WINDOW) + 1) * HZ - 1) / SECOND;
        self.missed += slot - self.next;
        self.next = slot;
        if slot == SLOTS {
            return None;
        }
        self.next += 1;
        if busy {
            self.busy += 1;
            None
        } else {
            Some(tick(slot))
        }
    }

    pub fn report(&self, frames: &[Frame], epoch: u64, depth: usize) -> Result<Value> {
        ensure!(
            self.next == SLOTS && self.busy + self.missed + frames.len() as u64 == SLOTS,
            "incomplete pacing window"
        );
        let base = metrics::summary(frames)?;
        // source = scheduled time, acquired = start of production, ready =
        // consumer holds the keyed mutex. All values share one QPC clock.
        ensure!(
            frames
                .iter()
                .all(|f| f.source >= epoch && f.source < epoch + WINDOW && f.source <= f.acquired),
            "invalid source clock"
        );
        ensure!(
            frames
                .windows(depth + 1)
                .all(|p| p[0].released <= p[depth].acquired),
            "outstanding credit exceeded"
        );
        let overlap = frames
            .windows(2)
            .filter(|p| p[1].acquired < p[0].released)
            .count();
        let ms = |f: fn(&Frame) -> u64| distribution(frames.iter().map(f).collect(), 10_000.);
        let elapsed = WINDOW.max(frames.last().unwrap().released - epoch);
        Ok(json!({
            "slots": SLOTS, "frames": frames.len(), "bytes":base["bytes"],
            "window_fps":frames.len() as f64 * SECOND as f64 / elapsed as f64,
            "elapsed_ms":elapsed as f64 / 10_000.,
            "timer_skips": self.missed, "busy_skips": self.busy,
            "overlap_frames": overlap,
            "service_over_budget": frames.iter().filter(|f|over_budget(f.released-f.acquired)).count(),
            "deadline_misses": frames.iter().filter(|f|over_budget(f.released-f.source)).count(),
            "ms":{
                "start_lag":base["ms"]["source_to_acquire"],
                "producer_to_submit":ms(|f|f.submitted-f.acquired),
                "submit_to_lock":base["ms"]["submit_to_lock"],
                "producer_to_bitstream":base["ms"]["acquire_to_bitstream"],
                "producer_to_return":ms(|f|f.released-f.acquired),
                "scheduled_to_return":ms(|f|f.released-f.source),
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fixed_offscreen_modes_and_an_absolute_decoder() {
        let parse = |s: &str| crate::Trial::parse(s.split_whitespace().map(String::from));
        for (mode, depth) in [("serial", 1), ("async1", 1), ("async2", 2)] {
            let t = parse(mode).unwrap();
            assert_eq!((t.mode, t.depth, t.verify), (mode, depth, None));
        }
        for args in [
            "",
            "async",
            "async3",
            "serial --source dxgi",
            "async1 --verify-ffmpeg ffmpeg",
            "async2 --depth 4",
        ] {
            assert!(parse(args).is_err());
        }
    }

    #[test]
    fn fractional_boundaries_and_missing_intervals_do_not_replay_work() {
        let mut s = Schedule::default();
        for slot in 0..SLOTS {
            assert_eq!(s.next(), Some(tick(slot)));
            assert_eq!(s.take(tick(slot), false), Some(tick(slot)));
            assert!(s.take(tick(slot), false).is_none());
        }
        assert_eq!((s.next(), s.missed, s.busy), (None, 0, 0));
        let mut s = Schedule::default();
        assert_eq!(s.take(tick(3), false), Some(tick(3)));
        assert_eq!(s.take(tick(4), true), None);
        assert_eq!(s.take(tick(5) - 1, false), None);
        assert_eq!(s.take(u64::MAX, false), None);
        assert_eq!((s.next(), s.missed, s.busy), (None, SLOTS - 2, 1));
    }

    #[test]
    fn drain_counts_final_frame_and_separates_waiting_from_work() {
        let mut s = Schedule::default();
        let epoch = 1_000_000;
        let mut frames = Vec::new();
        for i in 0..SLOTS {
            let source = epoch + s.take(tick(i), false).unwrap();
            let t = source + 1_000;
            frames.push(Frame {
                source,
                acquired: t,
                ready: t + 500,
                submitted: t + 1_000,
                locked: t + 29_000,
                released: t + 30_000,
                bytes: 1,
                hw_status: 0,
            });
        }
        let last = frames.len() - 1;
        frames[last - 1].released = frames[last - 1].acquired + 90_000;
        frames[last].released = frames[last].acquired + 83_000;
        let r = s.report(&frames, epoch, 2).unwrap();
        assert_eq!(r["service_over_budget"], 1);
        assert_eq!(r["deadline_misses"], 2);
        assert_eq!(r["overlap_frames"], 1);
        assert!(r["window_fps"].as_f64().unwrap() < 120.);
        assert!(s.report(&frames, epoch, 1).is_err());
        assert!(s.report(&frames[..last], epoch, 2).is_err());
    }
}
