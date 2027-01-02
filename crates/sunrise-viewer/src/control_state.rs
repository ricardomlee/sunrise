//! A resume acknowledgement can cross another blur or settings change.
//! Only Active and Locked send input. Pausing discards pointer lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    Settings,
    Away,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Standard,
    Admin,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlState {
    #[default]
    Idle,
    Requesting(Grant),
    Active(Grant),
    Locked(Grant),
    Paused(Grant, Pause),
    Resuming(Grant, Option<Pause>),
}
use ControlState::*;

impl ControlState {
    pub fn requested(self) -> bool {
        self != Idle
    }
    pub fn controlling(self) -> bool {
        matches!(self, Active(_) | Locked(_))
    }
    pub fn resuming(self) -> bool {
        matches!(self, Resuming(..))
    }
    pub fn grant(self) -> Option<Grant> {
        match self {
            Idle => None,
            Requesting(g) | Active(g) | Locked(g) | Paused(g, _) | Resuming(g, _) => Some(g),
        }
    }
    pub fn paused(self) -> Option<Pause> {
        match self {
            Paused(_, p) | Resuming(_, Some(p)) => Some(p),
            _ => None,
        }
    }
    pub fn lock(self) -> Self {
        match self {
            Active(g) => Locked(g),
            other => other,
        }
    }
    pub fn suspend(self, reason: Pause) -> Self {
        // Losing focus always takes precedence over closing the panel.
        let reason = if self.paused() == Some(Pause::Away) {
            Pause::Away
        } else {
            reason
        };
        match self {
            Resuming(g, _) => Resuming(g, Some(reason)),
            Active(g) | Locked(g) | Paused(g, _) => Paused(g, reason),
            Idle | Requesting(_) => Idle,
        }
    }
    pub fn resume(self) -> Self {
        match self {
            Paused(g, _) | Resuming(g, _) => Resuming(g, None),
            other => other,
        }
    }
    pub fn acknowledge(self, grant: Grant) -> Self {
        if self.grant() != Some(grant) {
            return Idle;
        }
        match self {
            Requesting(g) | Resuming(g, None) => Active(g),
            Resuming(g, Some(p)) => Paused(g, p),
            Active(_) | Locked(_) => self,
            _ => Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Grant::*;
    use Pause::*;
    #[test]
    fn late_resume_after_blur_never_activates_devices() {
        for grant in [Admin, Standard] {
            let active = Requesting(grant).acknowledge(grant).lock();
            assert!(active.requested() && active.controlling());
            let pending = active.suspend(Settings).resume();
            assert!(pending.resuming() && !pending.controlling());
            let paused = pending.suspend(Away).suspend(Settings).acknowledge(grant);
            assert_eq!(paused, Paused(grant, Away));
            assert_eq!(paused.lock(), paused);
            assert_eq!(paused.resume().acknowledge(grant), Active(grant));
        }
    }
    #[test]
    fn cancellation_and_wrong_grant_fail_closed() {
        assert_eq!(Requesting(Admin).suspend(Away).acknowledge(Admin), Idle);
        assert_eq!(Requesting(Standard).acknowledge(Admin), Idle);
        assert_eq!(Paused(Admin, Settings).resume().acknowledge(Standard), Idle);
        assert_eq!(Idle.lock(), Idle);
    }
    #[test]
    fn settings_reopened_and_closed_during_resume_has_one_reply() {
        let pending = Paused(Standard, Settings).resume();
        assert_eq!(pending.suspend(Settings).resume(), pending);
        assert_eq!(pending.acknowledge(Standard), Active(Standard));
    }
}
