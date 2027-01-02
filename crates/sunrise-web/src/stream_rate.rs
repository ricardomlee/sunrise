//! Local to one RTC sender. Reduce the actual encoder budget, never discard
//! fragments or encoded reference frames. RTCP works without the UI panel.
use std::time::{Duration, Instant};

// A single lost burst can halve the encoder budget. Reclaim it sooner
// only while receiver reports are continuous and RTT stays close to
// the best observation on this peer. No test packets or encoder queue.
#[derive(Default)]
struct Recovery {
    best: Option<Duration>,
    previous: Option<Instant>,
    since: Option<Instant>,
    last_loss: Option<Instant>,
    cautious_until: Option<Instant>,
}

impl Recovery {
    fn interrupt(&mut self, now: Instant, congested: bool) {
        self.since = None;
        if congested
            && self
                .last_loss
                .replace(now)
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(15))
        {
            // Repeated loss may mean a real bandwidth ceiling.
            self.cautious_until = Some(now + Duration::from_secs(20));
        }
    }

    fn ready(&mut self, now: Instant, rtt: Option<Duration>) -> bool {
        let Some(rtt) = rtt else {
            self.since = None;
            return false;
        };
        let best = *self.best.get_or_insert(rtt);
        self.best = Some(best.min(rtt));
        let gap = self
            .previous
            .replace(now)
            .is_none_or(|last| now.saturating_duration_since(last) > Duration::from_millis(1500));
        if gap {
            self.since = None;
        }
        if rtt > best + Duration::from_millis(6) || self.cautious_until.is_some_and(|t| now < t) {
            self.since = None;
            return false;
        }
        let start = *self.since.get_or_insert(now);
        now.saturating_duration_since(start) >= Duration::from_secs(2)
    }
}

pub struct Rate {
    desktop_pacing: Option<bool>,
    detail: bool,
    ceiling: u32,
    target: u32,
    nacks: u64,
    plis: u64,
    hold: Option<Instant>,
    clean: Option<Instant>,
    settled_until: Option<Instant>,
    recovery: Recovery,
}

impl Rate {
    #[cfg(test)]
    fn new(bps: u32) -> Self {
        Self::for_stream(bps, false)
    }

    pub fn for_stream(bps: u32, detail: bool) -> Self {
        Self {
            desktop_pacing: None,
            detail,
            ceiling: bps,
            target: bps,
            nacks: 0,
            plis: 0,
            hold: None,
            clean: None,
            settled_until: None,
            recovery: Recovery::default(),
        }
    }

    pub fn update(
        &mut self,
        now: Instant,
        nacks: u64,
        plis: u64,
        loss: Option<f32>,
        rtt: Option<Duration>,
    ) -> Option<u32> {
        if self.ceiling == 0 {
            return None;
        }
        let nack = nacks.saturating_sub(self.nacks);
        self.nacks = nacks;
        let pli = plis.saturating_sub(self.plis);
        self.plis = plis;
        let loss = loss.filter(|v| (0.0..=1.0).contains(v));
        let severe =
            nack >= 12 || pli >= 2 || (pli > 0 && nack >= 3) || loss.is_some_and(|v| v >= 0.10);
        let congested = severe || (pli > 0 && nack > 0) || loss.is_some_and(|v| v >= 0.03);
        if nack != 0 || pli != 0 || loss.is_some_and(|v| v > 0.005) {
            self.recovery.interrupt(now, congested);
            self.clean = None;
            self.settled_until = None;
        }
        if self.hold.is_some_and(|until| now < until) {
            return None;
        }
        let next = if congested {
            // Leave room for retransmissions and headers. Allow one new
            // feedback window to settle after the forced recovery IDR.
            self.hold = Some(now + Duration::from_millis(480));
            (if severe {
                self.target / 2
            } else {
                self.target * 4 / 5
            })
            .max(2_000_000)
        } else if nack == 0 && pli == 0 && loss.is_some_and(|v| v <= 0.005) {
            let start = *self.clean.get_or_insert(now);
            // Require positive feedback over at least a second before
            // shortening the spread. Expire it if reports stop arriving.
            if now.saturating_duration_since(start) >= Duration::from_secs(1) {
                self.settled_until = Some(now + Duration::from_millis(1250));
            }
            let fast = (self.detail || self.ceiling == 45_000_000) && self.recovery.ready(now, rtt);
            if !fast && now.saturating_duration_since(start) < Duration::from_secs(5) {
                return None;
            }
            self.clean = Some(now);
            self.recovery.since = None;
            let increase = if fast {
                self.target * 3 / 20
            } else {
                self.target / 12
            };
            self.target + increase.max(250_000)
        } else {
            return None;
        }
        .min(self.ceiling);
        if next == self.target {
            return None;
        }
        self.target = next;
        Some(next)
    }

