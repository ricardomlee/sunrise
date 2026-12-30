//! Native WGC for Windows sessions that cannot use Desktop Duplication.
//! Only the current raw texture is replaceable. Never skip an encoded P frame.
use crate::{
    encoder::{GameEncoder, GameTexture, WebQuality},
    media::{EncodedVideoFrame, FrameTiming, VideoSource},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use windows_capture::{
    capture::{CaptureControl, Context as CaptureContext, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
};

struct Latest {
    first: Option<mpsc::SyncSender<()>>,
    texture: Option<GameTexture>,
    error: Option<String>,
    arrived: Option<Instant>,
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
            arrived: None,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), String> {
        let arrived = Instant::now();
        if let Err(e) = GameTexture::update(&mut self.texture, frame) {
            self.error = Some(format!("{e:#}"));
            control.stop();
        } else {
            self.arrived = Some(arrived);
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

struct Game {
    encoder: GameEncoder,
    capture: Capture,
    monitor: usize,
    fps: u32,
    index: usize,
    sample: Instant,
    encoded: u32,
    fresh: u32,
    encode_time: Duration,
    timing: FrameTiming,
}

// SAFETY: As with the DXGI source, the native session has one owner. Only
// the synchronous video worker calls it, via &mut self. WGC's callback mutex
// excludes CopyResource for the entire NVENC map/encode/bitstream/unmap.
unsafe impl Send for Game {}

pub fn open(profile: WebQuality, pinned: Option<Monitor>) -> Result<Box<dyn VideoSource>> {
    let monitor = match pinned {
        Some(m) => m,
        None => match std::env::var("SUNRISE_CAPTURE_MONITOR") {
            Ok(index) => Monitor::from_index(index.parse().context("invalid monitor")?)?,
            Err(std::env::VarError::NotPresent) => Monitor::primary()?,
            Err(e) => return Err(e.into()),
        },
    };
    let number = monitor.index()?;
    let cursor = if crate::capture::capture_cursor_from_env()? {
        CursorCaptureSettings::WithCursor
    } else {
        CursorCaptureSettings::WithoutCursor
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let interval = if GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false) {
        MinimumUpdateIntervalSettings::Custom(Duration::from_millis(1))
    } else {
        MinimumUpdateIntervalSettings::Default
    };
    let settings = Settings::new(
        monitor,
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
    let encoder = GameEncoder::new(shared.lock().texture()?, profile)
        .context("game capture needs an NVENC-capable D3D11 device")?;
    Ok(Box::new(Game {
        encoder,
        capture,
        monitor: number,
        fps: profile.fps,
        index: 0,
        sample: Instant::now(),
        encoded: 0,
        fresh: 0,
        encode_time: Duration::ZERO,
        timing: FrameTiming::default(),
    }))
}

impl VideoSource for Game {
    fn timing(&self) -> FrameTiming {
        self.timing
    }
    fn display_number(&self) -> Option<usize> {
        Some(self.monitor)
    }
    fn description(&self) -> &str {
        "game WGC / D3D11 / native NVENC"
    }
    fn frame_count_hint(&self) -> Option<usize> {
        None
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.fps))
    }

    fn next_frame(&mut self) -> Result<EncodedVideoFrame> {
        let control = self.capture.0.as_ref().context("game capture stopped")?;
        ensure!(!control.is_finished(), "WGC thread exited");
        let shared = control.callback();
        // Re-encode the last texture on a motionless desktop. Do not hold
        // the callback lock while waiting for the next tick or the network.
        let mut latest = shared.lock();
        let start = Instant::now();
        let data = self.encoder.encode(latest.texture()?, self.index)?;
        let encode = start.elapsed();
        let sampled = latest.arrived.take();
        drop(latest);
        self.timing = FrameTiming {
            backend: "wgc",
            sampled,
            capture: sampled.map(|at| start - at),
            encode: Some(encode),
        };
        self.encode_time += encode;
        self.fresh += u32::from(sampled.is_some());
        self.encoded += 1;
        let elapsed = self.sample.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            tracing::info!(
                fps = f64::from(self.encoded) / elapsed,
                fresh_fps = f64::from(self.fresh) / elapsed,
                mean_encode_us = (self.encode_time.as_micros() / u128::from(self.encoded)) as u64,
                "game WGC samples"
            );
            self.sample = Instant::now();
            self.encoded = 0;
            self.fresh = 0;
            self.encode_time = Duration::ZERO;
        }
        self.index = self.index.wrapping_add(1);
        let frame_index = self.index as u32;
        Ok(EncodedVideoFrame {
            data,
            frame_index,
            timestamp_90khz: frame_index.wrapping_mul(90_000 / self.fps),
        })
    }
}
