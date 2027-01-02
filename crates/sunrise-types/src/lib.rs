//! Wire-independent values shared by the host, WebAssembly viewer and VDD.
pub mod annex_b;
pub mod modes;
use std::time::Duration;
// Local monotonic timestamps only. A reused texture has no new sample.
#[derive(Clone, Copy, Default)]
pub struct FrameTiming {
    pub backend: &'static str,
    pub sampled: Option<std::time::Instant>,
    pub capture: Option<Duration>,
    pub encode: Option<Duration>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct PcmAudioFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}
