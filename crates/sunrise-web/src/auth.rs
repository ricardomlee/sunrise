//! WebAuthn state lives on the host. Only public credentials and enrollment
//! metadata survive a restart. Login capabilities never go into page URLs.
mod browser;
pub(crate) use browser::Browser;
mod reload;
mod store;
#[cfg(test)]
mod tests;
use crate::{Host, identity::Site, public_v6::Peer};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
pub use store::cli;
use store::{Device, Store, now};
use webauthn_rs::prelude::*;

const FLOW: Duration = Duration::from_secs(90);
const SESSION: Duration = Duration::from_secs(12 * 3600);

enum Purpose {
    Register {
        id: Uuid,
        name: String,
        invite: String,
        state: PasskeyRegistration,
    },
    Login(DiscoverableAuthentication),
    Revoke {
        owner: Uuid,
        target: Uuid,
        state: PasskeyAuthentication,
    },
}
struct Pending {
    peer: IpAddr,
    until: Instant,
    purpose: Purpose,
}
struct Login {
    device: Uuid,
    until: Instant,
    reload: reload::Ticket,
}
#[derive(Default)]
struct Memory {
    pending: HashMap<String, Pending>,
    logins: HashMap<String, Login>,
    paused: Option<reload::Paused>,
}
impl Memory {
    fn prune(&mut self) {
        let t = Instant::now();
        self.pending.retain(|_, flow| flow.until > t);
        self.logins.retain(|_, s| s.until > t);
        self.prune_pause(t);
    }
    fn login(&mut self, device: Uuid) -> Result<Value> {
        ensure!(self.logins.len() < 64, "too many active sessions");
        let key = hex::encode(rand::random::<[u8; 24]>());
        let reload = reload::Ticket::new();
        let tab = reload.tab.clone();
        self.logins.insert(
            format!("Bearer {key}"),
            Login {
                device,
                until: Instant::now() + SESSION,
                reload,
            },
        );
        Ok(json!({"key":key,"tab":tab}))
    }
    fn check(&self, bearer: &str) -> Result<Uuid> {
        self.logins
            .get(bearer)
            .filter(|s| s.until > Instant::now())
            .map(|s| s.device)
            .context("not signed in")
    }
}
pub struct Auth {
    pub site: Site,
    api: Webauthn,
    memory: Mutex<Memory>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    action: String,
    tx: String,
    name: String,
    code: String,
    target: String,
    credential: Value,
}

