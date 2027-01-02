//! Web game profiles share the persistent D3D11 encoder tested on reference clips.
//! Only the current raw texture is replaceable. Never skip an encoded P frame.
use crate::{
    arrival::{Arrival, Observations},
    media::{EncodedVideoFrame, FrameTiming, VideoSource},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use sunrise_media_engine::capture::{GameDesktop, GameTexture};
pub struct WebQuality {
    pub fps: u32,
    pub bitrate: u32,
}
use sunrise_media_engine::{BgraEncoder, CaptureClock};
#[cfg(feature = "bench")]
use sunrise_media_engine::{GpuReplay, ReplayWindow};
use windows_capture::{
    capture::{CaptureControl, Context as CaptureContext, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, GraphicsCaptureItemType,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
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
        if let Some(control) = self.0.take()
            && let Err(e) = control.stop()
        {
            tracing::warn!(%e, "could not stop game capture cleanly");
        }
    }
}

enum Input {
    Wgc(Capture),
    Dxgi(Box<GameDesktop>),
    #[cfg(feature = "bench")]
    Replay(GpuReplay),
}

struct Game {
    encoder: BgraEncoder,
    clock: CaptureClock,
    input: Input,
    // Stop the WGC session before destroying its test window.
    #[cfg(feature = "bench")]
    presenter: Option<ReplayWindow>,
    monitor: Option<usize>,
    fps: u32,
    index: u32,
    timing: FrameTiming,
    idle: IdleFrames,
    log: Log,
}

// After a full refresh or the last moving frame, the encoder may still
// have detail to add to a stationary picture. Allow a short tail at the
// existing capture cadence. Stop early once it sends only a small delta.
#[derive(Default)]
struct IdleFrames {
    last: Option<Instant>,
    remaining: u8,
}

impl IdleFrames {
    fn due(&self, now: Instant) -> bool {
        self.remaining > 0
            || self
                .last
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(250))
    }

    fn sent(&mut self, start: Instant, fresh: bool, bytes: usize) {
        self.remaining = if bytes < 1024 {
            0
        } else if fresh || self.last.is_none() {
            12
        } else {
            self.remaining.saturating_sub(1)
        };
        self.last = Some(start);
    }
}

// A single local summary for the private fixture. No window title,
// absolute clock value or pixels are written to stdout.
#[cfg(feature = "bench")]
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
                "game NVENC samples"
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
    let encoder = BgraEncoder::web_sdr(dxgi.bgra(), q.fps, q.bitrate)?;
    Ok(Box::new(Game {
        encoder,
        clock: CaptureClock::new()?,
        input: Input::Dxgi(Box::new(dxgi)),
        #[cfg(feature = "bench")]
        presenter: None,
        monitor: Some(target.index()?),
        fps: q.fps,
        index: 0,
        timing: FrameTiming::default(),
        idle: IdleFrames::default(),
        log: Log::default(),
    }))
}

// Only the immutable item and its window descriptor cross threads. The
// picker-specific guard in GraphicsCaptureItemType stays on the receiving side.
#[cfg(feature = "bench")]
struct TestItem(
    windows::Graphics::Capture::GraphicsCaptureItem,
    windows_capture::window::Window,
);
#[cfg(feature = "bench")]
impl From<TestItem> for GraphicsCaptureItemType {
    fn from(TestItem(item, window): TestItem) -> Self {
        Self::Window((item, window))
    }
}

#[cfg(feature = "bench")]
pub fn benchmark(q: WebQuality, window: bool) -> Result<Box<dyn VideoSource>> {
    let file = crate::benchmark::config()
        .clip
        .as_ref()
        .context("missing clip")?;
    if window {
        let (owner, item) = ReplayWindow::open(file, q.fps)?;
        let window = windows_capture::window::Window::from_raw_hwnd(owner.handle() as *mut _);
        let target = TestItem(item, window);
        return wgc(
            q,
            target,
            None,
            Some(owner),
            CursorCaptureSettings::WithoutCursor,
            None,
        );
    }
    let clip = GpuReplay::open(file)?;
    let encoder = BgraEncoder::web_sdr(clip.texture(), q.fps, q.bitrate)?;
    Ok(Box::new(Game {
        encoder,
        clock: CaptureClock::new()?,
        input: Input::Replay(clip),
        presenter: None,
        monitor: None,
        fps: q.fps,
        index: 0,
        timing: FrameTiming::default(),
        idle: IdleFrames::default(),
        log: Log::default(),
    }))
}

pub fn open(profile: WebQuality, pinned: Option<Monitor>) -> Result<Box<dyn VideoSource>> {
    let target = match pinned {
        Some(m) => m,
        None => monitor()?,
    };
    let cursor = if sunrise_media_engine::capture::capture_cursor_from_env()? {
        CursorCaptureSettings::WithCursor
    } else {
        CursorCaptureSettings::WithoutCursor
    };
    wgc(
        profile,
        target,
        Some(target.index()?),
        #[cfg(feature = "bench")]
        None,
        cursor,
        None,
    )
}

