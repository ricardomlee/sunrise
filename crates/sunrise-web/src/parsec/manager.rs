//! Serialize display ownership independently of video transport. The capture
//! thread, not the HTTP request, holds the lease until WGC and NVENC are gone.
use anyhow::{Result, anyhow, ensure};
use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub trait Display: Sized + 'static {
    type Binding: Copy + Send + 'static;
    fn verify(&self) -> Result<Self::Binding>;
    fn remove(self) -> Result<()>;
}

enum Message<B> {
    Acquire(Sender<Result<B>>),
    Release(bool),
    Shutdown,
}

#[derive(Clone)]
pub struct Client<B>(Sender<Message<B>>);

pub struct Manager<B> {
    pub client: Client<B>,
    worker: Option<JoinHandle<Result<()>>>,
}

pub struct Lease<B> {
    pub binding: B,
    pub allow_reconnect: bool,
    tx: Sender<Message<B>>,
}

impl<B> Drop for Lease<B> {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Release(self.allow_reconnect));
    }
}

impl<B: Copy + Send + 'static> Client<B> {
    pub fn acquire(&self) -> Result<Lease<B>> {
        let (tx, rx) = mpsc::channel();
        self.0
            .send(Message::Acquire(tx))
            .map_err(|_| anyhow!("display manager stopped"))?;
        let binding = rx
            .recv()
            .map_err(|_| anyhow!("display manager unavailable"))??;
        Ok(Lease {
            binding,
            tx: self.0.clone(),
            allow_reconnect: false,
        })
    }
}

impl<B: Copy + Send + 'static> Manager<B> {
    pub fn start<D: Display<Binding = B>>(
        grace: Duration,
        create: impl Fn() -> Result<D> + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("sunrise-display".into())
            .spawn(move || run(rx, grace, create))?;
        Ok(Self {
            client: Client(tx),
            worker: Some(worker),
        })
    }
}

impl<B> Manager<B> {
    pub fn shutdown(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            let _ = self.client.0.send(Message::Shutdown);
            worker
                .join()
                .map_err(|_| anyhow!("display manager panicked"))??;
        }
        Ok(())
    }
}

impl<B> Drop for Manager<B> {
    fn drop(&mut self) {
        if let Err(e) = self.shutdown() {
            tracing::error!("display cleanup failed: {e:#}");
        }
    }
}

fn run<D: Display>(
    rx: Receiver<Message<D::Binding>>,
    grace: Duration,
    create: impl Fn() -> Result<D>,
) -> Result<()> {
    let mut display: Option<D> = None;
    let mut deadline: Option<Instant> = None;
    loop {
        // While idle, periodically check the console and binding. Never let
        // a newly arrived request extend a lease that already expired.
        let message = if let Some(until) = deadline {
            match rx.recv_timeout(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1)),
            ) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Disconnected) => Some(Message::Shutdown),
                Err(RecvTimeoutError::Timeout) => None,
            }
        } else {
            Some(rx.recv().unwrap_or(Message::Shutdown))
        };
        if let Some(until) = deadline {
            let idle = display.as_ref().expect("idle lease");
            if Instant::now() >= until || idle.verify().is_err() {
                deadline = None;
                display.take().unwrap().remove()?;
            }
        }
        match message {
            Some(Message::Acquire(reply)) => {
                if display.is_some() && deadline.is_none() {
                    let _ = reply.send(Err(anyhow!("display already in use")));
                    continue;
                }
                deadline = None;
                let result = (|| {
                    if display.is_none() {
                        display = Some(create()?);
                    }
                    display.as_ref().unwrap().verify()
                })();
                let failed = result.is_err();
                let cancelled = reply.send(result).is_err();
                if failed || cancelled {
                    if let Some(screen) = display.take() {
                        screen.remove()?;
                    }
                }
            }
            Some(Message::Release(hold)) => {
                ensure!(
                    display.is_some() && deadline.is_none(),
                    "unexpected display release"
                );
                if hold {
                    deadline = Some(Instant::now() + grace);
                } else {
                    display.take().unwrap().remove()?;
                }
            }
            Some(Message::Shutdown) => {
                return display.map_or(Ok(()), Display::remove);
            }
            None => {}
        }
    }
}

