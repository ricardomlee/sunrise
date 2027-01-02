//! Pin all operations to the LUID and target returned by IddCx.
//! Only the dedicated desktop may negotiate a temporary native mode.
use super::clock::Clock;
#[cfg(feature = "bench")]
use super::{
    direct::{HEIGHT, WIDTH},
    window::{Pattern, Presenter},
};
#[cfg(feature = "bench")]
use crate::Presentation;
use crate::{
    modes::Mode as NativeMode,
    vdd_protocol::{Reply, SIZE, Target},
};
use ::windows::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Display::*},
        Foundation::{
            ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, GENERIC_READ, GENERIC_WRITE, HANDLE, LUID,
        },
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

mod modeset;

const INTERFACE: GUID = GUID::from_u128(0x7478a052_35f7_4d35_85f4_7d4c7b706351);
const MODES: u32 = 0x00226010;
const CODECS: u32 = 0x00226014;

const PACING: u32 = 0x00226018;

pub(super) fn supports_pacing() -> bool {
    open().is_ok_and(|file| pacing(&file))
}

fn pacing(file: &OwnedHandle) -> bool {
    request_bytes(file, PACING, &mut [0; SIZE])
        .and_then(Reply::for_wake)
        .is_ok()
}

pub(super) fn supports_direct_codecs() -> bool {
    let Ok(file) = open() else { return false };
    let mut buf = [0; SIZE];
    request_bytes(&file, CODECS, &mut buf)
        .and_then(Reply::for_wake)
        .is_ok()
}
const QUERY: u32 = 0x00226000;
#[cfg(feature = "bench")]
const ARM: u32 = 0x0022e004;
const LIVE: u32 = 0x0022e008;
const LIVE_WAIT: u32 = 0x0022e00c;
pub(super) const PREFIX: usize = 5 * size_of::<u64>();

fn breakdown(prefix: &[u8], before: u64, after: u64, clock: &Clock) -> Result<[u32; 5]> {
    ensure!(prefix.len() == PREFIX, "invalid timing header");
    let mut q = [0; 5];
    for (dst, field) in q.iter_mut().zip(prefix.chunks_exact(8)) {
        *dst = clock.timestamp(u64::from_le_bytes(field.try_into()?));
    }
    let [enter, locked, sleep, resumed, leave] = q;
    ensure!(
        before <= enter && q.is_sorted() && leave <= after,
        "invalid VDD QPC timeline"
    );
    let wait = resumed - sleep;
    Ok([
        enter - before,
        locked - enter,
        wait,
        leave - locked - wait,
        after - leave,
    ]
    .map(|t| (t / 10).min(u32::MAX as u64) as u32))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    pos: (i32, i32),
    mode: NativeMode,
    source: Target,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VddTarget(Target, Layout);

impl VddTarget {
    /// Only the device owner obtains the target ID. The network process
    /// resolves it independently against the current Windows display paths.
    pub fn identity(self) -> [u32; 3] {
        let Target(lo, hi, id) = self.0;
        [lo, hi as u32, id]
    }

    pub fn bind_sole_output([lo, hi, id]: [u32; 3]) -> Result<Self> {
        let target = Target(lo, hi as i32, id);
        let pos = validated_location(target, true)?;
        ensure!(pos.pos == (0, 0), "expected a dedicated VDD at the origin");
        Ok(Self(target, pos))
    }

    /// A game may replace the swap chain or change the signal. The
    /// adapter, target, source path, origin and sole-output policy stay fixed.
    pub fn current_sole(self) -> Result<Self> {
        let current = Self::bind_sole_output(self.identity())?;
        ensure!(self.same_path(current), "Sunrise display path changed");
        Ok(current)
    }

    pub fn same_path(self, other: Self) -> bool {
        self.0 == other.0
            && self.1.source == other.1.source
            && self.1.pos == (0, 0)
            && other.1.pos == (0, 0)
    }

    pub fn is_only_output(self) -> bool {
        validated_location(self.0, true).is_ok_and(|pos| pos == self.1)
    }

    pub fn position(self) -> Result<(i32, i32)> {
        ensure!(
            validated_location(self.0, false)? == self.1,
            "VDD output changed"
        );
        Ok(self.1.pos)
    }

    pub fn mode(self) -> NativeMode {
        self.1.mode
    }
}

pub(super) struct Device {
    file: OwnedHandle,
    pub timing: Option<[u32; 5]>,
    pub target: VddTarget,
    pub generation: u32,
}

impl Device {
    pub(super) fn sampling_rate(&self, fps: u32) -> u32 {
        let mode = self.target.mode();
        if mode.needs_sampling(fps) && pacing(&self.file) {
            mode.hz
        } else {
            0
        }
    }

    pub(super) fn open() -> Result<Self> {
        let file = open()?;
        let mut buf = [0; SIZE];
        let r = request(&file, QUERY, &mut buf)?;
        ensure!(matches!(r.phase, 1 | 4 | 5), "Sunrise VDD busy");
        let target = VddTarget(r.target, validated_location(r.target, false)?);
        Ok(Self {
            file,
            timing: None,
            target,
            generation: r.generation.wrapping_add(1),
        })
    }

    pub(super) fn exchange<'a>(
        &mut self,
        action: u32,
        ticket: crate::vdd_stream::Ticket,
        buf: &'a mut [u8],
        clock: &Clock,
    ) -> Result<&'a [u8]> {
        use crate::vdd_stream::{LIMIT, START};
        ensure!(buf.len() == LIMIT + PREFIX, "bad device allocation");
        let input = [
            action,
            ticket.generation,
            ticket.fps,
            ticket.bitrate,
            ticket.flags(),
        ];
        // Negotiate only on START. Never replay a failed read or change
        // the ABI after a successful start or a malformed response.
        let mut timed = self.timing.is_some() || action == START;
        loop {
            let prefix = if timed { PREFIX } else { 0 };
            let mut n = 0;
            let before = clock.now();
            // SAFETY: fixed-size METHOD_BUFFERED, exclusive synchronous file.
            let result = unsafe {
                DeviceIoControl(
                    HANDLE(self.file.as_raw_handle()),
                    if timed { LIVE_WAIT } else { LIVE },
                    Some(input.as_ptr().cast()),
                    size_of_val(&input) as u32,
                    Some(buf.as_mut_ptr().cast()),
                    (LIMIT + prefix) as u32,
                    Some(&mut n),
                    None,
                )
            };
            let after = clock.now();
            if timed
                && action == START
                && result.as_ref().is_err_and(|e| {
                    e.code() == ERROR_INVALID_FUNCTION.to_hresult()
                        || e.code() == ERROR_NOT_SUPPORTED.to_hresult()
                })
            {
                timed = false;
                continue;
            }
            result.context("native VDD stream IOCTL")?;
            if timed {
                ensure!(n as usize >= PREFIX, "missing timing header");
                self.timing = Some(breakdown(&buf[..PREFIX], before, after, clock)?);
            }
            return buf.get(prefix..n as usize).context("oversize VDD response");
        }
    }
}

