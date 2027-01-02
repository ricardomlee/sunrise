//! Desktop video preferences belong to the browser, not a paired identity.
use super::*;

const CODEC: &str = "sunrise.desktop.codec";
const PROFILE: &str = "sunrise.desktop.profile";
const SIZE: &str = "sunrise.desktop.resolution";
const LIMIT: &str = "sunrise.desktop.mbps";
const PREFERENCE: &str = "sunrise.desktop.preference";
const CHOICES: [&str; 3] = ["stable", "balanced", "quality"];
const FULL: &str = "1920x1080";

fn selection() -> web_sys::HtmlSelectElement {
    element("resolution").unchecked_into()
}

fn select(id: &str) -> web_sys::HtmlSelectElement {
    element(id).unchecked_into()
}

fn set_valid(id: &str, value: &str) {
    let control = select(id);
    control.set_value(value);
    if control.value().is_empty() {
        control.set_value("auto");
    }
}

pub(super) fn restore_choice(value: &str) {
    set_valid("resolution", value)
}
pub(super) fn restore_fps(value: &str) {
    set_valid(
        "stream-fps",
        match value {
            "detail120" | "game120" | "120" => "120",
            "detail60" | "game60" | "60" => "60",
            _ => "auto",
        },
    );
    sync_controls();
}

fn sync_controls() {
    quality().set_value(&format!("game{}", fps()));
    describe();
}

fn screen_pixels() -> Option<(u32, u32)> {
    let screen = window().screen().ok()?;
    let dpr = window().device_pixel_ratio();
    let pixels = |css: i32| (f64::from(css) * dpr).round() as u32;
    let w = pixels(screen.width().ok()?);
    let h = pixels(screen.height().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

fn automatic() -> String {
    let (w, h) = screen_pixels()
        .map(|(w, h)| modes::closest_size(w, h))
        .unwrap_or(modes::SIZES[0]);
    format!("{w}x{h}")
}

fn resolved() -> String {
    let size = selection().value();
    if size == "auto" { automatic() } else { size }
}

fn detected() -> String {
    element("stream-fps")
        .get_attribute("data-detected")
        .unwrap_or_else(|| "60".into())
}

fn fps() -> String {
    let choice = select("stream-fps").value();
    if choice == "auto" { detected() } else { choice }
}

// rAF measures browser presentation cadence, which may be lower than the
// physical display refresh. Never sample in a per-frame playback callback.
fn measure() {
    let target = element("stream-fps");
    if target.has_attribute("data-sampling") {
        return;
    }
    let _ = target.set_attribute("data-sampling", "");
    spawn_local(async move {
        let mut times = Vec::new();
        let mut prev = None;
        for _ in 0..13 {
            let tick = js_sys::Promise::new(&mut |done, err| {
                if window().request_animation_frame(&done).is_err() {
                    let _ = err.call0(&JsValue::NULL);
                }
            });
            let Some(now) = JsFuture::from(tick).await.ok().and_then(|v| v.as_f64()) else {
                break;
            };
            if let Some(last) = prev {
                times.push(now - last);
            }
            prev = Some(now);
        }
        let _ = target.remove_attribute("data-sampling");
        if let Some(rate) = modes::measured_rate(&times) {
            // Use the highest supported stream tier the client can present.
            let _ = target.set_attribute("data-detected", if rate >= 120 { "120" } else { "60" });
        }
        sync_controls();
    });
}

pub(super) async fn finish_measurement() {
    let target = element("stream-fps");
    if !target.has_attribute("data-wait") {
        return;
    }
    // First open can beat the initial sample on loopback. Bound that one
    // wait, including background tabs where requestAnimationFrame pauses.
    for _ in 0..14 {
        if !target.has_attribute("data-sampling") {
            break;
        }
        let timeout = js_sys::Promise::new(&mut |done, _| {
            let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&done, 16);
        });
        let _ = JsFuture::from(timeout).await;
    }
}

// Freeze the same profile for codec selection, signaling and all retries.
// A late measurement can update the menu, never an established stream.
pub(super) fn finish_profile() {
    let rate = element("stream-fps");
    if rate.has_attribute("data-wait") {
        let _ = rate.remove_attribute("data-wait");
        let _ = element("quality").set_attribute("data-current", &format!("game{}", detected()));
    }
}

pub(super) fn current_hz() -> &'static str {
    if selected_quality() == "game120" {
        "120"
    } else {
        "60"
    }
}

