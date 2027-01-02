//! A trial has its own allowlisted journal. Never redirect stdout: it contains
//! the private link. Only stream ordinals correlate rows within a run.
use crate::{media::FrameTiming, video::Quality};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

pub struct Journal {
    file: Mutex<File>,
    origin: Instant,
    next: AtomicU32,
    // WebRTC may end before the browser's authenticated stop arrives. Keep
    // one in-memory association, never serialize the session identifier.
    last_rtc: Mutex<Option<(String, u32)>>,
}

impl Journal {
    pub fn create(root: &Path) -> Result<Arc<Self>> {
        fs::create_dir_all(root)?;
        let path = root.join(format!("trial-{:016x}.jsonl", rand::random::<u64>()));
        let mut options = File::options();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        writeln!(
            file,
            "{}",
            json!({"event":"start", "version":1, "rtc_only":true})
        )?;
        eprintln!("Trial metrics: {}", path.display());
        Ok(Arc::new(Self {
            file: Mutex::new(file),
            origin: Instant::now(),
            next: AtomicU32::new(1),
            last_rtc: Mutex::default(),
        }))
    }

    pub fn connection(self: &Arc<Self>, quality: Quality) -> Connection {
        let c = Connection {
            journal: self.clone(),
            number: self.next.fetch_add(1, Ordering::Relaxed),
            counters: Mutex::default(),
            last_refresh: Mutex::default(),
        };
        c.write("requested", json!({"profile":format!("{quality:?}")}));
        c
    }
}

// Only trial sessions collect these counters. Snapshot and release before
// formatting or writing a row. No filesystem work runs on the capture thread.
#[derive(Default)]
struct Counters {
    since: Option<Instant>,
    backend: &'static str,
    produced: u64,
    fresh: u64,
    encode: Duration,
    encode_samples: u64,
    submitted: u64,
    skipped: u64,
    rtp_packets: u64,
    rtp_bytes: u64,
    peak_packets_ms: u32,
    bucket_ms: u128,
    bucket_count: u32,
    idrs: u64,
    max_picture_bytes: usize,
    target_bps: u32,
    route: Option<&'static str>,
    renderer: Option<&'static str>,
    receiver: Option<Value>,
    timings: Vec<Value>,
}

// Bound each duration and discard the browser's rolling correlation ID.
// ICE and heartbeat are nearby readings, not components of the probe.
fn timing(fields: &str) -> Option<Value> {
    let mut words = fields.split(' ');
    words.next()?.parse::<u32>().ok()?;
    let first = match words.next()? {
        "1" => "rtc",
        "0" => "ws",
        _ => return None,
    };
    let mut row = json!({"first": first});
    for key in [
        "ws_us",
        "rtc_us",
        "ice_us",
        "heartbeat_us",
        "probe_us",
        "wait_us",
        "capture_us",
        "encode_us",
        "queue_us",
        "render_us",
    ] {
        let field = words.next()?;
        row[key] = if field == "-" && !matches!(key, "ws_us" | "probe_us") {
            Value::Null
        } else {
            json!(field.parse::<u32>().ok().filter(|&v| v <= 5_500_000)?)
        };
    }
    words.next().is_none().then_some(row)
}

// Cumulative counters from one video receiver, sampled independently of the
// host interval. Accept no free-form fields, addresses or track identifiers.
fn receiver(fields: &str) -> Option<Value> {
    let mut words = fields.split(' ');
    let mut row = json!({});
    for key in [
        "packets",
        "lost",
        "frames",
        "decoded",
        "dropped",
        "keyframes",
        "pli",
        "nack",
    ] {
        let word = words.next()?;
        row[key] = if word == "-" {
            Value::Null
        } else if key == "lost" {
            json!(word.parse::<i32>().ok()?)
        } else {
            json!(word.parse::<u32>().ok()?)
        };
    }
    words.next().is_none().then_some(row)
}