#[cfg(test)]
#[test]
fn reject_short_or_out_of_order_driver_samples() -> Result<()> {
    let clock = Clock::new()?;
    let samples = |values: [u64; 5]| {
        values
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect::<Vec<_>>()
    };
    let good = samples([100, 110, 130, 160, 180]);
    assert!(breakdown(&good[..39], 0, u64::MAX, &clock).is_err());
    assert!(breakdown(&good, 0, clock.timestamp(180).saturating_sub(1), &clock).is_err());
    assert!(breakdown(&good, clock.timestamp(110), u64::MAX, &clock).is_err());
    assert!(breakdown(&samples([100, 130, 110, 160, 180]), 0, u64::MAX, &clock).is_err());
    let parts = breakdown(&good, clock.timestamp(90), clock.timestamp(200), &clock)?;
    assert_eq!(
        parts[2] as u64,
        (clock.timestamp(160) - clock.timestamp(130)) / 10
    );
    assert_eq!(
        parts[3] as u64,
        (clock.timestamp(180)
            - clock.timestamp(110)
            - (clock.timestamp(160) - clock.timestamp(130)))
            / 10
    );
    Ok(())
}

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
    Reply::parse(request_bytes(file, op, buf)?)
}
fn request_bytes<'a>(file: &OwnedHandle, op: u32, buf: &'a mut [u8; SIZE]) -> Result<&'a [u8]> {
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
    buf.get(..n as usize).context("oversize response")
}
#[cfg(feature = "bench")]
fn location(target: Target) -> Result<(i32, i32)> {
    Ok(validated_location(target, false)?.pos)
}
fn validated_location(Target(low, high, target): Target, sole: bool) -> Result<Layout> {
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
    ensure!(
        !sole || paths.len() == 1,
        "display wake requires Sunrise as the only active output"
    );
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
    let rate = t.refreshRate;
    ensure!(
        rate.Numerator.checked_rem(rate.Denominator) == Some(0),
        "invalid native refresh"
    );
    let hz = rate.Numerator / rate.Denominator;
    let signal = modes
        .get(unsafe { t.Anonymous.modeInfoIdx } as usize)
        .context("missing signal")?;
    ensure!(
        signal.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
            && signal.adapterId == luid
            && signal.id == target,
        "wrong target signal"
    );
    let active = unsafe { signal.Anonymous.targetMode.targetVideoSignalInfo.activeSize };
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
    let mode = NativeMode {
        size: (area.width, area.height),
        hz,
    };
    ensure!(
        mode.id().is_some() && mode.size == (active.cx, active.cy),
        "unlisted or scaled Sunrise mode"
    );
    Ok(Layout {
        mode,
        pos: (area.position.x, area.position.y),
        source: Target(s.adapterId.LowPart, s.adapterId.HighPart, s.id),
    })
}

