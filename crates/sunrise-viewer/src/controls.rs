//! Pointer coordinates are fractions of the rendered video, excluding bars.
use super::*;
use web_sys::{Event, HtmlElement, KeyboardEvent, MouseEvent, PointerEvent, WheelEvent};

fn position(x: i32, y: i32, clamp: bool) -> Option<(u16, u16)> {
    let c = render::canvas();
    let (w, h, r) = if c.has_attribute("hidden") {
        let v = video();
        (
            v.video_width(),
            v.video_height(),
            v.get_bounding_client_rect(),
        )
    } else {
        (c.width(), c.height(), c.get_bounding_client_rect())
    };
    if w == 0 || h == 0 {
        return None;
    }
    let scale = (r.width() / w as f64).min(r.height() / h as f64);
    if scale <= 0. {
        return None;
    }
    let axis = |p: f64, area: f64, extent: u32| {
        let size = extent as f64 * scale;
        let f = (p - (area - size) * 0.5) / size;
        (clamp || (0.0..=1.0).contains(&f)).then(|| (f.clamp(0., 1.) * 65535.).round() as u16)
    };
    Some((
        axis(x as f64 - r.left(), r.width(), w)?,
        axis(y as f64 - r.top(), r.height(), h)?,
    ))
}

pub(super) fn listen(
    target: &web_sys::EventTarget,
    name: &str,
    f: impl FnMut(Event) + 'static,
) -> JsResult<()> {
    let cb = Closure::wrap(Box::new(f) as Box<dyn FnMut(Event)>);
    let options = web_sys::AddEventListenerOptions::new();
    options.set_passive(false);
    target.add_event_listener_with_callback_and_add_event_listener_options(
        name,
        cb.as_ref().unchecked_ref(),
        &options,
    )?;
    cb.forget();
    Ok(())
}

#[derive(Default)]
struct Gesture {
    start: Option<(i32, i32, f64)>,
    dragging: bool,
    scroll: Option<(i32, i32)>,
}

pub(super) fn can_lock() -> bool {
    js_sys::Reflect::get(&element("stage"), &"requestPointerLock".into())
        .is_ok_and(|f| f.is_function())
}

