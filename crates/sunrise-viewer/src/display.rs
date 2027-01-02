//! Desktop video preferences belong to the browser, not a paired identity.
use super::*;

const CODEC: &str = "sunrise.desktop.codec";
const PROFILE: &str = "sunrise.desktop.profile";
const HZ: &str = "sunrise.desktop.refresh";
const SIZE: &str = "sunrise.desktop.resolution";
const LIMIT: &str = "sunrise.desktop.mbps";
const PREFERENCE: &str = "sunrise.desktop.preference";
const CHOICES: [&str; 3] = ["stable", "balanced", "quality"];
const DEFAULT: &str = "detail60";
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
pub(super) fn restore_refresh(value: &str) {
    set_valid("refresh", value)
}

pub(super) fn sync_profile() {
    let q = quality().value();
    select("stream-fps").set_value(if q.ends_with("120") { "120" } else { "60" });
    select("capture-path").set_value(if q.starts_with("game") {
        "game"
    } else {
        "detail"
    });
}

fn sync_controls() {
    quality().set_value(&format!(
        "{}{}",
        select("capture-path").value(),
        select("stream-fps").value()
    ));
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
    if matches!(size.as_str(), "auto" | "follow") {
        automatic()
    } else {
        size
    }
}

fn detected() -> String {
    element("refresh")
        .get_attribute("data-detected")
        .unwrap_or_else(|| "60".into())
}

fn hz() -> String {
    let choice = select("refresh").value();
    if choice == "auto" { detected() } else { choice }
}

// rAF measures browser presentation cadence, which may be lower than the
// physical display refresh. Never sample in a per-frame playback callback.
fn measure() {
    let target = element("refresh");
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
            let _ = target.set_attribute("data-detected", &rate.to_string());
        }
        describe();
    });
}

pub(super) async fn finish_measurement() {
    let target = element("refresh");
    if !target.has_attribute("data-wait") {
        return;
    }
    let _ = target.remove_attribute("data-wait");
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
    if !target.has_attribute("data-current") {
        let _ = target.set_attribute("data-current", &detected());
    }
}

pub(super) fn current_hz() -> String {
    element("refresh")
        .get_attribute("data-current")
        .unwrap_or_else(|| "60".into())
}

pub(super) fn actual(size: &str, rate: &str) -> bool {
    let Some(mode) = modes::Mode::parse(size, rate) else {
        return false;
    };
    let q = selected_quality();
    let fps = if q.ends_with("120") { 120 } else { 60 };
    let path = if q.starts_with("game") && !mode.needs_sampling(fps) {
        "IddCx"
    } else {
        "WGC"
    };
    text("source", &format!("Sunrise 桌面 · {path}"));
    text(
        "native-size",
        &format!("{} · {rate} Hz", size.replace('x', " × ")),
    );
    show("native-row", true);
    !following() && (current() != size || current_hz() != rate)
}

pub(super) fn following() -> bool {
    element("resolution")
        .get_attribute("data-choice")
        .as_deref()
        == Some("follow")
}
pub(super) fn current() -> String {
    element("resolution")
        .get_attribute("data-current")
        .unwrap_or_else(|| FULL.into())
}

pub(super) fn pending() -> bool {
    element("app").has_attribute("data-desktop")
        && (current() != resolved()
            || current_hz() != hz()
            || ["resolution", "refresh", "video-codec"].iter().any(|id| {
                element(id).get_attribute("data-choice").as_deref()
                    != Some(select(id).value().as_str())
            }))
}

pub(super) fn commit() {
    if element("app").has_attribute("data-desktop") {
        let _ = element("resolution").set_attribute("data-current", &resolved());
        for id in ["resolution", "refresh", "video-codec"] {
            let _ = element(id).set_attribute("data-choice", &select(id).value());
        }
        let rate = element("refresh");
        if select("refresh").value() == "auto"
            && !rate.has_attribute("data-detected")
            && rate.has_attribute("data-sampling")
        {
            let _ = rate.remove_attribute("data-current");
            let _ = rate.set_attribute("data-wait", "");
        } else {
            let _ = rate.set_attribute("data-current", &hz());
            let _ = rate.remove_attribute("data-wait");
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
    let direct = quality().value().starts_with("game");
    show("codec-row", !direct);
    let follow = selection().value() == "follow";
    show("refresh-row", !follow);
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
    text("refresh-auto", &format!("自动 · 约 {} Hz", detected()));
    let fps = if quality().value().ends_with("120") {
        120
    } else {
        60
    };
    let Some(mode) = modes::Mode::parse(&resolved(), &hz()) else {
        return;
    };
    let budget = mode.budget(quality().value().starts_with("game"), fps);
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
    text(
        "profile-info",
        &format!(
            "{}{}",
            if limit == 0 && !direct {
                "自动上限随编码和偏好调整，连接后可在「信息」查看。".to_owned()
            } else {
                format!("最高 {effective} Mbps。")
            },
            if follow {
                "保留游戏的实际分辨率和刷新率。串流帧率仍可单独选择。"
            } else if quality().value().starts_with("game") && mode.needs_sampling(fps) {
                "这组刷新率和帧率无法整除，将用 WGC 按指定帧率采集。"
            } else if mode.hz < fps {
                "虚拟屏刷新率低于串流帧率，新画面数量受刷新率限制。"
            } else if direct {
                "直出使用 H.264。选择屏幕采集可切换到 AV1 或 HEVC。"
            } else {
                "应用显示设置时会重新连接，主机画面可能短暂闪烁。"
            }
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
    for rate in [60, 120] {
        option(
            "quality",
            &format!("detail{rate}"),
            &format!("屏幕采集 · {rate} fps"),
        )?;
    }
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
    let mut rates = modes::RATES.to_vec();
    rates.sort_unstable();
    for rate in rates {
        option("refresh", &rate.to_string(), &format!("{rate} Hz"))?;
    }
    show("quality-row", false);
    show("codec-row", true);
    for id in [
        "capture-row",
        "stream-fps-row",
        "refresh-row",
        "resolution-row",
    ] {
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
    quality().set_value(match get(PROFILE).as_deref() {
        Some("detail120") => "detail120",
        Some("game60") => "game60",
        Some("game120") => "game120",
        _ => DEFAULT,
    });
    sync_profile();
    if let Some(value) = get(CODEC) {
        set_valid("video-codec", &value);
    }
    if let Some(rate) = get(HZ) {
        restore_refresh(&rate);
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
    event(&element("quality"), "change", || {
        sync_profile();
        describe();
    })?;
    event(&element("stream-fps"), "change", sync_controls)?;
    event(&element("capture-path"), "change", sync_controls)?;
    event(&element("video-codec"), "change", describe)?;
    event(&element("refresh"), "change", describe)?;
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
    if let Ok(Some(store)) = window().local_storage() {
        let profile = selected_quality();
        let choice = element("resolution")
            .get_attribute("data-choice")
            .unwrap_or_default();
        let rate = element("refresh")
            .get_attribute("data-choice")
            .unwrap_or_default();
        for (key, value, default) in [
            (HZ, rate.as_str(), "auto"),
            (PROFILE, profile.as_str(), DEFAULT),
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
