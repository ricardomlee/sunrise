//! WebAuthn in the real page origin. Only an opaque tab selector and the
//! playback state go into history. The bearer remains in page memory.
use super::*;
use js_sys::{Array, Function, JSON, Object, Promise, Reflect};

pub(super) fn enabled() -> bool {
    element("app").has_attribute("data-passkey")
}
fn field(id: &str) -> HtmlInputElement {
    element(id).unchecked_into()
}
fn get(obj: &JsValue, k: &str) -> JsResult<JsValue> {
    Reflect::get(obj, &k.into())
}
fn string(obj: &JsValue, k: &str) -> JsResult<String> {
    get(obj, k)?.as_string().ok_or("missing value".into())
}
fn set(obj: &JsValue, k: &str, v: &JsValue) -> JsResult<()> {
    Reflect::set(obj, &k.into(), v).map(|_| ())
}
fn func(obj: &JsValue, k: &str) -> JsResult<Function> {
    get(obj, k)?.dyn_into()
}
fn request(action: &str) -> JsResult<Object> {
    let obj = Object::new();
    set(&obj, "action", &action.into())?;
    Ok(obj)
}
async fn api(app: &App, req: &Object) -> JsResult<JsValue> {
    let body = String::from(JSON::stringify(req)?);
    let p = post("/auth", &app.key.borrow(), &body, false, None)?;
    let r: Response = JsFuture::from(p).await?.dyn_into()?;
    if !r.ok() {
        return Err(if r.status() == 401 {
            "denied"
        } else {
            "unavailable"
        }
        .into());
    }
    JsFuture::from(r.json()?).await
}

async fn verify(app: &App, start: &Object, new: bool) -> JsResult<JsValue> {
    let klass = get(&window(), "PublicKeyCredential")?;
    let parser = if new {
        "parseCreationOptionsFromJSON"
    } else {
        "parseRequestOptionsFromJSON"
    };
    let parse = func(&klass, parser).map_err(|_| JsValue::from_str("unsupported"))?;
    let first = api(app, start).await?;
    let params = Object::new();
    set(
        &params,
        "publicKey",
        &parse.call1(&klass, &get(&first, "options")?)?,
    )?;
    let manager = get(&window().navigator(), "credentials")?;
    let promise = func(&manager, if new { "create" } else { "get" })?.call1(&manager, &params)?;
    let signed = JsFuture::from(promise.dyn_into::<Promise>()?).await?;
    let finish = request("finish")?;
    set(&finish, "tx", &get(&first, "tx")?)?;
    set(
        &finish,
        "credential",
        &func(&signed, "toJSON")?.call0(&signed)?,
    )?;
    api(app, &finish).await
}

fn pairing() -> bool {
    !element("enrollment").has_attribute("hidden")
}
fn pair(open: bool) {
    show("enrollment", open);
    field("invite").set_value("");
    text(
        "action",
        if open {
            "创建通行密钥"
        } else {
            "使用通行密钥登录"
        },
    );
    text(
        "pair",
        if open {
            "返回登录"
        } else {
            "配对新设备"
        },
    );
}
pub(super) fn idle(app: &App) {
    let signed_in = !app.key.borrow().is_empty();
    show("key", false);
    show("pair", !signed_in);
    show("change", signed_in);
    show("trust", signed_in);
    management_available();
    show("device-list", false);
    text("trust-info", "");
    text("change", "退出登录");
    pair(false);
    if signed_in {
        text("action", "重新连接");
    }
}
fn busy(on: bool) {
    for id in [
        "connect",
        "pair",
        "revoke",
        "list-keys",
        "signout",
        "change",
    ] {
        if on {
            let _ = element(id).set_attribute("disabled", "");
        } else {
            let _ = element(id).remove_attribute("disabled");
        }
    }
}
fn message(err: &JsValue, register: bool) -> &'static str {
    if err.as_string().as_deref() == Some("unsupported") {
        "请用支持通行密钥的新版浏览器打开主机的 HTTPS 域名。"
    } else if register {
        "未能完成配对。请核对设备名、一次性配对码和系统验证。"
    } else {
        "验证未完成。请重试，或在新设备上先进行配对。"
    }
}
pub(super) fn remember(app: &App, session: &str) {
    let tab = app.tab.borrow();
    if tab.is_empty() {
        return;
    }
    let persist = || -> JsResult<()> {
        let state = Object::new();
        set(&state, "tab", &JsValue::from_str(&tab))?;
        set(&state, "session", &session.into())?;
        set(&state, "quality", &selected_quality().into())?;
        if let Some(choice) = element("resolution").get_attribute("data-choice") {
            set(&state, "resolution", &choice.into())?;
            set(&state, "pixels", &display::current().into())?;
            if let Some(fps) = element("stream-fps").get_attribute("data-choice") {
                set(&state, "fps", &fps.into())?;
            }
        }
        window().history()?.replace_state(&state, "")
    };
    let _ = persist();
}

pub(super) fn forget(app: &App) {
    app.tab.borrow_mut().clear();
    if let Ok(history) = window().history() {
        let _ = history.replace_state(&JsValue::NULL, "");
    }
}

fn accept_login(app: &App, result: &JsValue) -> JsResult<()> {
    let key = string(result, "key")?;
    let tab = string(result, "tab")?;
    if ![&key, &tab]
        .iter()
        .all(|s| s.len() == 48 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("invalid login response".into());
    }
    app.key.replace(key);
    app.tab.replace(tab);
    idle(app);
    Ok(())
}

