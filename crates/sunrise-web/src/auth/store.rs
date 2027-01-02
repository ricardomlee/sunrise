//! Only a local operator can issue enrollment invitations. All state
//! changes, including local CLI revocation, share one short file lock.
use super::*;
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

#[derive(Serialize, Deserialize)]
pub(super) struct Device {
    pub id: Uuid,
    pub name: String,
    pub key: Passkey,
    pub counter: u32,
    pub created: i64,
    pub last_used: i64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Invitation {
    pub digest: String,
    pub until: i64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Store {
    pub invitation: Option<Invitation>,
    pub devices: Vec<Device>,
}

pub(super) fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

pub(super) fn digest(code: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(code.trim().as_bytes()))
}

impl Store {
    pub fn open<T>(root: &Path, f: impl FnOnce(&mut Self) -> Result<(T, bool)>) -> Result<T> {
        fs::create_dir_all(root)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("devices.lock"))?;
        lock.try_lock().context("device store busy")?;
        let path = root.join("devices.json");
        let mut db: Self = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw).context("invalid trusted device store")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        let (result, changed) = f(&mut db)?;
        if changed {
            let mut temp = tempfile::NamedTempFile::new_in(root)?;
            temp.write_all(&serde_json::to_vec(&db)?)?;
            temp.as_file().sync_all()?;
            temp.persist(path)?;
        }
        Ok(result)
    }

    pub fn invite(&mut self) -> String {
        let code = hex::encode(rand::random::<[u8; 16]>());
        self.invitation = Some(Invitation {
            digest: digest(&code),
            until: now() + 600,
        });
        code
    }

    pub fn valid(&self, hash: &str) -> bool {
        self.invitation
            .as_ref()
            .is_some_and(|i| i.digest == hash && (1..=600).contains(&(i.until - now())))
    }

    pub fn revoke(&mut self, id: Uuid) -> Result<()> {
        let pos = self
            .devices
            .iter()
            .position(|d| d.id == id)
            .context("unknown device")?;
        self.devices.remove(pos);
        Ok(())
    }
}

pub fn cli(args: &[String]) -> Result<()> {
    let [_, domain, ..] = args else {
        anyhow::bail!("expected DNS hostname")
    };
    let site = Site::new(domain)?;
    let code = Store::open(&site.root, |db| match (args[0].as_str(), args.len()) {
        ("--pair-device", 2) => Ok((Some(db.invite()), true)),
        ("--trusted-devices", 2) => {
            for d in &db.devices {
                println!("{}  {}  last used {}", d.id, d.name, d.last_used);
            }
            println!("{} trusted credential(s)", db.devices.len());
            Ok((None, false))
        }
        ("--revoke-device", 3) => {
            db.revoke(args[2].parse()?)?;
            Ok((None, true))
        }
        ("--cancel-pairing", 2) => {
            db.invitation = None;
            Ok((None, true))
        }
        _ => anyhow::bail!(
            "expected --pair-device DOMAIN, --cancel-pairing DOMAIN, --trusted-devices DOMAIN or --revoke-device DOMAIN ID"
        ),
    })?;
    if let Some(code) = code {
        println!("One-time pairing code (10 minutes): {code}");
    }
    Ok(())
}
