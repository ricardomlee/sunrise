//! Resolve the primary display once. No display mode changes or output fallback.
use super::gpu::Gpu;
use crate::Options;
use ::windows::{
    Win32::{
        Foundation::{HWND, POINT},
        Graphics::{
            Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo, UNSIGNED_RATIO},
            Dxgi::*,
            Gdi::*,
        },
        UI::{
            HiDpi::*,
            WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION},
        },
    },
    core::{Interface, PCWSTR},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Display {
    pub handle: HMONITOR,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: Option<u32>,
    pub remote: bool,
}

impl Display {
    pub fn primary() -> Result<Self> {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let handle = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            ensure!(
                GetMonitorInfoW(handle, std::ptr::from_mut(&mut info).cast()).as_bool(),
                "no active primary display"
            );
            let r = info.monitorInfo.rcMonitor;
            ensure!(
                r.left == 0 && r.top == 0 && r.right > 0 && r.bottom > 0,
                "invalid primary display bounds"
            );
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let valid = EnumDisplaySettingsW(
                PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
            .as_bool();
            Ok(Self {
                handle,
                width: r.right as u32,
                height: r.bottom as u32,
                refresh_hz: (valid && mode.dmDisplayFrequency > 1)
                    .then_some(mode.dmDisplayFrequency),
                remote: GetSystemMetrics(SM_REMOTESESSION) != 0,
            })
        }
    }

    pub fn bind(opt: &mut Options) -> Result<Self> {
        let display = Self::primary()?;
        let (w, h) = (display.width, display.height);
        ensure!(
            !opt.explicit_size || (w, h) == (opt.width, opt.height),
            "primary is {w}x{h}, requested {}x{}",
            opt.width,
            opt.height
        );
        ensure!(
            [w, h]
                .into_iter()
                .all(|n| (128..=4096).contains(&n) && n % 2 == 0),
            "unsupported native H.264 dimensions {w}x{h}"
        );
        opt.width = w;
        opt.height = h;
        Ok(display)
    }

    pub fn confirm(self) -> Result<()> {
        ensure!(
            self == Self::primary()?,
            "primary output or session changed during benchmark"
        );
        Ok(())
    }

    pub fn output(self, gpu: &Gpu) -> Result<IDXGIOutput1> {
        unsafe {
            let adapter = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?;
            for i in 0.. {
                let out = match adapter.EnumOutputs(i) {
                    Ok(out) => out,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e).context("enumerate DXGI outputs"),
                };
                let d = out.GetDesc()?;
                if d.Monitor == self.handle && d.AttachedToDesktop.as_bool() {
                    return Ok(out.cast()?);
                }
            }
        }
        bail!("primary display has no attached DXGI output on the NVENC adapter")
    }
}

// DWM reports session-wide information. Sample it outside timed work.
// Unsupported counters stay null rather than being inferred from the target FPS.
#[derive(Clone, Copy)]
pub struct Composition {
    frame: u64,
    refresh: u64,
    nominal: Option<f64>,
    compose: Option<f64>,
}
fn hz(rate: UNSIGNED_RATIO) -> Option<f64> {
    (rate.uiDenominator > 0 && rate.uiNumerator > 0)
        .then(|| f64::from(rate.uiNumerator) / f64::from(rate.uiDenominator))
}
impl Composition {
    pub fn read() -> Option<Self> {
        let mut info = DWM_TIMING_INFO {
            cbSize: size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.ok()?;
        Some(Self {
            frame: info.cFrame,
            refresh: info.cRefresh,
            nominal: hz(info.rateRefresh),
            compose: hz(info.rateCompose),
        })
    }
    pub fn delta(before: Option<Self>) -> Option<Value> {
        let start = before?;
        let end = Self::read()?;
        Some(
            json!({"frames":end.frame.checked_sub(start.frame),"refreshes":end.refresh.checked_sub(start.refresh),
            "rate_refresh":end.nominal,"rate_compose":end.compose}),
        )
    }
}
