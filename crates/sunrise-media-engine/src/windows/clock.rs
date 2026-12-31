use ::windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject},
    },
};
use anyhow::{Result, bail, ensure};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

pub struct Clock(u64);
impl Clock {
    pub fn new() -> Result<Self> {
        let mut hz = 0;
        unsafe { QueryPerformanceFrequency(&mut hz)? };
        ensure!(hz > 0, "QPC unavailable");
        Ok(Self(hz as u64))
    }
    pub fn now(&self) -> u64 {
        let mut ticks = 0;
        unsafe { QueryPerformanceCounter(&mut ticks) }.expect("QPC");
        if self.0 == 10_000_000 {
            ticks as u64
        } else {
            (ticks as u128 * 10_000_000 / self.0 as u128) as u64
        }
    }
}

// All events are auto-reset. A successful wait consumes exactly one signal.
pub struct Event(OwnedHandle);
impl Event {
    pub fn new() -> Result<Self> {
        let h = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h.0) }))
    }
    pub fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }
    pub fn signal(&self) -> ::windows::core::Result<()> {
        unsafe { SetEvent(self.handle()) }
    }
    pub fn poll(&self) -> Result<bool> {
        match unsafe { WaitForSingleObject(self.handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => bail!("event poll failed"),
        }
    }
    pub fn wait(&self) -> Result<()> {
        wait_any(&[self.handle()]).map(|_| ())
    }
}
pub fn wait_any(handles: &[HANDLE]) -> Result<usize> {
    let r = unsafe { WaitForMultipleObjects(handles, false, 5000) };
    ensure!(r != WAIT_TIMEOUT, "no WGC/NVENC event for 5 seconds");
    let index = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    ensure!(index < handles.len(), "event wait failed");
    Ok(index)
}
