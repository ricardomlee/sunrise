//! One standard controller, or an on-screen pad with independent pointers.
use super::{
    companion::{Remote, toggle},
    pad_state::Report,
    *,
};
use web_sys::{Gamepad, GamepadButton, GamepadMappingType, HtmlElement, PointerEvent};

#[derive(Clone, Copy)]
struct Touch {
    id: i32,
    control: usize,
    x: f64,
    y: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Touch,
    Waiting,
    Missing,
    Blocked,
    Unmapped(u32, u32),
    Ready(u32),
    Active(u32),
}

impl Status {
    fn label(self) -> String {
        match self {
            Self::Touch => "触屏手柄已启用。要使用实体手柄，请点「切到外接」。".into(),
            Self::Waiting => {
                "外接手柄 · 浏览器尚未检测到。请在这台设备上连接手柄，点画面后按 A。".into()
            }
            Self::Missing => "此浏览器没有提供手柄接口，可切换到触屏手柄。".into(),
            Self::Blocked => "浏览器拒绝了手柄访问。请直接在浏览器中打开页面。".into(),
            Self::Unmapped(buttons, axes) => format!(
                "检测到非标准手柄（{buttons} 键、{axes} 轴）。请尝试切换到 XInput 模式后重连。"
            ),
            Self::Ready(i) => format!("已识别手柄 {} · 按任意游戏键接入。", i + 1),
            Self::Active(i) => format!("手柄 {} 已接入 · 正在转发到主机 Xbox 手柄。", i + 1),
        }
    }
}

#[derive(Default)]
pub(super) struct Pad {
    pub(super) enabled: Cell<bool>,
    overlay: Cell<bool>,
    preference: Cell<Option<bool>>,
    touches: RefCell<Vec<Touch>>,
    physical: Cell<Option<u32>>,
    status: Cell<Option<Status>>,
    retry_at: Cell<f64>,
    last: Cell<Report>,
    at: Cell<f64>,
    poll: RefCell<Option<Closure<dyn FnMut()>>>,
    timer: Cell<Option<i32>>,
}

impl Pad {
    pub(super) fn start(&self, desktop: bool) {
        if self.timer.get().is_some() {
            return;
        }
        for id in ["pad-toggle", "full-pad-toggle"] {
            show(id, true);
        }
        self.display(
            self.preference
                .get()
                .unwrap_or_else(|| !desktop && window().navigator().max_touch_points() > 0),
        );
        show("pad-status", desktop);
        if let Some(cb) = self.poll.borrow().as_ref() {
            self.timer.set(
                window()
                    .set_interval_with_callback_and_timeout_and_arguments_0(
                        cb.as_ref().unchecked_ref(),
                        8,
                    )
                    .ok(),
            );
        }
    }

    pub(super) fn stop(&self) {
        if !self.enabled.get() {
            return;
        }
        if let Some(timer) = self.timer.take() {
            window().clear_interval_with_handle(timer);
        }
        self.display(false);
        self.status.set(None);
        show("pad-status", false);
        for id in ["pad-toggle", "full-pad-toggle"] {
            show(id, false);
        }
        self.last.set(Report::default());
    }

    fn display(&self, overlay: bool) {
        self.overlay.set(overlay);
        self.physical.set(None);
        self.retry_at.set(0.);
        for t in self.touches.borrow_mut().drain(..) {
            paint(t.control, None);
        }
        show("xpad", overlay);
        toggle(
            "pad-toggle",
            overlay,
            if overlay {
                "切到外接"
            } else {
                "切到触屏"
            },
        );
        self.describe(if overlay {
            Status::Touch
        } else {
            Status::Waiting
        });
    }

    fn describe(&self, status: Status) {
        if self.status.replace(Some(status)) == Some(status) {
            return;
        }
        let label = status.label();
        text("pad-status", &label);
        for id in ["pad-toggle", "full-pad-toggle"] {
            let _ = element(id).set_attribute("title", &label);
        }
    }

    fn touch_state(&self) -> Report {
        let mut r = Report::default();
        for t in self.touches.borrow().iter() {
            if t.control < 16 {
                r.button(t.control, 1.);
            } else {
                r.stick(t.control - 16, t.x, t.y);
            }
        }
        r
    }

    fn external(&self) -> Option<(u32, Report)> {
        if self.retry_at.get() > now() {
            return None;
        }
        let nav = window().navigator();
        let Ok(list) = nav.get_gamepads() else {
            let present =
                js_sys::Reflect::get(&nav, &"getGamepads".into()).is_ok_and(|v| v.is_function());
            self.describe(if present {
                Status::Blocked
            } else {
                Status::Missing
            });
            self.retry_at.set(now() + 1000.);
            return None;
        };
        let mut status = Status::Waiting;
        for v in list.iter() {
            if v.is_null() || v.is_undefined() {
                continue;
            }
            let pad: Gamepad = v.unchecked_into();
            if !pad.connected() || self.physical.get().is_some_and(|i| i != pad.index()) {
                continue;
            }
            let axes = pad.axes();
            let buttons = pad.buttons();
            // Only a standard mapping gives the button indices meaning.
            // Missing optional sticks/buttons should not disable the rest.
            if pad.mapping() != GamepadMappingType::Standard {
                if status == Status::Waiting {
                    status = Status::Unmapped(buttons.length(), axes.length());
                }
                continue;
            }
            status = Status::Ready(pad.index());
            let mut r = Report::default();
            for i in 0..buttons.length().min(16) {
                let b = buttons.get(i);
                if b.is_object() {
                    let b = b.unchecked_into::<GamepadButton>();
                    let value = b.value();
                    r.button(
                        i as usize,
                        if (!value.is_finite() || value == 0.) && b.pressed() {
                            1.
                        } else {
                            value
                        },
                    );
                }
            }
            for i in 0..(axes.length() / 2).min(2) {
                if let (Some(x), Some(y)) = (axes.get(i * 2).as_f64(), axes.get(i * 2 + 1).as_f64())
                {
                    r.stick(i as usize, x, y);
                }
            }
            // A neutral, unrelated controller must not take the slot.
            if self.physical.get().is_some() || r != Report::default() {
                self.describe(Status::Active(pad.index()));
                return Some((pad.index(), r));
            }
        }
        self.describe(status);
        None
    }
}

