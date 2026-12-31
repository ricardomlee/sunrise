//! Timestamp one actual WGC notification. A repeated texture has no Arrival.
use std::time::Instant;

pub struct Arrival {
    pub delivered: Instant,
    pub stamp: Option<u64>,
}

impl Arrival {
    /// Do not let a late callback promote an older picture into a probe.
    /// Conversely, a time beyond callback entry cannot be an acquisition
    /// time. In that case use the observed delivery, never the encoder poll.
    pub fn sample(&self, source: Option<Instant>) -> Instant {
        source.map_or(self.delivered, |s| s.min(self.delivered))
    }
}

#[derive(Default)]
pub struct Observations {
    pub taken: u64,
    pub ahead_delivery: u64,
    pub ahead_poll: u64,
    pub unavailable: u64,
}

impl Observations {
    pub fn take(&mut self, arrival: Arrival, source: Option<Instant>) -> Instant {
        self.taken += 1;
        match (arrival.stamp, source) {
            (None | Some(0), _) => self.unavailable += 1,
            // An out-of-range Windows timestamp is also unusable.
            (_, None) => self.ahead_poll += 1,
            (_, Some(t)) if t > arrival.delivered => self.ahead_delivery += 1,
            _ => {}
        }
        arrival.sample(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn old_picture_is_not_promoted_by_a_late_notification() {
        let mut obs = Observations::default();
        let before = Instant::now();
        let marker = before + Duration::from_millis(2);
        let delivered = marker + Duration::from_millis(3);
        let arrival = Arrival {
            delivered,
            stamp: Some(123),
        };
        assert!(obs.take(arrival, Some(before)) < marker);
        assert_eq!(obs.ahead_delivery, 0);
    }

    #[test]
    fn missing_or_forward_clock_uses_callback_once_and_never_the_later_poll() {
        let delivered = Instant::now();
        let marker = delivered + Duration::from_millis(1);
        let mut obs = Observations::default();
        for (stamp, source) in [
            (Some(1), Some(marker)),
            (Some(2), None),
            (Some(0), None),
            (None, None),
        ] {
            let mut slot = Some(Arrival { delivered, stamp });
            assert_eq!(obs.take(slot.take().unwrap(), source), delivered);
            assert!(slot.take().is_none());
        }
        assert_eq!(
            (
                obs.taken,
                obs.ahead_delivery,
                obs.ahead_poll,
                obs.unavailable
            ),
            (4, 1, 1, 2)
        );
    }
}
