//! Host frame interface and read-only local file replay.
use anyhow::{Context, Result, ensure};
use std::{path::Path, time::Duration};
pub use sunrise_types::FrameTiming;
use sunrise_types::annex_b::{
    H264AnnexBInspectReport, inspect_h264_annex_b, split_annex_b_access_units,
};
pub struct EncodedVideoFrame {
    pub data: Vec<u8>,
}
pub trait VideoSource: Send {
    fn timing(&self) -> FrameTiming {
        FrameTiming::default()
    }
    // The DISPLAY number of the monitor actually opened, including fallback.
    #[cfg(all(windows, feature = "capture-windows"))]
    fn display_number(&self) -> Option<usize> {
        None
    }
    fn description(&self) -> &str;
    fn frame_interval(&self) -> Duration;
    fn next_frame(&mut self) -> Result<EncodedVideoFrame>;
    fn poll_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        self.next_frame().map(Some)
    }
    fn set_bitrate(&mut self, _bits_per_second: u32) -> Result<()> {
        Ok(())
    }
    fn request_idr(&mut self) -> Result<()> {
        Ok(())
    }
}
pub(crate) fn inspect_h264_annex_b_file(path: impl AsRef<Path>) -> Result<H264AnnexBInspectReport> {
    let path = path.as_ref();
    let data = std::fs::read(path)
        .with_context(|| format!("failed to read H.264 Annex B file {}", path.display()))?;
    Ok(inspect_h264_annex_b(&data))
}

pub struct Replay {
    frames: Vec<Vec<u8>>,
    next: usize,
}
impl Replay {
    pub fn open() -> Result<Self> {
        let path = std::env::var_os("SUNRISE_H264_PATH").context("missing H.264 path")?;
        let data = std::fs::read(path)?;
        let frames = split_annex_b_access_units(&data);
        ensure!(!frames.is_empty(), "empty H.264 file");
        Ok(Self { frames, next: 0 })
    }
}
impl VideoSource for Replay {
    fn description(&self) -> &str {
        "Annex B replay"
    }
    fn frame_interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / 30.)
    }
    fn next_frame(&mut self) -> Result<EncodedVideoFrame> {
        let data = self.frames[self.next].clone();
        self.next = (self.next + 1) % self.frames.len();
        Ok(EncodedVideoFrame { data })
    }
    fn request_idr(&mut self) -> Result<()> {
        self.next = 0;
        Ok(())
    }
}
