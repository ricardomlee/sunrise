//! Browser-side signaling, playback and session lifecycle, compiled to WebAssembly.
#![cfg(target_arch = "wasm32")]

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Document, Element, HtmlInputElement, HtmlVideoElement, MediaStream, Request, RequestInit,
    Response, RtcPeerConnection as Peer, RtcPeerConnectionState as State,
    RtcRtpTransceiverDirection, RtcRtpTransceiverInit, RtcSdpType, RtcSessionDescriptionInit,
    RtcTrackEvent,
};

mod auth;
mod codec;
mod companion;
mod control_state;
mod controls;
mod display;
mod gamepad;
mod keyboard;
pub use sunrise_types::modes;
mod pad_state;
mod performance;
mod render;
mod samples;
mod stall;

const MAX_RECOVERIES: u32 = 2;

type JsResult<T> = Result<T, JsValue>;
const SESSION_OFFLINE: &str =
    "Sunrise 所在的 Windows 会话已断开。请在主机恢复原桌面，再点「重新连接」。";
fn window() -> web_sys::Window {
    web_sys::window().unwrap()
}
fn doc() -> Document {
    window().document().unwrap()
}
fn element(id: &str) -> Element {
    doc().get_element_by_id(id).unwrap()
}
fn input() -> HtmlInputElement {
    element("key").unchecked_into()
}
// Read ICE before closing the peer. No candidates, addresses or raw JS errors
// are included in diagnostics.
fn ice(peer: &Peer) -> &'static str {
    let state = js_sys::Reflect::get(peer, &"iceConnectionState".into())
        .ok()
        .and_then(|s| s.as_string());
    [
        "new",
        "checking",
        "connected",
        "completed",
        "disconnected",
        "failed",
        "closed",
    ]
    .into_iter()
    .find(|s| Some(*s) == state.as_deref())
    .unwrap_or("unknown")
}

#[derive(Clone, Copy)]
struct Reason {
    code: &'static str,
    ice: &'static str,
}

impl Reason {
    fn attach(self, request: &Request) -> JsResult<()> {
        request.headers().set("x-sunrise-reason", self.code)?;
        request.headers().set("x-sunrise-ice", self.ice)
    }
    fn label(self) -> String {
        let why = match self.code {
            "no_h264" => "浏览器未提供 H.264",
            "offer_422" => "主机拒绝了视频协商",
            "offer_503" => "主机无法绑定 UDP 端口",
            "answer" => "浏览器未接受主机应答",
            "connection_failed" => "WebRTC 连接失败",
            "connection_closed" => "WebRTC 连接已关闭",
            "connect_timeout" => "WebRTC 建连超时",
            "first_frame_timeout" => "WebRTC 已连接，等待首帧超时",
            _ => "WebRTC 画面停止更新",
        };
        format!("{why} · ICE {}", self.ice)
    }
}
fn video() -> HtmlVideoElement {
    element("video").unchecked_into()
}
fn play(v: &HtmlVideoElement) {
    if let Ok(playing) = v.play() {
        spawn_local(async move {
            let _ = JsFuture::from(playing).await;
        });
    }
}
fn text(id: &str, value: &str) {
    element(id).set_text_content(Some(value))
}
fn now() -> f64 {
    window().performance().unwrap().now()
}
fn show(id: &str, visible: bool) {
    let e = element(id);
    if visible {
        let _ = e.remove_attribute("hidden");
    } else {
        let _ = e.set_attribute("hidden", "");
    }
}

fn quality() -> web_sys::HtmlSelectElement {
    element("quality").unchecked_into()
}
fn selected_quality() -> String {
    element("quality")
        .get_attribute("data-current")
        .unwrap_or_else(|| "host".into())
}
fn game_mode() -> bool {
    matches!(
        selected_quality().as_str(),
        "game60" | "game120" | "detail60" | "detail120"
    )
}
fn recover() -> bool {
    element("recover")
        .unchecked_into::<HtmlInputElement>()
        .checked()
}

const TABS: [(&str, &str); 3] = [
    ("tab-settings", "stream-settings"),
    ("tab-info", "details"),
    ("tab-manage", "management"),
];

fn panel_tab(index: usize) {
    for (n, (tab, page)) in TABS.into_iter().enumerate() {
        let button = element(tab);
        let current = n == index;
        let _ = button.set_attribute("aria-selected", if current { "true" } else { "false" });
        let _ = button.set_attribute("tabindex", if current { "0" } else { "-1" });
        show(page, current);
    }
    if index != 2 {
        element("admin-code")
            .unchecked_into::<HtmlInputElement>()
            .set_value("");
    }
}

fn management_available() {
    let available = ["trust", "admin-access"]
        .iter()
        .any(|id| !element(id).has_attribute("hidden"));
    show("tab-manage", available);
    if !available && !element("management").has_attribute("hidden") {
        panel_tab(0);
    }
}

