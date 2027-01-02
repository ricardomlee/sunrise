//! Temporary changes on a verified, sole Sunrise output. No registry writes,
//! global resets, monitor indices or arbitrary display names from clients.
use super::*;
use ::windows::Win32::Graphics::Gdi::*;

fn source_name(layout: Layout) -> Result<[u16; 32]> {
    let Target(lo, hi, id) = layout.source;
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: LUID {
                LowPart: lo,
                HighPart: hi,
            },
            id,
        },
        ..Default::default()
    };
    ensure!(
        unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } == 0
            && source.viewGdiDeviceName[0] != 0
            && source.viewGdiDeviceName.contains(&0),
        "missing Sunrise GDI source"
    );
    Ok(source.viewGdiDeviceName)
}

fn enumerated(name: PCWSTR, mode: NativeMode) -> Result<DEVMODEW> {
    for index in 0..2048 {
        let mut dev = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe { EnumDisplaySettingsW(name, ENUM_DISPLAY_SETTINGS_MODE(index), &mut dev) }
            .as_bool()
        {
            break;
        }
        if (dev.dmPelsWidth, dev.dmPelsHeight) == mode.size
            && dev.dmDisplayFrequency == mode.hz
            && dev.dmBitsPerPel == 32
        {
            dev.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_BITSPERPEL;
            return Ok(dev);
        }
    }
    bail!("Sunrise mode is not enumerated")
}

// Windows can publish the new layout while the previous chain is still
// active. A fullscreen application can then restore its own mode before
// IddCx assigns the second chain. Follow only a verified new generation.
fn settled_candidate(
    previous: NativeMode,
    requested: NativeMode,
    actual: NativeMode,
    generations: u32,
    elapsed: Duration,
) -> bool {
    if actual == requested {
        generations != 0
            || (previous.size == requested.size && elapsed >= Duration::from_millis(180))
    } else {
        // Give the second assignment time to replace a transient first
        // chain. Some systems coalesce both changes into one assignment.
        generations == 2 || (generations != 0 && elapsed >= Duration::from_millis(550))
    }
}

fn change(name: PCWSTR, dev: &DEVMODEW, flags: CDS_TYPE) -> Result<()> {
    let ret = unsafe { ChangeDisplaySettingsExW(name, Some(dev), None, flags, None) };
    ensure!(
        ret == DISP_CHANGE_SUCCESSFUL,
        "display mode rejected ({})",
        ret.0
    );
    Ok(())
}

impl VddTarget {
    /// Re-read the driver and Windows paths independently. A stale target may
    /// not move a different monitor, even if it reused the same GDI name.
    pub fn switch_sole(self, requested: NativeMode) -> Result<Self> {
        ensure!(
            requested.id().is_some() && self.1.pos == (0, 0) && self.is_only_output(),
            "not a dedicated native mode"
        );
        if self.1.mode == requested {
            return Ok(self);
        }
        let generation = {
            let file = open()?;
            let mut buf = [0; SIZE];
            // Older drivers can enumerate Windows-scaled resolutions. Never
            // ask them to switch to a mode without a native target signal.
            let caps = request(&file, MODES, &mut buf).context("requires Sunrise VDD 0.3")?;
            ensure!(
                caps.target == self.0 && matches!(caps.phase, 1 | 4 | 5),
                "VDD unavailable"
            );
            caps.generation
        };
        let device = source_name(self.1)?;
        let name = PCWSTR(device.as_ptr());
        let original = enumerated(name, self.1.mode)?;
        let desired = enumerated(name, requested)?;
        change(name, &desired, CDS_TEST)?;
        ensure!(
            self.is_only_output() && source_name(self.1)? == device,
            "Sunrise path changed"
        );
        // Keep parity with fullscreen mode changes made by games. A plain
        // dynamic change can immediately revert under an exclusive window,
        // triggering a second assignment and a pointless codec fallback.
        change(name, &desired, CDS_FULLSCREEN)?;
        // Windows publishes the new resolution before IddCx releases
        // the old swap chain. A ready phase from that generation is stale.
        let began = Instant::now();
        let mut stable = None;
        let mut attempted_wake = false;
        while began.elapsed() < Duration::from_secs(4) {
            // Probe quickly during a real transition. Keep a slow cadence
            // for a missing or sleeping display.
            thread::sleep(Duration::from_millis(
                if began.elapsed() < Duration::from_millis(750) {
                    6
                } else {
                    24
                },
            ));
            let observed = Device::open().map(|d| (d.target, d.generation.wrapping_sub(1)));
            if observed.is_err() && !attempted_wake && began.elapsed() >= Duration::from_millis(180)
            {
                if let Ok(out) = Self::bind_sole_output(self.identity())
                    && out.1.source == self.1.source
                {
                    attempted_wake = wake().is_ok();
                }
                continue;
            }
            if let Ok((current, active_generation)) = observed
                && self.same_path(current)
                && settled_candidate(
                    self.mode(),
                    requested,
                    current.mode(),
                    active_generation.wrapping_sub(generation),
                    began.elapsed(),
                )
                && current.is_only_output()
            {
                if stable == Some((current, active_generation)) {
                    return Ok(current);
                }
                stable = Some((current, active_generation));
            } else {
                stable = None;
            }
        }
        // A driver reset or hot-plug can invalidate the ID. Never restore
        // through an old display name if ownership can no longer be proven.
        if let Ok(current) = Self::bind_sole_output(self.identity())
            && current.1.source == self.1.source
            && current.1.mode == requested
            && source_name(current.1)? == device
        {
            change(name, &original, CDS_FULLSCREEN)?;
        }
        bail!("native mode did not settle")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_alone_does_not_confirm_the_new_chain() {
        let old = NativeMode {
            size: (1920, 1080),
            hz: 120,
        };
        let new = NativeMode {
            size: (1280, 720),
            hz: 120,
        };
        let later = Duration::from_secs(1);
        assert!(!settled_candidate(old, new, new, 0, later));
        assert!(!settled_candidate(old, new, old, 0, later));
        assert!(settled_candidate(old, new, new, 1, Duration::ZERO));
        assert!(!settled_candidate(
            old,
            new,
            old,
            1,
            Duration::from_millis(200)
        ));
        assert!(settled_candidate(
            old,
            new,
            old,
            2,
            Duration::from_millis(400)
        ));
        assert!(settled_candidate(old, new, old, 1, later));
        let hz_only = NativeMode { hz: 60, ..old };
        assert!(!settled_candidate(old, hz_only, hz_only, 0, Duration::ZERO));
        assert!(settled_candidate(old, hz_only, hz_only, 0, later));
    }
}
