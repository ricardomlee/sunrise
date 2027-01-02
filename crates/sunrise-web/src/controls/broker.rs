//! Optional keyboard/mouse authority for a single live desktop viewer.
//! Only the local worker verifies the separate password or operator code.
//! It cannot launch programs, pick windows or handle controller reports.
mod password;
mod pipe;
use super::{Action, Device, GrantError, Held, Proof, Target, foreground};
use crate::video::Stats;
use anyhow::{Context, Result, bail, ensure};
pub(super) use pipe::check_foreground;
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use sunrise_media_engine::{CaptureClock, VddSource, VddTarget};
use tokio::sync::{Mutex, MutexGuard};
use zeroize::Zeroizing;

static LINK: Mutex<Option<pipe::Pipe>> = Mutex::const_new(None);
const PACKET_SIZE: usize = 160;
type Packet = [u8; PACKET_SIZE];
const OPEN: u8 = 1;
const EVENT: u8 = 2;
const PING: u8 = 3;
const CLOSE: u8 = 4;
const PAUSE: u8 = 5;
const RESUME: u8 = 6;
const REMEMBER: u8 = 7;
const TRUSTED: u8 = 8;
const KNOWN: u8 = 9;
const FORGET: u8 = 10;
const TTL: Duration = Duration::from_secs(2);
const MAX_AGE: u64 = 2_500_000; // 250 ms in 100 ns QPC units.

// Keep one byte for the hot path. Only grant requests can return a specific
// refusal. A transport error or an unrecognised byte is never a grant.
type Reply = Result<(), GrantError>;

fn encode_reply(kind: u8, result: &Result<()>) -> u8 {
    let Err(err) = result else { return 1 };
    if !matches!(kind, OPEN | REMEMBER | TRUSTED) {
        return 0;
    }
    match err.downcast_ref::<GrantError>().copied() {
        Some(GrantError::Mismatch) => 2,
        Some(GrantError::Foreground) => 3,
        Some(GrantError::Device) => 4,
        Some(GrantError::NotTrusted) if kind == TRUSTED => 5,
        Some(GrantError::Retry(seconds @ 1..=30)) => 10 + seconds,
        _ => 0,
    }
}

fn decode_reply(kind: u8, ack: u8) -> Result<Reply> {
    Ok(match (kind, ack) {
        (_, 1) => Ok(()),
        (_, 0) => Err(GrantError::Unavailable),
        (OPEN | REMEMBER, 2) => Err(GrantError::Mismatch),
        (OPEN | REMEMBER | TRUSTED, 3) => Err(GrantError::Foreground),
        (OPEN | REMEMBER | TRUSTED, 4) => Err(GrantError::Device),
        (TRUSTED, 5) => Err(GrantError::NotTrusted),
        (OPEN | REMEMBER, 11..=40) => Err(GrantError::Retry(ack - 10)),
        _ => bail!("bad input worker reply"),
    })
}

pub fn require_standard_host() -> Result<()> {
    pipe::require_level(false)
}

pub fn set_password(path: &Path) -> Result<()> {
    password::set(path)
}

pub fn prepare() -> Result<bool> {
    require_standard_host()?;
    crate::session::ready()?;
    let mut slot = LINK.try_lock()?;
    ensure!(slot.is_none(), "input worker already connected");
    let (pipe, password) = pipe::Pipe::accept()?;
    *slot = Some(pipe);
    Ok(password)
}

fn valid_size(kind: u8, n: usize) -> bool {
    match kind {
        OPEN => (12..=12 + password::MAX_BYTES).contains(&n),
        REMEMBER => (44..=44 + password::MAX_BYTES).contains(&n),
        TRUSTED => n == 44,
        KNOWN | FORGET => n == 32,
        EVENT => n <= 54,
        PING | CLOSE | PAUSE | RESUME => n == 0,
        _ => false,
    }
}
fn pack(kind: u8, data: &[u8], stamp: u64) -> Option<Packet> {
    if !valid_size(kind, data.len()) {
        return None;
    }
    let mut packet = [0; PACKET_SIZE];
    packet[0] = kind;
    packet[1] = data.len() as u8;
    packet[2..10].copy_from_slice(&stamp.to_le_bytes());
    packet[10..10 + data.len()].copy_from_slice(data);
    Some(packet)
}
fn unpack(packet: &Packet, now: u64) -> Option<(u8, &[u8])> {
    let stamp = u64::from_le_bytes(packet[2..10].try_into().ok()?);
    if now.checked_sub(stamp)? > MAX_AGE || !valid_size(packet[0], packet[1] as usize) {
        return None;
    }
    Some((packet[0], packet.get(10..10 + packet[1] as usize)?))
}