fn install_tabs() -> JsResult<()> {
    for (index, (id, _)) in TABS.into_iter().enumerate() {
        event(&element(id), "click", move || panel_tab(index))?;
        let key = Closure::wrap(Box::new(move |event: web_sys::KeyboardEvent| {
            let len = if element("tab-manage").has_attribute("hidden") {
                2
            } else {
                3
            };
            let next = match event.key().as_str() {
                "ArrowRight" => (index + 1) % len,
                "ArrowLeft" => (index + len - 1) % len,
                "Home" => 0,
                "End" => len - 1,
                _ => return,
            };
            event.prevent_default();
            panel_tab(next);
            let _ = element(TABS[next].0)
                .unchecked_into::<web_sys::HtmlElement>()
                .focus();
        }) as Box<dyn FnMut(web_sys::KeyboardEvent)>);
        element(id).add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref())?;
        key.forget();
    }
    Ok(())
}

fn panel(open: bool) {
    if !open {
        panel_tab(0);
        show("admin-error", false);
    }
    show("panel", open);
    if open {
        display::describe();
        render::fit_picture();
        update_apply();
    }
    for id in ["settings", "full-settings"] {
        let _ = element(id).set_attribute("aria-expanded", if open { "true" } else { "false" });
    }
}

fn update_apply() {
    let live = element("app").get_attribute("data-state").as_deref() == Some("live");
    show("pixel-choice", live);
    show(
        "apply",
        live && (selected_quality() != quality().value() || display::pending()),
    );
}

fn display(state: &str, label: &str, hint: &str) {
    let _ = element("app").set_attribute("data-state", state);
    text("status", label);
    text("hint", hint);
    show("connect", state == "idle");
    show("stop", state != "idle");
    show("full", state == "live");
    show("performance", state == "live");
    show("cover", state != "live");
    update_apply();
    show(
        "change",
        state == "idle" && element("key").has_attribute("hidden"),
    );
    if state != "live" {
        panel(false);
    }
    if state == "idle" {
        quality().set_disabled(false);
    }
}

fn post(
    url: &str,
    key: &str,
    body: &str,
    reconnect: bool,
    reason: Option<Reason>,
) -> JsResult<js_sys::Promise> {
    let options = RequestInit::new();
    options.set_method("POST");
    options.set_body(&body.into());
    if url == "/stop" || (url == "/auth" && body == r#"{"action":"logout"}"#) {
        js_sys::Reflect::set(&options, &"keepalive".into(), &JsValue::TRUE)?;
    }
    let request = Request::new_with_str_and_init(url, &options)?;
    if let Some(reason) = reason {
        reason.attach(&request)?;
    }
    request
        .headers()
        .set("Authorization", &format!("Bearer {key}"))?;
    if url == "/auth" {
        request.headers().set("Content-Type", "application/json")?;
    }
    if url == "/stop" && reconnect {
        request.headers().set("x-sunrise-reconnect", "1")?;
    }
    if url == "/offer" {
        if element("app").has_attribute("data-desktop") {
            request.headers().set("x-sunrise-limit", &display::cap())?;
            if display::following() {
                request.headers().set("x-sunrise-display", "follow")?;
            }
            if let Some(codec) = element("video-codec").get_attribute("data-request") {
                request.headers().set("x-sunrise-codec", &codec)?;
            }
            request
                .headers()
                .set("x-sunrise-preference", display::preference())?;
        }
        request
            .headers()
            .set("x-sunrise-quality", &selected_quality())?;
        if element("app").has_attribute("data-desktop") {
            request
                .headers()
                .set("x-sunrise-hz", &display::current_hz())?;
            request
                .headers()
                .set("x-sunrise-resolution", &display::current())?;
        }
    }
    Ok(window().fetch_with_request(&request))
}

// Detach the callback before dropping its Rust closure, even during a retry.
struct Link {
    reason: Option<Reason>,
    peer: Peer,
    id: String,
    _on_track: Closure<dyn FnMut(RtcTrackEvent)>,
    last_frame: f64,
    sampled: f64,
    frames: u32,
    native_frames: u32,
    companion_loss: stall::CompanionLoss,
    clock_pause: stall::ClockPause,
    next_lag_check: f64,
    stats_pending: bool,
    delivery: Option<performance::Delivery>,
    refresh_sent: bool,
    drawing: bool,
    rdp: bool,
    live: bool,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.peer.set_ontrack(None);
        self.peer.close();
    }
}
#[derive(Default)]
struct App {
    surface: RefCell<Option<render::Surface>>,
    remote: Rc<companion::Remote>,
    recoveries: Cell<u32>,
    compatibility: Cell<bool>,
    link: RefCell<Option<Link>>,
    key: RefCell<String>,
    tab: RefCell<String>,
    generation: Cell<u32>,
    pending: RefCell<Option<js_sys::Promise>>,
}

