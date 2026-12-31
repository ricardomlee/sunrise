//! Web game profiles share the persistent D3D11 encoder tested on reference clips.
//! Only the current raw texture is replaceable. Never skip an encoded P frame.
use crate::{
    arrival::{Arrival, Observations},
    encoder::{GameDesktop, GameTexture, WebQuality},
    media::{EncodedVideoFrame, FrameTiming, VideoSource},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use sunrise_media_engine::{BgraEncoder, CaptureClock, GpuReplay, ReplayWindow};
use windows_capture::{
    capture::{CaptureControl, Context as CaptureContext, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        GraphicsCaptureItemType, MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
};

struct Latest {
    first: Option<mpsc::SyncSender<()>>,
    texture: Option<GameTexture>,
    error: Option<String>,
    pending: Option<Arrival>,
    callbacks: u64,
    observations: Observations,
}

impl Latest {
    fn texture(&self) -> Result<&GameTexture> {
        if let Some(e) = &self.error {
            anyhow::bail!("game capture stopped: {e}");
        }
        self.texture
            .as_ref()
            .context("WGC did not supply a texture")
    }

    fn signal(&mut self) {
        if let Some(tx) = self.first.take() {
            let _ = tx.try_send(());
        }
    }
}

impl GraphicsCaptureApiHandler for Latest {
    type Flags = mpsc::SyncSender<()>;
    type Error = String;

    fn new(ctx: CaptureContext<Self::Flags>) -> Result<Self, String> {
        Ok(Self {
            first: Some(ctx.flags),
            texture: None,
            error: None,
            pending: None,
            callbacks: 0,
            observations: Observations::default(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), String> {
        let delivered = Instant::now();
        let stamp = frame
            .timestamp()
            .ok()
            .and_then(|t| u64::try_from(t.Duration).ok());
        if let Err(e) = GameTexture::update(&mut self.texture, frame) {
            self.error = Some(format!("{e:#}"));
            control.stop();
        } else {
            self.callbacks += 1;
            self.pending = Some(Arrival { delivered, stamp });
        }
        self.signal();
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), String> {
        self.error.get_or_insert_with(|| "WGC item closed".into());
        self.signal();
        Ok(())
    }
}

// CaptureControl does not automatically stop its thread on drop. Cover
// timeout and encoder initialization failure as well as normal disconnect.
struct Capture(Option<CaptureControl<Latest, String>>);

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(control) = self.0.take() {
            if let Err(e) = control.stop() {
                tracing::warn!(%e, "could not stop game capture cleanly");
            }
        }
    }
}

enum Input {
    Wgc(Capture),
    Dxgi(Box<GameDesktop>),
    Replay(GpuReplay),
}

struct Game {
    encoder: BgraEncoder,
    clock: CaptureClock,
    input: Input,
    // Stop the WGC session before destroying its test window.
    presenter: Option<ReplayWindow>,
    monitor: Option<usize>,
    fps: u32,
    index: u32,
    timing: FrameTiming,
    log: Log,
}

// A single local summary for the private fixture. No window title,
// absolute clock value or pixels are written to stdout.
impl Drop for Game {
    fn drop(&mut self) {
        let (Some(presenter), Input::Wgc(Capture(Some(control)))) = (&self.presenter, &self.input)
        else {
            return;
        };
        let [presents, busy, occluded] = presenter.present_counts();
        let shared = control.callback();
        let latest = shared.lock();
        let obs = &latest.observations;
        use std::io::Write;
        let _ = writeln!(
            std::io::stdout().lock(),
            "bench-wgc {presents} {busy} {occluded} {} {} {} {} {}",
            latest.callbacks,
            obs.taken,
            obs.ahead_delivery,
            obs.ahead_poll,
            obs.unavailable,
        );
    }
}

#[derive(Default)]
struct Log {
    since: Option<Instant>,
    encoded: u32,
    fresh: u32,
    encode_time: Duration,
}

impl Log {
    fn record(&mut self, timing: FrameTiming) {
        self.encoded += 1;
        self.fresh += u32::from(timing.sampled.is_some());
        self.encode_time += timing.encode.unwrap_or_default();
        let elapsed = self
            .since
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_secs_f64();
        if elapsed >= 5.0 {
            tracing::info!(
                backend = timing.backend,
                fps = f64::from(self.encoded) / elapsed,
                fresh_fps = f64::from(self.fresh) / elapsed,
                mean_encode_us = (self.encode_time.as_micros() / u128::from(self.encoded)) as u64,
                "game NVENC P2 samples"
            );
            *self = Self {
                since: Some(Instant::now()),
                ..Default::default()
            };
        }
    }
}

// SAFETY: the capture thread exclusively owns the session. Updates to the
// WGC texture are excluded during NVENC map, submit, completion and unmap.
unsafe impl Send for Game {}

fn monitor() -> Result<Monitor> {
    match std::env::var("SUNRISE_CAPTURE_MONITOR") {
        Ok(index) => Ok(Monitor::from_index(
            index.parse().context("invalid monitor")?,
        )?),
        Err(std::env::VarError::NotPresent) => Ok(Monitor::primary()?),
        Err(e) => Err(e.into()),
    }
}

pub fn desktop(q: WebQuality) -> Result<Box<dyn VideoSource>> {
    let target = monitor()?;
    let Some(dxgi) = GameDesktop::open(target)? else {
        return open(q, Some(target));
    };
    let encoder = BgraEncoder::game(dxgi.bgra(), q.fps, q.bitrate)?;
    Ok(Box::new(Game {
        encoder,
        clock: CaptureClock::new()?,
        input: Input::Dxgi(Box::new(dxgi)),
        presenter: None,
        monitor: Some(target.index()?),
        fps: q.fps,
        index: 0,
        timing: FrameTiming::default(),
        log: Log::default(),
    }))
}

// Only the immutable item and its window descriptor cross threads. The
// picker-specific guard in GraphicsCaptureItemType stays on the receiving side.
struct TestItem(
    windows::Graphics::Capture::GraphicsCaptureItem,
    windows_capture::window::Window,
);
impl From<TestItem> for GraphicsCaptureItemType {
    fn from(TestItem(item, window): TestItem) -> Self {
        Self::Window((item, window))
    }
}

pub fn benchmark(q: WebQuality, window: bool) -> Result<Box<dyn VideoSource>> {
    let file = std::path::PathBuf::from(std::env::var("SUNRISE_TEST_BGRA")?);
    if window {
        let (owner, item) = ReplayWindow::open(&file, q.fps)?;
        let window = windows_capture::window::Window::from_raw_hwnd(owner.handle() as *mut _);
        let target = TestItem(item, window);
        return wgc(
            q,
            target,
            None,
            Some(owner),
            CursorCaptureSettings::WithoutCursor,
        );
    }
    let clip = GpuReplay::open(&file)?;
    let encoder = BgraEncoder::game(clip.texture(), q.fps, q.bitrate)?;
    Ok(Box::new(Game {
        encoder,
        clock: CaptureClock::new()?,
        input: Input::Replay(clip),
        presenter: None,
        monitor: None,
        fps: q.fps,
        index: 0,
        timing: FrameTiming::default(),
        log: Log::default(),
    }))
}

pub fn open(profile: WebQuality, pinned: Option<Monitor>) -> Result<Box<dyn VideoSource>> {
    let target = match pinned {
        Some(m) => m,
        None => monitor()?,
    };
    let cursor = if crate::capture::capture_cursor_from_env()? {
        CursorCaptureSettings::WithCursor
    } else {
        CursorCaptureSettings::WithoutCursor
    };
    wgc(profile, target, Some(target.index()?), None, cursor)
}

fn wgc<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(
    profile: WebQuality,
    target: T,
    number: Option<usize>,
    presenter: Option<ReplayWindow>,
    cursor: CursorCaptureSettings,
) -> Result<Box<dyn VideoSource>> {
    let (tx, rx) = mpsc::sync_channel(1);
    let interval = if GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false) {
        MinimumUpdateIntervalSettings::Custom(Duration::from_millis(1))
    } else {
        MinimumUpdateIntervalSettings::Default
    };
    let settings = Settings::new(
        target,
        cursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        interval,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        tx,
    );
    let control = Latest::start_free_threaded(settings).context("start game WGC")?;
    let shared = control.callback();
    let capture = Capture(Some(control));
    rx.recv_timeout(Duration::from_millis(2500))
        .context("no initial WGC texture")?;
    let encoder = BgraEncoder::game(
        shared.lock().texture()?.bgra(),
        profile.fps,
        profile.bitrate,
    )
    .context("game capture needs an NVENC-capable D3D11 device")?;
    Ok(Box::new(Game {
        encoder,
        clock: CaptureClock::new()?,
        input: Input::Wgc(capture),
        presenter,
        monitor: number,
        fps: profile.fps,
        index: 0,
        timing: FrameTiming::default(),
        log: Log::default(),
    }))
}

impl VideoSource for Game {
    fn request_idr(&mut self) -> Result<()> {
        self.encoder.request_idr();
        Ok(())
    }
    fn timing(&self) -> FrameTiming {
        self.timing
    }
    fn display_number(&self) -> Option<usize> {
        self.monitor
    }
    fn description(&self) -> &str {
        match self.input {
            Input::Dxgi(_) => "DXGI / BGRA / NVENC P2",
            Input::Wgc(_) => "WGC / BGRA / NVENC P2",
            Input::Replay(_) => "offscreen GPU / BGRA / NVENC P2",
        }
    }
    fn frame_count_hint(&self) -> Option<usize> {
        None
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.fps))
    }

    fn next_frame(&mut self) -> Result<EncodedVideoFrame> {
        let (backend, sampled, start, data) = match &mut self.input {
            Input::Wgc(capture) => {
                let control = capture.0.as_ref().context("game capture stopped")?;
                ensure!(!control.is_finished(), "WGC thread exited");
                let shared = control.callback();
                let mut latest = shared.lock();
                latest.texture()?;
                let sampled = latest.pending.take().map(|arrival| {
                    let source = arrival.stamp.and_then(|stamp| self.clock.captured(stamp));
                    latest.observations.take(arrival, source)
                });
                let start = Instant::now();
                let data = self.encoder.encode()?;
                drop(latest);
                ("wgc", sampled, start, data)
            }
            Input::Dxgi(desktop) => {
                let sampled = if self.index == 0 {
                    None
                } else {
                    desktop
                        .refresh()?
                        .and_then(|ticks| self.clock.captured(self.clock.timestamp(ticks)))
                };
                ("dxgi", sampled, Instant::now(), self.encoder.encode()?)
            }
            Input::Replay(clip) => {
                let at = Instant::now();
                clip.draw(self.index);
                ("gpu", Some(at), Instant::now(), self.encoder.encode()?)
            }
        };
        self.timing = FrameTiming {
            backend,
            sampled,
            capture: sampled.map(|t| start - t),
            encode: Some(start.elapsed()),
        };
        self.log.record(self.timing);
        self.index = self.index.wrapping_add(1);
        Ok(EncodedVideoFrame {
            data,
            frame_index: self.index,
            timestamp_90khz: self.index.wrapping_mul(90_000 / self.fps),
        })
    }
}