impl Remote {
    fn send_pad(&self, r: Report) {
        let t = now();
        let changed = self.pad.last.replace(r) != r;
        if changed {
            self.action(&r.message());
        } else if r != Report::default() && t - self.pad.at.get() >= 75. {
            // A held trigger must stay live even if no axis changes.
            self.send(&r.message());
        } else {
            return;
        }
        self.pad.at.set(t);
    }

    fn poll_pad(&self) {
        if !self.pad.enabled.get() || !self.controlling.get() || doc().hidden() {
            return;
        }
        if self.pad.overlay.get() {
            self.send_pad(self.pad.touch_state());
        } else {
            let before = self.pad.status.get();
            if let Some((i, r)) = self.pad.external() {
                if self.pad.physical.replace(Some(i)).is_none() {
                    self.notify("外接手柄已接入");
                }
                self.send_pad(r);
            } else if self.pad.physical.take().is_some() {
                self.send_pad(Report::default());
                self.notify("手柄已断开 · 按键和摇杆已复位");
            } else if before != self.pad.status.get()
                && let Some(
                    s @ (Status::Blocked
                    | Status::Missing
                    | Status::Unmapped(..)
                    | Status::Ready(_)),
                ) = self.pad.status.get()
            {
                self.notify(&s.label());
            }
        }
    }
}

fn paint(control: usize, t: Option<Touch>) {
    let b = element(&format!("gp-{control}"));
    let _ = b.set_attribute("aria-pressed", if t.is_some() { "true" } else { "false" });
    if control >= 16 {
        let (x, y) = t.map(|v| (v.x * 30., v.y * 30.)).unwrap_or_default();
        let _ = b.set_attribute("style", &format!("--dx:{x:.1}%;--dy:{y:.1}%"));
    }
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    let weak = Rc::downgrade(&app.remote);
    app.remote
        .pad
        .poll
        .replace(Some(Closure::wrap(Box::new(move || {
            if let Some(r) = weak.upgrade() {
                r.poll_pad();
            }
        }) as Box<dyn FnMut()>)));
    for id in ["pad-toggle", "full-pad-toggle"] {
        let r = app.remote.clone();
        event(&element(id), "click", move || {
            if !r.pad.enabled.get() || !r.controlling.get() {
                return;
            }
            let overlay = !r.pad.overlay.get();
            r.send_pad(Report::default());
            r.pad.preference.set(Some(overlay));
            r.pad.display(overlay);
            let _ = element("stage").unchecked_into::<HtmlElement>().focus();
            if !overlay {
                r.notify("按一下外接手柄上的按键即可接入");
            }
        })?;
    }
    for control in 0..18 {
        let button = element(&format!("gp-{control}"));
        for name in [
            "pointerdown",
            "pointermove",
            "pointerup",
            "pointercancel",
            "lostpointercapture",
        ] {
            let b = button.clone();
            let r = app.remote.clone();
            controls::listen(&button, name, move |ev| {
                if !r.pad.overlay.get() || !r.controlling.get() {
                    return;
                }
                let e: PointerEvent = ev.unchecked_into();
                e.prevent_default();
                e.stop_propagation();
                let id = e.pointer_id();
                let down = name == "pointerdown";
                let moved = name == "pointermove";
                if moved && control < 16 {
                    return;
                }
                if down {
                    if e.button() != 0 || b.set_pointer_capture(id).is_err() {
                        return;
                    }
                    let _ = element("stage").unchecked_into::<HtmlElement>().focus();
                }
                let mut touches = r.pad.touches.borrow_mut();
                if down {
                    if touches.iter().any(|t| t.id == id || t.control == control) {
                        return;
                    }
                    touches.push(Touch {
                        id,
                        control,
                        x: 0.,
                        y: 0.,
                    });
                }
                let Some(index) = touches
                    .iter()
                    .position(|t| t.id == id && t.control == control)
                else {
                    return;
                };
                if down || moved {
                    let t = &mut touches[index];
                    if control >= 16 {
                        let rect = b.get_bounding_client_rect();
                        let radius = rect.width().max(1.) * 0.35;
                        let x =
                            (f64::from(e.client_x()) - rect.left() - rect.width() / 2.) / radius;
                        let y =
                            (f64::from(e.client_y()) - rect.top() - rect.height() / 2.) / radius;
                        let length = x.hypot(y).max(1.);
                        t.x = x / length;
                        t.y = y / length;
                    }
                    paint(control, Some(*t));
                } else {
                    touches.swap_remove(index);
                    paint(control, None);
                }
                drop(touches);
                r.send_pad(r.pad.touch_state());
            })?;
        }
    }
    Ok(())
}
