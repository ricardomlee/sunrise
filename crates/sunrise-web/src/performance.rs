//! Per-lease counters. Neither local clock values nor display identifiers leave the host.
use crate::media::FrameTiming;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

#[derive(Default)]
struct Window {
    since: Option<Instant>,
    backend: &'static str,
    frames: u64,
    fresh: u64,
    skipped: u64,
    capture: Duration,
    encode: Duration,
    longest: Duration,
    queue: Duration,
}

fn mean(total: Duration, n: u64) -> String {
    total
        .as_micros()
        .checked_div(n.into())
        .map_or_else(|| "-".into(), |v| v.to_string())
}

impl Window {
    fn record(&mut self, frame: FrameTiming, queue: Duration) {
        self.backend = frame.backend;
        self.frames += 1;
        self.fresh += u64::from(frame.sampled.is_some());
        self.capture += frame.capture.unwrap_or_default();
        let encode = frame.encode.unwrap_or_default();
        self.encode += encode;
        self.longest = self.longest.max(encode);
        self.queue += queue;
    }

    fn report(&mut self, now: Instant, route: &str) -> Option<String> {
        let elapsed = now.saturating_duration_since(self.since.unwrap_or(now));
        if self.since.is_some() && elapsed < Duration::from_millis(300) {
            return None;
        }
        let previous = std::mem::replace(
            self,
            Self {
                since: Some(now),
                backend: self.backend,
                ..Self::default()
            },
        );
        let backend = if previous.backend.is_empty() {
            "unknown"
        } else {
            previous.backend
        };
        if previous.since.is_none() || elapsed > Duration::from_secs(3) || previous.frames == 0 {
            return Some(format!("meter {route} {backend} - - - - - - -"));
        }
        let native = matches!(backend, "wgc" | "dxgi");
        let n = previous.frames;
        let rate = |count: u64| format!("{:.1}", count as f64 / elapsed.as_secs_f64());
        Some(format!(
            "meter {route} {backend} {} {} {} {} {} {} {}",
            rate(n),
            if native {
                rate(previous.fresh)
            } else {
                "-".into()
            },
            mean(
                previous.capture,
                if native {
                    previous.fresh
                } else if backend == "ffmpeg" {
                    n
                } else {
                    0
                }
            ),
            mean(previous.encode, if native { n } else { 0 }),
            mean(previous.longest, u64::from(native)),
            mean(previous.queue, n),
            previous.skipped,
        ))
    }
}

#[derive(Default)]
struct State {
    window: Window,
    probe: Option<(Instant, oneshot::Sender<u64>)>,
}

#[derive(Default)]
pub struct Meter {
    active: AtomicBool,
    state: Mutex<State>,
}

impl Meter {
    pub fn skip(&self) {
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut state) = self.state.lock() {
            state.window.skipped += 1;
        }
    }

    pub fn record(&self, frame: FrameTiming, ready: Instant, stamp: u64) {
        // Keep the normal video path lock-free. A missed refresh also
        // expires a hidden tab or a disconnected companion.
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state
            .window
            .since
            .is_none_or(|t| t.elapsed() > Duration::from_secs(3))
        {
            *state = State::default();
            self.active.store(false, Ordering::Relaxed);
            return;
        }
        state.window.record(frame, ready.elapsed());
        // An encoder can return a frame sampled before the request, or
        // reuse a texture for many ticks. Neither qualifies for a probe.
        if state
            .probe
            .as_ref()
            .is_some_and(|(start, _)| frame.sampled.is_some_and(|t| t >= *start))
        {
            if let Some((_, tx)) = state.probe.take() {
                let _ = tx.send(stamp);
            }
        }
    }

    pub fn report(&self, route: &str) -> Option<String> {
        let mut state = self.state.lock().ok()?;
        self.active.store(true, Ordering::Relaxed);
        state.window.report(Instant::now(), route)
    }

    pub fn arm(&self) -> Option<oneshot::Receiver<u64>> {
        let mut state = self.state.lock().ok()?;
        if !self.active.load(Ordering::Relaxed) {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        state.probe = Some((Instant::now(), tx));
        Some(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_waits_for_a_new_sample_and_is_scoped_to_one_stream() {
        let meter = Meter::default();
        assert!(meter.arm().is_none());
        meter.report("local").unwrap();
        let earlier = Instant::now() - Duration::from_secs(1);
        let mut rx = meter.arm().unwrap();
        for sampled in [None, Some(earlier)] {
            meter.record(
                FrameTiming {
                    sampled,
                    ..Default::default()
                },
                Instant::now(),
                10,
            );
        }
        let fresh = FrameTiming {
            sampled: Some(Instant::now()),
            ..Default::default()
        };
        Meter::default().record(fresh, Instant::now(), 20);
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        meter.record(fresh, Instant::now(), 30);
        assert_eq!(rx.try_recv(), Ok(30));
        let mut stale = meter.arm().unwrap();
        let _current = meter.arm().unwrap();
        assert_eq!(stale.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }

    #[test]
    fn a_hidden_panel_stops_accumulating_and_cancels_pending_work() {
        let meter = Meter::default();
        meter.report("local").unwrap();
        let mut rx = meter.arm().unwrap();
        meter.state.lock().unwrap().window.since = Some(Instant::now() - Duration::from_secs(4));
        meter.record(FrameTiming::default(), Instant::now(), 9);
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(meter.arm().is_none());
        assert_eq!(meter.state.lock().unwrap().window.frames, 0);
    }

    #[test]
    fn fresh_only_age_and_interval_averages_reset_after_stall() {
        let ms = Duration::from_millis;
        let t = Instant::now();
        let mut w = Window::default();
        let _ = w.report(t, "local");
        w.record(
            FrameTiming {
                backend: "wgc",
                sampled: Some(t),
                capture: Some(ms(12)),
                encode: Some(ms(4)),
            },
            ms(2),
        );
        w.record(
            FrameTiming {
                backend: "wgc",
                encode: Some(ms(8)),
                ..Default::default()
            },
            ms(4),
        );
        assert_eq!(w.report(t + ms(10), "local"), None);
        assert_eq!(
            w.report(t + ms(1000), "local").unwrap(),
            "meter local wgc 2.0 1.0 12000 6000 8000 3000 0"
        );
        w.record(
            FrameTiming {
                backend: "wgc",
                encode: Some(ms(8)),
                ..Default::default()
            },
            ms(4),
        );
        assert_eq!(
            w.report(t + ms(2000), "local").unwrap(),
            "meter local wgc 1.0 0.0 - 8000 8000 4000 0"
        );
        assert_eq!(
            w.report(t + ms(6000), "local").unwrap(),
            "meter local wgc - - - - - - -"
        );
    }
}
