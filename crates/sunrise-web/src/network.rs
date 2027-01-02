//! Per-desktop video adaptation. The sender owns the controller. The
//! authenticated companion can change preferences and the video ceiling
//! or supply one recent delivery sample. It cannot change the frame rate,
//! display or codec.
use std::{
    sync::{
        Mutex,
        atomic::{AtomicU8, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use sunrise_types::VideoCodec;

const FLOOR: u32 = 2_000_000;
const FRESH: Duration = Duration::from_millis(1600);
pub const INTERVAL: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Preference {
    Stable,
    #[default]
    Balanced,
    Quality,
}

impl Preference {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "stable" => Self::Stable,
            "balanced" => Self::Balanced,
            "quality" => Self::Quality,
            _ => return None,
        })
    }

    fn policy(self) -> Policy {
        match self {
            Self::Stable => Policy {
                start: 8_000_000,
                hold: 540,
                cut: 750,
                rise_ms: 3000,
                guard_secs: 20,
            },
            Self::Balanced => Policy {
                start: 12_000_000,
                hold: 720,
                cut: 880,
                rise_ms: 950,
                guard_secs: 8,
            },
            Self::Quality => Policy {
                start: 16_000_000,
                hold: 795,
                cut: 900,
                rise_ms: 750,
                guard_secs: 0,
            },
        }
    }
}

// Assembly thresholds in thousandths of elapsed receive time. All modes
// keep the same pacing deadlines, loss protection and playout delay.
struct Policy {
    start: u32,
    hold: u32,
    cut: u32,
    rise_ms: u64,
    guard_secs: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settings {
    limit: u32,
    preference: Preference,
}

impl Settings {
    pub fn from_headers(
        headers: &axum::http::HeaderMap,
        desktop: bool,
    ) -> Result<Option<Self>, ()> {
        let read = |name: &'static str| {
            let mut values = headers.get_all(name).iter();
            let text = values
                .next()
                .map(|h| h.to_str())
                .transpose()
                .map_err(|_| ())?;
            if values.next().is_some() {
                return Err(());
            }
            Ok(text)
        };
        let limit = read("x-sunrise-limit")?;
        let preference = read("x-sunrise-preference")?;
        if !desktop {
            return if limit.is_none() && preference.is_none() {
                Ok(None)
            } else {
                Err(())
            };
        }
        Ok(Some(Self {
            limit: parse_limit(limit.unwrap_or("0")).ok_or(())?,
            preference: Preference::parse(preference.unwrap_or("balanced")).ok_or(())?,
        }))
    }
}

