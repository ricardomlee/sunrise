//! Explorer forwards tray clicks to other processes. Some of those menus
//! can capture the pointer even from the same user's elevated input worker.
//! Check only remote desktop right presses, before either injection path.
use super::{Action, Press};
use std::time::Duration;
use tokio::{sync::Semaphore, time::timeout};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    System::Com::*,
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

#[derive(Default)]
pub(crate) struct TrayGuard {
    last_move: Option<(u16, u16)>,
    right_release: Option<Decision>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Forward,
    Ignore,
    Warn,
}

impl TrayGuard {
    pub(crate) async fn filter(&mut self, action: Action) -> Decision {
        match action {
            Action::Move(x, y) => self.last_move = Some((x, y)),
            Action::Relative(..) => self.last_move = None,
            Action::Toggle(Press::Button(2), false) => {
                return self.right_release.take().unwrap_or(Decision::Ignore);
            }
            Action::Toggle(Press::Button(2), true) => {
                // A duplicate down after moving must never swallow the up
                // of an earlier press that reached Windows.
                if self.right_release.is_some() {
                    return Decision::Ignore;
                }
                if should_block(self.last_move).await {
                    self.right_release = Some(Decision::Ignore);
                    return Decision::Warn;
                }
                self.right_release = Some(Decision::Forward);
            }
            _ => {}
        }
        Decision::Forward
    }
}

fn tray_at(pt: POINT) -> Option<isize> {
    // SAFETY: hit-test actual windows, not a fixed rectangle in the game.
    // Stop at the parent boundary. Do not follow owned popup windows.
    let mut hwnd = unsafe { WindowFromPoint(pt) };
    for _ in 0..6 {
        if hwnd == HWND::default() {
            break;
        }
        let mut name = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
        if [
            "TopLevelWindowForOverflowXamlIsland",
            "NotifyIconOverflowWindow",
            "TrayNotifyWnd",
        ]
        .iter()
        .any(|class| name[..n].iter().copied().eq(class.encode_utf16()))
        {
            return Some(hwnd.0 as isize);
        }
        hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
    }
    None
}

fn cursor() -> Option<POINT> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt) }.ok().map(|_| pt)
}

fn expected(pos: (u16, u16)) -> POINT {
    // Per-monitor DPI aware, one verified display at (0,0).
    unsafe {
        pixel_at(
            pos,
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
        )
    }
}
fn pixel_at((x, y): (u16, u16), w: i32, h: i32) -> POINT {
    let pixel = |n: u16, extent: i32| {
        ((i64::from(n) * i64::from(extent.max(1) - 1) + 32767) / 65535) as i32
    };
    POINT {
        x: pixel(x, w),
        y: pixel(y, h),
    }
}

async fn should_block(position: Option<(u16, u16)>) -> bool {
    let Some(pt) = cursor() else { return true };
    let Some(tray) = tray_at(pt) else {
        // The move can still be queued in Windows when its click arrives.
        return position
            .map(expected)
            .is_some_and(|p| p != pt && tray_at(p).is_some());
    };
    if position.is_some_and(|p| expected(p) != pt) {
        return true;
    }
    // A stalled Explorer provider must not block the video runtime or
    // create unbounded background work. Never replay a timed-out click.
    static READER: Semaphore = Semaphore::const_new(1);
    let Ok(permit) = READER.try_acquire() else {
        return true;
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        known_ordinary_icon(pt, tray).unwrap_or(false)
    });
    !matches!(
        timeout(Duration::from_millis(100), task).await,
        Ok(Ok(true))
    ) || cursor() != Some(pt)
        || tray_at(pt) != Some(tray)
}

fn allowed(label: &str) -> bool {
    !label.trim().is_empty() && !label.to_ascii_lowercase().contains("nvidia")
}

fn button_at(pt: POINT, rect: RECT) -> bool {
    // Do not accept a whole screen, taskbar or overflow surface as an icon.
    let w = i64::from(rect.right) - i64::from(rect.left);
    let h = i64::from(rect.bottom) - i64::from(rect.top);
    (1..=384).contains(&w)
        && (1..=256).contains(&h)
        && (rect.left..rect.right).contains(&pt.x)
        && (rect.top..rect.bottom).contains(&pt.y)
}

