//! Local-only capture and encode benchmark. No connection to a streaming server.
use anyhow::{Context, Result, bail, ensure};
use std::path::PathBuf;

mod bitstream;
mod metrics;
#[cfg(any(windows, test))]
mod pipeline;
#[cfg(any(windows, test))]
mod verify;
#[cfg(windows)]
mod windows;

const USAGE: &str = "\
sunrise-media-engine [--source gpu|window] [--mode serial|pooled|async|all]
    [--width 1920] [--height 1080] [--fps 120] [--mbps 24]
    [--warmup 60] [--frames 600] [--depth 2] [--verify-ffmpeg PATH]
    [--window-ms 3000] [--present-fps 120]
sunrise-media-engine --replay FILE.h264 [--frames 600] [--warmup 60]

gpu renders into encoder surfaces as fast as possible. window captures only
a moving test window created by this process. fps is the encoder time base,
not a claim about the display rate. replay measures CPU packet handling only.";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Source {
    Gpu,
    Window,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Mode {
    Serial,
    Pooled,
    Async,
}
#[derive(Debug)]
struct Options {
    source: Source,
    modes: &'static [Mode],
    width: u32,
    height: u32,
    fps: u32,
    mbps: u32,
    warmup: usize,
    frames: usize,
    depth: usize,
    replay: Option<PathBuf>,
    verify: Option<PathBuf>,
    window_ms: Option<u32>,
    present_fps: Option<u32>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opt = Self {
            source: Source::Gpu,
            modes: &[Mode::Serial, Mode::Pooled, Mode::Async],
            width: 1920,
            height: 1080,
            fps: 120,
            mbps: 24,
            warmup: 60,
            frames: 600,
            depth: 2,
            replay: None,
            verify: None,
            window_ms: None,
            present_fps: None,
        };
        let mut hardware = false;
        while let Some(flag) = args.next() {
            let v = args
                .next()
                .with_context(|| format!("missing value for {flag}"))?;
            hardware |= !matches!(flag.as_str(), "--frames" | "--warmup" | "--replay");
            match flag.as_str() {
                "--verify-ffmpeg" => opt.verify = Some(v.into()),
                "--replay" => opt.replay = Some(v.into()),
                "--source" => {
                    opt.source = match v.as_str() {
                        "gpu" => Source::Gpu,
                        "window" => Source::Window,
                        _ => bail!("source must be gpu or window"),
                    }
                }
                "--mode" => {
                    opt.modes = match v.as_str() {
                        "serial" => &[Mode::Serial],
                        "pooled" => &[Mode::Pooled],
                        "async" => &[Mode::Async],
                        "all" => &[Mode::Serial, Mode::Pooled, Mode::Async],
                        _ => bail!("unknown mode"),
                    }
                }
                "--width" => opt.width = v.parse()?,
                "--height" => opt.height = v.parse()?,
                "--fps" => opt.fps = v.parse()?,
                "--mbps" => opt.mbps = v.parse()?,
                "--present-fps" => opt.present_fps = Some(v.parse()?),
                "--window-ms" => opt.window_ms = Some(v.parse()?),
                "--frames" => opt.frames = v.parse()?,
                "--warmup" => opt.warmup = v.parse()?,
                "--depth" => opt.depth = v.parse()?,
                _ => bail!("unknown option {flag}"),
            }
        }
        ensure!(
            !hardware || opt.replay.is_none(),
            "replay cannot measure hardware"
        );
        for n in [opt.width, opt.height] {
            ensure!(
                (128..=4096).contains(&n) && n % 2 == 0,
                "expected even dimensions in 128..4096"
            );
        }
        ensure!(
            (1..=480).contains(&opt.fps) && (1..=500).contains(&opt.mbps),
            "invalid fps or bitrate"
        );
        ensure!(
            (2..=1_000_000).contains(&opt.frames) && opt.warmup <= 100_000,
            "invalid frame count"
        );
        ensure!((1..=4).contains(&opt.depth), "depth must be 1..4");
        if let Some(rate) = opt.present_fps {
            ensure!(
                opt.source == Source::Window && (1..=480).contains(&rate),
                "--present-fps requires window source and 1..480 Hz"
            );
        }
        if let Some(limit) = opt.window_ms {
            ensure!(
                opt.source == Source::Window && (100..=300_000).contains(&limit),
                "--window-ms requires window source and 100..300000 ms"
            );
        }
        if let Some(path) = &opt.verify {
            ensure!(
                path.is_absolute() && opt.warmup >= 8,
                "--verify-ffmpeg requires an absolute path and at least 8 warmup frames"
            );
        }
        Ok(opt)
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    if matches!(args.peek().map(String::as_str), Some("--help" | "-h")) {
        println!("{USAGE}");
        return Ok(());
    }
    let opt = Options::parse(args)?;
    if let Some(path) = &opt.replay {
        return bitstream::replay(&std::fs::read(path)?, opt.warmup, opt.frames);
    }
    #[cfg(windows)]
    return windows::run(&opt);
    #[cfg(not(windows))]
    bail!("GPU benchmark needs Windows x64 and an NVIDIA driver. No GPU samples recorded.\n{USAGE}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_workloads() {
        for args in [
            "--height 721",
            "--window-ms 2000",
            "--present-fps 120",
            "--source window --present-fps 0",
            "--source window --window-ms 0",
            "--depth 0",
            "--depth 5",
            "--frames 1",
            "--source desktop",
            "--mode unknown",
            "--verify-ffmpeg ffmpeg",
            "--fps 0",
            "--replay path --source gpu",
            "--width",
        ] {
            assert!(
                Options::parse(args.split_whitespace().map(String::from)).is_err(),
                "{args}"
            );
        }
    }
    #[test]
    fn presenter_rate_does_not_change_encoder_timing() {
        let opt = Options::parse(
            "--source window --present-fps 144 --window-ms 3000"
                .split_whitespace()
                .map(String::from),
        )
        .unwrap();
        assert_eq!(opt.present_fps, Some(144));
        assert_eq!(opt.fps, 120);
    }
    #[test]
    fn compares_all_modes_by_default() {
        let opt = Options::parse(std::iter::empty()).unwrap();
        assert_eq!(opt.modes, [Mode::Serial, Mode::Pooled, Mode::Async]);
        assert_eq!(opt.depth, 2);
    }
}
