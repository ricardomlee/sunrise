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
        size > 1 && end > start && start >= origin && end <= origin.saturating_add(size),
        "invalid desktop bounds"
    );
    let pixel =
        i64::from(start - origin) + (i64::from(n) * i64::from(end - start - 1) + 32767) / 65535;
    Ok(((pixel * 65535 + i64::from(size - 1) / 2) / i64::from(size - 1)) as i32)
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
pub fn device(number: usize) -> Result<impl FnMut(Action) -> Result<()> + Send> {
    use windows::Win32::{
        Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };
    use windows_capture::monitor::Monitor;
    // Monitor::index returns the DISPLAY number. from_index uses enumeration
    // order, which can differ when a secondary monitor is left of the primary.
    ensure!(number > 0, "no display selected");
    let monitor = Monitor::enumerate()?
        .into_iter()
        .find(|m| m.index().ok() == Some(number))
        .ok_or_else(|| anyhow::anyhow!("display gone"))?;
    let handle = monitor.as_raw_hmonitor() as usize;
    Ok(move |action| {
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
                    Action::Move(x, y) => {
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
                        MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE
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
pub fn device(_: usize) -> Result<fn(Action) -> Result<()>> {
    bail!("input needs Windows capture")
}

#[cfg(test)]
mod tests {
    use super::*;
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
