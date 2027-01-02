//! Desktop-only shortcuts. Keyboard Lock requires an explicit action inside
//! page fullscreen. Never capture keys in the connection form or settings.
use super::{companion::Remote, *};
use js_sys::{Function, Promise, Reflect};
use std::collections::HashSet;
use web_sys::{HtmlElement, KeyboardEvent};

#[derive(Default)]
pub(super) struct Keyboard {
    down: RefCell<HashSet<String>>,
    pending: Cell<bool>,
    locked: Cell<bool>,
    epoch: Cell<u32>,
}

fn api() -> Option<JsValue> {
    Reflect::get(&window().navigator(), &"keyboard".into())
        .ok()
        .filter(|v| v.is_object())
}

fn method(obj: &JsValue, name: &str) -> JsResult<Function> {
    Reflect::get(obj, &name.into())?.dyn_into()
}

fn unlock() {
    if let Some(api) = api() {
        let _ = method(&api, "unlock").and_then(|f| f.call0(&api));
    }
}

fn focus() {
    let _ = element("stage").unchecked_ref::<HtmlElement>().focus();
}

fn fullscreen() -> bool {
    doc().fullscreen_element() == Some(element("stage"))
}

impl Keyboard {
    pub(super) fn captured(&self) -> bool {
        self.locked.get()
    }

    fn update(&self) {
        let supported =
            api().is_some_and(|k| method(&k, "lock").is_ok() && method(&k, "unlock").is_ok());
        let on = self.captured();
        show("key-capture", supported && fullscreen());
        text(
            "key-capture",
            if on {
                "停止捕获快捷键"
            } else if self.pending.get() {
                "等待浏览器授权…"
            } else {
                "捕获快捷键"
            },
        );
        let _ =
            element("key-capture").set_attribute("aria-pressed", if on { "true" } else { "false" });
        text(
            "key-help",
            if on {
                "Esc 发给主机。按 Shift + Esc 释放控制。部分系统快捷键仍由本机处理。"
            } else if !supported {
                "此浏览器不支持键盘锁。可点上方按键发送。Esc 暂停，Shift + Esc 退出。"
            } else if !fullscreen() {
                "全屏时可捕获快捷键。Esc 暂停，Shift + Esc 退出。"
            } else {
                "捕获后 Esc 发给主机，按 Shift + Esc 释放控制。"
            },
        );
    }

    pub(super) fn panel(&self, open: bool) {
        if open {
            self.update();
        }
        show("keys-panel", open);
        let _ = element("keys").set_attribute("aria-expanded", if open { "true" } else { "false" });
    }

    fn reset(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        let pending = self.pending.replace(false);
        if self.locked.replace(false) || pending {
            unlock();
        }
    }

    pub(super) fn stop(&self) {
        self.reset();
        self.down.borrow_mut().clear();
        self.panel(false);
        show("keys", false);
    }

    pub(super) fn handle(&self, remote: &Remote, e: KeyboardEvent, down: bool) {
        let code = e.code();
        if down && code == "Escape" && (!self.captured() || e.shift_key()) {
            e.prevent_default();
            if e.shift_key() {
                remote.release();
            } else {
                remote.pause();
            }
            return;
        }
        // Keep OS accelerators local by default. A modifier pressed after
        // a game key must never eat that key's release.
        if down && !self.captured() && (e.meta_key() || code.starts_with("Meta")) {
            return;
        }
        if code.is_empty() || code == "Unidentified" {
            if down && !e.repeat() {
                remote.notify("浏览器未提供实体键码。可用「输入」发送常用快捷键。");
            }
            return;
        }
        if down {
            self.down.borrow_mut().insert(code.clone());
        } else if !self.down.borrow_mut().remove(&code) {
            return;
        }
        e.prevent_default();
        remote.action(&format!("key {code} {}", u8::from(down)));
    }

    fn chord(&self, remote: &Remote, keys: &[&str]) {
        // Do not turn the remote shortcut into another command by
        // combining it with a modifier that the user has held down.
        if !self.down.borrow().is_empty() {
            remote.notify("请先松开键盘上的按键，再发送快捷键。");
            return;
        }
        for key in keys {
            remote.action(&format!("key {key} 1"));
        }
        for key in keys.iter().rev() {
            remote.action(&format!("key {key} 0"));
        }
        self.panel(false);
    }
}

fn capture(remote: Rc<Remote>) {
    let k = &remote.keyboard;
    if !fullscreen() || k.pending.get() {
        return;
    }
    if !k.down.borrow().is_empty() {
        remote.notify("请先松开键盘上的按键。");
        return;
    }
    if k.captured() {
        k.reset();
        k.update();
        return;
    }
    let Some(api) = api() else { return };
    let request = method(&api, "lock")
        .and_then(|f| f.call0(&api))
        .and_then(|v| v.dyn_into::<Promise>());
    let Ok(promise) = request else {
        remote.notify("浏览器未允许捕获快捷键，可使用屏幕按键。");
        return;
    };
    k.pending.set(true);
    k.update();
    let epoch = k.epoch.get();
    spawn_local(async move {
        let success = JsFuture::from(promise).await.is_ok();
        let k = &remote.keyboard;
        if epoch != k.epoch.get() {
            if success && !k.captured() && !k.pending.get() {
                unlock();
            }
            return;
        }
        k.pending.set(false);
        if !remote.controlling.get() || !fullscreen() || doc().hidden() {
            if success {
                unlock();
            }
            return;
        }
        k.locked.set(success);
        k.update();
        if success {
            k.panel(false);
            remote.notify("已捕获快捷键 · Esc 发给主机 · Shift + Esc 释放控制");
        } else {
            remote.notify("浏览器未允许捕获快捷键，可使用屏幕按键。");
        }
        focus();
    });
}

pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    for (id, keys) in [
        ("keys", &[][..]),
        ("key-capture", &[]),
        ("key-esc", &["Escape"]),
        ("key-tab", &["Tab"]),
        ("key-win", &["MetaLeft"]),
        ("key-switch", &["AltLeft", "Tab"]),
        ("key-show", &["MetaLeft", "KeyD"]),
        ("key-full", &["AltLeft", "Enter"]),
        ("key-f11", &["F11"]),
    ] {
        let r = app.remote.clone();
        event(&element(id), "click", move || {
            if !r.controlling.get() || !r.desktop.get() || doc().hidden() || r.locked.get() {
                return;
            }
            focus();
            match id {
                "keys" => r
                    .keyboard
                    .panel(element("keys-panel").has_attribute("hidden")),
                "key-capture" => capture(r.clone()),
                _ => r.keyboard.chord(&r, keys),
            }
        })?;
    }
    Ok(())
}