impl Counters {
    fn row(&self, now: Instant) -> Value {
        let elapsed = self.since.map(|t| now.saturating_duration_since(t));
        // Keep counts, but don't extrapolate a rate from a single short burst.
        let seconds = elapsed
            .filter(|d| d.as_millis() >= 300)
            .map(|d| d.as_secs_f64());
        let rate = |n: u64| seconds.map(|s| n as f64 / s);
        let native = matches!(
            self.backend,
            "dxgi" | "wgc" | "gpu" | "iddcx" | "vdd-control"
        );
        let live = self.since.is_some() && self.backend != "file";
        json!({
            "duration_us":elapsed.map(|d| d.as_micros() as u64),
            "backend":self.since.map(|_|self.backend),
            "renderer":self.renderer,
            "fresh":native.then_some(self.fresh),
            "fresh_fps":native.then(||rate(self.fresh)),
            "encoded":live.then_some(self.produced),
            "encoded_fps":live.then(||rate(self.produced)),
            "mean_encode_us": self.encode.as_micros().checked_div(self.encode_samples.into()).map(|v| v as u64),
            "submitted":self.submitted, "submitted_fps":rate(self.submitted), "skipped":self.skipped,
        })
    }
}

pub struct Connection {
    journal: Arc<Journal>,
    number: u32,
    counters: Mutex<Counters>,
    last_refresh: Mutex<Option<Instant>>,
}

impl Journal {
    fn write(&self, number: u32, event: &'static str, mut row: Value) {
        row["at_ms"] = json!(self.origin.elapsed().as_millis() as u64);
        row["stream"] = json!(number);
        row["transport"] = json!("webrtc");
        row["event"] = json!(event);
        let mut line = row.to_string();
        line.push('\n');
        if self
            .file
            .lock()
            .unwrap()
            .write_all(line.as_bytes())
            .is_err()
        {
            tracing::warn!("trial metrics write failed");
        }
    }

    pub fn stop_reason(&self, id: &str, headers: &axum::http::HeaderMap) {
        if let Some(row) = viewer_reason(headers) {
            let last = self.last_rtc.lock().unwrap().take_if(|(key, _)| key == id);
            if let Some((_, number)) = last {
                self.write(number, "viewer_reason", row);
            }
        }
    }
}
fn viewer_reason(headers: &axum::http::HeaderMap) -> Option<Value> {
    let field = |k: &'static str| headers.get(k).and_then(|h| h.to_str().ok());
    let reason = field("x-sunrise-reason")?;
    if !matches!(
        reason,
        "no_h264"
            | "offer_422"
            | "offer_503"
            | "answer"
            | "connection_failed"
            | "connection_closed"
            | "connect_timeout"
            | "first_frame_timeout"
            | "stalled"
    ) {
        return None;
    }
    let ice = field("x-sunrise-ice").filter(|s| {
        matches!(
            *s,
            "new" | "checking" | "connected" | "completed" | "disconnected" | "failed" | "closed"
        )
    });
    Some(json!({"reason":reason,"ice":ice}))
}

impl Connection {
    fn write(&self, event: &'static str, row: Value) {
        self.journal.write(self.number, event, row);
    }
    pub fn bind(&self, id: &str) {
        *self.journal.last_rtc.lock().unwrap() = Some((id.to_owned(), self.number));
    }
    pub fn event(&self, name: &'static str) {
        self.write(name, json!({}));
    }

    pub fn produced(&self, frame: FrameTiming, begin: Instant) {
        let mut c = self.counters.lock().unwrap();
        c.since.get_or_insert(begin);
        c.backend = frame.backend;
        c.produced += 1;
        c.fresh += u64::from(frame.sampled.is_some());
        if let Some(d) = frame.encode {
            c.encode_samples += 1;
            c.encode += d;
        }
    }

    pub fn skipped(&self) {
        self.counters.lock().unwrap().skipped += 1;
    }
    pub fn submitted(&self) {
        self.counters.lock().unwrap().submitted += 1;
    }

    pub fn sent_rtp(&self, bytes: usize, now: Instant) {
        let mut c = self.counters.lock().unwrap();
        c.rtp_packets += 1;
        c.rtp_bytes += bytes as u64;
        let ms = now.duration_since(self.journal.origin).as_millis();
        if ms != c.bucket_ms {
            c.bucket_ms = ms;
            c.bucket_count = 0;
        }
        c.bucket_count += 1;
        c.peak_packets_ms = c.peak_packets_ms.max(c.bucket_count);
    }

    pub fn route(&self, label: &'static str) {
        self.counters.lock().unwrap().route = Some(label);
    }

