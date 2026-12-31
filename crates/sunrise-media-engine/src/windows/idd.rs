//! Private ABI between the WDK callbacks and the Rust NVENC worker. Only
//! aggregate JSON crosses this boundary. One worker lives on one thread.
mod benchmark;
mod shared;
mod swapchain;
pub(crate) use benchmark::pipeline_control;
pub(crate) use swapchain::worker_control;

use super::{
    clock::Clock,
    direct::{Origin, Run},
    gpu::Gpu,
};
use ::windows::{
    Win32::{
        Foundation::LUID,
        Graphics::Dxgi::{IDXGIDevice, IDXGIResource},
    },
    core::Interface,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

struct Worker {
    run: Option<Run>,
    dxgi: IDXGIDevice,
    gpu: Gpu,
    clock: Clock,
    // Only the in-process off-screen producer can set this. The driver ABI
    // has no way to request a bitstream or change the reported origin.
    control: Option<Control>,
}
struct Control {
    origin: Origin,
    verify: bool,
    warmup: Option<Vec<u8>>,
}
impl Worker {
    fn create(low: u32, high: i32) -> Result<Box<Self>> {
        let gpu = Gpu::for_adapter(
            true,
            Some(LUID {
                LowPart: low,
                HighPart: high,
            }),
        )?;
        let dxgi = gpu.device.cast()?;
        Ok(Box::new(Self {
            run: None,
            dxgi,
            gpu,
            clock: Clock::new()?,
            control: None,
        }))
    }
    fn accept(
        &mut self,
        begin: bool,
        resource: Option<&IDXGIResource>,
        number: u32,
        protected: bool,
    ) -> Result<Option<String>> {
        ensure!(!protected, "hardware-protected frame refused");
        if begin {
            ensure!(self.run.is_none(), "duplicate start");
            let (origin, verify) = match &self.control {
                None => (Origin::IddCx, false),
                Some(c) => (c.origin, c.verify),
            };
            self.run = Some(Run::new(&self.gpu, &self.clock, origin, verify)?);
        }
        let acquired = self.clock.now();
        let run = self.run.as_mut().context("inactive display benchmark")?;
        let Some(surface) = resource else {
            run.check_progress(acquired)?;
            return Ok(None);
        };
        if !run.push(surface, number, acquired, &self.clock)? {
            return Ok(None);
        }
        let (result, warmup) = self.run.take().context("no completed run")?.report()?;
        if let Some(control) = &mut self.control {
            control.warmup = warmup;
        }
        Ok(Some(result.to_string()))
    }
}

// SAFETY: the driver supplies a writable output pointer. The device pointer
// it receives stays borrowed until sunrise_worker_close on the same thread.
#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_worker_open(
    low: u32,
    high: i32,
    device: *mut *mut c_void,
) -> *mut c_void {
    if device.is_null() {
        return ptr::null_mut();
    }
    let Ok(Ok(worker)) = catch_unwind(|| Worker::create(low, high)) else {
        return ptr::null_mut();
    };
    unsafe {
        device.write(worker.dxgi.as_raw());
    }
    Box::into_raw(worker).cast()
}

// The C++ callback retains the original COM reference until this function
// returns, then releases it and acknowledges the frame, including on error.
// A null resource denotes an E_PENDING poll, never an encoded frame.
#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_worker_frame(
    worker: *mut c_void,
    begin: u32,
    surface: *mut c_void,
    number: u32,
    protected: u32,
    buffer: *mut u8,
    capacity: u32,
) -> i32 {
    if worker.is_null() || buffer.is_null() || capacity < 64 {
        return -1;
    }
    let w = unsafe { &mut *worker.cast::<Worker>() };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let resource = unsafe { IDXGIResource::from_raw_borrowed(&surface) };
        w.accept(begin != 0, resource, number, protected != 0)
    }));
    let (success, text) = match result {
        Ok(Ok(None)) => return 0,
        Ok(Ok(Some(data))) => (true, data),
        Ok(Err(e)) => (false, format!("{e:#}")),
        Err(_) => (false, String::from("worker panic")),
    };
    // Terminate any failed session before the caller releases the surface.
    drop(w.run.take());
    let bytes = text.as_bytes();
    let (success, bytes) = if bytes.len() > capacity as usize {
        (false, &b"report too long"[..])
    } else {
        (success, bytes)
    };
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
    }
    if success {
        bytes.len() as i32
    } else {
        -(bytes.len() as i32)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_worker_close(worker: *mut c_void) {
    if !worker.is_null() {
        // SAFETY: called exactly once for a successful open, after the loop.
        let _ = catch_unwind(|| drop(unsafe { Box::from_raw(worker.cast::<Worker>()) }));
    }
}
