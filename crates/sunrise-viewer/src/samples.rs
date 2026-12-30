//! Browser monotonic milliseconds. Media timestamps are opaque frame keys,
//! never subtracted from the local clock.
use std::collections::VecDeque;

#[derive(Default, Clone, Copy)]
pub struct Mean {
    sum: f64,
    count: u32,
}

impl Mean {
    pub fn add(&mut self, ms: f64) {
        if ms.is_finite() && ms >= 0. {
            self.sum += ms;
            self.count += 1;
        }
    }

    pub fn value(self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / f64::from(self.count))
    }
}

#[derive(Default)]
pub struct Inbound {
    pub ssrc: Option<f64>,
    pub decoded: Option<f64>,
    pub decode_seconds: Option<f64>,
    pub emitted: Option<f64>,
    pub buffer_seconds: Option<f64>,
    pub dropped: Option<f64>,
}

#[derive(Default, Debug, PartialEq)]
pub struct Interval {
    pub decode: Option<f64>,
    pub buffer: Option<f64>,
    pub dropped: Option<f64>,
}

impl Inbound {
    pub fn since(&self, prev: &Self) -> Interval {
        if self.ssrc != prev.ssrc {
            return Interval::default();
        }
        fn delta(a: Option<f64>, b: Option<f64>) -> Option<f64> {
            let value = a? - b?;
            (value.is_finite() && value >= 0.).then_some(value)
        }
        fn mean_ms(seconds: Option<f64>, n: Option<f64>) -> Option<f64> {
            Some(1000. * seconds? / n.filter(|v| *v > 0.)?)
        }
        Interval {
            decode: mean_ms(
                delta(self.decode_seconds, prev.decode_seconds),
                delta(self.decoded, prev.decoded),
            ),
            buffer: mean_ms(
                delta(self.buffer_seconds, prev.buffer_seconds),
                delta(self.emitted, prev.emitted),
            ),
            dropped: delta(self.dropped, prev.dropped),
        }
    }
}

// At most one outstanding request. The WebSocket reply can precede or
// follow the video. Match an exact frame even across the 32-bit RTP wrap.
// If the browser skipped that frame, expire it rather than invent a delay.
#[derive(Default)]
pub struct Probes {
    pending: Option<(u32, f64, Option<u64>)>,
    presented: VecDeque<(u64, f64)>,
    last: Option<(f64, f64)>,
}

impl Probes {
    pub fn start(&mut self, id: u32, t: f64) -> bool {
        if self.pending.is_some_and(|(_, start, _)| t - start < 2200.) {
            return false;
        }
        self.presented.clear();
        self.pending = Some((id, t, None));
        true
    }

    pub fn reply(&mut self, id: u32, stamp: u64) {
        let Some((expected, _, target)) = &mut self.pending else {
            return;
        };
        if *expected != id {
            return;
        }
        *target = Some(stamp);
        if let Some(&(_, at)) = self.presented.iter().find(|(key, _)| *key == stamp) {
            self.finish(at);
        }
    }

    pub fn present(&mut self, stamp: u64, at: f64) {
        if let Some((_, _, target)) = self.pending {
            if target == Some(stamp) {
                self.finish(at);
            } else if target.is_none() {
                if self.presented.len() >= 300 {
                    self.presented.pop_front();
                }
                self.presented.push_back((stamp, at));
            }
        }
    }

    fn finish(&mut self, at: f64) {
        if let Some((_, start, _)) = self.pending.take() {
            let ms = at - start;
            if (0.0..=2200.).contains(&ms) {
                self.last = Some((at, ms));
            }
        }
        self.presented.clear();
    }

    pub fn recent(&self, now: f64) -> Option<f64> {
        self.last
            .filter(|(at, _)| now - at <= 3000.)
            .map(|(_, ms)| ms)
    }
}