/// Dedicated desktop capture. Never consult a monitor override
/// or the primary display. The caller owns the worker's dedicated VDD lease.
pub(super) fn desktop_wgc(
    target: Monitor,
    size: (u32, u32),
    fps: u32,
    bitrate: u32,
    codec: sunrise_types::VideoCodec,
) -> Result<Box<dyn VideoSource>> {
    wgc(
        WebQuality { fps, bitrate },
        target,
        Some(target.index()?),
        #[cfg(feature = "bench")]
        None,
        CursorCaptureSettings::WithCursor,
        Some((size, codec)),
    )
}

fn wgc<T: TryInto<GraphicsCaptureItemType> + Send + 'static>(
    profile: WebQuality,
    target: T,
    number: Option<usize>,
    #[cfg(feature = "bench")] presenter: Option<ReplayWindow>,
    cursor: CursorCaptureSettings,
    desktop: Option<((u32, u32), sunrise_types::VideoCodec)>,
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
        sunrise_media_engine::capture::wgc_border(),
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
    let encoder = BgraEncoder::web_codec(
        shared
            .lock()
            .texture
            .as_mut()
            .context("no WGC texture")?
            .output(desktop.map(|(size, _)| size))?,
        profile.fps,
        profile.bitrate,
        desktop.map(|(_, codec)| codec).unwrap_or_default(),
    )
    .context("game capture needs an NVENC-capable D3D11 device")?;
    Ok(Box::new(Game {
        encoder,
        clock: CaptureClock::new()?,
        input: Input::Wgc(capture),
        #[cfg(feature = "bench")]
        presenter,
        monitor: number,
        fps: profile.fps,
        index: 0,
        timing: FrameTiming::default(),
        idle: IdleFrames::default(),
        log: Log::default(),
    }))
}

impl VideoSource for Game {
    fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        self.encoder.set_bitrate(bitrate)
    }
    fn request_idr(&mut self) -> Result<()> {
        self.idle = IdleFrames::default();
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
            Input::Dxgi(_) if self.fps == 60 => "DXGI / BGRA / NVENC P3",
            Input::Wgc(_) if self.fps == 60 => "WGC / BGRA / NVENC P3",
            #[cfg(feature = "bench")]
            Input::Replay(_) if self.fps == 60 => "offscreen GPU / BGRA / NVENC P3",
            Input::Dxgi(_) => "DXGI / BGRA / NVENC P2",
            Input::Wgc(_) => "WGC / BGRA / NVENC P2",
            #[cfg(feature = "bench")]
            Input::Replay(_) => "offscreen GPU / BGRA / NVENC P2",
        }
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.fps))
    }

    fn next_frame(&mut self) -> Result<EncodedVideoFrame> {
        self.idle = IdleFrames::default();
        self.poll_frame()?.context("missing requested picture")
    }

    fn poll_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        let repeat_due = self.idle.due(Instant::now());
        let (backend, sampled, start, data) = match &mut self.input {
            Input::Wgc(capture) => {
                let control = capture.0.as_ref().context("game capture stopped")?;
                ensure!(!control.is_finished(), "WGC thread exited");
                let shared = control.callback();
                let mut latest = shared.lock();
                latest.texture()?;
                if latest.pending.is_none() && !repeat_due {
                    return Ok(None);
                }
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
                let updated = if self.index == 0 {
                    None
                } else {
                    desktop.refresh()?
                };
                if updated.is_none() && !repeat_due {
                    return Ok(None);
                }
                let sampled =
                    updated.and_then(|ticks| self.clock.captured(self.clock.timestamp(ticks)));
                ("dxgi", sampled, Instant::now(), self.encoder.encode()?)
            }
            #[cfg(feature = "bench")]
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
        self.idle.sent(start, sampled.is_some(), data.len());
        Ok(Some(EncodedVideoFrame { data }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_refines_a_new_reference_then_returns_to_heartbeats() {
        let mut idle = IdleFrames::default();
        let mut now = Instant::now();
        assert!(idle.due(now));
        idle.sent(now, false, 20_000);
        for _ in 0..12 {
            now += Duration::from_millis(17);
            assert!(idle.due(now));
            idle.sent(now, false, 8_000);
        }
        assert!(!idle.due(now + Duration::from_millis(249)));
        now += Duration::from_millis(250);
        assert!(idle.due(now));
        idle.sent(now, false, 8_000);
        assert!(!idle.due(now));
        idle.sent(now, true, 20_000);
        assert!(idle.due(now));
        idle.sent(now, false, 100);
        assert!(!idle.due(now));
    }
}