impl App {
    fn stop_session(
        &self,
        key: &str,
        id: &str,
        reconnect: bool,
        reason: Option<Reason>,
    ) -> JsResult<js_sys::Promise> {
        let stop = post("/stop", key, id, reconnect, reason)?;
        self.pending.replace(Some(stop.clone()));
        Ok(stop)
    }

    // The viewer can close while a request is in flight, before it has an id.
    // In that case a retry waits for the late reply AND the matching /stop.
    async fn open_session(
        self: &Rc<Self>,
        epoch: u32,
        key: &str,
        request: js_sys::Promise,
    ) -> JsResult<Response> {
        let app = self.clone();
        let key = key.to_owned();
        let pending = wasm_bindgen_futures::future_to_promise(async move {
            let response: Response = JsFuture::from(request).await?.dyn_into()?;
            if app.generation.get() != epoch {
                if let Some(id) = response.headers().get("x-sunrise-session")? {
                    let _ = JsFuture::from(post("/stop", &key, &id, false, None)?).await;
                }
            }
            Ok(response.into())
        });
        self.pending.replace(Some(pending.clone()));
        let result = JsFuture::from(pending).await;
        if self.generation.get() == epoch {
            self.pending.take();
        }
        result?.dyn_into()
    }

    fn close(&self, message: &str) {
        self.disconnect(message, false);
    }

    fn release_link(&self, reconnect: bool) {
        self.clear_surface();
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(link) = self.link.take() {
            if !link.id.is_empty() {
                let reason = link.reason;
                if let Ok(promise) =
                    self.stop_session(&self.key.borrow(), &link.id, reconnect, reason)
                {
                    spawn_local(async move {
                        let _ = JsFuture::from(promise).await;
                    });
                }
            }
        }
        let v = video();
        let _ = v.pause();
        v.set_src_object(None);
    }

    fn disconnect(&self, message: &str, reconnect: bool) {
        self.remote.detach(true);
        self.release_link(reconnect);
        if doc().fullscreen_element().is_some() {
            doc().exit_fullscreen();
        }
        text("metrics", "未接收视频");
        text(
            "action",
            if self.key.borrow().is_empty() {
                "连接"
            } else {
                "重新连接"
            },
        );
        text("source", "远程桌面");
        show("key", self.key.borrow().is_empty());
        display("idle", "待连接", message);
        if auth::enabled() {
            auth::idle(self);
        }
    }

    fn connect(self: &Rc<Self>) {
        if auth::enabled() && self.key.borrow().is_empty() {
            auth::login(self);
            return;
        }
        self.start_peer(false);
    }