    pub fn set_desktop_pacing(&mut self, target: u32, recovering: bool) {
        self.target = target;
        self.desktop_pacing = Some(recovering);
    }

    pub fn burst(&self, now: Instant, picture: usize, game120: bool) -> Option<Burst> {
        if !self.desktop_pacing.unwrap_or(self.target != self.ceiling) {
            return None;
        }
        // Keep the encoder budget unchanged. Spread normal packets at
        // 1.5x target during congestion and 2.25x after clean reports.
        let settled = (game120 || self.detail) && self.settled_until.is_some_and(|end| now < end);
        let bps = u64::from(self.target) * if settled { 9 } else { 6 } / 4;
        // A picture already encoded at the previous rate can be twice as
        // large. Limit pacing to 3/4 of a frame for Detail and Game 120,
        // reserving the rest for writes and feedback. Allow 8% for RTP overhead.
        let limit_us = if game120 {
            6250
        } else if self.detail || self.desktop_pacing.is_some() {
            12_500
        } else {
            24_000
        };
        let bytes = (picture as u64).saturating_mul(108) / 100;
        let floor = bytes
            .saturating_sub(CREDIT)
            .saturating_mul(8_000_000)
            .div_ceil(limit_us);
        Some(Burst {
            start: now,
            bytes: 0,
            bps: bps.max(floor),
            limit_us,
        })
    }
}

