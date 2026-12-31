//! Observe session display notifications. Never request a wakeup or keep-awake.
use ::windows::Win32::{
    Foundation::{ERROR_SUCCESS, HANDLE},
    System::{Power::*, SystemServices::GUID_SESSION_DISPLAY_STATUS},
    UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_POWERSETTINGCHANGE},
};
use std::{
    ffi::c_void,
    ptr,
    sync::atomic::{AtomicU32, Ordering},
};

// One observer per benchmark process. The OS callback never borrows run state.
static STATE: AtomicU32 = AtomicU32::new(u32::MAX);
pub fn state() -> Option<u32> {
    match STATE.load(Ordering::Relaxed) {
        s @ 0..=2 => Some(s),
        _ => None,
    }
}

unsafe extern "system" fn notify(_: *const c_void, kind: u32, data: *const c_void) -> u32 {
    if kind == PBT_POWERSETTINGCHANGE && !data.is_null() {
        let setting = data.cast::<POWERBROADCAST_SETTING>();
        // The notification ends with a variable-length array. Read the
        // complete DWORD only when the provider reports four bytes.
        unsafe {
            if (*setting).PowerSetting == GUID_SESSION_DISPLAY_STATUS && (*setting).DataLength == 4
            {
                let value = (&raw const (*setting).Data).cast::<u32>().read_unaligned();
                STATE.store(value, Ordering::Relaxed);
            }
        }
    }
    0
}

pub struct Observer {
    handle: HPOWERNOTIFY,
    _params: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
}
impl Observer {
    pub fn start() -> Option<Self> {
        let mut params = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(notify),
            Context: ptr::null_mut(),
        });
        let mut handle = ptr::null_mut();
        let status = unsafe {
            PowerSettingRegisterNotification(
                &GUID_SESSION_DISPLAY_STATUS,
                DEVICE_NOTIFY_CALLBACK,
                HANDLE(ptr::from_mut(params.as_mut()).cast()),
                &mut handle,
            )
        };
        (status == ERROR_SUCCESS).then(|| Self {
            handle: HPOWERNOTIFY(handle as isize),
            _params: params,
        })
    }
}
impl Drop for Observer {
    fn drop(&mut self) {
        unsafe {
            let _ = PowerSettingUnregisterNotification(self.handle);
        }
    }
}
