//! Event-only WGC callback with acquisition on the encoder owner thread.
use super::{
    clock::{Clock, Event},
    gpu::{Gpu, Surface},
    window::Activity,
};
use crate::metrics::Frame;
use ::windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Graphics::{Direct3D11::ID3D11Texture2D, Dxgi::IDXGIDevice},
        System::WinRT::Direct3D11::*,
    },
    core::{IInspectable, Interface},
};
use anyhow::{Context, Result, ensure};
use std::sync::{Arc, atomic::Ordering};
const POOL_SIZE: i32 = 2;

pub struct Wgc {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    token: i64,
    available: Arc<Event>,
    replaced: std::cell::Cell<u64>,
    width: i32,
    height: i32,
    pub requested_short_interval: bool,
}
impl Wgc {
    pub fn start(
        gpu: &Gpu,
        w: u32,
        h: u32,
        item: GraphicsCaptureItem,
        activity: &Arc<Activity>,
    ) -> Result<Self> {
        ensure!(GraphicsCaptureSession::IsSupported()?, "WGC unsupported");
        let size = item.Size()?;
        ensure!(
            size.Width == w as i32 && size.Height == h as i32,
            "test window is {}x{}, requested {w}x{h}",
            size.Width,
            size.Height
        );
        let device: IDirect3DDevice = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&gpu.device.cast::<IDXGIDevice>()?)?.cast()?
        };
        eprintln!("window: create frame pool");
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL_SIZE,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        let requested_short_interval = session
            .SetMinUpdateInterval(TimeSpan { Duration: 10_000 })
            .is_ok();
        // Never check out a frame in the callback. A callback cannot block
        // on the encoder or leave an outstanding surface during shutdown.
        let available = Arc::new(Event::new()?);
        let signal = available.clone();
        let events = activity.clone();
        let token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |_, _| {
            events.notifications.fetch_add(1, Ordering::Relaxed);
            signal.signal()
        }))?;
        let cap = Self {
            session,
            pool,
            token,
            available,
            replaced: std::cell::Cell::new(0),
            width: size.Width,
            height: size.Height,
            requested_short_interval,
        };
        eprintln!("window: start capture");
        cap.session.StartCapture()?;
        Ok(cap)
    }

    pub fn event(&self) -> &Event {
        &self.available
    }
    pub fn replaced(&self) -> u64 {
        self.replaced.get()
    }

    // Drop queued pictures at the phase boundary. Only compare WGC
    // timestamps with one another, never against our local start time.
    pub fn clear_pending(&self, mut after: u64) -> Result<u64> {
        for _ in 0..POOL_SIZE {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    after = after.max(u64::try_from(frame.SystemRelativeTime()?.Duration)?);
                    frame.Close()?;
                }
                Err(e) if e.code().is_ok() => break,
                Err(e) => return Err(e).context("clear WGC frame pool"),
            }
        }
        Ok(after)
    }
    pub fn acquire(
        &self,
        gpu: &Gpu,
        dst: &Surface,
        clock: &Clock,
        after: u64,
    ) -> Result<Option<Frame>> {
        // Auto-reset notifications can coalesce. Drain at most one pool,
        // keeping only the newest available surface and never waiting for it.
        let mut newest = None;
        for _ in 0..POOL_SIZE {
            let next = match self.pool.TryGetNextFrame() {
                Ok(frame) => frame,
                // WinRT returns a null interface with S_OK if the pool is empty.
                Err(e) if e.code().is_ok() => break,
                Err(e) => return Err(e).context("acquire WGC frame"),
            };
            if let Some(older) = newest.replace(next) {
                older.Close()?;
                self.replaced.set(self.replaced.get() + 1);
            }
        }
        let Some(frame) = newest else { return Ok(None) };
        let acquired = clock.now();
        let source = u64::try_from(frame.SystemRelativeTime()?.Duration)?;
        if source <= after {
            frame.Close()?;
            return Ok(None);
        }
        let size = frame.ContentSize()?;
        ensure!(
            size.Width == self.width && size.Height == self.height,
            "capture size changed"
        );
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        gpu.copy_surface(dst, &texture)?;
        drop(texture);
        drop(access);
        frame.Close()?;
        Ok(Some(Frame {
            source,
            acquired,
            ready: clock.now(),
            ..Default::default()
        }))
    }
}
impl Drop for Wgc {
    fn drop(&mut self) {
        eprintln!("window: close pool");
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.pool.Close();
        eprintln!("window: close session");
        let _ = self.session.Close();
    }
}
