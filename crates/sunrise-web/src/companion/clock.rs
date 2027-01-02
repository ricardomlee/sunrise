//! A step in the local Windows wall clock can coincide with two ~820 ms
//! pauses of a browser on that same machine. Do not infer a stall from a
//! time change alone. Check the page event loop on the authenticated socket.
use super::{Duration, Instant, Ordering, Stats};
use std::time::SystemTime;

pub(super) const PERIOD: Duration = Duration::from_millis(16);
const LATE: Duration = Duration::from_millis(25);
const WINDOW: Duration = Duration::from_millis(2200);

pub(super) struct Watch<'a> {
    stats: &'a Stats,
    previous: Option<(Instant, SystemTime)>,
    until: Option<Instant>,
    pending: Option<Instant>,
    seq: u32,
    last_refresh: Option<Instant>,
}

impl<'a> Watch<'a> {
    pub(super) fn new(stats: &'a Stats) -> Self {
        Self {
            stats,
            previous: None,
            until: None,
            pending: None,
            seq: 0,
            last_refresh: None,
        }
    }

    pub(super) fn tick(&mut self, now: Instant, wall: SystemTime) -> Option<String> {
        if let Some((at, old)) = self.previous.replace((now, wall)) {
            let expected = old.checked_add(now.duration_since(at))?;
            let diff = wall
                .duration_since(expected)
                .unwrap_or_else(|e| e.duration());
            if diff >= Duration::from_millis(250) && self.until.is_none() && self.pending.is_none()
            {
                self.until = Some(now + WINDOW);
            }
        }
        // One initial capability check. Older pages never opt in.
        if let Some(end) = self.until {
            if now >= end {
                self.resume(now);
                self.until = None;
                self.pending = None;
                return None;
            }
            if let Some(start) = self.pending {
                if now.duration_since(start) >= LATE {
                    self.stats.clock_hold.store(true, Ordering::Relaxed);
                }
                return None;
            }
        } else if self.seq != 0 {
            return None;
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        self.pending = Some(now);
        Some(format!("clock {}", self.seq))
    }

    pub(super) fn echo(&mut self, id: u32, now: Instant) {
        if id == self.seq
            && let Some(sent) = self.pending.take()
        {
            // An old reply can slip through between the two pauses. Wait
            // for an on-time reply to a new challenge before resuming.
            let delay = now.duration_since(sent);
            if delay < LATE {
                self.resume(now);
            } else if delay >= Duration::from_millis(350)
                && self.stats.clock_hold.load(Ordering::Relaxed)
            {
                // The page just ran again. Admit one IDR immediately,
                // without reopening the full stream between two pauses.
                self.refresh(now);
            }
        }
    }

    fn refresh(&mut self, now: Instant) {
        if self
            .last_refresh
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(350))
        {
            self.last_refresh = Some(now);
            self.stats.request_idr.store(true, Ordering::Relaxed);
        }
    }

    fn resume(&mut self, now: Instant) {
        if self.stats.clock_hold.swap(false, Ordering::Relaxed) {
            self.refresh(now);
        }
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        self.resume(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(w: &mut Watch<'_>, start: Instant, ms: u64, offset: i64) -> Option<String> {
        let wall =
            SystemTime::UNIX_EPOCH + Duration::from_millis((10_000 + ms as i64 + offset) as u64);
        w.tick(start + Duration::from_millis(ms), wall)
    }

    #[test]
    fn delayed_old_echo_cannot_release_the_second_pause() {
        for shift in [2964, -2964] {
            let stats = Stats::default();
            let mut w = Watch::new(&stats);
            let t = Instant::now();
            assert_eq!(tick(&mut w, t, 0, 0).unwrap(), "clock 1");
            w.echo(1, t);
            assert_eq!(tick(&mut w, t, 100, shift).unwrap(), "clock 2");
            assert!(tick(&mut w, t, 124, shift).is_none());
            assert!(!stats.clock_hold.load(Ordering::Relaxed));
            assert!(tick(&mut w, t, 140, shift).is_none());
            assert!(stats.clock_hold.load(Ordering::Relaxed));
            w.echo(2, t + Duration::from_millis(921));
            assert!(stats.request_idr.swap(false, Ordering::Relaxed));
            assert!(stats.clock_hold.load(Ordering::Relaxed));
            assert_eq!(tick(&mut w, t, 936, shift).unwrap(), "clock 3");
            w.echo(2, t + Duration::from_millis(937));
            assert!(tick(&mut w, t, 1700, shift).is_none());
            assert!(stats.clock_hold.load(Ordering::Relaxed));
            w.echo(3, t + Duration::from_millis(1748));
            assert!(stats.request_idr.swap(false, Ordering::Relaxed));
            assert_eq!(tick(&mut w, t, 1750, shift).unwrap(), "clock 4");
            w.echo(4, t + Duration::from_millis(1752));
            assert!(!stats.clock_hold.load(Ordering::Relaxed));
            assert!(!stats.request_idr.load(Ordering::Relaxed));
            drop(w);
            assert!(!stats.request_idr.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn timeout_and_socket_teardown_both_resume_video() {
        for timeout in [true, false] {
            let stats = Stats::default();
            let mut w = Watch::new(&stats);
            let t = Instant::now();
            tick(&mut w, t, 0, 0);
            w.echo(1, t);
            tick(&mut w, t, 100, 250);
            tick(&mut w, t, 140, 250);
            assert!(stats.clock_hold.load(Ordering::Relaxed));
            if timeout {
                tick(&mut w, t, 2300, 5750);
                assert!(!stats.clock_hold.load(Ordering::Relaxed));
                assert!(tick(&mut w, t, 2400, 5750).is_none());
            }
            drop(w);
            assert!(!stats.clock_hold.load(Ordering::Relaxed));
            assert!(stats.request_idr.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn ordinary_jitter_old_pages_and_prompt_echoes_never_throttle() {
        for supported in [false, true] {
            let stats = Stats::default();
            let t = Instant::now();
            let mut w = Watch::new(&stats);
            tick(&mut w, t, 0, 0);
            if supported {
                w.echo(1, t);
            }
            assert!(tick(&mut w, t, 890, 249).is_none());
            for i in 0..80 {
                let ms = 1000 + i * 32;
                if tick(&mut w, t, ms, 3213).is_some() {
                    assert!(supported);
                    w.echo(w.seq, t + Duration::from_millis(ms + 5));
                }
                assert!(!stats.clock_hold.load(Ordering::Relaxed));
            }
            assert!(!stats.request_idr.load(Ordering::Relaxed));
        }
    }
}
