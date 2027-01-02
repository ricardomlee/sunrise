//! D3D11/NVENC primitives and local-only capture and encode benchmarks.
//! The library never creates a listener or connects to a streaming server.
#[cfg(feature = "bench")]
use anyhow::{Context, Result, bail, ensure};
#[cfg(feature = "bench")]
use std::path::PathBuf;

mod bitstream;
#[cfg(any(windows, test))]
mod cadence;
#[cfg(any(windows, test))]
mod desktop;
#[cfg(any(test, feature = "bench"))]
mod metrics;
pub use sunrise_types::modes;
#[cfg(all(windows, feature = "desktop-capture"))]
pub mod capture;
#[cfg(feature = "bench")]
#[cfg(any(windows, test))]
mod pipeline;
#[cfg(feature = "bench")]
#[cfg(any(windows, test))]
mod retirement;
#[cfg(all(windows, feature = "speakers"))]
pub mod speakers;
#[cfg(feature = "bench")]
#[cfg(any(windows, test))]
mod trials;
#[cfg(any(windows, test))]
mod vdd_protocol;
#[cfg(any(windows, test))]
mod vdd_stream;
#[cfg(feature = "bench")]
#[cfg(any(windows, test))]
mod verify;
#[cfg(windows)]
mod windows;
#[cfg(any(test, feature = "bench"))]
#[doc(hidden)]
pub use metrics::CountingAllocator;
#[cfg(all(feature = "driver-allocator", not(any(test, feature = "bench"))))]
#[global_allocator]
static DRIVER: std::alloc::System = std::alloc::System;
#[cfg(windows)]
pub use windows::{BgraEncoder, CaptureClock, VddFrame, VddSource, VddTarget};
#[cfg(all(windows, feature = "bench"))]
pub use windows::{GpuReplay, ReplayWindow};

#[cfg(feature = "bench")]
const USAGE: &str = "\
sunrise-media-engine [--source gpu|window|monitor|dxgi|compare] [--mode serial|pooled|async|all]
    [--width 1920] [--height 1080] [--fps 120] [--mbps 24]
    [--warmup 60] [--frames 600] [--depth 2] [--verify-ffmpeg PATH]
    [--window-ms 3000] [--present-fps 120] [--presenter flip|blt]
sunrise-media-engine texture120|swapchain120|shared120|copy120 [--verify-ffmpeg PATH]
sunrise-media-engine pipeline 1080p120|1440p165|1440p240|4k120|4k144 serial|async1|async2
    [--preset p1|p2|p3] [--input bgra|nv12] [--gpu-load compute] [--sample-gpu] [--verify-ffmpeg PATH]
sunrise-media-engine quality p2|p3 60|120 MBPS|KBPSk FRAMES  (raw BGRA 1080p stdin -> Annex B stdout)
sunrise-media-engine quality-web p2|p3 60|120 MBPS|KBPSk FRAMES  (Web SDR settings, timing on stderr)
sunrise-media-engine pipeline120 serial|async1|async2 [--verify-ffmpeg PATH]
sunrise-media-engine iddcx120  (requires an active Sunrise VDD test device)
sunrise-media-engine vdd-status  (read-only, no pattern or capture)
sunrise-media-engine --replay FILE.h264 [--frames 600] [--warmup 60]

gpu renders into encoder surfaces as fast as possible. window captures only
a moving test window created by this process. monitor (WGC), dxgi and compare
include full primary display capture. They cover it with the test pattern
and use native dimensions. compare runs window, monitor and dxgi in order.
fps sets the encoder time base. replay measures CPU packet handling only.
pipeline defaults to p3 and direct BGRA. nv12 adds one GPU video processor pass.
--gpu-load compute runs a bounded, competing off-screen shader.
--sample-gpu queries local NVML counters on a single-NVIDIA-GPU host.";

