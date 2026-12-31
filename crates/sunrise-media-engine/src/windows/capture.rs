//! The same presenter and encoder are used by all three live sources.
//! Drop the backend before closing the window that covers the test display.
use super::{
    clock::{Clock, Event},
    display::Display,
    dxgi::Duplication,
    gpu::{Gpu, Surface},
    wgc::Wgc,
    window::{Counts, Pattern, Presenter},
};
use crate::{Options, Source, metrics::Frame};
use ::windows::{
    Graphics::Capture::GraphicsCaptureItem,
    Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop, core::factory,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

enum Backend {
    Wgc(Wgc),
    Dxgi(Duplication),
}

pub struct Capture {
    backend: Backend,
    presenter: Presenter,
}
impl Capture {
    pub fn start(
        gpu: &Gpu,
        opt: &Options,
        source: Source,
        display: Option<Display>,
    ) -> Result<Self> {
        let (presenter, window) = Presenter::start(Pattern {
            width: opt.width,
            height: opt.height,
            present_fps: opt.present_fps,
            presenter: opt.presenter,
            cover: display.map(|_| (0, 0)),
            create_capture_item: source == Source::Window,
        })?;
        if let Some(screen) = display {
            screen.confirm()?;
        }
        let backend = match source {
            Source::Window | Source::Monitor => {
                let item = if source == Source::Window {
                    window.context("missing test window item")?
                } else {
                    let screen = display.context("missing primary monitor")?;
                    let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
                    unsafe { interop.CreateForMonitor(screen.handle) }
                        .context("WGC CreateForMonitor")?
                };
                Backend::Wgc(Wgc::start(
                    gpu,
                    opt.width,
                    opt.height,
                    item,
                    &presenter.activity,
                )?)
            }
            Source::Dxgi => Backend::Dxgi(Duplication::start(
                gpu,
                display.context("missing primary monitor")?,
            )?),
            _ => unreachable!("a concrete live source is required"),
        };
        Ok(Self { backend, presenter })
    }

    pub fn counts(&self) -> Counts {
        self.presenter.counts()
    }
    pub fn event(&self) -> Option<&Event> {
        match &self.backend {
            Backend::Wgc(w) => Some(w.event()),
            Backend::Dxgi(_) => None,
        }
    }
    pub fn replaced(&self) -> u64 {
        match &self.backend {
            Backend::Wgc(w) => w.replaced(),
            Backend::Dxgi(_) => 0,
        }
    }
    pub fn clear_pending(&mut self, clock: &Clock, after: u64) -> Result<u64> {
        match &mut self.backend {
            Backend::Wgc(w) => w.clear_pending(after),
            Backend::Dxgi(d) => d.clear_pending(clock, after),
        }
    }
    pub fn acquire(
        &mut self,
        gpu: &Gpu,
        dst: &Surface,
        clock: &Clock,
        after: u64,
        poll: bool,
    ) -> Result<Option<Frame>> {
        ensure!(self.presenter.active(), "test presenter exited");
        match &mut self.backend {
            Backend::Wgc(w) => w.acquire(gpu, dst, clock, after),
            Backend::Dxgi(d) => d.acquire(gpu, dst, clock, after, poll),
        }
    }
    pub fn report(&self) -> (Option<bool>, Option<Value>) {
        match &self.backend {
            Backend::Wgc(w) => (Some(w.requested_short_interval), None),
            Backend::Dxgi(d) => {
                let c = d.counters;
                (
                    None,
                    Some(json!({"acquired":c.acquired,"pointer_only":c.pointer_only,
                    "stale":c.stale,"accumulated_extra":c.accumulated_extra,"timeouts":c.timeouts,
                    "without_stamp":c.without_stamp,"boundary_image":d.boundary_image,
                    "desktop_in_system_memory":d.system_memory})),
                )
            }
        }
    }
}
