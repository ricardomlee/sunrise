//! Transfer ownership of one slot per submission. Completions travel back
//! in order. Full queues skip an input tick instead of blocking the producer.
use anyhow::{Result, bail, ensure};
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
};

enum Output<'a, T> {
    Inline(&'a mut dyn FnMut(&mut T) -> Result<()>),
    Worker(SyncSender<T>, Receiver<T>),
}

pub struct Ring<'a, T> {
    idle: VecDeque<T>,
    reserve: usize,
    depth: usize,
    output: Output<'a, T>,
}

impl<T> Ring<'_, T> {
    pub fn available(&mut self) -> Result<bool> {
        if let Output::Worker(_, rx) = &self.output {
            loop {
                match rx.try_recv() {
                    Ok(slot) => self.idle.push_back(slot),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => bail!("output worker stopped"),
                }
            }
        }
        Ok(self.idle.len() > self.reserve)
    }

    pub fn submit(&mut self, start: impl FnOnce(&mut T) -> Result<()>) -> Result<()> {
        ensure!(self.idle.len() > self.reserve, "submission without credit");
        let mut slot = self.idle.pop_front().unwrap();
        start(&mut slot)?;
        match &mut self.output {
            Output::Inline(finish) => {
                finish(&mut slot)?;
                self.idle.push_back(slot);
            }
            Output::Worker(tx, _) => {
                tx.try_send(slot)
                    .map_err(|_| anyhow::anyhow!("output queue unavailable"))?;
            }
        }
        Ok(())
    }

    // Used for the unpaced warmup and the final drain only.
    pub fn wait_one(&mut self) -> Result<()> {
        let Output::Worker(_, rx) = &self.output else {
            bail!("no pending output")
        };
        self.idle
            .push_back(rx.recv().map_err(|_| anyhow::anyhow!("missing output"))?);
        Ok(())
    }

    pub fn drain(&mut self) -> Result<()> {
        while self.idle.len() < self.reserve + self.depth {
            self.wait_one()?;
        }
        Ok(())
    }
}

pub fn run<T: Send, R>(
    idle: VecDeque<T>,
    depth: usize,
    asynchronous: bool,
    mut finish: impl FnMut(&mut T) -> Result<()> + Send,
    produce: impl FnOnce(Ring<'_, T>) -> Result<R>,
) -> Result<R> {
    ensure!((1..=idle.len()).contains(&depth), "invalid queue depth");
    let reserve = idle.len() - depth;
    if !asynchronous {
        ensure!(depth == 1, "inline mode has one outstanding frame");
        return produce(Ring {
            idle,
            reserve,
            depth,
            output: Output::Inline(&mut finish),
        });
    }

    std::thread::scope(|scope| {
        let (tx, submitted) = sync_channel(depth);
        let (done, rx) = sync_channel(depth);
        let worker = scope.spawn(move || -> Result<()> {
            for mut slot in submitted {
                finish(&mut slot)?;
                if done.send(slot).is_err() {
                    break;
                }
            }
            Ok(())
        });
        let result = produce(Ring {
            idle,
            reserve,
            depth,
            output: Output::Worker(tx, rx),
        });
        // Dropping the ring closes both channels, including on early errors.
        // Preserve the underlying NVENC error over a secondary channel error.
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("output thread panicked"))??;
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_fifo_recycles_every_slot_and_drains_partial_batch() {
        for (depth, asynchronous) in [(1, false), (1, true), (2, true)] {
            let mut seen = Vec::new();
            run(
                VecDeque::from([0; 4]),
                depth,
                asynchronous,
                |slot| {
                    seen.push(*slot);
                    Ok(())
                },
                |mut ring| {
                    for id in 0..97 {
                        if !ring.available()? {
                            ring.wait_one()?;
                        }
                        ring.submit(|slot| {
                            *slot = id;
                            Ok(())
                        })?;
                        assert!(ring.idle.len() >= 4 - depth);
                    }
                    ring.drain()?;
                    assert_eq!(ring.idle.len(), 4);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(seen, (0..97).collect::<Vec<_>>());
        }
    }

    #[test]
    fn worker_failure_wakes_waiter_and_preserves_cause() {
        let err = run(
            VecDeque::from([0; 4]),
            2,
            true,
            |_| bail!("test lock failure"),
            |mut ring| {
                ring.submit(|_| Ok(()))?;
                ring.drain()
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "test lock failure");
    }

    #[test]
    fn does_not_queue_a_third_frame_or_hang_on_producer_failure() {
        let err = run(
            VecDeque::from([0; 4]),
            2,
            true,
            |_| Ok(()),
            |mut ring| {
                for _ in 0..2 {
                    ring.submit(|_| Ok(()))?;
                }
                ring.submit(|_| panic!("out of credits"))
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "submission without credit");
    }
}
