//! A synchronous device call or pipe write can outlive the host's timeout.
//! Only the isolated capture worker can retire itself. The normal supervisor
//! then starts its replacement. No extra signal, lock or wait per picture.
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Deadline(AtomicU64);

impl Deadline {
    fn arm(&self, op: u32, now_ms: u64) {
        // Leave the host time to abandon its transaction first. Display
        // transitions have separate, much longer deadlines than reads.
        let budget = match op {
            super::NEXT | super::REFRESH => 1500,
            super::SELECT_MODE => 13000,
            _ => 8000,
        };
        self.0.store(now_ms + budget, Ordering::Release);
    }

    fn expired(&self, now_ms: u64) -> bool {
        let until = self.0.load(Ordering::Acquire);
        until != 0 && now_ms >= until
    }
}

pub(super) struct Watchdog {
    epoch: Instant,
    deadline: Arc<Deadline>,
}

impl Watchdog {
    pub(super) fn start() -> std::io::Result<Self> {
        let epoch = Instant::now();
        let deadline = Arc::new(Deadline::default());
        let weak = Arc::downgrade(&deadline);
        thread::Builder::new()
            .name("capture-watchdog".into())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_millis(250));
                    let Some(active) = weak.upgrade() else { return };
                    if active.expired(epoch.elapsed().as_millis() as u64) {
                        // Do not block on logging or acquiring a device lock here.
                        std::process::exit(1);
                    }
                }
            })?;
        Ok(Self { epoch, deadline })
    }

    pub(super) fn begin(&self, op: u32) {
        self.deadline
            .arm(op, self.epoch.elapsed().as_millis() as u64);
    }

    pub(super) fn idle(&self) {
        self.deadline.0.store(0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NEXT, OPEN, REFRESH, SELECT_MODE};
    use super::*;

    #[test]
    fn idle_stream_and_slow_modeset_are_not_blocked_reads() {
        let w = Watchdog {
            epoch: Instant::now(),
            deadline: Arc::default(),
        };
        let d = &w.deadline;
        assert!(!d.expired(60000));
        d.arm(NEXT, 0);
        assert!(!d.expired(1200));
        d.arm(REFRESH, 1300);
        assert!(!d.expired(1600));
        assert!(d.expired(2800));
        w.idle();
        assert!(!d.expired(60000));
        d.arm(OPEN, 100);
        assert!(!d.expired(7100));
        d.arm(SELECT_MODE, 200);
        assert!(!d.expired(12200));
        assert!(d.expired(13200));
    }
}
