//! Desktop delivery feedback and opt-in diagnostics. Late WebRTC promises
//! and callbacks hold only a weak reference.
use super::{companion::Remote, samples::*, *};
use js_sys::{Function, Reflect};
use web_sys::{MessageEvent, RtcDataChannel, RtcDataChannelInit, RtcDataChannelState};

// An optional, lossy copy of passive markers on pinned game sessions.
// All keyboard/mouse events and their markers stay on the ordered socket.
pub(super) struct Markers {
    channel: RtcDataChannel,
    _echo: Closure<dyn FnMut(MessageEvent)>,
}

impl Drop for Markers {
    fn drop(&mut self) {
        self.channel.set_onmessage(None);
        self.channel.close();
    }
}

impl Remote {
    pub(super) fn open_markers(&self, peer: &Peer) {
        let options = RtcDataChannelInit::new();
        options.set_ordered(false);
        options.set_max_retransmits(0);
        // Some embedded viewers omit SCTP or throw on channel creation.
        let open = || {
            get(peer, "createDataChannel")?
                .dyn_into::<Function>()
                .ok()?
                .call2(peer, &"sunrise-probe-v1".into(), &options)
                .ok()?
                .dyn_into::<RtcDataChannel>()
                .ok()
        };
        let Some(channel) = open() else { return };
        let monitor = Rc::downgrade(&self.monitor);
        let echo = Closure::wrap(Box::new(move |ev: MessageEvent| {
            if let Some(monitor) = monitor.upgrade()
                && let Some(id) = ev.data().as_string().and_then(|s| s.parse().ok())
                && let Some(s) = monitor.epoch.borrow().as_ref()
            {
                s.echo.borrow_mut().record(id, now(), None);
            }
        }) as Box<dyn FnMut(MessageEvent)>);
        channel.set_onmessage(Some(echo.as_ref().unchecked_ref()));
        self.markers.replace(Some(Markers {
            channel,
            _echo: echo,
        }));
    }
}

fn get(value: &JsValue, field: &str) -> Option<JsValue> {
    Reflect::get(value, &field.into()).ok()
}
fn number(value: &JsValue, field: &str) -> Option<f64> {
    get(value, field)?
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.)
}
pub(super) fn frame_rtp(frame: &web_sys::VideoFrame) -> Option<u32> {
    let meta = get(frame, "metadata")?
        .dyn_into::<Function>()
        .ok()?
        .call0(frame)
        .ok()?;
    let stamp = number(&meta, "rtpTimestamp")?;
    (stamp.fract() == 0. && stamp <= u32::MAX as f64).then_some(stamp as u32)
}
fn ms(id: &str, value: Option<f64>) {
    text(
        id,
        &value.map_or_else(|| "—".into(), |v| format!("{v:.1} ms")),
    );
}
fn trace(row: Option<Trace>) {
    if row.is_none() {
        show("perf-echo", false);
    }
    let panel = element("perf-probe");
    ms("perf-probe", row.map(|v| v.total));
    if let Some(row) = row {
        let _ = panel.set_attribute("data-trace", &row.fields());
    } else {
        let _ = panel.remove_attribute("data-trace");
    }
    let detail = row.and_then(|t| Some((t.host?, t.residual?, t.client?)));
    let split = row.and_then(|t| t.wait_and_rest());
    if let Some((host, transit, client)) = detail {
        let host_ms: f64 = host.iter().sum();
        text(
            "perf-chain",
            &format!("主机 {host_ms:.1} · 收发 {transit:.1} · 播放 {client:.1} ms"),
        );
    } else if let Some((wait, rest)) = split {
        text(
            "perf-chain",
            &format!("等新帧 {wait:.1} · 其余耗时 {rest:.1} ms"),
        );
    }
    show("perf-chain", detail.is_some() || split.is_some());
}

fn us(s: &str) -> Option<f64> {
    Some(s.parse::<u64>().ok()? as f64 / 1000.)
}

#[derive(Default)]
struct Playback {
    before_composition: Mean,
    render: Mean,
}

type Callback = Closure<dyn FnMut(f64, JsValue)>;

