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
        atomic::{AtomicU32, AtomicU64, Ordering},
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
    pub fn create(root: &Path, rtc_only: bool) -> Result<Arc<Self>> {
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
            json!({"event":"start", "version":1, "rtc_only":rtc_only})
        )?;
        eprintln!("Trial metrics: {}", path.display());
        Ok(Arc::new(Self {
            file: Mutex::new(file),
            origin: Instant::now(),
            next: AtomicU32::new(1),
            last_rtc: Mutex::default(),
        }))
    }

    pub fn connection(self: &Arc<Self>, quality: Quality, transport: &'static str) -> Connection {
        let c = Connection {
            journal: self.clone(),
            number: self.next.fetch_add(1, Ordering::Relaxed),
            transport,
            counters: Mutex::default(),
            last_refresh: Mutex::default(),
            rtp_packets: AtomicU64::new(0),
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
    renderer: Option<&'static str>,
    receiver: Option<Value>,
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
        let native = matches!(self.backend, "dxgi" | "wgc" | "gpu");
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
    transport: &'static str,
    counters: Mutex<Counters>,
    last_refresh: Mutex<Option<Instant>>,
    rtp_packets: AtomicU64,
}

impl Journal {
    fn write(&self, number: u32, transport: &'static str, event: &'static str, mut row: Value) {
        row["at_ms"] = json!(self.origin.elapsed().as_millis() as u64);
        row["stream"] = json!(number);
        row["transport"] = json!(transport);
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
                self.write(number, "webrtc", "viewer_reason", row);
            }
        }
    }
}
fn viewer_reason(headers: &axum::http::HeaderMap) -> Option<Value> {
    let field = |k: &'static str| headers.get(k).and_then(|h| h.to_str().ok());
    let reason = field("x-sunrise-reason")?;
    if !matches!(
        reason,
        "manual"
            | "no_h264"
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
        self.journal.write(self.number, self.transport, event, row);
    }
    pub fn bind(&self, id: &str) {
        *self.journal.last_rtc.lock().unwrap() =
            (self.transport == "webrtc").then(|| (id.to_owned(), self.number));
    }
    pub fn viewer_reason(&self, headers: &axum::http::HeaderMap) {
        if let Some(row) = viewer_reason(headers) {
            self.write("viewer_reason", row);
        }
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

    pub fn sent_rtp(&self) {
        self.rtp_packets.fetch_add(1, Ordering::Relaxed);
    }

    pub fn received(&self, fields: &str) {
        if self.transport == "webrtc"
            && let Some(row) = receiver(fields)
        {
            self.counters.lock().unwrap().receiver = Some(row);
        }
    }

    // Limit extra IDRs even if the companion is detached and reattached.
    // RTCP feedback from the peer remains independent.
    pub fn refresh(&self) -> bool {
        let mut last = self.last_refresh.lock().unwrap();
        if self.transport != "webrtc"
            || last.is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return false;
        }
        *last = Some(Instant::now());
        drop(last);
        self.event("refresh_requested");
        true
    }

    // Browser feedback uses the authenticated companion and a closed vocabulary.
    pub fn painted(&self, source: &str) {
        let renderer = match (self.transport, source) {
            ("webrtc", "canvas") => "canvas",
            ("webrtc", "video") => "video",
            ("webcodecs", "webcodecs") => "webcodecs",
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
        if self.transport == "webrtc" {
            row["rtp_packets_sent"] = json!(self.rtp_packets.swap(0, Ordering::Relaxed));
            row["rx"] = window.receiver.unwrap_or(Value::Null);
        }
        self.write(event, row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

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
        let j = Journal::create(root.path(), false).unwrap();
        let rtc = j.connection(Quality::Game60, "webrtc");
        let http = j.connection(Quality::Game60, "webcodecs");
        assert!(rtc.refresh());
        assert!(!rtc.refresh() && !http.refresh());
        rtc.received(fields);
        rtc.received("bad");
        http.received(fields);
        assert!(http.counters.lock().unwrap().receiver.is_none());
        assert_eq!(rtc.counters.lock().unwrap().receiver.as_ref(), Some(&row));
        rtc.sample("sample");
        assert!(rtc.counters.lock().unwrap().receiver.is_none());
    }

    #[test]
    fn repeated_texture_is_encoded_but_not_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let log = Journal::create(dir.path(), false)
            .unwrap()
            .connection(Quality::Game120, "webrtc");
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
        let journal = Journal::create(root.path(), true).unwrap();
        let log = journal.connection(Quality::Game120, "webrtc");
        log.bind("private-id");
        log.painted("webcodecs");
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
