//! Shared Win32 checks for interactive desktop capture and pinned input.
//! These functions only inspect the current process and input desktop.
use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::HANDLE,
    System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    },
};
use windows::{Win32::System::RemoteDesktop::*, core::PWSTR};

// Query our own session only. These two WTS fields are binary values.
fn get(field: WTS_INFO_CLASS) -> Option<u32> {
    let mut ptr = PWSTR::null();
    let mut len = 0;
    // SAFETY: WTS allocates the output. Only read the type associated
    // with the requested field after checking its size, then free once.
    unsafe {
        WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, field, &mut ptr, &mut len).ok()?;
        if ptr.is_null() {
            return None;
        }
        let result =
            if field == WTSConnectState && len as usize >= size_of::<WTS_CONNECTSTATE_CLASS>() {
                Some(ptr.0.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned().0 as u32)
            } else if field == WTSClientProtocolType && len as usize >= size_of::<u16>() {
                Some(u32::from(ptr.0.read_unaligned()))
            } else {
                None
            };
        WTSFreeMemory(ptr.0.cast());
        result
    }
}

pub fn disconnected() -> bool {
    get(WTSConnectState) == Some(WTSDisconnected.0 as u32)
}

#[cfg(feature = "monitor-test")]
pub fn rdp() -> bool {
    get(WTSClientProtocolType) == Some(WTS_PROTOCOL_TYPE_RDP)
}

const CONSOLE_REQUIRED: &str = "Virtual display capture requires your active local Windows console. An RDP or disconnected session cannot supply it";

pub(super) fn check_protocol() -> Result<()> {
    ensure!(
        get(WTSClientProtocolType) == Some(WTS_PROTOCOL_TYPE_CONSOLE),
        CONSOLE_REQUIRED
    );
    Ok(())
}

pub(super) fn active_session() -> Result<u32> {
    let mut session = u32::MAX;
    // SAFETY: the caller owns this output buffer. Only query our own process.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }?;
    // SAFETY: no pointer parameters. MAX means no console is attached.
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    ensure!(
        session != 0
            && session != u32::MAX
            && session == console
            && get(WTSConnectState) == Some(WTSActive.0 as u32),
        CONSOLE_REQUIRED
    );
    Ok(session)
}

pub fn console_session() -> Result<u32> {
    let session = active_session()?;
    check_protocol()?;
    Ok(session)
}

pub fn ready() -> Result<()> {
    still_ready(console_session()?)
}

// An independent, synchronous check of the *current* console. The
// RemoteFX case cannot be distinguished by SM_REMOTESESSION alone.
// See Microsoft "Detecting the Remote Desktop Services environment".
#[cfg(feature = "native-nvenc")]
pub fn verify_local(expected: u32) -> Result<()> {
    use windows::Win32::{
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW},
        UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION},
    };
    let (mut process, mut glass) = (0u32, 0u32);
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: own process, static names and an exactly sized DWORD
    // output buffer. No registry write, enumeration or retained handle.
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut process)?;
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::w!("SYSTEM\\CurrentControlSet\\Control\\Terminal Server"),
            windows::core::w!("GlassSessionId"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut glass).cast()),
            Some(&mut bytes),
        )
        .ok()
        .context("cannot verify local terminal session")?;
        ensure!(
            bytes == 4
                && process == expected
                && glass == expected
                && GetSystemMetrics(SM_REMOTESESSION) == 0,
            "terminal session changed"
        );
    }
    still_ready(expected)
}

#[cfg(all(test, feature = "native-nvenc"))]
#[test]
fn local_validation_rejects_invalid_console_ids() {
    assert!(verify_local(0).is_err());
    assert!(verify_local(u32::MAX).is_err());
}

// A split reader can check WTS before the request while the device is
// busy. Recheck the console binding and the input desktop on delivery.
pub fn still_ready(session: u32) -> Result<()> {
    ensure!(
        session != 0 && session != u32::MAX && unsafe { WTSGetActiveConsoleSessionId() } == session,
        "console session changed"
    );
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