pub struct Lease {
    link: MutexGuard<'static, Option<pipe::Pipe>>,
    clock: CaptureClock,
    binding: Option<[u8; 32]>,
    #[cfg(test)]
    local: Option<Worker>,
}

impl Lease {
    fn acquire() -> Result<Self, GrantError> {
        Ok(Self {
            link: LINK.try_lock().map_err(|_| GrantError::Busy)?,
            clock: CaptureClock::new().map_err(|_| GrantError::Unavailable)?,
            binding: None,
            #[cfg(test)]
            local: None,
        })
    }
    pub fn known(binding: &[u8; 32]) -> bool {
        Self::acquire()
            .and_then(|mut l| l.exchange(KNOWN, binding))
            .is_ok()
    }
    pub fn forget(binding: &[u8; 32]) -> bool {
        Self::acquire()
            .and_then(|mut l| l.exchange(FORGET, binding))
            .is_ok()
    }
    pub fn binding(&self) -> Option<[u8; 32]> {
        self.binding
    }
    pub fn open(stats: &Stats, request: Proof<'_>) -> Result<Self, GrantError> {
        let Some(Target::Vdd(output)) = stats.display.get() else {
            return Err(GrantError::Device);
        };
        if !output.is_only_output() {
            return Err(GrantError::Device);
        }
        let (kind, binding, code) = match request {
            Proof::Manual(code) => (OPEN, None, code),
            Proof::Remember(id, code) => (REMEMBER, Some(id), code),
            Proof::Trusted(id) => (TRUSTED, Some(id), ""),
        };
        if code.len() > password::MAX_BYTES {
            return Err(GrantError::Mismatch);
        }
        let mut proof = Zeroizing::new(Vec::with_capacity(44 + code.len()));
        proof.extend_from_slice(&identity(*output));
        if let Some(id) = binding {
            proof.extend_from_slice(&id);
        }
        proof.extend_from_slice(code.as_bytes());
        let mut lease = Self::acquire()?;
        lease.exchange(kind, &proof)?;
        lease.binding = binding;
        Ok(lease)
    }
    fn exchange(&mut self, kind: u8, data: &[u8]) -> Reply {
        let packet =
            Zeroizing::new(pack(kind, data, self.clock.now()).ok_or(GrantError::Unavailable)?);
        #[cfg(test)]
        if let Some(local) = &mut self.local {
            let result = local.handle(&packet, self.clock.now());
            if result.is_err() {
                local.revoke();
            }
            return decode_reply(kind, encode_reply(kind, &result)).unwrap();
        }
        let Some(pipe) = self.link.as_mut() else {
            return Err(GrantError::Unavailable);
        };
        match pipe.exchange(&packet) {
            Ok(reply) => reply,
            // An unacknowledged request must never leak into the next lease.
            Err(_) => {
                self.link.take();
                Err(GrantError::Unavailable)
            }
        }
    }
    pub fn apply(&mut self, msg: &str) -> bool {
        self.exchange(EVENT, msg.as_bytes()).is_ok()
    }
    pub fn heartbeat(&mut self) -> bool {
        self.exchange(PING, &[]).is_ok()
    }
    pub fn pause(&mut self) -> bool {
        self.exchange(PAUSE, &[]).is_ok()
    }
    pub fn resume(&mut self) -> bool {
        self.exchange(RESUME, &[]).is_ok()
    }

    // Exercise the actual grant on the dedicated console without a second
    // web listener, OS input events or the installed password file.
    #[cfg(test)]
    pub(crate) fn test_grant(path: &Path, secret: &str) -> Result<Self> {
        pipe::require_level(true)?;
        crate::session::ready()?;
        let output = VddSource::checked_target()?;
        ensure!(output.is_only_output(), "dedicated VDD required");
        password::save(path, secret.as_bytes())?;
        let mut lease = Self {
            link: LINK.try_lock()?,
            clock: CaptureClock::new()?,
            binding: None,
            local: Some(Worker {
                output,
                credential: Credential::Password(Box::new(password::Password::open(path.into())?)),
                active: None,
                paused_until: None,
            }),
        };
        let mut proof = identity(output).to_vec();
        proof.extend_from_slice(secret.as_bytes());
        lease.exchange(OPEN, &proof)?;
        Ok(lease)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.exchange(CLOSE, &[]);
    }
}