// A console transferred from RDP can have an active target but no swap
// chain while the console display is asleep. This system command affects
// every output, so require exactly one active path to the private device.
// The caller checks the interactive desktop. Never change display modes.
pub(super) fn wake() -> Result<bool> {
    use ::windows::{
        Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::*,
        },
        core::w,
    };
    let file = open()?;
    let mut buf = [0; SIZE];
    // During a fullscreen switch the old chain is gone while Windows
    // prepares the new one. Wait on this same device instead of rebuilding
    // the entire worker lease (including the idle pipe poll) on every retry.
    let until = Instant::now() + Duration::from_millis(320);
    let mut lost = None;
    let initial = loop {
        let raw = request_bytes(&file, QUERY, &mut buf)?;
        if let Some(id) = Reply::lost_chain(raw) {
            ensure!(
                lost.get_or_insert(id) == &id,
                "VDD changed during reassignment"
            );
            ensure!(Instant::now() < until, "VDD swap chain still unavailable");
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        let status = Reply::for_wake(raw)?;
        ensure!(
            lost.is_none_or(|id| id == status.target && status.phase != 0),
            "VDD unavailable after reassignment"
        );
        break status;
    };
    let target = initial.target;
    let pos = validated_location(target, true)?;
    ensure!(matches!(initial.phase, 0 | 1 | 4 | 5), "Sunrise VDD busy");
    if initial.phase != 0 {
        return Ok(false);
    }
    // Let the default window procedure handle the command on our own
    // hidden window. No simulated input, broadcast or session switching.
    unsafe {
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;
        SendMessageW(
            window,
            WM_SYSCOMMAND,
            Some(WPARAM(SC_MONITORPOWER as usize)),
            Some(LPARAM(-1)),
        );
        DestroyWindow(window)?;
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(70));
        let status = Reply::for_wake(request_bytes(&file, QUERY, &mut buf)?)?;
        ensure!(status.target == target, "VDD changed while waking");
        if status.phase != 0 {
            ensure!(
                matches!(status.phase, 1 | 4 | 5) && validated_location(target, true)? == pos,
                "VDD unavailable after wake"
            );
            return Ok(true);
        }
    }
    bail!("no swap chain after display-on request")
}

#[cfg(feature = "bench")]
pub fn benchmark() -> Result<()> {
    let file = open()?;
    let mut buf = [0; SIZE];
    let initial = request(&file, QUERY, &mut buf)?;
    ensure!(matches!(initial.phase, 1 | 4 | 5), "driver busy");
    let target = initial.target;
    let expected = initial.generation.wrapping_add(1);
    let pos = location(target)?;
    ensure!(
        validated_location(target, false)?.mode == NativeMode::from_id(0).unwrap(),
        "benchmark requires 1080p120"
    );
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
                let mut result: serde_json::Value = serde_json::from_str(reply._text)?;
                ensure!(
                    result["source"] == "iddcx" && result["display_hz"] == 120,
                    "unexpected driver report"
                );
                result["presents_including_setup_and_poll"] =
                    serde_json::json!(counts.presents - before.presents);
                println!("{result}");
                return Ok(());
            }
            5 => bail!("IddCx benchmark failed: {}", reply._text),
            _ => bail!("monitor no longer assigned"),
        }
    }
}

#[cfg(test)]
#[test]
fn fullscreen_rebind_only_allows_mode_changes_on_the_same_path() {
    let layout = Layout {
        pos: (0, 0),
        source: Target(5, 6, 1),
        mode: NativeMode::from_id(0).unwrap(),
    };
    let original = VddTarget(Target(2, 3, 4), layout);
    let fullscreen = VddTarget(
        original.0,
        Layout {
            mode: NativeMode {
                size: (1280, 720),
                hz: 60,
            },
            ..layout
        },
    );
    assert_ne!(original, fullscreen);
    assert!(original.same_path(fullscreen) && fullscreen.same_path(original));
    assert!(!original.same_path(VddTarget(Target(2, 3, 7), layout)));
    assert!(!original.same_path(VddTarget(
        original.0,
        Layout {
            source: Target(5, 6, 2),
            ..layout
        }
    )));
    assert!(!original.same_path(VddTarget(
        original.0,
        Layout {
            pos: (1, 0),
            ..layout
        }
    )));
}
