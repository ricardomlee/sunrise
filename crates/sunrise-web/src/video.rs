//! A single owner per capture session. Never block the RTC worker on DXGI or NVENC.
use crate::media::{self, VideoSource};
#[cfg(all(windows, feature = "capture-windows"))]
use crate::session;
use anyhow::{Context, Result, ensure};
use std::{
    env,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc};

// The signaling task can be cancelled while a blocking Windows call still owns
// DXGI and the encoder. Keep this permit on the worker until both have dropped.
static CAPTURE: Semaphore = Semaphore::const_new(1);

#[derive(Debug, Clone, Copy)]
pub enum Source {
    File,
    BenchReplay,
    #[cfg(all(windows, feature = "native-nvenc"))]
    Desktop,
    #[cfg(all(windows, feature = "native-nvenc"))]
    Vdd(crate::vdd::Kind),
    #[cfg(all(windows, feature = "native-nvenc"))]
    Benchmark {
        window: bool,
    },
    #[cfg(all(windows, feature = "capture-windows"))]
    FfmpegNvenc,
    #[cfg(all(windows, feature = "capture-windows"))]
    Parsec(crate::parsec::Binding),
    #[cfg(all(windows, feature = "capture-windows"))]
    Managed,
}

/// An allowlist keeps arbitrary encoder arguments out of the HTTP interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    Host,
    Saver,
    Balanced,
    Sharp,
    Smooth,
    Game60,
    Game120,
    Detail720,
    Detail900,
    Detail1080,
    Native {
        mode: crate::modes::Mode,
        direct: bool,
        fps: u32,
    },
}
impl Quality {
    pub fn negotiate(
        profile: &[u8],
        resolution: Option<&[u8]>,
        hz: Option<&[u8]>,
        desktop: bool,
    ) -> Option<Self> {
        let Some(hz) = hz else {
            return Self::requested(profile, resolution, desktop);
        };
        if !desktop {
            return None;
        }
        let mode = crate::modes::Mode::parse(
            std::str::from_utf8(resolution?).ok()?,
            std::str::from_utf8(hz).ok()?,
        )?;
        let (direct, fps) = match profile {
            b"detail60" => (false, 60),
            b"detail120" => (false, 120),
            b"game60" => (true, 60),
            b"game120" => (true, 120),
            _ => return None,
        };
        Some(Self::Native { mode, direct, fps })
    }

    pub fn requested(profile: &[u8], resolution: Option<&[u8]>, desktop: bool) -> Option<Self> {
        match (desktop, profile, resolution) {
            (true, b"detail60", Some(b"1280x720")) => Some(Self::Detail720),
            (true, b"detail60", Some(b"1600x900")) => Some(Self::Detail900),
            (true, b"detail60", Some(b"1920x1080")) => Some(Self::Detail1080),
            (_, _, None) => Self::parse(profile),
            _ => None,
        }
    }

    fn detail_size(self) -> Option<(u32, u32)> {
        match self {
            Self::Detail720 => Some((1280, 720)),
            Self::Detail900 => Some((1600, 900)),
            Self::Detail1080 => Some((1920, 1080)),
            Self::Native {
                mode,
                direct: false,
                ..
            } => Some(mode.size),
            _ => None,
        }
    }

    pub fn parse(value: &[u8]) -> Option<Self> {
        Some(match value {
            b"host" => Self::Host,
            b"saver" => Self::Saver,
            b"balanced" => Self::Balanced,
            b"sharp" => Self::Sharp,
            b"smooth" => Self::Smooth,
            b"game60" => Self::Game60,
            b"game120" => Self::Game120,
            _ => return None,
        })
    }

    pub fn game(self) -> bool {
        matches!(
            self,
            Self::Game60
                | Self::Game120
                | Self::Detail720
                | Self::Detail900
                | Self::Detail1080
                | Self::Native { .. }
        )
    }

