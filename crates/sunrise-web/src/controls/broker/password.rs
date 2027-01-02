//! Only the elevated worker opens the password file. The web host relays
//! a candidate for one grant and cannot select or replace the verifier.
use anyhow::{Context, Result, ensure};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) const MAX_BYTES: usize = 96;
const ATTEMPTS: u8 = 5;
const COOLDOWN: Duration = Duration::from_secs(30);

fn valid(candidate: &[u8]) -> bool {
    candidate.len() <= MAX_BYTES
        && std::str::from_utf8(candidate)
            .is_ok_and(|s| s.trim().chars().count() >= 6 && !s.chars().any(char::is_control))
}

pub(super) fn set(path: &Path) -> Result<()> {
    super::pipe::require_level(true)?;
    let input = std::io::stdin();
    ensure!(!input.is_terminal(), "use the local password dialog");
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_BYTES + 1));
    input
        .lock()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    save(path, &bytes)
}

pub(super) fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(valid(bytes), "invalid password length or characters");
    ensure!(path.is_absolute(), "expected an absolute path");
    let hash: PasswordHash = Argon2::default().hash_password(bytes)?;
    // The setup tool creates an administrator-only directory beforehand.
    // Replace in that directory so readers always see a complete record.
    let mut pending = tempfile::NamedTempFile::new_in(path.parent().context("missing directory")?)?;
    pending.write_all(hash.to_string().as_bytes())?;
    pending.as_file().sync_all()?;
    pending.persist(path)?;
    Ok(())
}

fn load(path: &Path) -> Result<PasswordHash> {
    let mut record = String::new();
    File::open(path)?.take(257).read_to_string(&mut record)?;
    // Bound all costs before verification, even with a malformed file.
    ensure!(
        record.len() <= 256 && record.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "unsupported administrator verifier"
    );
    let hash = PasswordHash::new(&record)?;
    ensure!(
        hash.salt.as_ref().is_some_and(|s| s.len() >= 16)
            && hash.hash.as_ref().is_some_and(|h| h.len() == 32),
        "invalid administrator verifier"
    );
    Ok(hash)
}

pub(super) struct Password {
    path: PathBuf,
    current: PasswordHash,
    failures: u8,
    blocked_until: Option<Instant>,
}

impl Password {
    pub(super) fn open(path: PathBuf) -> Result<Self> {
        ensure!(path.is_absolute(), "expected an absolute path");
        Ok(Self {
            current: load(&path)?,
            path,
            failures: 0,
            blocked_until: None,
        })
    }

    // Called on each heartbeat and before resuming a paused grant. No
    // filesystem or password hashing work in the keyboard/mouse event path.
    pub(super) fn unchanged(&self) -> bool {
        load(&self.path).is_ok_and(|hash| hash == self.current)
    }

    // Only this worker chooses the path. The public host never sees the
    // verifier or the on-disk tags. Even resetting to the same password
    // changes its salt and invalidates all previous browser approvals.
    fn browsers(&self) -> Result<(PathBuf, Vec<String>)> {
        let mut file = self.path.as_os_str().to_owned();
        file.push(".browsers");
        let path = PathBuf::from(file);
        let mut raw = Vec::new();
        match File::open(&path) {
            Ok(file) => {
                file.take(8193).read_to_end(&mut raw)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((path, vec![])),
            Err(e) => return Err(e.into()),
        }
        ensure!(raw.len() <= 8192, "oversized browser approval list");
        let list: Vec<String> = serde_json::from_slice(&raw)?;
        ensure!(
            list.len() <= 64
                && list
                    .iter()
                    .all(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())),
            "invalid browser approval list"
        );
        Ok((path, list))
    }

    fn tag(&self, binding: &[u8; 32]) -> String {
        let record = Zeroizing::new(self.current.to_string());
        hex::encode(
            Sha256::new()
                .chain_update(b"sunrise/approval/v1\0")
                .chain_update(record.as_bytes())
                .chain_update(binding)
                .finalize(),
        )
    }

    pub(super) fn trusted(&self, binding: &[u8; 32]) -> Result<bool> {
        Ok(self.unchanged() && self.browsers()?.1.contains(&self.tag(binding)))
    }

