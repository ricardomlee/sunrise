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
        if !matches!(packet.length(), 1920 | 3840) {
            return Err("音频帧格式无效".into());
        }
        let frames = packet.length() / 4;
        let time = self.ctx.current_time();
        if self.next - time > 0.14 {
            return Ok(());
        } // bounded lookahead under jitter
        if self.next < time + 0.004 {
            self.next = time + if frames == 480 { 0.030 } else { 0.045 };
        }
        let raw = packet.to_vec();
        let buffer = self.ctx.create_buffer(2, frames, 48_000.)?;
        let mut samples = [0f32; 960];
        let samples = &mut samples[..frames as usize];
        for channel in 0..2 {
            for (i, s) in samples.iter_mut().enumerate() {
                let j = i * 4 + channel * 2;
                *s = i16::from_le_bytes([raw[j], raw[j + 1]]) as f32 / 32768.;
            }
            buffer.copy_to_channel(samples, channel as i32)?;
        }
        let source = self.ctx.create_buffer_source()?;
        source.set_buffer(Some(&buffer));
        source.connect_with_audio_node(&self.gain)?;
        source.start_with_when(self.next)?;
        self.next += f64::from(frames) / 48_000.;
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Pause {
    #[default]
    None,
    Settings,
    Away,
}

#[derive(Default)]
pub(super) struct Remote {
    pub(super) monitor: Rc<performance::Monitor>,
    pub(super) markers: RefCell<Option<performance::Markers>>,
    pub(super) rtt: Cell<Option<f64>>,
    wire: RefCell<Option<Wire>>,
    player: RefCell<Option<Player>>,
    pub(super) controlling: Cell<bool>,
    pub(super) kart: Cell<bool>,
    pub(super) desktop: Cell<bool>,
    pub(super) keyboard: keyboard::Keyboard,
    pub(super) pad: gamepad::Pad,
    game_audio: Cell<bool>,
    pub(super) driving: RefCell<Vec<(String, &'static str)>>,
    pub(super) allow_lock: Cell<bool>,
    pub(super) locked: Cell<bool>,
    requested: Cell<bool>,
    paused: Cell<Pause>,
    resuming: Cell<bool>,
    admin_available: Cell<bool>,
    admin_password: Cell<bool>,
    trusted_input: Cell<bool>,
    admin_requested: Cell<bool>,
    retry_admin_at: Cell<f64>,
    pub(super) ready: Cell<bool>,
    next_try: Cell<f64>,
    last_response: Cell<f64>,
    bytes: Cell<Option<(f64, u64)>>,
    // Local receipt times bounding an observed increase of the host's
    // encoded byte counter. Never carry evidence across companion sessions.
    media_progress: Cell<Option<(f64, f64)>>,
    notice_until: Cell<f64>,
    return_until: Cell<f64>,
}
fn volume() -> f32 {
    element("volume")
        .unchecked_into::<HtmlInputElement>()
        .value_as_number() as f32
        / 100.
}
pub(super) fn toggle(id: &str, on: bool, label: &str) {
    for target in [id, &format!("full-{id}")] {
        let _ = element(target).set_attribute("aria-pressed", if on { "true" } else { "false" });
        text(target, label);
    }
}
fn stage() -> HtmlElement {
    element("stage").unchecked_into()
}

impl Remote {
    pub(super) fn media_advanced_since(&self, since: f64, t: f64) -> bool {
        self.ready.get()
            && self
                .media_progress
                .get()
                .is_some_and(|(prev, latest)| prev >= since && latest > prev && t - latest < 900.)
    }

