//! Session-scoped control, speaker playback and measurements. The socket is
//! independent of the video transport and always returns to view-only on loss.
use super::*;
use js_sys::Uint8Array;
use web_sys::{AudioContext, BinaryType, GainNode, HtmlElement, MessageEvent, WebSocket};

struct Player {
    ctx: AudioContext,
    gain: GainNode,
    next: f64,
}
impl Player {
    fn new() -> JsResult<Self> {
        let ctx = AudioContext::new()?;
        let _ = ctx.resume()?;
        let gain = ctx.create_gain()?;
        gain.connect_with_audio_node(&ctx.destination())?;
        gain.gain().set_value(volume());
        Ok(Self {
            ctx,
            gain,
            next: 0.,
        })
    }
    fn play(&mut self, data: JsValue) -> JsResult<()> {
        let packet = Uint8Array::new(&data);
        if packet.length() != 3840 {
            return Err("音频帧格式无效".into());
        }
        let time = self.ctx.current_time();
        if self.next - time > 0.14 {
            return Ok(());
        } // bounded lookahead under jitter
        if self.next < time + 0.004 {
            self.next = time + 0.045;
        }
        let raw = packet.to_vec();
        let buffer = self.ctx.create_buffer(2, 960, 48_000.)?;
        let mut samples = [0f32; 960];
        for channel in 0..2 {
            for (i, s) in samples.iter_mut().enumerate() {
                let j = i * 4 + channel * 2;
                *s = i16::from_le_bytes([raw[j], raw[j + 1]]) as f32 / 32768.;
            }
            buffer.copy_to_channel(&samples, channel as i32)?;
        }
        let source = self.ctx.create_buffer_source()?;
        source.set_buffer(Some(&buffer));
        source.connect_with_audio_node(&self.gain)?;
        source.start_with_when(self.next)?;
        self.next += 0.020;
        Ok(())
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.ctx.close();
    }
}

