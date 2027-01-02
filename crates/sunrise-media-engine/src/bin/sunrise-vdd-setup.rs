//! Offline SetupAPI entry point. Never loaded or launched by the streaming host.
//! The packaged installer verifies and stages the signed INF first.
#[cfg(not(windows))]
fn main() {
    eprintln!("Sunrise VDD requires Windows x64.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    setup::run()
}

#[cfg(windows)]
mod setup {
    use anyhow::{Context, Result, ensure};
    use windows::{
        Win32::{
            Devices::DeviceAndDriverInstallation::*,
            Foundation::{ERROR_INVALID_DATA, ERROR_NO_MORE_ITEMS},
        },
        core::{BOOL, HSTRING, PCWSTR, w},
    };

    const ID: &str = r"Root\SunriseVddBench";

    struct Devices(HDEVINFO);
    impl Drop for Devices {
        fn drop(&mut self) {
            // SAFETY: only successful SetupAPI handles enter this owner.
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }

    fn info() -> SP_DEVINFO_DATA {
        SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        }
    }

    fn matches_hardware_id(bytes: &[u8]) -> bool {
        if bytes.len() & 1 != 0 || !bytes.ends_with(&[0; 4]) {
            return false;
        }
        let units: Vec<_> = bytes
            .chunks_exact(2)
            .map(|v| u16::from_le_bytes([v[0], v[1]]))
            .collect();
        units
            .split(|&v| v == 0)
            .any(|s| String::from_utf16(s).is_ok_and(|id| id.eq_ignore_ascii_case(ID)))
    }

    fn count() -> Result<u32> {
        // Include disconnected instances. Never create a second root node to
        // work around a disabled display or a pending Windows restart.
        let mut count = 0;
        let mut bytes = vec![0; 65536];
        // SAFETY: setup owns the list and all output buffers throughout enumeration.
        unsafe {
            let list = Devices(SetupDiGetClassDevsW(
                None,
                w!("ROOT"),
                None,
                DIGCF_ALLCLASSES,
            )?);
            for i in 0.. {
                let mut device = info();
                if let Err(e) = SetupDiEnumDeviceInfo(list.0, i, &mut device) {
                    if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                        break;
                    }
                    return Err(e.into());
                }
                let mut n = 0;
                if let Err(e) = SetupDiGetDeviceRegistryPropertyW(
                    list.0,
                    &device,
                    SPDRP_HARDWAREID,
                    None,
                    Some(&mut bytes),
                    Some(&mut n),
                ) {
                    if e.code() == ERROR_INVALID_DATA.to_hresult() {
                        continue;
                    }
                    return Err(e.into());
                }
                if matches_hardware_id(&bytes[..n as usize]) {
                    count += 1;
                }
            }
        }
        ensure!(count <= 1, "multiple Sunrise VDD instances, refusing setup");
        Ok(count)
    }

    fn register() -> Result<(Devices, SP_DEVINFO_DATA)> {
        let ids: Vec<u8> = ID
            .encode_utf16()
            .chain([0, 0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut data = info();
        // SAFETY: the new, class-specific set owns the device info. The hardware
        // ID is an exact double-terminated MULTI_SZ with no user-supplied fields.
        unsafe {
            let list = Devices(SetupDiCreateDeviceInfoList(
                Some(&GUID_DEVCLASS_DISPLAY),
                None,
            )?);
            SetupDiCreateDeviceInfoW(
                list.0,
                w!("Display"),
                &GUID_DEVCLASS_DISPLAY,
                PCWSTR::null(),
                None,
                DICD_GENERATE_ID,
                Some(&mut data),
            )?;
            SetupDiSetDeviceRegistryPropertyW(list.0, &mut data, SPDRP_HARDWAREID, Some(&ids))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, Some(&data))?;
            Ok((list, data))
        }
    }

    pub(super) fn run() -> Result<()> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let n = count()?;
        if args.is_empty() || args == ["--check"] {
            println!("Sunrise VDD root instances: {n}");
            return Ok(());
        }
        ensure!(
            args == ["--bind-staged"],
            "use the packaged Install-SunriseVdd.ps1"
        );
        let exe = std::env::current_exe()?;
        let inf = exe.with_file_name("SunriseVdd.inf");
        ensure!(
            std::fs::read(&inf)?
                == include_bytes!("../../../../drivers/sunrise-vdd/SunriseVdd.inf"),
            "driver does not match this installer"
        );
        let created = (n == 0).then(register).transpose()?;
        let mut reboot = BOOL::default();
        // SAFETY: both strings are live, the reboot flag is writable and
        // Windows chooses the best matching driver. Never force a downgrade.
        let result = unsafe {
            UpdateDriverForPlugAndPlayDevicesW(
                None,
                &HSTRING::from(ID),
                &HSTRING::from(inf.as_os_str()),
                INSTALLFLAG_NONINTERACTIVE,
                Some(&mut reboot),
            )
        };
        if let Err(e) = result {
            if let Some((list, mut data)) = created {
                // SAFETY: remove only the new instance from this invocation.
                unsafe { SetupDiRemoveDevice(list.0, &mut data).ok() }
                    .context("could not remove the newly registered device after failure")?;
            }
            return Err(e.into());
        }
        if reboot.as_bool() {
            println!("Windows requested a restart. No restart was initiated.");
            std::process::exit(3010);
        }
        Ok(())
    }

    #[cfg(test)]
    fn install_section(build: u32, arch: u16) -> windows::core::Result<String> {
        let path = HSTRING::from(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../drivers/sunrise-vdd/SunriseVdd.inf"
            )
            .replace('/', "\\"),
        );
        let platform = SP_ALTPLATFORM_INFO_V3 {
            cbSize: size_of::<SP_ALTPLATFORM_INFO_V3>() as u32,
            Platform: 2, // VER_PLATFORM_WIN32_NT
            MajorVersion: 10,
            ProcessorArchitecture: arch,
            BuildNumber: build,
            ..Default::default()
        };
        // SAFETY: SetupAPI opens the project INF read-only. All contexts
        // refer to this handle and are discarded before it is closed.
        unsafe {
            let inf = SetupOpenInfFileW(&path, PCWSTR::null(), INF_STYLE_WIN4, None);
            if inf as isize == -1 {
                return Err(windows::core::Error::from_thread());
            }
            let selected = (|| {
                let mut manufacturer = INFCONTEXT::default();
                SetupFindFirstLineW(inf, w!("Manufacturer"), PCWSTR::null(), &mut manufacturer)?;
                let mut section = [0u16; 128];
                // windows-rs declares the older prefix type. SetupAPI uses
                // cbSize to read the V3 build number from the same buffer.
                SetupDiGetActualModelsSectionW(
                    &manufacturer,
                    Some(std::ptr::from_ref(&platform).cast()),
                    Some(&mut section),
                    None,
                    None,
                )?;
                let mut model = INFCONTEXT::default();
                SetupFindFirstLineW(inf, PCWSTR(section.as_ptr()), PCWSTR::null(), &mut model)?;
                let mut name = [0u16; 128];
                let mut len = 0;
                SetupGetStringFieldW(&model, 1, Some(&mut name), Some(&mut len))?;
                Ok(String::from_utf16_lossy(&name[..len as usize - 1]))
            })();
            SetupCloseInfFile(inf);
            selected
        }
    }

    #[test]
    fn setupapi_selects_the_reflector_for_each_target_build() {
        const X64: u16 = 9;
        for build in [19041, 19045] {
            assert_eq!(install_section(build, X64).unwrap(), "DisplayDevice10");
        }
        for build in [22000, 22621, 26100] {
            assert_eq!(install_section(build, X64).unwrap(), "DisplayDevice");
        }
        assert!(install_section(18363, X64).is_err());
        assert!(install_section(19041, 0).is_err()); // x86
    }

    #[test]
    fn matches_only_complete_hardware_ids() {
        let encode = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        assert!(matches_hardware_id(&encode(
            "other\0ROOT\\SUNRISEVDDBENCH\0\0"
        )));
        assert!(!matches_hardware_id(&encode("Root\\SunriseVddBench2\0\0")));
        assert!(!matches_hardware_id(&encode("Root\\SunriseVddBench\0")));
        assert!(!matches_hardware_id(&[1, 0, 0, 0, 0]));
    }
}