    pub(super) fn notify(&self, s: &str) {
        text("notice", s);
        show("notice", true);
        self.notice_until.set(now() + 3500.);
    }
    fn grant_denied(&self, reason: &str) {
        // Ignore late replies after a cancellation or a change of mode.
        if !self.admin_requested.get() || self.controlling.get() {
            return;
        }
        self.release();
        if !self.ready.get() || !self.admin_available.get() || doc().hidden() {
            return;
        }
        panel(true);
        panel_tab(2);
        text("admin-error", reason);
        show("admin-error", true);
        let _ = element("admin-code")
            .unchecked_into::<HtmlInputElement>()
            .focus();
    }
    fn input_memory(&self, available: bool, trusted: bool) {
        self.trusted_input.set(trusted);
        show("remembered-row", trusted);
        show("admin-entry", !trusted);
        show("admin-label", !trusted);
        show("remember-row", available && !trusted);
        element("admin-remember")
            .unchecked_into::<HtmlInputElement>()
            .set_checked(false);
        element("admin-code")
            .unchecked_into::<HtmlInputElement>()
            .set_value("");
        if available {
            text(
                "admin-note",
                if trusted {
                    "用这把通行密钥登录后，点「启用管理员控制」即可。取消授权会立即释放控制。UAC 仍需在主机确认。"
                } else {
                    "仅在个人设备上勾选。主机会在管理员目录保存授权摘要，下次用同一把通行密钥登录无需再输口令。UAC 仍需在主机确认。"
                },
            );
        }
        if !self.requested.get() && !self.controlling.get() {
            toggle(
                "control",
                false,
                if trusted {
                    "启用管理员控制"
                } else {
                    "启用控制"
                },
            );
        }
    }
    fn update_admin_button(&self) {
        let left = ((self.retry_admin_at.get() - now()) / 1000.).ceil() as u32;
        let button = element("admin-enable");
        if left > 0 {
            let _ = button.set_attribute("disabled", "");
            text("admin-enable", &format!("{left} 秒"));
        } else {
            if self.retry_admin_at.replace(0.) > 0. {
                show("admin-error", false);
            }
            let _ = button.remove_attribute("disabled");
            text("admin-enable", "启用");
        }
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
    // Feedback is expendable. Never queue it behind user input or close
    // the control connection just because a sample could not be sent.
    pub(super) fn send_delivery(&self, sample: &str) {
        if let Some(wire) = self.wire.borrow().as_ref()
            && wire.ws.ready_state() == WebSocket::OPEN
            && wire.ws.buffered_amount() == 0
        {
            let _ = wire.ws.send_with_str(sample);
        }
    }
    fn clear_return(&self) {
        if self.return_until.replace(0.) > 0. {
            show("return-app", false);
        }
    }
    fn stop_devices(&self) {
        self.controlling.set(false);
        self.keyboard.stop();
        self.locked.set(false);
        show("lock", false);
        if doc().pointer_lock_element() == Some(element("stage")) {
            doc().exit_pointer_lock();
        }
        if self.kart.get() {
            self.clear_driving();
        }
        self.pad.stop();
        element("stage").set_class_name("");
    }
    pub(super) fn release(&self) {
        self.clear_return();
        self.admin_requested.set(false);
        self.paused.set(Pause::None);
        self.resuming.set(false);
        show("resume-control", false);
        if self.requested.replace(false) || self.controlling.get() {
            show("notice", false);
            self.send("input off");
        }
        self.stop_devices();
        toggle(
            "control",
            false,
            if self.kart.get() {
                "启用驾驶"
            } else if self.trusted_input.get() {
                "启用管理员控制"
            } else {
                "启用控制"
            },
        );
    }

    // The worker, not the page, holds the short-lived right to resume.
    // Never retain an administrator code or replay any pre-pause input.
    fn suspend(&self, reason: Pause) {
        if !self.desktop.get() {
            self.release();
            return;
        }
        if self.controlling.get() {
            self.stop_devices();
            show("notice", false);
            self.send("input pause");
            self.paused.set(reason);
        } else if self.paused.get() != Pause::None {
            // Blur during settings must require a deliberate return to the picture.
            if reason == Pause::Away {
                self.paused.set(reason);
            }
        } else if self.resuming.get() {
            // No devices are active locally. Keep the new pause intent until
            // the outstanding resume is acknowledged, even on a slow link.
            self.paused.set(reason);
        } else {
            if self.requested.get() {
                self.release();
            }
            return;
        }
        element("stage").set_class_name("paused");
        show("resume-control", self.paused.get() == Pause::Away);
    }
    pub(super) fn pause(&self) {
        self.suspend(Pause::Away);
    }
    pub(super) fn settings(&self, open: bool) {
        if open {
            self.suspend(Pause::Settings);
            panel(true);
        } else {
            panel(false);
            if self.paused.get() == Pause::Settings {
                self.resume();
            }
        }
    }
    pub(super) fn fullscreen_changed(&self) {
        if self.controlling.get() {
            self.suspend(Pause::Settings);
        }
        self.settings(false);
    }
    pub(super) fn returned(&self) {
        if self.paused.get() != Pause::None && self.ready.get() {
            // Hidden tabs may not run the heartbeat timer. Probe the same socket.
            self.last_response.set(now());
            self.send(&format!("ping {}", (now() * 1000.).round() as u64));
        }
    }
    pub(super) fn resume(&self) {
        if self.paused.get() == Pause::None || !self.ready.get() {
            return;
        }
        if doc().hidden() || !doc().has_focus().unwrap_or(false) {
            self.pause();
            return;
        }
        self.paused.set(Pause::None);
        panel(false);
        show("resume-control", false);
        element("stage").set_class_name("");
        if !self.resuming.replace(true) {
            self.send("input resume");
        }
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
        self.kart.set(false);
        self.desktop.set(false);
        self.admin_available.set(false);
        self.admin_password.set(false);
        self.input_memory(false, false);
        show("admin-access", false);
        management_available();
        show("admin-error", false);
        show("full-settings", false);
        element("admin-code")
            .unchecked_into::<HtmlInputElement>()
            .set_value("");
        self.pad.enabled.set(false);
        self.game_audio.set(false);
        self.bytes.set(None);
        self.rtt.set(None);
        self.media_progress.set(None);
        text("rtt", "—");
        text("rate", "—");
        show("budget-row", false);
        for row in ["adjust-row", "delivery-row", "buffer-row"] {
            show(row, false);
        }
        show("control", false);
        show("full-control", false);
        show("sound", false);
        show("full-sound", false);
        show("readonly", true);
        show("level", false);
        text(
            "access",
            if element("app").has_attribute("data-desktop") {
                "主机需分别允许声音和控制。更改视频模式或分辨率需重连。"
            } else {
                "主机需分别允许声音和控制。画质在连接时生效。"
            },
        );
    }
    pub(super) fn detach(&self, stop: bool) {
        self.markers.take();
        self.unavailable();
        if stop {
            self.mute();
        }
        self.wire.take();
        self.next_try.set(0.);
        show("notice", false);
    }
    pub(super) fn leave_page(&self) {
        // Closing the wire releases all actual devices on the host. Do not
        // send an explicit "input off" for a possible same-tab reload.
        self.wire.take();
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
            ["meter" | "probe" | "probe-ack", ..] => self.monitor.received(&parts),
            ["clock", serial] if self.ready.get() && serial.parse::<u32>().is_ok() => {
                // Answer from the page event loop. The host needs no wall
                // clock readings or client timestamps, just a fresh echo.
                self.send(&s);
            }
            ["ready", input, audio] => {
                self.ready.set(true);
                if element("app").has_attribute("data-desktop") {
                    self.send(&format!("limit {}", display::cap()));
                    self.send(&format!("preference {}", display::preference()));
                }
                self.last_response.set(now());
                let kart = *input == "kart";
                self.kart.set(kart);
                let game = matches!(*input, "xbox" | "game");
                let password = matches!(*input, "desktop-password" | "desktop-password-xbox");
                self.input_memory(false, false);
                if password {
                    text(
                        "admin-note",
                        "可操作任务管理器等管理员窗口。切走或刷新后，60 秒内点画面继续。UAC 提示需在主机确认。",
                    );
                }
                let admin = password || matches!(*input, "desktop-admin" | "desktop-admin-xbox");
                self.admin_available.set(admin);
                self.admin_password.set(password);
                let field = element("admin-code").unchecked_into::<HtmlInputElement>();
                field.set_value("");
                field.set_max_length(if password { 96 } else { 32 });
                let label = if password {
                    "Sunrise 管理员口令"
                } else {
                    "32 位管理员控制码"
                };
                field.set_placeholder(label);
                let _ = field.set_attribute("aria-label", label);
                text(
                    "admin-label",
                    if password {
                        "管理员控制 · 使用本机设置的 Sunrise 口令"
                    } else {
                        "管理员窗口"
                    },
                );
                show("admin-access", admin);
                management_available();
                self.update_admin_button();
                let desktop = admin || matches!(*input, "desktop" | "desktop-xbox");
                show("full-settings", desktop);
                self.desktop.set(desktop);
                self.pad.enabled.set(matches!(
                    *input,
                    "xbox" | "desktop-xbox" | "desktop-admin-xbox" | "desktop-password-xbox"
                ));
                let input = *input == "1" || kart || game || desktop;
                if desktop {
                    self.allow_lock.set(game_mode());
                    text("source", "Sunrise 桌面");
                }
                toggle("control", false, if kart { "启用驾驶" } else { "启用控制" });
                if kart || game {
                    self.allow_lock.set(false);
                    text("source", if kart { "SuperTuxKart" } else { "游戏串流" });
                }
                self.game_audio.set(*audio == "game");
                let audio = *audio == "1" || self.game_audio.get();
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
                let controls = if kart {
                    "仅限赛车 · 方向键或 WASD 驾驶，V 漂移，N 氮气，空格使用道具，退格救援。"
                } else if desktop && self.pad.enabled.get() {
                    "启用控制后，点「输入」查看手柄状态或发送快捷键。按手柄任意键接入，或选「切到触屏」。"
                } else if desktop {
                    "启用控制后可用键鼠和触屏。Esc 暂停，Shift + Esc 退出。"
                } else if self.pad.enabled.get() {
                    "启用控制后可用键鼠。外接手柄按任意键识别，触屏手柄可切换到外接。Esc 释放控制。"
                } else if game {
                    "启用控制后，键鼠仅发送到游戏窗口。Esc 释放控制。"
                } else if input {
                    "启用控制后可以点按、拖动或使用键鼠。Esc 释放控制。"
                } else {
                    "仅查看。主机未开启键鼠控制。"
                };
                let speakers = if self.game_audio.get() {
                    "仅播放游戏及其子进程的声音。"
                } else if audio {
                    "可播放主机系统声音。"
                } else {
                    "主机未开启声音。"
                };
                text("access", &format!("{controls}{speakers}"));
            }
            ["display", size, hz] if element("app").has_attribute("data-desktop") => {
                if display::actual(size, hz) {
                    self.notify(
                        "虚拟屏未能切换，已沿用主机当前模式。可在「信息」查看实际分辨率和刷新率。",
                    );
                }
            }
            ["capture", "wgc"] if element("app").has_attribute("data-desktop") => {
                text("source", "Sunrise 桌面 · WGC");
                self.notify("直出暂时没有画面，已改用同一虚拟屏的 Windows 采集。");
            }
            ["adapt", max, phase] if element("app").has_attribute("data-desktop") => {
                display::status(max, phase)
            }
            ["budget", bps]
                if self.desktop.get() || element("app").has_attribute("data-desktop") =>
            {
                if let Ok(bps) = bps.parse::<u32>() {
                    text("budget", &format!("{:.1} Mbps", bps as f64 / 1e6));
                    show("budget-row", true);
                }
            }
            ["stats", stamp, bytes] => {
                let (Ok(stamp), Ok(bytes)) = (stamp.parse::<u64>(), bytes.parse::<u64>()) else {
                    return;
                };
                let t = now();
                self.last_response.set(t);
                let elapsed = (t - stamp as f64 / 1000.).max(0.);
                self.rtt.set(Some(elapsed));
                let value = format!("{elapsed:.1} ms");
                text("rtt", &value);
                if self.monitor.active() {
                    text("perf-rtt", &value);
                }
                if let Some((prev, total)) = self.bytes.replace(Some((t, bytes))) {
                    if bytes > total {
                        self.media_progress.set(Some((prev, t)));
                    } else if bytes < total {
                        self.media_progress.set(None);
                    }
                    if t - prev > 100. {
                        let mbps = bytes.saturating_sub(total) as f64 * 0.008 / (t - prev);
                        text("rate", &format!("{mbps:.2} Mbps"));
                    }
                }
            }
            ["input", "paused", mode @ ("on" | "admin")]
                if auth::enabled()
                    && self.desktop.get()
                    && !self.requested.get()
                    && (*mode == "on" || self.admin_password.get()) =>
            {
                let admin = *mode == "admin";
                self.admin_requested.set(admin);
                self.requested.set(true);
                self.paused.set(Pause::Away);
                element("stage").set_class_name("paused");
                toggle(
                    "control",
                    true,
                    if admin {
                        "释放管理员控制"
                    } else {
                        "释放控制"
                    },
                );
                text(
                    "resume-control",
                    if admin {
                        "点画面继续管理员控制"
                    } else {
                        "点画面继续控制"
                    },
                );
                show("resume-control", true);
            }
            ["input", mode @ ("on" | "admin")]
                if self.resuming.get()
                    && self.paused.get() != Pause::None
                    && (*mode == "admin") == self.admin_requested.get() =>
            {
                // Settings reopened or focus was lost during this round trip.
                // Do not focus the stage or start polling a gamepad, even briefly.
                self.resuming.set(false);
                self.send("input pause");
            }
            ["input", mode @ ("on" | "admin")]
                if self.requested.get()
                    && self.paused.get() == Pause::None
                    && !doc().hidden()
                    && (*mode == "admin") == self.admin_requested.get() =>
            {
                self.controlling.set(true);
                let kart = self.kart.get();
                let admin = *mode == "admin";
                text(
                    "resume-control",
                    if admin {
                        "点画面继续管理员控制"
                    } else {
                        "已暂停 · 点画面继续控制"
                    },
                );
                toggle(
                    "control",
                    true,
                    if admin {
                        "释放管理员控制"
                    } else if kart {
                        "退出驾驶"
                    } else {
                        "释放控制"
                    },
                );
                element("stage").set_class_name("controlling");
                show("kart-pad", kart);
                show("keys", self.desktop.get());
                if self.pad.enabled.get() {
                    self.pad.start(self.desktop.get());
                }
                show("lock", self.allow_lock.get() && controls::can_lock());
                let _ = stage().focus();
                if self.resuming.replace(false) {
                    return;
                }
                self.notify(if admin {
                    "已启用管理员控制 · Esc 暂停 · Shift + Esc 退出"
                } else if kart {
                    "方向键或 WASD 驾驶 · Esc 退出驾驶"
                } else if self.desktop.get() && self.pad.enabled.get() {
                    "已启用控制 · 在「输入」查看手柄或发送快捷键 · Esc 暂停"
                } else if self.desktop.get() {
                    "已启用控制 · Esc 暂停 · Shift + Esc 退出"
                } else if self.pad.enabled.get() {
                    "已启用控制 · 按手柄任意键接入 · Esc 释放控制"
                } else {
                    "已启用控制 · 按 Esc 释放"
                });
            }
            ["input", "on" | "admin"] => {
                self.release();
                self.send("input off");
            }
            [
                "input",
                "memory",
                status @ ("ready" | "trusted" | "forgotten" | "failed"),
            ] if self.admin_password.get() && self.ready.get() => {
                if *status == "failed" {
                    text("admin-error", "未能取消授权，请检查输入进程并重试。");
                    show("admin-error", true);
                } else {
                    self.input_memory(true, *status == "trusted");
                    if *status == "forgotten" {
                        text("admin-error", "已取消本浏览器的管理员授权。");
                        show("admin-error", true);
                    }
                }
            }
            ["input", "untrusted"] if self.admin_requested.get() => {
                self.input_memory(true, false);
                self.grant_denied("授权已失效。请重新输入本机口令。");
            }
            ["input", "mismatch"] => self.grant_denied(if self.admin_password.get() {
                "Sunrise 管理员口令不匹配。请检查输入法和大小写，或在主机上重新设置口令。"
            } else {
                "管理员控制码不匹配，请使用本次启动生成的控制码。"
            }),
            ["input", "retry", seconds] => {
                if let Ok(s @ 1..=30) = seconds.parse::<u32>() {
                    self.retry_admin_at.set(now() + f64::from(s) * 1000.);
                    self.update_admin_button();
                    self.grant_denied("尝试过于频繁，请在倒计时结束后重试。");
                }
            }
            ["input", "tray"] if self.desktop.get() && self.controlling.get() => {
                self.notify("这个通知图标的菜单可能锁住鼠标，已拦截右键。控制仍可用。");
            }
            ["input", "protected", "menu"] if self.desktop.get() => {
                let help =
                    "主机上的受保护菜单占用了鼠标。请在主机键盘按 Esc 收起菜单，再启用控制。";
                if self.admin_requested.get() && !self.controlling.get() && !self.resuming.get() {
                    self.grant_denied(help);
                } else if self.requested.get() || self.controlling.get() {
                    self.release();
                    self.notify(help);
                    self.notice_until.set(now() + 10_000.);
                }
            }
            ["input", "protected"] => self
                .grant_denied("当前窗口受保护或刚刚切换。请在主机处理系统提示，窗口稳定后再试。"),
            ["input", "device"] => {
                self.grant_denied("无法连接桌面或输入设备。请检查主机虚拟屏和输入服务。")
            }
            ["input", "busy"] => self.grant_denied("上一次管理员控制还没有释放，请稍后重试。"),
            ["input", "refused" | "unavailable"] => {
                self.grant_denied("未授权管理员控制。请检查主机输入服务，稍后重试。")
            }
            ["input", "expired"] => {
                self.release();
                self.notify("暂停已结束，请重新启用控制。");
            }
            ["input", "elevated", "menu"] => {
                self.release();
                self.notify(if self.admin_available.get() {
                    "管理员窗口的菜单占着前台。请在「设置 → 管理」启用管理员控制。"
                } else {
                    "管理员窗口的菜单占着前台。请在主机收起菜单，切回普通窗口后再启用控制。"
                });
            }
            ["input", "elevated", "return"] if self.desktop.get() && self.controlling.get() => {
                self.release();
                self.notify(if self.admin_available.get() {
                    "前台窗口有管理员权限。可切回上一窗口，或在「设置 → 管理」启用管理员控制。"
                } else {
                    "前台窗口有管理员权限，已暂停控制。"
                });
                self.return_until.set(now() + 14_000.);
                show("return-app", true);
            }
            ["input", "elevated"] | ["input", "elevated", "return"] => {
                self.release();
                self.notify(if self.admin_available.get() {
                    "主机前台窗口有管理员权限。请在「设置 → 管理」启用管理员控制。"
                } else {
                    "主机前台窗口有管理员权限。请在主机切回普通窗口，再点「启用控制」。"
                });
            }
            ["return", status] if self.desktop.get() && !self.requested.get() => {
                self.notify(if *status == "ok" {
                    "已切回普通窗口。确认画面后，再点「启用控制」。"
                } else {
                    "未能切回上一窗口。请在主机切回普通窗口，再点「启用控制」。"
                });
            }
            ["input", "error"] => {
                self.release();
                self.notify("主机无法接收输入，已恢复仅查看。");
            }
            ["audio", "on"] if self.player.borrow().is_some() => {
                toggle("sound", true, "静音");
            }
            ["audio", "error"] => {
                self.mute();
                self.notify(if self.game_audio.get() {
                    "游戏声音暂不可用，已静音。"
                } else {
                    "主机音频不可用，请检查默认播放设备是否为 48 kHz 双声道。"
                });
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
        if r.retry_admin_at.get() > 0. {
            r.update_admin_button();
        }
        if t > r.notice_until.get() {
            show("notice", false);
        }
        if t >= r.return_until.get() {
            r.clear_return();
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
            // Use dispatch time, not tick start before frame and DOM work.
            r.send(&format!("ping {}", (now() * 1000.).round() as u64));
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
            if r.controlling.get() {
                let _ = stage().focus();
            }
        })?;
    }
    let a = app.clone();
    event(&element("return-app"), "click", move || {
        let r = &a.remote;
        let fresh = now() < r.return_until.get();
        r.clear_return();
        if fresh && r.ready.get() && r.desktop.get() && !r.requested.get() && !doc().hidden() {
            r.send("input return");
        }
    })?;
    let enter = Closure::wrap(Box::new(move |key: web_sys::KeyboardEvent| {
        if key.key() == "Enter" && !key.is_composing() && !key.repeat() {
            key.prevent_default();
            element("admin-enable")
                .unchecked_into::<HtmlElement>()
                .click();
        }
    }) as Box<dyn FnMut(web_sys::KeyboardEvent)>);
    element("admin-code")
        .add_event_listener_with_callback("keydown", enter.as_ref().unchecked_ref())?;
    enter.forget();
    let a = app.clone();
    event(&element("admin-forget"), "click", move || {
        let r = &a.remote;
        if r.ready.get() && r.trusted_input.get() && !doc().hidden() {
            r.release();
            r.send("input forget");
        }
    })?;
    let a = app.clone();
    event(&element("admin-enable"), "click", move || {
        let r = &a.remote;
        let field = element("admin-code").unchecked_into::<HtmlInputElement>();
        let code = field.value();
        field.set_value("");
        show("admin-error", false);
        if !r.ready.get() || !r.admin_available.get() || doc().hidden() {
            return;
        }
        if r.admin_password.get() {
            if code.trim().chars().count() < 6
                || code.len() > 96
                || code.chars().any(char::is_control)
            {
                field.set_placeholder("至少 6 个字符，最多 96 字节");
                text("admin-error", "请输入至少 6 个字符，最多 96 个字节。");
                show("admin-error", true);
                let _ = field.focus();
                return;
            }
            field.set_placeholder("Sunrise 管理员口令");
        } else if code.len() != 32 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
            field.set_placeholder("请输入 32 位十六进制控制码");
            let _ = field.focus();
            return;
        } else {
            field.set_placeholder("32 位管理员控制码");
        }
        let remember = r.admin_password.get()
            && !element("remember-row").has_attribute("hidden")
            && element("admin-remember")
                .unchecked_into::<HtmlInputElement>()
                .checked();
        r.release();
        panel(false);
        r.admin_requested.set(true);
        r.requested.set(true);
        let operation = if remember { "remember" } else { "admin" };
        r.send(&format!("input {operation} {code}"));
    })?;
    for id in ["control", "full-control"] {
        let a = app.clone();
        event(&element(id), "click", move || {
            let r = &a.remote;
            r.clear_return();
            if r.requested.replace(true) {
                r.release();
            } else {
                panel(false);
                if r.trusted_input.get() {
                    r.admin_requested.set(true);
                    r.send("input trusted");
                } else {
                    r.send("input on");
                }
            }
        })?;
    }
    Ok(())
}