    fn settings(self) -> Option<(u32, u32)> {
        Some(match self {
            Self::Host => return None,
            Self::Saver => (24, 6_000_000),
            Self::Balanced => (30, 12_000_000),
            Self::Sharp => (30, 25_000_000),
            Self::Smooth => (60, 32_000_000),
            Self::Game60 => (60, 24_000_000),
            Self::Game120 => (120, 45_000_000),
            Self::Detail720 => (60, 18_000_000),
            Self::Detail900 => (60, 28_000_000),
            Self::Detail1080 => (60, 40_000_000),
            Self::Native { mode, direct, fps } => (fps, mode.budget(direct, fps) * 1_000_000),
        })
    }
}

#[derive(Default)]
pub struct Stats {
    pub trial: Option<crate::trial::Connection>,
    pub bytes: AtomicU64,
    pub meter: crate::performance::Meter,
    pub route: crate::route::Route,
    pub game: bool,
    pub bitrate: AtomicU32,
    pub network: Option<crate::network::Network>,
    pub desktop_fallback: AtomicBool,
    pub request_idr: AtomicBool,
    pub local_viewer: AtomicBool,
    pub clock_hold: AtomicBool,
    pub(crate) vdd_refresh: Option<std::sync::Mutex<Option<Instant>>>,
    #[cfg(all(windows, feature = "capture-windows"))]
    pub display: std::sync::OnceLock<crate::controls::Target>,
    pub finish: AtomicBool,
}

impl Stats {
    pub fn companion_refresh(&self) -> bool {
        if !self.game {
            return false;
        }
        if let Some(log) = &self.trial {
            return log.refresh();
        }
        let Some(mut last) = self.vdd_refresh.as_ref().and_then(|m| m.lock().ok()) else {
            return false;
        };
        if self.bytes.load(Ordering::Relaxed) == 0
            || last.is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    pub fn event(&self, category: &'static str) {
        if let Some(log) = &self.trial {
            log.event(category);
        }
    }
}

#[derive(Clone)]
pub struct Stream {
    pub source: Source,
    quality: Quality,
    pub stats: Arc<Stats>,
    #[cfg(all(windows, feature = "capture-windows"))]
    pub displays: Option<crate::parsec::managed::Client>,
}
impl Stream {
    pub fn detail(&self) -> bool {
        self.quality.detail_size().is_some()
    }

    pub fn game120(&self) -> bool {
        matches!(
            self.quality,
            Quality::Game120 | Quality::Native { fps: 120, .. }
        )
    }

    #[cfg(test)]
    pub fn new(source: Source, quality: Quality, trial: Option<crate::trial::Connection>) -> Self {
        Self::configured(source, quality, trial, None)
    }

    pub fn configured(
        source: Source,
        quality: Quality,
        trial: Option<crate::trial::Connection>,
        desktop: Option<crate::network::Settings>,
    ) -> Self {
        let max = quality
            .settings()
            .filter(|_| quality.game() && !source.is_file())
            .map_or(0, |(_, bps)| bps);
        let network = desktop
            .filter(|_| max > 0)
            .map(|settings| crate::network::Network::new(max, settings));
        Self {
            source,
            quality,
            stats: Arc::new(Stats {
                trial,
                game: quality.game(),
                #[cfg(all(windows, feature = "native-nvenc"))]
                vdd_refresh: matches!(source, Source::Vdd(_)).then(Default::default),
                bitrate: AtomicU32::new(network.as_ref().map_or(max, |n| n.initial())),
                network,
                ..Stats::default()
            }),
            #[cfg(all(windows, feature = "capture-windows"))]
            displays: None,
        }
    }
}

fn check_file(path: &Path) -> Result<()> {
    let report = media::inspect_h264_annex_b_file(path)?;
    ensure!(
        report.failures.is_empty()
            && report.first_idr_frame_index == Some(1)
            && report.parameter_sets_available_by_first_idr,
        "expected an Annex B stream beginning with SPS, PPS and an IDR"
    );
    Ok(())
}

#[cfg(all(windows, feature = "capture-windows"))]
fn desktop_label() -> &'static str {
    if session::rdp() { "rdp" } else { "desktop" }
}

impl Source {
    pub fn is_file(self) -> bool {
        matches!(self, Self::File | Self::BenchReplay)
    }

