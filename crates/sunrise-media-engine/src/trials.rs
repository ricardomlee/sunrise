//! A fixed number of submission opportunities, independent of encoder speed.
//! A missed period never turns into a burst of stale frames.
use crate::{
    cadence::{SECOND, WINDOW},
    metrics::{self, Frame, distribution},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

// A completion is counted when observed on the CPU, not when queued. Reject
// a "loaded" measurement if any whole second had no fence progress.
#[derive(Default)]
pub struct Progress([u64; (WINDOW / SECOND) as usize]);

impl Progress {
    pub fn observe(&mut self, epoch: u64, now: u64) {
        if let Some(delta) = now.checked_sub(epoch).filter(|dt| *dt < WINDOW) {
            self.0[(delta / SECOND) as usize] += 1;
        }
    }

    pub fn report(&self) -> Result<Value> {
        ensure!(
            !self.0.contains(&0),
            "compute load missing in sample window"
        );
        Ok(json!({
            "dispatches":self.0.iter().sum::<u64>(),
            "dispatches_by_second":self.0,
        }))
    }
}

pub struct Schedule {
    hz: u64,
    next: u64,
    missed: u64,
    busy: u64,
}

impl Schedule {
    pub fn new(fps: u32) -> Self {
        assert!(fps > 0);
        Self {
            hz: u64::from(fps),
            next: 0,
            missed: 0,
            busy: 0,
        }
    }

    pub fn slots(&self) -> u64 {
        WINDOW * self.hz / SECOND
    }

    fn tick(&self, slot: u64) -> u64 {
        slot * SECOND / self.hz
    }

    pub fn next(&self) -> Option<u64> {
        (self.next < self.slots()).then(|| self.tick(self.next))
    }

    // Return the newest due slot, or discard it if both lanes are busy.
    pub fn take(&mut self, elapsed: u64, busy: bool) -> Option<u64> {
        if elapsed < self.next()? {
            return None;
        }
        // tick(n) rounds down, so floor(elapsed * hz / SECOND) can be one
        // period behind exactly on a fractional boundary.
        let slot = ((elapsed.min(WINDOW) + 1) * self.hz - 1) / SECOND;
        self.missed += slot - self.next;
        self.next = slot;
        if slot == self.slots() {
            return None;
        }
        self.next += 1;
        if busy {
            self.busy += 1;
            None
        } else {
            Some(self.tick(slot))
        }
    }

    pub fn report(
        &self,
        frames: &[Frame],
        epoch: u64,
        depth: usize,
        conversions: Vec<u64>,
    ) -> Result<Value> {
        ensure!(
            self.next == self.slots()
                && self.busy + self.missed + frames.len() as u64 == self.slots(),
            "incomplete pacing window"
        );
        let base = metrics::summary(frames)?;
        // Split CPU time issuing the optional blit from registration. GPU
        // execution can still overlap or surface as a wait later in the path.
        ensure!(
            conversions.len() == frames.len(),
            "missing conversion timings"
        );
        let mut registration = Vec::with_capacity(frames.len());
        for (f, &cost) in frames.iter().zip(&conversions) {
            ensure!(cost <= f.submitted - f.ready, "invalid conversion interval");
            registration.push(f.submitted - f.ready - cost);
        }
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
        let budget = SECOND / self.hz;
        let late = frames
            .iter()
            .filter(|f| f.released - f.source > budget)
            .count();
        let late_bits = frames
            .iter()
            .filter(|f| f.locked - f.source > budget)
            .count();
        Ok(json!({
            "slots": self.slots(), "frames": frames.len(), "bytes":base["bytes"],
            "budget_ms": 1000. / self.hz as f64,
            "window_fps":frames.len() as f64 * SECOND as f64 / elapsed as f64,
            "elapsed_ms":elapsed as f64 / 10_000.,
            "timer_skips": self.missed, "busy_skips": self.busy,
            "overlap_frames": overlap,
            "service_over_budget": frames.iter().filter(|f|f.released-f.acquired > budget).count(),
            "deadline_misses": late,
            "on_time_frames": frames.len()-late,
            "on_time_bitstreams": frames.len()-late_bits,
            "ms":{
                "start_lag":base["ms"]["source_to_acquire"],
                "draw_and_handoff":base["ms"]["draw_or_copy_enqueue"],
                "conversion_enqueue":distribution(conversions, 10_000.),
                "register_map_submit":distribution(registration, 10_000.),
                "completion_gap":base["ms"]["completion_gap"],
                "producer_to_submit":ms(|f|f.submitted-f.acquired),
                "submit_to_lock":base["ms"]["submit_to_lock"],
                "producer_to_bitstream":base["ms"]["acquire_to_bitstream"],
                "producer_to_return":ms(|f|f.released-f.acquired),
                "scheduled_to_bitstream":base["ms"]["source_to_bitstream"],
                "scheduled_to_return":ms(|f|f.released-f.source),
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_progress_must_cover_the_exact_measurement_window() {
        let epoch = 2 * SECOND;
        let mut p = Progress::default();
        p.observe(epoch, epoch - 1);
        p.observe(epoch, epoch + WINDOW);
        for i in 1..6 {
            p.observe(epoch, epoch + i * SECOND);
        }
        assert!(p.report().is_err());
        p.observe(epoch, epoch);
        p.observe(epoch, epoch + WINDOW - 1);
        let r = p.report().unwrap();
        assert_eq!(r["dispatches"], 7);
        assert_eq!(r["dispatches_by_second"], json!([1, 1, 1, 1, 1, 2]));
    }

    #[test]
    fn only_pipeline_can_select_an_encoder_preset_or_nv12() {
        use crate::{Input, Options, Preset, Trial};
        let parse = |s: &str| Trial::parse(s.split_whitespace().map(String::from));
        let defaults = Options::parse(std::iter::empty()).unwrap();
        assert_eq!((defaults.preset, defaults.input), (Preset::P3, Input::Bgra));
        for args in ["pipeline120 async2", "pipeline 4k120 serial"] {
            let opt = parse(args).unwrap().opt;
            assert_eq!((opt.preset, opt.input), (Preset::P3, Input::Bgra));
        }
        for (p, preset) in [("p1", Preset::P1), ("p2", Preset::P2), ("p3", Preset::P3)] {
            for (f, input) in [("bgra", Input::Bgra), ("nv12", Input::Nv12)] {
                let t = parse(&format!(
                    "pipeline 4k144 async2 --input {f} --sample-gpu --preset {p} --gpu-load compute"
                ))
                .unwrap();
                assert_eq!((t.opt.preset, t.opt.input), (preset, input));
                assert_eq!(
                    (
                        t.depth,
                        t.opt.width,
                        t.opt.height,
                        t.opt.fps,
                        t.opt.bitrate / 1_000_000
                    ),
                    (2, 3840, 2160, 144, 115)
                );
                assert!(t.compute && t.sample_gpu);
            }
        }
        for flag in [
            "--input",
            "--input p010",
            "--preset",
            "--preset p4",
            "--preset p3 --preset p1",
            "--input bgra --input nv12",
        ] {
            assert!(parse(&format!("pipeline 1440p240 async2 {flag}")).is_err());
        }
        for flag in ["--input nv12", "--preset p1"] {
            assert!(parse(&format!("pipeline120 async1 {flag}")).is_err());
            assert!(Options::parse(flag.split_whitespace().map(String::from)).is_err());
        }
    }

    #[test]
    fn only_fixed_offscreen_modes_and_an_absolute_decoder() {
        let parse = |s: &str| crate::Trial::parse(s.split_whitespace().map(String::from));
        for (mode, depth) in [("serial", 1), ("async1", 1), ("async2", 2)] {
            let t = parse(&format!("pipeline120 {mode}")).unwrap();
            assert_eq!(
                (t.profile, t.mode, t.depth, t.opt.verify),
                ("1080p120", mode, depth, None)
            );
            for (profile, width, height, rate, mbps) in [
                ("1080p120", 1920, 1080, 120, 24),
                ("1440p165", 2560, 1440, 165, 59),
                ("1440p240", 2560, 1440, 240, 85),
                ("4k120", 3840, 2160, 120, 96),
                ("4k144", 3840, 2160, 144, 115),
            ] {
                let t = parse(&format!("pipeline {profile} {mode}")).unwrap();
                assert!(!t.compute && !t.sample_gpu);
                let loaded = parse(&format!(
                    "pipeline {profile} {mode} --sample-gpu --gpu-load compute"
                ))
                .unwrap();
                assert!(loaded.compute && loaded.sample_gpu);
                assert_eq!(
                    (loaded.profile, loaded.mode, loaded.depth),
                    (profile, mode, depth)
                );
                assert_eq!((t.profile, t.mode, t.depth), (profile, mode, depth));
                assert_eq!(
                    (
                        t.opt.width,
                        t.opt.height,
                        t.opt.fps,
                        t.opt.bitrate / 1_000_000
                    ),
                    (width, height, rate, mbps)
                );
            }
        }
        for args in [
            "",
            "pipeline120 async",
            "pipeline 4k120 async3",
            "pipeline 4k120 serial --source dxgi",
            "pipeline120 async1 --verify-ffmpeg ffmpeg",
            "pipeline 1440p165 async2 --depth 4",
            "pipeline 1440p120 serial",
            "pipeline120 4k120 serial",
            "pipeline120 async2 --gpu-load compute",
            "pipeline 4k144 async2 --gpu-load",
            "pipeline 4k144 async2 --gpu-load unknown",
            "pipeline 4k144 async2 --gpu-load compute --gpu-load compute",
            "pipeline 1440p240 async2 --sample-gpu --sample-gpu",
            "pipeline",
        ] {
            assert!(parse(args).is_err());
        }
    }

    #[test]
    fn fractional_boundaries_and_missing_intervals_do_not_replay_work() {
        for (fps, slots) in [(120, 720), (165, 990), (240, 1440), (144, 864)] {
            let mut s = Schedule::new(fps);
            assert_eq!(s.slots(), slots);
            assert_eq!(s.tick(slots), WINDOW);
            for slot in 0..slots {
                let due = slot * SECOND / u64::from(fps);
                assert_eq!(s.next(), Some(due));
                assert_eq!(s.take(due, false), Some(due));
                assert!(s.take(due, false).is_none());
            }
            assert_eq!((s.next(), s.missed, s.busy), (None, 0, 0));
            let mut s = Schedule::new(fps);
            assert_eq!(s.take(s.tick(3), false), Some(s.tick(3)));
            assert_eq!(s.take(s.tick(4), true), None);
            assert_eq!(s.take(s.tick(5) - 1, false), None);
            assert_eq!(s.take(u64::MAX, false), None);
            assert_eq!((s.next(), s.missed, s.busy), (None, slots - 2, 1));
        }
    }

    #[test]
    fn full_throughput_need_not_meet_the_240_or_144_hz_deadline() {
        for fps in [240, 144] {
            let mut s = Schedule::new(fps);
            let epoch = 1_000_000;
            let budget = SECOND / u64::from(fps);
            let mut frames = Vec::new();
            for i in 0..s.slots() {
                let source = epoch + s.take(s.tick(i), false).unwrap();
                let acquired = source + 1500;
                let locked = source + budget + u64::from(i % 2 == 0);
                frames.push(Frame {
                    source,
                    acquired,
                    ready: acquired + 100,
                    submitted: acquired + 800,
                    locked,
                    released: locked + 1,
                    bytes: 1,
                    hw_status: 0,
                });
            }
            let r = s.report(&frames, epoch, 2, vec![0; frames.len()]).unwrap();
            assert_eq!(r["frames"], s.slots());
            assert_eq!(r["on_time_bitstreams"], s.slots() / 2);
            assert_eq!(r["on_time_frames"], 0);
            assert_eq!(r["ms"]["draw_and_handoff"]["p50"], 0.01);
            assert_eq!(r["ms"]["register_map_submit"]["p50"], 0.07);
            let converted = s
                .report(&frames, epoch, 2, vec![200; frames.len()])
                .unwrap();
            assert_eq!(converted["ms"]["conversion_enqueue"]["p50"], 0.02);
            assert_eq!(converted["ms"]["register_map_submit"]["p50"], 0.05);
            assert_eq!(
                converted["ms"]["scheduled_to_bitstream"],
                r["ms"]["scheduled_to_bitstream"]
            );
            assert!(s.report(&frames, epoch, 2, vec![]).is_err());
            assert!(
                s.report(&frames, epoch, 2, vec![701; frames.len()])
                    .is_err()
            );
        }
    }

    #[test]
    fn qhd_uses_the_165_hz_deadline_and_keeps_skips_out_of_the_success_count() {
        let mut s = Schedule::new(165);
        let epoch = 1_000_000;
        let mut frames = Vec::new();
        for i in 1..990 {
            let Some(t) = s.take(s.tick(i), i == 2) else {
                continue;
            };
            let source = epoch + t;
            let late = u64::from(i == 3);
            frames.push(Frame {
                source,
                acquired: source,
                ready: source,
                submitted: source + 100,
                locked: source + 60_600,
                released: source + 60_606 + late,
                bytes: 1,
                hw_status: 0,
            });
        }
        let r = s.report(&frames, epoch, 2, vec![0; frames.len()]).unwrap();
        assert_eq!(r["timer_skips"], 1);
        assert_eq!(r["busy_skips"], 1);
        assert_eq!(r["frames"], 988);
        assert_eq!(r["deadline_misses"], 1);
        assert_eq!(r["on_time_frames"], 987);
        assert_eq!(r["on_time_bitstreams"], 988);
    }

    #[test]
    fn drain_counts_final_frame_and_separates_waiting_from_work() {
        let mut s = Schedule::new(120);
        let epoch = 1_000_000;
        let mut frames = Vec::new();
        for i in 0..s.slots() {
            let source = epoch + s.take(s.tick(i), false).unwrap();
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
        let r = s.report(&frames, epoch, 2, vec![0; frames.len()]).unwrap();
        assert_eq!(r["service_over_budget"], 1);
        assert_eq!(r["deadline_misses"], 2);
        assert_eq!(r["overlap_frames"], 1);
        assert!(r["window_fps"].as_f64().unwrap() < 120.);
        assert!(s.report(&frames, epoch, 1, vec![0; frames.len()]).is_err());
        assert!(s.report(&frames[..last], epoch, 2, vec![0; last]).is_err());
    }
}
