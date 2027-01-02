//! A session owns only the keys and buttons it pressed. Browser key names are
//! mapped here, never accepted as arbitrary Windows messages or flag values.
#[cfg(any(test, all(windows, feature = "capture-windows")))]
use anyhow::ensure;
use anyhow::{Result, bail};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Press {
    Key(u16, bool), // virtual key, extended
    Button(u8),
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Pad(crate::gamepad::Report),
    Toggle(Press, bool),
    Move(u16, u16),
    Relative(i16, i16),
    Wheel(i32),
}

fn key(code: &str) -> Option<Press> {
    let (vk, ext) = match code {
        "Backspace" => (8, false),
        "Tab" => (9, false),
        "Enter" => (13, false),
        "NumpadEnter" => (13, true),
        "ShiftLeft" => (0xa0, false),
        "ShiftRight" => (0xa1, false),
        "ControlLeft" => (0xa2, false),
        "ControlRight" => (0xa3, true),
        "AltLeft" => (0xa4, false),
        "AltRight" => (0xa5, true),
        "MetaLeft" => (0x5b, true),
        "MetaRight" => (0x5c, true),
        "ContextMenu" => (0x5d, true),
        "Pause" => (0x13, false),
        "PrintScreen" => (0x2c, true),
        "ScrollLock" => (0x91, false),
        "IntlBackslash" => (0xe2, false),
        "Space" => (32, false),
        "PageUp" => (33, true),
        "PageDown" => (34, true),
        "End" => (35, true),
        "Home" => (36, true),
        "ArrowLeft" => (37, true),
        "ArrowUp" => (38, true),
        "ArrowRight" => (39, true),
        "ArrowDown" => (40, true),
        "Insert" => (45, true),
        "Delete" => (46, true),
        "CapsLock" => (20, false),
        "NumLock" => (144, true),
        "Escape" => (27, false),
        "Semicolon" => (186, false),
        "Equal" => (187, false),
        "Comma" => (188, false),
        "Minus" => (189, false),
        "Period" => (190, false),
        "Slash" => (191, false),
        "Backquote" => (192, false),
        "BracketLeft" => (219, false),
        "Backslash" => (220, false),
        "BracketRight" => (221, false),
        "Quote" => (222, false),
        "NumpadAdd" => (107, false),
        "NumpadSubtract" => (109, false),
        "NumpadMultiply" => (106, false),
        "NumpadDivide" => (111, true),
        "NumpadDecimal" => (110, false),
        _ => match code.as_bytes() {
            [b'K', b'e', b'y', c @ b'A'..=b'Z'] => (*c as u16, false),
            [b'D', b'i', b'g', b'i', b't', c @ b'0'..=b'9'] => (*c as u16, false),
            [b'N', b'u', b'm', b'p', b'a', b'd', c @ b'0'..=b'9'] => {
                (96 + (*c - b'0') as u16, false)
            }
            [b'F', b'1'..=b'9'] | [b'F', b'1', b'0'..=b'9'] | [b'F', b'2', b'0'..=b'4'] => {
                (111 + code[1..].parse::<u16>().ok()?, false)
            }
            _ => return None,
        },
    };
    Some(Press::Key(vk, ext))
}

pub fn parse(msg: &str) -> Option<Action> {
    if let Some(fields) = msg.strip_prefix("pad ") {
        return crate::gamepad::Report::parse(fields).map(Action::Pad);
    }
    let parts = msg.split(' ').collect::<Vec<_>>();
    let toggle = |k, state: &str| {
        Some(Action::Toggle(
            k,
            match state {
                "0" => false,
                "1" => true,
                _ => return None,
            },
        ))
    };
    match parts.as_slice() {
        ["key", code, v] => toggle(key(code)?, v),
        ["button", button @ ("0" | "1" | "2"), v] => toggle(Press::Button(button.parse().ok()?), v),
        ["move", x, y] => Some(Action::Move(x.parse().ok()?, y.parse().ok()?)),
        ["rel", dx, dy] => {
            let delta = |s: &str| s.parse::<i16>().ok().filter(|n| (-8192..=8192).contains(n));
            let (x, y) = (delta(dx)?, delta(dy)?);
            (x != 0 || y != 0).then_some(Action::Relative(x, y))
        }
        ["wheel", delta] => {
            let n = delta.parse::<i32>().ok()?;
            ((-1200..=1200).contains(&n) && n != 0).then_some(Action::Wheel(n))
        }
        _ => None,
    }
}

