//! Opt-in diagnostics. A new set of samples is allocated for every playback
//! path. Late WebRTC promises and callbacks hold only a weak reference.
use super::{companion::Remote, samples::*, *};
use js_sys::{Function, Reflect};
use std::collections::VecDeque;

fn get(value: &JsValue, field: &str) -> Option<JsValue> {
    Reflect::get(value, &field.into()).ok()
}
fn number(value: &JsValue, field: &str) -> Option<f64> {
    get(value, field)?
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.)
}
fn ms(id: &str, value: Option<f64>) {
    text(
        id,
        &value.map_or_else(|| "—".into(), |v| format!("{v:.1} ms")),
    );
}
fn trace(row: Option<Trace>) {
    let panel = element("perf-probe");
    ms("perf-probe", row.map(|v| v.total));
    if let Some(row) = row {
        let _ = panel.set_attribute("data-trace", &row.fields());
    } else {
        let _ = panel.remove_attribute("data-trace");
    }
    let detail = row.and_then(|t| Some((t.host?, t.residual?, t.client?)));
    if let Some((host, transit, client)) = detail {
        let host_ms: f64 = host.iter().sum();
        text(
            "perf-chain",
            &format!("主机 {host_ms:.1} · 收发 {transit:.1} · 播放 {client:.1} ms"),
        );
    }
    show("perf-chain", detail.is_some());
}

fn us(s: &str) -> Option<f64> {
    Some(s.parse::<u64>().ok()? as f64 / 1000.)
}

#[derive(Default)]
struct Playback {
    decode: Mean,
    before_composition: Mean,
    render: Mean,
    skipped: u32,
    max_queue: u32,
}

type Callback = Closure<dyn FnMut(f64, JsValue)>;

#[derive(Default)]
struct Session {
    http: bool,
    drawing: bool,
    frames: Cell<Option<(u32, f64)>>,
    last_host: Cell<f64>,
    host_skips: Cell<Option<u32>>,
    inbound: RefCell<Option<Inbound>>,
    callback: RefCell<Option<Callback>>,
    callback_id: Cell<Option<JsValue>>,
    submitted: RefCell<VecDeque<(u64, f64, f64)>>,
    playback: RefCell<Playback>,
    probes: RefCell<Probes>,
    supported: Cell<bool>,
    input: Cell<bool>,
    next_probe: Cell<f64>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(id) = self.callback_id.take() {
            let v = video();
            if let Some(f) =
                get(&v, "cancelVideoFrameCallback").and_then(|v| v.dyn_into::<Function>().ok())
            {
                let _ = f.call1(&v, &id);
            }
        }
    }
}