pub(super) fn actual(size: &str, rate: &str) {
    if modes::Mode::parse(size, rate).is_none() {
        return;
    }
    text("source", "Sunrise 桌面 · IddCx");
    let status = if current() == size && current_hz() == rate {
        ""
    } else {
        " · 已适配"
    };
    text(
        "native-size",
        &format!("{} · {rate} Hz{status}", size.replace('x', " × ")),
    );
    show("native-row", true);
}

// Only recovery may preserve a game's current mode. A new request always
// starts from the chosen size and fps, even if an old browser saved "follow".
pub(super) fn following() -> bool {
    let size = element("resolution");
    size.has_attribute("data-follow")
        || size
            .get_attribute("data-previous")
            .is_some_and(|old| old == format!("{}:{}", current(), selected_quality()))
}

pub(super) fn resume(pixels: &str, profile: &str) {
    // A tab may have moved to a different display before reload. Only
    // preserve the game mode when the client's resolved request still fits.
    let _ = element("resolution").set_attribute("data-resume", &format!("{pixels}:{profile}"));
}

pub(super) fn current() -> String {
    element("resolution")
        .get_attribute("data-current")
        .unwrap_or_else(|| FULL.into())
}

pub(super) fn pending() -> bool {
    element("app").has_attribute("data-desktop")
        && (current() != resolved()
            || current_hz() != fps()
            || ["resolution", "stream-fps", "video-codec"]
                .iter()
                .any(|id| {
                    element(id).get_attribute("data-choice").as_deref()
                        != Some(select(id).value().as_str())
                }))
}

pub(super) fn commit() {
    if element("app").has_attribute("data-desktop") {
        let _ = element("resolution").set_attribute("data-current", &resolved());
        for id in ["resolution", "stream-fps", "video-codec"] {
            let _ = element(id).set_attribute("data-choice", &select(id).value());
        }
        let size = element("resolution");
        let _ = size.remove_attribute("data-follow");
        let _ = size.remove_attribute("data-previous");
        if let Some(old) = size.get_attribute("data-resume") {
            let _ = size.remove_attribute("data-resume");
            let _ = size.set_attribute("data-previous", &old);
        }
        let rate = element("stream-fps");
        let _ = rate.remove_attribute("data-wait");
        if select("stream-fps").value() == "auto"
            && !rate.has_attribute("data-detected")
            && rate.has_attribute("data-sampling")
        {
            let _ = rate.set_attribute("data-wait", "");
        }
        show("native-row", false);
        describe();
    }
}

pub(super) fn cap() -> String {
    element("net-cap")
        .unchecked_into::<web_sys::HtmlSelectElement>()
        .value()
}

fn radio(choice: &str) -> HtmlInputElement {
    element(&format!("pref-{choice}")).unchecked_into()
}

pub(super) fn preference() -> &'static str {
    CHOICES
        .into_iter()
        .find(|choice| radio(choice).checked())
        .unwrap_or("balanced")
}

fn remember_live(key: &str, value: &str, default: &str) {
    if let Ok(Some(store)) = window().local_storage() {
        if value == default {
            let _ = store.remove_item(key);
        } else {
            let _ = store.set_item(key, value);
        }
    }
}

pub(super) fn status(max: &str, phase: &str) {
    let Ok(max) = max.parse::<u32>() else { return };
    let label = match phase {
        "0" => "试探带宽",
        "1" => "已达模式上限",
        "2" => "已达自定上限",
        "3" => "丢包，降低码率",
        "4" => "排队，降低码率",
        "5" => "逐步恢复",
        "6" => "等待有效采样",
        "7" => "保留网络余量",
        "8" => "波动后暂缓提速",
        _ => return,
    };
    text(
        "net-state",
        &format!("{label} · 上限 {} Mbps", max / 1_000_000),
    );
    show("adjust-row", true);
}