// The game trial has no generic input device. Only these physical game
// keys have a scan code, even if a modified client sends desktop commands.
#[cfg(any(test, all(windows, feature = "native-nvenc")))]
fn kart_scan(action: Action) -> Option<(u16, u16, bool)> {
    let Action::Toggle(Press::Key(vk, extended), down) = action else {
        return None;
    };
    let scan = match (vk, extended) {
        (37, true) => 0x14b, // left
        (38, true) => 0x148,
        (39, true) => 0x14d,
        (40, true) => 0x150,
        (32, false) => 0x39, // fire
        (78, false) => 0x31, // nitro
        (86, false) => 0x2f, // drift
        (66, false) => 0x30, // look back
        (8, false) => 0x0e,  // rescue
        _ => return None,
    };
    Some((vk, scan, down))
}

type Device = Box<dyn FnMut(Action) -> Result<()> + Send>;

// A pause is local to the original live companion socket. No keys, mouse
// buttons or controller reports remain held during this interval.
pub const PAUSE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

// Only these fixed reasons can cross the authenticated companion. Keep
// Windows errors, credential material and foreground identities local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(windows, feature = "native-nvenc")), allow(dead_code))]
pub(crate) enum GrantError {
    Unavailable,
    Mismatch,
    Foreground,
    Device,
    Busy,
    Retry(u8),
    NotTrusted,
}

#[cfg_attr(not(all(windows, feature = "native-nvenc")), allow(dead_code))]
pub(crate) enum Proof<'a> {
    Manual(&'a str),
    Remember([u8; 32], &'a str),
    Trusted([u8; 32]),
}

impl std::fmt::Display for GrantError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "administrator control unavailable ({self:?})")
    }
}

impl std::error::Error for GrantError {}

impl GrantError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Unavailable => "input unavailable",
            Self::Mismatch => "input mismatch",
            Self::Foreground => "input protected",
            Self::Device => "input device",
            Self::Busy => "input busy",
            Self::NotTrusted => "input untrusted",
            Self::Retry(seconds) => return format!("input retry {seconds}"),
        }
        .into()
    }
}

#[cfg(all(windows, feature = "native-nvenc"))]
pub mod broker;
#[cfg(not(all(windows, feature = "native-nvenc")))]
pub mod broker {
    pub enum Lease {}
    impl Lease {
        pub fn open(
            _: &crate::video::Stats,
            _: super::Proof<'_>,
        ) -> Result<Self, super::GrantError> {
            Err(super::GrantError::Unavailable)
        }
        pub fn known(_: &[u8; 32]) -> bool {
            false
        }
        pub fn forget(_: &[u8; 32]) -> bool {
            false
        }
        pub fn binding(&self) -> Option<[u8; 32]> {
            match *self {}
        }
        pub fn heartbeat(&mut self) -> bool {
            match *self {}
        }
        pub fn pause(&mut self) -> bool {
            match *self {}
        }
        pub fn resume(&mut self) -> bool {
            match *self {}
        }
        pub fn apply(&mut self, _: &str) -> bool {
            match *self {}
        }
    }
}

#[cfg(all(windows, feature = "native-nvenc"))]
mod foreground;
#[cfg(all(windows, feature = "native-nvenc"))]
pub(crate) mod tray;
#[cfg(all(windows, feature = "native-nvenc"))]
pub use foreground::Foreground;

// Public desktop requires the native VDD. Other builds cannot switch focus.
#[cfg(not(all(windows, feature = "native-nvenc")))]
#[derive(Default)]
pub struct Foreground;

#[cfg(not(all(windows, feature = "native-nvenc")))]
impl Foreground {
    pub fn after_refusal(fallback: &'static str) -> &'static str {
        fallback
    }
    pub fn blocked(&mut self, _: bool) -> Option<&'static str> {
        None
    }
    pub fn return_to_app(&mut self, _: &crate::video::Stats) -> bool {
        false
    }
}