fn install_lock(app: &Rc<App>) -> JsResult<()> {
    let a = app.clone();
    event(&element("lock"), "click", move || {
        let r = &a.remote;
        if !r.controlling.get() || !r.allow_lock.get() || doc().hidden() {
            return;
        }
        let stage = element("stage");
        let _ = stage.unchecked_ref::<HtmlElement>().focus();
        // Older browsers return void, newer ones may return a Promise.
        // Only pointerlockchange can switch the wire format.
        let request = js_sys::Reflect::get(&stage, &"requestPointerLock".into())
            .and_then(|f| f.dyn_into::<js_sys::Function>())
            .and_then(|f| f.call0(&stage));
        match request {
            Ok(v) => {
                if let Ok(promise) = v.dyn_into::<js_sys::Promise>() {
                    spawn_local(async move {
                        let _ = JsFuture::from(promise).await;
                    });
                }
            }
            Err(_) => r.notify("浏览器未允许锁定，仍可使用普通鼠标。"),
        }
    })?;
    let a = app.clone();
    event(&doc(), "pointerlockerror", move || {
        if a.remote.controlling.get() {
            a.remote.notify("未能锁定鼠标，请稍后再试。");
        }
    })?;
    let a = app.clone();
    event(&doc(), "pointerlockchange", move || {
        let r = &a.remote;
        if doc().pointer_lock_element() == Some(element("stage")) {
            if !r.controlling.get() || !r.allow_lock.get() || doc().hidden() {
                doc().exit_pointer_lock();
                return;
            }
            r.locked.set(true);
            show("lock", false);
            element("stage").set_class_name("controlling locked");
            r.notify(if r.keyboard.captured() {
                "已锁定鼠标 · 按 Shift + Esc 释放控制"
            } else if r.desktop.get() {
                "已锁定鼠标 · Esc 暂停 · Shift + Esc 退出"
            } else {
                "已锁定鼠标 · 按 Esc 释放控制"
            });
        } else if r.locked.get() {
            r.pause();
        }
    })?;

    // Mouse down/up report each button independently, including a second
    // button pressed while aiming. Locked client coordinates stay fixed.
    for name in ["mousemove", "mousedown", "mouseup"] {
        let a = app.clone();
        listen(&element("stage"), name, move |evt| {
            let r = &a.remote;
            if !r.locked.get() || doc().pointer_lock_element() != Some(element("stage")) {
                return;
            }
            let e: MouseEvent = evt.unchecked_into();
            e.prevent_default();
            if name == "mousemove" {
                let x = e.movement_x().clamp(-8192, 8192);
                let y = e.movement_y().clamp(-8192, 8192);
                if x != 0 || y != 0 {
                    r.action(&format!("rel {x} {y}"));
                }
            } else if (0..=2).contains(&e.button()) {
                r.action(&format!(
                    "button {} {}",
                    e.button(),
                    u8::from(name == "mousedown")
                ));
            }
        })?;
    }
    Ok(())
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    install_lock(app)?;
    install_kart(app)?;
    keyboard::install(app)?;
    let stage = element("stage");
    let a = app.clone();
    // Consume the return click locally. It must never also click whatever
    // happened to be under the pointer on the remote desktop.
    listen(&stage, "click", move |evt| {
        if evt.target() == Some(element("stage").into())
            || evt.target() == Some(element("resume-control").into())
        {
            a.remote.resume();
        }
    })?;
    let gesture = Rc::new(RefCell::new(Gesture::default()));
    for name in ["pointermove", "pointerdown", "pointerup", "pointercancel"] {
        let a = app.clone();
        let gesture = gesture.clone();
        listen(&stage, name, move |evt| {
            let r = &a.remote;
            if !r.controlling.get() || r.locked.get() || r.kart.get() {
                return;
            }
            let e: PointerEvent = evt.unchecked_into();
            if e.target() != Some(element("stage").into()) {
                return;
            }
            e.prevent_default();
            if name == "pointercancel" {
                *gesture.borrow_mut() = Gesture::default();
                r.pause();
                return;
            }
            let (x, y) = (e.client_x().round() as i32, e.client_y().round() as i32);
            let id = e.pointer_id();
            let touch = e.pointer_type() == "touch";
            let mut g = gesture.borrow_mut();
            let down = name == "pointerdown";
            let up = name == "pointerup";
            if touch && down && e.is_primary() {
                *g = Gesture::default();
            }
            if touch && !e.is_primary() {
                if down {
                    if g.dragging {
                        r.action("button 0 0");
                        g.dragging = false;
                    }
                    g.start = None;
                    g.scroll = Some((id, y));
                    let _ = element("stage").set_pointer_capture(id);
                } else if let Some((other, last)) = g.scroll {
                    if id == other {
                        if up {
                            g.scroll = None;
                        } else if (y - last).abs() >= 3 {
                            r.action(&format!("wheel {}", ((y - last) * 4).clamp(-1200, 1200)));
                            g.scroll = Some((id, y));
                        }
                    }
                }
                return;
            }
            if touch && !down && g.start.is_none() {
                return;
            }
            let Some((nx, ny)) = position(x, y, !down && element("stage").has_pointer_capture(id))
            else {
                return;
            };
            if down {
                if r.desktop.get() && !element("keys-panel").has_attribute("hidden") {
                    r.keyboard.panel(false);
                }
                let _ = element("stage").unchecked_into::<HtmlElement>().focus();
                let _ = element("stage").set_pointer_capture(id);
            }
            if touch {
                if down {
                    // A two-finger scroll can arrive before any drag or tap.
                    r.action(&format!("move {nx} {ny}"));
                    g.start = Some((x, y, now()));
                } else if let Some((sx, sy, start)) = g.start {
                    if up {
                        if g.dragging {
                            r.action(&format!("move {nx} {ny}"));
                            r.action("button 0 0");
                        } else {
                            let button = if now() - start > 550. { 2 } else { 0 };
                            r.action(&format!("button {button} 1"));
                            r.action(&format!("button {button} 0"));
                        }
                        *g = Gesture::default();
                        return;
                    }
                    if !g.dragging {
                        if (x - sx).abs() + (y - sy).abs() < 6 {
                            return;
                        }
                        g.dragging = true;
                        r.action("button 0 1");
                    }
                }
            }
            r.action(&format!("move {nx} {ny}"));
            // Pointer Events represents a chord's intermediate button
            // transitions as pointermove, with the changed button set.
            if !touch && (0..=2).contains(&e.button()) {
                let mask = [1, 4, 2][e.button() as usize];
                r.action(&format!(
                    "button {} {}",
                    e.button(),
                    u8::from(down || (!up && e.buttons() & mask != 0))
                ));
            }
        })?;
    }
    let a = app.clone();
    listen(&stage, "contextmenu", move |e| {
        if a.remote.controlling.get() {
            e.prevent_default();
        }
    })?;
    let a = app.clone();
    listen(&stage, "wheel", move |evt| {
        let r = &a.remote;
        if !r.controlling.get() || r.kart.get() {
            return;
        }
        let e: WheelEvent = evt.unchecked_into();
        if !r.locked.get() && e.target() != Some(element("stage").into()) {
            return;
        }
        let target = if r.locked.get() {
            None
        } else if let Some(point) = position(
            e.client_x().round() as i32,
            e.client_y().round() as i32,
            false,
        ) {
            Some(point)
        } else {
            return;
        };
        e.prevent_default();
        let step = match e.delta_mode() {
            1 => 40.,
            2 => 480.,
            _ => 1.,
        };
        let delta = (-e.delta_y() * step).round().clamp(-1200., 1200.) as i32;
        if delta != 0 {
            if let Some((x, y)) = target {
                r.action(&format!("move {x} {y}"));
            }
            r.action(&format!("wheel {delta}"));
        }
    })?;
    for name in ["keydown", "keyup"] {
        let a = app.clone();
        listen(&doc(), name, move |evt| {
            let r = &a.remote;
            if !r.controlling.get() {
                return;
            }
            let e: KeyboardEvent = evt.unchecked_into();
            if e.target() != Some(element("stage").into()) {
                // A toolbar button can temporarily gain focus while the
                // user lets go of a game key. Release only tracked presses.
                if name == "keyup" && r.desktop.get() {
                    r.keyboard.handle(r, e, false);
                }
                return;
            }
            if r.desktop.get() {
                r.keyboard.handle(r, e, name == "keydown");
                return;
            }
            if e.code() == "Escape" {
                r.release();
                return;
            }
            // A modifier pressed after the accelerator must not swallow its release.
            if (e.meta_key() && !(r.kart.get() && name == "keyup")) || e.code().starts_with("Meta")
            {
                return;
            }
            e.prevent_default();
            if r.kart.get() {
                let physical = e.code();
                if let Some(key) = kart_key(&physical) {
                    r.drive(physical, key, name == "keydown");
                }
                return;
            }
            r.action(&format!("key {} {}", e.code(), u8::from(name == "keydown")));
        })?;
    }
    let a = app.clone();
    event(&doc(), "fullscreenchange", move || {
        a.remote.fullscreen_changed();
        // Fullscreen only renders descendants of the stage. Keep one
        // settings form and clear the input on each transition.
        let parent = if doc().fullscreen_element() == Some(element("stage")) {
            "stage"
        } else {
            "app"
        };
        let _ = element(parent).append_child(&element("panel"));
    })?;
    let a = app.clone();
    event(&window(), "blur", move || {
        a.remote.pause();
        element("admin-code")
            .unchecked_into::<HtmlInputElement>()
            .set_value("");
    })?;
    let a = app.clone();
    listen(&doc(), "focusin", move |e| {
        if e.target()
            .and_then(|v| v.dyn_into::<Element>().ok())
            .is_some_and(|v| {
                element("input-tools").contains(Some(&v))
                    || (a.remote.desktop.get()
                        && (matches!(
                            v.id().as_str(),
                            "settings" | "full-settings" | "full" | "exit-full" | "resume-control"
                        ) || element("panel").contains(Some(&v))))
            })
        {
            return;
        }
        if e.target() != Some(element("stage").into())
            && e.target() != Some(element("control").into())
            && e.target() != Some(element("full-control").into())
            && e.target() != Some(element("pad-toggle").into())
            && e.target() != Some(element("full-pad-toggle").into())
            && e.target() != Some(element("sound").into())
            && e.target() != Some(element("full-sound").into())
            && e.target() != Some(element("performance").into())
            && e.target() != Some(element("full-performance").into())
        {
            a.remote.pause();
        }
    })?;
    Ok(())
}

