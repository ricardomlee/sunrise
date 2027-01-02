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
        let native = matches!(backend, "wgc" | "dxgi" | "gpu" | "vdd-control" | "iddcx");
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

/// Relative microseconds only. These four intervals partition the host
/// time between receipt of the marker and hand-off to the media transport.
#[derive(Debug, PartialEq)]
pub struct Probe {
    stamp: u64,
    parts: Option<[u64; 4]>,
}

impl Probe {
    fn new(
        stamp: u64,
        start: Instant,
        frame: FrameTiming,
        ready: Instant,
        handoff: Instant,
    ) -> Self {
        let split = || {
            let sample = frame.sampled?;
            let capture = frame.capture?;
            frame.encode?;
            let wait = sample.checked_duration_since(start)?;
            // Account for wrapping the H.264 packet before producer enqueue.
            let encode = ready.checked_duration_since(sample)?.checked_sub(capture)?;
            let queue = handoff.checked_duration_since(ready)?;
            Some([wait, capture, encode, queue].map(|d| d.as_micros() as u64))
        };
        Self {
            stamp,
            parts: split(),
        }
    }

    pub fn message(&self, id: u32) -> String {
        let stamp = self.stamp;
        match self.parts {
            Some([wait, source, encode, queue]) => {
                format!("probe {id} {stamp} {wait} {source} {encode} {queue}")
            }
            None => format!("probe {id} {stamp}"),
        }
    }
}

#[derive(Default)]
struct State {
    window: Window,
    probe: Option<(Instant, oneshot::Sender<Probe>)>,
    early: Option<(u32, Instant, oneshot::Receiver<Probe>)>,
    last_ws: Option<u32>,
}

impl State {
    fn arm(&mut self, start: Instant) -> oneshot::Receiver<Probe> {
        let (tx, rx) = oneshot::channel();
        self.probe = Some((start, tx));
        rx
    }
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
        let handoff = Instant::now();
        state
            .window
            .record(frame, handoff.saturating_duration_since(ready));
        // An encoder can return a frame sampled before the request, or
        // reuse a texture for many ticks. Neither qualifies for a probe.
        if state
            .probe
            .as_ref()
            .is_some_and(|(start, _)| frame.sampled.is_some_and(|t| t >= *start))
            && let Some((start, tx)) = state.probe.take()
        {
            let _ = tx.send(Probe::new(stamp, start, frame, ready, handoff));
        }
    }

    pub fn report(&self, route: &str) -> Option<String> {
        let mut state = self.state.lock().ok()?;
        self.active.store(true, Ordering::Relaxed);
        state.window.report(Instant::now(), route)
    }

    // Keep at most one early result, even if the frame beats the ordered
    // WebSocket copy. Only that authenticated socket can collect the result.
    pub fn early_marker(&self, id: u32) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if !self.active.load(Ordering::Relaxed)
            || state.probe.is_some()
            || state.early.is_some()
            || state.last_ws.is_some_and(|prev| id != prev.wrapping_add(1))
        {
            return;
        }
        let now = Instant::now();
        let rx = state.arm(now);
        state.early = Some((id, now, rx));
    }

    pub fn arm(&self, id: u32) -> Option<(oneshot::Receiver<Probe>, bool)> {
        let mut state = self.state.lock().ok()?;
        if !self.active.load(Ordering::Relaxed) {
            return None;
        }
        state.last_ws = Some(id);
        if let Some((early, when, rx)) = state.early.take()
            && early == id
            && when.elapsed() < Duration::from_millis(2200)
        {
            return Some((rx, true));
        }
        Some((state.arm(Instant::now()), false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_waits_for_a_new_sample_and_is_scoped_to_one_stream() {
        let meter = Meter::default();
        assert!(meter.arm(1).is_none());
        meter.report("local").unwrap();
        let earlier = Instant::now() - Duration::from_secs(1);
        let (mut rx, _) = meter.arm(1).unwrap();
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
        assert_eq!(rx.try_recv().unwrap().message(1), "probe 1 30");
        let (mut stale, _) = meter.arm(2).unwrap();
        let _current = meter.arm(3).unwrap();
        assert_eq!(stale.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }

    #[test]
    fn first_copy_marks_one_fresh_frame_in_either_order() {
        let meter = Meter::default();
        meter.report("ipv6").unwrap();
        let frame = |stamp| {
            meter.record(
                FrameTiming {
                    sampled: Some(Instant::now()),
                    ..Default::default()
                },
                Instant::now(),
                stamp,
            )
        };
        meter.early_marker(u32::MAX);
        frame(17);
        meter.early_marker(u32::MAX);
        frame(18);
        let (mut rx, early) = meter.arm(u32::MAX).unwrap();
        assert!(early);
        assert_eq!(rx.try_recv().unwrap().stamp, 17);
        let (mut rx, early) = meter.arm(0).unwrap();
        assert!(!early);
        meter.early_marker(0);
        frame(19);
        assert_eq!(rx.try_recv().unwrap().stamp, 19);
        meter.early_marker(u32::MAX);
        assert!(meter.state.lock().unwrap().early.is_none());
        meter.early_marker(1);
        frame(20);
        let (mut rx, early) = meter.arm(2).unwrap();
        assert!(!early);
        frame(21);
        assert_eq!(rx.try_recv().unwrap().stamp, 21);
    }

    #[test]
    fn native_trace_partitions_the_same_frame_without_sharing_either_clock() {
        let start = Instant::now();
        let at = |us| start + Duration::from_micros(us);
        let frame = FrameTiming {
            backend: "wgc",
            sampled: Some(at(2000)),
            capture: Some(Duration::from_micros(3100)),
            encode: Some(Duration::from_micros(4490)),
        };
        assert_eq!(
            Probe::new(42, start, frame, at(9600), at(9780)).message(3),
            "probe 3 42 2000 3100 4500 180"
        );
        assert_eq!(Probe::new(42, start, frame, at(5000), at(9780)).parts, None);
        assert_eq!(
            Probe::new(42, at(3000), frame, at(9600), at(9780)).parts,
            None
        );
    }

    #[test]
    fn a_hidden_panel_stops_accumulating_and_cancels_pending_work() {
        let meter = Meter::default();
        meter.report("local").unwrap();
        let (mut rx, _) = meter.arm(1).unwrap();
        meter.state.lock().unwrap().window.since = Some(Instant::now() - Duration::from_secs(4));
        meter.record(FrameTiming::default(), Instant::now(), 9);
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert!(meter.arm(2).is_none());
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