pub fn parse_limit(value: &str) -> Option<u32> {
    if !value.bytes().all(|v| v.is_ascii_digit()) || value.len() > 2 {
        return None;
    }
    match value.parse::<u32>().ok()? {
        0 => Some(0),
        mbps @ 2..=45 => Some(mbps * 1_000_000),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Delivery {
    rate: u32,
    lost_per_mille: u32,
    buffer_ms: u32,
    assembly_per_mille: u32,
}

impl Delivery {
    fn parse(line: &str) -> Option<Self> {
        let mut f = line.split(' ');
        let mut read = |max| f.next()?.parse::<u32>().ok().filter(|v| *v <= max);
        let sample = Self {
            rate: read(200_000)? * 1000,
            lost_per_mille: read(1000)?,
            buffer_ms: read(5000)?,
            assembly_per_mille: read(1000)?,
        };
        f.next().is_none().then_some(sample)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Phase {
    Starting,
    Steady,
    Limited,
    Loss,
    Queue,
    Recovering,
    Waiting,
    Headroom,
    Cautious,
}

pub struct Network {
    codec: VideoCodec,
    mode_budget: u32,
    max: u32,
    limit: AtomicU32,
    preference: AtomicU8,
    phase: AtomicU8,
    sample: Mutex<Option<(Instant, Delivery)>>,
}

impl Network {
    pub fn new(max: u32, settings: Settings, codec: VideoCodec) -> Self {
        Self {
            codec,
            mode_budget: max,
            max,
            limit: AtomicU32::new(settings.limit),
            preference: AtomicU8::new(settings.preference as u8),
            phase: AtomicU8::new(Phase::Starting as u8),
            sample: Mutex::default(),
        }
    }

    // Both capture APIs get the same resolution-based quality budget.
    // The VDD's independent hard limit still applies to every update.
    pub fn with_mode_budget(mut self, bps: u32) -> Self {
        self.mode_budget = bps;
        self
    }

    pub fn set_limit(&self, limit: u32) {
        self.limit.store(limit, Relaxed);
    }

    pub fn set_preference(&self, pref: Preference) {
        self.preference.store(pref as u8, Relaxed);
    }

    fn preference(&self) -> Preference {
        match self.preference.load(Relaxed) {
            n if n == Preference::Stable as u8 => Preference::Stable,
            n if n == Preference::Quality as u8 => Preference::Quality,
            _ => Preference::Balanced,
        }
    }

    fn ceiling(&self) -> u32 {
        match self.limit.load(Relaxed) {
            0 => {
                // CBR can keep filling a fast path even when AV1 has
                // already preserved the menu detail. Scale automatic
                // headroom with the mode; a manual cap remains explicit.
                let tenths = match (self.codec, self.preference()) {
                    (VideoCodec::H264, _) => return self.max,
                    (VideoCodec::Av1, Preference::Stable) => 3,
                    (VideoCodec::Av1, Preference::Balanced) => 4,
                    (VideoCodec::Av1, Preference::Quality) => 6,
                    (VideoCodec::Hevc, Preference::Stable) => 5,
                    (VideoCodec::Hevc, Preference::Balanced) => 6,
                    (VideoCodec::Hevc, Preference::Quality) => 8,
                };
                (self.mode_budget / 10 * tenths / 1_000_000 * 1_000_000).clamp(FLOOR, self.max)
            }
            n => n.clamp(FLOOR, self.max),
        }
    }

    pub fn initial(&self) -> u32 {
        // Start efficient encoders with smaller bursts. The user's limit
        // and live congestion feedback still govern the full range.
        let start = self.preference().policy().start;
        self.ceiling().min(match self.codec {
            VideoCodec::H264 => start,
            VideoCodec::Av1 => start * 2 / 3,
            VideoCodec::Hevc => start * 4 / 5,
        })
    }

    pub fn status(&self) -> (u32, u8) {
        (self.ceiling(), self.phase.load(Relaxed))
    }

    pub fn received(&self, line: &str) {
        let Some(value) = Delivery::parse(line) else {
            return;
        };
        let now = Instant::now();
        if let Ok(mut slot) = self.sample.try_lock()
            && slot.is_none_or(|(prev, _)| now.duration_since(prev) >= Duration::from_millis(350))
        {
            *slot = Some((now, value));
        }
    }
}

pub struct Report {
    pub at: Instant,
    pub bytes: u64,
    pub nacks: u64,
    pub retransmits: u32,
    pub plis: u64,
    pub loss: Option<f32>,
    pub rtt: Option<Duration>,
}

pub struct Controller {
    pub target: u32,
    nacks: u64,
    plis: u64,
    bytes: u64,
    measured: Instant,
    load: u32,
    best: Option<Duration>,
    elevated_since: Option<Instant>,
    last_rr: Option<Instant>,
    last_rx: Option<Instant>,
    high: u8,
    saturated: u8,
    clean: Option<Instant>,
    last_cut: Option<Instant>,
    // Before a mild reduction, retain the pre-cut rate only for the
    // current feedback window. A real burst can supersede that reduction.
    before_mild_cut: Option<u32>,
    last_pressure: Option<Instant>,
    preference: Option<Preference>,
    repair: Option<Instant>,
    last_change: Instant,
    phase: Phase,
}

impl Controller {
    pub fn new(target: u32, now: Instant) -> Self {
        Self {
            target,
            nacks: 0,
            plis: 0,
            bytes: 0,
            measured: now,
            load: 0,
            best: None,
            elevated_since: None,
            saturated: 0,
            last_rr: None,
            last_rx: None,
            high: 0,
            clean: None,
            last_cut: None,
            before_mild_cut: None,
            last_pressure: None,
            preference: None,
            repair: None,
            last_change: now,
            phase: Phase::Starting,
        }
    }

    pub fn burst_cut(&self, now: Instant) -> bool {
        self.last_cut == Some(now) && self.repair.is_some()
    }

    pub fn repair_due(&mut self, now: Instant) -> bool {
        if self.repair.is_some_and(|at| now >= at) {
            self.repair = None;
            return true;
        }
        false
    }

    pub fn pacing(&self, now: Instant) -> bool {
        self.last_cut
            .is_some_and(|at| now.duration_since(at) < Duration::from_secs(4))
    }

    pub fn update(&mut self, shared: &Network, s: Report) -> Option<u32> {
        let now = s.at;
        let old = self.target;
        let ceiling = shared.ceiling();
        let next = self.decide(shared, s, ceiling).clamp(FLOOR, ceiling);
        shared.phase.store(self.phase as u8, Relaxed);
        if next == old {
            return None;
        }
        self.last_change = now;
        self.target = next;
        Some(next)
    }

    fn decide(&mut self, shared: &Network, s: Report, ceiling: u32) -> u32 {
        let now = s.at;
        let mode = shared.preference();
        let policy = mode.policy();
        let changed = self.preference.replace(mode).is_some_and(|old| old != mode);
        if changed {
            self.clean = None;
            self.saturated = 0;
        }
        let nack = s.nacks.saturating_sub(self.nacks);
        let pli = s.plis.saturating_sub(self.plis);
        self.nacks = s.nacks;
        self.plis = s.plis;

        // Real encoder demand, not the nominal rate. Never infer a slow
        // network from a static desktop or spend idle time ramping up.
        let dt = now.duration_since(self.measured);
        if dt >= Duration::from_millis(450) {
            self.load = (s.bytes.saturating_sub(self.bytes) as f64 * 8. / dt.as_secs_f64()) as u32;
            self.measured = now;
            self.bytes = s.bytes;
        }
        let active = self.load >= self.target / 3;
        let delivery = shared
            .sample
            .try_lock()
            .ok()
            .and_then(|g| *g)
            .filter(|(at, _)| now.duration_since(*at) < FRESH);
        let fresh_rx = delivery
            .filter(|(at, _)| Some(*at) != self.last_rx)
            .map(|(at, d)| {
                self.last_rx = Some(at);
                d
            });

        // str0m repeats the last RTT between receiver reports. A populated
        // loss field signifies a new report covering additional packets.
        let loss = s.loss.filter(|v| (0.0..=1.0).contains(v));
        let rtt = s.rtt.filter(|r| *r < Duration::from_secs(3));
        let fresh = loss.is_some() && rtt.is_some();
        if self.last_rr.is_none_or(|t| now.duration_since(t) > FRESH) {
            self.high = 0;
            self.elevated_since = None;
            self.clean = None;
        }
        let mut elevated = false;
        if let Some(rtt) = rtt.filter(|_| fresh) {
            self.last_rr = Some(now);
            let base = *self.best.get_or_insert(rtt);
            self.best = Some(base.min(rtt));
            let extra = rtt.saturating_sub(base);
            elevated = extra > Duration::from_millis(7);
            // A path change can permanently shift the propagation delay.
            // Act once on a sustained step and then learn the new floor.
            if !elevated {
                self.elevated_since = None;
            } else if now.duration_since(*self.elevated_since.get_or_insert(now))
                >= Duration::from_secs(5)
            {
                self.best = Some(rtt);
                self.elevated_since = None;
            }
            self.high = if active && extra >= Duration::from_millis(16) {
                self.high.saturating_add(1)
            } else {
                0
            };
        }
        // The fraction of the interval spent assembling packetized frames
        // estimates how much room a larger frame has, even before loss.
        // It also includes sender pacing, so never cut on that signal alone
        // while pacing. Demand two separate samples for a proactive cut.
        if delivery.is_none() || !active || self.pacing(now) {
            self.saturated = 0;
        } else if let Some(d) = fresh_rx {
            self.saturated = if d.assembly_per_mille >= policy.cut {
                self.saturated.saturating_add(1)
            } else {
                0
            };
        }

        // One NACK message may describe many packets. Use the negotiated
        // RTX payload type to distinguish a large repair from an isolated
        // missing packet without waiting for the next receiver report.
        let live_burst = (nack > 0 && s.retransmits >= 12) || nack >= 5;
        let burst = live_burst || loss.is_some_and(|v| v >= 0.20);
        let severe = burst || pli >= 2 || (pli > 0 && nack >= 3) || loss.is_some_and(|v| v >= 0.10);
        let loss_event = severe || (pli > 0 && nack > 0) || loss.is_some_and(|v| v >= 0.03);
        let queue = (fresh && self.high >= 2) || self.saturated >= 2;
        let receiver_loss =
            active && fresh_rx.is_some_and(|d| d.lost_per_mille >= 30 && d.buffer_ms >= 18);
        let since_cut = self
            .last_cut
            .map_or(Duration::MAX, |at| now.duration_since(at));
        let since_change = now.duration_since(self.last_change);

        if self.target > ceiling {
            self.clean = None;
            self.phase = Phase::Limited;
            return ceiling;
        }
        if loss_event || queue || receiver_loss {
            self.clean = None;
            // Give the lower rate and any recovery IDR time to arrive before
            // responding to reports covering the same missing packets.
            // A partial report can arrive one tick before a burst. Do
            // not let a small cut mask fresh NACKs for the whole hold.
            let origin = if since_cut < Duration::from_millis(1550) {
                if let Some(prior) = self.before_mild_cut.filter(|_| live_burst) {
                    prior
                } else if live_burst && since_cut >= Duration::from_millis(450) {
                    self.target
                } else {
                    return self.target;
                }
            } else {
                self.target
            };
            self.before_mild_cut = (!burst).then_some(origin);
            self.high = 0;
            self.saturated = 0;
            if queue {
                self.best = rtt;
            }
            self.phase = if loss_event || receiver_loss {
                Phase::Loss
            } else {
                Phase::Queue
            };
            self.last_cut = Some(now);
            // The IDR triggered by a large cut can still arrive in the
            // overflowing queue. Send a single fresh recovery point after
            // it drains, even if the receiver has not sent a PLI yet.
            if severe {
                self.last_pressure = Some(now);
                self.repair = Some(now + Duration::from_millis(65));
            }
            let next = if burst {
                self.target.min(origin / 4)
            } else if severe {
                self.target / 2
            } else {
                self.target * 4 / 5
            };
            // Goodput is meaningful as a ceiling only with independent
            // congestion evidence. Ignore old samples and very low traffic.
            return delivery
                .map(|(_, d)| d)
                .filter(|d| d.rate >= FLOOR && (d.lost_per_mille >= 10 || d.buffer_ms >= 18))
                .map_or(next, |d| next.min(d.rate * 9 / 10));
        }

        // Moving to Stable backs off immediately. A preference change
        // must never raise a target reduced by feedback or a manual limit.
        if changed && mode == Preference::Stable && self.target > 12_000_000 {
            self.phase = Phase::Headroom;
            return 12_000_000;
        }
        if !active || self.last_rr.is_none_or(|at| now.duration_since(at) > FRESH) {
            self.clean = None;
            if since_change >= FRESH {
                self.phase = Phase::Waiting;
            }
            return self.target;
        }
        let assembly = delivery.map_or(0, |(_, d)| d.assembly_per_mille);
        // After a burst, remember a busy path while it stays busy. Exclude
        // our own pacing. A short lull should not immediately push us back
        // to the pre-loss peak, especially on a shared wireless link.
        if !self.pacing(now)
            && self
                .last_pressure
                .is_some_and(|at| now.duration_since(at) < Duration::from_secs(12))
            && fresh_rx.is_some_and(|d| d.assembly_per_mille >= 550)
        {
            self.last_pressure = Some(now);
        }
        if elevated
            || nack > 1
            || pli != 0
            || loss.is_some_and(|v| v > 0.005)
            || assembly >= policy.hold
            || delivery.is_some_and(|(_, d)| d.lost_per_mille > 5)
        {
            self.clean = None;
            if since_cut >= FRESH {
                self.phase = Phase::Headroom;
            }
            return self.target;
        }
        if !fresh {
            return self.target;
        }
        if self.target >= ceiling {
            self.phase = if shared.limit.load(Relaxed) != 0 && ceiling < shared.max {
                Phase::Limited
            } else {
                Phase::Steady
            };
            return self.target;
        }

        let pressure_age = self
            .last_pressure
            .map_or(Duration::MAX, |at| now.duration_since(at));
        let guard = Duration::from_secs(policy.guard_secs);
        if pressure_age < guard && since_cut >= Duration::from_secs(7) && self.target >= 10_000_000
        {
            self.clean = None;
            self.phase = Phase::Cautious;
            return self.target;
        }
        self.phase = if self.last_cut.is_some() {
            Phase::Recovering
        } else {
            Phase::Starting
        };
        let clean = now.duration_since(*self.clean.get_or_insert(now));
        let slow = since_cut < Duration::from_secs(if mode == Preference::Quality { 4 } else { 7 })
            || assembly >= 600
            || (mode != Preference::Quality && pressure_age < guard + Duration::from_secs(6));
        let interval = Duration::from_millis(if slow {
            policy.rise_ms.max(2200)
        } else {
            policy.rise_ms
        });
        if clean < interval || since_change < interval {
            return self.target;
        }
        self.clean = Some(now);
        self.target
            + if slow || mode == Preference::Stable {
                self.target / 12
            } else if (1..=420).contains(&assembly) {
                self.target / 3
            } else {
                self.target / 4
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u32 = 1_000_000;
    fn report(start: Instant, ms: u64) -> Report {
        Report {
            at: start + Duration::from_millis(ms),
            bytes: 2_000 * ms,
            nacks: 0,
            retransmits: 0,
            plis: 0,
            loss: Some(0.),
            rtt: Some(Duration::from_millis(20)),
        }
    }

    fn receive(net: &Network, at: Instant, stats: &str) {
        *net.sample.lock().unwrap() = Some((at, Delivery::parse(stats).unwrap()));
    }

    #[test]
    fn direct_uses_the_same_quality_budget_with_a_hard_driver_cap() {
        for (codec, expected) in [(VideoCodec::Av1, 16), (VideoCodec::Hevc, 24)] {
            let direct = Network::new(24 * M, Settings::default(), codec).with_mode_budget(40 * M);
            assert_eq!(direct.ceiling(), expected * M);
            direct.set_preference(Preference::Quality);
            assert_eq!(direct.ceiling(), 24 * M);
            direct.set_limit(40 * M);
            assert_eq!(direct.ceiling(), 24 * M);
            direct.set_limit(5 * M);
            assert_eq!(direct.ceiling(), 5 * M);
        }
    }

    #[test]
    fn efficient_codec_limits_follow_preference_and_respect_manual_caps() {
        for (codec, expected) in [
            (VideoCodec::Av1, [12, 16, 24]),
            (VideoCodec::Hevc, [20, 24, 32]),
            (VideoCodec::H264, [40, 40, 40]),
        ] {
            let net = Network::new(40 * M, Settings::default(), codec);
            for (preference, max) in [
                Preference::Stable,
                Preference::Balanced,
                Preference::Quality,
            ]
            .into_iter()
            .zip(expected)
            {
                net.set_preference(preference);
                assert_eq!(net.ceiling(), max * M);
                net.set_limit(30 * M);
                assert_eq!(net.ceiling(), 30 * M);
                net.set_limit(0);
            }
        }
    }

    #[test]
    fn preference_is_desktop_only_and_defaults_to_balanced() {
        let mut h = axum::http::HeaderMap::new();
        assert_eq!(Settings::from_headers(&h, false), Ok(None));
        assert_eq!(
            Settings::from_headers(&h, true),
            Ok(Some(Settings::default()))
        );
        for (name, start) in [("stable", 8), ("balanced", 12), ("quality", 16)] {
            h.insert("x-sunrise-preference", name.parse().unwrap());
            assert!(Settings::from_headers(&h, false).is_err());
            for (codec, initial) in [
                (VideoCodec::H264, start * M),
                (VideoCodec::Av1, start * M * 2 / 3),
                (VideoCodec::Hevc, start * M * 4 / 5),
            ] {
                let settings = Settings::from_headers(&h, true).unwrap().unwrap();
                let net = Network::new(40 * M, settings, codec);
                assert_eq!(net.initial(), initial);
                net.set_limit(5 * M);
                assert_eq!(net.initial(), 5 * M);
            }
        }
        h.append("x-sunrise-preference", "stable".parse().unwrap());
        assert!(Settings::from_headers(&h, true).is_err());
        h.insert("x-sunrise-preference", "arbitrary".parse().unwrap());
        assert!(Settings::from_headers(&h, true).is_err());
        assert_eq!(Preference::parse("quality "), None);
    }

    #[test]
    fn changing_policy_in_place_cannot_override_a_limit_or_force_a_raise() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(40 * M, start);
        c.update(&net, report(start, 500));
        net.set_preference(Preference::Stable);
        assert_eq!(c.update(&net, report(start, 520)), Some(12 * M));
        net.set_preference(Preference::Quality);
        assert_eq!(c.update(&net, report(start, 540)), None);
        net.set_limit(8 * M);
        assert_eq!(c.update(&net, report(start, 560)), Some(8 * M));
        for i in 2..=20 {
            net.set_preference(if i % 2 == 0 {
                Preference::Balanced
            } else {
                Preference::Stable
            });
            c.update(&net, report(start, i * 500));
            assert_eq!(c.target, 8 * M);
        }
    }

    #[test]
    fn recent_bottleneck_slows_recovery_in_balanced_but_not_quality() {
        let start = Instant::now();
        for mode in [Preference::Balanced, Preference::Quality] {
            let net = Network::new(
                40 * M,
                Settings {
                    preference: mode,
                    ..Default::default()
                },
                VideoCodec::H264,
            );
            let mut c = Controller::new(40 * M, start);
            for i in 1..=26 {
                let mut s = report(start, i * 500);
                s.nacks = 8;
                if i > 1 && i <= 17 {
                    receive(&net, s.at, "9650 0 11 660");
                } else {
                    receive(&net, s.at, "9650 0 2 120");
                }
                c.update(&net, s);
            }
            if mode == Preference::Balanced {
                assert_eq!(net.status().1, Phase::Cautious as u8);
                assert!(c.target < 13 * M);
            } else {
                assert!(c.target > 20 * M);
            }
            for i in 27..=65 {
                let mut s = report(start, i * 500);
                s.nacks = 8;
                receive(&net, s.at, "30000 0 5 320");
                c.update(&net, s);
            }
            assert_eq!(c.target, 40 * M);
        }
    }

    #[test]
    fn burst_supersedes_a_partial_report_without_repeated_emergency_cuts() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(40 * M, start);
        let mut mild = report(start, 500);
        mild.loss = Some(0.04);
        assert_eq!(c.update(&net, mild), Some(32 * M));
        let mut small = report(start, 520);
        small.nacks = 1;
        small.retransmits = 2;
        assert_eq!(c.update(&net, small), None);
        let mut burst = report(start, 540);
        burst.nacks = 2;
        burst.retransmits = 15;
        assert_eq!(c.update(&net, burst), Some(10 * M));
        assert!(c.burst_cut(start + Duration::from_millis(540)));
        let mut stale = report(start, 570);
        stale.nacks = 12;
        assert_eq!(c.update(&net, stale), None);
        assert!(c.repair_due(start + Duration::from_millis(620)));
        assert!(!c.repair_due(start + Duration::from_millis(640)));
    }

    #[test]
    fn cap_and_delivery_are_bounded_and_samples_are_rate_limited() {
        assert_eq!(parse_limit("0"), Some(0));
        assert_eq!(parse_limit("45"), Some(45 * M));
        for invalid in ["", "1", "-3", " 5", "46", "300", "7.5", "NaN"] {
            assert_eq!(parse_limit(invalid), None);
        }
        for invalid in [
            "200001 0 1 1",
            "1 1001 1 1",
            "1 0 5001 1",
            "1 0 0 1001",
            "12 1 0",
            "1 0 0 0 x",
        ] {
            assert!(Delivery::parse(invalid).is_none());
        }
        let net = Network::new(
            18 * M,
            Settings {
                limit: 45 * M,
                ..Default::default()
            },
            VideoCodec::H264,
        );
        assert_eq!(net.ceiling(), 18 * M);
        net.received("12345 0 13 750");
        net.received("1 999 100 1000");
        assert_eq!(net.sample.lock().unwrap().unwrap().1.rate, 12_345_000);
    }

    #[test]
    fn first_idr_obeys_cap_and_removing_cap_only_permits_gradual_growth() {
        let start = Instant::now();
        let net = Network::new(
            40 * M,
            Settings {
                limit: 8 * M,
                ..Default::default()
            },
            VideoCodec::H264,
        );
        let mut c = Controller::new(net.initial(), start);
        assert_eq!(c.target, 8 * M);
        net.set_limit(0);
        assert_eq!(c.update(&net, report(start, 500)), None);
        for t in 2..=22 {
            c.update(&net, report(start, t * 500));
        }
        assert_eq!(c.target, 40 * M);
        net.set_limit(5 * M);
        assert_eq!(c.update(&net, report(start, 11100)), Some(5 * M));
        assert_eq!(net.status(), (5 * M, Phase::Limited as u8));
    }

    #[test]
    fn idle_or_incomplete_feedback_does_not_probe() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(net.initial(), start);
        for i in 1..=20 {
            let mut s = report(start, i * 500);
            if i <= 5 {
                s.bytes = 0;
            } else if i <= 10 {
                s.rtt = None;
            } else {
                s.loss = None;
            }
            assert_eq!(c.update(&net, s), None);
        }
        assert_eq!(net.status().1, Phase::Waiting as u8);
    }

    #[test]
    fn burst_repairs_once_and_delayed_reports_do_not_repeat_a_cut() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(40 * M, start);
        let mut s = report(start, 100);
        s.nacks = 15;
        s.loss = None;
        assert_eq!(c.update(&net, s), Some(10 * M));
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!c.repair_due(at(150)));
        assert!(c.repair_due(at(300)));
        assert!(!c.repair_due(at(400)));
        let mut delayed = report(start, 950);
        delayed.nacks = 15;
        delayed.loss = Some(0.35);
        assert_eq!(c.update(&net, delayed), None);
        assert!(c.pacing(at(2000)));
        assert!(!c.pacing(at(4300)));
        for i in 1..=6 {
            let mut more = report(start, 1000 + i * 500);
            more.nacks = 15 + i * 14;
            c.update(&net, more);
        }
        assert_eq!(c.target, FLOOR);
    }

    #[test]
    fn sustained_rtt_step_rebases_without_repeated_cuts() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(40 * M, start);
        c.update(&net, report(start, 500));
        for i in 2..=9 {
            let mut s = report(start, i * 500);
            s.rtt = Some(Duration::from_millis(43));
            if i == 4 {
                s.loss = None;
            }
            c.update(&net, s);
            assert_eq!(c.target, if i == 2 { 40 * M } else { 32 * M });
        }
    }

    #[test]
    fn hold_headroom_until_assembly_time_falls_and_ignore_stale_feedback() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(net.initial(), start);
        for i in 1..=18 {
            let s = report(start, i * 750);
            receive(&net, s.at, "10980 0 13 750");
            assert_eq!(c.update(&net, s), None);
        }
        assert_eq!(net.status().1, Phase::Headroom as u8);
        for i in 19..=29 {
            c.update(&net, report(start, i * 750));
        }
        assert!(c.target > 12 * M);
    }

    #[test]
    fn only_separate_saturated_samples_can_trigger_a_preemptive_cut() {
        let start = Instant::now();
        let net = Network::new(40 * M, Settings::default(), VideoCodec::H264);
        let mut c = Controller::new(15 * M, start);
        for ms in [500, 600, 700, 800, 900] {
            let s = report(start, ms);
            if ms == 500 {
                receive(&net, s.at, "13050 0 15 900");
            }
            assert_eq!(c.update(&net, s), None);
        }
        let s = report(start, 1250);
        receive(&net, s.at, "13050 0 15 900");
        assert_eq!(c.update(&net, s), Some(12 * M));
        assert_eq!(net.status().1, Phase::Queue as u8);
    }
}
