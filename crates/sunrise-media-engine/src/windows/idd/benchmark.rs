//! Timed A/B on a ring owned by the benchmark, never on a borrowed IddCx
//! buffer. The synchronous driver callback must return its surface at once.
mod load;
mod nv12;
mod telemetry;

use super::{shared::Shared, swapchain::draw_tag};
use crate::{
    Input, Trial, bitstream,
    metrics::{Frame, allocations, distribution},
    retirement,
    trials::Schedule,
    verify,
    windows::{
        clock::Clock,
        direct::Timer,
        gpu::Gpu,
        nvenc::{Encoder, Lane},
    },
};
use ::windows::{
    Win32::{Foundation::RECT, Graphics::Dxgi::IDXGIDevice},
    core::Interface,
};
use anyhow::{Context, Result, ensure};
use serde_json::json;

struct Job<'a> {
    lane: Lane<'a>,
    input: &'a mut Shared,
    converter: Option<&'a nv12::Converter>,
    views: Option<nv12::Views>,
    conversion_ticks: u64,
    size: (u32, u32),
    id: u32,
    sample: Frame,
}

impl Job<'_> {
    fn submit(&mut self, gpu: &Gpu, clock: &Clock, id: u32, due: u64, tag: bool) -> Result<()> {
        self.id = id;
        let start = clock.now();
        self.input.draw_and_acquire(|view| {
            gpu.draw(view, self.size.0, self.size.1, id);
            if tag {
                draw_tag(gpu, view, id);
                // Moving RGB swatches also exercise both chroma components.
                for i in 0..3 {
                    let mut color = [0., 0., 0., 1.];
                    color[verify::channel(id, i)] = 1.;
                    let left = i as i32 * 128;
                    let cell = RECT {
                        left,
                        top: 32,
                        right: left + 128,
                        bottom: 64,
                    };
                    unsafe { gpu.context.ClearView(view, &color, Some(&[cell])) };
                }
            }
        })?;
        let texture = self.input.input()?;
        let ready = clock.now();
        let surface = if let Some(converter) = self.converter {
            if self.views.is_none() {
                ensure!(id < verify::TAGGED_FRAMES, "cold NV12 lane after warmup");
                self.views = Some(converter.bind(&texture)?);
            }
            let output =
                converter.enqueue(self.views.as_ref().context("missing NV12 views")?, id)?;
            self.conversion_ticks = clock.now() - ready;
            output
        } else {
            &texture
        };
        self.lane
            .submit(surface, id)
            .with_context(|| format!("submit frame {id}"))?;
        self.sample = Frame {
            source: due,
            acquired: start,
            ready,
            submitted: clock.now(),
            ..Default::default()
        };
        Ok(())
    }

    fn finish(&mut self, clock: &Clock, prefix: Option<&mut Vec<u8>>) -> Result<()> {
        let id = self.id;
        let (locked, bytes, status) = self
            .lane
            .complete(id, clock, |packet| {
                bitstream::validate_picture(packet, id == 0)?;
                if let Some(buf) = prefix {
                    buf.extend_from_slice(packet);
                }
                bitstream::consume(packet, false);
                Ok(())
            })
            .with_context(|| format!("retire frame {id}"))?;
        self.input.release()?;
        self.sample.released = clock.now();
        self.sample.locked = locked;
        self.sample.bytes = bytes;
        self.sample.hw_status = status;
        Ok(())
    }
}

