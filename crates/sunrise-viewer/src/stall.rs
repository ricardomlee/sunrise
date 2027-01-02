//! Evidence for a stalled or backlogged VDD viewer.

/// A trickle of old pictures keeps resetting a last-frame timeout. Compare
/// elapsed time on the H.264 90 kHz clock with monotonic draw times. Never
/// compare clock origins or infer a backlog from a low frame rate alone.
#[derive(Default, Clone, Copy)]
pub struct RtpLag {
    last: Option<(f64, u32)>,
    since: f64,
    intervals: u8,
}

impl RtpLag {
    pub fn draw(&mut self, now: f64, stamp: Option<u32>) {
        let Some(stamp) = stamp else {
            *self = Self::default();
            return;
        };
        if let Some((at, old)) = self.last.replace((now, stamp)) {
            let elapsed = now - at;
            let ticks = stamp.wrapping_sub(old);
            if (50.0..=500.).contains(&elapsed) && ticks > 0 && (ticks as f64) < elapsed * 45. {
                self.intervals = self.intervals.saturating_add(1);
                return;
            }
        }
        self.since = now;
        self.intervals = 0;
    }

    pub fn behind_since(&self, now: f64) -> Option<f64> {
        let (last, _) = self.last?;
        (self.intervals >= 3 && last - self.since >= 650. && now - last <= 500.)
            .then_some(self.since)
    }
}
#[derive(Default)]
pub enum CompanionLoss {
    #[default]
    Unknown,
    Available,
    Missing {
        since: f64,
        probed: bool,
        idle: bool,
    },
}

/// Correlate a long foreground event-loop gap with a change of clock
/// offset. Deadlines always use performance.now(), even for a backward step.
#[derive(Default)]
pub struct ClockPause {
    previous: Option<(f64, f64)>,
    stepped: Option<f64>,
    follow_up: Option<f64>,
    grace_until: f64,
}

impl ClockPause {
    pub fn sample(&mut self, now: f64, wall: f64) -> bool {
        let Some((last, old_wall)) = self.previous.replace((now, wall)) else {
            return false;
        };
        let gap = now - last;
        if (wall - old_wall - gap).abs() >= 250. {
            self.stepped = Some(now);
            self.follow_up = None;
        }
        if gap >= 350. && self.stepped.is_some_and(|at| now - at <= 2200.) {
            self.stepped = None;
            // A second hardware clock write can stall the next timer
            // without a second wall-clock jump. Bound the grace to one
            // follow-up and keep the first keyframe request rate-limited.
            self.follow_up = (gap < 1200.).then_some(now);
            self.grace_until = now + 300.;
            return true;
        }
        if gap >= 350. && self.follow_up.take().is_some_and(|at| now - at <= 1200.) {
            self.grace_until = now + 300.;
        }
        false
    }

    pub fn resuming(&self, now: f64) -> bool {
        now < self.grace_until
    }
}

impl CompanionLoss {
    pub fn observe(&mut self, now: f64, ready: bool, media_advanced: bool) {
        if ready {
            *self = Self::Available;
        } else if matches!(self, Self::Available) {
            *self = Self::Missing {
                since: now,
                probed: false,
                idle: false,
            };
        } else if media_advanced && let Self::Missing { since, idle, .. } = self {
            // Invalidate an outstanding response, but do not start
            // polling on every heartbeat if just the socket went away.
            *since = now;
            *idle = false;
        }
    }

    // Only ask after both renderers and the previously healthy
    // companion have stopped. No polling of a healthy or idle desktop.
    pub fn probe(&mut self, now: f64) -> Option<f64> {
        if let Self::Missing { since, probed, .. } = self
            && !*probed
            && now - *since >= 75.
        {
            *probed = true;
            return Some(*since);
        }
        None
    }

    pub fn confirm_idle(&mut self, sample: f64) {
        if let Self::Missing {
            since,
            probed: true,
            idle,
        } = self
            && *since == sample
        {
            *idle = true;
        }
    }

    // Without positive host confirmation allow two idle 250 ms
    // heartbeats plus 50 ms. Both sinks must have stopped.
    pub fn missing_limit_ms(&self, now: f64) -> f64 {
        match *self {
            Self::Missing {
                since, idle: true, ..
            } if now - since >= 100. => 100.,
            Self::Missing { since, .. } if now - since >= 550. => 550.,
            // Keep the general video timeout while an independent sink
            // is advancing or the second observation is still pending.
            Self::Missing { .. } => 4500.,
            _ => 1000.,
        }
    }
}

/// The video element under an opaque canvas may receive pictures without
/// presenting any. Only use its total counter to try the other renderer.
#[derive(Default)]
pub struct CoveredVideo(Option<(f64, u32)>);

impl CoveredVideo {
    pub fn observe(&mut self, now: f64, last_draw: f64, total: u32) -> bool {
        // The fast VDD watchdog wakes after 900 ms. Observe several new
        // pictures while the same canvas frame is stuck, before the 1250 ms
        // reconnect. A single stale picture or counter reset is insufficient.
        if now - last_draw < 900. {
            self.0 = None;
        } else if let Some((draw, before)) = self.0
            && draw == last_draw
            && total >= before
        {
            return total - before >= 4;
        } else {
            self.0 = Some((last_draw, total));
        }
        false
    }
}