impl Session {
    fn new(http: bool, drawing: bool) -> Rc<Self> {
        let mut session = Self::default();
        session.http = http;
        session.drawing = drawing;
        let s = Rc::new(session);
        text(
            "perf-transport",
            if http {
                "WebCodecs"
            } else if drawing {
                "WebRTC · Canvas"
            } else {
                "WebRTC"
            },
        );
        text(
            "perf-play-label",
            if drawing { "绘制 fps" } else { "播放 fps" },
        );
        text(
            "perf-rtt-label",
            if http {
                "控制往返"
            } else {
                "控制 / ICE 往返"
            },
        );
        text("perf-rtt", "—");
        show("perf-rx-label", !http);
        show("perf-rx", !http);
        text("perf-rx", "—");
        show("perf-ice", !http);
        text("perf-ice", " / —");
        text(
            "perf-buffer-label",
            if http { "队列峰值" } else { "抖动缓冲" },
        );
        text(
            "perf-decode-label",
            if http {
                "提交至解码完成"
            } else {
                "解码"
            },
        );
        text(
            "perf-render-label",
            if http || drawing {
                "画布绘制"
            } else {
                "提交 → 预计显示"
            },
        );
        show("perf-submit-label", !http && !drawing);
        show("perf-submit", !http && !drawing);
        text(
            "perf-skip-label",
            if http {
                "主机跳采 / 跳绘"
            } else {
                "主机跳采 / 浏览器丢帧"
            },
        );
        text("perf-probe-label", "探测往返");
        text(
            "perf-note",
            if http || drawing {
                "请求发出 → 新帧绘制完成"
            } else {
                "请求发出 → 新帧预计显示"
            },
        );
        for id in [
            "perf-play",
            "perf-buffer",
            "perf-decode",
            "perf-render",
            "perf-submit",
            "perf-probe",
            "perf-skip",
        ] {
            text(id, "—");
        }
        s.clear_host();
        trace(None);
        if !http && !drawing {
            let weak = Rc::downgrade(&s);
            let callback = Closure::wrap(Box::new(move |_: f64, meta: JsValue| {
                let Some(s) = weak.upgrade() else { return };
                s.callback_id.take();
                if let Some(display) = number(&meta, "expectedDisplayTime") {
                    let paint = Paint {
                        at: display,
                        received: number(&meta, "receiveTime"),
                        decode: number(&meta, "processingDuration").map(|seconds| seconds * 1000.),
                        render_start: number(&meta, "presentationTime"),
                    };
                    let mut playback = s.playback.borrow_mut();
                    if let Some((before, after)) = paint.composition_split() {
                        playback.before_composition.add(before);
                        playback.render.add(after);
                    } else if paint.received.is_none() {
                        // Some browsers omit receiveTime but still expose rendering.
                        if let Some(present) = paint.render_start {
                            playback.render.add(display - present);
                        }
                    }
                    if let Some(stamp) = number(&meta, "rtpTimestamp") {
                        s.probes.borrow_mut().present(stamp as u64, paint);
                    }
                }
                s.watch();
            }) as Box<dyn FnMut(f64, JsValue)>);
            s.callback.replace(Some(callback));
            s.watch();
        }
        s
    }

    fn watch(&self) {
        let v = video();
        let Some(f) =
            get(&v, "requestVideoFrameCallback").and_then(|v| v.dyn_into::<Function>().ok())
        else {
            return;
        };
        if let Some(cb) = self.callback.borrow().as_ref() {
            self.callback_id.set(f.call1(&v, cb.as_ref()).ok());
        }
    }

    fn collected(&self, report: &JsValue, item: &JsValue) {
        let ice = ice_rtt(report, item);
        text(
            "perf-ice",
            &ice.map_or_else(|| " / —".into(), |v| format!(" / {v:.1} ms")),
        );
        text(
            "perf-rx",
            &["packetsReceived", "framesReceived", "framesDecoded"]
                .map(|field| number(item, field).map_or_else(|| "—".into(), |n| format!("{n:.0}")))
                .join(" / "),
        );
        let current = Inbound {
            ssrc: number(item, "ssrc"),
            decoded: number(item, "framesDecoded"),
            decode_seconds: number(item, "totalDecodeTime"),
            emitted: number(item, "jitterBufferEmittedCount"),
            buffer_seconds: number(item, "jitterBufferDelay"),
            dropped: number(item, "framesDropped"),
        };
        let interval = self
            .inbound
            .borrow()
            .as_ref()
            .map(|old| current.since(old))
            .unwrap_or_default();
        self.inbound.replace(Some(current));
        ms("perf-decode", interval.decode);
        ms("perf-buffer", interval.buffer);
        self.skips(interval.dropped.map(|n| n as u32));
    }

    fn skips(&self, client: Option<u32>) {
        let item = |n: Option<u32>| n.map_or_else(|| "—".into(), |n| n.to_string());
        text(
            "perf-skip",
            &format!("{} / {}", item(self.host_skips.get()), item(client)),
        );
    }

    fn clear_host(&self) {
        for id in [
            "perf-path",
            "perf-fresh",
            "perf-host",
            "perf-encode",
            "perf-queue",
            "perf-capture",
        ] {
            text(id, "—");
        }
        text("perf-capture-label", "采集");
        self.host_skips.set(None);
        self.supported.set(false);
    }

