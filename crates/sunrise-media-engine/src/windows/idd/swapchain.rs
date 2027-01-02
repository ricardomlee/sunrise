//! A producer for the actual worker ABI, with no WDF, desktop or monitor.
//! Each unbound composition chain lends its writable buffer zero in turn.
//! Never call Present or attach a visual. This tests ownership, not scanout.
use super::{
    Control, Worker, shared::Shared, sunrise_worker_close, sunrise_worker_frame,
    sunrise_worker_open,
};
use crate::{
    cadence::{LIMIT, over_budget},
    metrics::distribution,
    verify,
    windows::{
        clock::Clock,
        direct::{HEIGHT, Origin, WIDTH, paced},
        gpu::Gpu,
    },
};
use ::windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    path::Path,
    ptr::{self, NonNull},
};

struct Callbacks {
    worker: NonNull<Worker>,
    text: [u8; 4096],
}

impl Drop for Callbacks {
    fn drop(&mut self) {
        // SAFETY: the handle comes from open, has a single owner, and
        // stays on this thread until the last synchronous callback returns.
        unsafe { sunrise_worker_close(self.worker.as_ptr().cast()) }
    }
}

impl Callbacks {
    fn open(selector: &Gpu, origin: Origin, verify: bool) -> Result<(Self, Gpu)> {
        let adapter: IDXGIDevice = selector.device.cast()?;
        let luid = unsafe { adapter.GetAdapter()?.GetDesc()?.AdapterLuid };
        let mut raw = ptr::null_mut();
        let handle = unsafe { sunrise_worker_open(luid.LowPart, luid.HighPart, &mut raw) };
        let mut callbacks = Self {
            worker: NonNull::new(handle.cast()).context("open NVIDIA worker")?,
            text: [0; 4096],
        };
        // SAFETY: between calls, we have exclusive access to this test
        // worker. No Rust borrow of it spans an ABI call. Query independent
        // COM references from the borrowed device, just as a producer would.
        unsafe {
            callbacks.worker.as_mut().control = Some(Control {
                origin,
                verify,
                warmup: None,
            });
            let dxgi = IDXGIDevice::from_raw_borrowed(&raw).context("no worker device")?;
            let device: ID3D11Device = dxgi.cast()?;
            let gpu = Gpu {
                context: device.GetImmediateContext()?.cast()?,
                factory: dxgi.GetAdapter()?.GetParent()?,
                device,
                name: selector.name.clone(),
            };
            Ok((callbacks, gpu))
        }
    }

    fn frame(
        &mut self,
        begin: bool,
        surface: Option<&IDXGIResource>,
        number: u32,
        protected: bool,
    ) -> Result<Option<Value>> {
        // SAFETY: the caller retains the COM reference through the call.
        // The output buffer has the same size as the driver's IOCTL reply.
        let len = unsafe {
            sunrise_worker_frame(
                self.worker.as_ptr().cast(),
                begin.into(),
                surface.map_or(ptr::null_mut(), Interface::as_raw),
                number,
                protected.into(),
                self.text.as_mut_ptr(),
                self.text.len() as u32,
            )
        };
        if len == 0 {
            return Ok(None);
        }
        let bytes = self
            .text
            .get(..len.unsigned_abs() as usize)
            .context("invalid worker reply length")?;
        if len < 0 {
            bail!("{}", std::str::from_utf8(bytes)?);
        }
        Ok(Some(serde_json::from_slice(bytes)?))
    }

    fn rejects(&mut self, surface: &IDXGIResource, protected: bool, expected: &str) -> Result<()> {
        match self.frame(true, Some(surface), 0, protected) {
            Err(e) if e.to_string().contains(expected) => Ok(()),
            Err(e) => Err(e.context(format!("expected rejection containing {expected}"))),
            Ok(_) => bail!("worker accepted invalid input: {expected}"),
        }
    }

    fn warmup(&mut self) -> Result<Vec<u8>> {
        // SAFETY: only called after the final callback, before close.
        unsafe { self.worker.as_mut() }
            .control
            .as_mut()
            .and_then(|c| c.warmup.take())
            .context("missing synthetic warmup")
    }
}

pub(in crate::windows) fn chain(gpu: &Gpu) -> Result<IDXGISwapChain1> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: WIDTH,
        Height: HEIGHT,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT | DXGI_USAGE_SHADER_INPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        ..Default::default()
    };
    unsafe {
        gpu.factory
            .CreateSwapChainForComposition(&gpu.device, &desc, None)
    }
    .context("create unattached DXGI composition swap chain")
}