pub fn controller(stats: &crate::video::Stats, host: &crate::Host) -> Result<Held<Device>> {
    let kart = host.options.kart_controls;
    if !kart && !host.options.game_controls {
        anyhow::ensure!(host.options.input, "desktop input unavailable");
        return Ok(Held::new(Box::new(device(stats, host)?)));
    }
    #[cfg(not(all(windows, feature = "native-nvenc")))]
    bail!("game controls require the native worker");
    #[cfg(all(windows, feature = "native-nvenc"))]
    {
        use windows::Win32::{
            Foundation::{HWND, LPARAM, WPARAM},
            UI::WindowsAndMessaging::*,
        };
        let (pid, raw) = crate::vdd::split::game_target(kart)?;
        let mut pad = host
            .pad
            .as_ref()
            .map(crate::gamepad::xbox::Lease::acquire)
            .transpose()?;
        let mut mouse = WindowMouse::default();
        Ok(Held::new(Box::new(move |action| {
            if let Action::Pad(r) = action {
                let Some(pad) = pad.as_mut() else {
                    bail!("no gamepad grant")
                };
                if r != Default::default() {
                    crate::vdd::split::verify_game_window(raw)?;
                }
                return pad.update(r);
            }
            if !matches!(action, Action::Toggle(_, false)) {
                crate::vdd::split::verify_game_window(raw)?;
            }
            let hwnd = HWND(raw as *mut _);
            let mut owner = 0;
            let (msg, wp, lp) = if let Action::Toggle(Press::Key(vk, ext), down) = action {
                let scan = if kart {
                    kart_scan(action)
                        .ok_or_else(|| anyhow::anyhow!("unsupported game control"))?
                        .1
                } else {
                    use windows::Win32::UI::Input::KeyboardAndMouse::{
                        MAPVK_VK_TO_VSC, MapVirtualKeyW,
                    };
                    // Browser shortcuts and system keys stay local.
                    if !game_key(vk) {
                        return Ok(());
                    }
                    let sc = unsafe { MapVirtualKeyW(vk.into(), MAPVK_VK_TO_VSC) };
                    if sc == 0 {
                        return Ok(());
                    }
                    (sc as u16 & 0xff) | if ext { 0x100 } else { 0 }
                };
                let flags = 1 | (u32::from(scan) << 16) | if down { 0 } else { 0xc0000000 };
                let vk = match vk {
                    0xa0 | 0xa1 => 16,
                    0xa2 | 0xa3 => 17,
                    value => value,
                };
                (
                    if down { WM_KEYDOWN } else { WM_KEYUP },
                    vk as usize,
                    flags as isize,
                )
            } else {
                ensure!(!kart, "mouse unavailable for kart");
                mouse.message(action)?
            };
            // Releases can reach the same game after it becomes obscured.
            // Never use foreground routing or system-wide SendInput here.
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut owner));
                ensure!(owner == pid && raw != 0, "game target gone");
                PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(lp))?;
            }
            Ok(())
        })))
    }
}

#[cfg(any(test, all(windows, feature = "native-nvenc")))]
fn game_key(vk: u16) -> bool {
    // Tab and Esc stay with the browser. No system menu, Alt, lock keys or function keys.
    matches!(vk, 8|13|32..=40|45..=46|48..=57|65..=90|96..=111|160..=163|186..=192|219..=222)
}

#[cfg(all(windows, feature = "native-nvenc"))]
#[derive(Default)]
struct WindowMouse {
    pos: Option<isize>,
    held: usize,
}

#[cfg(all(windows, feature = "native-nvenc"))]
impl WindowMouse {
    fn message(&mut self, action: Action) -> Result<(u32, usize, isize)> {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let mut extra = 0usize;
        let msg = match action {
            Action::Move(x, y) => {
                // Worker and Web host both require a 1920x1080 client at screen (0,0).
                let pixel = |v: u16, max: u32| (u32::from(v) * max + 32767) / 65535;
                self.pos = Some((pixel(x, 1919) | pixel(y, 1079) << 16) as isize);
                WM_MOUSEMOVE
            }
            Action::Toggle(Press::Button(i), down) => {
                let (mask, press, release) = match i {
                    0 => (1, WM_LBUTTONDOWN, WM_LBUTTONUP),
                    1 => (16, WM_MBUTTONDOWN, WM_MBUTTONUP),
                    2 => (2, WM_RBUTTONDOWN, WM_RBUTTONUP),
                    _ => bail!("invalid button"),
                };
                ensure!(self.pos.is_some(), "missing game position");
                if down {
                    self.held |= mask;
                    press
                } else {
                    self.held &= !mask;
                    release
                }
            }
            Action::Wheel(n) => {
                extra = (n as u16 as usize) << 16;
                WM_MOUSEWHEEL
            }
            _ => bail!("invalid game pointer event"),
        };
        Ok((
            msg,
            self.held | extra,
            self.pos
                .ok_or_else(|| anyhow::anyhow!("missing game position"))?,
        ))
    }
}