    fn host(&self, fields: &[&str]) {
        let [
            path,
            backend,
            host,
            fresh,
            capture,
            encode,
            peak,
            queue,
            skip,
        ] = fields
        else {
            return;
        };
        self.last_host.set(now());
        text(
            "perf-path",
            match *path {
                "local" => "本机",
                "direct" => "Tailscale · 直连",
                "peer" => "节点中继",
                "derp" => "DERP 中继",
                _ => "路径未知",
            },
        );
        self.supported
            .set(matches!(*backend, "wgc" | "dxgi" | "file" | "gpu"));
        text(
            "perf-capture-label",
            match *backend {
                "wgc" => "WGC 新帧等待",
                "dxgi" if game_mode() => "DXGI 新帧等待",
                "dxgi" => "DXGI 取帧",
                "gpu" => "GPU 取帧",
                "ffmpeg" => "FFmpeg 取帧及编码",
                "file" => "文件回放",
                _ => "采集",
            },
        );
        for (id, value) in [("perf-host", host), ("perf-fresh", fresh)] {
            text(
                id,
                &value
                    .parse::<f64>()
                    .map_or_else(|_| "—".into(), |v| format!("{v:.1}")),
            );
        }
        ms("perf-capture", us(capture));
        ms("perf-queue", us(queue));
        if let (Some(avg), Some(max)) = (us(encode), us(peak)) {
            text("perf-encode", &format!("{avg:.1} / {max:.1} ms"));
        } else {
            text("perf-encode", "—");
        }
        self.host_skips.set(skip.parse().ok());
    }

    fn mode(&self, input: bool) {
        if self.input.replace(input) != input {
            self.probes.take();
            trace(None);
            text(
                "perf-probe-label",
                if input {
                    "输入后首帧"
                } else {
                    "探测往返"
                },
            );
            let from = if input {
                "输入发出"
            } else {
                "请求发出"
            };
            let to = if self.http || self.drawing {
                "新帧绘制完成"
            } else {
                "新帧预计显示"
            };
            text("perf-note", &format!("{from} → {to}"));
        }
    }
}

// Only the transport associated with this receiver can supply its ICE RTT.
// Never infer the Tailscale route from an ICE candidate type.
fn ice_rtt(report: &JsValue, receiver: &JsValue) -> Option<f64> {
    let lookup = get(report, "get")?.dyn_into::<Function>().ok()?;
    let transport = lookup.call1(report, &get(receiver, "transportId")?).ok()?;
    let pair = lookup
        .call1(report, &get(&transport, "selectedCandidatePairId")?)
        .ok()?;
    Some(1000. * number(&pair, "currentRoundTripTime")?)
}

fn inbound(report: &JsValue) -> Option<JsValue> {
    for pair in js_sys::try_iter(report).ok()??.flatten() {
        let item = js_sys::Array::from(&pair).get(1);
        if get(&item, "type")? == "inbound-rtp" && get(&item, "kind")? == "video" {
            return Some(item);
        }
    }
    None
}

// Only these numeric counters leave the viewer. In particular, no raw report,
// candidate, SSRC, wall clock or decoder details go to the trial journal.
fn feedback(item: &JsValue) -> String {
    let mut line = String::from("rx");
    for field in [
        "packetsReceived",
        "packetsLost",
        "framesReceived",
        "framesDecoded",
        "framesDropped",
        "keyFramesDecoded",
        "pliCount",
        "nackCount",
    ] {
        let value = get(item, field)
            .and_then(|n| n.as_f64())
            .filter(|n| n.is_finite());
        line.push(' ');
        if let Some(value) = value {
            line.push_str(&format!("{value:.0}"));
        } else {
            line.push('-');
        }
    }
    line
}