    fn replay_interval(self, quality: Quality) -> Result<Duration> {
        let fps = match self {
            Self::File => 30,
            Self::BenchReplay if quality.game() => quality.settings().context("game rate")?.0,
            _ => anyhow::bail!("expected a replay rate"),
        };
        Ok(Duration::from_secs_f64(1.0 / f64::from(fps)))
    }

    pub fn disconnected(self) -> bool {
        #[cfg(all(windows, feature = "capture-windows"))]
        if !self.is_file() {
            #[cfg(feature = "native-nvenc")]
            if matches!(
                self,
                Self::Benchmark { window: false } | Self::Vdd(crate::vdd::Kind::Offscreen)
            ) {
                return false;
            }
            return session::disconnected();
        }
        false
    }

    pub fn verify_display(self) -> Result<()> {
        #[cfg(all(windows, feature = "capture-windows"))]
        match self {
            Self::Parsec(binding) => {
                binding.verify()?;
            }
            Self::Managed => crate::session::ready()?,
            #[cfg(feature = "native-nvenc")]
            Self::Vdd(
                crate::vdd::Kind::Native
                | crate::vdd::Kind::Desktop
                | crate::vdd::Kind::Pattern
                | crate::vdd::Kind::Split
                | crate::vdd::Kind::Game,
            ) => crate::session::ready()?,
            _ => {}
        }
        Ok(())
    }

    pub fn configured(mode: super::Mode) -> Result<Self> {
        if matches!(
            mode,
            super::Mode::NativeVdd
                | super::Mode::PublicDesktop
                | super::Mode::PublicGame
                | super::Mode::BenchVdd
                | super::Mode::BenchIddCx
                | super::Mode::BenchIddCxSplit
                | super::Mode::BenchIddCxGame
        ) {
            #[cfg(all(windows, feature = "native-nvenc"))]
            {
                ensure!(
                    env::var_os("SUNRISE_VIDEO_SOURCE").is_none()
                        && env::var_os("SUNRISE_CAPTURE_MONITOR").is_none(),
                    "explicit VDD mode conflicts with a capture override"
                );
                use crate::vdd::Kind;
                let kind = match mode {
                    super::Mode::BenchVdd => Kind::Offscreen,
                    super::Mode::BenchIddCx => Kind::Pattern,
                    super::Mode::BenchIddCxSplit => Kind::Split,
                    super::Mode::PublicDesktop => Kind::Desktop,
                    super::Mode::BenchIddCxGame | super::Mode::PublicGame => Kind::Game,
                    _ => Kind::Native,
                };
                if kind != Kind::Offscreen {
                    crate::session::ready()?;
                    if matches!(kind, Kind::Split | Kind::Game | Kind::Desktop) {
                        crate::vdd::split::prepare(
                            kind == Kind::Game,
                            mode == super::Mode::PublicGame,
                            kind == Kind::Desktop,
                        )?;
                    } else {
                        sunrise_media_engine::VddSource::check_device()?;
                    }
                }
                return Ok(Self::Vdd(kind));
            }
            #[cfg(not(all(windows, feature = "native-nvenc")))]
            anyhow::bail!("VDD needs Windows native-nvenc");
        }
        if mode == super::Mode::BenchReplay {
            ensure!(
                env::var_os("SUNRISE_VIDEO_SOURCE").is_none(),
                "do not combine a replay test with a capture source"
            );
            let path = env::var("SUNRISE_H264_PATH").context("missing replay file")?;
            check_file(Path::new(&path))?;
            return Ok(Self::BenchReplay);
        }
        if mode.benchmark() {
            #[cfg(all(windows, feature = "native-nvenc"))]
            {
                ensure!(
                    env::var_os("SUNRISE_VIDEO_SOURCE").is_none(),
                    "do not combine a Web test with a capture source"
                );
                let path = env::var("SUNRISE_TEST_BGRA").context("missing 60-frame test clip")?;
                ensure!(
                    Path::new(&path).is_absolute() && Path::new(&path).is_file(),
                    "expected an absolute clip path"
                );
                return Ok(Self::Benchmark {
                    window: mode == super::Mode::BenchWindow,
                });
            }
            #[cfg(not(all(windows, feature = "native-nvenc")))]
            anyhow::bail!("Web benchmark needs Windows native-nvenc");
        }
        let parsec = matches!(mode, super::Mode::Parsec | super::Mode::ManageParsec);
        let name = source_name(parsec, env::var("SUNRISE_VIDEO_SOURCE").ok())?;
        match name.as_str() {
            "file" => {
                let path = env::var("SUNRISE_H264_PATH")
                    .context("set SUNRISE_H264_PATH for file replay")?;
                check_file(Path::new(&path))?;
                Ok(Self::File)
            }
            #[cfg(all(windows, feature = "native-nvenc"))]
            "native-nvenc" => Ok(Self::Desktop),
            #[cfg(all(windows, feature = "capture-windows"))]
            "ffmpeg-nvenc" => {
                let path =
                    env::var("SUNRISE_FFMPEG").context("specify the full path to ffmpeg.exe")?;
                ensure!(
                    Path::new(&path).is_absolute() && Path::new(&path).is_file(),
                    "invalid SUNRISE_FFMPEG"
                );
                if mode == super::Mode::ManageParsec {
                    crate::parsec::managed::check()?;
                    Ok(Self::Managed)
                } else if parsec {
                    let (binding, _) = crate::parsec::resolve()?;
                    Ok(Self::Parsec(binding))
                } else {
                    Ok(Self::FfmpegNvenc)
                }
            }
            _ => anyhow::bail!(
                "unsupported video source {name}. Build on Windows with native-nvenc or set SUNRISE_VIDEO_SOURCE=file"
            ),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::File | Self::BenchReplay => "replay",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Desktop => desktop_label(),
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Benchmark { window: true } => "bench-window",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Benchmark { window: false } => "bench-gpu",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Vdd(crate::vdd::Kind::Offscreen) => "bench-vdd",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Vdd(crate::vdd::Kind::Native | crate::vdd::Kind::Desktop) => "native-vdd",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Vdd(crate::vdd::Kind::Pattern | crate::vdd::Kind::Split) => "bench-iddcx",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Vdd(crate::vdd::Kind::Game) => "bench-iddcx-game",
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::FfmpegNvenc => desktop_label(),
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::Parsec(_) => "parsec",
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::Managed => "parsec-managed",
        }
    }