pub struct Held<F: FnMut(Action) -> Result<()>> {
    held: Vec<Press>,
    inject: F,
}
impl<F: FnMut(Action) -> Result<()>> Held<F> {
    pub fn new(inject: F) -> Self {
        Self {
            held: vec![],
            inject,
        }
    }
    pub fn apply(&mut self, action: Action) -> Result<()> {
        if let Action::Toggle(key, down) = action {
            let pos = self.held.iter().position(|p| *p == key);
            if !down && pos.is_none() {
                return Ok(());
            }
            if down && pos.is_some() && matches!(key, Press::Button(_)) {
                return Ok(());
            }
            (self.inject)(action)?;
            if let Some(i) = pos {
                if !down {
                    self.held.remove(i);
                }
            } else {
                self.held.push(key);
            }
            Ok(())
        } else {
            (self.inject)(action)
        }
    }
}
impl<F: FnMut(Action) -> Result<()>> Drop for Held<F> {
    fn drop(&mut self) {
        for key in self.held.drain(..).rev() {
            let _ = (self.inject)(Action::Toggle(key, false));
        }
    }
}

// Map both endpoints to pixels on the selected display, including displays
// that start at negative coordinates, before normalizing to the virtual desktop.
#[cfg(any(test, all(windows, feature = "capture-windows")))]
fn axis(n: u16, start: i32, end: i32, origin: i32, size: i32) -> Result<i32> {
    ensure!(
        (2..=65536).contains(&size)
            && end > start
            && start >= origin
            && end <= origin.saturating_add(size),
        "invalid desktop bounds"
    );
    let pixel =
        i64::from(start - origin) + (i64::from(n) * i64::from(end - start - 1) + 32767) / 65535;
    // Aim inside the destination pixel's 16-bit interval. Rounding toward
    // the desktop edge can land on the adjacent screen at an inner seam.
    let size = i64::from(size);
    Ok(if pixel == 0 {
        0
    } else if pixel == size - 1 {
        65535
    } else {
        ((2 * pixel + 1) * 32768 / size) as i32
    })
}

#[cfg(any(test, all(windows, feature = "capture-windows")))]
#[derive(Default)]
struct Pointer(Option<(u16, u16)>);

#[cfg(any(test, all(windows, feature = "capture-windows")))]
impl Pointer {
    fn position(&mut self, action: Action, pinned: bool) -> Result<Option<(u16, u16)>> {
        match action {
            Action::Move(x, y) => {
                self.0 = Some((x, y));
                Ok(self.0)
            }
            Action::Relative(..) => {
                // Windows can accelerate relative motion across a monitor
                // boundary. Never allow it on a pinned virtual display.
                ensure!(!pinned, "relative motion outside a pinned display");
                self.0 = None;
                Ok(None)
            }
            // A local mouse may have moved between the browser's last
            // pointer event and a click, long press or two-finger scroll.
            Action::Wheel(_) | Action::Toggle(Press::Button(_), true) if pinned => {
                ensure!(
                    self.0.is_some(),
                    "no pointer position on the virtual screen"
                );
                Ok(self.0)
            }
            // Key and button releases must still work after losing the screen.
            _ => Ok(None),
        }
    }
}

#[cfg(all(windows, feature = "capture-windows"))]
pub fn initialize() -> Result<()> {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
    }
    Ok(())
}

// The two local input tests share a process. Windows accepts the process
// DPI setting only once, even when tests run on different threads.
#[cfg(all(test, windows, feature = "native-nvenc"))]
pub(crate) fn initialize_input_tests() {
    static DPI: std::sync::Once = std::sync::Once::new();
    DPI.call_once(|| initialize().expect("initialize test process DPI awareness"));
}

