//! Synchronous hand-off of one externally owned DXGI surface. Both the
//! indirect display worker and the paced render control call this function.
use super::{clock::Clock, gpu::Gpu, nvenc::Encoder};
use crate::{
    Options, bitstream,
    cadence::*,
    metrics::{allocations, distribution},
    verify,
};
use ::windows::{
    Win32::{
        Foundation::WAIT_OBJECT_0,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIResource},
        },
        System::Threading::*,
    },
    core::{IUnknown, Interface},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
};

pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Texture,
    Swapchain,
    Shared,
    Copy,
    IddCx,
}

impl Origin {
    pub fn label(self) -> &'static str {
        match self {
            Self::Texture => "texture_control",
            Self::Swapchain => "dxgi_swapchain_control",
            Self::Shared => "d3d11_shared_control",
            Self::Copy => "dxgi_gpu_copy_control",
            Self::IddCx => "iddcx",
        }
    }

    pub fn warmup(self, verify: bool) -> u32 {
        match self {
            Self::Swapchain | Self::Shared | Self::Copy if verify => verify::TAGGED_FRAMES,
            _ => WARMUP,
        }
    }
}

struct Timing {
    acquired: u64,
    submitted: u64,
    locked: u64,
    retired: u64,
    bytes: usize,
}

pub struct Run {
    encoder: Option<Encoder>,
    device: IUnknown,
    ids: Sequence,
    samples: Vec<Timing>,
    count: u32,
    alloc_start: u64,
    origin: Origin,
    warmup_frames: u32,
    warmup: Option<Vec<u8>>,
    pub since: u64,
}

impl Run {
    pub fn new(gpu: &Gpu, clock: &Clock, origin: Origin, verify: bool) -> Result<Self> {
        ensure!(
            origin != Origin::IddCx || !verify,
            "display recording disabled"
        );
        let opt = Options::parse(std::iter::empty())?;
        ensure!(
            (opt.width, opt.height, opt.fps, opt.bitrate / 1_000_000)
                == (WIDTH, HEIGHT, HZ as u32, 24),
            "unexpected encoder defaults"
        );
        let encoder = Encoder::borrowed(gpu, &opt)?;
        Ok(Self {
            device: gpu.device.cast()?,
            encoder: Some(encoder),
            ids: Sequence::default(),
            samples: Vec::with_capacity(LIMIT),
            count: 0,
            alloc_start: 0,
            origin,
            warmup_frames: origin.warmup(verify),
            warmup: verify.then(Vec::new),
            since: clock.now(),
        })
    }

    pub fn check_progress(&self, now: u64) -> Result<()> {
        let last = self.samples.last().map_or(self.since, |s| s.retired);
        ensure!(
            now - last < 3 * SECOND && now - self.since < 12 * SECOND,
            "no timely fresh frames"
        );
        Ok(())
    }

    pub fn push(
        &mut self,
        src: &IDXGIResource,
        frame_number: u32,
        acquired: u64,
        clock: &Clock,
    ) -> Result<bool> {
        self.check_progress(acquired)?;
        if !self.ids.observe(frame_number)? {
            return Ok(false);
        }
        let tex: ID3D11Texture2D = src.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        ensure!(
            (desc.Width, desc.Height) == (WIDTH, HEIGHT)
                && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
                && desc.Usage == D3D11_USAGE_DEFAULT
                && desc.SampleDesc.Count == 1
                && desc.ArraySize == 1
                && desc.MipLevels == 1
                && desc.CPUAccessFlags == 0,
            "expected 1920x1080 default BGRA8 single-sample GPU texture"
        );
        let owner: IUnknown = unsafe { tex.GetDevice()? }.cast()?;
        ensure!(
            owner == self.device,
            "external texture belongs to a different D3D11 device"
        );
        let id = self.count;
        let encoder = self.encoder.as_mut().context("closed encoder")?;
        let out = encoder.encode_borrowed(&tex, id, clock, |data| {
            bitstream::validate_picture(data, id == 0)?;
            if id < self.warmup_frames {
                if let Some(buf) = &mut self.warmup {
                    buf.extend_from_slice(data);
                }
            }
            bitstream::consume(data, false);
            Ok(())
        });
        // The OS still owns src. Tear down even a failed mapping here,
        // before the caller can acknowledge this frame to the compositor.
        if let Err(e) = out {
            let detail = if matches!(self.origin, Origin::IddCx) {
                String::new()
            } else {
                encoder.last_error()
            };
            drop(self.encoder.take());
            let usage = unsafe { src.GetUsage() }.ok().map(|u| u.0);
            return Err(e.context(format!(
                "{} frame {id}, {}x{}, format={}, bind={:#x}, misc={:#x}, dxgi_usage={usage:x?}{detail}",
                self.origin.label(), desc.Width, desc.Height, desc.Format.0, desc.BindFlags, desc.MiscFlags,
            )));
        }
        let (submitted, locked, bytes) = out?;
        let retired = clock.now();
        self.count += 1;
        if id < self.warmup_frames {
            if self.count == self.warmup_frames {
                self.alloc_start = allocations();
            }
            return Ok(false);
        }
        self.samples.push(Timing {
            acquired,
            submitted,
            locked,
            retired,
            bytes,
        });
        let elapsed = retired - self.samples[0].acquired;
        ensure!(self.samples.len() < LIMIT, "unexpected frame rate");
        Ok(elapsed >= WINDOW && self.samples.len() >= 2)
    }

