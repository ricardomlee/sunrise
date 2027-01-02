//! Explicit Xbox 360 emulation for a single pinned game lease.
//! The bus target survives reconnects. Every input lease starts and ends neutral.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    buttons: u16,
    triggers: [u8; 2],
    sticks: [i16; 4],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_are_full_snapshots_without_system_buttons() {
        assert_eq!(Report::parse("0 0 0 0 0 0 0"), Some(Report::default()));
        let r = Report::parse("62463 255 97 -32768 32767 0 -1").unwrap();
        assert_eq!(r.buttons, 0xf3ff);
        assert_eq!(r.triggers, [255, 97]);
        assert_eq!(r.sticks, [-32768, 32767, 0, -1]);
        for invalid in [
            "1024 0 0 0 0 0 0",
            "2048 0 0 0 0 0 0",
            "65536 0 0 0 0 0 0",
            "0 256 0 0 0 0 0",
            "0 0 -1 0 0 0 0",
            "0 0 0 32768 0 0 0",
            "0 0 0 0 -32769 0 0",
            "0 0 0 0 0 0",
            "0 0 0 0 0 0 0 1",
            "0 0 0 0 0 0 NaN",
        ] {
            assert_eq!(Report::parse(invalid), None, "{invalid}");
        }
    }
}

impl Report {
    pub fn parse(fields: &str) -> Option<Self> {
        let mut it = fields.split(' ');
        let buttons: u16 = it.next()?.parse().ok()?;
        if buttons & !0xf3ff != 0 {
            return None;
        }
        let triggers = [it.next()?.parse().ok()?, it.next()?.parse().ok()?];
        let sticks = [
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
            it.next()?.parse().ok()?,
        ];
        it.next().is_none().then_some(Self {
            buttons,
            triggers,
            sticks,
        })
    }
}

#[cfg(all(windows, feature = "native-nvenc"))]
pub mod xbox {
    use super::Report;
    use anyhow::{Context, Result};
    use std::sync::Arc;
    use tokio::sync::{Mutex, OwnedMutexGuard};
    use vigem_client::{Client, TargetId, XGamepad, Xbox360Wired};

    pub type Bus = Arc<Mutex<Xbox360Wired<Client>>>;

    pub fn connect() -> Result<Bus> {
        let client = Client::connect().context("cannot use the installed ViGEm bus")?;
        let mut target = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
        target.plugin().context("attach Xbox controller")?;
        target.wait_ready().context("waiting for Xbox controller")?;
        // On ViGEmBus 1.21 a first all-zero update can be coalesced while
        // XInput still returns the device's nonzero initial axes. Force one
        // transition of a single LSB before any game or viewer can attach.
        for state in [
            XGamepad {
                thumb_lx: 1,
                ..Default::default()
            },
            XGamepad::default(),
        ] {
            // Device arrival can precede the first pending USB read. Bound
            // retries to startup only, before the listener starts.
            for attempt in 0..=40 {
                match target.update(&state) {
                    Ok(()) => break,
                    Err(
                        vigem_client::Error::WinError(259) | vigem_client::Error::TargetNotReady,
                    ) if attempt < 40 => std::thread::sleep(std::time::Duration::from_millis(5)),
                    Err(e) => return Err(e).context("initializing Xbox axes"),
                }
            }
        }
        Ok(Arc::new(Mutex::new(target)))
    }

    pub struct Lease(OwnedMutexGuard<Xbox360Wired<Client>>);

    impl Lease {
        pub fn acquire(bus: &Bus) -> Result<Self> {
            let mut lease = Self(bus.clone().try_lock_owned()?);
            lease.update(Report::default())?;
            Ok(lease)
        }

        pub fn update(&mut self, r: Report) -> Result<()> {
            self.0.update(&XGamepad {
                buttons: r.buttons.into(),
                left_trigger: r.triggers[0],
                right_trigger: r.triggers[1],
                thumb_lx: r.sticks[0],
                thumb_ly: r.sticks[1],
                thumb_rx: r.sticks[2],
                thumb_ry: r.sticks[3],
            })?;
            Ok(())
        }
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            let _ = self.update(Report::default());
        }
    }
}
