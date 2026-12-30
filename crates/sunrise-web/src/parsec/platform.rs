//! Read-only Win32 discovery. No driver control, session switching or display changes.
use super::{near_black, parsec_device, unique};
use crate::capture::WindowsCaptureSource;
use anyhow::{Context, Result, ensure};
use std::{mem::size_of, time::Duration};
use windows::{
    Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
            QueryDisplayConfig,
        },
        Graphics::Gdi::{
            DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER,
            DISPLAY_DEVICE_REMOTE, DISPLAY_DEVICEW, EnumDisplayDevicesW,
        },
        System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId},
    },
    core::PCWSTR,
};
use windows_capture::monitor::Monitor;

// A handle value is only used for equality. Never reconstruct a Monitor from
// the saved value. Re-enumerate and pass the newly verified handle to WGC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    handle: usize,
    session: u32,
    number: usize,
    adapter: (i32, u32),
    source: u32,
    pub(super) target: u32,
}

impl Binding {
    pub fn on_console(self) -> bool {
        // SAFETY: this call has no pointer parameters and returns a session ID.
        unsafe { WTSGetActiveConsoleSessionId() == self.session }
    }

    pub fn verify(self) -> Result<Monitor> {
        let (current, monitor) = resolve()?;
        ensure!(
            self == current,
            "Parsec display changed. Recheck before restarting the host"
        );
        Ok(monitor)
    }

    pub fn capture(self) -> Result<WindowsCaptureSource> {
        let capture = WindowsCaptureSource::wgc_monitor(self.verify()?, 2500)?;
        self.verify()?;
        Ok(capture)
    }
}

fn wide(s: &[u16]) -> Result<String> {
    Ok(String::from_utf16(
        &s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())],
    )?)
}

fn active_adapters() -> Result<Vec<(String, String)>> {
    let mut adapters = Vec::new();
    for n in 0.. {
        let mut display = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: a null device requests adapters. display has its size set
        // and is writable for the call. A child query would name the monitor.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), n, &mut display, 0) }.as_bool() {
            break;
        }
        let flags = display.StateFlags;
        if flags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
            && !flags.contains(DISPLAY_DEVICE_REMOTE)
            && !flags.contains(DISPLAY_DEVICE_MIRRORING_DRIVER)
        {
            adapters.push((wide(&display.DeviceName)?, wide(&display.DeviceString)?));
        }
    }
    Ok(adapters)
}

// A cloned desktop can have one HMONITOR but more than one active target.
// Confirm the selected source has exactly one path. Fail closed on a racing
// topology change, including ERROR_INSUFFICIENT_BUFFER.
fn single_path(device: &str) -> Result<DISPLAYCONFIG_PATH_INFO> {
    let mut n = 0;
    let mut m = 0;
    // SAFETY: output counts are valid for this call.
    unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m) }.ok()?;
    ensure!(n > 0 && m > 0, "no active Windows display paths");
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
    // SAFETY: n and m are the capacities of the writable arrays. Windows
    // replaces them with the actual counts on success.
    unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut n,
            paths.as_mut_ptr(),
            &mut m,
            modes.as_mut_ptr(),
            None,
        )
    }
    .ok()?;
    let mut matches = Vec::new();
    for path in paths.into_iter().take(n as usize) {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: header is the first field of the corresponding repr(C)
        // packet, initialized with its full structure size.
        let status = unsafe { DisplayConfigGetDeviceInfo(&mut source.header) };
        ensure!(
            status == 0,
            "cannot identify active display source ({status})"
        );
        if wide(&source.viewGdiDeviceName)?.eq_ignore_ascii_case(device) {
            matches.push(path);
        }
    }
    unique(matches, "unmirrored Parsec display path")
}

pub(super) fn console_session() -> Result<u32> {
    let mut session = u32::MAX;
    // SAFETY: the caller owns this output buffer. Only query our own process.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }?;
    // SAFETY: no pointer parameters. MAX means no console is attached.
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    ensure!(
        session != 0 && session != u32::MAX && session == console && crate::video::local_active(),
        "Parsec capture requires your active local Windows console. An RDP or disconnected session cannot supply it"
    );
    Ok(session)
}

pub(super) fn has_active_parsec() -> Result<bool> {
    Ok(active_adapters()?
        .iter()
        .any(|(_, driver)| super::is_parsec(driver)))
}

pub fn resolve() -> Result<(Binding, Monitor)> {
    let session = console_session()?;
    let device = parsec_device(active_adapters()?)?;
    let path = single_path(&device)?;
    let monitor = unique(
        Monitor::enumerate()?.into_iter().filter(|m| {
            m.device_name()
                .is_ok_and(|name| name.eq_ignore_ascii_case(&device))
        }),
        "active Parsec monitor",
    )?;
    let adapter = path.targetInfo.adapterId;
    let binding = Binding {
        handle: monitor.as_raw_hmonitor() as usize,
        session,
        number: monitor.index()?,
        adapter: (adapter.HighPart, adapter.LowPart),
        source: path.sourceInfo.id,
        target: path.targetInfo.id,
    };
    ensure!(
        binding.number > 0 && binding.on_console(),
        "invalid console display"
    );
    Ok((binding, monitor))
}

pub fn check(probe: bool) -> Result<()> {
    let (binding, monitor) = resolve()?;
    println!(
        "Parsec VDD | console | DISPLAY{} | {}x{} | {} Hz",
        binding.number,
        monitor.width()?,
        monitor.height()?,
        monitor.refresh_rate()?
    );
    if !probe {
        return Ok(());
    }
    probe_binding(binding, || Ok(()))
}

pub(super) fn probe_binding(binding: Binding, ready: impl Fn() -> Result<()>) -> Result<()> {
    // Keep only counters. Repeated WGC frames are normal for a static desktop.
    ready()?;
    let mut capture = binding.capture()?;
    let mut visible = 0;
    let mut distinct = 0;
    let mut previous = None;
    const SAMPLES: usize = 20;
    for i in 0..SAMPLES {
        if i % 5 == 0 {
            ready()?;
            binding.verify()?;
        }
        let frame = capture.next_frame().context("Parsec WGC probe")?;
        ensure!(binding.on_console(), "console switched during probe");
        if Some(frame.frame_index) != previous {
            previous = Some(frame.frame_index);
            distinct += 1;
        }
        if !near_black(&frame.bgra, frame.width as usize, frame.height as usize)? {
            visible += 1;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    binding.verify()?;
    println!("WGC | non-black samples {visible}/{SAMPLES} | distinct timestamps {distinct}");
    ensure!(
        visible > 0,
        "all samples near black. Put a bright window on the virtual display and repeat the probe"
    );
    Ok(())
}
