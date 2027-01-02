//! Pacing for displays that are not integral multiples of the requested
//! stream rate. The producer has exactly one non-replaceable coded picture.
//! While it is occupied, new *raw* arrivals replace the pending texture.
//! Control when the slot opens. Never discard an inter-predicted frame.
use crate::modes::Mode;
use std::time::{Duration, Instant};

// NVENC divides its budget by the device frame rate. Keep the original
// per-picture budget on a faster lease. The WebRTC controller continues
// to account in delivered bits/s and the device limit always wins.
pub(super) fn encoder_bps(bps: u32, device_fps: u32, stream_fps: u32) -> u32 {
    if device_fps == 120 && stream_fps == 60 {
        bps.saturating_mul(2).min(45_000_000)
    } else {
        bps
    }
}

pub(super) struct Sampler {
    period: Duration,
    due: Option<Instant>,
}

impl Sampler {
    pub(super) fn new(mode: Mode, fps: u32) -> Option<Self> {
        // On matched displays keep the posted device read and existing
        // 120 -> 60 hardware gate. Slower displays follow real arrivals.
        mode.needs_sampling(fps).then(|| Self {
            period: Duration::from_secs_f64(1.0 / f64::from(fps)),
            due: None,
        })
    }

    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        self.due?
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
    }

    pub(super) fn received(&mut self, now: Instant, sampled: Option<Instant>, refresh: bool) {
        // Anchor the first tick to capture, not encode completion. Do not
        // accumulate jitter or repay missed ticks after a pause or new IDR.
        self.due = sampled.map(|at| {
            let anchor = self
                .due
                .filter(|&due| !refresh && now.saturating_duration_since(due) < self.period)
                .unwrap_or(at);
            (anchor + self.period).max(now + self.period / 4)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::RATES;

    #[test]
    fn faster_device_does_not_halve_picture_budget() {
        for bps in [2_000_000, 5_000_000, 16_000_000] {
            assert_eq!(encoder_bps(bps, 120, 60) / 120, bps / 60);
            assert_eq!(encoder_bps(bps, 60, 60), bps);
            assert_eq!(encoder_bps(bps, 120, 120), bps);
        }
        assert_eq!(encoder_bps(24_000_000, 120, 60), 45_000_000);
    }

    #[test]
    fn no_timer_on_matched_or_slower_displays() {
        for &hz in RATES {
            let mode = Mode {
                size: (1920, 1080),
                hz,
            };
            for fps in [60, 120] {
                assert_eq!(Sampler::new(mode, fps).is_some(), hz > fps && hz % fps != 0);
            }
        }
    }

    #[test]
    fn fractional_sampling_preserves_phase_and_abandons_missed_ticks() {
        for (hz, fps) in [
            (75, 60),
            (90, 60),
            (144, 60),
            (165, 60),
            (144, 120),
            (165, 120),
        ] {
            let mut s = Sampler::new(
                Mode {
                    size: (1920, 1080),
                    hz,
                },
                fps,
            )
            .unwrap();
            let start = Instant::now();
            assert_eq!(s.wait(start), None);
            for i in 0..(fps * 30) {
                let at = start + s.period * i;
                let now = at + Duration::from_micros(2100 + u64::from(i % 800));
                s.received(now, Some(at), false);
                assert_eq!(now + s.wait(now).unwrap(), at + s.period);
            }
            let late = start + Duration::from_secs(35);
            s.received(late, Some(late), false);
            assert_eq!(s.wait(late), Some(s.period));
            s.received(late, None, false);
            assert_eq!(s.wait(late), None);
            s.received(late, Some(late), true);
            assert_eq!(s.wait(late), Some(s.period));
        }
    }
}
