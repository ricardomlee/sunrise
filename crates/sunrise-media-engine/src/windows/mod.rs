mod clock;
mod gpu;
mod nvenc;
mod window;

use crate::{
    Mode, Options, Source, bitstream,
    metrics::{self, Frame},
    pipeline::{Pipeline, Step},
    verify,
};
use anyhow::{Context, Result, ensure};
use clock::{Clock, wait_any};
use gpu::Gpu;
use nvenc::Encoder;
use serde_json::json;
use window::{Apartment, Capture};

struct Run<'a> {
    opt: &'a Options,
    gpu: &'a Gpu,
    clock: Clock,
    encoder: Encoder,
    capture: Option<Capture>,
    depth: usize,
    copy: bool,
    last_source: u64,
    verification: Vec<u8>,
    watchdog: Option<&'a window::Watchdog>,
}

struct Samples {
    frames: Vec<Frame>,
    peak: usize,
    replaced: u64,
    skipped: u64,
    registrations: usize,
    allocations: u64,
    elapsed_ticks: u64,
    counts: window::Counts,
}

impl Run<'_> {
    // Consume exactly one signal. Always prefer an already-complete output
    // over more work, including when no new WGC frames arrive.
    fn retire_next(&self, q: &Pipeline) -> Result<bool> {
        let event = self.encoder.event(q.received % self.encoder.len());
        match q.step() {
            Step::Done => unreachable!(),
            Step::Retire => {
                if let Some(e) = event {
                    e.wait()?;
                }
                Ok(true)
            }
            Step::Submit => {
                if let Some(cap) = &self.capture {
                    cap.event().wait()?;
                }
                Ok(false)
            }
            Step::Either => {
                let done = event.context("overlap needs async encoder")?;
                if let Some(cap) = &self.capture {
                    Ok(wait_any(&[done.handle(), cap.event().handle()])? == 0)
                } else {
                    done.poll()
                }
            }
        }
    }

    fn measure(&mut self, first: usize, count: usize, window_ms: Option<u32>) -> Result<Samples> {
        if let Some(cap) = &self.capture {
            self.last_source = cap.clear_pending(self.last_source)?;
        }
        let mut q = Pipeline::new(count, self.depth);
        let mut frames = Vec::with_capacity(count);
        let mut skipped = 0;
        let registrations = self.encoder.registrations;
        let replaced = self.capture.as_ref().map_or(0, Capture::replaced);
        let allocations = metrics::allocations();
        let before = self
            .capture
            .as_ref()
            .map(Capture::counts)
            .unwrap_or_default();
        let start = self.clock.now();
        let deadline = window_ms.map(|ms| start + u64::from(ms) * 10_000);
        let mut progress = start;
        while q.step() != Step::Done {
            if self.retire_next(&q)? {
                let i = q.received % self.encoder.len();
                let id = first + q.received;
                let (locked, bytes, hw_status) =
                    self.encoder.retire(i, id as u32, &self.clock, |packet| {
                        bitstream::validate_picture(packet, id == 0)?;
                        if id < verify::COUNT && self.opt.verify.is_some() {
                            self.verification.extend_from_slice(packet);
                        }
                        bitstream::consume(packet, self.copy);
                        Ok(())
                    })?;
                let frame: &mut Frame = &mut frames[q.received];
                frame.locked = locked;
                frame.bytes = bytes;
                frame.hw_status = hw_status;
                frame.released = self.clock.now();
                progress = frame.released;
                q.retired();
                if q.received >= 2 && deadline.is_some_and(|end| progress >= end) {
                    q.drain();
                }
                if let Some(watchdog) = self.watchdog {
                    watchdog.progress(first + q.received);
                }
                continue;
            }
            let i = q.sent % self.encoder.len();
            let id = (first + q.sent) as u32;
            let dst = self.encoder.input(i)?;
            let mut frame = if let Some(cap) = &self.capture {
                let Some(f) = cap.acquire(self.gpu, dst, &self.clock, self.last_source)? else {
                    skipped += 1;
                    ensure!(
                        self.clock.now() - progress < 50_000_000,
                        "no fresh WGC frame for 5 seconds"
                    );
                    continue;
                };
                f
            } else {
                let source = self.clock.now();
                self.gpu
                    .draw(&dst.view, self.opt.width, self.opt.height, id);
                Frame {
                    source,
                    acquired: source,
                    ready: self.clock.now(),
                    ..Default::default()
                }
            };
            self.last_source = frame.source;
            self.encoder.submit(i, id)?;
            frame.submitted = self.clock.now();
            frames.push(frame);
            q.submitted();
        }
        let end = self
            .capture
            .as_ref()
            .map(Capture::counts)
            .unwrap_or_default();
        Ok(Samples {
            frames,
            elapsed_ticks: progress - start,
            counts: window::Counts {
                presents: end.presents - before.presents,
                busy: end.busy - before.busy,
                occluded: end.occluded - before.occluded,
                notifications: end.notifications - before.notifications,
            },
            peak: q.peak,
            skipped,
            replaced: self.capture.as_ref().map_or(0, Capture::replaced) - replaced,
            registrations: self.encoder.registrations - registrations,
            allocations: metrics::allocations() - allocations,
        })
    }
}

