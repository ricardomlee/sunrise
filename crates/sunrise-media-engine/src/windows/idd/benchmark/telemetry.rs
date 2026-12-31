//! Optional device-wide counters for single-NVIDIA-adapter test machines.
//! Never infer GPU activity from fence wait time, or substitute a zero for
//! a missing counter. Only this sampler thread calls NVML.
use crate::{
    cadence::{SECOND, WINDOW},
    windows::clock::Clock,
};
use ::windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;
use libloading::os::windows::Library;
use serde_json::{Value, json};
use std::{ffi::c_void, thread, time::Duration};

type Device = *mut c_void;
type Init = unsafe extern "C" fn() -> i32;
type Count = unsafe extern "C" fn(*mut u32) -> i32;
type Handle = unsafe extern "C" fn(u32, *mut Device) -> i32;
type Util = unsafe extern "C" fn(Device, *mut Utilization) -> i32;
type Encoder = unsafe extern "C" fn(Device, *mut u32, *mut u32) -> i32;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

struct Session {
    shutdown: Init,
    _module: Library,
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
        }
    }
}

pub(super) fn sample(clock: &Clock, epoch: u64) -> Value {
    read(clock, epoch).unwrap_or_else(|| json!({"available":false}))
}

fn read(clock: &Clock, epoch: u64) -> Option<Value> {
    // NVML API's unversioned utilization structure is two unsigned ints.
    // Balance our own init reference before unloading the system library.
    let (_session, device, utilization, encoder) = unsafe {
        let lib = Library::load_with_flags("nvml.dll", LOAD_LIBRARY_SEARCH_SYSTEM32.0).ok()?;
        let shutdown = *lib.get::<Init>(b"nvmlShutdown\0").ok()?;
        let init = *lib.get::<Init>(b"nvmlInit_v2\0").ok()?;
        let count = *lib.get::<Count>(b"nvmlDeviceGetCount_v2\0").ok()?;
        let handle = *lib.get::<Handle>(b"nvmlDeviceGetHandleByIndex_v2\0").ok()?;
        let utilization = *lib.get::<Util>(b"nvmlDeviceGetUtilizationRates\0").ok()?;
        let encoder = lib
            .get::<Encoder>(b"nvmlDeviceGetEncoderUtilization\0")
            .ok()
            .map(|p| *p);
        if init() != 0 {
            return None;
        }
        let session = Session {
            shutdown,
            _module: lib,
        };
        let mut n = 0;
        let mut device = std::ptr::null_mut();
        if count(&mut n) != 0 || n != 1 || handle(0, &mut device) != 0 || device.is_null() {
            return None;
        }
        (session, device, utilization, encoder)
    };
    let mut gpu = Vec::with_capacity(10);
    let mut enc = Vec::with_capacity(10);
    // Allow at least a second of steady-state work before the first read.
    for i in 0..10 {
        let target = epoch + 5 * SECOND / 4 + i * SECOND / 2;
        let now = clock.now();
        if now < target {
            thread::sleep(Duration::from_nanos((target - now) * 100));
        }
        if clock.now() >= target + SECOND / 4 {
            continue;
        }
        let mut util = Utilization::default();
        let mut value = 0;
        let mut period = 0;
        let ok = unsafe { utilization(device, &mut util) == 0 };
        let enc_ok = encoder.is_some_and(|f| unsafe { f(device, &mut value, &mut period) == 0 });
        if clock.now() >= epoch + WINDOW {
            break;
        }
        if ok && util.gpu <= 100 {
            gpu.push(util.gpu);
        }
        if enc_ok && value <= 100 {
            enc.push(value);
        }
    }
    let mean = |v: &[u32]| (!v.is_empty()).then(|| v.iter().sum::<u32>() as f64 / v.len() as f64);
    Some(json!({
        "available": !gpu.is_empty(), "gpu_samples":gpu, "encoder_samples":enc,
        "gpu_pct":mean(&gpu), "encoder_pct":mean(&enc)
    }))
}
