//! A synced passkey can be used on more than one computer. A local
//! administrator grant is scoped to one browser profile AND one pairing.
//! This cookie alone never authenticates a request or opens the input pipe.
use super::*;
use axum::http::HeaderValue;
use sha2::{Digest, Sha256};

const NAME: &str = "__Host-sunrise-input";
pub(crate) struct Browser([u8; 32]);

impl Browser {
    pub(crate) fn read(headers: &HeaderMap) -> Option<Self> {
        let mut found = None;
        for value in headers.get_all(header::COOKIE) {
            for part in value.to_str().ok()?.split(';') {
                let Some((name, value)) = part.trim().split_once('=') else {
                    continue;
                };
                if name != NAME {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                let mut bytes = [0; 32];
                hex::decode_to_slice(value, &mut bytes).ok()?;
                found = Some(Self(bytes));
            }
        }
        found
    }

    pub(super) fn issue(headers: &HeaderMap, response: &mut HeaderMap) -> Result<()> {
        let id = Self::read(headers).unwrap_or_else(|| Self(rand::random()));
        let mut cookie = HeaderValue::from_str(&format!(
            "{NAME}={}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=31536000",
            hex::encode(id.0)
        ))?;
        cookie.set_sensitive(true);
        response.append(header::SET_COOKIE, cookie);
        Ok(())
    }
}

impl Auth {
    pub(crate) fn input_binding(&self, owner: &str, browser: &Browser) -> Option<[u8; 32]> {
        let id = self.memory.lock().ok()?.check(owner).ok()?;
        // Device UUIDs are minted anew on each enrollment. A revoked
        // pairing cannot be restored by reusing its friendly name.
        Some(
            Sha256::new()
                .chain_update(b"sunrise/browser/v1\0")
                .chain_update(self.site.name.as_bytes())
                .chain_update(id.as_bytes())
                .chain_update(browser.0)
                .finalize()
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binding_needs_the_same_pairing_and_profile_and_a_live_login() -> Result<()> {
        let (_dir, auth) = super::super::tests::fixture();
        let issue = |id| -> Result<String> {
            let login = auth.memory.lock().unwrap().login(id)?;
            Ok(format!("Bearer {}", login["key"].as_str().unwrap()))
        };
        let device = Uuid::new_v4();
        let first = issue(device)?;
        let mut response = HeaderMap::new();
        Browser::issue(&HeaderMap::new(), &mut response)?;
        let raw = response[header::SET_COOKIE].to_str()?;
        assert!(raw.contains("Secure; HttpOnly; SameSite=Strict"));
        let mut request = HeaderMap::new();
        let pair = raw.split(';').next().unwrap();
        request.insert(header::COOKIE, format!("other=1; {pair}").parse()?);
        let browser = Browser::read(&request).unwrap();
        let binding = auth.input_binding(&first, &browser).unwrap();
        assert_eq!(auth.input_binding(&issue(device)?, &browser), Some(binding));
        assert_ne!(
            auth.input_binding(&first, &Browser(rand::random())),
            Some(binding)
        );
        assert_ne!(
            auth.input_binding(&issue(Uuid::new_v4())?, &browser),
            Some(binding)
        );
        assert!(auth.input_binding("not signed in", &browser).is_none());
        auth.memory.lock().unwrap().logins.remove(&first);
        assert!(auth.input_binding(&first, &browser).is_none());
        request.append(header::COOKIE, pair.parse()?);
        assert!(Browser::read(&request).is_none());
        request.insert(header::COOKIE, format!("{NAME}=abcdef").parse()?);
        assert!(Browser::read(&request).is_none());
        Ok(())
    }
}