#[derive(Default)]
struct Session {
    drawing: bool,
    frames: Cell<Option<(u32, f64)>>,
    last_host: Cell<f64>,
    host_skips: Cell<Option<u32>>,
    inbound: RefCell<Option<Inbound>>,
    callback: RefCell<Option<Callback>>,
    callback_id: Cell<Option<JsValue>>,
    playback: RefCell<Playback>,
    probes: RefCell<Probes>,
    echo: RefCell<Echo>,
    reported: Cell<Option<u32>>,
    ice: Cell<Option<(f64, f64)>>,
    phase: RefCell<ProbePhase>,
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
    fn new(drawing: bool) -> Rc<Self> {
        let mut session = Self::default();
        session.drawing = drawing;
        let s = Rc::new(session);
        text(
            "perf-transport",
            if drawing {
                "WebRTC · Canvas"
            } else {
                "WebRTC"
            },
        );
        text(
            "perf-play-label",
            if drawing { "绘制 fps" } else { "播放 fps" },
        );
        text("perf-rtt-label", "控制 / ICE 往返");
        text("perf-rtt", "—");
        show("perf-rx-label", true);
        show("perf-rx", true);
        text("perf-rx", "—");
        show("perf-ice", true);
        text("perf-ice", " / —");
        text("perf-buffer-label", "抖动缓冲");
        text("perf-decode-label", "解码");
        text(
            "perf-render-label",
            if drawing {
                "画布绘制"
            } else {
                "提交 → 预计显示"
            },
        );
        show("perf-submit-label", !drawing);
        show("perf-submit", !drawing);
        text("perf-skip-label", "主机跳采 / 浏览器丢帧");
        text("perf-probe-label", "探测往返");
        text(
            "perf-note",
            if drawing {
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
        if !drawing {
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
        self.ice.set(ice.map(|v| (now(), v)));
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
        let current = counters(item);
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
                "ipv6" => "IPv6 · 直连",
                "direct" => "Tailscale · 直连",
                "peer" => "节点中继",
                "derp" => "DERP 中继",
                _ => "路径未知",
            },
        );
        self.supported.set(matches!(
            *backend,
            "wgc" | "dxgi" | "file" | "gpu" | "iddcx" | "vdd-control"
        ));
        text(
            "perf-capture-label",
            match *backend {
                "wgc" => "WGC 新帧等待",
                "dxgi" if game_mode() => "DXGI 新帧等待",
                "dxgi" => "DXGI 取帧",
                "gpu" => "GPU 取帧",
                "vdd-control" => "离屏交换链取帧",
                "iddcx" => "虚拟屏取帧",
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
            let to = if self.drawing {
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

fn counters(item: &JsValue) -> Inbound {
    Inbound {
        ssrc: number(item, "ssrc"),
        decoded: number(item, "framesDecoded"),
        decode_seconds: number(item, "totalDecodeTime"),
        emitted: number(item, "jitterBufferEmittedCount"),
        buffer_seconds: number(item, "jitterBufferDelay"),
        dropped: number(item, "framesDropped"),
    }
}

// A single, per-peer interval. The host sees only four bounded numbers.
// Decode time stays local: a slow decoder alone is not evidence of congestion.
pub(super) struct Delivery {
    at: f64,
    bytes: f64,
    received: f64,
    lost: f64,
    assembly: Option<f64>,
    counts: Inbound,
}
impl Delivery {
    fn read(item: &JsValue) -> Option<Self> {
        Some(Self {
            at: number(item, "timestamp")?,
            bytes: number(item, "bytesReceived")?,
            received: number(item, "packetsReceived")?,
            lost: get(item, "packetsLost")?.as_f64()?.max(0.),
            assembly: number(item, "totalAssemblyTime"),
            counts: counters(item),
        })
    }

    fn report(&self, old: &Self, remote: &Remote) {
        let dt = self.at - old.at;
        let received = self.received - old.received;
        if !(350.0..=1600.0).contains(&dt)
            || self.counts.ssrc != old.counts.ssrc
            || self.bytes < old.bytes
            || received <= 0.
        {
            show("delivery-row", false);
            show("buffer-row", false);
            return;
        }
        let lost = (self.lost - old.lost).max(0.);
        let fraction = lost / (received + lost);
        let kbps = (self.bytes - old.bytes) * 8. / dt;
        let delta = self.counts.since(&old.counts);
        let ms = |v: Option<f64>| v.map_or_else(|| "—".to_string(), |n| format!("{n:.1} ms"));
        text(
            "delivery",
            &format!("{:.1} Mbps / {:.1}%", kbps / 1000., fraction * 100.),
        );
        text(
            "net-buffer",
            &format!("{} / {}", ms(delta.buffer), ms(delta.decode)),
        );
        show("delivery-row", true);
        show("buffer-row", true);
        // Sum of first-to-last packet spans per sampling interval. A
        // missing counter is common and disables only this signal.
        let busy = self
            .assembly
            .zip(old.assembly)
            .map(|(a, b)| ((a - b) * 1e6 / dt).clamp(0., 1000.))
            .unwrap_or_default();
        remote.send_delivery(&format!(
            "delivery {:.0} {:.0} {:.0} {:.0}",
            kbps.min(200_000.),
            fraction * 1000.,
            delta.buffer.unwrap_or(0.).min(5000.),
            busy
        ));
    }
}

impl App {
    // One getStats call serves desktop adaptation, panel and trial. A late
    // promise must never feed the next peer, HTTP leg or a new panel session.
    pub(super) fn sample_receiver(self: &Rc<Self>, link: &mut Link) {
        let trial = self.remote.ready.get() && element("app").has_attribute("data-trial-ms");
        let desktop = self.remote.ready.get() && element("app").has_attribute("data-desktop");
        let panel = self
            .remote
            .monitor
            .epoch
            .borrow()
            .as_ref()
            .map(Rc::downgrade);
        if link.stats_pending || (!desktop && !trial && panel.is_none()) {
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
            let Some(link) = current.as_mut() else {
                return;
            };
            link.stats_pending = false;
            if doc().hidden() {
                link.delivery = None;
                return;
            }
            let Ok(report) = result else { return };
            let Some(item) = inbound(&report) else { return };
            if desktop && app.remote.ready.get() {
                let last = std::mem::replace(&mut link.delivery, Delivery::read(&item));
                if let (Some(prev), Some(next)) = (last, link.delivery.as_ref()) {
                    next.report(&prev, &app.remote);
                }
            }
            drop(current);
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
            ["probe-ack", id, early @ ("0" | "1")] => {
                if let Ok(id) = id.parse() {
                    s.echo.borrow_mut().record(id, now(), Some(*early == "1"));
                }
            }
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
    pub(super) fn drawn(&self, frame: &web_sys::VideoFrame, start: f64, end: f64) {
        let active = self.epoch.borrow();
        let Some(s) = active.as_ref().filter(|s| s.drawing) else {
            return;
        };
        s.playback.borrow_mut().render.add(end - start);
        // Avoid a JS call and metadata allocation on every unrelated draw.
        // From start until completion, either the frame or reply can win.
        if !s.probes.borrow().pending() {
            return;
        }
        // Only match a probe if the frame itself exposes an RTP timestamp.
        // The native video callback belongs to a different presentation path.
        if let Some(key) = frame_rtp(frame) {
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
    fn activate(&self, drawing: bool) {
        self.epoch.replace(Some(Session::new(drawing)));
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
            if !s.input.get() && element("app").has_attribute("data-paired-probe") {
                s.echo.replace(Echo {
                    id,
                    start: t,
                    ..Default::default()
                });
                if let Some(marker) = self.markers.borrow().as_ref()
                    && marker.channel.ready_state() == RtcDataChannelState::Open
                    && marker.channel.buffered_amount() == 0
                {
                    let _ = marker.channel.send_with_str(&id.to_string());
                }
            }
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

    fn passive_probe(self: &Rc<Self>, session: &Rc<Session>, t: f64) {
        if !session.supported.get() || t < session.next_probe.get() {
            return;
        }
        if !element("app").has_attribute("data-vdd") {
            self.probe(session, t);
            return;
        }
        let delay = session.phase.borrow_mut().next_delay_ms();
        let remote = Rc::downgrade(self);
        let epoch = Rc::downgrade(session);
        let send = Closure::once_into_js(move || {
            let (Some(remote), Some(s)) = (remote.upgrade(), epoch.upgrade()) else {
                return;
            };
            if remote.ready.get() && !remote.controlling.get() && !s.input.get() && !doc().hidden()
            {
                // Start the clock at dispatch, never at timer creation.
                remote.probe(&s, now());
            }
        });
        let _ = window()
            .set_timeout_with_callback_and_timeout_and_arguments_0(send.unchecked_ref(), delay);
    }

    fn paired(&self, s: &Session, row: Trace) {
        let echo = *s.echo.borrow();
        let Some(ws) = echo.ws else { return };
        if row.id != echo.id || s.reported.replace(Some(row.id)) == Some(row.id) {
            return;
        }
        let winner = if echo.rtc_first { "RTC" } else { "WS" };
        let rtc = echo.rtc.map_or_else(|| "—".into(), |t| format!("{t:.1}"));
        text(
            "perf-echo",
            &format!("同次回声 WS {ws:.1} · RTC {rtc} ms · {winner} 先到"),
        );
        show("perf-echo", true);
        // An ICE reading near dispatch may itself reflect an older STUN
        // exchange. Never subtract it from the matched frame measurement.
        let ice = s
            .ice
            .get()
            .filter(|(at, _)| (at - echo.start).abs() <= 500.)
            .map(|(_, v)| v);
        let host = |i: usize| row.host.map(|p| p[i]);
        let values = [
            Some(ws),
            echo.rtc,
            ice,
            self.rtt.get(),
            Some(row.total),
            host(0),
            host(1),
            host(2),
            host(3),
            row.render,
        ];
        let mut line = format!("timing {} {}", row.id, u8::from(echo.rtc_first));
        for value in values {
            line.push(' ');
            if let Some(v) = value.filter(|v| (0.0..=5500.).contains(v)) {
                line.push_str(&format!("{:.0}", v * 1000.));
            } else {
                line.push('-');
            }
        }
        self.send(&line);
    }

    pub(super) fn measure(self: &Rc<Self>, link: &Link, frames: u32, t: f64) {
        let monitor = &self.monitor;
        if !monitor.enabled.get() {
            return;
        }
        if !monitor.active() {
            monitor.activate(link.drawing);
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
        let row = s.probes.borrow().recent(t);
        trace(row);
        if let Some(row) = row
            && !s.input.get()
            && self.ready.get()
        {
            self.paired(s, row);
        }
        if self.ready.get() {
            self.send("meter");
            if !s.input.get() {
                self.passive_probe(s, t);
            }
        }
        let playback = s.playback.take();
        ms("perf-render", playback.render.value());
        ms("perf-submit", playback.before_composition.value());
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
                m.activate(link.drawing);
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
