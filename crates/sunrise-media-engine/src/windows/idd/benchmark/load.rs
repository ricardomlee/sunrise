//! An opt-in competitor, never part of the source or the encode queue.
use super::telemetry;
use crate::{
    cadence::{SECOND, WINDOW},
    trials::Progress,
    windows::{
        clock::{Clock, Event},
        gpu::Gpu,
    },
};
use ::windows::{
    Win32::{
        Foundation::{LUID, WAIT_OBJECT_0},
        Graphics::{
            Direct3D::{Fxc::D3DCompile, ID3DInclude},
            Direct3D11::*,
            Dxgi::Common::{DXGI_FORMAT_R32_FLOAT, DXGI_SAMPLE_DESC},
        },
        System::Threading::WaitForSingleObject,
    },
    core::{Interface, PCSTR, s},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

pub(super) fn measure(
    luid: LUID,
    clock: &Clock,
    compute: bool,
    sample: bool,
    run: impl FnOnce(u64) -> Result<u64>,
) -> Result<(u64, u64, Value)> {
    if !compute && !sample {
        let epoch = clock.now() + 20_000;
        return Ok((epoch, run(epoch)?, json!({"load":"none"})));
    }
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let worker = compute.then(|| {
            let stop = &stop;
            scope.spawn(move || compete(luid, clock, tx, stop))
        });
        // Don't start the clock on shader compilation, device setup or
        // first use. Both sides of a monitored A/B have a 250 ms lead-in.
        let start = if compute {
            rx.recv().ok()
        } else {
            Some(clock.now() + SECOND / 4)
        };
        let sampler = start
            .filter(|_| sample)
            .map(|epoch| scope.spawn(move || telemetry::sample(clock, epoch)));
        let result = start
            .context("load worker stopped before first fence")
            .and_then(|epoch| run(epoch).map(|n| (epoch, n)));
        stop.store(true, Ordering::Release);
        let progress = worker
            .map(|worker| {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("compute thread panicked"))?
            })
            .transpose()?;
        let (epoch, allocs) = result?;
        let mut report = match progress {
            Some(p) => p.report()?,
            None => json!({}),
        };
        report["load"] = json!(if compute { "compute" } else { "none" });
        if let Some(sampler) = sampler {
            report["nvml"] = sampler
                .join()
                .map_err(|_| anyhow::anyhow!("GPU sampling panicked"))?;
        }
        Ok((epoch, allocs, report))
    })
}

// Arithmetic-heavy, bounded work. Each thread writes a unique pixel of a
// private 512x512 UAV. No sharing, CPU readback or NVENC work by this device.
const SHADER: &[u8] = br#"
RWTexture2D<float> dst : register(u0);
[numthreads(16,16,1)]
void main(uint3 id : SV_DispatchThreadID) {
    float4 x = (float4(id.xy, id.yx) + float4(1,2,3,4)) / 521.0;
    [loop] for (uint i = 0; i < 384; ++i) {
        x = 3.87 * x * (1.0 - x);
        x = mad(x, 0.92, x.yzwx * 0.08);
    }
    dst[id.xy] = dot(x, float4(0.1,0.2,0.3,0.4));
}
"#;

fn bind_shader(gpu: &Gpu) -> Result<()> {
    let mut blob = None;
    let mut errors = None;
    unsafe {
        let result = D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            s!("main"),
            s!("cs_5_0"),
            0,
            0,
            &mut blob,
            Some(&mut errors),
        );
        if let Err(e) = result {
            let log = errors
                .as_ref()
                .map(|b| {
                    std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                })
                .unwrap_or_default();
            bail!("compile load shader: {e} {}", String::from_utf8_lossy(log));
        }
        let blob = blob.context("empty compute shader")?;
        let code = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize());
        let mut shader = None;
        gpu.device
            .CreateComputeShader(code, None::<&ID3D11ClassLinkage>, Some(&mut shader))?;
        let mut texture = None;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 512,
            Height: 512,
            ArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            ..Default::default()
        };
        gpu.device
            .CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture = texture.context("missing load texture")?;
        let mut view = None;
        gpu.device
            .CreateUnorderedAccessView(&texture, None, Some(&mut view))?;
        ensure!(view.is_some(), "missing compute output");
        // D3D11 holds a reference to the bound shader and view.
        gpu.context
            .CSSetShader(&shader.context("missing compute shader")?, None);
        gpu.context
            .CSSetUnorderedAccessViews(0, 1, Some(&view), None);
    }
    Ok(())
}

fn compete(
    luid: LUID,
    clock: &Clock,
    ready: mpsc::Sender<u64>,
    stop: &AtomicBool,
) -> Result<Progress> {
    let gpu = Gpu::for_adapter(false, Some(luid))?;
    bind_shader(&gpu)?;
    let context: ID3D11DeviceContext4 = gpu.context.cast()?;
    let mut fence: Option<ID3D11Fence> = None;
    unsafe {
        gpu.device
            .cast::<ID3D11Device5>()?
            .CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence)?
    };
    let fence = fence.context("no compute fence")?;
    let event = Event::new()?;
    let enqueue = |value| -> Result<()> {
        unsafe {
            context.Dispatch(32, 32, 1);
            context.Signal(&fence, value)?;
            context.Flush();
        }
        Ok(())
    };
    let wait = |value| -> Result<()> {
        unsafe {
            fence.SetEventOnCompletion(value, event.handle())?;
            ensure!(
                WaitForSingleObject(event.handle(), 1000) == WAIT_OBJECT_0,
                "compute fence timeout"
            );
            let done = fence.GetCompletedValue();
            ensure!(done >= value && done != u64::MAX, "invalid compute fence");
        }
        Ok(())
    };

    // Keep at most two small dispatches queued. Sleep on a GPU signal rather
    // than spinning on the CPU or building an unbounded D3D command stream.
    enqueue(1)?;
    enqueue(2)?;
    wait(1)?;
    let epoch = clock.now() + SECOND / 4;
    ready.send(epoch)?;
    let mut progress = Progress::default();
    let mut submitted = 2;
    loop {
        enqueue(submitted + 1)?;
        submitted += 1;
        wait(submitted - 1)?;
        let now = clock.now();
        progress.observe(epoch, now);
        if stop.load(Ordering::Acquire) || now >= epoch + WINDOW + SECOND {
            wait(submitted)?;
            break;
        }
    }
    Ok(progress)
}
