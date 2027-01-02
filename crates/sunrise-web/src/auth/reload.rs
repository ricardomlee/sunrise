//! A page reload needs both its history entry and a separate HttpOnly
//! cookie. Neither is accepted by the media or input endpoints.
use super::*;
use crate::controls::broker::Lease;
use axum::http::HeaderValue;

pub(super) struct Ticket {
    pub(super) tab: String,
    cookie: String,
    previous: Option<String>,
}

impl Ticket {
    pub(super) fn new() -> Self {
        let tab = hex::encode(rand::random::<[u8; 24]>());
        let secret = hex::encode(rand::random::<[u8; 32]>());
        // A distinct cookie per login lets two tabs sign out independently.
        // Only a prefix of the history selector goes into the cookie name.
        let cookie = format!("__Host-sunrise-{}={secret}", &tab[..16]);
        Self {
            tab,
            cookie,
            previous: None,
        }
    }

    fn header(&self, clear: bool) -> Result<HeaderValue> {
        let value = if clear {
            self.cookie.split_once('=').unwrap().0.to_owned() + "="
        } else {
            self.cookie.clone()
        };
        let age = if clear { 0 } else { SESSION.as_secs() };
        let mut header = HeaderValue::from_str(&format!(
            "{value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={age}"
        ))?;
        header.set_sensitive(true);
        Ok(header)
    }

    fn matches(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|s| s.split(';'))
            .any(|pair| pair.trim() == self.cookie)
    }
}

// There is only one desktop and one local worker. No pressed inputs or
// passwords are retained. The paused worker checks its own original deadline,
// foreground, console, output and verifier again when the user clicks.
pub(crate) struct Paused {
    owner: String,
    session: String,
    pub(crate) until: Instant,
    pub(crate) admin: Option<Lease>,
}

impl Memory {
    pub(super) fn prune_pause(&mut self, now: Instant) {
        self.paused
            .take_if(|p| p.until <= now || !self.logins.contains_key(&p.owner));
    }

    fn resume(&mut self, req: &Request, headers: &HeaderMap) -> Result<Value> {
        self.prune();
        ensure!(
            req.target.is_empty()
                || (req.target.len() == 32 && req.target.bytes().all(|b| b.is_ascii_hexdigit())),
            "invalid media session"
        );
        let (owner, login) = self
            .logins
            .iter_mut()
            .find(|(_, l)| l.reload.tab == req.tx && l.reload.matches(headers))
            .context("no matching browser login")?;
        login.reload.previous = (!req.target.is_empty()).then(|| req.target.clone());
        // This is the existing login. Do not extend its lifetime or allocate
        // another of the 64 login slots on each reload.
        Ok(
            json!({"key":owner.strip_prefix("Bearer ").context("invalid login")?, "tab":login.reload.tab}),
        )
    }
}

impl Auth {
    pub(super) fn response(
        &self,
        peer: IpAddr,
        bearer: &str,
        req: Request,
        headers: &HeaderMap,
    ) -> Result<(HeaderMap, Json<Value>)> {
        let mut response = HeaderMap::new();
        if req.action == "resume" {
            let mut m = self
                .memory
                .lock()
                .map_err(|_| anyhow::anyhow!("login store unavailable"))?;
            let body = m.resume(&req, headers)?;
            return Ok((response, Json(body)));
        }
        let logout = req.action == "logout";
        let remove = if logout || req.action == "finish" {
            self.memory
                .lock()
                .ok()
                .and_then(|m| m.logins.get(bearer)?.reload.header(true).ok())
        } else {
            None
        };
        let body = self.dispatch(peer, bearer, req)?;
        if let Some(key) = body["key"].as_str() {
            let m = self
                .memory
                .lock()
                .map_err(|_| anyhow::anyhow!("login store unavailable"))?;
            let login = m
                .logins
                .get(&format!("Bearer {key}"))
                .context("missing login")?;
            response.insert(header::SET_COOKIE, login.reload.header(false)?);
        } else if (logout || body["logout"] == true)
            && let Some(clear) = remove
        {
            response.insert(header::SET_COOKIE, clear);
        }
        Ok((response, Json(body)))
    }

    pub(crate) fn pause_input(
        &self,
        owner: &str,
        session: &str,
        until: Instant,
        admin: Option<Lease>,
    ) {
        if let Ok(mut m) = self.memory.lock()
            && m.check(owner).is_ok()
            && until > Instant::now()
        {
            m.paused = Some(Paused {
                owner: owner.into(),
                session: session.into(),
                until,
                admin,
            });
        }
    }