pub(super) fn restore(app: &Rc<App>, state: JsValue) {
    let reload = window()
        .performance()
        .and_then(|p| string(&p.get_entries_by_type("navigation").get(0), "type").ok())
        .is_some_and(|kind| kind == "reload");
    let Ok(tab) = string(&state, "tab") else {
        return;
    };
    if !reload || tab.len() != 48 {
        forget(app);
        return;
    }
    let old = string(&state, "session").unwrap_or_default();
    let a = app.clone();
    busy(true);
    text("hint", "正在恢复本页登录…");
    spawn_local(async move {
        let restored: JsResult<()> = async {
            let req = request("resume")?;
            set(&req, "tx", &tab.into())?;
            set(&req, "target", &JsValue::from_str(&old))?;
            let reply = api(&a, &req).await?;
            accept_login(&a, &reply)
        }
        .await;
        busy(false);
        if let Err(err) = restored {
            if err.as_string().as_deref() == Some("denied") {
                forget(&a);
                text("hint", "本页登录已失效，请使用通行密钥登录。");
            } else {
                text("hint", "暂时无法恢复登录，请检查网络后刷新重试。");
            }
            return;
        }
        if old.is_empty() {
            text("hint", "已登录，点「重新连接」继续。");
            return;
        }
        if let Ok(choice) = string(&state, "resolution") {
            display::restore_choice(&choice);
            // Preserve the automatic choice across a reload, not just its
            // last measured rate. Old tabs only recorded the resolved profile.
            if let Ok(fps) = string(&state, "fps").or_else(|_| string(&state, "quality")) {
                display::restore_fps(&fps);
            }
            if let (Ok(pixels), Ok(profile)) = (string(&state, "pixels"), string(&state, "quality"))
            {
                display::resume(&pixels, &profile);
            }
        } else if let Ok(profile) = string(&state, "quality") {
            let options = quality();
            let current = options.value();
            options.set_value(&profile);
            if options.value().is_empty() {
                options.set_value(&current);
            }
        }
        // pagehide may not have delivered /stop. Only this login's exact
        // previous media id can be closed. start_peer waits for the reply.
        let _ = a.stop_session(&a.key.borrow(), &old, true, None);
        a.connect();
    });
}

pub(super) fn login(app: &Rc<App>) {
    if element("connect").has_attribute("disabled") {
        return;
    }
    let register = pairing();
    if register
        && (field("device-name").value().trim().is_empty()
            || field("invite").value().trim().len() != 32)
    {
        text("hint", "请填写设备名和主机提供的 32 位一次性配对码。");
        return;
    }
    let a = app.clone();
    busy(true);
    text("hint", "请在设备上确认通行密钥…");
    spawn_local(async move {
        let result: JsResult<()> = async {
            let req = request(if register { "pair" } else { "login" })?;
            if register {
                set(&req, "name", &field("device-name").value().into())?;
                set(&req, "code", &field("invite").value().into())?;
                field("invite").set_value("");
            }
            let response = verify(&a, &req, register).await?;
            accept_login(&a, &response)
        }
        .await;
        busy(false);
        match result {
            Ok(()) => {
                remember(&a, "");
                show("pair", false);
                a.connect();
            }
            Err(e) => text("hint", message(&e, register)),
        }
    });
}

pub(super) fn logout(app: &Rc<App>) {
    forget(app);
    app.close("已退出登录。");
    let key = app.key.take();
    let _ = post("/auth", &key, r#"{"action":"logout"}"#, false, None);
    element("trusted").set_text_content(None);
    idle(app);
}

async fn list(app: &App) -> JsResult<()> {
    let response = api(app, &request("devices")?).await?;
    let select = element("trusted");
    select.set_text_content(None);
    for device in Array::from(&get(&response, "devices")?).iter() {
        let opt = doc().create_element("option")?;
        let id = string(&device, "id")?;
        opt.set_attribute("value", &id)?;
        let suffix = if get(&device, "current")?.is_truthy() {
            " · 当前"
        } else {
            ""
        };
        opt.set_text_content(Some(&format!(
            "{} · {}{suffix}",
            string(&device, "name")?,
            &id[..8]
        )));
        select.append_child(&opt)?;
    }
    show("device-list", true);
    Ok(())
}
pub(super) fn install(app: &Rc<App>) -> JsResult<()> {
    if !enabled() {
        return Ok(());
    }
    event(&element("pair"), "click", || {
        pair(!pairing());
        text(
            "hint",
            if pairing() {
                "配对码由主机生成，10 分钟内有效。"
            } else {
                "使用此设备的通行密钥登录 Sunrise。"
            },
        );
    })?;
    let a = app.clone();
    event(&element("signout"), "click", move || logout(&a))?;
    for id in ["list-keys", "revoke"] {
        let a = app.clone();
        event(&element(id), "click", move || {
            if id == "list-keys" && !element("device-list").has_attribute("hidden") {
                show("device-list", false);
                return;
            }
            let a = a.clone();
            text("trust-info", "");
            busy(true);
            spawn_local(async move {
                let result: JsResult<()> = async {
                    if id == "revoke" {
                        let req = request("revoke")?;
                        let select =
                            element("trusted").unchecked_into::<web_sys::HtmlSelectElement>();
                        let title = select
                            .item(select.selected_index().max(0) as u32)
                            .and_then(|e| e.text_content())
                            .unwrap_or_default();
                        if !window()
                            .confirm_with_message(&format!("撤销「{title}」并断开它的连接？"))?
                        {
                            return Ok(());
                        }
                        set(&req, "target", &select.value().into())?;
                        let response = verify(&a, &req, false).await?;
                        if get(&response, "logout")?.is_truthy() {
                            logout(&a);
                            return Ok(());
                        }
                        text("trust-info", "已撤销该密钥。");
                    }
                    list(&a).await
                }
                .await;
                if result.is_err() {
                    text("trust-info", "操作未完成，请重试或重新登录。");
                }
                busy(false);
            });
        })?;
    }
    Ok(())
}
