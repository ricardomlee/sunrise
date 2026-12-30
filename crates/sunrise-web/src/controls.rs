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
            [b'F', b'1'..=b'9'] | [b'F', b'1', b'0'..=b'2'] => {
                (111 + code[1..].parse::<u16>().ok()?, false)
            }
            _ => return None,
        },
    };
    Some(Press::Key(vk, ext))
}

pub fn parse(msg: &str) -> Option<Action> {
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

#[cfg(all(windows, feature = "capture-windows"))]
#[derive(Clone, Copy)]
pub enum Target {
    Desktop(usize),
    Parsec(crate::parsec::Binding),
}

#[cfg(all(windows, feature = "capture-windows"))]
pub fn device(stats: &crate::video::Stats) -> Result<impl FnMut(Action) -> Result<()> + Send> {
    use windows::Win32::{
        Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };
    use windows_capture::monitor::Monitor;
    let (monitor, pinned) = match stats.display.get().copied() {
        Some(Target::Parsec(binding)) => {
            crate::parsec::managed::ready()?;
            (binding.verify()?, Some(binding))
        }
        // Monitor::index returns a DISPLAY number, not enumeration order.
        Some(Target::Desktop(number)) if number > 0 => {
            let monitor = Monitor::enumerate()?
                .into_iter()
                .find(|m| m.index().ok() == Some(number))
                .ok_or_else(|| anyhow::anyhow!("display gone"))?;
            (monitor, None)
        }
        _ => bail!("no display selected"),
    };
    let handle = monitor.as_raw_hmonitor() as usize;
    let mut pointer = Pointer::default();
    Ok(move |action| {
        if let Some(binding) = pinned {
            if !matches!(action, Action::Toggle(_, false)) {
                ensure!(binding.on_console(), "console changed during control");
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
                if let Some((x, y)) = pointer.position(other, pinned.is_some())? {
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
pub fn device(_: &crate::video::Stats) -> Result<fn(Action) -> Result<()>> {
    bail!("input needs Windows capture")
}

#[cfg(test)]
mod tests {
    use super::*;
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
            "key F13 1",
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
