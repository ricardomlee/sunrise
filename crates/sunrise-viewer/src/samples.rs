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

// A paint, or an estimated WebRTC display time, in the browser clock.
// Decode is a subinterval of receive-to-output, not an additional stage.
#[derive(Default, Clone, Copy)]
pub struct Paint {
    pub at: f64,
    pub received: Option<f64>,
    pub decode: Option<f64>,
    pub render_start: Option<f64>,
}

impl Paint {
    /// Two endpoints in the same browser clock, both from this frame.
    /// The first leg already contains decode. getStats jitter starts at
    /// the first packet, so it must never be subtracted from this span.
    pub fn composition_split(self) -> Option<(f64, f64)> {
        let received = self.received?;
        let submitted = self.render_start?;
        let before = submitted - received;
        let after = self.at - submitted;
        (received >= 0. && before >= 0. && after >= 0. && (before + after).is_finite())
            .then_some((before, after))
    }
}

#[derive(Clone, Copy)]
pub struct Trace {
    pub id: u32,
    pub total: f64,
    pub host: Option<[f64; 4]>,
    pub client: Option<f64>,
    pub decode: Option<f64>,
    pub render: Option<f64>,
    pub residual: Option<f64>,
    at: f64,
}

impl Trace {
    fn new(id: u32, start: f64, host: Option<[f64; 4]>, paint: Paint) -> Option<Self> {
        let total = paint.at - start;
        if !(0.0..=2200.).contains(&total) {
            return None;
        }
        let valid = |d: &f64| d.is_finite() && (0.0..=total).contains(d);
        let client = paint.received.map(|t| paint.at - t).filter(valid);
        let render = paint.render_start.map(|t| paint.at - t).filter(valid);
        // Includes the control uplink, host packetization and the return path.
        // Never convert media timestamps to browser time, or assume symmetric RTT.
        let residual = host
            .zip(client)
            .map(|(parts, playback)| total - parts.iter().sum::<f64>() - playback)
            .filter(valid);
        Some(Self {
            id,
            total,
            host,
            client,
            decode: paint.decode.filter(valid),
            render,
            residual,
            at: paint.at,
        })
    }

    // The Canvas sink may not have a receive timestamp. Splitting out
    // host wait needs only durations from this exact matched picture.
    pub fn wait_and_rest(&self) -> Option<(f64, f64)> {
        let host = self.host?;
        if host.iter().all(|v| v.is_finite() && *v >= 0.) && host.iter().sum::<f64>() <= self.total
        {
            Some((host[0], self.total - host[0]))
        } else {
            None
        }
    }

    // Local, single-sample diagnostics. Fields contain only a rolling id
    // and elapsed milliseconds. An unavailable interval stays absent.
    pub fn fields(&self) -> String {
        let mut line = format!("{} {:.4}", self.id, self.total);
        let value = |n: Option<f64>| n.map_or_else(|| "-".into(), |n| format!("{n:.4}"));
        for i in 0..4 {
            line.push(' ');
            line.push_str(&value(self.host.map(|parts| parts[i])));
        }
        for d in [self.residual, self.client, self.decode, self.render] {
            line.push(' ');
            line.push_str(&value(d));
        }
        line
    }
}

// Same browser clock and probe ID for both echoes. Keep waiting for the
// frame independently: either echo may arrive before or after the draw.
#[derive(Default, Clone, Copy)]
pub struct Echo {
    pub id: u32,
    pub start: f64,
    pub ws: Option<f64>,
    pub rtc: Option<f64>,
    pub rtc_first: bool,
}

impl Echo {
    pub fn record(&mut self, id: u32, t: f64, ws_ack: Option<bool>) {
        let elapsed = t - self.start;
        if self.id != id || !(0.0..=2200.).contains(&elapsed) {
            return;
        }
        match ws_ack {
            Some(rtc_first) if self.ws.is_none() => {
                self.rtc_first = rtc_first;
                self.ws = Some(elapsed);
            }
            None if self.rtc.is_none() => self.rtc = Some(elapsed),
            _ => {}
        }
    }
}

struct Request {
    id: u32,
    start: f64,
    stamp: Option<u64>,
    host: Option<[f64; 4]>,
}

/// Short, non-harmonic offsets for passive VDD probes. Long browser timers
/// can be rounded to display ticks even when an interval requests 751 ms.
/// 25 ms spans exactly three 120 Hz frames. Stride 7 visits every offset
/// before repeating. Stay above the nested-timer clamp.
#[derive(Default)]
pub struct ProbePhase(u8);

impl ProbePhase {
    pub fn next_delay_ms(&mut self) -> i32 {
        let delay = 4 + i32::from(self.0);
        self.0 = (self.0 + 7) % 25;
        delay
    }
}

// A WebSocket reply can precede or follow video. Match an exact frame
// across RTP wrap. Never substitute a neighbour for a skipped frame.
#[derive(Default)]
pub struct Probes {
    pending: Option<Request>,
    presented: VecDeque<(u64, Paint)>,
    last: Option<Trace>,
}

impl Probes {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn start(&mut self, id: u32, t: f64) -> bool {
        if self.pending.as_ref().is_some_and(|p| t - p.start < 2200.) {
            return false;
        }
        self.presented.clear();
        self.pending = Some(Request {
            id,
            start: t,
            stamp: None,
            host: None,
        });
        true
    }

    pub fn reply(&mut self, id: u32, stamp: u64, host: Option<[f64; 4]>) {
        let Some(p) = &mut self.pending else { return };
        if p.id != id || p.stamp.is_some() {
            return;
        }
        p.stamp = Some(stamp);
        p.host = host;
        if let Some(&(_, paint)) = self.presented.iter().find(|(key, _)| *key == stamp) {
            self.finish(paint);
        }
    }

    pub fn present(&mut self, stamp: u64, paint: Paint) {
        if let Some(p) = &self.pending {
            if p.stamp == Some(stamp) {
                self.finish(paint);
            } else if p.stamp.is_none() {
                if self.presented.len() >= 300 {
                    self.presented.pop_front();
                }
                self.presented.push_back((stamp, paint));
            }
        }
    }

    fn finish(&mut self, paint: Paint) {
        if let Some(p) = self.pending.take() {
            self.last = Trace::new(p.id, p.start, p.host, paint);
        }
        self.presented.clear();
    }

    pub fn recent(&self, now: f64) -> Option<Trace> {
        self.last.filter(|row| now - row.at <= 3000.)
    }
}