    fn start_peer(self: &Rc<Self>, retry: bool) {
        if self.link.borrow().is_some() {
            return;
        }
        if self.key.borrow().is_empty() {
            if auth::enabled() {
                self.close("请用通行密钥登录。");
                return;
            }
            let pasted = input().value();
            let key = pasted.trim().rsplit('#').next().unwrap_or_default();
            if key.len() != 48 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
                text("hint", "请粘贴主机窗口里的完整链接，包含 # 后的连接码。");
                return;
            }
            self.key.replace(key.into());
            input().set_value("");
        }
        let Ok(peer) = Peer::new() else {
            self.close("浏览器无法启动 WebRTC，请使用新版 Chrome 或 Edge。");
            return;
        };
        if !retry {
            if selected_quality() != quality().value() {
                render::profile_changed();
            }
            let _ = element("quality").set_attribute("data-current", &quality().value());
            display::commit();
            self.compatibility.set(false);
            self.recoveries.set(0);
            text("attempts", "0");
        }
        show("key", false);
        text("action", "连接");
        if retry {
            display("starting", "正在恢复", "正在重新建立 WebRTC 连接…");
        } else {
            display("starting", "正在连接", "正在与主机协商视频格式…");
        }
        let on_track = Closure::wrap(Box::new(move |ev: RtcTrackEvent| {
            if game_mode() {
                // Optional hint. The browser still controls actual playout.
                let receiver = ev.receiver();
                let key = "jitterBufferTarget".into();
                if js_sys::Reflect::has(&receiver, &key).unwrap_or(false) {
                    let _ = js_sys::Reflect::set(&receiver, &key, &0.into());
                }
            }
            if let Ok(stream) = MediaStream::new() {
                stream.add_track(&ev.track());
                let v = video();
                v.set_muted(true);
                v.set_src_object(Some(&stream));
                play(&v);
            }
        }) as Box<dyn FnMut(RtcTrackEvent)>);
        peer.set_ontrack(Some(on_track.as_ref().unchecked_ref()));
        self.link.replace(Some(Link {
            reason: None,
            peer: peer.clone(),
            id: String::new(),
            _on_track: on_track,
            rdp: false,
            live: false,
            frames: 0,
            native_frames: 0,
            companion_loss: stall::CompanionLoss::default(),
            clock_pause: stall::ClockPause::default(),
            next_lag_check: 0.,
            stats_pending: false,
            delivery: None,
            refresh_sent: false,
            drawing: false,
            last_frame: now(),
            sampled: now(),
        }));
        let app = self.clone();
        let epoch = app.generation.get();
        let key = app.key.borrow().clone();
        spawn_local(async move {
            let previous = app.pending.borrow().clone();
            if let Some(p) = previous {
                // Bound the wait if the previous connection disappeared offline.
                let timeout = js_sys::Promise::new(&mut |resolve, _| {
                    let _ = window()
                        .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 4000);
                });
                let race = js_sys::Promise::race(&js_sys::Array::of2(&p, &timeout));
                let _ = JsFuture::from(race).await;
                if app.generation.get() != epoch {
                    return;
                }
                app.pending.take();
                if let Some(link) = app.link.borrow_mut().as_mut() {
                    link.last_frame = now();
                    link.sampled = link.last_frame;
                }
            }
            if app.generation.get() != epoch {
                return;
            }
            let result = app.negotiate(peer, epoch, &key).await;
            if app.generation.get() != epoch {
                return;
            }
            match result {
                Ok(Some(code)) => app.fail_rtc(code),
                Ok(None) => (),
                Err(e) => app.close(
                    &e.as_string()
                        .unwrap_or_else(|| "协商失败，请检查主机窗口并重试。".into()),
                ),
            }
        });
    }

    fn fail_rtc(self: &Rc<Self>, code: &'static str) {
        let reason = {
            let mut link = self.link.borrow_mut();
            let Some(link) = link.as_mut() else {
                return;
            };
            let reason = Reason {
                code,
                ice: ice(&link.peer),
            };
            link.reason = Some(reason);
            reason
        };
        let hint = match code {
            "connect_timeout" | "connection_failed" | "offer_503" => {
                "请检查主机和浏览器之间的 UDP 连通性，再重新连接。"
            }
            _ => "请检查主机后重新连接。",
        };
        self.close(&format!("{}。{hint}", reason.label()));
    }

    async fn negotiate(
        self: &Rc<Self>,
        peer: Peer,
        epoch: u32,
        key: &str,
    ) -> JsResult<Option<&'static str>> {
        let init = RtcRtpTransceiverInit::new();
        init.set_direction(RtcRtpTransceiverDirection::Recvonly);
        peer.add_transceiver_with_str_and_init("video", &init);
        if game_mode() && element("app").has_attribute("data-paired-probe") {
            self.remote.open_markers(&peer);
        }
        let offer: RtcSessionDescriptionInit =
            JsFuture::from(peer.create_offer()).await?.unchecked_into();
        let sdp = offer.get_sdp().ok_or("浏览器没有返回 SDP。")?;
        let desktop = element("app").has_attribute("data-desktop");
        let format =
            if desktop && !self.compatibility.get() && selected_quality().starts_with("detail") {
                codec::choose(&sdp).await
            } else {
                "h264"
            };
        if self.generation.get() != epoch {
            return Ok(None);
        }
        if desktop {
            element("video-codec").set_attribute("data-request", format)?;
        }
        if format == "h264" && !sdp.contains("H264/90000") {
            return Ok(Some("no_h264"));
        }
        JsFuture::from(peer.set_local_description(&offer)).await?;
        if element("app").has_attribute("data-desktop") {
            display::finish_measurement().await;
        }
        if self.generation.get() != epoch {
            return Ok(None);
        }
        // The browser initiates connectivity checks to the single ICE-lite host.
        let response = self
            .open_session(epoch, key, post("/offer", key, &sdp, false, None)?)
            .await?;
        if self.generation.get() != epoch {
            return Ok(None);
        }
        match response.status() {
            422 if format != "h264" => {
                self.retry_compatible();
                return Ok(None);
            }
            422 => return Ok(Some("offer_422")),
            503 => return Ok(Some("offer_503")),
            _ => {}
        }
        self.record_response(&response)?;
        if desktop {
            let accepted = response
                .headers()
                .get("x-sunrise-codec")?
                .unwrap_or_else(|| "h264".into());
            let fallback = self.compatibility.get()
                || (selected_quality().starts_with("detail")
                    && matches!(display::codec_choice().as_str(), "av1" | "hevc")
                    && accepted == "h264");
            text(
                "codec-used",
                match accepted.as_str() {
                    "av1" => "AV1",
                    "hevc" => "HEVC · H.265",
                    _ if fallback => "H.264 · 兼容回退",
                    _ => "H.264",
                },
            );
            show("codec-info", true);
        }
        let sdp = JsFuture::from(response.text()?)
            .await?
            .as_string()
            .ok_or("主机应答为空。")?;
        if self.generation.get() != epoch {
            return Ok(None);
        }
        let answer = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
        answer.set_sdp(&sdp);
        if JsFuture::from(peer.set_remote_description(&answer))
            .await
            .is_err()
        {
            if self.generation.get() != epoch {
                return Ok(None);
            }
            if format != "h264" {
                self.retry_compatible();
                return Ok(None);
            }
            return Ok(Some("answer"));
        }
        Ok(None)
    }

    fn record_response(&self, response: &Response) -> JsResult<()> {
        let id = response
            .headers()
            .get("x-sunrise-session")?
            .unwrap_or_default();
        match response.status() {
            200 if !id.is_empty() => {}
            401 => {
                self.key.borrow_mut().clear();
                if auth::enabled() {
                    auth::forget(self);
                    return Err("登录已失效，请重新验证通行密钥。".into());
                }
                return Err("连接码已失效。请从主机复制最新的完整链接。".into());
            }
            403 => return Err("访问地址不匹配，请使用主机显示的原始网址。".into()),
            409 => return Err("已有设备在观看。请先断开，或稍后重试。".into()),
            423 => return Err(SESSION_OFFLINE.into()),
            422 => return Err("双方没有兼容的 H.264 格式，请用新版 Chrome 或 Edge。".into()),
            501 => return Err("游戏模式需要原生 NVENC 版本，请切回桌面画质或更新主机。".into()),
            503 => return Err("主机无法绑定视频端口，请检查主机的 UDP 端口。".into()),
            _ => return Err("主机没有接受连接，请查看主机窗口。".into()),
        }
        let source = response.headers().get("x-sunrise-source")?;
        auth::remember(self, &id);
        if let Some(link) = self.link.borrow_mut().as_mut() {
            link.id = id;
            link.rdp = source.as_deref() == Some("rdp");
        }
        quality().set_disabled(source.as_deref() == Some("replay"));
        self.remote
            .allow_lock
            .set(game_mode() && matches!(source.as_deref(), Some("desktop" | "rdp")));
        let label = match source.as_deref() {
            Some("replay") => "测试视频",
            #[cfg(feature = "bench")]
            Some("bench-gpu") => "GPU 离屏测试",
            #[cfg(feature = "bench")]
            Some("bench-vdd") => "VDD 离屏测试",
            #[cfg(feature = "bench")]
            Some("bench-iddcx") => "Sunrise 虚拟屏实测",
            #[cfg(feature = "bench")]
            Some("bench-iddcx-game") => "Sunrise 游戏实测",
            Some("native-vdd") => "Sunrise 虚拟屏",
            #[cfg(feature = "bench")]
            Some("bench-window") => "WGC 窗口测试",
            Some("rdp") => "RDP 桌面",
            _ => "远程桌面",
        };
        if game_mode() && source.as_deref() != Some("replay") {
            text("source", &format!("游戏 · {label}"));
        } else {
            text("source", label);
        }
        Ok(())
    }

    // One format retry per user-initiated connection, never on authentication
    // failures. The old session must release its slot before the new offer.
    fn retry_compatible(self: &Rc<Self>) {
        self.compatibility.set(true);
        self.remote.detach(false);
        self.release_link(true);
        self.start_peer(true);
    }

    fn note_recovery(&self) {
        let n = self.recoveries.get() + 1;
        self.recoveries.set(n);
        text("attempts", &n.to_string());
    }

    // A connected ICE pair does not mean that the video element is playing.
    // Try once on the existing track. Never restart the stall clock or restore
    // input merely because play() resolved or the keyframe request was sent.
    fn refresh_rtc(&self, link: &mut Link, manual: bool) {
        self.remote.release();
        link.refresh_sent = true;
        let v = video();
        if manual {
            self.remote.notify(match render::near_black() {
                Ok(true) => "解码画面取样接近全黑。若桌面明亮，请检查主机采集和编码。",
                Ok(false) => "解码画面中有颜色。若仍黑屏，可切换「Canvas 自绘」对照。",
                Err(_) => "浏览器暂时无法读取视频帧。",
            });
        }
        if v.paused() {
            play(&v);
        }
        if game_mode() && self.remote.ready.get() && element("app").has_attribute("data-vdd") {
            self.remote.send("refresh");
            if !manual {
                self.remote
                    .notify("已请求关键帧，画面正常后可重新启用控制。");
            }
        }
    }

    fn check_clock(&self, link: &mut Link, t: f64) {
        if link.live
            && self.remote.ready.get()
            && recover()
            && self.recoveries.get() < MAX_RECOVERIES
        {
            if link.clock_pause.sample(t, js_sys::Date::now())
                && game_mode()
                && link.peer.connection_state() == State::Connected
            {
                self.remote.release();
                self.remote.send("refresh");
                link.refresh_sent = true;
            }
        } else {
            link.clock_pause = stall::ClockPause::default();
        }
    }

    fn probe_idle(self: &Rc<Self>, since: f64) {
        let Ok(request) = post("/media-idle", &self.key.borrow(), "", false, None) else {
            return;
        };
        let epoch = self.generation.get();
        let app = Rc::downgrade(self);
        spawn_local(async move {
            let Ok(result) = JsFuture::from(request).await else {
                return;
            };
            let Some(app) = app.upgrade() else { return };
            if app.generation.get() == epoch
                && !doc().hidden()
                && !app.remote.ready.get()
                && result
                    .dyn_ref::<Response>()
                    .is_some_and(|r| !r.redirected() && r.status() == 204)
                && let Some(link) = app.link.borrow_mut().as_mut()
            {
                // The next tick samples both renderers before deciding.
                link.companion_loss.confirm_idle(since);
            }
        });
    }

    fn tick(self: &Rc<Self>) {
        let mut current = self.link.borrow_mut();
        let Some(link) = current.as_mut() else {
            return;
        };
        let v = video();
        let state = link.peer.connection_state();
        let t = now();
        // A hidden <video> can stop presenting while RTP is still arriving.
        // Give it a full observation window when it becomes visible again.
        if link.live && doc().hidden() {
            link.last_frame = t;
            link.companion_loss = stall::CompanionLoss::default();
            return;
        }
        let previous_native = link.native_frames;
        if element("app").has_attribute("data-vdd") {
            self.check_clock(link, t);
        }
        let q = v.get_video_playback_quality();
        link.native_frames = q
            .total_video_frames()
            .saturating_sub(q.dropped_video_frames());
        // Closing a peer also ends its track reader. Keep the user's
        // renderer on a fresh peer when the track itself stopped.
        let peer_ended = matches!(state, State::Closed | State::Failed);
        let drawing = if peer_ended {
            None
        } else {
            self.canvas_sample(t, link.native_frames > previous_native)
        };
        if link.drawing != drawing.is_some() {
            link.drawing = drawing.is_some();
            self.remote.monitor.reset();
            // The video element was already playing behind the canvas. Its
            // lifetime frame count is not evidence the stalled track resumed.
            link.frames = if link.drawing { 0 } else { previous_native };
            link.sampled = t;
        }
        let (frames, width, height, transport) = if let Some(sample) = drawing {
            sample
        } else {
            (
                link.native_frames,
                v.video_width(),
                v.video_height(),
                "WebRTC",
            )
        };
        if frames < link.frames {
            link.frames = frames;
            link.sampled = t;
        }
        let advanced = frames > link.frames && width > 0 && height > 0;
        if advanced {
            link.last_frame = t;
            link.refresh_sent = false;
            let rate = if t > link.sampled {
                let measured = (frames - link.frames) as f64 * 1000.0 / (t - link.sampled).max(1.);
                format!("{measured:.0} fps")
            } else {
                "切换中".into()
            };
            text(
                "metrics",
                &format!("{width} × {height}   ·   {rate}   ·   {transport}"),
            );
            link.frames = frames;
            link.sampled = t;
            if !link.live {
                link.live = true;
                display::remember();
                display("live", "已连接", "");
                self.select_surface();
                if link.rdp {
                    self.remote
                        .notify("请保持 RDP 窗口可见，最小化可能导致黑屏。");
                }
            }
        } else if !link.live && state == State::Connected {
            text("hint", "已连到主机，正在等待第一帧画面…");
        } else if link.live && t - link.last_frame > 2500. {
            text("metrics", "画面暂停更新");
        }
        let gap = t - link.last_frame;
        if link.live && !link.id.is_empty() {
            self.pulse(&link.id, t);
            if self.remote.monitor.active() {
                text("perf-connection", &format!("ICE {}", ice(&link.peer)));
            }
            self.remote.measure(link, frames, t);
            self.sample_receiver(link);
            show(
                "refresh-frame",
                game_mode() && self.remote.ready.get() && element("app").has_attribute("data-vdd"),
            );
            if state == State::Connected
                && (1500.0..4500.0).contains(&gap)
                && !link.refresh_sent
                && recover()
            {
                self.refresh_rtc(link, false);
            }
        }
        if gap > 2500. && link.live {
            self.remote.release();
        }
        if !link.id.is_empty() {
            // A still VDD emits a picture every 250 ms. On each
            // failure, distinguish a lost companion from a healthy producer
            // whose media path is blocked. A recent pair of byte counts
            // after playback stalled is required for the latter.
            let retry_vdd = link.live
                && element("app").has_attribute("data-vdd")
                && recover()
                && self.recoveries.get() < MAX_RECOVERIES;
            let companion_ready = self.remote.ready.get();
            if retry_vdd {
                link.companion_loss.observe(
                    t,
                    companion_ready,
                    advanced || link.native_frames != previous_native,
                );
            }
            let limit = if retry_vdd && !companion_ready {
                if let Some(since) = link.companion_loss.probe(t) {
                    self.probe_idle(since);
                }
                link.companion_loss.missing_limit_ms(t)
            } else if retry_vdd
                && link.native_frames <= previous_native
                && self.remote.media_advanced_since(link.last_frame, t)
            {
                1250.
            } else if link.live {
                4500.
            } else if state == State::Connected {
                7500.
            } else {
                3000.
            };
            // Sample both sinks before acting on a late timer.
            // The page itself may just have resumed. Let one fresh IDR
            // arrive without erasing the observed last-frame timestamp.
            let resuming = retry_vdd && companion_ready && link.clock_pause.resuming(t);
            // A blocked receive queue can still paint one old picture
            // every 200 ms. Require both sustained RTP lag and independent
            // evidence of host progress. Use the same bounded retry budget.
            let behind = retry_vdd
                && link.drawing
                && self
                    .canvas_lag_since(t)
                    .is_some_and(|since| self.remote.media_advanced_since(since, t));
            if !link.live
                && !link.id.is_empty()
                && !self.compatibility.get()
                && element("app").has_attribute("data-desktop")
                && matches!(
                    element("video-codec")
                        .get_attribute("data-request")
                        .as_deref(),
                    Some("av1" | "hevc")
                )
                && ((state == State::Connected && gap > 3200.) || peer_ended)
            {
                drop(current);
                self.retry_compatible();
                return;
            }
            if peer_ended || ((gap > limit || behind) && !resuming) {
                let code = match state {
                    State::Closed => "connection_closed",
                    State::Failed => "connection_failed",
                    _ if link.live => "stalled",
                    State::Connected => "first_frame_timeout",
                    _ => "connect_timeout",
                };
                // Rebuild only a previously playing stream. Release the old
                // lease and all input before starting a fresh, view-only peer.
                // A failed first connection must not loop on an unusable UDP path.
                if link.live && !recover() {
                    drop(current);
                    self.close("视频已中断。自动恢复已关闭，请手动重连。");
                    return;
                }
                if recover()
                    && (link.live || self.recoveries.get() > 0)
                    && self.recoveries.get() < MAX_RECOVERIES
                {
                    link.reason = Some(Reason {
                        code,
                        ice: ice(&link.peer),
                    });
                    drop(current);
                    self.note_recovery();
                    self.remote.detach(false);
                    self.release_link(true);
                    self.start_peer(true);
                } else {
                    drop(current);
                    self.fail_rtc(code);
                }
                return;
            }
        }
        if gap > 16000. {
            let message = "与主机协商视频超时，请检查网络后重新连接。";
            drop(current);
            self.close(message);
        }
    }
}