    fn open(self, _quality: Quality) -> Result<Box<dyn VideoSource>> {
        #[cfg(all(windows, feature = "capture-windows"))]
        let profile = _quality
            .settings()
            .map(|(fps, bitrate)| crate::encoder::WebQuality {
                fps,
                bitrate,
                game: _quality.game(),
            });
        #[cfg(all(windows, feature = "native-nvenc"))]
        if let Some(q) = profile.filter(|q| q.game) {
            match self {
                Self::Parsec(binding) => {
                    let source = crate::game::open(q, Some(binding.verify()?))?;
                    binding.verify()?;
                    return Ok(source);
                }
                Self::FfmpegNvenc => return crate::game::open(q, None),
                Self::Desktop if session::rdp() => return crate::game::open(q, None),
                Self::Desktop => return crate::game::desktop(q),
                Self::Benchmark { window } => return crate::game::benchmark(q, window),
                Self::Vdd(_) => anyhow::bail!("VDD owns its encoder"),
                Self::File | Self::BenchReplay | Self::Managed => {}
            }
        }
        match self {
            Self::File | Self::BenchReplay => {
                let source = media::AnnexBVideoSource::from_env();
                ensure!(
                    source.description().starts_with("Annex B"),
                    "test file is no longer readable"
                );
                Ok(Box::new(source))
            }
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Benchmark { .. } => anyhow::bail!("test clip requires a game mode"),
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Vdd(_) => anyhow::bail!("VDD requires a game mode"),
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Desktop => crate::encoder::paced_native_nvenc_source(profile)
                .context("DXGI/NVENC unavailable in this Windows session"),
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::FfmpegNvenc => crate::encoder::web_ffmpeg_source(profile, None),
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::Managed => anyhow::bail!("missing managed display lease"),
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::Parsec(binding) => {
                let source = crate::encoder::web_ffmpeg_source(profile, Some(binding.capture()?))?;
                binding.verify()?;
                Ok(source)
            }
        }
    }
}

