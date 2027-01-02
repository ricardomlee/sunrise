//! A viewer may ask Windows to reactivate the ordinary app it just left.
//! Never accept a PID or HWND from the network. No elevated worker is involved.
use super::Target;
use crate::video::Stats;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    },
    UI::{Input::KeyboardAndMouse::IsWindowEnabled, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    raw: isize,
    pid: u32,
    thread: u32,
}

pub(super) fn elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    let mut info = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: the token is opened for query only and closed on both paths.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut info).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        result.ok().map(|_| info.TokenIsElevated != 0)
    }
}

impl Window {
    fn identify(hwnd: HWND) -> Option<Self> {
        let mut pid = 0;
        // SAFETY: Windows checks the handle. Only a writable PID is supplied.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (thread != 0 && pid != 0).then_some(Self {
            raw: hwnd.0 as isize,
            pid,
            thread,
        })
    }

    fn current() -> Option<Self> {
        Self::identify(unsafe { GetForegroundWindow() })
    }

    fn admin(self) -> Option<bool> {
        // SAFETY: open for query only and close the owned process handle once.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, self.pid).ok()?;
            let result = elevated(process);
            let _ = CloseHandle(process);
            result
        }
    }

    fn menu_active(self) -> bool {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: read only the foreground thread's GUI state. An active
        // popup can own focus even with the main window minimized.
        unsafe { GetGUIThreadInfo(self.thread, &mut info) }.is_ok()
            && (info.flags & (GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE)).0 != 0
    }

    fn usable(self) -> bool {
        let hwnd = HWND(self.raw as _);
        Self::identify(hwnd) == Some(self)
            && self.admin() == Some(false)
            && unsafe {
                IsWindowVisible(hwnd).as_bool()
                    && !IsIconic(hwnd).as_bool()
                    && IsWindowEnabled(hwnd).as_bool()
            }
    }
}

#[derive(Default)]
pub struct Foreground {
    previous: Option<Window>,
    offer: Option<(Window, Instant)>,
}

impl Foreground {
    // Diagnose a failed grant, heartbeat or active event only. Never change
    // the worker's decision or ask it to interact with a protected owner.
    pub fn after_refusal(fallback: &'static str) -> &'static str {
        if Window::current().is_some_and(Window::menu_active) {
            "input protected menu"
        } else {
            fallback
        }
    }

    // Called at control acquisition, on a heartbeat while controlling and
    // on failed input. Keep token queries out of the pointer motion path.
    pub fn blocked(&mut self, refresh: bool) -> Option<&'static str> {
        let current = Window::current()?;
        if !refresh && self.previous == Some(current) {
            return None;
        }
        match current.admin() {
            Some(false) => self.previous = Some(current),
            Some(true) if elevated(unsafe { GetCurrentProcess() }) == Some(false) => {
                if current.menu_active() {
                    return Some("input elevated menu");
                }
                if self.previous.is_some_and(Window::usable) {
                    self.offer = Some((current, Instant::now()));
                    return Some("input elevated return");
                }
                return Some("input elevated");
            }
            None if current.menu_active() => {
                // A SYSTEM tray icon can own a popup even though opening the
                // process token is denied. SendInput can still report success.
                self.offer = None;
                return Some("input protected menu");
            }
            _ => self.previous = None,
        }
        None
    }

    fn take(&mut self, current: Option<Window>, now: Instant) -> Option<Window> {
        let (blocked, at) = self.offer.take()?;
        let app = self.previous.take()?;
        (Some(blocked) == current
            && app.pid != blocked.pid
            && now.duration_since(at) < Duration::from_secs(15))
        .then_some(app)
    }

    pub fn return_to_app(&mut self, stats: &Stats) -> bool {
        let current = Window::current();
        let Some(app) = self.take(current, Instant::now()) else {
            return false;
        };
        if !matches!(stats.display.get(), Some(Target::Vdd(v)) if v.is_only_output())
            || crate::session::ready().is_err()
            || current.and_then(Window::admin) != Some(true)
            || current.is_some_and(Window::menu_active)
            || !app.usable()
            || Window::current() != current
        {
            return false;
        }
        // SAFETY: the target is a revalidated ordinary window. Windows can
        // decline focus. Never force it, close a window or synthesize keys.
        let granted = unsafe { SetForegroundWindow(HWND(app.raw as _)) };
        granted.as_bool() && Window::current() == Some(app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_is_single_use_and_bound_to_the_foreground_and_deadline() {
        let app = Window {
            raw: 12,
            pid: 7,
            thread: 1,
        };
        let admin = Window {
            raw: 13,
            pid: 8,
            thread: 2,
        };
        let start = Instant::now();
        for (front, age, target) in [
            (Some(admin), 0, Some(app)),
            (Some(admin), 15, None),
            (Some(app), 0, None),
            (None, 0, None),
            (Some(Window { thread: 3, ..admin }), 0, None),
        ] {
            let mut f = Foreground {
                previous: Some(app),
                offer: Some((admin, start)),
            };
            assert_eq!(f.take(front, start + Duration::from_secs(age)), target);
            assert_eq!(f.take(Some(admin), start), None);
        }
        assert_eq!(Foreground::default().take(Some(admin), start), None);
    }
}
