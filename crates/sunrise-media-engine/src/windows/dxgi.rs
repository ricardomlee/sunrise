//! Desktop Duplication on the same D3D11 device as NVENC. A held desktop
//! surface belongs to DXGI. Only the encoder's own GPU texture is mapped.
use super::{
    clock::Clock,
    display::Display,
    gpu::{Gpu, Surface},
};
use crate::{desktop::DesktopUpdates, metrics::Frame};
use ::windows::{
    Win32::Graphics::{
        Direct3D11::ID3D11Texture2D,
        Dxgi::{Common::*, *},
    },
    core::Interface,
};
use anyhow::{Context, Result, ensure};

pub struct Duplication {
    api: IDXGIOutputDuplication,
    held: bool,
    pub counters: DesktopUpdates,
    pub system_memory: bool,
    pub boundary_image: bool,
}

impl Duplication {
    pub fn start(gpu: &Gpu, display: Display) -> Result<Self> {
        let output = display.output(gpu)?;
        let api = unsafe { output.DuplicateOutput(&gpu.device) }
            .context("DXGI DuplicateOutput on primary display")?;
        let desc = unsafe { api.GetDesc() };
        ensure!(
            matches!(
                desc.Rotation,
                DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED
            ),
            "rotated DXGI output is unsupported"
        );
        ensure!(
            desc.ModeDesc.Width == display.width
                && desc.ModeDesc.Height == display.height
                && desc.ModeDesc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
            "DXGI output dimensions or format changed"
        );
        Ok(Self {
            api,
            held: false,
            counters: DesktopUpdates::default(),
            system_memory: desc.DesktopImageInSystemMemory.as_bool(),
            boundary_image: false,
        })
    }

    fn release(&mut self) -> Result<()> {
        if std::mem::take(&mut self.held) {
            unsafe { self.api.ReleaseFrame() }.context("DXGI ReleaseFrame")?;
        }
        Ok(())
    }

    // Release immediately before the next acquisition. The final acquisition
    // also has a matching ReleaseFrame on error and early return.
    fn next(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<(DXGI_OUTDUPL_FRAME_INFO, IDXGIResource)>> {
        self.release()?;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        match unsafe {
            self.api
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => {
                self.held = true;
                Ok(Some((info, resource.context("empty DXGI surface")?)))
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(None),
            Err(e) => Err(e).context("DXGI AcquireNextFrame"),
        }
    }

    pub fn clear_pending(&mut self, clock: &Clock, after: u64) -> Result<u64> {
        let mut latest = after;
        self.boundary_image = false;
        if let Some((info, _)) = self.next(0)? {
            self.boundary_image = info.LastPresentTime != 0;
            latest = latest.max(clock.timestamp(u64::try_from(info.LastPresentTime)?));
            self.release()?;
        }
        self.counters = DesktopUpdates::default();
        Ok(latest)
    }

    pub fn acquire(
        &mut self,
        gpu: &Gpu,
        dst: &Surface,
        clock: &Clock,
        after: u64,
        poll: bool,
    ) -> Result<Option<Frame>> {
        // Do not block on the display when a submitted encode can complete.
        let Some((info, resource)) = self.next(if poll { 0 } else { 200 })? else {
            self.counters.timeouts += 1;
            return Ok(None);
        };
        let acquired = clock.now();
        let source = clock.timestamp(u64::try_from(info.LastPresentTime)?);
        if !self.counters.picture(source, after, info.AccumulatedFrames) {
            return Ok(None);
        }
        let input: ID3D11Texture2D = resource.cast()?;
        gpu.copy_surface(dst, &input)?;
        Ok(Some(Frame {
            source,
            acquired,
            ready: clock.now(),
            ..Default::default()
        }))
    }
}
impl Drop for Duplication {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
