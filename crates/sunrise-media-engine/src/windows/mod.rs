mod capture;
mod clock;
mod direct;
mod display;
mod dxgi;
mod gpu;
mod idd;
mod live;
mod nvenc;
mod power;
pub(crate) mod vdd_client;
pub use live::{VddFrame, VddSource};
pub use vdd_client::VddTarget;
mod wgc;
mod window;

use crate::{
    Mode, Options, Source, bitstream,
    metrics::{self, Frame},
    pipeline::{Pipeline, Step},
    verify,
};
use anyhow::{Context, Result, ensure};
use capture::Capture;
pub use clock::Clock as CaptureClock;
use clock::{Clock, wait_any};
pub(crate) use direct::{Origin, texture_control};
use display::{Composition, Display};
use gpu::Gpu;
pub(crate) use idd::{pipeline_control, worker_control};
pub use nvenc::BgraEncoder;
use nvenc::Encoder;
pub use window::{GpuReplay, ReplayWindow};

pub(crate) fn quality(opt: &Options) -> Result<()> {
    use std::io::{self, IsTerminal, Read, Write};
    ensure!(
        !io::stdin().is_terminal() && !io::stdout().is_terminal(),
        "use binary pipes for input and output"
    );
    let gpu = Gpu::new(false)?;
    let surface = gpu.surface(opt.width, opt.height)?;
    let mut encoder = BgraEncoder::for_quality(&surface.texture, opt)?;
    let mut pixels = vec![0u8; (opt.width * opt.height * 4) as usize];
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut times = Vec::with_capacity(opt.frames);
    for _ in 0..opt.frames {
        input
            .read_exact(&mut pixels)
            .context("truncated raw picture")?;
        // Only the offline reference reader uploads pixels. The live encoder
        // takes the capture stage's existing D3D11 resource on the same device.
        unsafe {
            gpu.context.UpdateSubresource(
                &surface.texture,
                0,
                None,
                pixels.as_ptr().cast(),
                opt.width * 4,
                0,
            );
        }
        let start = std::time::Instant::now();
        let packet = encoder.encode()?;
        times.push(start.elapsed().as_micros());
        output.write_all(&packet)?;
    }
    encoder.finish()?;
    output.flush()?;
    if opt.web_sdr {
        // Exclude the first IDR. Do not include the blocking pipe writes.
        let sample = &mut times[1..];
        sample.sort_unstable();
        eprintln!(
            "{}",
            json!({"encode_us_p50":sample[sample.len()/2],
            "encode_us_p95":sample[(sample.len()*95).div_ceil(100)-1]})
        );
    }
    Ok(())
}
use serde_json::json;
use window::Apartment;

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
    // Keep this diagnostic off the hot path. Failed phases never emit FPS.
    fn phase(&mut self, first: usize, count: usize, window_ms: Option<u32>) -> Result<Samples> {
        let Some(cap) = &self.capture else {
            return self.measure(first, count, window_ms);
        };
        let before = cap.counts();
        let composition = Composition::read();
        let start = self.clock.now();
        self.measure(first, count, window_ms).with_context(|| {
            let cap = self.capture.as_ref().unwrap();
            let end = cap.counts();
            let progress = self.watchdog.map_or(0, window::Watchdog::completed);
            json!({
                "warmup_phase":window_ms.is_none() && first == 0 && self.opt.warmup > 0,
                "phase_completed":progress.saturating_sub(first),
                "phase_ms":(self.clock.now()-start) as f64/10_000.,
                "width":self.opt.width,"height":self.opt.height,
                "presenter":format!("{:?}",self.opt.presenter).to_lowercase(),
                "presents":end.presents-before.presents,"present_busy":end.busy-before.busy,
                "occluded":end.occluded-before.occluded,"notifications":end.notifications-before.notifications,
                "session_display":power::state(),"dwm":Composition::delta(composition),
                "dxgi":cap.report().1,
            })
        })
    }
    // Consume exactly one signal. Always prefer an already-complete output
    // over more work, including when no new WGC frames arrive.
    fn retire_next(&self, q: &Pipeline, wait_for_pending: bool) -> Result<bool> {
        let event = self.encoder.event(q.received % self.encoder.len());
        let step = if wait_for_pending {
            Step::Retire
        } else {
            q.step()
        };
        match step {
            Step::Done => unreachable!(),
            Step::Retire => {
                if let Some(e) = event {
                    e.wait()?;
                }
                Ok(true)
            }
            Step::Submit => {
                if let Some(ready) = self.capture.as_ref().and_then(Capture::event) {
                    ready.wait()?;
                }
                Ok(false)
            }
            Step::Either => {
                let done = event.context("overlap needs async encoder")?;
                if let Some(ready) = self.capture.as_ref().and_then(Capture::event) {
                    Ok(wait_any(&[done.handle(), ready.handle()])? == 0)
                } else {
                    done.poll()
                }
            }
        }
    }

    fn measure(&mut self, first: usize, count: usize, window_ms: Option<u32>) -> Result<Samples> {
        if let Some(cap) = &mut self.capture {
            self.last_source = cap.clear_pending(&self.clock, self.last_source)?;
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
        let mut wait_for_pending = false;
        while q.step() != Step::Done {
            if self.retire_next(&q, wait_for_pending)? {
                wait_for_pending = false;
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
            let mut frame = if let Some(cap) = &mut self.capture {
                let pending = q.sent > q.received;
                let Some(f) = cap.acquire(self.gpu, dst, &self.clock, self.last_source, pending)?
                else {
                    // With no new desktop image, wait for submitted work rather
                    // than repeatedly polling duplication and delaying output.
                    wait_for_pending = pending;
                    if cap.event().is_some() {
                        skipped += 1;
                    }
                    ensure!(
                        self.clock.now() - progress < 50_000_000,
                        "no fresh capture frame for 5 seconds"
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

fn benchmark(
    opt: &Options,
    gpu: &Gpu,
    source: Source,
    display: Option<Display>,
    mode: Mode,
) -> Result<()> {
    let live = source != Source::Gpu;
    let watchdog = live.then(window::Watchdog::start);
    if live {
        eprintln!("{source:?}: initialize {mode:?} encoder");
    }
    let encoder = Encoder::new(gpu, opt, mode)?;
    let setup_registrations = encoder.registrations;
    let capture = live
        .then(|| Capture::start(gpu, opt, source, display))
        .transpose()?;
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
    run.phase(0, opt.warmup, None)?;
    if watchdog.is_some() {
        eprintln!("window: measure");
    }
    let composition = if live { Composition::read() } else { None };
    let sample = run.phase(opt.warmup, opt.frames, opt.window_ms)?;
    let dwm = Composition::delta(composition);
    let (short_interval, dxgi) = run
        .capture
        .take()
        .map(|cap| cap.report())
        .unwrap_or_default();
    if let Some(screen) = display {
        screen.confirm()?;
    }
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
    let wgc = matches!(source, Source::Window | Source::Monitor);
    let copied = if mode == Mode::Serial {
        sample.frames.iter().map(|f| f.bytes as u64).sum()
    } else {
        0
    };
    println!(
        "{}",
        json!({
            "benchmark":"d3d11_nvenc","adapter":gpu.name,"source":format!("{source:?}").to_lowercase(),
            "primary_display":display.is_some(),"display_hz":display.and_then(|d|d.refresh_hz),
            "remote_session":display.map(|d|d.remote),"dwm":dwm,"dxgi":dxgi,
            "session_display":power::state(),"presenter":live.then(||format!("{:?}",opt.presenter).to_lowercase()),
            "mode":format!("{mode:?}").to_lowercase(),"width":opt.width,"height":opt.height,"fps_timebase":opt.fps,
            "mbps_target":opt.bitrate / 1_000_000,"warmup":opt.warmup,"depth":depth,"in_flight_peak":sample.peak,
            "registered_at_setup":setup_registrations,"registrations_in_run":sample.registrations,
            "owner_rust_allocations":sample.allocations,"bitstream_copy_bytes":copied,
            "elapsed_ms":sample.elapsed_ticks as f64/10_000.,"frame_cap":opt.frames,"window_ms":opt.window_ms,
            "present_fps":opt.present_fps,"present_busy":sample.counts.busy,
            "presents":sample.counts.presents,"occluded":sample.counts.occluded,"wgc_notifications":wgc.then_some(sample.counts.notifications),
            "wgc_replaced":wgc.then_some(sample.replaced),"wgc_skipped":wgc.then_some(sample.skipped),"wgc_short_interval":short_interval,
            "acquire_over_frame_budget":acquire_over,
            "warmup_decoded":opt.verify.as_ref().map(|_|verify::COUNT),"over_frame_budget":over,"result":results,
        })
    );
    Ok(())
}

pub fn run(opt: &Options) -> Result<()> {
    let mut opt = opt.clone();
    let _observer = (opt.source != Source::Gpu)
        .then(power::Observer::start)
        .flatten();
    let display = opt
        .source
        .needs_display()
        .then(|| Display::bind(&mut opt))
        .transpose()?;
    let _apartment = matches!(
        opt.source,
        Source::Window | Source::Monitor | Source::Compare
    )
    .then(Apartment::enter)
    .transpose()?;
    let gpu = Gpu::new(opt.source != Source::Gpu)?;
    let mut failures = 0;
    for &mode in opt.modes {
        for &source in opt.source.runs() {
            if let Some(screen) = display {
                screen.confirm()?;
            }
            if let Err(e) = benchmark(&opt, &gpu, source, display, mode) {
                if opt.source != Source::Compare {
                    return Err(e).with_context(|| format!("{source:?} {mode:?} benchmark"));
                }
                eprintln!("{source:?} {mode:?} failed: {e:#}");
                failures += 1;
            }
        }
    }
    ensure!(
        failures == 0,
        "{failures} capture runs failed, see per-source diagnostics"
    );
    Ok(())
}