// The VDD index is not a Windows DISPLAY number. Driver 0.45 publishes
// its own display-config target IDs, starting at 0x100.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Slot(u32);

impl Slot {
    pub fn new(index: u32) -> Result<Self> {
        ensure!(index < 16, "invalid VDD index");
        Ok(Self(index))
    }
    pub fn target(self) -> u32 {
        0x100 + self.0
    }
    pub fn removal(self) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        bytes[1..5].copy_from_slice(&self.0.to_le_bytes());
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    };

    #[derive(Clone, Default)]
    struct Fake {
        next: Arc<AtomicUsize>,
        removed: Arc<AtomicUsize>,
        invalid: Arc<AtomicBool>,
        fail_remove: bool,
    }
    impl Fake {
        fn manager(&self, grace: Duration) -> Manager<usize> {
            let f = self.clone();
            Manager::start(grace, move || {
                f.next.fetch_add(1, SeqCst);
                Ok(f.clone())
            })
            .unwrap()
        }
    }
    impl Display for Fake {
        type Binding = usize;
        fn verify(&self) -> Result<usize> {
            ensure!(!self.invalid.load(SeqCst), "target changed");
            Ok(self.next.load(SeqCst))
        }
        fn remove(self) -> Result<()> {
            self.removed.fetch_add(1, SeqCst);
            ensure!(!self.fail_remove, "removal failed");
            Ok(())
        }
    }
    #[test]
    fn idle_start_transport_switch_and_explicit_stop() {
        let f = Fake::default();
        let mut manager = f.manager(Duration::from_secs(15));
        assert_eq!(f.next.load(SeqCst), 0);
        let mut a = manager.client.acquire().unwrap();
        assert_eq!(a.binding, 1);
        assert!(manager.client.acquire().is_err());
        a.allow_reconnect = true;
        drop(a);
        let b = manager.client.acquire().unwrap();
        assert_eq!(b.binding, 1);
        assert_eq!(f.removed.load(SeqCst), 0);
        drop(b);
        let c = manager.client.acquire().unwrap();
        assert_eq!(c.binding, 2);
        assert_eq!(f.removed.load(SeqCst), 1);
        manager.shutdown().unwrap();
        drop(c);
        assert_eq!(f.removed.load(SeqCst), 2);
    }
    #[test]
    fn grace_expires_without_another_request() {
        let f = Fake::default();
        let mut manager = f.manager(Duration::from_millis(15));
        let mut a = manager.client.acquire().unwrap();
        a.allow_reconnect = true;
        drop(a);
        let deadline = Instant::now() + Duration::from_secs(3);
        while f.removed.load(SeqCst) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.removed.load(SeqCst), 1);
        manager.shutdown().unwrap();
        assert_eq!(f.removed.load(SeqCst), 1);
    }
    #[test]
    fn failed_verification_rolls_back_and_cleanup_error_disables_new_requests() {
        let f = Fake {
            fail_remove: true,
            ..Default::default()
        };
        f.invalid.store(true, SeqCst);
        let mut manager = f.manager(Duration::from_secs(15));
        assert!(manager.client.acquire().is_err());
        assert!(manager.client.acquire().is_err());
        assert!(manager.shutdown().is_err());
        assert_eq!(f.next.load(SeqCst), 1);
        assert_eq!(f.removed.load(SeqCst), 1);
    }
    #[test]
    fn unavailable_driver_never_removes_an_existing_screen() {
        let mut manager = Manager::start(Duration::ZERO, || -> Result<Fake> {
            anyhow::bail!("other controller present")
        })
        .unwrap();
        assert!(manager.client.acquire().is_err());
        manager.shutdown().unwrap();
    }
    #[test]
    fn only_remove_returned_slot() {
        for i in 0..16 {
            let slot = Slot::new(i).unwrap();
            assert_eq!(slot.target(), 256 + i);
            let buf = slot.removal();
            assert_eq!(buf[1], i as u8);
            assert_eq!(buf.iter().map(|&n| u32::from(n)).sum::<u32>(), i);
        }
        assert!(Slot::new(16).is_err() && Slot::new(u32::MAX).is_err());
    }
}