#[cfg(feature = "bench")]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Source {
    Gpu,
    Window,
    Monitor,
    Dxgi,
    Compare,
}
#[cfg(feature = "bench")]
impl Source {
    fn needs_display(self) -> bool {
        matches!(self, Self::Monitor | Self::Dxgi | Self::Compare)
    }
    #[cfg(any(windows, test))]
    fn runs(self) -> &'static [Self] {
        match self {
            Self::Gpu => &[Self::Gpu],
            Self::Window => &[Self::Window],
            Self::Monitor => &[Self::Monitor],
            Self::Dxgi => &[Self::Dxgi],
            Self::Compare => &[Self::Window, Self::Monitor, Self::Dxgi],
        }
    }
}
#[cfg(feature = "bench")]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Presentation {
    Flip,
    Blt,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Mode {
    Serial,
    #[cfg(feature = "bench")]
    Pooled,
    Async,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Preset {
    #[cfg(feature = "bench")]
    P1,
    P2,
    #[default]
    P3,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Input {
    #[default]
    Bgra,
    #[cfg(feature = "bench")]
    Nv12,
}

#[derive(Debug, Clone)]
struct Options {
    #[cfg(feature = "bench")]
    source: Source,
    #[cfg(feature = "bench")]
    modes: &'static [Mode],
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    preset: Preset,
    input: Input,
    #[cfg(windows)]
    web_sdr: bool,
    #[cfg(windows)]
    codec: sunrise_types::VideoCodec,
    #[cfg(feature = "bench")]
    warmup: usize,
    #[cfg(feature = "bench")]
    frames: usize,
    #[cfg(feature = "bench")]
    depth: usize,
    #[cfg(feature = "bench")]
    replay: Option<PathBuf>,
    #[cfg(feature = "bench")]
    verify: Option<PathBuf>,
    #[cfg(feature = "bench")]
    window_ms: Option<u32>,
    #[cfg(feature = "bench")]
    explicit_size: bool,
    #[cfg(feature = "bench")]
    present_fps: Option<u32>,
    #[cfg(feature = "bench")]
    presenter: Presentation,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            #[cfg(feature = "bench")]
            source: Source::Gpu,
            #[cfg(feature = "bench")]
            modes: &[Mode::Serial, Mode::Pooled, Mode::Async],
            width: 1920,
            height: 1080,
            fps: 120,
            bitrate: 24_000_000,
            preset: Preset::default(),
            input: Input::default(),
            #[cfg(windows)]
            web_sdr: false,
            #[cfg(windows)]
            codec: Default::default(),
            #[cfg(feature = "bench")]
            warmup: 60,
            #[cfg(feature = "bench")]
            frames: 600,
            #[cfg(feature = "bench")]
            depth: 2,
            #[cfg(feature = "bench")]
            replay: None,
            #[cfg(feature = "bench")]
            verify: None,
            #[cfg(feature = "bench")]
            window_ms: None,
            #[cfg(feature = "bench")]
            explicit_size: false,
            #[cfg(feature = "bench")]
            present_fps: None,
            #[cfg(feature = "bench")]
            presenter: Presentation::Flip,
        }
    }
}

