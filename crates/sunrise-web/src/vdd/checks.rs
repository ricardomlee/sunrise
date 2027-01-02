//! A WTS RPC can be descheduled for several refresh intervals. Keep it
//! off the device read thread without ever releasing an unchecked picture.
use super::SessionCheck;
use anyhow::{Context, Result, ensure};
use std::{
    sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    thread,
    time::{Duration, Instant},
};
use sunrise_media_engine::CaptureClock;

pub(super) struct Checks<T = SessionCheck> {
    request: SyncSender<Instant>,
    response: Receiver<Result<T>>,
    pending: bool,
}

impl Checks {
    pub(super) fn start() -> Result<Self> {
        let clock = CaptureClock::new()?;
        Self::spawn(move || {
            let started = clock.now();
            let session = crate::session::console_session()?;
            Ok(SessionCheck {
                started,
                session,
                rpc_us: ((clock.now() - started) / 10).min(u32::MAX.into()) as u32,
            })
        })
    }
}

impl Checks<()> {
    /// Always join the fresh protocol check, even if the local checks
    /// failed. The next action cannot consume this action's reply.
    pub(super) fn verify_with<T>(&mut self, local: impl FnOnce() -> Result<T>) -> Result<T> {
        self.begin()?;
        let result = local();
        self.take()?.context("missing VDD input protocol check")?;
        result
    }
}

impl<T: Send + 'static> Checks<T> {
    pub(super) fn spawn(mut query: impl FnMut() -> Result<T> + Send + 'static) -> Result<Self> {
        let (request, rx) = sync_channel::<Instant>(1);
        let (tx, response) = sync_channel(1);
        // Only this lease owns the channels. The helper can neither access
        // a frame nor hold the device open during cancellation or a timeout.
        thread::Builder::new()
            .name("sunrise-vdd-wts".into())
            .spawn(move || {
                let _schedule = super::schedule_media_thread();
                while let Ok(start) = rx.recv() {
                    if let Some(delay) = start.checked_duration_since(Instant::now()) {
                        thread::sleep(delay);
                    }
                    let result = query();
                    let failed = result.is_err();
                    if tx.send(result).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            request,
            response,
            pending: false,
        })
    }

    pub(super) fn pending(&self) -> bool {
        self.pending
    }

    pub(super) fn begin(&mut self) -> Result<()> {
        self.begin_at(Instant::now())
    }

    pub(super) fn begin_at(&mut self, start: Instant) -> Result<()> {
        ensure!(!self.pending, "duplicate VDD session check");
        self.request
            .try_send(start)
            .context("start VDD session check")?;
        self.pending = true;
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Result<Option<T>> {
        if !self.pending {
            return Ok(None);
        }
        match self.response.try_recv() {
            Ok(check) => {
                self.pending = false;
                check.map(Some)
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => anyhow::bail!("VDD session helper exited"),
        }
    }

    pub(super) fn take(&mut self) -> Result<Option<T>> {
        if !self.pending {
            return Ok(None);
        }
        let check = self
            .response
            .recv_timeout(Duration::from_secs(1))
            .context("VDD session check unavailable")??;
        self.pending = false;
        Ok(Some(check))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_requires_both_fresh_results_and_never_replays_a_reply() -> Result<()> {
        let mut attempt = 0;
        let mut checks = Checks::spawn(move || {
            attempt += 1;
            ensure!(attempt < 3, "protocol changed");
            Ok(())
        })?;
        assert!(
            checks
                .verify_with::<()>(|| anyhow::bail!("display changed"))
                .is_err()
        );
        assert!(!checks.pending());
        assert_eq!(checks.verify_with(|| Ok(42))?, 42);
        assert!(
            matches!(checks.verify_with(|| Ok(43)), Err(e) if e.to_string() == "protocol changed")
        );
        assert!(checks.verify_with(|| Ok(44)).is_err());
        Ok(())
    }

    #[test]
    fn pending_query_stays_armed_and_a_late_error_stops_capture() -> Result<()> {
        let (release, gate) = sync_channel(1);
        let mut checks = Checks::<()>::spawn(move || {
            gate.recv_timeout(Duration::from_secs(2))?;
            anyhow::bail!("detached")
        })?;
        checks.begin()?;
        assert!(checks.poll()?.is_none());
        assert!(checks.pending());
        assert!(checks.begin().is_err());
        release.send(())?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match checks.poll() {
                Ok(None) if Instant::now() < deadline => thread::yield_now(),
                Err(e) if e.to_string() == "detached" => break,
                _ => panic!("lost worker failure"),
            }
        }
        Ok(())
    }

    #[test]
    fn only_one_query_can_run_and_each_result_is_consumed_once() -> Result<()> {
        let (release, gate) = sync_channel(1);
        let mut checks = Checks::spawn(move || {
            Ok(SessionCheck {
                session: gate.recv_timeout(Duration::from_secs(2))?,
                started: 1,
                rpc_us: 0,
            })
        })?;
        assert!(checks.take()?.is_none());
        for session in [2, 3] {
            checks.begin()?;
            assert!(checks.pending());
            assert!(checks.begin().is_err());
            release.send(session)?;
            assert_eq!(checks.take()?.unwrap().session, session);
            assert!(checks.take()?.is_none());
        }
        Ok(())
    }

    #[test]
    fn scheduled_query_runs_once_at_or_after_its_deadline() -> Result<()> {
        let due = Instant::now() + Duration::from_millis(6);
        let mut checks = Checks::spawn(move || {
            ensure!(
                Instant::now() >= due,
                "WTS query started before the estimate"
            );
            Ok(SessionCheck {
                session: 7,
                started: 1,
                rpc_us: 0,
            })
        })?;
        checks.begin_at(due)?;
        assert!(checks.begin().is_err());
        assert_eq!(checks.take()?.unwrap().session, 7);
        assert!(checks.take()?.is_none());
        Ok(())
    }

    #[test]
    fn failed_query_cannot_be_treated_as_a_missed_prediction() -> Result<()> {
        let mut checks = Checks::<()>::spawn(|| anyhow::bail!("session changed"))?;
        checks.begin()?;
        assert!(matches!(checks.take(), Err(e) if e.to_string() == "session changed"));
        assert!(checks.begin().is_err());
        Ok(())
    }
}
