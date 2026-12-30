//! Opt-in, single-screen owner for an already installed Parsec VDD.
use super::{
    Binding,
    device::{self, Device},
    manager::{self, Display, Slot},
    platform,
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HANDLE,
    System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    },
};

pub type Client = manager::Client<Binding>;
pub type Manager = manager::Manager<Binding>;

pub fn ready() -> Result<()> {
    platform::console_session()?;
    let mut name = [0u16; 128];
    // SAFETY: request only metadata for the input desktop. The name buffer
    // has the declared size. Close the desktop on both success and failure.
    unsafe {
        let desktop = OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS)
            .context("no accessible interactive desktop")?;
        let result = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        );
        CloseDesktop(desktop)?;
        result?;
    }
    let end = name
        .iter()
        .position(|n| *n == 0)
        .context("invalid desktop name")?;
    ensure!(
        String::from_utf16(&name[..end])?.eq_ignore_ascii_case("Default"),
        "the local user desktop must be unlocked"
    );
    Ok(())
}

fn vacant() -> Result<bool> {
    Ok(device::monitor_count()? == 0 && !platform::has_active_parsec()?)
}

fn open_idle() -> Result<Device> {
    ready()?;
    ensure!(
        vacant()?,
        "another Parsec screen exists. For existing displays use --parsec"
    );
    let device = Device::open()?;
    ready()?;
    ensure!(vacant()?, "a virtual screen appeared during preflight");
    Ok(device)
}

pub fn check() -> Result<()> {
    let _device = open_idle()?;
    println!("Parsec VDD 0.45 | local console | adapter idle | no display created");
    Ok(())
}

pub fn start() -> Result<Manager> {
    Manager::start(Duration::from_secs(15), Screen::create)
}

pub fn probe() -> Result<()> {
    // Exercise the same owner and WGC binding as a real session, without a
    // network listener, viewer URL, FFmpeg, input or speaker capture.
    let mut owner = start()?;
    let lease = owner.client.acquire()?;
    println!("Managed Parsec VDD | one screen acquired");
    let result = platform::probe_binding(lease.binding, ready);
    drop(lease);
    owner.shutdown()?;
    println!("Managed Parsec VDD | removal verified");
    result
}

// Keep the driver responsive while monitor arrival, WGC startup or removal
// blocks. The driver watchdog belongs to the adapter, hence exclusive access.
struct Screen {
    device: Arc<Device>,
    slot: Option<Slot>,
    binding: Option<Binding>,
    stop: mpsc::Sender<()>,
    heartbeat: Option<JoinHandle<Result<()>>>,
}

impl Screen {
    fn create() -> Result<Self> {
        let device = Arc::new(open_idle()?);
        device.ping()?;
        let (stop, rx) = mpsc::channel();
        let ping = device.clone();
        let heartbeat = thread::Builder::new()
            .name("sunrise-vdd-ping".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(100))
                {
                    ping.ping()?;
                }
                Ok(())
            })?;
        let mut screen = Self {
            device,
            slot: None,
            binding: None,
            stop,
            heartbeat: Some(heartbeat),
        };
        let slot = screen.device.add()?;
        screen.slot = Some(slot);
        match screen.wait_for_binding(slot) {
            Ok(binding) => screen.binding = Some(binding),
            Err(e) => {
                screen
                    .cleanup()
                    .with_context(|| format!("VDD rollback failed after {e:#}"))?;
                return Err(e.context("VDD creation failed, removal verified"));
            }
        }
        Ok(screen)
    }

    fn wait_for_binding(&self, slot: Slot) -> Result<Binding> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.healthy()?;
            if let Ok((binding, _)) = platform::resolve() {
                ensure!(
                    binding.target == slot.target(),
                    "VDD returned an unexpected display target"
                );
                if device::monitor_count()? == 1 {
                    return Ok(binding);
                }
            }
            ensure!(
                Instant::now() < deadline,
                "no single active extended Parsec screen appeared"
            );
            thread::sleep(Duration::from_millis(80));
        }
    }

    fn healthy(&self) -> Result<()> {
        ensure!(
            self.heartbeat.as_ref().is_some_and(|t| !t.is_finished()),
            "VDD heartbeat stopped"
        );
        ready()
    }

    fn cleanup(&mut self) -> Result<()> {
        let Some(heartbeat) = self.heartbeat.take() else {
            return Ok(());
        };
        let slot = self.slot.take();
        // Keep the watchdog fed through the driver's add/remove cooldown.
        let removed = slot.map(|id| self.device.remove(id)).transpose();
        let _ = self.stop.send(());
        let ping = heartbeat
            .join()
            .map_err(|_| anyhow::anyhow!("VDD heartbeat panicked"))?;
        removed.context("could not remove the owned virtual screen")?;
        if slot.is_some() {
            let deadline = Instant::now() + Duration::from_secs(4);
            while !vacant()? {
                ensure!(
                    Instant::now() < deadline,
                    "VDD removal could not be confirmed"
                );
                thread::sleep(Duration::from_millis(100));
            }
        }
        ping.context("VDD heartbeat failed")
    }
}

impl Display for Screen {
    type Binding = Binding;

    fn verify(&self) -> Result<Binding> {
        self.healthy()?;
        ensure!(device::monitor_count()? == 1, "VDD device list changed");
        let binding = self.binding.context("missing VDD binding")?;
        binding.verify()?;
        Ok(binding)
    }

    fn remove(mut self) -> Result<()> {
        self.cleanup()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Includes early returns after ADD, even if no monitor became active.
        if let Err(e) = self.cleanup() {
            tracing::error!("VDD rollback failed: {e:#}");
        }
    }
}