fn event(target: &web_sys::EventTarget, name: &str, f: impl FnMut() + 'static) -> JsResult<()> {
    let callback = Closure::wrap(Box::new(f) as Box<dyn FnMut()>);
    target.add_event_listener_with_callback(name, callback.as_ref().unchecked_ref())?;
    callback.forget();
    Ok(())
}

#[wasm_bindgen(start)]
pub fn start() -> JsResult<()> {
    let app = Rc::new(App::default());
    install_tabs()?;
    auth::install(&app)?;
    companion::install(&app)?;
    controls::install(&app)?;
    gamepad::install(&app)?;
    performance::install(&app)?;
    render::install(&app)?;
    event(&element("quality"), "change", update_apply)?;
    for id in ["settings", "full-settings"] {
        let a = app.clone();
        event(&element(id), "click", move || {
            // Some touch browsers skip focusin on a button.
            a.remote.settings(element("panel").has_attribute("hidden"))
        })?;
    }
    let a = app.clone();
    event(&element("dismiss"), "click", move || {
        a.remote.settings(false)
    })?;
    let a = app.clone();
    event(&element("refresh-frame"), "click", move || {
        if let Some(link) = a.link.borrow_mut().as_mut().filter(|l| l.live) {
            panel(false);
            a.refresh_rtc(link, true);
        }
    })?;
    event(&element("exit-full"), "click", || doc().exit_fullscreen())?;
    let a = app.clone();
    event(&element("change"), "click", move || {
        if auth::enabled() {
            auth::logout(&a);
            return;
        }
        a.key.borrow_mut().clear();
        a.close("粘贴新的完整链接或连接码。");
        let _ = input().focus();
    })?;
    let a = app.clone();
    event(&element("apply"), "click", move || {
        a.disconnect("正在应用画质设置…", true);
        a.connect();
    })?;
    let a = app.clone();
    event(&window(), "hashchange", move || {
        let _ = open_link(&a);
    })?;
    let a = app.clone();
    let keydown = Closure::wrap(Box::new(move |key: web_sys::KeyboardEvent| {
        if key.key() == "Enter" {
            a.connect();
        }
    }) as Box<dyn FnMut(web_sys::KeyboardEvent)>);
    element("key").add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())?;
    keydown.forget();
    let a = app.clone();
    event(&element("connect"), "click", move || a.connect())?;
    let a = app.clone();
    event(&element("stop"), "click", move || {
        auth::remember(&a, "");
        a.close("已断开。需要时可再次连接。")
    })?;
    let a = app.clone();
    event(&doc(), "visibilitychange", move || {
        a.clear_canvas_lag();
        if let Some(link) = a.link.borrow_mut().as_mut() {
            link.clock_pause = stall::ClockPause::default();
        }
        if doc().hidden() {
            a.remote.pause();
            a.remote.monitor.reset();
        } else {
            a.remote.returned();
            if let Some(link) = a.link.borrow_mut().as_mut() {
                if link.live {
                    link.last_frame = now();
                }
            }
        }
    })?;
    let a = app.clone();
    event(&window(), "pagehide", move || {
        if auth::enabled() && !a.tab.borrow().is_empty() {
            a.remote.leave_page();
        }
        a.close("已断开。需要时可再次连接。")
    })?;
    event(&element("full"), "click", || {
        panel(false);
        if doc().fullscreen_element().is_none() {
            let _ = element("stage").request_fullscreen();
        } else {
            doc().exit_fullscreen();
        }
    })?;
    let a = app.clone();
    let timer = Closure::wrap(Box::new(move || a.tick()) as Box<dyn FnMut()>);
    // Passive VDD markers vary their own phase, independently of the
    // heartbeat, the recovery watchdog and real control events.
    let vdd = element("app").has_attribute("data-vdd");
    window().set_interval_with_callback_and_timeout_and_arguments_0(
        timer.as_ref().unchecked_ref(),
        750,
    )?;
    timer.forget();
    // Sample rapidly only while connecting or checking a potential stall.
    // A healthy live viewer keeps the original telemetry cadence. A frozen
    // video alone must not cause an early reconnect on a working link.
    if vdd {
        let a = app.clone();
        let watchdog = Closure::wrap(Box::new(move || {
            let mut current = a.link.borrow_mut();
            let Some(link) = current.as_mut() else { return };
            if link.id.is_empty() || doc().hidden() {
                return;
            }
            let t = now();
            let ready = a.remote.ready.get();
            let retry = recover() && a.recoveries.get() < MAX_RECOVERIES;
            a.check_clock(link, t);
            // Only accelerate companion samples during a sustained trickle.
            // A tick may send a ping, so never poll at the watchdog rate.
            let lag_check = retry
                && ready
                && link.drawing
                && t >= link.next_lag_check
                && a.canvas_lag_since(t).is_some();
            if lag_check {
                link.next_lag_check = t + 150.;
            }
            let check =
                !link.live || lag_check || ((!ready || t - link.last_frame > 900.) && retry);
            drop(current);
            if check {
                a.tick();
            }
        }) as Box<dyn FnMut()>);
        window().set_interval_with_callback_and_timeout_and_arguments_0(
            watchdog.as_ref().unchecked_ref(),
            25,
        )?;
        watchdog.forget();
    }
    let saved = window().history()?.state().unwrap_or_default();
    open_link(&app)?;
    if auth::enabled() {
        auth::restore(&app, saved);
    }
    Ok(())
}

fn open_link(app: &Rc<App>) -> JsResult<()> {
    let hash = window().location().hash()?;
    if !auth::enabled() || !hash.is_empty() {
        let history = window().history()?;
        let state = if auth::enabled() {
            history.state()?
        } else {
            JsValue::NULL
        };
        history.replace_state_with_url(&state, "", Some("/"))?;
    }
    if app.link.borrow().is_some() {
        return Ok(());
    }
    show("connect", true);
    if auth::enabled() {
        if app.key.borrow().is_empty() {
            app.close("使用此设备的通行密钥登录 Sunrise。");
        }
        return Ok(());
    }
    if hash.len() > 1 {
        app.key.borrow_mut().clear();
        show("key", true);
        input().set_value(&hash);
        app.connect();
    } else {
        app.close("粘贴主机窗口里的完整链接，即可查看桌面。");
    }
    Ok(())
}
