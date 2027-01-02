//! A single unread raw screen image. The encoder samples at its own cadence.
//! Do not use this for compressed video, where later frames can need earlier ones.
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError, TryRecvError},
    },
    time::Duration,
};

type Slot<T> = Arc<Mutex<Option<T>>>;

pub(super) struct Sender<T> {
    slot: Slot<T>,
    wake: mpsc::SyncSender<()>,
}

pub(super) struct Receiver<T> {
    slot: Slot<T>,
    ready: mpsc::Receiver<()>,
}

pub(super) fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let slot = Arc::new(Mutex::new(None));
    let (wake, ready) = mpsc::sync_channel(1);
    (
        Sender {
            slot: slot.clone(),
            wake,
        },
        Receiver { slot, ready },
    )
}

impl<T> Sender<T> {
    pub(super) fn publish(&self, frame: T) {
        // Notify only on empty -> full. If the reader has already received
        // the notification but has not taken the image yet, replace it in
        // place. Drop superseded pixel buffers outside the critical section.
        let previous = self.slot.lock().unwrap().replace(frame);
        if previous.is_none() {
            let _ = self.wake.try_send(());
        }
    }
}

impl<T> Receiver<T> {
    fn take(&self) -> T {
        self.slot
            .lock()
            .unwrap()
            .take()
            .expect("one image per wake")
    }

    pub(super) fn try_recv(&self) -> Result<T, TryRecvError> {
        self.ready.try_recv()?;
        Ok(self.take())
    }

    pub(super) fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        self.ready.recv_timeout(timeout)?;
        Ok(self.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_before_first_sample_keeps_only_the_newest_image() {
        let (tx, rx) = channel();
        assert_eq!(
            rx.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Timeout)
        );
        let old = Arc::new(1);
        tx.publish(old.clone());
        for n in 2..=120 {
            tx.publish(Arc::new(n));
        }
        assert_eq!(Arc::strong_count(&old), 1);
        assert_eq!(*rx.recv_timeout(Duration::ZERO).unwrap(), 120);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        tx.publish(Arc::new(121));
        assert_eq!(*rx.try_recv().unwrap(), 121);
    }

    #[test]
    fn concurrent_samples_are_monotonic_and_deliver_the_last_image() {
        let (tx, rx) = channel();
        let worker = std::thread::spawn(move || {
            for n in 1..=20_000 {
                tx.publish(n);
            }
        });
        let mut last = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(n) => {
                    assert!(n > last);
                    last = n;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(e) => panic!("{e}"),
            }
        }
        worker.join().unwrap();
        assert_eq!(last, 20_000);
    }

    #[test]
    fn terminal_error_replaces_an_unread_frame_before_disconnect() {
        let (tx, rx) = channel();
        tx.publish(Ok(1));
        tx.publish(Err("capture closed"));
        drop(tx);
        assert_eq!(rx.try_recv(), Ok(Err("capture closed")));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    }
}
