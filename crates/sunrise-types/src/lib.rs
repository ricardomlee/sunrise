//! Wire-independent values shared by the host, WebAssembly viewer and VDD.
pub mod annex_b;
pub mod modes;

/// Coded picture format. Zero keeps legacy desktop and VDD requests compatible.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub const fn wire_id(self) -> u32 {
        match self {
            Self::H264 => 0,
            Self::Av1 => 1,
            Self::Hevc => 2,
        }
    }

    pub const fn from_wire_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::H264),
            1 => Some(Self::Av1),
            2 => Some(Self::Hevc),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }
}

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