#[cfg(all(windows, feature = "capture-windows"))]
#[derive(Clone, Copy)]
pub enum Target {
    Desktop(usize),
    Parsec(crate::parsec::Binding),
    #[cfg(feature = "native-nvenc")]
    Vdd(sunrise_media_engine::VddTarget),
}

#[cfg(all(windows, feature = "native-nvenc"))]
pub(crate) fn vdd_monitor(
    output: sunrise_media_engine::VddTarget,
    checks: Option<&mut crate::vdd::InputChecks>,
) -> Result<windows_capture::monitor::Monitor> {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint},
    };
    let (x, y) = if let Some(checks) = checks {
        checks.position(output)?
    } else {
        crate::session::ready()?;
        output.position()?
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let handle = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    unsafe {
        GetMonitorInfoW(handle, &mut info).ok()?;
    }
    let r = info.rcMonitor;
    let (width, height) = output.mode().size;
    ensure!(
        (r.left, r.top, r.right - r.left, r.bottom - r.top) == (x, y, width as i32, height as i32),
        "VDD bounds changed"
    );
    Ok(windows_capture::monitor::Monitor::from_raw_hmonitor(
        handle.0,
    ))
}

#[cfg(all(windows, feature = "capture-windows"))]
pub fn device(
    stats: &crate::video::Stats,
    host: &crate::Host,
) -> Result<impl FnMut(Action) -> Result<()> + Send + use<>> {
    mapped_device(
        stats.display.get().copied(),
        host.options.mode == crate::Mode::PublicDesktop,
        #[cfg(feature = "native-nvenc")]
        Some(host),
    )
}