fn known_ordinary_icon(pt: POINT, tray: isize) -> windows::core::Result<bool> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: initialize and balance COM on the same blocking thread.
    // ElementFromPoint sometimes returns the named desktop (#32769) even
    // over a visible NVIDIA button. Start at the actual shell window and
    // read only the label of a unique visible button containing this point.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let api: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        api.SetConnectionTimeout(60)?;
        api.SetTransactionTimeout(60)?;
        let root = GetAncestor(HWND(tray as _), GA_ROOT);
        let mut pid = 0;
        if root == HWND::default()
            || !IsWindowVisible(root).as_bool()
            || GetWindowThreadProcessId(root, Some(&mut pid)) == 0
            || pid == 0
        {
            return Ok(false);
        }
        let surface = api.ElementFromHandle(root)?;
        if surface.CurrentProcessId()? as u32 != pid {
            return Ok(false);
        }
        let condition = api.CreateTrueCondition()?;
        let buttons = surface.FindAll(TreeScope_Descendants, &condition)?;
        let count = buttons.Length()?;
        if !(1..=128).contains(&count) {
            return Ok(false);
        }
        let mut found = false;
        for index in 0..count {
            let hit = buttons.GetElement(index)?;
            if !button_at(pt, hit.CurrentBoundingRectangle()?)
                || hit.CurrentControlType()? != UIA_ButtonControlTypeId
                || hit.CurrentIsOffscreen()?.as_bool()
            {
                continue;
            }
            if found
                || hit.CurrentProcessId()? as u32 != pid
                || !hit
                    .CurrentClassName()?
                    .to_string()
                    .starts_with("SystemTray.")
                || !allowed(&hit.CurrentName()?.to_string())
            {
                return Ok(false);
            }
            found = true;
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_desktop_is_not_an_icon_and_adjacent_buttons_do_not_overlap() {
        let pt = POINT { x: 1568, y: 955 };
        assert!(!button_at(
            pt,
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080
            }
        ));
        assert!(!button_at(
            pt,
            RECT {
                left: 1528,
                top: 935,
                right: 1568,
                bottom: 975
            }
        ));
        assert!(button_at(
            pt,
            RECT {
                left: 1568,
                top: 935,
                right: 1608,
                bottom: 975
            }
        ));
        assert!(!button_at(
            pt,
            RECT {
                left: i32::MIN,
                top: 935,
                right: i32::MAX,
                bottom: 975
            }
        ));
    }

    #[test]
    fn driver_icon_or_unidentified_target_is_not_an_ordinary_click() {
        assert!(!allowed("NVIDIA 设置"));
        assert!(!allowed("nViDiA Control Panel"));
        assert!(!allowed("  "));
        assert!(allowed("声音"));
        assert!(allowed("Ordinary app"));
        assert_eq!(pixel_at((0, 0), 1920, 1080), POINT { x: 0, y: 0 });
        assert_eq!(
            pixel_at((65535, 65535), 1920, 1080),
            POINT { x: 1919, y: 1079 }
        );
        assert_eq!(
            pixel_at((65535, 65535), 3840, 2400),
            POINT { x: 3839, y: 2399 }
        );
        assert_eq!(
            pixel_at((32768, 32768), 2560, 1600),
            POINT { x: 1280, y: 800 }
        );
    }

    #[tokio::test]
    async fn suppressed_press_consumes_its_own_release_only() {
        let mut guard = TrayGuard {
            right_release: Some(Decision::Ignore),
            ..Default::default()
        };
        let right = |down| Action::Toggle(Press::Button(2), down);
        assert_eq!(guard.filter(right(true)).await, Decision::Ignore);
        assert_eq!(guard.filter(Action::Move(90, 1)).await, Decision::Forward);
        assert_eq!(
            guard.filter(Action::Toggle(Press::Button(0), true)).await,
            Decision::Forward
        );
        assert_eq!(guard.filter(right(false)).await, Decision::Ignore);
        assert_eq!(guard.filter(right(false)).await, Decision::Ignore);
        guard.right_release = Some(Decision::Forward);
        assert_eq!(guard.filter(right(true)).await, Decision::Ignore);
        assert_eq!(guard.filter(right(false)).await, Decision::Forward);
        assert_eq!(guard.last_move, Some((90, 1)));
        assert_eq!(
            guard.filter(Action::Relative(1, 2)).await,
            Decision::Forward
        );
        assert!(guard.last_move.is_none());
    }
}
