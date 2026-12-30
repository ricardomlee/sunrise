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
fn us(s: &str) -> Option<f64> {
    Some(s.parse::<u64>().ok()? as f64 / 1000.)
}

#[derive(Default)]
struct Playback {
    decode: Mean,
    render: Mean,
    skipped: u32,
    max_queue: u32,
}

type Callback = Closure<dyn FnMut(f64, JsValue)>;

#[derive(Default)]
struct Session {
    http: bool,
    frames: Cell<Option<(u32, f64)>>,
    last_host: Cell<f64>,
    host_skips: Cell<Option<u32>>,
    inbound: RefCell<Option<Inbound>>,
    fetching: Cell<bool>,
    callback: RefCell<Option<Callback>>,
    callback_id: Cell<Option<JsValue>>,
    submitted: RefCell<VecDeque<(u64, f64)>>,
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
    fn new(http: bool) -> Rc<Self> {
        let mut session = Self::default();
        session.http = http;
        let s = Rc::new(session);
        text("perf-transport", if http { "WebCodecs" } else { "WebRTC" });
        text(
            "perf-rtt-label",
            if http {
                "控制往返"
            } else {
                "控制 / ICE 往返"
            },
        );
        text("perf-rtt", "—");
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
            if http {
                "画布绘制"
            } else {
                "预计显示等待"
            },
        );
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
            if http {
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
            "perf-probe",
            "perf-skip",
        ] {
            text(id, "—");
        }
        s.clear_host();
        if !http {
            let weak = Rc::downgrade(&s);
            let callback = Closure::wrap(Box::new(move |_: f64, meta: JsValue| {
                let Some(s) = weak.upgrade() else { return };
                s.callback_id.take();
                if let Some(display) = number(&meta, "expectedDisplayTime") {
                    if let Some(present) = number(&meta, "presentationTime") {
                        s.playback.borrow_mut().render.add(display - present);
                    }
                    if let Some(stamp) = number(&meta, "rtpTimestamp") {
                        s.probes.borrow_mut().present(stamp as u64, display);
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

    fn collect(self: &Rc<Self>, peer: &Peer) {
        if self.fetching.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        let request = peer.get_stats();
        spawn_local(async move {
            let report = JsFuture::from(request).await;
            let Some(s) = weak.upgrade() else { return };
            s.fetching.set(false);
            let (current, ice) = report
                .ok()
                .and_then(|report| inbound(&report))
                .map_or((None, None), |(c, rtt)| (Some(c), rtt));
            text(
                "perf-ice",
                &ice.map_or_else(|| " / —".into(), |v| format!(" / {v:.1} ms")),
            );
            let interval = match (&current, &*s.inbound.borrow()) {
                (Some(new), Some(old)) => new.since(old),
                _ => Interval::default(),
            };
            s.inbound.replace(current);
            ms("perf-decode", interval.decode);
            ms("perf-buffer", interval.buffer);
            s.skips(interval.dropped.map(|n| n as u32));
        });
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
            .set(matches!(*backend, "wgc" | "dxgi" | "file"));
        text(
            "perf-capture-label",
            match *backend {
                "wgc" => "WGC 新帧等待",
                "dxgi" => "DXGI 取帧",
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
            text("perf-probe", "—");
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
            let to = if self.http {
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

fn inbound(report: &JsValue) -> Option<(Inbound, Option<f64>)> {
    for pair in js_sys::try_iter(report).ok()??.flatten() {
        let item = js_sys::Array::from(&pair).get(1);
        if get(&item, "type")? != "inbound-rtp" || get(&item, "kind")? != "video" {
            continue;
        }
        return Some((
            Inbound {
                ssrc: number(&item, "ssrc"),
                decoded: number(&item, "framesDecoded"),
                decode_seconds: number(&item, "totalDecodeTime"),
                emitted: number(&item, "jitterBufferEmittedCount"),
                buffer_seconds: number(&item, "jitterBufferDelay"),
                dropped: number(&item, "framesDropped"),
            },
            ice_rtt(report, &item),
        ));
    }
    None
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
        show("telemetry", false);
    }
    pub(super) fn received(&self, fields: &[&str]) {
        let active = self.epoch.borrow();
        let Some(s) = active.as_ref() else { return };
        match fields {
            ["meter", data @ ..] => s.host(data),
            ["probe", id, stamp] => {
                if let (Ok(id), Ok(stamp)) = (id.parse(), stamp.parse()) {
                    s.probes.borrow_mut().reply(id, stamp);
                }
            }
            _ => {}
        }
    }
    pub(super) fn submitted(&self, stamp: f64, queue: u32) {
        if let Some(s) = self.epoch.borrow().as_ref() {
            let mut frames = s.submitted.borrow_mut();
            if frames.len() >= 64 {
                frames.pop_front();
            }
            frames.push_back((stamp as u64, now()));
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
            if let Some(i) = frames.iter().position(|(key, _)| *key == stamp as u64) {
                if let Some((_, sent)) = frames.remove(i) {
                    p.decode.add(start - sent);
                }
            }
            if let Some(at) = end {
                s.probes.borrow_mut().present(stamp as u64, at);
            }
        }
        if let Some(at) = end {
            p.render.add(at - start);
        } else {
            p.skipped += 1;
        }
    }
    fn activate(&self, http: bool) {
        self.epoch.replace(Some(Session::new(http)));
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
            monitor.activate(link.http.is_some());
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
        ms("perf-probe", s.probes.borrow().recent(t));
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
            s.collect(&link.peer);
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
                m.activate(link.http.is_some());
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