pub(super) fn describe() {
    if !element("app").has_attribute("data-desktop") {
        return;
    }
    if let Some((w, h)) = screen_pixels() {
        text("screen-size", &format!("{w} × {h}"));
        show("screen-row", true);
    } else {
        show("screen-row", false);
    }
    text(
        "resolution-auto",
        &format!("自动 · {}", automatic().replace('x', " × ")),
    );
    text("fps-auto", &format!("自动 · {} fps", detected()));
    let Some(mode) = modes::Mode::parse(&resolved(), &fps()) else {
        return;
    };
    let budget = mode.budget(true, mode.hz);
    let limit = cap().parse::<u32>().unwrap_or_default();
    let effective = if limit == 0 {
        budget
    } else {
        budget.min(limit)
    };
    text(
        "pref-hint",
        match preference() {
            "stable" => "多留带宽，缓慢提速。适合波动较大的网络。",
            "quality" => "更快恢复画面细节，网络波动时可能短暂停顿。",
            _ => "兼顾清晰度和流畅度，网络波动后暂缓提速。",
        },
    );
    let cap_info = if limit == 0 {
        "码率自动调整。".to_owned()
    } else {
        format!("最高 {effective} Mbps。")
    };
    text(
        "profile-info",
        &format!(
            "{cap_info}连接时同步至 {} Hz，游戏切屏时自动适配。",
            mode.hz
        ),
    );
    let v = video();
    let (w, h) = (v.video_width(), v.video_height());
    show("decoded-row", w > 0 && h > 0);
    text("decoded-size", &format!("{w} × {h}"));
    update_apply();
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    let option = |id: &str, value: &str, label: &str| -> JsResult<()> {
        let opt = doc().create_element("option")?;
        opt.set_attribute("value", value)?;
        opt.set_text_content(Some(label));
        element(id).append_child(&opt)?;
        Ok(())
    };
    let mut sizes = modes::SIZES.to_vec();
    sizes.sort_unstable();
    for (w, h) in sizes {
        let aspect = if w * 10 == h * 16 { "16:10" } else { "16:9" };
        option(
            "resolution",
            &format!("{w}x{h}"),
            &format!("{w} × {h} · {aspect}"),
        )?;
    }
    show("quality-row", false);
    show("codec-row", true);
    for id in ["stream-fps-row", "resolution-row"] {
        show(id, true);
    }
    show("profile-info", true);
    show("net-row", true);
    show("preference", true);
    text(
        "access",
        "主机需分别允许声音和控制。更改视频模式或分辨率需重连。",
    );
    let get = |name: &str| {
        window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|s| s.get_item(name).ok().flatten())
    };
    restore_fps(get(PROFILE).as_deref().unwrap_or("auto"));
    if let Some(value) = get(CODEC) {
        set_valid("video-codec", &value);
    }
    measure();
    if let Some(size) = get(SIZE) {
        restore_choice(&size);
    }
    if let Some(saved) = get(LIMIT) {
        let select = element("net-cap").unchecked_into::<web_sys::HtmlSelectElement>();
        select.set_value(&saved);
        if select.value().is_empty() {
            select.set_value("0");
        }
    }
    let saved = get(PREFERENCE);
    let current = CHOICES
        .into_iter()
        .find(|v| Some(*v) == saved.as_deref())
        .unwrap_or("balanced");
    radio(current).set_checked(true);
    let remote = app.remote.clone();
    event(&element("preference"), "change", move || {
        let value = preference();
        remember_live(PREFERENCE, value, "balanced");
        if remote.ready.get() {
            remote.send(&format!("preference {value}"));
        }
        describe();
    })?;
    let remote = app.remote.clone();
    event(&element("net-cap"), "change", move || {
        let choice = cap();
        remember_live(LIMIT, &choice, "0");
        if remote.ready.get() {
            remote.send(&format!("limit {choice}"));
        }
        describe();
    })?;
    describe();
    event(&element("stream-fps"), "change", sync_controls)?;
    event(&element("video-codec"), "change", describe)?;
    event(&element("resolution"), "change", describe)?;
    event(&element("video"), "resize", describe)?;
    event(&window(), "resize", || {
        describe();
        measure();
    })
}

// Commit only the profile that actually reached playback. A pending
// selection in settings must not override a reconnect or become sticky.
pub(super) fn remember() {
    if !element("app").has_attribute("data-desktop") {
        return;
    }
    // A transport retry must not force a fullscreen game back to the
    // display mode negotiated before it took ownership.
    let _ = element("resolution").set_attribute("data-follow", "");
    if let Ok(Some(store)) = window().local_storage() {
        let _ = store.remove_item("sunrise.desktop.refresh");
        let choice = element("resolution")
            .get_attribute("data-choice")
            .unwrap_or_default();
        let profile = element("stream-fps")
            .get_attribute("data-choice")
            .unwrap_or_default();
        for (key, value, default) in [
            (PROFILE, profile.as_str(), "auto"),
            (CODEC, codec_choice().as_str(), "auto"),
            (SIZE, choice.as_str(), "auto"),
        ] {
            if value == default {
                let _ = store.remove_item(key);
            } else if !value.is_empty() {
                let _ = store.set_item(key, value);
            }
        }
    }
}

pub(super) fn codec_choice() -> String {
    element("video-codec")
        .get_attribute("data-choice")
        .unwrap_or_else(|| "auto".into())
}