// After congestion, spread large access units. Let short pictures through
// immediately. Cap time spent draining even an abnormally large IDR so
// feedback stays responsive. Never split the H.264 reference chain.
const CREDIT: u64 = 6000;
pub struct Burst {
    start: Instant,
    bytes: u64,
    bps: u64,
    limit_us: u64,
}
impl Burst {
    pub fn deadline(&mut self, bytes: usize) -> Instant {
        self.bytes = self.bytes.saturating_add(bytes as u64);
        let us = self.bytes.saturating_sub(CREDIT).saturating_mul(8_000_000) / self.bps;
        self.start + Duration::from_micros(us.min(self.limit_us))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detail_profiles_bound_large_frames_and_recover_after_isolated_loss() {
        let t = Instant::now();
        let rtt = Some(Duration::from_millis(20));
        for budget in [18_000_000, 28_000_000, 40_000_000] {
            let mut rate = Rate::for_stream(budget, true);
            assert_eq!(rate.update(t, 0, 0, Some(0.12), rtt), Some(budget / 2));
            let mut first = rate.burst(t, 120_000, false).unwrap();
            assert!(first.deadline(130_000) <= t + Duration::from_micros(12_500));
            for i in 1..=30 {
                rate.update(t + Duration::from_millis(i * 500), 0, 0, Some(0.), rtt);
                assert!(rate.target <= budget);
            }
            assert_eq!(rate.target, budget);
        }
    }
    #[test]
    fn isolated_loss_recovers_at_120_only_with_low_rtt_and_continuous_reports() {
        let t = Instant::now();
        let at = |n| t + Duration::from_millis(n);
        let low = Some(Duration::from_millis(20));
        let mut r = Rate::new(45_000_000);
        assert_eq!(r.update(t, 0, 0, Some(0.), low), None);
        assert_eq!(r.update(at(500), 0, 0, Some(0.12), low), Some(22_500_000));
        let mut changes = vec![];
        for n in 2..=30 {
            if let Some(bps) = r.update(at(n * 500), 0, 0, Some(0.), low) {
                changes.push((n, bps));
            }
        }
        assert_eq!(changes[0], (6, 25_875_000));
        assert_eq!(changes.len(), 5);
        assert_eq!(r.target, 45_000_000);
        assert!(r.burst(at(16000), 40000, true).is_none());
    }

    #[test]
    fn extra_queueing_repeated_loss_and_missing_reports_disable_faster_rise() {
        let t = Instant::now();
        let at = |n| t + Duration::from_millis(n);
        let low = Some(Duration::from_millis(20));
        for case in ["queue", "repeat", "missing", "stale", "nack", "sixty"] {
            let mut r = Rate::new(if case == "sixty" {
                24_000_000
            } else {
                45_000_000
            });
            r.update(t, 0, 0, Some(0.), low);
            r.update(at(500), 0, 0, Some(0.12), low);
            if case == "repeat" {
                r.update(at(1000), 0, 0, Some(0.12), low);
            }
            let initial = r.target;
            for n in 3..=10 {
                let rtt = match case {
                    "queue" => Some(Duration::from_millis(31)),
                    "missing" => None,
                    _ => low,
                };
                let loss = if case == "stale" && (4..=8).contains(&n) {
                    None
                } else {
                    Some(0.)
                };
                let nack = u64::from(case == "nack" && n >= 6);
                assert_eq!(
                    r.update(at(n * 500), nack, 0, loss, rtt),
                    None,
                    "{case} at {n}"
                );
            }
            assert_eq!(r.target, initial);
        }
    }
    #[test]
    fn loss_burst_recovers_with_headroom_and_a_floor() {
        let t = Instant::now();
        let mut r = Rate::new(45_000_000);
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(r.update(t, 1, 0, None, None), None);
        assert_eq!(r.update(at(250), 120, 0, None, None), Some(22_500_000));
        assert_eq!(r.update(at(500), 200, 0, Some(0.6), None), None);
        assert_eq!(r.update(at(750), 200, 0, Some(0.4), None), Some(11_250_000));
        for i in 1..10 {
            r.update(at(750 + 500 * i), 200, 0, Some(0.5), None);
        }
        assert_eq!(r.target, 2_000_000);
        assert_eq!(r.update(at(6000), 200, 0, None, None), None);
        assert_eq!(r.update(at(7000), 200, 0, Some(0.), None), None);
        assert_eq!(r.update(at(12000), 200, 0, Some(0.), None), Some(2_250_000));
    }
    #[test]
    fn respect_profile_and_leave_replay_alone() {
        let t = Instant::now();
        for ceiling in [0, 24_000_000, 45_000_000] {
            let mut r = Rate::new(ceiling);
            for n in 0..4 {
                assert_eq!(
                    r.update(t + Duration::from_secs(n * 6), 0, 0, Some(0.), None),
                    None
                );
            }
            assert_eq!(r.target, ceiling);
        }
        assert_eq!(Rate::new(0).update(t, 500, 10, Some(0.9), None), None);
    }
    #[test]
    fn repeated_pli_with_missing_fragments_bounds_idr_bursts() {
        let now = Instant::now();
        let mut rate = Rate::new(24_000_000);
        assert!(rate.burst(now, 9000, false).is_none());
        assert_eq!(rate.update(now, 0, 1, None, None), None);
        assert_eq!(rate.update(now, 3, 2, None, None), Some(12_000_000));
        let mut b = rate.burst(now, 9000, false).unwrap();
        assert_eq!(b.deadline(6000), now);
        assert!(b.deadline(3000) > now);
        assert_eq!(b.deadline(100_000), now + Duration::from_millis(24));
        assert_eq!(
            rate.update(now + Duration::from_secs(1), 3, 2, None, None),
            None
        );
    }
    #[test]
    fn burst_respects_game_cadence_and_only_speeds_up_on_clean_feedback() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut rate = Rate::new(45_000_000);
        assert_eq!(rate.update(start, 15, 0, None, None), Some(22_500_000));
        let mut old = rate.burst(start, 45000, true).unwrap();
        assert_eq!(old.deadline(6000), start);
        assert!(old.deadline(30000) < at(6));
        assert!(old.deadline(9000) > at(5));
        assert_eq!(old.deadline(50000), start + Duration::from_micros(6250));
        let tail = |r: &Rate, now| r.burst(now, 22000, true).unwrap().deadline(22000) - now;
        let slow = tail(&rate, start);
        assert!(slow < Duration::from_millis(4));
        rate.update(at(500), 15, 0, Some(0.), None);
        assert_eq!(tail(&rate, at(1100)), slow);
        rate.update(at(1500), 15, 0, Some(0.), None);
        assert!(tail(&rate, at(1600)) < slow);
        assert_eq!(tail(&rate, at(2800)), slow);
        rate.update(at(3000), 15, 0, Some(0.), None);
        rate.update(at(3100), 16, 0, None, None);
        assert_eq!(tail(&rate, at(3100)), slow);
    }
}