    pub(crate) fn take_input(&self, owner: &str) -> Option<Paused> {
        let mut m = self.memory.lock().ok()?;
        m.prune();
        let previous = m.logins.get_mut(owner)?.reload.previous.take();
        // A different viewer must never inherit a grant or wait for the
        // previous owner's paused worker to time out.
        m.paused
            .take()
            .filter(|p| p.owner == owner && Some(&p.session) == previous.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    fn issue(auth: &Auth) -> Result<(String, HeaderMap, Request)> {
        let mut m = auth.memory.lock().unwrap();
        let login = m.login(Uuid::new_v4())?;
        let owner = format!("Bearer {}", login["key"].as_str().unwrap());
        let reload = &m.logins[&owner].reload;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("unrelated=1; {}; extra=x", reload.cookie).parse()?,
        );
        let req = Request {
            action: "resume".into(),
            target: hex::encode(rand::random::<[u8; 16]>()),
            tx: reload.tab.clone(),
            ..Default::default()
        };
        Ok((owner, headers, req))
    }

    #[test]
    fn cookie_and_tab_are_both_required_and_reloads_do_not_renew() -> Result<()> {
        let (_tmp, a) = super::super::tests::fixture();
        let (owner, h, r) = issue(&a)?;
        let (_, other, _) = issue(&a)?;
        let mut m = a.memory.lock().unwrap();
        let original = m.logins[&owner].until;
        assert!(m.resume(&r, &HeaderMap::new()).is_err());
        assert!(m.resume(&r, &other).is_err());
        assert!(m.resume(&Request::default(), &h).is_err());
        for _ in 0..75 {
            assert!(m.resume(&r, &h).is_ok());
        }
        assert_eq!(m.logins.len(), 2);
        assert_eq!(m.logins[&owner].until, original);
        m.logins.get_mut(&owner).unwrap().until = Instant::now();
        assert!(m.resume(&r, &h).is_err());
        Ok(())
    }

    #[test]
    fn paused_input_can_only_follow_its_exact_session_once() -> Result<()> {
        let (_tmp, a) = super::super::tests::fixture();
        let (owner, h, r) = issue(&a)?;
        let (other, oh, mut or) = issue(&a)?;
        let until = Instant::now() + crate::controls::PAUSE_LIMIT;
        a.pause_input(&owner, &r.target, until, None);
        assert!(a.take_input(&owner).is_none());
        a.pause_input(&owner, &r.target, until, None);
        or.target.clone_from(&r.target);
        a.memory.lock().unwrap().resume(&or, &oh)?;
        assert!(a.take_input(&other).is_none());
        a.pause_input(&owner, "wrong stream", until, None);
        a.memory.lock().unwrap().resume(&r, &h)?;
        assert!(a.take_input(&owner).is_none());
        a.pause_input(&owner, &r.target, until, None);
        a.memory.lock().unwrap().resume(&r, &h)?;
        assert_eq!(a.take_input(&owner).unwrap().until, until);
        assert!(a.take_input(&owner).is_none());
        a.pause_input(&owner, &r.target, Instant::now(), None);
        a.memory.lock().unwrap().resume(&r, &h)?;
        assert!(a.take_input(&owner).is_none());
        a.pause_input(&owner, &r.target, until, None);
        let logout = Request {
            action: "logout".into(),
            ..Default::default()
        };
        let (reply, _) = a.response(Ipv6Addr::LOCALHOST.into(), &owner, logout, &h)?;
        assert!(reply[header::SET_COOKIE].to_str()?.contains("Max-Age=0"));
        assert!(a.memory.lock().unwrap().paused.is_none());
        assert!(a.memory.lock().unwrap().resume(&r, &h).is_err());
        Ok(())
    }

    #[cfg(all(windows, feature = "native-nvenc"))]
    #[test]
    #[ignore = "requires local administrator and the unlocked, idle Sunrise VDD"]
    fn desktop_reload_keeps_only_the_paused_worker() -> Result<()> {
        crate::controls::initialize_input_tests();
        let (tmp, a) = super::super::tests::fixture();
        let (owner, h, mut r) = issue(&a)?;
        let path = tmp.path().join("test.phc");
        let mut grant = Lease::test_grant(&path, &hex::encode(rand::random::<[u8; 16]>()))?;
        assert!(grant.pause());
        let until = Instant::now() + crate::controls::PAUSE_LIMIT;
        for _ in 0..3 {
            a.pause_input(&owner, &r.target, until, Some(grant));
            a.memory.lock().unwrap().resume(&r, &h)?;
            let previous = a.take_input(&owner).unwrap();
            assert_eq!(previous.until, until);
            grant = previous.admin.unwrap();
            r.target = hex::encode(rand::random::<[u8; 16]>());
        }
        assert!(grant.resume());
        assert!(grant.heartbeat());
        assert!(grant.pause());
        a.pause_input(
            &owner,
            &r.target,
            Instant::now() + crate::controls::PAUSE_LIMIT,
            Some(grant),
        );
        a.memory.lock().unwrap().resume(&r, &h)?;
        std::fs::remove_file(&path)?;
        assert!(!a.take_input(&owner).unwrap().admin.unwrap().resume());
        Ok(())
    }
}