struct Wire {
    ws: WebSocket,
    _open: Closure<dyn FnMut()>,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _closed: Closure<dyn FnMut()>,
}
impl Drop for Wire {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

#[derive(Default)]
pub(super) struct Remote {
    pub(super) monitor: Rc<performance::Monitor>,
    wire: RefCell<Option<Wire>>,
    player: RefCell<Option<Player>>,
    pub(super) controlling: Cell<bool>,
    pub(super) allow_lock: Cell<bool>,
    pub(super) locked: Cell<bool>,
    requested: Cell<bool>,
    pub(super) ready: Cell<bool>,
    next_try: Cell<f64>,
    last_response: Cell<f64>,
    bytes: Cell<Option<(f64, u64)>>,
    notice_until: Cell<f64>,
}
fn volume() -> f32 {
    element("volume")
        .unchecked_into::<HtmlInputElement>()
        .value_as_number() as f32
        / 100.
}
fn toggle(id: &str, on: bool, label: &str) {
    for target in [id, &format!("full-{id}")] {
        let _ = element(target).set_attribute("aria-pressed", if on { "true" } else { "false" });
        text(target, label);
    }
}
fn stage() -> HtmlElement {
    element("stage").unchecked_into()
}

impl Remote {
    pub(super) fn notify(&self, s: &str) {
        text("notice", s);
        show("notice", true);
        self.notice_until.set(now() + 3500.);
    }
    pub(super) fn send(&self, s: &str) {
        if let Some(wire) = self.wire.borrow().as_ref() {
            if wire.ws.ready_state() == WebSocket::OPEN {
                // Do not replay stale commands after a prolonged network stall.
                if wire.ws.buffered_amount() > 8192 || wire.ws.send_with_str(s).is_err() {
                    let _ = wire.ws.close();
                }
            }
        }
    }
    pub(super) fn release(&self) {
        let requested = self.requested.replace(false);
        let active = self.controlling.replace(false);
        self.locked.set(false);
        show("lock", false);
        if doc().pointer_lock_element() == Some(element("stage")) {
            doc().exit_pointer_lock();
        }
        if requested || active {
            show("notice", false);
            self.send("input off");
        }
        toggle("control", false, "启用控制");
        element("stage").set_class_name("");
    }
    fn mute(&self) {
        if self.player.take().is_some() {
            self.send("audio off");
        }
        toggle("sound", false, "开启声音");
    }
    fn unavailable(&self) {
        self.monitor.reset();
        self.ready.set(false);
        self.release();
        self.bytes.set(None);
        text("rtt", "—");
        text("rate", "—");
        show("control", false);
        show("full-control", false);
        show("sound", false);
        show("full-sound", false);
        show("readonly", true);
        show("level", false);
        text("access", "主机需分别允许声音和控制。画质在连接时生效。");
    }
    pub(super) fn detach(&self, stop: bool) {
        self.unavailable();
        if stop {
            self.mute();
        }
        self.wire.take();
        self.next_try.set(0.);
        show("notice", false);
    }
    fn received(&self, ev: MessageEvent) {
        let Some(s) = ev.data().as_string() else {
            let failed = self
                .player
                .borrow_mut()
                .as_mut()
                .is_some_and(|p| p.play(ev.data()).is_err());
            if failed {
                self.mute();
                self.notify("音频播放失败，请重新开启声音。");
            }
            return;
        };
        let parts = s.split(' ').collect::<Vec<_>>();
        match parts.as_slice() {
            ["meter" | "probe", ..] => self.monitor.received(&parts),
            ["ready", input, audio] => {
                self.ready.set(true);
                self.last_response.set(now());
                let input = *input == "1";
                let audio = *audio == "1";
                show("control", input);
                show("full-control", input);
                show("readonly", !input);
                show("sound", audio);
                show("full-sound", audio);
                show("level", audio);
                if !audio {
                    self.mute();
                } else if self.player.borrow().is_some() {
                    self.send("audio on");
                }
                let controls = if input {
                    "启用控制后可以点按、拖动或使用键鼠。Esc 释放控制。"
                } else {
                    "仅查看。主机未开启键鼠控制。"
                };
                let speakers = if audio {
                    "可播放主机系统声音。"
                } else {
                    "主机未开启声音。"
                };
                text("access", &format!("{controls}{speakers}"));
            }
            ["stats", stamp, bytes] => {
                let (Ok(stamp), Ok(bytes)) = (stamp.parse::<u64>(), bytes.parse::<u64>()) else {
                    return;
                };
                let t = now();
                self.last_response.set(t);
                text("rtt", &format!("{:.0} ms", (t - stamp as f64).max(0.)));
                if let Some((prev, total)) = self.bytes.replace(Some((t, bytes))) {
                    if t - prev > 100. {
                        let mbps = bytes.saturating_sub(total) as f64 * 0.008 / (t - prev);
                        text("rate", &format!("{mbps:.2} Mbps"));
                    }
                }
            }
            ["input", "on"] if self.requested.get() && !doc().hidden() => {
                self.controlling.set(true);
                toggle("control", true, "释放控制");
                element("stage").set_class_name("controlling");
                show("lock", self.allow_lock.get() && controls::can_lock());
                let _ = stage().focus();
                self.notify("已启用控制 · 按 Esc 释放");
            }
            ["input", "on"] => self.send("input off"),
            ["input", "error"] => {
                self.release();
                self.notify("主机无法接收输入，已恢复仅查看。");
            }
            ["audio", "on"] if self.player.borrow().is_some() => {
                toggle("sound", true, "静音");
            }
            ["audio", "error"] => {
                self.mute();
                self.notify("主机音频不可用，请检查默认播放设备是否为 48 kHz 双声道。");
            }
            ["denied"] => {
                self.release();
                self.mute();
                self.notify("主机未授权此操作。");
            }
            _ => {}
        }
    }
}

impl App {
    fn attach(self: &Rc<Self>, id: &str) -> JsResult<()> {
        let origin = window().location().origin()?.replacen("http", "ws", 1);
        let ws = WebSocket::new(&format!("{origin}/companion"))?;
        ws.set_binary_type(BinaryType::Arraybuffer);
        let hello = format!("{id} Bearer {}", self.key.borrow());
        let w = ws.clone();
        let open = Closure::wrap(Box::new(move || {
            let _ = w.send_with_str(&hello);
        }) as Box<dyn FnMut()>);
        let weak = Rc::downgrade(self);
        let message = Closure::wrap(Box::new(move |e: MessageEvent| {
            if let Some(a) = weak.upgrade() {
                a.remote.received(e);
            }
        }) as Box<dyn FnMut(MessageEvent)>);
        let weak = Rc::downgrade(self);
        let closed = Closure::wrap(Box::new(move || {
            if let Some(a) = weak.upgrade() {
                let r = &a.remote;
                let active = r.controlling.get();
                r.unavailable();
                if active {
                    r.notify("控制连接中断，已释放键鼠。");
                }
                r.next_try.set(now() + 2000.);
            }
        }) as Box<dyn FnMut()>);
        ws.set_onopen(Some(open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(closed.as_ref().unchecked_ref()));
        self.remote.wire.replace(Some(Wire {
            ws,
            _open: open,
            _message: message,
            _closed: closed,
        }));
        self.remote.last_response.set(now());
        Ok(())
    }

    pub(super) fn pulse(self: &Rc<Self>, id: &str, t: f64) {
        let r = &self.remote;
        if t > r.notice_until.get() {
            show("notice", false);
        }
        if doc().hidden() || id.is_empty() {
            return;
        }
        if r.wire.borrow().as_ref().is_some_and(|w| {
            w.ws.ready_state() == WebSocket::CLOSED || t - r.last_response.get() > 5500.
        }) {
            r.unavailable();
            r.wire.take();
        }
        if r.wire.borrow().is_none() && t >= r.next_try.get() {
            r.next_try.set(t + 4000.);
            if self.attach(id).is_err() {
                text("access", "控制通道不可用，仍可观看。");
            }
        }
        if r.ready.get() {
            r.send(&format!("ping {}", t as u64));
        }
    }
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    let a = app.clone();
    event(&element("volume"), "input", move || {
        text("gain", &format!("{:.0}%", volume() * 100.));
        if let Some(p) = a.remote.player.borrow().as_ref() {
            p.gain.gain().set_value(volume());
        }
    })?;
    for id in ["sound", "full-sound"] {
        let a = app.clone();
        event(&element(id), "click", move || {
            let r = &a.remote;
            if r.player.borrow().is_some() {
                r.mute();
            } else if let Ok(player) = Player::new() {
                r.player.replace(Some(player));
                r.send("audio on");
            } else {
                r.notify("浏览器未允许播放声音。");
            }
        })?;
    }
    for id in ["control", "full-control"] {
        let a = app.clone();
        event(&element(id), "click", move || {
            let r = &a.remote;
            if r.requested.replace(true) {
                r.release();
            } else {
                r.send("input on");
            }
        })?;
    }
    Ok(())
}