fn source_name(parsec: bool, configured: Option<String>) -> Result<String> {
    if parsec {
        ensure!(
            configured.as_deref().is_none_or(|s| s == "ffmpeg-nvenc"),
            "--parsec requires ffmpeg-nvenc. Unset the conflicting SUNRISE_VIDEO_SOURCE"
        );
        Ok("ffmpeg-nvenc".into())
    } else {
        Ok(configured.unwrap_or_else(|| "native-nvenc".into()))
    }
}

pub struct Frame {
    pub data: Vec<u8>,
    pub timing: media::FrameTiming,
    pub ready: Instant,
}

pub struct Feed {
    pub frames: mpsc::Receiver<Result<Frame>>,
}

impl Feed {
    pub async fn start(stream: Stream) -> Result<Self> {
        let lease = tokio::time::timeout(Duration::from_secs(4), CAPTURE.acquire())
            .await
            .context("previous capture worker still exiting")??;
        let (tx, frames) = mpsc::channel(1);
        thread::Builder::new()
            .name("sunrise-capture".into())
            .spawn(move || {
                let _lease = lease;
                if let Err(err) = produce(stream, &tx) {
                    let _ = tx.blocking_send(Err(err));
                }
            })?;
        Ok(Self { frames })
    }
}

fn produce(stream: Stream, tx: &mpsc::Sender<Result<Frame>>) -> Result<()> {
    if tx.is_closed() {
        return Ok(());
    }
    #[cfg(all(windows, feature = "native-nvenc"))]
    if let Source::Vdd(kind) = stream.source {
        ensure!(stream.quality.game(), "VDD requires a game profile");
        let (fps, _) = stream.quality.settings().context("missing game rate")?;
        let bitrate = stream.stats.bitrate.load(Ordering::Relaxed);
        // Runs on the dedicated capture thread only after a verified media
        // connection, before opening either capture path or granting input.
        let negotiated = if let Quality::Native { mode, .. } = stream.quality {
            ensure!(
                kind == crate::vdd::Kind::Desktop,
                "dedicated desktop required"
            );
            Some(crate::vdd::split::select_mode(mode)?)
        } else {
            None
        };
        // A 165 Hz IddCx producer otherwise pushes 165 pictures into a
        // 120 fps stream. Pace the latest raw texture on the verified output
        // instead of dropping already encoded references or queueing frames.
        let sampled = negotiated.filter(|out| out.mode().needs_sampling(fps));
        let (size, original) = if let Some(size) = stream
            .quality
            .detail_size()
            .or_else(|| sampled.map(|out| out.mode().size))
        {
            let size = negotiated.map_or(size, |out| out.mode().size);
            (size, None)
        } else {
            match crate::vdd::produce(&stream.stats, tx, kind, fps, bitrate)? {
                crate::vdd::CaptureEnd::Closed => return Ok(()),
                crate::vdd::CaptureEnd::EmptyDesktop(output) => (output.mode().size, Some(output)),
            }
        };
        if tx.is_closed() {
            return Ok(());
        }
        ensure!(
            kind == crate::vdd::Kind::Desktop,
            "dedicated desktop required"
        );
        crate::session::ready()?;
        let _schedule = crate::vdd::schedule_media_thread();
        let lease = crate::vdd::split::Reader::pin_desktop()?;
        let out = lease.output.context("missing desktop identity")?;
        if let Some(expected) = negotiated {
            ensure!(out == expected, "desktop changed after negotiation");
        }
        if let Some(original) = original {
            ensure!(original == out && original.is_only_output(), "VDD changed");
            tracing::warn!("no IddCx picture, using WGC on the same dedicated VDD");
        }
        let monitor = crate::controls::vdd_monitor(out, None)?;
        let bps = stream.stats.bitrate.load(Ordering::Relaxed);
        let camera = crate::game::desktop_wgc(monitor, size, fps, bps)?;
        ensure!(out.is_only_output(), "virtual desktop changed");
        if original.is_some() {
            stream.stats.desktop_fallback.store(true, Ordering::Relaxed);
            stream.stats.request_idr.store(true, Ordering::Relaxed);
        } else {
            ensure!(
                stream
                    .stats
                    .display
                    .set(crate::controls::Target::Vdd(out))
                    .is_ok(),
                "VDD changed"
            );
        }
        // Keep the verified identity pinned until WGC and NVENC close.
        return pump(&stream, stream.source, tx, camera);
    }
    #[cfg(all(windows, feature = "capture-windows"))]
    if matches!(stream.source, Source::Managed) {
        let mut lease = stream
            .displays
            .as_ref()
            .context("no display manager")?
            .acquire()?;
        let source = Source::Parsec(lease.binding);
        // capture() drops WGC and the encoder before the lease is released.
        let result = capture(&stream, source, tx);
        lease.allow_reconnect = result.is_ok() && !stream.stats.finish.load(Ordering::Acquire);
        return result;
    }
    capture(&stream, stream.source, tx)
}