#[cfg(all(windows, feature = "capture-windows"))]
fn mapped_device(
    target: Option<Target>,
    dedicated: bool,
    #[cfg(feature = "native-nvenc")] host: Option<&crate::Host>,
) -> Result<impl FnMut(Action) -> Result<()> + Send + use<>> {
    use windows::Win32::{
        Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };
    use windows_capture::monitor::Monitor;
    #[cfg(feature = "native-nvenc")]
    let mut pad = host
        .and_then(|h| h.pad.as_ref())
        .map(crate::gamepad::xbox::Lease::acquire)
        .transpose()?;
    #[cfg(feature = "native-nvenc")]
    if dedicated {
        ensure!(
            matches!(target,Some(Target::Vdd(out)) if out.is_only_output()),
            "dedicated VDD required"
        );
    }
    #[cfg(feature = "native-nvenc")]
    let mut checks = None;
    #[cfg(feature = "native-nvenc")]
    let privileged = host.is_none();
    let (monitor, pinned) = match target {
        Some(Target::Parsec(binding)) => {
            crate::session::ready()?;
            (binding.verify()?, true)
        }
        #[cfg(feature = "native-nvenc")]
        Some(Target::Vdd(output)) => {
            let monitor = vdd_monitor(output, None)?;
            // Keep the original serial checks if a helper cannot start.
            checks = crate::vdd::InputChecks::start().ok();
            (monitor, true)
        }
        // Monitor::index returns a DISPLAY number, not enumeration order.
        Some(Target::Desktop(number)) if number > 0 => {
            let monitor = Monitor::enumerate()?
                .into_iter()
                .find(|m| m.index().ok() == Some(number))
                .ok_or_else(|| anyhow::anyhow!("display gone"))?;
            (monitor, false)
        }
        _ => bail!("no display selected"),
    };
    let handle = monitor.as_raw_hmonitor() as usize;
    let mut pointer = Pointer::default();
    Ok(move |action| {
        #[cfg(feature = "native-nvenc")]
        if let Action::Pad(report) = action {
            ensure!(dedicated, "controller requires a dedicated desktop");
            if report != Default::default() {
                crate::session::ready()?;
                ensure!(
                    matches!(target,Some(Target::Vdd(out)) if out.is_only_output()),
                    "desktop changed"
                );
            }
            let Some(pad) = pad.as_mut() else {
                bail!("controller unavailable")
            };
            return pad.update(report);
        }
        if !matches!(action, Action::Toggle(_, false)) {
            match target {
                Some(Target::Parsec(binding)) => {
                    ensure!(binding.on_console(), "console changed during control")
                }
                #[cfg(feature = "native-nvenc")]
                Some(Target::Vdd(output)) => ensure!(
                    (!dedicated || output.is_only_output())
                        && vdd_monitor(output, checks.as_mut())?.as_raw_hmonitor() as usize
                            == handle,
                    "VDD changed during control"
                ),
                _ => {}
            }
        }
        let input = match action {
            Action::Toggle(Press::Key(vk, ext), down) => {
                let mut flags = KEYBD_EVENT_FLAGS::default();
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                if ext {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                }
            }
            other => {
                let mut mi = MOUSEINPUT::default();
                mi.dwFlags = match other {
                    Action::Move(..) => MOUSE_EVENT_FLAGS::default(),
                    Action::Relative(x, y) => {
                        mi.dx = i32::from(x);
                        mi.dy = i32::from(y);
                        MOUSEEVENTF_MOVE
                    }
                    Action::Wheel(delta) => {
                        mi.mouseData = delta as u32;
                        MOUSEEVENTF_WHEEL
                    }
                    Action::Toggle(Press::Button(0), true) => MOUSEEVENTF_LEFTDOWN,
                    Action::Toggle(Press::Button(0), false) => MOUSEEVENTF_LEFTUP,
                    Action::Toggle(Press::Button(1), true) => MOUSEEVENTF_MIDDLEDOWN,
                    Action::Toggle(Press::Button(1), false) => MOUSEEVENTF_MIDDLEUP,
                    Action::Toggle(Press::Button(2), true) => MOUSEEVENTF_RIGHTDOWN,
                    Action::Toggle(Press::Button(2), false) => MOUSEEVENTF_RIGHTUP,
                    _ => bail!("unsupported input"),
                };
                // Relative motion is allowed only after rechecking the sole
                // output. A newly attached monitor revokes this binding.
                if let Some((x, y)) = pointer.position(other, pinned && !dedicated)? {
                    let mut info = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    // SAFETY: Windows validates the captured monitor handle, info is initialized.
                    unsafe {
                        GetMonitorInfoW(HMONITOR(handle as *mut _), &mut info).ok()?;
                        let r = info.rcMonitor;
                        mi.dx = axis(
                            x,
                            r.left,
                            r.right,
                            GetSystemMetrics(SM_XVIRTUALSCREEN),
                            GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        )?;
                        mi.dy = axis(
                            y,
                            r.top,
                            r.bottom,
                            GetSystemMetrics(SM_YVIRTUALSCREEN),
                            GetSystemMetrics(SM_CYVIRTUALSCREEN),
                        )?;
                    }
                    mi.dwFlags |= MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE;
                }
                INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 { mi },
                }
            }
        };
        // SAFETY: the tag above matches the initialized union field.
        #[cfg(feature = "native-nvenc")]
        if privileged && !matches!(action, Action::Toggle(_, false)) {
            broker::check_foreground()?;
        }
        ensure!(
            unsafe { SendInput(&[input], size_of::<INPUT>() as i32) } == 1,
            "Windows declined input"
        );
        Ok(())
    })
}

