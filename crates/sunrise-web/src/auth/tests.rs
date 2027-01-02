use super::*;
use std::net::Ipv6Addr;

pub(super) fn fixture() -> (tempfile::TempDir, Auth) {
    let dir = tempfile::tempdir().unwrap();
    let site = Site {
        name: "desk.example".into(),
        root: dir.path().into(),
    };
    let auth = Auth::new(site, "https://desk.example:48443").unwrap();
    (dir, auth)
}

fn request(action: &str) -> Request {
    Request {
        action: action.into(),
        ..Default::default()
    }
}

#[test]
fn no_unauthenticated_enrollment_and_no_challenge_replay() -> Result<()> {
    let (_tmp, a) = fixture();
    let peer = Ipv6Addr::LOCALHOST.into();
    for action in ["pair", "devices", "revoke", "finish"] {
        assert!(a.dispatch(peer, "", request(action)).is_err());
    }
    let login = a.dispatch(peer, "", request("login"))?;
    assert_eq!(login["options"]["rpId"], "desk.example");
    assert_eq!(login["options"]["userVerification"], "required");
    let tx = login["tx"].as_str().unwrap().to_owned();
    let mut finish = request("finish");
    finish.tx = tx.clone();
    assert!(a.dispatch(peer, "", finish).is_err());
    assert!(!a.memory.lock().unwrap().pending.contains_key(&tx));
    assert!(!a.authorized("Bearer demo"));
    Ok(())
}

#[test]
fn local_invitation_replacement_expiry_and_reserved_origin() -> Result<()> {
    let (tmp, a) = fixture();
    let first = Store::open(tmp.path(), |db| Ok((db.invite(), true)))?;
    let second = Store::open(tmp.path(), |db| Ok((db.invite(), true)))?;
    let pair = |code: &str| {
        a.dispatch(
            Ipv6Addr::LOCALHOST.into(),
            "",
            Request {
                name: "Living Room".into(),
                code: code.into(),
                ..request("pair")
            },
        )
    };
    assert!(pair(&first).is_err());
    let start = pair(&second)?;
    assert_eq!(start["options"]["rp"]["id"], "desk.example");
    assert_eq!(
        start["options"]["authenticatorSelection"]["residentKey"],
        "required"
    );
    assert_eq!(
        start["options"]["authenticatorSelection"]["userVerification"],
        "required"
    );
    Store::open(tmp.path(), |db| {
        db.invitation.as_mut().unwrap().until = now() - 1;
        Ok(((), true))
    })?;
    assert!(pair(&second).is_err());
    assert!(!std::fs::read_to_string(tmp.path().join("devices.json"))?.contains(&second));
    assert!(Auth::new(a.site.clone(), "https://other.example:48443").is_err());
    assert!(Auth::new(a.site, "http://desk.example:48443").is_err());
    Ok(())
}

#[test]
fn no_session_survives_expiry_logout_or_missing_credentials() -> Result<()> {
    let (_tmp, a) = fixture();
    let login = || {
        let result = a.memory.lock().unwrap().login(Uuid::nil()).unwrap();
        format!("Bearer {}", result["key"].as_str().unwrap())
    };
    let token = login();
    assert!(a.authorized(&token));
    a.memory
        .lock()
        .unwrap()
        .logins
        .get_mut(&token)
        .unwrap()
        .until = Instant::now();
    assert!(!a.authorized(&token));
    let token = login();
    a.dispatch(Ipv6Addr::LOCALHOST.into(), &token, request("logout"))?;
    assert!(!a.authorized(&token));
    let token = login();
    a.refresh();
    assert!(!a.authorized(&token));
    Ok(())
}