impl App {
    // One getStats call serves both the optional panel and the trial. A late
    // promise must never feed the next peer, HTTP leg or a new panel session.
    pub(super) fn sample_receiver(self: &Rc<Self>, link: &mut Link) {
        let trial = self.remote.ready.get() && element("app").has_attribute("data-trial-ms");
        let panel = self
            .remote
            .monitor
            .epoch
            .borrow()
            .as_ref()
            .map(Rc::downgrade);
        if link.stats_pending || (!trial && panel.is_none()) {
            return;
        }
        link.stats_pending = true;
        let app = Rc::downgrade(self);
        let epoch = self.generation.get();
        let request = link.peer.get_stats();
        spawn_local(async move {
            let result = JsFuture::from(request).await;
            let Some(app) = app.upgrade().filter(|a| a.generation.get() == epoch) else {
                return;
            };
            let mut current = app.link.borrow_mut();
            let Some(link) = current.as_mut().filter(|l| l.http.is_none()) else {
                return;
            };
            link.stats_pending = false;
            drop(current);
            if doc().hidden() {
                return;
            }
            let Ok(report) = result else { return };
            let Some(item) = inbound(&report) else { return };
            if trial && app.remote.ready.get() {
                app.remote.send(&feedback(&item));
            }
            if let Some(s) = panel.and_then(|p| p.upgrade()) {
                s.collected(&report, &item);
            }
        });
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    enabled: Cell<bool>,
    epoch: RefCell<Option<Rc<Session>>>,
    serial: Cell<u32>,
}

impl Monitor {
    pub(super) fn active(&self) -> bool {
        self.epoch.borrow().is_some()
    }
    pub(super) fn reset(&self) {
        self.epoch.take();
        trace(None);
        show("telemetry", false);
    }
    pub(super) fn received(&self, fields: &[&str]) {
        let active = self.epoch.borrow();
        let Some(s) = active.as_ref() else { return };
        match fields {
            ["meter", data @ ..] => s.host(data),
            ["probe", id, stamp, tail @ ..] => {
                if let (Ok(id), Ok(stamp)) = (id.parse(), stamp.parse()) {
                    let host = match tail {
                        [a, b, c, d] => {
                            let values = || Some([us(a)?, us(b)?, us(c)?, us(d)?]);
                            values()
                        }
                        [] => None,
                        _ => return,
                    };
                    s.probes.borrow_mut().reply(id, stamp, host);
                }
            }
            _ => {}
        }
    }
    pub(super) fn submitted(&self, stamp: f64, queue: u32, received: Option<f64>) {
        if let Some(s) = self.epoch.borrow().as_ref() {
            let mut frames = s.submitted.borrow_mut();
            if frames.len() >= 64 {
                frames.pop_front();
            }
            let submit = now();
            frames.push_back((stamp as u64, received.unwrap_or(submit), submit));
            let mut p = s.playback.borrow_mut();
            p.max_queue = p.max_queue.max(queue);
        }
    }
    pub(super) fn decoded(&self, stamp: Option<f64>, start: f64, end: Option<f64>) {
        let active = self.epoch.borrow();
        let Some(s) = active.as_ref() else { return };
        let mut p = s.playback.borrow_mut();
        if let Some(stamp) = stamp {
            let mut frames = s.submitted.borrow_mut();
            let input = frames
                .iter()
                .position(|(key, ..)| *key == stamp as u64)
                .and_then(|i| frames.remove(i));
            let decode = input.map(|(_, _, sent)| start - sent);
            if let Some(d) = decode {
                p.decode.add(d);
            }
            if let Some(at) = end {
                s.probes.borrow_mut().present(
                    stamp as u64,
                    Paint {
                        at,
                        received: input.map(|(_, t, _)| t),
                        decode,
                        render_start: Some(start),
                    },
                );
            }
        }
        if let Some(at) = end {
            p.render.add(at - start);
        } else {
            p.skipped += 1;
        }
    }
    pub(super) fn drawn(&self, frame: &web_sys::VideoFrame, start: f64, end: f64) {
        let active = self.epoch.borrow();
        let Some(s) = active.as_ref().filter(|s| s.drawing) else {
            return;
        };
        s.playback.borrow_mut().render.add(end - start);
        // Only match a probe if the frame itself exposes an RTP timestamp.
        // The native video callback belongs to a different presentation path.
        let stamp = get(frame, "metadata")
            .and_then(|f| f.dyn_into::<Function>().ok())
            .and_then(|f| f.call0(frame).ok())
            .and_then(|m| number(&m, "rtpTimestamp"));
        if let Some(key) = stamp {
            s.probes.borrow_mut().present(
                key as u64,
                Paint {
                    at: end,
                    received: None,
                    decode: None,
                    render_start: Some(start),
                },
            );
        }
    }
    fn activate(&self, http: bool, drawing: bool) {
        self.epoch.replace(Some(Session::new(http, drawing)));
        show("telemetry", true);
    }
}

impl Remote {
    fn probe(&self, s: &Session, t: f64) {
        if !s.supported.get() || t < s.next_probe.get() {
            return;
        }
        let id = self.monitor.serial.get().wrapping_add(1);
        if s.probes.borrow_mut().start(id, t) {
            self.monitor.serial.set(id);
            self.send(&format!("probe {id}"));
        }
        s.next_probe.set(t + 500.);
    }