#[cfg(not(all(windows, feature = "capture-windows")))]
pub fn initialize() -> Result<()> {
    bail!("input needs Windows capture")
}
#[cfg(not(all(windows, feature = "capture-windows")))]
pub fn device(_: &crate::video::Stats, _: &crate::Host) -> Result<fn(Action) -> Result<()>> {
    bail!("input needs Windows capture")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_window_filters_system_keys() {
        for key in [8, 13, 32, 37, 38, 65, 87, 90, 160, 161, 162, 163] {
            assert!(game_key(key));
        }
        for key in [9, 18, 20, 27, 91, 92, 115, 144, 164, 165] {
            assert!(!game_key(key));
        }
    }

    #[cfg(all(windows, feature = "native-nvenc"))]
    #[test]
    fn pointer_stays_in_game_with_button_chords() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let mut m = WindowMouse::default();
        let button = |i, down| Action::Toggle(Press::Button(i), down);
        assert!(m.message(button(0, true)).is_err());
        assert!(m.message(Action::Relative(1, 1)).is_err());
        let corner = (1079 << 16) | 1919;
        assert_eq!(
            m.message(Action::Move(65535, 65535)).unwrap(),
            (WM_MOUSEMOVE, 0, corner)
        );
        assert_eq!(
            m.message(button(2, true)).unwrap(),
            (WM_RBUTTONDOWN, 2, corner)
        );
        assert_eq!(
            m.message(button(0, true)).unwrap(),
            (WM_LBUTTONDOWN, 3, corner)
        );
        assert_eq!(m.message(Action::Move(0, 0)).unwrap(), (WM_MOUSEMOVE, 3, 0));
        assert_eq!(m.message(button(0, false)).unwrap(), (WM_LBUTTONUP, 2, 0));
        assert_eq!(
            m.message(Action::Wheel(-120)).unwrap(),
            (WM_MOUSEWHEEL, 0xff880002, 0)
        );
        assert_eq!(m.message(button(2, false)).unwrap(), (WM_RBUTTONUP, 0, 0));
    }

    #[test]
    fn kart_has_only_driving_keys() {
        for code in [
            "ArrowLeft",
            "ArrowUp",
            "ArrowRight",
            "ArrowDown",
            "KeyV",
            "KeyN",
            "KeyB",
            "Backspace",
            "Space",
        ] {
            for down in [0, 1] {
                let msg = format!("key {code} {down}");
                let (_, _, pressed) = kart_scan(parse(&msg).unwrap()).unwrap();
                assert_eq!(pressed, down == 1);
            }
        }
        for msg in [
            "key Escape 1",
            "key Tab 1",
            "key AltLeft 1",
            "key Enter 1",
            "key F4 1",
            "key KeyX 1",
            "move 0 0",
            "button 0 1",
            "rel 1 2",
            "wheel 1",
        ] {
            assert!(kart_scan(parse(msg).unwrap()).is_none());
        }
    }

    #[cfg(all(windows, feature = "native-nvenc"))]
    #[test]
    #[ignore = "needs an idle Sunrise VDD and console access, sends no input"]
    fn compare_vdd_input_validation() -> Result<()> {
        initialize()?;
        crate::session::ready()?;
        let output = sunrise_media_engine::VddSource::checked_target()?;
        let handle = vdd_monitor(output, None)?.as_raw_hmonitor();
        let mut checks = crate::vdd::InputChecks::start()?;
        let mut times = [Vec::new(), Vec::new()];
        for pair in 0..528 {
            // Alternate the order to distribute warm cache effects.
            for mode in [pair % 2, 1 - pair % 2] {
                let start = std::time::Instant::now();
                let monitor = vdd_monitor(output, (mode == 1).then_some(&mut checks))?;
                let us = start.elapsed().as_micros();
                assert_eq!(monitor.as_raw_hmonitor(), handle);
                if pair >= 16 {
                    times[mode].push(us);
                }
            }
        }
        for (mode, mut samples) in ["serial", "overlap"].into_iter().zip(times) {
            samples.sort_unstable();
            let n = samples.len();
            println!(
                "{mode} n={n} p50_us={} p95_us={} p99_us={} max_us={}",
                samples[n / 2 - 1],
                samples[n * 95 / 100],
                samples[n * 99 / 100],
                samples[n - 1]
            );
        }
        Ok(())
    }

    #[test]
    fn absolute_input_never_crosses_a_monitor_seam() {
        // Apply the same transform to both axes. Include left/above, right/
        // below and mixed-size screens with a nonzero virtual desktop origin.
        for (start, end, origin, size) in [
            (-1920, 0, -1920, 4480),
            (-1080, 0, -1080, 2520),
            (2560, 4480, 0, 4480),
            (1440, 2520, 0, 2520),
            (-220, 1060, -1080, 3000),
            (0, 1920, 0, 1920),
        ] {
            let mut last = start;
            for n in 0..=u16::MAX {
                let point = axis(n, start, end, origin, size).unwrap();
                let pixel = origin + ((i64::from(point) * i64::from(size)) >> 16) as i32;
                assert!((start..end).contains(&pixel));
                assert!(pixel >= last);
                if n == 0 {
                    assert_eq!(pixel, start);
                }
                last = pixel;
            }
            assert_eq!(last, end - 1);
        }
    }

    #[test]
    fn virtual_clicks_and_scroll_require_a_position_from_this_session() {
        let mut pointer = Pointer::default();
        let down = Action::Toggle(Press::Button(0), true);
        let up = Action::Toggle(Press::Button(0), false);
        assert!(pointer.position(down, true).is_err());
        assert!(pointer.position(Action::Wheel(80), true).is_err());
        assert_eq!(pointer.position(up, true).unwrap(), None);
        assert_eq!(pointer.position(down, false).unwrap(), None);
        for xy in [(0, 0), (32000, 22000), (65535, 65535)] {
            assert_eq!(
                pointer.position(Action::Move(xy.0, xy.1), true).unwrap(),
                Some(xy)
            );
            assert_eq!(pointer.position(down, true).unwrap(), Some(xy));
            assert_eq!(
                pointer.position(Action::Wheel(-120), true).unwrap(),
                Some(xy)
            );
            assert_eq!(pointer.position(up, true).unwrap(), None);
        }
    }

    #[test]
    fn relative_motion_is_signed_and_cannot_escape_a_pinned_display() {
        let mut pointer = Pointer::default();
        let delta = parse("rel -8192 51").unwrap();
        assert_eq!(delta, Action::Relative(-8192, 51));
        pointer.position(Action::Move(45, 90), true).unwrap();
        assert!(pointer.position(delta, true).is_err());
        assert_eq!(pointer.position(delta, false).unwrap(), None);
        assert_eq!(pointer.position(Action::Wheel(120), false).unwrap(), None);
        for invalid in [
            "rel -8193 0",
            "rel 0 8193",
            "rel 0 0",
            "rel 1",
            "rel -1 0 1",
            "rel 1.0 2",
        ] {
            assert_eq!(parse(invalid), None);
        }
    }

    #[test]
    fn bounds_and_validation() {
        assert_eq!(axis(0, -1920, 0, -1920, 3840).unwrap(), 0);
        assert_eq!(axis(65535, 0, 1920, -1920, 3840).unwrap(), 65535);
        assert!(axis(0, 0, 1920, -1920, 3840).unwrap() > 32767);
        assert!(axis(1, 0, 1920, 0, 500).is_err());
        for bad in [
            "move -1 2",
            "move 1 65536",
            "button 3 1",
            "key 10 1",
            "key F25 1",
            "key F01 1",
            "wheel 2147483647",
            "key KeyA 2",
            "key KeyA 0 extra",
        ] {
            assert_eq!(parse(bad), None);
        }
        assert_eq!(
            parse("key ArrowRight 1"),
            Some(Action::Toggle(Press::Key(39, true), true))
        );
    }
    #[test]
    fn additional_desktop_keys_never_reach_the_game_only_window() {
        for (code, vk, ext) in [
            ("MetaLeft", 0x5b, true),
            ("MetaRight", 0x5c, true),
            ("ContextMenu", 0x5d, true),
            ("F13", 0x7c, false),
            ("F24", 0x87, false),
            ("IntlBackslash", 0xe2, false),
            ("ScrollLock", 0x91, false),
            ("Pause", 0x13, false),
            ("PrintScreen", 0x2c, true),
        ] {
            let action = parse(&format!("key {code} 1")).unwrap();
            assert_eq!(action, Action::Toggle(Press::Key(vk, ext), true));
            assert!(!game_key(vk));
            assert_eq!(kart_scan(action), None);
        }
    }

    #[test]
    fn disconnect_releases_exactly_the_unreleased_inputs_in_reverse() {
        let mut log = vec![];
        {
            let mut held = Held::new(|event| {
                log.push(event);
                Ok(())
            });
            for m in [
                "key KeyB 0",
                "key ControlLeft 1",
                "key KeyA 1",
                "key KeyA 0",
                "button 0 1",
                "button 0 1",
            ] {
                held.apply(parse(m).unwrap()).unwrap();
            }
        }
        let expected = [
            "key ControlLeft 1",
            "key KeyA 1",
            "key KeyA 0",
            "button 0 1",
            "button 0 0",
            "key ControlLeft 0",
        ];
        assert_eq!(log, expected.map(|s| parse(s).unwrap()));
    }
}