fn identity(output: VddTarget) -> [u8; 12] {
    output
        .identity()
        .map(u32::to_le_bytes)
        .as_flattened()
        .try_into()
        .unwrap()
}

fn action(data: &[u8]) -> Option<Action> {
    match super::parse(std::str::from_utf8(data).ok()?)? {
        Action::Pad(_) => None,
        event => Some(event),
    }
}

struct Active {
    held: Held<Device>,
    until: Instant,
}
impl Active {
    fn expire(slot: &mut Option<Self>, now: Instant) {
        if slot.as_ref().is_some_and(|a| a.until <= now) {
            slot.take();
        }
    }
}

enum Credential {
    Code([u8; 16]),
    Password(Box<password::Password>),
}

impl Credential {
    fn persistent(&self) -> Result<&password::Password> {
        match self {
            Self::Password(pass) => Ok(pass),
            Self::Code(_) => bail!("a temporary code cannot authorize a browser"),
        }
    }
    fn verify(&mut self, candidate: &[u8]) -> Result<()> {
        match self {
            Self::Code(code) => {
                let mut raw = Zeroizing::new([0u8; 16]);
                ensure!(
                    hex::decode_to_slice(candidate, &mut raw[..]).is_ok() && *raw == *code,
                    GrantError::Mismatch
                );
            }
            Self::Password(password) => {
                let now = Instant::now();
                if !password.verify(candidate, now)? {
                    return Err(password
                        .retry_after(now)
                        .map_or(GrantError::Mismatch, GrantError::Retry)
                        .into());
                }
            }
        }
        Ok(())
    }
    fn unchanged(&self) -> bool {
        match self {
            Self::Code(_) => true,
            Self::Password(password) => password.unchanged(),
        }
    }
}

struct Worker {
    output: VddTarget,
    credential: Credential,
    active: Option<Active>,
    paused_until: Option<Instant>,
}

impl Worker {
    fn activate(&mut self) -> Result<()> {
        // A new capture lease may have changed geometry. Rebind only the
        // original device ID, while held devices retain their pinned layout.
        self.output =
            VddTarget::bind_sole_output(self.output.identity()).map_err(|_| GrantError::Device)?;
        pipe::check_foreground().map_err(|_| GrantError::Foreground)?;
        let device = super::mapped_device(Some(Target::Vdd(self.output)), true, None)
            .map_err(|_| GrantError::Device)?;
        self.active = Some(Active {
            held: Held::new(Box::new(device)),
            until: Instant::now() + TTL,
        });
        Ok(())
    }

    fn revoke(&mut self) {
        self.active = None;
        self.paused_until = None;
    }

    fn handle(&mut self, packet: &Packet, now: u64) -> Result<()> {
        let (kind, data) = unpack(packet, now).context("invalid or stale input")?;
        match (kind, data) {
            (CLOSE, []) => self.revoke(),
            (KNOWN | FORGET, data) if self.active.is_none() && self.paused_until.is_none() => {
                let pass = self.credential.persistent()?;
                let key: &[u8; 32] = data.try_into()?;
                if kind == KNOWN {
                    ensure!(pass.trusted(key)?, GrantError::NotTrusted);
                } else {
                    pass.set_trusted(key, false)?;
                }
            }
            (OPEN | REMEMBER | TRUSTED, proof)
                if self.active.is_none() && self.paused_until.is_none() =>
            {
                let candidate = proof
                    .strip_prefix(&identity(self.output))
                    .ok_or(GrantError::Device)?;
                let (binding, code) = if kind == OPEN {
                    (None, candidate)
                } else {
                    let (key, code) = candidate.split_at_checked(32).context("missing browser")?;
                    (Some(<&[u8; 32]>::try_from(key)?), code)
                };
                if let Some(key) = binding {
                    let password = self.credential.persistent()?;
                    if kind == TRUSTED {
                        ensure!(password.trusted(key)?, GrantError::NotTrusted);
                    }
                }
                if kind != TRUSTED {
                    self.credential.verify(code)?;
                }
                self.activate()?;
                if kind == REMEMBER
                    && let Some(key) = binding
                {
                    self.credential.persistent()?.set_trusted(key, true)?;
                }
            }
            (PAUSE, []) if self.active.is_some() => {
                // Drop the device before acknowledging. Only the right to
                // reopen on this same pipe remains. A ping cannot renew it.
                self.active = None;
                self.paused_until = Some(Instant::now() + super::PAUSE_LIMIT);
            }
            (RESUME, []) => {
                ensure!(self.credential.unchanged(), "grant changed");
                ensure!(
                    self.paused_until
                        .take()
                        .is_some_and(|until| Instant::now() < until),
                    "pause expired"
                );
                self.activate()?;
            }
            (PING, []) => {
                let active = self.active.as_mut().context("no active input")?;
                ensure!(self.credential.unchanged(), "grant changed");
                crate::session::ready()?;
                ensure!(self.output.is_only_output(), "desktop changed");
                pipe::check_foreground()?;
                active.until = Instant::now() + TTL;
            }
            (EVENT, data) => {
                let active = self.active.as_mut().context("no active input")?;
                let event = action(data).context("unsupported event")?;
                active.held.apply(event)?;
            }
            _ => bail!("invalid input request"),
        }
        Ok(())
    }
}