fn capture(stream: &Stream, source: Source, tx: &mpsc::Sender<Result<Frame>>) -> Result<()> {
    if tx.is_closed() {
        return Ok(());
    }
    ensure!(!source.disconnected(), "Windows session disconnected");
    let camera = match source.open(stream.quality) {
        Ok(video) => video,
        Err(e) if !source.is_file() && !tx.is_closed() => {
            tracing::warn!("capture startup failed, retrying once: {e:#}");
            thread::sleep(Duration::from_millis(300));
            if tx.is_closed() {
                return Ok(());
            }
            ensure!(!source.disconnected(), "Windows session disconnected");
            source
                .open(stream.quality)
                .context("capture unavailable after retry")?
        }
        Err(e) => return Err(e),
    };
    #[cfg(all(windows, feature = "capture-windows"))]
    {
        use crate::controls::Target;
        // Record the verified WGC binding before making the first frame
        // available. A DISPLAY number alone can be recycled after hotplug.
        let target = match source {
            Source::Parsec(binding) => Target::Parsec(binding),
            _ => Target::Desktop(camera.display_number().unwrap_or_default()),
        };
        ensure!(
            stream.stats.display.set(target).is_ok(),
            "capture target changed"
        );
    }
    pump(stream, source, tx, camera)
}