    // The marker travels after the real input on the same ordered socket.
    // No key codes or pointer positions are recorded by the monitor.
    pub(super) fn action(&self, message: &str) {
        let active = self.monitor.epoch.borrow();
        let sample = active
            .as_ref()
            .filter(|_| self.controlling.get())
            .map(|s| (s, now()));
        self.send(message);
        if let Some((s, t)) = sample {
            s.mode(true);
            self.probe(s, t);
        }
    }

    pub(super) fn measure(&self, link: &Link, frames: u32, t: f64) {
        let monitor = &self.monitor;
        if !monitor.enabled.get() {
            return;
        }
        if !monitor.active() {
            monitor.activate(link.http.is_some(), link.drawing);
        }
        let active = monitor.epoch.borrow();
        let Some(s) = active.as_ref() else { return };
        if let Some((old, when)) = s.frames.replace(Some((frames, t))) {
            let rate = frames.saturating_sub(old) as f64 * 1000. / (t - when).max(1.);
            text("perf-play", &format!("{rate:.1}"));
        }
        if t - s.last_host.get() > 2500. {
            s.clear_host();
        }
        text(
            "perf-rtt",
            &element("rtt").text_content().unwrap_or_default(),
        );
        s.mode(self.controlling.get());
        trace(s.probes.borrow().recent(t));
        if self.ready.get() {
            self.send("meter");
            if !s.input.get() {
                self.probe(s, t);
            }
        }
        let playback = s.playback.take();
        ms("perf-render", playback.render.value());
        if s.http {
            ms("perf-decode", playback.decode.value());
            text("perf-buffer", &format!("{} 帧", playback.max_queue));
            s.skips(Some(playback.skipped));
        } else {
            ms("perf-submit", playback.before_composition.value());
        }
    }
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    for button in ["performance", "full-performance"] {
        let a = app.clone();
        event(&element(button), "click", move || {
            let current = a.link.borrow();
            let Some(link) = current.as_ref().filter(|s| s.live) else {
                return;
            };
            let m = &a.remote.monitor;
            let enabled = !m.enabled.get();
            m.enabled.set(enabled);
            for id in ["performance", "full-performance"] {
                let _ = element(id)
                    .set_attribute("aria-pressed", if enabled { "true" } else { "false" });
            }
            if enabled {
                m.activate(link.http.is_some(), link.drawing);
            } else {
                m.reset();
            }
            if a.remote.controlling.get() {
                let _ = element("stage")
                    .unchecked_ref::<web_sys::HtmlElement>()
                    .focus();
            }
        })?;
    }
    Ok(())
}