#[cfg(feature = "bench")]
impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mut opt = Self::default();
        let mut hardware = false;
        let mut explicit_presenter = false;
        let (mut width, mut height, mut explicit_mode, mut warmup) = (false, false, false, false);
        while let Some(flag) = args.next() {
            let v = args
                .next()
                .with_context(|| format!("missing value for {flag}"))?;
            hardware |= !matches!(flag.as_str(), "--frames" | "--warmup" | "--replay");
            width |= flag == "--width";
            height |= flag == "--height";
            explicit_mode |= flag == "--mode";
            warmup |= flag == "--warmup";
            match flag.as_str() {
                "--verify-ffmpeg" => opt.verify = Some(v.into()),
                "--replay" => opt.replay = Some(v.into()),
                "--source" => {
                    opt.source = match v.as_str() {
                        "gpu" => Source::Gpu,
                        "window" => Source::Window,
                        "monitor" => Source::Monitor,
                        "dxgi" => Source::Dxgi,
                        "compare" => Source::Compare,
                        _ => bail!("unknown capture source"),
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
                "--mbps" => {
                    opt.bitrate = v
                        .parse::<u32>()?
                        .checked_mul(1_000_000)
                        .context("bitrate overflow")?
                }
                "--present-fps" => opt.present_fps = Some(v.parse()?),
                "--presenter" => {
                    explicit_presenter = true;
                    opt.presenter = match v.as_str() {
                        "flip" => Presentation::Flip,
                        "blt" => Presentation::Blt,
                        _ => bail!("unknown presenter"),
                    };
                }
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
        ensure!(
            !explicit_presenter || opt.source != Source::Gpu,
            "--presenter requires a live source"
        );
        if opt.source.needs_display() {
            ensure!(
                width == height,
                "set both dimensions or use the display's native size"
            );
            opt.explicit_size = width;
            if !explicit_mode {
                opt.modes = &[Mode::Pooled];
            }
            if !warmup {
                opt.warmup = 8;
            }
            opt.window_ms.get_or_insert(3000);
            opt.present_fps.get_or_insert(opt.fps);
        }
        for n in [opt.width, opt.height] {
            ensure!(
                (128..=4096).contains(&n) && n % 2 == 0,
                "expected even dimensions in 128..4096"
            );
        }
        ensure!(
            (1..=480).contains(&opt.fps) && (1_000_000..=500_000_000).contains(&opt.bitrate),
            "invalid fps or bitrate"
        );
        ensure!(
            (2..=1_000_000).contains(&opt.frames) && opt.warmup <= 100_000,
            "invalid frame count"
        );
        ensure!((1..=4).contains(&opt.depth), "depth must be 1..4");
        if let Some(rate) = opt.present_fps {
            ensure!(
                opt.source != Source::Gpu && (1..=480).contains(&rate),
                "--present-fps requires a live source and 1..480 Hz"
            );
        }
        if let Some(limit) = opt.window_ms {
            ensure!(
                opt.source != Source::Gpu && (100..=300_000).contains(&limit),
                "--window-ms requires a live source and 100..300000 ms"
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

#[cfg(feature = "bench")]
struct Trial {
    profile: &'static str,
    mode: &'static str,
    depth: usize,
    compute: bool,
    sample_gpu: bool,
    opt: Options,
}

#[cfg(feature = "bench")]
impl Trial {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let alias = args.next();
        let profile = match alias.as_deref() {
            Some("pipeline120") => "1080p120".to_owned(),
            Some("pipeline") => args.next().context("missing pipeline profile")?,
            _ => bail!("expected pipeline or pipeline120"),
        };
        // Preserve approximately the same target bits/pixel as 1080p120.
        let (profile, width, height, fps, mbps) = match profile.as_str() {
            "1080p120" => ("1080p120", 1920, 1080, 120, 24),
            "1440p165" => ("1440p165", 2560, 1440, 165, 59),
            "1440p240" => ("1440p240", 2560, 1440, 240, 85),
            "4k120" => ("4k120", 3840, 2160, 120, 96),
            "4k144" => ("4k144", 3840, 2160, 144, 115),
            _ => bail!("expected 1080p120, 1440p165, 1440p240, 4k120 or 4k144"),
        };
        let (mode, depth) = match args.next().as_deref() {
            Some("serial") => ("serial", 1),
            Some("async1") => ("async1", 1),
            Some("async2") => ("async2", 2),
            _ => bail!("pipeline requires serial, async1 or async2"),
        };
        let pipeline = alias.as_deref() == Some("pipeline");
        let (mut preset, mut input) = (None, None);
        let (mut compute, mut sample_gpu, mut verify) = (false, false, None);
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "--preset" if pipeline && preset.is_none() => {
                    preset = Some(match args.next().as_deref() {
                        Some("p1") => Preset::P1,
                        Some("p2") => Preset::P2,
                        Some("p3") => Preset::P3,
                        _ => bail!("expected --preset p1, p2 or p3"),
                    });
                }
                "--input" if pipeline && input.is_none() => {
                    input = Some(match args.next().as_deref() {
                        Some("bgra") => Input::Bgra,
                        Some("nv12") => Input::Nv12,
                        _ => bail!("expected --input bgra or nv12"),
                    });
                }
                "--gpu-load" if pipeline && !compute => {
                    ensure!(
                        args.next().as_deref() == Some("compute"),
                        "expected --gpu-load compute"
                    );
                    compute = true;
                }
                "--sample-gpu" if pipeline && !sample_gpu => sample_gpu = true,
                "--verify-ffmpeg" if verify.is_none() => {
                    let path = PathBuf::from(args.next().context("missing FFmpeg path")?);
                    ensure!(path.is_absolute(), "expected an absolute FFmpeg path");
                    verify = Some(path);
                }
                _ => bail!("invalid or repeated pipeline option {flag}"),
            }
        }
        Ok(Self {
            profile,
            mode,
            depth,
            compute,
            sample_gpu,
            opt: Options {
                preset: preset.unwrap_or_default(),
                input: input.unwrap_or_default(),
                width,
                height,
                fps,
                bitrate: mbps * 1_000_000,
                verify,
                ..Options::parse(std::iter::empty())?
            },
        })
    }
}

#[cfg(feature = "bench")]
fn quality_args(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let preset = match args.next().as_deref() {
        Some("p2") => Preset::P2,
        Some("p3") => Preset::P3,
        _ => bail!("expected p2 or p3"),
    };
    let fps = args.next().context("missing fps")?.parse()?;
    let rate = args.next().context("missing Mbps")?;
    let (digits, scale) = match rate.strip_suffix('k') {
        Some(kbps) => (kbps, 1000),
        None => (rate.as_str(), 1_000_000),
    };
    let bitrate = digits
        .parse::<u32>()?
        .checked_mul(scale)
        .context("bitrate overflow")?;
    let frames = args.next().context("missing frame count")?.parse()?;
    ensure!(
        matches!(fps, 60 | 120)
            && (1_000_000..=100_000_000).contains(&bitrate)
            && (2..=600).contains(&frames)
            && args.next().is_none(),
        "invalid quality workload"
    );
    Ok(Options {
        preset,
        fps,
        bitrate,
        frames,
        ..Default::default()
    })
}

#[cfg(feature = "bench")]
pub fn run_cli() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    if matches!(args.peek().map(String::as_str), Some("--help" | "-h")) {
        println!("{USAGE}");
        return Ok(());
    }
    if matches!(
        args.peek().map(String::as_str),
        Some("quality" | "quality-web")
    ) {
        let web_sdr = args.next().as_deref() == Some("quality-web");
        let _opt = Options {
            web_sdr,
            ..quality_args(args)?
        };
        #[cfg(windows)]
        return windows::quality(&_opt);
        #[cfg(not(windows))]
        bail!("quality requires Windows and NVENC");
    }
    if matches!(args.peek().map(String::as_str), Some("vdd-status")) {
        args.next();
        ensure!(args.next().is_none(), "vdd-status has no options");
        #[cfg(windows)]
        {
            let output = VddSource::checked_target()?;
            let m = output.mode();
            println!(
                "Sunrise VDD ready, {}x{} {} Hz, dedicated={}",
                m.size.0,
                m.size.1,
                m.hz,
                output.is_only_output()
            );
            return Ok(());
        }
        #[cfg(not(windows))]
        bail!("vdd-status requires Windows");
    }
    if matches!(args.peek().map(String::as_str), Some("iddcx120")) {
        args.next();
        ensure!(args.next().is_none(), "iddcx120 has no options");
        #[cfg(windows)]
        return windows::vdd_client::benchmark();
        #[cfg(not(windows))]
        bail!("iddcx120 requires the Windows Sunrise VDD test device");
    }
    if matches!(
        args.peek().map(String::as_str),
        Some("pipeline" | "pipeline120")
    ) {
        let trial = Trial::parse(args)?;
        #[cfg(windows)]
        return windows::pipeline_control(trial);
        #[cfg(not(windows))]
        {
            let _ = (
                trial.mode,
                trial.depth,
                trial.compute,
                trial.sample_gpu,
                trial.opt.input,
                trial.opt.preset,
                trial.opt,
            );
            bail!("pipeline {} needs Windows and an NVIDIA GPU", trial.profile);
        }
    }
    if matches!(
        args.peek().map(String::as_str),
        Some("texture120" | "swapchain120" | "shared120" | "copy120")
    ) {
        let command = args.next().unwrap();
        let path = match (args.next().as_deref(), args.next(), args.next()) {
            (None, None, None) => None,
            (Some("--verify-ffmpeg"), Some(p), None) if std::path::Path::new(&p).is_absolute() => {
                Some(PathBuf::from(p))
            }
            _ => bail!("{command} accepts only --verify-ffmpeg absolute-path"),
        };
        #[cfg(windows)]
        return match command.as_str() {
            "texture120" => windows::texture_control(path.as_deref()),
            "swapchain120" => windows::worker_control(windows::Origin::Swapchain, path.as_deref()),
            "shared120" => windows::worker_control(windows::Origin::Shared, path.as_deref()),
            "copy120" => windows::worker_control(windows::Origin::Copy, path.as_deref()),
            _ => unreachable!(),
        };
        #[cfg(not(windows))]
        {
            let _ = path;
            bail!("{command} needs Windows and an NVIDIA GPU");
        }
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

#[cfg(feature = "bench")]
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quality_is_bounded_and_has_no_capture_flags() {
        let parse = |s: &str| quality_args(s.split_whitespace().map(String::from));
        let a = parse("p2 60 24 120").unwrap();
        let b = parse("p3 120 45 60").unwrap();
        assert_eq!(b.bitrate, 45_000_000);
        assert_eq!(parse("p3 60 23245k 60").unwrap().bitrate, 23_245_000);
        assert_eq!(
            (a.width, a.height, a.input, a.preset, b.preset),
            (1920, 1080, Input::Bgra, Preset::P2, Preset::P3)
        );
        for bad in [
            "p1 60 24 60",
            "p3 60 999k 60",
            "p3 60 100001k 60",
            "p2 60 4294967295k 60",
            "p2 60 24 601",
            "p2 60 24 1",
            "p2 30 24 60",
            "p2 60 0 60",
            "p3 120 45 60 --source monitor",
        ] {
            assert!(parse(bad).is_err());
        }
    }
    #[test]
    fn rejects_invalid_workloads() {
        for args in [
            "--height 721",
            "--window-ms 2000",
            "--present-fps 120",
            "--presenter blt",
            "--source compare --presenter fallback",
            "--source window --present-fps 0",
            "--source window --window-ms 0",
            "--depth 0",
            "--depth 5",
            "--frames 1",
            "--source desktop",
            "--source dxgi --height 1080",
            "--source compare --width 1920",
            "--source monitor --replay abc",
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
    fn compare_pins_live_workload_and_does_not_change_safe_defaults() {
        let opt = Options::parse(["--source", "compare"].into_iter().map(String::from)).unwrap();
        assert_eq!(opt.presenter, Presentation::Flip);
        let blt = Options::parse(
            "--source compare --presenter blt"
                .split_whitespace()
                .map(String::from),
        )
        .unwrap();
        assert_eq!(blt.presenter, Presentation::Blt);
        assert_eq!(opt.source.runs(), blt.source.runs());
        assert_eq!(opt.present_fps, blt.present_fps);
        assert_eq!(
            opt.source.runs(),
            [Source::Window, Source::Monitor, Source::Dxgi]
        );
        assert_eq!(opt.modes, [Mode::Pooled]);
        assert_eq!(
            (opt.present_fps, opt.window_ms, opt.warmup),
            (Some(120), Some(3000), 8)
        );
        assert!(!opt.explicit_size);
        let old = Options::parse(["--source", "window"].into_iter().map(String::from)).unwrap();
        assert!(!old.source.needs_display());
        assert_eq!(old.source.runs(), [Source::Window]);
        assert_eq!(
            Options::parse(std::iter::empty()).unwrap().source,
            Source::Gpu
        );
    }
    #[test]
    fn compares_all_modes_by_default() {
        let opt = Options::parse(std::iter::empty()).unwrap();
        assert_eq!(opt.modes, [Mode::Serial, Mode::Pooled, Mode::Async]);
        assert_eq!(opt.depth, 2);
    }
}
