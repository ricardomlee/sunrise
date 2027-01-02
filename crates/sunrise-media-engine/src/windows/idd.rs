//! Private ABI between the WDK callbacks and the Rust NVENC worker. Only
//! the explicit live interface exports compressed pictures.
#[cfg(feature = "bench")]
mod benchmark;
#[cfg(feature = "bench")]
mod shared;
#[cfg(feature = "bench")]
pub(super) mod swapchain;
#[cfg(feature = "bench")]
pub(crate) use benchmark::pipeline_control;
#[cfg(feature = "bench")]
pub(crate) use swapchain::worker_control;

#[cfg(feature = "bench")]
use super::direct::{Origin, Run};
use super::{clock::Clock, gpu::Gpu};
use ::windows::{
    Win32::{
        Foundation::LUID,
        Graphics::Dxgi::{IDXGIDevice, IDXGIResource},
    },
    core::Interface,
};
use anyhow::Result;
#[cfg(feature = "bench")]
use anyhow::{Context, ensure};
use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

// The array has one entry per native target and the first one is preferred.
// The caller is the WDK shim linked into this same driver.
#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_mode(index: u32, out: *mut u32) -> u32 {
    if !out.is_null()
        && let Some(mode) = crate::modes::Mode::from_id(index)
    {
        let fields = [mode.size.0, mode.size.1, mode.hz];
        unsafe { ptr::copy_nonoverlapping(fields.as_ptr(), out, 3) };
    }
    crate::modes::COUNT as u32
}

struct Worker {
    #[cfg(feature = "bench")]
    run: Option<Run>,
    bridge: std::sync::Arc<crate::vdd_stream::Bridge>,
    live: Option<super::live::Producer>,
    dxgi: IDXGIDevice,
    gpu: Gpu,
    clock: Clock,
    // Only the in-process verification benchmark can set this.
    #[cfg(feature = "bench")]
    control: Option<Control>,
}
#[cfg(feature = "bench")]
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
            #[cfg(feature = "bench")]
            run: None,
            bridge: std::sync::Arc::default(),
            live: None,
            dxgi,
            gpu,
            clock: Clock::new()?,
            #[cfg(feature = "bench")]
            control: None,
        }))
    }
    #[cfg(feature = "bench")]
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

// The driver publishes the bridge under its device lock. It clears that
// pointer before closing the worker. No IOCTL ever touches Worker or COM.
#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_worker_bridge(worker: *mut c_void) -> *const c_void {
    let w = unsafe { &*worker.cast::<Worker>() };
    std::sync::Arc::as_ptr(&w.bridge).cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_live_cancel(pipe: *const c_void) {
    let _ = catch_unwind(|| unsafe { &*pipe.cast::<crate::vdd_stream::Bridge>() }.cancel());
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_live_io(
    pipe: *const c_void,
    input: *const u32,
    out: *mut u8,
    capacity: u32,
) -> u32 {
    use crate::vdd_stream::{Bridge, LIMIT, Ticket};
    if pipe.is_null() || input.is_null() || out.is_null() || capacity as usize != LIMIT {
        return 0;
    }
    catch_unwind(|| {
        // C++ copied the five DWORDs off the shared METHOD_BUFFERED buffer.
        let [action, generation, fps, bitrate, refresh] =
            unsafe { input.cast::<[u32; 5]>().read_unaligned() };
        if refresh > 1 {
            return 0;
        }
        let ticket = Ticket {
            generation,
            fps,
            bitrate,
            refresh: refresh != 0,
        };
        let bridge = unsafe { &*pipe.cast::<Bridge>() };
        let buf = unsafe { std::slice::from_raw_parts_mut(out, LIMIT) };
        bridge.exchange(action, ticket, buf).unwrap_or(0) as u32
    })
    .unwrap_or(0)
}

// Called only by the swap-chain thread, with the same surface lifetime as
// the benchmark below. No graphics reference can reach the IOCTL queue.
#[unsafe(no_mangle)]
unsafe extern "C" fn sunrise_live_frame(
    worker: *mut c_void,
    surface: *mut c_void,
    number: u32,
    protected: u32,
    generation: u32,
) -> i32 {
    let w = unsafe { &mut *worker.cast::<Worker>() };
    let result = catch_unwind(AssertUnwindSafe(|| {
        // A STOP + START can race acquisition, before the first GPU call.
        let current = w.bridge.current().filter(|t| t.generation == generation);
        let resource = unsafe { IDXGIResource::from_raw_borrowed(&surface) };
        super::live::Producer::pump(
            &mut w.live,
            &w.bridge,
            &w.gpu,
            &w.clock,
            current,
            resource.map(|r| (r, number)),
            protected != 0,
        )
    }));
    match result {
        Ok(Ok(published)) => i32::from(published),
        _ => -1,
    }
}

// The C++ callback retains the original COM reference until this function
// returns, then releases it and acknowledges the frame, including on error.
// A null resource denotes an E_PENDING poll, never an encoded frame.
#[cfg(feature = "bench")]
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