fn pump(
    stream: &Stream,
    source: Source,
    tx: &mpsc::Sender<Result<Frame>>,
    mut camera: Box<dyn VideoSource>,
) -> Result<()> {
    tracing::info!(source = camera.description(), quality=?stream.quality, "capture opened");
    let interval = if source.is_file() {
        source.replay_interval(stream.quality)?
    } else {
        camera.frame_interval().max(Duration::from_millis(4))
    };
    let mut next = Instant::now();
    let mut bitrate = 0;
    let mut session_check = next + Duration::from_secs(1);
    let mut last = next;
    loop {
        thread::sleep(next.saturating_duration_since(Instant::now()));
        if tx.is_closed() {
            break;
        }
        if Instant::now() >= session_check {
            ensure!(!source.disconnected(), "Windows session disconnected");
            #[cfg(all(windows, feature = "capture-windows"))]
            if matches!(stream.source, Source::Managed) {
                crate::session::ready()?;
            }
            source.verify_display()?;
            session_check = Instant::now() + Duration::from_secs(1);
        }
        if stream.detail()
            && stream.stats.clock_hold.load(Ordering::Relaxed)
            && !stream.stats.request_idr.load(Ordering::Relaxed)
            && last.elapsed() < Duration::from_millis(400)
        {
            next = Instant::now() + Duration::from_millis(2);
            continue;
        }
        // A single producer owns this channel. If the previous frame is
        // still queued, skip this capture tick before consuming any IDR
        // request. Dropping already encoded P frames would break the GOP.
        if stream.stats.game && tx.capacity() == 0 {
            stream.stats.meter.skip();
            if let Some(log) = &stream.stats.trial {
                log.skipped();
            }
            next = (next + interval).max(Instant::now());
            continue;
        }
        // Read the rate after acquiring a burst refresh so the first
        // recovery picture already uses the reduced network budget.
        let refresh = stream.stats.request_idr.swap(false, Ordering::Acquire);
        let requested = stream.stats.bitrate.load(Ordering::Relaxed);
        if requested != bitrate {
            camera.set_bitrate(requested)?;
            bitrate = requested;
        }
        if refresh {
            camera.request_idr()?;
        }
        let begin = Instant::now();
        let Some(frame) = camera.poll_frame()? else {
            next = (next + interval).max(Instant::now());
            continue;
        };
        let ready = Instant::now();
        last = ready;
        let mut timing = camera.timing();
        if source.is_file() {
            timing.backend = "file";
            timing.sampled = Some(begin);
        } else if timing.backend.is_empty() {
            // FFmpeg may prefeed multiple inputs before receiving an access unit.
            // Only the combined call duration is known.
            timing.backend = "ffmpeg";
            timing.capture = Some(ready - begin);
        }
        #[cfg(all(windows, feature = "capture-windows"))]
        if let Source::Parsec(binding) = source {
            ensure!(binding.on_console(), "Parsec console no longer active");
        }
        #[cfg(all(windows, feature = "native-nvenc"))]
        if let Source::Vdd(_) = source {
            // Validate after acquisition and before releasing each picture.
            crate::session::ready()?;
            ensure!(
                matches!(stream.stats.display.get(), Some(crate::controls::Target::Vdd(v))
                if v.is_only_output()),
                "dedicated virtual desktop changed"
            );
        }
        ensure!(!frame.data.is_empty(), "empty H.264 access unit");
        if let Some(log) = &stream.stats.trial {
            log.produced(timing, begin);
        }
        let size = frame.data.len() as u64;
        if tx
            .blocking_send(Ok(Frame {
                data: frame.data,
                timing,
                ready,
            }))
            .is_err()
        {
            break;
        }
        stream.stats.bytes.fetch_add(size, Ordering::Relaxed);
        next = (next + interval).max(Instant::now());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_display_and_frame_rate_are_independent_and_desktop_only() {
        for (p, fps, direct) in [
            ("detail60", 60, false),
            ("detail120", 120, false),
            ("game60", 60, true),
            ("game120", 120, true),
        ] {
            for (size, hz) in [
                ("3840x2160", "60"),
                ("2560x1600", "120"),
                ("2560x1440", "144"),
            ] {
                let make = |desktop| {
                    Quality::negotiate(
                        p.as_bytes(),
                        Some(size.as_bytes()),
                        Some(hz.as_bytes()),
                        desktop,
                    )
                };
                let q = make(true).unwrap();
                assert!(q.game() && q.detail_size().is_none() == direct);
                assert_eq!(q.settings().unwrap().0, fps);
                assert!(make(false).is_none());
            }
        }
        for (p, s, hz) in [
            ("host", "1920x1080", "60"),
            ("detail60", "8192x8192", "120"),
            ("game60", "1920x1080", "121"),
        ] {
            assert!(
                Quality::negotiate(p.as_bytes(), Some(s.as_bytes()), Some(hz.as_bytes()), true)
                    .is_none()
            );
        }
    }
    #[test]
    fn resolution_is_allowlisted_and_only_for_the_desktop_detail_profile() {
        for (token, size, mbps) in [
            ("1280x720", (1280, 720), 18),
            ("1600x900", (1600, 900), 28),
            ("1920x1080", (1920, 1080), 40),
        ] {
            let size_header = Some(token.as_bytes());
            let q = Quality::requested(b"detail60", size_header, true).unwrap();
            assert!(q.game());
            assert_eq!(q.detail_size(), Some(size));
            assert_eq!(q.settings(), Some((60, mbps * 1_000_000)));
            assert!(Quality::requested(b"detail60", size_header, false).is_none());
            assert!(Quality::requested(b"game120", size_header, true).is_none());
        }
        for bad in [
            None,
            Some(b"".as_slice()),
            Some(b"4k"),
            Some(b"1920x1080 "),
            Some(b"16384x16384"),
        ] {
            assert!(Quality::requested(b"detail60", bad, true).is_none());
        }
    }
    #[test]
    fn parsec_never_falls_back_to_other_sources() {
        assert_eq!(source_name(false, None).unwrap(), "native-nvenc");
        assert_eq!(source_name(true, None).unwrap(), "ffmpeg-nvenc");
        assert_eq!(
            source_name(true, Some("ffmpeg-nvenc".into())).unwrap(),
            "ffmpeg-nvenc"
        );
        for source in ["file", "native-nvenc", "auto", ""] {
            assert!(source_name(true, Some(source.into())).is_err());
        }
    }
    #[test]
    fn only_explicit_game_profiles_enable_game_controls() {
        for quality in [
            Quality::Host,
            Quality::Smooth,
            Quality::Sharp,
            Quality::Balanced,
            Quality::Saver,
        ] {
            assert!(!Stream::new(Source::File, quality, None).stats.game);
        }
        for quality in [Quality::Game60, Quality::Game120] {
            assert!(Stream::new(Source::File, quality, None).stats.game);
        }
    }

    #[test]
    fn profiles_are_bounded_and_explicit() {
        for (name, expected) in [
            ("host", None),
            ("saver", Some((24, 6_000_000))),
            ("balanced", Some((30, 12_000_000))),
            ("sharp", Some((30, 25_000_000))),
            ("smooth", Some((60, 32_000_000))),
            ("game60", Some((60, 24_000_000))),
            ("game120", Some((120, 45_000_000))),
        ] {
            assert_eq!(
                Quality::parse(name.as_bytes()).unwrap().settings(),
                expected
            );
        }
        for bad in ["", "saver -i x", "4k", "1000", "game", "game240", "game60 "] {
            assert_eq!(Quality::parse(bad.as_bytes()), None);
        }
    }

    #[tokio::test]
    async fn capture_must_wait_for_previous_worker() {
        let finishing = CAPTURE.acquire().await.unwrap();
        let waiting = Feed::start(Stream::new(Source::File, Quality::Host, None));
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut waiting)
                .await
                .is_err()
        );
        drop(finishing);
        let next = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        drop(next);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), CAPTURE.acquire())
                .await
                .is_ok()
        );
    }
    #[test]
    fn refresh_requires_a_started_game_lease_and_survives_socket_replacement() {
        let mut stats = Stats {
            game: true,
            vdd_refresh: Some(Default::default()),
            ..Default::default()
        };
        assert!(!stats.companion_refresh());
        stats.bytes.store(1, Ordering::Relaxed);
        assert!(stats.companion_refresh());
        assert!(!stats.companion_refresh());
        stats.vdd_refresh = None;
        assert!(!stats.companion_refresh());
        stats.vdd_refresh = Some(Default::default());
        stats.game = false;
        assert!(!stats.companion_refresh());
    }

    #[test]
    fn replay_is_independent_of_the_desktop() {
        assert!(!Source::File.disconnected());
        assert!(!Source::BenchReplay.disconnected());
        for (q, rate) in [(Quality::Game60, 60.), (Quality::Game120, 120.)] {
            assert_eq!(
                Source::File.replay_interval(q).unwrap(),
                Duration::from_secs_f64(1. / 30.)
            );
            assert_eq!(
                Source::BenchReplay.replay_interval(q).unwrap(),
                Duration::from_secs_f64(1. / rate)
            );
        }
        assert!(Source::BenchReplay.replay_interval(Quality::Host).is_err());
    }
    #[test]
    fn no_placeholder_or_partial_file() {
        let f = tempfile::NamedTempFile::new().unwrap();
        for bad in [
            &b"no video"[..],
            &[0, 0, 1, 0x65, 0x88],
            &[0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 1],
        ] {
            std::fs::write(f.path(), bad).unwrap();
            assert!(check_file(f.path()).is_err());
        }
    }
}
