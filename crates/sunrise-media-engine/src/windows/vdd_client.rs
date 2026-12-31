//! Explicit controller for a preinstalled lab driver. No device setup or
//! mode changes. Pin the pattern to the LUID and target returned by IddCx.
use super::{
    direct::{HEIGHT, WIDTH},
    window::{Pattern, Presenter},
};
use crate::{
    Presentation,
    vdd_protocol::{Reply, SIZE, Target},
};
use ::windows::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Display::*},
        Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, LUID},
        Storage::FileSystem::*,
        System::IO::DeviceIoControl,
    },
    core::{GUID, PCWSTR},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    thread,
    time::{Duration, Instant},
};

const INTERFACE: GUID = GUID::from_u128(0x7478a052_35f7_4d35_85f4_7d4c7b706351);
const QUERY: u32 = 0x00226000;
const ARM: u32 = 0x0022e004;

fn open() -> Result<OwnedHandle> {
    let mut len = 0;
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    let empty = PCWSTR::null();
    // Only the private Sunrise class is eligible. Refuse ambiguity.
    unsafe {
        ensure!(
            CM_Get_Device_Interface_List_SizeW(&mut len, &INTERFACE, empty, flags) == CR_SUCCESS
                && (2..=65536).contains(&len),
            "Sunrise VDD interface unavailable"
        );
        let mut buf = vec![0u16; len as usize];
        ensure!(
            CM_Get_Device_Interface_ListW(&INTERFACE, empty, &mut buf, flags) == CR_SUCCESS
                && buf.last() == Some(&0),
            "interface list changed"
        );
        ensure!(
            buf.split(|n| *n == 0).filter(|v| !v.is_empty()).count() == 1 && buf[0] != 0,
            "expected one active Sunrise VDD"
        );
        let h = CreateFileW(
            PCWSTR(buf.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}
fn request<'a>(file: &OwnedHandle, op: u32, buf: &'a mut [u8; SIZE]) -> Result<Reply<'a>> {
    let mut n = 0;
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            op,
            None,
            0,
            Some(buf.as_mut_ptr().cast()),
            SIZE as u32,
            Some(&mut n),
            None,
        )?;
    }
    Reply::parse(buf.get(..n as usize).context("oversize response")?)
}
fn location(Target(low, high, target): Target) -> Result<(i32, i32)> {
    let luid = LUID {
        LowPart: low,
        HighPart: high,
    };
    let flags = QDC_ONLY_ACTIVE_PATHS;
    let (mut n, mut m) = (0, 0);
    unsafe { GetDisplayConfigBufferSizes(flags, &mut n, &mut m) }.ok()?;
    ensure!(n > 0 && m > 0, "no active paths");
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
    unsafe {
        QueryDisplayConfig(
            flags,
            &mut n,
            paths.as_mut_ptr(),
            &mut m,
            modes.as_mut_ptr(),
            None,
        )
    }
    .ok()?;
    paths.truncate(n as usize);
    modes.truncate(m as usize);
    let mut hits = paths
        .iter()
        .filter(|p| p.targetInfo.adapterId == luid && p.targetInfo.id == target);
    let path = hits.next().context("Sunrise VDD is not an active output")?;
    let t = &path.targetInfo;
    ensure!(
        hits.next().is_none()
            && t.targetAvailable.as_bool()
            && t.rotation == DISPLAYCONFIG_ROTATION_IDENTITY,
        "ambiguous, unavailable or rotated output"
    );
    ensure!(
        t.refreshRate.Denominator > 0
            && u64::from(t.refreshRate.Numerator) == 120 * u64::from(t.refreshRate.Denominator),
        "expected active 120 Hz signal"
    );
    let s = path.sourceInfo;
    ensure!(
        paths
            .iter()
            .filter(|p| p.sourceInfo.adapterId == s.adapterId && p.sourceInfo.id == s.id)
            .count()
            == 1,
        "cloned display rejected"
    );
    // QDC_ONLY_ACTIVE_PATHS without VIRTUAL_MODE_AWARE selects modeInfoIdx.
    let mode = modes
        .get(unsafe { s.Anonymous.modeInfoIdx } as usize)
        .context("no source mode")?;
    ensure!(
        mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
            && mode.adapterId == s.adapterId
            && mode.id == s.id,
        "wrong source mode"
    );
    let area = unsafe { mode.Anonymous.sourceMode };
    ensure!(
        (area.width, area.height) == (WIDTH, HEIGHT),
        "expected native 1920x1080"
    );
    Ok((area.position.x, area.position.y))
}

pub fn benchmark() -> Result<()> {
    let file = open()?;
    let mut buf = [0; SIZE];
    let initial = request(&file, QUERY, &mut buf)?;
    ensure!(matches!(initial.phase, 1 | 4 | 5), "driver busy");
    let target = initial.target;
    let expected = initial.generation.wrapping_add(1);
    let pos = location(target)?;
    let (presenter, _) = Presenter::start(Pattern {
        width: WIDTH,
        height: HEIGHT,
        present_fps: Some(120),
        presenter: Presentation::Flip,
        cover: Some(pos),
        create_capture_item: false,
    })?;
    thread::sleep(Duration::from_millis(150));
    ensure!(
        presenter.active() && location(target)? == pos && presenter.counts().presents > 0,
        "pattern unavailable"
    );
    let before = presenter.counts();
    let armed = request(&file, ARM, &mut buf)?;
    armed.matches(target, expected)?;
    ensure!(armed.phase == 2, "benchmark was not armed");
    let start = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(100));
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "driver report timed out"
        );
        ensure!(
            presenter.active() && location(target)? == pos,
            "display or presenter changed"
        );
        let reply = request(&file, QUERY, &mut buf)?;
        reply.matches(target, expected)?;
        match reply.phase {
            2 | 3 => continue,
            4 => {
                let counts = presenter.counts();
                ensure!(counts.occluded == before.occluded, "test pattern occluded");
                let mut result: serde_json::Value = serde_json::from_str(reply.text)?;
                ensure!(
                    result["source"] == "iddcx" && result["display_hz"] == 120,
                    "unexpected driver report"
                );
                result["presents_including_setup_and_poll"] =
                    serde_json::json!(counts.presents - before.presents);
                println!("{result}");
                return Ok(());
            }
            5 => bail!("IddCx benchmark failed: {}", reply.text),
            _ => bail!("monitor no longer assigned"),
        }
    }
}