fn benchmark(opt: &Options, gpu: &Gpu, mode: Mode) -> Result<()> {
    let watchdog = (opt.source == Source::Window).then(window::Watchdog::start);
    if watchdog.is_some() {
        eprintln!("window: initialize {mode:?} encoder");
    }
    let encoder = Encoder::new(gpu, opt, mode)?;
    let setup_registrations = encoder.registrations;
    let capture = match opt.source {
        Source::Gpu => None,
        Source::Window => Some(Capture::start(gpu, opt.width, opt.height, opt.present_fps)?),
    };
    let depth = if mode == Mode::Async { opt.depth } else { 1 };
    let mut run = Run {
        opt,
        gpu,
        encoder,
        clock: Clock::new()?,
        capture,
        depth,
        copy: mode == Mode::Serial,
        last_source: 0,
        verification: Vec::new(),
        watchdog: watchdog.as_ref(),
    };
    // Warmup has an independent drain. No pending samples or stale WGC
    // timestamps can leak across the measurement boundary.
    if watchdog.is_some() {
        eprintln!("window: warmup");
    }
    run.measure(0, opt.warmup, None)?;
    if watchdog.is_some() {
        eprintln!("window: measure");
    }
    let sample = run.measure(opt.warmup, opt.frames, opt.window_ms)?;
    let short_interval = run.capture.take().map(|cap| cap.requested_short_interval);
    if watchdog.is_some() {
        eprintln!("window: flush encoder");
    }
    run.encoder.finish()?;
    if watchdog.is_some() {
        eprintln!("window: validate output");
    }
    if let Some(path) = &opt.verify {
        verify::decode(path, &run.verification)?;
    }
    let results = metrics::summary(&sample.frames)?;
    let budget = 10_000_000_u64 / u64::from(opt.fps);
    let over = sample
        .frames
        .iter()
        .all(|f| f.source <= f.acquired)
        .then(|| {
            sample
                .frames
                .iter()
                .filter(|f| f.locked - f.source > budget)
                .count()
        });
    let acquire_over = sample
        .frames
        .iter()
        .filter(|f| f.locked - f.acquired > budget)
        .count();
    let copied = if mode == Mode::Serial {
        sample.frames.iter().map(|f| f.bytes as u64).sum()
    } else {
        0
    };
    println!(
        "{}",
        json!({
            "benchmark":"d3d11_nvenc","adapter":gpu.name,"source":format!("{:?}",opt.source).to_lowercase(),
            "mode":format!("{mode:?}").to_lowercase(),"width":opt.width,"height":opt.height,"fps_timebase":opt.fps,
            "mbps_target":opt.mbps,"warmup":opt.warmup,"depth":depth,"in_flight_peak":sample.peak,
            "registered_at_setup":setup_registrations,"registrations_in_run":sample.registrations,
            "owner_rust_allocations":sample.allocations,"bitstream_copy_bytes":copied,
            "elapsed_ms":sample.elapsed_ticks as f64/10_000.,"frame_cap":opt.frames,"window_ms":opt.window_ms,
            "present_fps":opt.present_fps,"present_busy":sample.counts.busy,
            "presents":sample.counts.presents,"occluded":sample.counts.occluded,"wgc_notifications":sample.counts.notifications,
            "wgc_replaced":sample.replaced,"wgc_skipped":sample.skipped,"wgc_short_interval":short_interval,
            "acquire_over_frame_budget":acquire_over,
            "warmup_decoded":opt.verify.as_ref().map(|_|verify::COUNT),"over_frame_budget":over,"result":results,
        })
    );
    Ok(())
}

pub fn run(opt: &Options) -> Result<()> {
    let _apartment = if opt.source == Source::Window {
        Some(Apartment::enter()?)
    } else {
        None
    };
    let gpu = Gpu::new(opt.source == Source::Window)?;
    for &mode in opt.modes {
        benchmark(opt, &gpu, mode)
            .with_context(|| format!("{:?} {mode:?} benchmark", opt.source))?;
    }
    Ok(())
}