    pub fn report(mut self) -> Result<(Value, Option<Vec<u8>>)> {
        let allocs = allocations() - self.alloc_start;
        let encoder = self.encoder.take().context("missing encoder")?;
        encoder.finish()?;
        ensure!(
            encoder.registrations == self.count as usize,
            "unexpected registration count"
        );
        let frames = &self.samples;
        let n = frames.len();
        ensure!(n >= 2, "incomplete run");
        let first = &frames[0];
        let last = &frames[n - 1];
        let span = last.retired - first.retired;
        ensure!(span > 0, "invalid QPC interval");
        let ms = |f: fn(&Timing) -> u64| distribution(frames.iter().map(f).collect(), 10_000.);
        let gap = distribution(
            frames
                .windows(2)
                .map(|p| p[1].acquired - p[0].acquired)
                .collect(),
            10_000.,
        );
        let data = json!({
            "source":self.origin.label(),
            "display_hz":(self.origin == Origin::IddCx).then_some(HZ),"target_fps":HZ,"width":WIDTH,"height":HEIGHT,
            "mbps_target":24,"warmup":self.warmup_frames,"frames":n,
            "elapsed_ms":(last.retired-first.acquired) as f64/10_000.,
            "completed_fps":(n-1) as f64*SECOND as f64/span as f64,
            "presentation_repeats_including_warmup":self.ids.repeats,
            "presentation_gaps_including_warmup":self.ids.gaps,
            "registrations_including_warmup":encoder.registrations,
            "owner_rust_allocations":allocs,"bytes":frames.iter().map(|f|f.bytes).sum::<usize>(),
            "acquire_over_budget":frames.iter().filter(|f|over_budget(f.locked-f.acquired)).count(),
            "retire_over_budget":frames.iter().filter(|f|over_budget(f.retired-f.acquired)).count(),
            "ms":{
                "acquire_gap":gap,
                "register_map_submit":ms(|f|f.submitted-f.acquired),
                "submit_to_lock":ms(|f|f.locked-f.submitted),
                "acquire_to_bitstream":ms(|f|f.locked-f.acquired),
                "release":ms(|f|f.retired-f.locked),
                "acquire_to_retire":ms(|f|f.retired-f.acquired)
            }
        });
        Ok((data, self.warmup))
    }
}

// A strictly off-screen control. No desktop API, monitor or driver required
// beyond D3D11 and the existing NVIDIA runtime. The producer owns the ring.
pub fn texture_control(decoder: Option<&Path>) -> Result<()> {
    let gpu = Gpu::new(true)?;
    let clock = Clock::new()?;
    let mut ring = Vec::new();
    for _ in 0..3 {
        let s = gpu.surface(WIDTH, HEIGHT)?;
        let resource: IDXGIResource = s.texture.cast()?;
        ring.push((s, resource));
    }
    let mut run = Run::new(&gpu, &clock, Origin::Texture, decoder.is_some())?;
    let ((), pacing) = paced(&clock, WARMUP, |id| {
        let (s, resource) = &ring[id as usize % ring.len()];
        gpu.draw(&s.view, WIDTH, HEIGHT, id);
        Ok(run.push(resource, id, clock.now(), &clock)?.then_some(()))
    })?;
    let (mut report, warmup) = run.report()?;
    pacing.annotate(&mut report);
    if let (Some(path), Some(bytes)) = (decoder, warmup) {
        verify::decode(path, &bytes)?;
        report["warmup_decoded"] = json!(verify::COUNT);
    }
    println!("{report}");
    Ok(())
}

pub struct Pacing {
    total_skips: u64,
    measured_skips: u64,
}

impl Pacing {
    pub fn annotate(self, report: &mut Value) {
        report["skipped_deadlines_including_warmup"] = json!(self.total_skips);
        report["skipped_deadlines"] = json!(self.measured_skips);
    }
}

pub struct Timer(OwnedHandle);
impl Timer {
    pub fn new() -> Result<Self> {
        let timer = unsafe {
            OwnedHandle::from_raw_handle(
                CreateWaitableTimerExW(
                    None,
                    None,
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )?
                .0,
            )
        };
        Ok(Self(timer))
    }
    pub fn wait_until(&self, clock: &Clock, deadline: u64) -> Result<()> {
        loop {
            let remaining = deadline.saturating_sub(clock.now());
            if remaining == 0 {
                return Ok(());
            }
            let handle = ::windows::Win32::Foundation::HANDLE(self.0.as_raw_handle());
            unsafe {
                SetWaitableTimer(handle, &-(remaining as i64), 0, None, None, false)?;
                ensure!(
                    WaitForSingleObject(handle, 1000) == WAIT_OBJECT_0,
                    "pacing timeout"
                );
            }
        }
    }
}

pub fn paced<T>(
    clock: &Clock,
    warmup: u32,
    mut submit: impl FnMut(u32) -> Result<Option<T>>,
) -> Result<(T, Pacing)> {
    let timer = Timer::new()?;
    let epoch = clock.now();
    let mut n = 0;
    let mut warmup_skips = 0;
    for id in 0u32.. {
        let deadline = epoch + tick(n);
        timer.wait_until(clock, deadline)?;
        let total_skips = n - u64::from(id);
        if id == warmup {
            warmup_skips = total_skips;
        }
        if let Some(output) = submit(id)? {
            return Ok((
                output,
                Pacing {
                    total_skips,
                    measured_skips: total_skips - warmup_skips,
                },
            ));
        }
        n = next_tick(n, clock.now() - epoch);
    }
    unreachable!()
}