impl Auth {
    pub fn new(site: Site, origin: &str) -> Result<Self> {
        let url = Url::parse(origin)?;
        ensure!(
            url.scheme() == "https" && url.host_str() == Some(&site.name),
            "invalid relying party"
        );
        let api = WebauthnBuilder::new(&site.name, &url)?
            .rp_name("Sunrise")
            .allow_subdomains(false)
            .allow_any_port(false)
            .timeout(FLOW)
            .build()?;
        Store::open(&site.root, |_| Ok(((), false)))?;
        Ok(Self {
            api,
            site,
            memory: Mutex::default(),
        })
    }
    pub fn authorized(&self, bearer: &str) -> bool {
        self.memory.lock().is_ok_and(|m| m.check(bearer).is_ok())
    }
    // Local revocations invalidate all sessions of the credential, including
    // the current video and input lease. Never perform disk I/O per frame.
    pub fn refresh(&self) {
        if let Ok(mut m) = self.memory.lock() {
            m.prune();
            if !m.logins.is_empty() {
                let ids = Store::open(&self.site.root, |db| {
                    Ok((db.devices.iter().map(|d| d.id).collect::<Vec<_>>(), false))
                });
                match ids {
                    Ok(ids) => m.logins.retain(|_, s| ids.contains(&s.device)),
                    Err(e)
                        if matches!(
                            e.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        ) => {}
                    Err(_) => m.logins.clear(),
                }
            }
            m.prune_pause(Instant::now());
        }
    }
    fn dispatch(&self, peer: IpAddr, bearer: &str, req: Request) -> Result<Value> {
        let mut m = self
            .memory
            .lock()
            .map_err(|_| anyhow::anyhow!("session store unavailable"))?;
        m.prune();
        if req.action == "logout" {
            m.logins.remove(bearer);
            m.prune_pause(Instant::now());
            return Ok(json!({}));
        }
        if req.action == "finish" {
            let flow = m.pending.remove(&req.tx).context("unknown challenge")?;
            ensure!(flow.peer == peer, "address changed");
            return self.finish(&mut m, bearer, flow.purpose, req.credential);
        }
        if req.action == "devices" {
            let id = m.check(bearer)?;
            return Store::open(&self.site.root, |db| {
                ensure!(db.devices.iter().any(|d| d.id == id), "revoked");
                let list = db
                    .devices
                    .iter()
                    .map(|d| {
                        json!({
                            "id":d.id, "name":d.name, "current":d.id==id,
                            "last":d.last_used, "created":d.created
                        })
                    })
                    .collect::<Vec<_>>();
                Ok((json!({"devices":list}), false))
            });
        }
        ensure!(
            m.pending.len() < 128 && m.pending.values().filter(|f| f.peer == peer).count() < 12,
            "too many sign in requests"
        );
        let (purpose, options) = match req.action.as_str() {
            "pair" => {
                let name = req.name.trim().to_owned();
                ensure!(
                    (1..=32).contains(&name.chars().count())
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || " ._()-".contains(c)),
                    "invalid name"
                );
                let invite = store::digest(&req.code);
                let excluded = Store::open(&self.site.root, |db| {
                    ensure!(
                        db.valid(&invite) && db.devices.len() < 32,
                        "invalid invitation"
                    );
                    Ok((
                        db.devices.iter().map(|d| d.key.cred_id().clone()).collect(),
                        false,
                    ))
                })?;
                let id = Uuid::from_bytes(rand::random());
                let (opts, state) =
                    self.api
                        .start_passkey_registration(id, &name, &name, Some(excluded))?;
                let mut options = serde_json::to_value(opts)?;
                let selection = &mut options["publicKey"]["authenticatorSelection"];
                selection["residentKey"] = json!("required");
                selection["requireResidentKey"] = json!(true);
                (
                    Purpose::Register {
                        id,
                        name,
                        invite,
                        state,
                    },
                    options,
                )
            }
            "login" => {
                let (opts, state) = self.api.start_discoverable_authentication()?;
                (Purpose::Login(state), serde_json::to_value(opts)?)
            }
            "revoke" => {
                let owner = m.check(bearer)?;
                let target = req.target.parse::<Uuid>()?;
                let (opts, state) = Store::open(&self.site.root, |db| {
                    ensure!(db.devices.iter().any(|d| d.id == target), "unknown target");
                    let d = db
                        .devices
                        .iter()
                        .find(|d| d.id == owner)
                        .context("revoked")?;
                    Ok((
                        self.api
                            .start_passkey_authentication(std::slice::from_ref(&d.key))?,
                        false,
                    ))
                })?;
                (
                    Purpose::Revoke {
                        owner,
                        target,
                        state,
                    },
                    serde_json::to_value(opts)?,
                )
            }
            _ => anyhow::bail!("unknown operation"),
        };
        let tx = hex::encode(rand::random::<[u8; 24]>());
        m.pending.insert(
            tx.clone(),
            Pending {
                peer,
                until: Instant::now() + FLOW,
                purpose,
            },
        );
        Ok(json!({"tx":tx,"options":options["publicKey"]}))
    }
    fn finish(&self, m: &mut Memory, bearer: &str, purpose: Purpose, raw: Value) -> Result<Value> {
        match purpose {
            Purpose::Register {
                id,
                name,
                invite,
                state,
            } => {
                let key = self
                    .api
                    .finish_passkey_registration(&serde_json::from_value(raw)?, &state)?;
                Store::open(&self.site.root, |db| {
                    ensure!(
                        db.valid(&invite)
                            && db.devices.len() < 32
                            && !db
                                .devices
                                .iter()
                                .any(|d| d.key.cred_id() == key.cred_id() || d.id == id),
                        "invitation used"
                    );
                    db.invitation = None;
                    db.devices.push(Device {
                        id,
                        key,
                        name,
                        created: now(),
                        last_used: now(),
                        counter: 0,
                    });
                    Ok(((), true))
                })?;
                m.login(id)
            }
            Purpose::Login(state) => {
                let assertion: PublicKeyCredential = serde_json::from_value(raw)?;
                let (id, cred) = self.api.identify_discoverable_authentication(&assertion)?;
                Store::open(&self.site.root, |db| {
                    let d = db
                        .devices
                        .iter_mut()
                        .find(|d| d.id == id && d.key.cred_id().as_slice() == cred)
                        .context("revoked")?;
                    let result = self
                        .api
                        .finish_discoverable_authentication_v2(&assertion, state, &d.key)?;
                    d.record(&result)?;
                    Ok(((), true))
                })?;
                m.login(id)
            }
            Purpose::Revoke {
                owner,
                target,
                state,
            } => {
                ensure!(m.check(bearer)? == owner, "changed account");
                let result = self
                    .api
                    .finish_passkey_authentication(&serde_json::from_value(raw)?, &state)?;
                Store::open(&self.site.root, |db| {
                    db.devices
                        .iter_mut()
                        .find(|d| d.id == owner)
                        .context("revoked")?
                        .record(&result)?;
                    db.revoke(target)?;
                    Ok(((), true))
                })?;
                m.logins.retain(|_, s| s.device != target);
                m.prune_pause(Instant::now());
                Ok(json!({"logout":owner==target}))
            }
        }
    }
}

impl Device {
    fn record(&mut self, result: &AuthenticationResult) -> Result<()> {
        ensure!(
            result.user_verified() && result.cred_id() == self.key.cred_id(),
            "verification failed"
        );
        ensure!(
            (self.counter == 0 && result.counter() == 0) || result.counter() > self.counter,
            "non-increasing signature counter"
        );
        self.counter = result.counter();
        self.key
            .update_credential(result)
            .context("wrong credential")?;
        self.last_used = now();
        Ok(())
    }
}

pub async fn handle(
    State(host): State<Arc<Host>>,
    peer: Option<Extension<Peer>>,
    h: HeaderMap,
    Json(req): Json<Request>,
) -> Result<(HeaderMap, Json<Value>), StatusCode> {
    if host.auth.is_none() {
        return Err(StatusCode::NOT_FOUND);
    }
    if h.get(header::ORIGIN).map(|v| v.as_bytes()) != Some(host.origin.as_bytes()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let peer = peer.ok_or(StatusCode::FORBIDDEN)?.0.0;
    let bearer = crate::bearer(&h).to_owned();
    tokio::task::spawn_blocking(move || {
        let (mut headers, body) = host
            .auth
            .as_ref()
            .unwrap()
            .response(peer, &bearer, req, &h)?;
        if host.admin_password && body.0["key"].is_string() {
            Browser::issue(&h, &mut headers)?;
        }
        Ok::<_, anyhow::Error>((headers, body))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::UNAUTHORIZED)
}