fn replace_buffers(gpu: &Gpu, chains: &[IDXGISwapChain1]) -> Result<()> {
    // Force a change of dimensions. Even a leaked view of buffer zero
    // prevents ResizeBuffers. Do this only outside the timed interval.
    unsafe {
        gpu.context.Flush();
        for chain in chains {
            for width in [WIDTH / 2, WIDTH] {
                chain
                    .ResizeBuffers(
                        2,
                        width,
                        HEIGHT,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                    .context("replace borrowed DXGI buffers")?;
            }
        }
    }
    Ok(())
}

pub(super) fn draw_tag(gpu: &Gpu, view: &ID3D11RenderTargetView, id: u32) {
    let code = verify::tag(id);
    for bit in 0..16 {
        let v = if code & (1 << bit) != 0 { 1.0 } else { 0.0 };
        let left = bit * 32;
        let cell = RECT {
            left,
            top: 0,
            right: left + 32,
            bottom: 32,
        };
        unsafe { gpu.context.ClearView(view, &[v, v, v, 1.0], Some(&[cell])) };
    }
}

pub(crate) fn worker_control(origin: Origin, decoder: Option<&Path>) -> Result<()> {
    let producer = Gpu::new(true)?;
    let (mut cb, gpu) = Callbacks::open(&producer, origin, decoder.is_some())?;
    // No fallback. Create only the resources requested on the command line.
    let mut chains = Vec::new();
    let mut shared = Vec::new();
    match origin {
        Origin::Swapchain | Origin::Copy => {
            for _ in 0..3 {
                chains.push(chain(&gpu)?);
            }
        }
        Origin::Shared => {
            for _ in 0..3 {
                shared.push(Shared::new(&producer, &gpu, WIDTH, HEIGHT)?);
            }
        }
        _ => bail!("invalid worker control"),
    }
    let scratch = (origin == Origin::Copy)
        .then(|| gpu.surface(WIDTH, HEIGHT))
        .transpose()?;
    {
        // All negative cases are synthetic, including the protected flag.
        let local = gpu.surface(WIDTH, HEIGHT)?;
        cb.rejects(&local.texture.cast()?, true, "hardware-protected")?;
        let foreign = producer.surface(WIDTH, HEIGHT)?;
        cb.rejects(&foreign.texture.cast()?, false, "different D3D11 device")?;
        let small = gpu.surface(WIDTH / 2, HEIGHT)?;
        cb.rejects(&small.texture.cast()?, false, "expected 1920x1080")?;
    }
    let clock = Clock::new()?;
    let warmup = origin.warmup(decoder.is_some());
    let mut roundtrip = Vec::with_capacity(LIMIT);
    ensure!(
        cb.frame(true, None, 0, false)?.is_none(),
        "start must tolerate E_PENDING"
    );
    let (mut report, pacing) = paced(&clock, warmup, |id| {
        // Exercise wraparound, a pending poll and one duplicate in warmup.
        let number = (u32::MAX - 2).wrapping_add(id);
        if id == 3 {
            ensure!(
                cb.frame(false, None, 0, false)?.is_none(),
                "unexpected poll result"
            );
            if !chains.is_empty() {
                replace_buffers(&gpu, &chains)?;
            }
        }
        let draw = |device: &Gpu, view: &ID3D11RenderTargetView| {
            device.draw(view, WIDTH, HEIGHT, id);
            if decoder.is_some() && id < warmup {
                draw_tag(device, view, id);
            }
        };
        let mut submit = |surface: &IDXGIResource| -> Result<Option<Value>> {
            let result = cb.frame(false, Some(surface), number, false)?;
            if id == 1 {
                ensure!(
                    cb.frame(false, Some(surface), number, false)?.is_none(),
                    "unexpected duplicate result"
                );
            }
            Ok(result)
        };
        let start = clock.now();
        let index = id as usize % 3;
        let result = if let Some(slot) = shared.get_mut(index) {
            slot.transfer(|v| draw(&producer, v), submit)?
        } else {
            let texture: ID3D11Texture2D = unsafe { chains[index].GetBuffer(0)? };
            let view = gpu.view(&texture)?;
            draw(&gpu, &view);
            let input = if let Some(dst) = &scratch {
                gpu.copy_surface(dst, &texture)?;
                &dst.texture
            } else {
                &texture
            };
            submit(&input.cast()?)?
        };
        // The final callback also tears down NVENC and formats JSON. Exclude
        // it from this outer metric only, keeping every worker timing intact.
        if id >= warmup && result.is_none() {
            roundtrip.push(clock.now() - start);
        }
        Ok(result)
    })?;
    if !chains.is_empty() {
        replace_buffers(&gpu, &chains)?;
    }
    let frames = report["frames"].as_u64().context("missing frame count")?;
    ensure!(
        report["source"] == origin.label()
            && report["display_hz"].is_null()
            && report["warmup"] == warmup
            && report["presentation_repeats_including_warmup"] == 1
            && report["presentation_gaps_including_warmup"] == 0
            && report["registrations_including_warmup"] == frames + u64::from(warmup)
            && roundtrip.len() as u64 + 1 == frames,
        "unexpected worker frame accounting"
    );
    pacing.annotate(&mut report);
    report["gpu_copies_per_frame"] = json!(u32::from(scratch.is_some()));
    report["shared_textures"] = json!(shared.len());
    report["unattached_chains"] = json!(chains.len());
    report["resize_round_trips"] = json!(chains.len() * 2);
    report["producer_to_return_samples"] = json!(roundtrip.len());
    report["producer_to_return_over_budget"] =
        json!(roundtrip.iter().filter(|&&t| over_budget(t)).count());
    report["ms"]["producer_to_return"] = distribution(roundtrip, 10_000.);
    report["rejections_checked"] = json!(["protected_flag", "foreign_device", "wrong_size"]);
    if let Some(path) = decoder {
        verify::decode_tags(path, &cb.warmup()?, WIDTH, HEIGHT)?;
        report["verified_frame_tags"] = json!(warmup);
    }
    println!("{report}");
    Ok(())
}