    pub fn picture(&self, data: &[u8], bps: u32) {
        let vcl = data
            .windows(4)
            .filter(|w| w[..3] == [0, 0, 1])
            .map(|w| w[3] & 31)
            .find(|kind| matches!(kind, 1 | 5));
        let mut c = self.counters.lock().unwrap();
        c.idrs += u64::from(vcl == Some(5));
        c.max_picture_bytes = c.max_picture_bytes.max(data.len());
        c.target_bps = bps;
    }

    pub fn received(&self, fields: &str) {
        if let Some(row) = receiver(fields) {
            self.counters.lock().unwrap().receiver = Some(row);
        }
    }

    pub fn timing(&self, fields: &str) {
        if let Some(row) = timing(fields) {
            let mut c = self.counters.lock().unwrap();
            if c.timings.len() < 4 {
                c.timings.push(row);
            }
        }
    }

    // Limit extra IDRs even if the companion is detached and reattached.
    // RTCP feedback from the peer remains independent.
    pub fn refresh(&self) -> bool {
        let mut last = self.last_refresh.lock().unwrap();
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(2)) {
            return false;
        }
        *last = Some(Instant::now());
        drop(last);
        self.event("refresh_requested");
        true
    }

    // Browser feedback uses the authenticated companion and a closed vocabulary.
    pub fn painted(&self, source: &str) {
        let renderer = match source {
            "canvas" => "canvas",
            "video" => "video",
            _ => return,
        };
        self.counters.lock().unwrap().renderer = Some(renderer);
    }

    pub fn sample(&self, event: &'static str) {
        let (window, now) = {
            let mut c = self.counters.lock().unwrap();
            let now = Instant::now();
            let next = Counters {
                since: c.since.map(|_| now),
                backend: c.backend,
                ..Counters::default()
            };
            (std::mem::replace(&mut *c, next), now)
        };
        let mut row = window.row(now);
        row["route"] = json!(window.route);
        row["rtp_packets_sent"] = json!(window.rtp_packets);
        row["rtp_bytes_sent"] = json!(window.rtp_bytes);
        row["peak_packets_ms"] = json!(window.peak_packets_ms);
        row["idrs"] = json!(window.idrs);
        row["max_picture_bytes"] = json!(window.max_picture_bytes);
        row["target_bps"] = json!((window.target_bps != 0).then_some(window.target_bps));
        row["rx"] = window.receiver.unwrap_or(Value::Null);
        if !window.timings.is_empty() {
            row["timings"] = Value::Array(window.timings);
        }
        self.write(event, row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    #[test]
    fn timing_fields_are_bounded_and_expire_with_the_sample() {
        let fields = "914 1 33000 20900 20000 - 30500 5200 12 2200 900 220";
        let row = timing(fields).unwrap();
        assert_eq!(row["first"], "rtc");
        assert_eq!(row["probe_us"], 30500);
        assert!(row["heartbeat_us"].is_null() && !row.to_string().contains("914"));
        for word in ["-1", "-", "sensitive", "5500001", "0 1"] {
            assert!(timing(&fields.replace("33000", word)).is_none());
        }
        let dir = tempfile::tempdir().unwrap();
        let log = Journal::create(dir.path())
            .unwrap()
            .connection(Quality::Game120);
        for _ in 0..8 {
            log.timing(fields);
        }
        assert_eq!(log.counters.lock().unwrap().timings.len(), 4);
        log.sample("sample");
        assert!(log.counters.lock().unwrap().timings.is_empty());
    }

    #[test]
    fn receiver_fields_are_bounded_optional_and_video_only() {
        let fields = "340 -1 45 42 3 2 - 4";
        let row = receiver(fields).unwrap();
        assert_eq!(row["lost"], -1);
        assert_eq!(row["decoded"], 42);
        assert!(row["pli"].is_null());
        for bad in [
            "1 2 3 4",
            "1 2 3 4 5 6 7 8 9",
            "secret 0 0 0 0 0 0 0",
            "1 2 -3 4 5 6 7 8",
            "4294967296 2 3 4 5 6 7 8",
        ] {
            assert!(receiver(bad).is_none());
        }
        let root = tempfile::tempdir().unwrap();
        let j = Journal::create(root.path()).unwrap();
        let rtc = j.connection(Quality::Game60);
        assert!(rtc.refresh());
        assert!(!rtc.refresh());
        rtc.received(fields);
        rtc.received("bad");
        assert_eq!(rtc.counters.lock().unwrap().receiver.as_ref(), Some(&row));
        rtc.sample("sample");
        assert!(rtc.counters.lock().unwrap().receiver.is_none());
    }

    #[test]
    fn sender_windows_count_datagrams_and_pictures_independently() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::create(root.path()).unwrap();
        let log = journal.connection(Quality::Game120);
        let start = journal.origin;
        log.sent_rtp(1170, start);
        log.sent_rtp(830, start + Duration::from_micros(999));
        log.sent_rtp(400, start + Duration::from_millis(1));
        log.picture(&[0, 0, 0, 1, 7, 0, 0, 1, 8, 0, 0, 1, 0x65, 1], 45_000_000);
        log.picture(&[0, 0, 0, 1, 0x41, 2], 11_250_000);
        log.route("direct");
        log.sample("sample");
        log.sample("ended");
        let path = fs::read_dir(root.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let data = fs::read_to_string(path).unwrap();
        let rows: Vec<Value> = data
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let row = &rows[2];
        assert_eq!(row["rtp_packets_sent"], 3);
        assert_eq!(row["rtp_bytes_sent"], 2400);
        assert_eq!(row["peak_packets_ms"], 2);
        assert_eq!(row["idrs"], 1);
        assert_eq!(row["max_picture_bytes"], 14);
        assert_eq!(row["target_bps"], 11_250_000);
        assert_eq!(row["route"], "direct");
        for key in [
            "rtp_packets_sent",
            "rtp_bytes_sent",
            "peak_packets_ms",
            "idrs",
            "max_picture_bytes",
        ] {
            assert_eq!(rows[3][key], 0);
        }
        assert!(rows[3]["target_bps"].is_null());
    }

    #[test]
    fn repeated_texture_is_encoded_but_not_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let log = Journal::create(dir.path())
            .unwrap()
            .connection(Quality::Game120);
        let start = Instant::now();
        for i in 0..120 {
            log.produced(
                FrameTiming {
                    backend: "dxgi",
                    sampled: (i % 2 == 0).then_some(start),
                    encode: Some(Duration::from_micros(1500)),
                    ..Default::default()
                },
                start,
            );
            if i < 118 {
                log.submitted();
            }
        }
        log.skipped();
        log.skipped();
        let window = log.counters.lock().unwrap();
        let row = window.row(start + Duration::from_secs(1));
        assert_eq!(row["fresh_fps"], 60.);
        assert_eq!(row["encoded_fps"], 120.);
        assert_eq!(row["mean_encode_us"], 1500);
        assert_eq!(row["submitted_fps"], 118.);
        assert_eq!(row["skipped"], 2);
        assert!(window.row(start + Duration::from_millis(12))["encoded_fps"].is_null());
        let empty = Counters::default().row(start);
        for field in [
            "fresh_fps",
            "encoded_fps",
            "submitted_fps",
            "mean_encode_us",
            "backend",
            "renderer",
        ] {
            assert!(empty[field].is_null());
        }
    }

    #[test]
    fn journal_only_accepts_known_fields_and_one_matching_late_report() {
        let root = tempfile::tempdir().unwrap();
        let journal = Journal::create(root.path()).unwrap();
        let log = journal.connection(Quality::Game120);
        log.bind("private-id");
        log.painted("private-value");
        log.sample("ended");
        let mut headers = HeaderMap::new();
        headers.insert("x-sunrise-reason", "private-value".parse().unwrap());
        headers.insert("x-sunrise-ice", "private-value".parse().unwrap());
        journal.stop_reason("private-id", &headers);
        headers.insert("x-sunrise-reason", "first_frame_timeout".parse().unwrap());
        journal.stop_reason("wrong", &headers);
        journal.stop_reason("private-id", &headers);
        journal.stop_reason("private-id", &headers);
        let path = fs::read_dir(root.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let data = fs::read_to_string(path).unwrap();
        assert!(!data.contains("private-"));
        let lines: Vec<Value> = data
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[2]["renderer"].is_null());
        assert_eq!(lines[3]["stream"], 1);
        assert_eq!(lines[3]["reason"], "first_frame_timeout");
        assert!(lines[3]["ice"].is_null());
    }
}
