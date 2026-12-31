//! Credit limit and FIFO retirement are separate from the number of allocated
//! surfaces. In particular a four-surface pool need not add four frames of lag.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Submit,
    Retire,
    Either,
    Done,
}

pub struct Pipeline {
    total: usize,
    capacity: usize,
    pub sent: usize,
    pub received: usize,
    pub peak: usize,
}

impl Pipeline {
    pub fn new(total: usize, capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            total,
            capacity,
            sent: 0,
            received: 0,
            peak: 0,
        }
    }
    pub fn step(&self) -> Step {
        if self.received == self.total {
            Step::Done
        } else if self.sent == self.total || self.sent - self.received == self.capacity {
            Step::Retire
        } else if self.sent == self.received {
            Step::Submit
        } else {
            Step::Either
        }
    }
    /// Close admission without losing any accepted work.
    pub fn drain(&mut self) {
        self.total = self.sent;
    }

    pub fn submitted(&mut self) {
        debug_assert!(matches!(self.step(), Step::Submit | Step::Either));
        self.sent += 1;
        self.peak = self.peak.max(self.sent - self.received);
    }
    pub fn retired(&mut self) {
        debug_assert!(matches!(self.step(), Step::Retire | Step::Either));
        self.received += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_limit_stops_admission_and_retires_every_submission() {
        for depth in 1..=4 {
            let mut q = Pipeline::new(500, depth);
            for _ in 0..depth {
                q.submitted();
            }
            q.retired();
            q.drain();
            for _ in 1..depth {
                assert_eq!(q.step(), Step::Retire);
                q.retired();
            }
            assert_eq!(q.step(), Step::Done);
            assert_eq!(q.received, depth);
        }
    }

    #[test]
    fn never_recycles_in_flight_and_drains_in_order() {
        for depth in 1..=4 {
            for total in 0..=64 {
                for prefer_retire in [true, false] {
                    let mut q = Pipeline::new(total, depth);
                    let mut pool = [None; 4];
                    loop {
                        match q.step() {
                            Step::Done => break,
                            s if s == Step::Submit || (s == Step::Either && !prefer_retire) => {
                                assert!(pool[q.sent % 4].replace(q.sent).is_none());
                                q.submitted();
                            }
                            _ => {
                                assert_eq!(pool[q.received % 4].take(), Some(q.received));
                                q.retired();
                            }
                        }
                    }
                    assert_eq!(q.received, total);
                    assert_eq!(pool, [None; 4]);
                    assert_eq!(q.peak, total.min(if prefer_retire { 1 } else { depth }));
                }
            }
        }
    }
}