const PAD: [&str; 8] = [
    "ArrowLeft",
    "ArrowRight",
    "ArrowUp",
    "ArrowDown",
    "KeyN",
    "KeyV",
    "Backspace",
    "Space",
];

fn kart_key(code: &str) -> Option<&'static str> {
    match code {
        "KeyW" => Some("ArrowUp"),
        "KeyA" => Some("ArrowLeft"),
        "KeyS" => Some("ArrowDown"),
        "KeyD" => Some("ArrowRight"),
        "KeyB" => Some("KeyB"),
        _ => PAD.into_iter().find(|&key| key == code),
    }
}

impl companion::Remote {
    pub(super) fn clear_driving(&self) {
        self.driving.borrow_mut().clear();
        for key in PAD {
            let _ = element(&format!("kart-{key}")).set_attribute("aria-pressed", "false");
        }
        show("kart-pad", false);
    }

    // Keyboard aliases and simultaneous touches can hold the same pedal.
    // Send only the first press and the final release for a logical key.
    fn drive(&self, source: String, key: &'static str, down: bool) {
        let mut held = self.driving.borrow_mut();
        let before = held.iter().any(|(_, k)| *k == key);
        if down {
            if held.iter().any(|(id, _)| *id == source) {
                return;
            }
            held.push((source, key));
        } else {
            held.retain(|(id, k)| *id != source || *k != key);
        }
        let after = held.iter().any(|(_, k)| *k == key);
        drop(held);
        if before != after {
            if key != "KeyB" {
                let _ = element(&format!("kart-{key}"))
                    .set_attribute("aria-pressed", if after { "true" } else { "false" });
            }
            self.action(&format!("key {key} {}", u8::from(after)));
        }
    }
}

fn install_kart(app: &Rc<App>) -> JsResult<()> {
    for key in PAD {
        let target = element(&format!("kart-{key}"));
        for name in [
            "pointerdown",
            "pointerup",
            "pointercancel",
            "lostpointercapture",
        ] {
            let remote = app.remote.clone();
            let button = target.clone();
            listen(&target, name, move |ev| {
                if !remote.kart.get() || !remote.controlling.get() {
                    return;
                }
                let e: PointerEvent = ev.unchecked_into();
                e.prevent_default();
                e.stop_propagation();
                let id = e.pointer_id();
                let down = name == "pointerdown";
                if down {
                    if e.button() != 0 || button.set_pointer_capture(id).is_err() {
                        return;
                    }
                    let _ = element("stage").unchecked_into::<HtmlElement>().focus();
                }
                remote.drive(format!("pointer{id}"), key, down);
            })?;
        }
    }
    Ok(())
}