pub fn worker(pid: u32, path: Option<PathBuf>) -> Result<()> {
    pipe::require_level(true)?;
    crate::session::ready()?;
    let output = VddSource::checked_target()?;
    ensure!(output.is_only_output(), "expected a dedicated VDD");
    let credential = match path {
        Some(path) => Credential::Password(Box::new(password::Password::open(path)?)),
        None => Credential::Code(rand::random()),
    };
    let mut pipe = pipe::Pipe::connect(pid, matches!(credential, Credential::Password(_)))?;
    let mut worker = Worker {
        output,
        credential,
        active: None,
        paused_until: None,
    };
    let clock = CaptureClock::new()?;
    match &worker.credential {
        Credential::Code(code) => println!("Local administrator input code {}", hex::encode(code)),
        Credential::Password(_) => println!("Local administrator password ready"),
    }
    std::io::stdout().flush()?;
    loop {
        let packet = pipe.receive()?;
        Active::expire(&mut worker.active, Instant::now());
        if let Some(until) = worker.paused_until
            && (Instant::now() >= until
                || crate::session::ready().is_err()
                || !worker.output.is_only_output())
        {
            worker.revoke();
        }
        let Some(packet) = packet else { continue };
        let packet = Zeroizing::new(packet);
        let result = worker.handle(&packet, clock.now());
        if result.is_err() {
            worker.revoke();
        }
        pipe.reply(encode_reply(packet[0], &result))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_verifier_distinguishes_mismatch_cooldown_and_missing_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.phc");
        password::save(&path, b"example-one")?;
        let mut credential =
            Credential::Password(Box::new(password::Password::open(path.clone())?));
        for _ in 0..4 {
            let denied = credential.verify(b"not-the-fixture");
            assert_eq!(
                decode_reply(OPEN, encode_reply(OPEN, &denied))?,
                Err(GrantError::Mismatch)
            );
        }
        for value in [b"not-the-fixture".as_slice(), b"example-one"] {
            let blocked = credential.verify(value);
            assert!(matches!(
                decode_reply(OPEN, encode_reply(OPEN, &blocked))?,
                Err(GrantError::Retry(1..=30))
            ));
        }
        password::save(&path, b"example-two")?;
        credential.verify(b"example-two")?;
        std::fs::remove_file(&path)?;
        let unavailable = credential.verify(b"example-two");
        assert_eq!(
            decode_reply(OPEN, encode_reply(OPEN, &unavailable))?,
            Err(GrantError::Unavailable)
        );
        Ok(())
    }

    #[test]
    fn worker_replies_never_turn_a_refusal_into_a_grant() -> Result<()> {
        for kind in [
            OPEN, PING, CLOSE, EVENT, PAUSE, RESUME, REMEMBER, TRUSTED, KNOWN, FORGET,
        ] {
            for byte in 0..=255 {
                assert_eq!(matches!(decode_reply(kind, byte), Ok(Ok(()))), byte == 1);
            }
        }
        for reason in [
            GrantError::Mismatch,
            GrantError::Foreground,
            GrantError::Device,
            GrantError::Retry(1),
            GrantError::Retry(30),
        ] {
            let error = Err(reason.into());
            assert_eq!(decode_reply(OPEN, encode_reply(OPEN, &error))?, Err(reason));
            assert_eq!(encode_reply(EVENT, &error), 0);
        }
        assert_eq!(
            encode_reply(OPEN, &Err(anyhow::anyhow!("local failure"))),
            0
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires the local administrator, idle dedicated VDD and unlocked console"]
    fn pause_drops_held_state_and_checks_the_display_again_on_resume() -> Result<()> {
        use std::sync::{Arc, Mutex};
        pipe::require_level(true)?;
        super::super::initialize_input_tests();
        let output = VddSource::checked_target()?;
        let code = rand::random();
        let mut worker = Worker {
            output,
            credential: Credential::Code(code),
            active: None,
            paused_until: None,
        };
        let mut proof = identity(output).to_vec();
        proof.extend_from_slice(hex::encode(code).as_bytes());
        let message = |kind, data: &[u8]| pack(kind, data, 100).unwrap();
        let resume = message(RESUME, &[]);
        assert!(worker.handle(&resume, 100).is_err());
        worker.handle(&message(OPEN, &proof), 100)?;

        // Real console and device checks, but never inject an OS input from
        // the test binary. Observe the down/up pair on a recording device.
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        let fake: Device = Box::new(move |event| {
            log.lock().unwrap().push(event);
            Ok(())
        });
        worker.active.as_mut().unwrap().held = Held::new(fake);
        worker.handle(&message(EVENT, b"key ShiftLeft 1"), 100)?;
        worker.handle(&message(PAUSE, &[]), 100)?;
        assert_eq!(
            *events.lock().unwrap(),
            [
                action(b"key ShiftLeft 1").unwrap(),
                action(b"key ShiftLeft 0").unwrap()
            ]
        );
        assert!(worker.active.is_none());
        assert!(worker.handle(&message(PING, &[]), 100).is_err());
        assert!(worker.handle(&message(EVENT, b"move 1 1"), 100).is_err());
        worker.handle(&resume, 100)?;
        assert!(worker.active.is_some());
        assert!(worker.handle(&resume, 100).is_err());
        worker.handle(&message(PAUSE, &[]), 100)?;
        worker.paused_until = Some(Instant::now());
        assert!(worker.handle(&resume, 100).is_err());
        worker.handle(&message(OPEN, &proof), 100)?;
        worker.handle(&message(PAUSE, &[]), 100)?;
        worker.handle(&message(CLOSE, &[]), 100)?;
        assert!(worker.handle(&resume, 100).is_err());

        // A local reset also invalidates a paused right to resume and a
        // live heartbeat. Never touch the installed password during tests.
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.phc");
        password::save(&path, b"local1")?;
        worker.credential = Credential::Password(Box::new(password::Password::open(path.clone())?));
        assert!(worker.handle(&message(OPEN, &proof), 100).is_err());
        proof.truncate(12);
        proof.extend_from_slice(b"local1");
        worker.handle(&message(OPEN, &proof), 100)?;
        worker.handle(&message(PAUSE, &[]), 100)?;
        password::save(&path, b"local2")?;
        assert!(worker.handle(&resume, 100).is_err());
        worker.revoke();
        assert!(worker.handle(&message(OPEN, &proof), 100).is_err());
        *proof.last_mut().unwrap() = b'2';
        worker.handle(&message(OPEN, &proof), 100)?;
        password::save(&path, b"local3")?;
        assert!(worker.handle(&message(PING, &[]), 100).is_err());
        worker.revoke();
        Ok(())
    }
    #[test]
    #[ignore = "requires an unlocked, idle dedicated VDD and an elevated input worker"]
    fn trusted_browser_can_reopen_only_after_a_password_grant() -> Result<()> {
        pipe::require_level(true)?;
        super::super::initialize_input_tests();
        let output = VddSource::checked_target()?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fixture.phc");
        let pass = hex::encode(rand::random::<[u8; 16]>());
        password::save(&path, pass.as_bytes())?;
        let mut worker = Worker {
            output,
            credential: Credential::Code(rand::random()),
            active: None,
            paused_until: None,
        };
        let id = rand::random::<[u8; 32]>();
        let mut binding = identity(output).to_vec();
        binding.extend_from_slice(&id);
        let mut enrollment = binding.clone();
        enrollment.extend_from_slice(pass.as_bytes());
        let message = |kind, data: &[u8]| pack(kind, data, 100).unwrap();
        let remember = message(REMEMBER, &enrollment);
        let reopen = message(TRUSTED, &binding);
        let known = message(KNOWN, &id);
        let close = message(CLOSE, &[]);
        assert!(worker.handle(&remember, 100).is_err());
        worker.credential = Credential::Password(Box::new(password::Password::open(path.clone())?));
        let mut wrong = enrollment.clone();
        *wrong.last_mut().unwrap() = b'!';
        assert!(worker.handle(&message(REMEMBER, &wrong), 100).is_err());
        assert!(worker.handle(&known, 100).is_err());
        assert!(worker.handle(&reopen, 100).is_err());
        worker.handle(&remember, 100)?;
        worker.handle(&close, 100)?;
        worker.credential = Credential::Password(Box::new(password::Password::open(path.clone())?));
        worker.handle(&known, 100)?;
        assert!(worker.active.is_none());
        let mut other = binding.clone();
        other[12] ^= 1;
        assert!(worker.handle(&message(TRUSTED, &other), 100).is_err());
        for _ in 0..3 {
            worker.handle(&reopen, 100)?;
            worker.handle(&message(PING, &[]), 100)?;
            worker.handle(&message(PAUSE, &[]), 100)?;
            worker.handle(&message(RESUME, &[]), 100)?;
            worker.handle(&close, 100)?;
        }
        worker.handle(&message(FORGET, &id), 100)?;
        assert!(worker.handle(&reopen, 100).is_err());
        worker.handle(&remember, 100)?;
        worker.handle(&close, 100)?;
        password::save(&path, pass.as_bytes())?;
        assert!(worker.handle(&reopen, 100).is_err());
        Ok(())
    }

    #[test]
    fn rejects_stale_future_oversized_and_non_input_payloads() {
        let mut packet = pack(EVENT, b"key Escape 1", 500).unwrap();
        assert_eq!(
            unpack(&packet, 500 + MAX_AGE),
            Some((EVENT, b"key Escape 1".as_slice()))
        );
        assert!(unpack(&packet, 499).is_none());
        assert!(unpack(&packet, 501 + MAX_AGE).is_none());
        packet[1] = 255;
        assert!(unpack(&packet, 500).is_none());
        assert!(pack(EVENT, &[1; 55], 20).is_none());
        assert!(pack(REMEMBER, &[1; 140], 20).is_some());
        assert!(pack(REMEMBER, &[1; 141], 20).is_none());
        assert!(pack(TRUSTED, &[1; 43], 20).is_none());
        assert!(pack(TRUSTED, &[1; 45], 20).is_none());
        assert!(pack(FORGET, &[1; 31], 20).is_none());
        assert_eq!(action(b"button 2 1"), super::super::parse("button 2 1"));
        for denied in [
            "input on",
            "input return",
            "pad 0 0 0 0 0 0 0",
            "key Escape 1\n",
            "move 65536 0",
            "rel 8193 0",
            "key 27 1",
        ] {
            assert_eq!(action(denied.as_bytes()), None);
        }
    }
    #[test]
    fn missed_heartbeat_releases_only_held_inputs_in_reverse_order() {
        use std::sync::{Arc, Mutex};
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        let device: Device = Box::new(move |a| {
            log.lock().unwrap().push(a);
            Ok(())
        });
        let until = Instant::now() + TTL;
        let mut active = Some(Active {
            held: Held::new(device),
            until,
        });
        for msg in ["key ShiftLeft 1", "button 0 1", "key Escape 0"] {
            active
                .as_mut()
                .unwrap()
                .held
                .apply(action(msg.as_bytes()).unwrap())
                .unwrap();
        }
        Active::expire(&mut active, until - Duration::from_millis(1));
        assert!(active.is_some());
        Active::expire(&mut active, until);
        assert!(active.is_none());
        assert_eq!(
            *events.lock().unwrap(),
            [
                "key ShiftLeft 1",
                "button 0 1",
                "button 0 0",
                "key ShiftLeft 0"
            ]
            .map(|s| action(s.as_bytes()).unwrap())
        );
    }
}