    pub(super) fn set_trusted(&self, binding: &[u8; 32], approved: bool) -> Result<()> {
        ensure!(self.unchanged(), "verifier changed");
        let (path, mut list) = self.browsers()?;
        let tag = self.tag(binding);
        list.retain(|item| item != &tag);
        if approved {
            if list.len() == 64 {
                list.remove(0);
            }
            list.push(tag);
        }
        let mut file =
            tempfile::NamedTempFile::new_in(path.parent().context("missing directory")?)?;
        serde_json::to_writer(&mut file, &list)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    pub(super) fn retry_after(&self, now: Instant) -> Option<u8> {
        let delay = self.blocked_until?.checked_duration_since(now)?;
        (!delay.is_zero()).then(|| delay.as_secs_f64().ceil() as u8)
    }

    pub(super) fn verify(&mut self, candidate: &[u8], now: Instant) -> Result<bool> {
        let latest = load(&self.path)?;
        if latest != self.current {
            self.current = latest;
            self.failures = 0;
            self.blocked_until = None;
        }
        if self.blocked_until.is_some_and(|until| now < until) || !valid(candidate) {
            return Ok(false);
        }
        // This counter belongs to the worker, not a socket or browser.
        if Argon2::default()
            .verify_password(candidate, &self.current)
            .is_ok()
        {
            self.failures = 0;
            self.blocked_until = None;
            return Ok(true);
        }
        self.failures += 1;
        if self.failures >= ATTEMPTS {
            self.failures = 0;
            self.blocked_until = Some(now + COOLDOWN);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_browser_is_scoped_revocable_and_bound_to_verifier() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("fixture.phc");
        save(&path, b"fixture only")?;
        let pass = Password::open(path.clone())?;
        let first = [1; 32];
        let other = [2; 32];
        assert!(!pass.trusted(&first)?);
        pass.set_trusted(&first, true)?;
        let pass = Password::open(path.clone())?;
        assert!(pass.trusted(&first)? && !pass.trusted(&other)?);
        let raw = std::fs::read_to_string(pass.browsers()?.0)?;
        assert!(!raw.contains(&hex::encode(first)) && !raw.contains("argon2"));
        pass.set_trusted(&other, true)?;
        pass.set_trusted(&first, false)?;
        assert!(!pass.trusted(&first)? && pass.trusted(&other)?);
        save(&path, b"fixture only")?;
        assert!(!pass.trusted(&other)?);
        let pass = Password::open(path)?;
        assert!(!pass.trusted(&other)?);
        std::fs::write(pass.browsers()?.0, b"not json")?;
        assert!(pass.trusted(&other).is_err());
        Ok(())
    }

    #[test]
    fn local_password_persists_rotates_and_fails_closed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("admin.phc");
        let now = Instant::now();
        let first = "临时测试口令".as_bytes();
        let second = b"new 42";
        assert!(Password::open(path.clone()).is_err());
        save(&path, first)?;
        let mut worker = Password::open(path.clone())?;
        assert!(worker.verify(first, now)?);
        assert!(Password::open(path.clone())?.verify(first, now)?);
        assert!(worker.unchanged());
        for invalid in [
            b"short".as_slice(),
            b"      ",
            b"123456\n",
            &[b'x'; MAX_BYTES + 1],
        ] {
            assert!(save(&path, invalid).is_err());
        }
        assert!(worker.unchanged());
        save(&path, first)?;
        assert!(!worker.unchanged(), "fresh salt even on reuse");
        save(&path, second)?;
        assert!(!worker.verify(first, now)?);
        assert!(worker.verify(second, now)?);
        assert!(worker.unchanged());
        std::fs::write(&path, "$argon2id$v=19$m=99999999,t=2,p=1$bad")?;
        assert!(!worker.unchanged());
        assert!(worker.verify(second, now).is_err());
        std::fs::remove_file(&path)?;
        assert!(worker.verify(second, now).is_err());
        Ok(())
    }

    #[test]
    fn grants_share_a_cooldown_until_expiry_or_local_reset() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("admin.phc");
        let now = Instant::now();
        save(&path, b"123456")?;
        let mut worker = Password::open(path.clone())?;
        for round in 0..2 {
            let start = now + COOLDOWN * round;
            for _ in 0..ATTEMPTS {
                assert!(!worker.verify(b"654321", start)?);
            }
            assert_eq!(worker.retry_after(start), Some(30));
            assert_eq!(
                worker.retry_after(start + Duration::from_millis(29_999)),
                Some(1)
            );
            assert_eq!(worker.retry_after(start + COOLDOWN), None);
            assert!(!worker.verify(b"123456", start + COOLDOWN - Duration::from_millis(1))?);
            if round == 0 {
                assert!(worker.verify(b"123456", start + COOLDOWN)?);
            } else {
                save(&path, b"reset!")?;
                assert!(worker.verify(b"reset!", start)?);
            }
        }
        Ok(())
    }
}