pub(crate) fn pipeline_control(trial: Trial) -> Result<()> {
    let opt = trial.opt;
    let producer = Gpu::new(true)?;
    let dxgi: IDXGIDevice = producer.device.cast()?;
    let luid = unsafe { dxgi.GetAdapter()?.GetDesc()?.AdapterLuid };
    let consumer = Gpu::for_adapter(true, Some(luid))?;
    let clock = Clock::new()?;
    let timer = Timer::new()?;
    let asynchronous = trial.mode != "serial";
    // Declaration order matters on failure. Destroy the session and any
    // pending mappings before dropping shared textures and keyed mutexes.
    let mut inputs = (0..4)
        .map(|_| Shared::new(&producer, &consumer, opt.width, opt.height))
        .collect::<Result<Vec<_>>>()?;
    let converter = (opt.input == Input::Nv12)
        .then(|| nv12::Converter::new(&consumer, &opt))
        .transpose()
        .context("create D3D11 NV12 video processor")?;
    let mut encoder = Encoder::shared(&consumer, &opt, asynchronous)?;
    let idle = encoder
        .lanes()?
        .into_iter()
        .zip(&mut inputs)
        .map(|(lane, input)| Job {
            lane,
            input,
            converter: converter.as_ref(),
            views: None,
            conversion_ticks: 0,
            size: (opt.width, opt.height),
            id: 0,
            sample: Frame::default(),
        })
        .collect();

    let warmup = verify::TAGGED_FRAMES;
    let verify = opt.verify.is_some();
    let mut prefix = Vec::new();
    let mut schedule = Schedule::new(opt.fps);
    let mut frames = Vec::with_capacity(schedule.slots() as usize);
    let mut conversions = Vec::with_capacity(schedule.slots() as usize);
    let mut occupied = Vec::with_capacity(schedule.slots() as usize);
    let mut completed = 0;
    let mut output_start = 0;
    let mut output_allocs = 0;
    let mut warmup_overlap = 0;
    let mut previous_release = 0;

    let (epoch, owner_allocs, background) = retirement::run(
        idle,
        trial.depth,
        asynchronous,
        |job: &mut Job<'_>| {
            ensure!(job.id == completed, "output order mismatch");
            let warming = job.id < warmup;
            job.finish(&clock, (warming && verify).then_some(&mut prefix))?;
            completed += 1;
            if warming {
                warmup_overlap += usize::from(job.sample.acquired < previous_release);
                previous_release = job.sample.released;
                if completed == warmup {
                    output_start = allocations();
                }
            } else {
                frames.push(job.sample);
                conversions.push(job.conversion_ticks);
                output_allocs = allocations() - output_start;
            }
            Ok(())
        },
        |mut ring| {
            // Burst the tagged prefix so depth two is exercised even when
            // every measured frame finishes before the next scheduled tick.
            for id in 0..warmup {
                if !ring.available()? {
                    ring.wait_one()?;
                }
                ring.submit(|job| job.submit(&producer, &clock, id, 0, verify))?;
            }
            ring.drain()?;
            load::measure(luid, &clock, trial.compute, trial.sample_gpu, |epoch| {
                let mut id = warmup;
                let before = allocations();
                while let Some(next) = schedule.next() {
                    timer.wait_until(&clock, epoch + next)?;
                    let busy = !ring.available()?;
                    let start = clock.now();
                    let Some(tick) = schedule.take(start - epoch, busy) else {
                        continue;
                    };
                    ring.submit(|job| job.submit(&producer, &clock, id, epoch + tick, false))?;
                    occupied.push(clock.now() - start);
                    id += 1;
                }
                ring.drain()?;
                Ok(allocations() - before)
            })
        },
    )?;
    ensure!(
        completed as usize == frames.len() + warmup as usize && occupied.len() == frames.len(),
        "incomplete drain"
    );
    encoder.finish()?;
    let mut report = schedule.report(&frames, epoch, trial.depth, conversions)?;
    report["background"] = background;
    report["ms"]["producer_occupied"] = distribution(occupied, 10_000.);
    report["mode"] = json!(trial.mode);
    report["preset"] = json!(format!("{:?}", opt.preset).to_lowercase());
    report["input"] = json!(format!("{:?}", opt.input).to_lowercase());
    report["gpu_conversions_per_frame"] = json!(u32::from(converter.is_some()));
    report["source"] = json!("d3d11_shared_pipeline");
    report["profile"] = json!(trial.profile);
    report["width"] = json!(opt.width);
    report["height"] = json!(opt.height);
    report["target_mbps"] = json!(opt.bitrate / 1_000_000);
    report["target_fps"] = json!(opt.fps);
    report["depth"] = json!(trial.depth);
    report["gpu_copies_per_frame"] = json!(0);
    report["warmup_overlap"] = json!(warmup_overlap);
    report["producer_allocations"] = json!(owner_allocs);
    report["output_allocations"] = json!(asynchronous.then_some(output_allocs));
    if let Some(path) = opt.verify {
        verify::decode_pipeline(&path, &prefix, opt.width, opt.height)?;
        report["verified_size"] = json!([opt.width, opt.height]);
        report["verified_frame_tags"] = json!(warmup);
        report["verified_color_frames"] = json!(warmup);
    }
    println!("{report}");
    Ok(())
}
