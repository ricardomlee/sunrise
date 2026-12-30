//! Pointer coordinates are fractions of the rendered video, excluding bars.
use super::*;
use web_sys::{Event, HtmlElement, KeyboardEvent, PointerEvent, WheelEvent};

fn position(x: i32, y: i32, clamp: bool) -> Option<(u16, u16)> {
    let r = element("stage").get_bounding_client_rect();
    let c = http::canvas();
    let (w, h) = if c.has_attribute("hidden") {
        (video().video_width(), video().video_height())
    } else {
        (c.width(), c.height())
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

fn listen(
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

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    let stage = element("stage");
    let gesture = Rc::new(RefCell::new(Gesture::default()));
    for name in ["pointermove", "pointerdown", "pointerup", "pointercancel"] {
        let a = app.clone();
        let gesture = gesture.clone();
        listen(&stage, name, move |evt| {
            let r = &a.remote;
            if !r.controlling.get() {
                return;
            }
            let e: PointerEvent = evt.unchecked_into();
            if e.target() != Some(element("stage").into()) {
                return;
            }
            e.prevent_default();
            if name == "pointercancel" {
                r.release();
                return;
            }
            let (x, y) = (e.client_x(), e.client_y());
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
                        r.send("button 0 0");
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
                            r.send(&format!("wheel {}", ((y - last) * 4).clamp(-1200, 1200)));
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
                let _ = element("stage").unchecked_into::<HtmlElement>().focus();
                let _ = element("stage").set_pointer_capture(id);
            }
            if touch {
                if down {
                    g.start = Some((x, y, now()));
                } else if let Some((sx, sy, start)) = g.start {
                    if up {
                        if g.dragging {
                            r.send(&format!("move {nx} {ny}"));
                            r.send("button 0 0");
                        } else {
                            let button = if now() - start > 550. { 2 } else { 0 };
                            r.send(&format!("button {button} 1"));
                            r.send(&format!("button {button} 0"));
                        }
                        *g = Gesture::default();
                        return;
                    }
                    if !g.dragging {
                        if (x - sx).abs() + (y - sy).abs() < 6 {
                            return;
                        }
                        g.dragging = true;
                        r.send("button 0 1");
                    }
                }
            }
            r.send(&format!("move {nx} {ny}"));
            if !touch && (down || up) && (0..=2).contains(&e.button()) {
                r.send(&format!("button {} {}", e.button(), u8::from(down)));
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
        if !r.controlling.get() {
            return;
        }
        let e: WheelEvent = evt.unchecked_into();
        let Some((x, y)) = position(e.client_x(), e.client_y(), false) else {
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
            r.send(&format!("move {x} {y}"));
            r.send(&format!("wheel {delta}"));
        }
    })?;
    for name in ["keydown", "keyup"] {
        let a = app.clone();
        listen(&stage, name, move |evt| {
            let r = &a.remote;
            if !r.controlling.get() {
                return;
            }
            let e: KeyboardEvent = evt.unchecked_into();
            if e.target() != Some(element("stage").into()) {
                return;
            }
            if e.code() == "Escape" {
                r.release();
                return;
            }
            if e.meta_key() || e.code().starts_with("Meta") {
                return;
            }
            e.prevent_default();
            r.send(&format!("key {} {}", e.code(), u8::from(name == "keydown")));
        })?;
    }
    let a = app.clone();
    event(&doc(), "fullscreenchange", move || a.remote.release())?;
    let a = app.clone();
    event(&window(), "blur", move || a.remote.release())?;
    let a = app.clone();
    listen(&doc(), "focusin", move |e| {
        if e.target() != Some(element("stage").into())
            && e.target() != Some(element("control").into())
            && e.target() != Some(element("full-control").into())
        {
            a.remote.release();
        }
    })?;
    Ok(())
}
