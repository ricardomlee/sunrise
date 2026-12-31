//! A single owner per capture session. Never block the RTC worker on DXGI or NVENC.
use crate::media::{self, VideoSource};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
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
}
impl Quality {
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
        matches!(self, Self::Game60 | Self::Game120)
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
    #[cfg(all(windows, feature = "capture-windows"))]
    pub display: std::sync::OnceLock<crate::controls::Target>,
    pub finish: AtomicBool,
    pub display_error: AtomicBool,
}

impl Stats {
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
    pub fn new(source: Source, quality: Quality, trial: Option<crate::trial::Connection>) -> Self {
        Self {
            source,
            quality,
            stats: Arc::new(Stats {
                trial,
                game: quality.game(),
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
mod session {
    use windows::{Win32::System::RemoteDesktop::*, core::PWSTR};

    // Query our own session only. These two WTS fields are binary values.
    fn get(field: WTS_INFO_CLASS) -> Option<u32> {
        let mut ptr = PWSTR::null();
        let mut len = 0;
        // SAFETY: WTS allocates the output. Only read the type associated
        // with the requested field after checking its size, then free once.
        unsafe {
            WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, field, &mut ptr, &mut len)
                .ok()?;
            if ptr.is_null() {
                return None;
            }
            let result = if field == WTSConnectState
                && len as usize >= size_of::<WTS_CONNECTSTATE_CLASS>()
            {
                Some(ptr.0.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned().0 as u32)
            } else if field == WTSClientProtocolType && len as usize >= size_of::<u16>() {
                Some(u32::from(ptr.0.read_unaligned()))
            } else {
                None
            };
            WTSFreeMemory(ptr.0.cast());
            result
        }
    }

    pub fn disconnected() -> bool {
        get(WTSConnectState) == Some(WTSDisconnected.0 as u32)
    }

    pub fn rdp() -> bool {
        get(WTSClientProtocolType) == Some(WTS_PROTOCOL_TYPE_RDP)
    }

    pub fn local_active() -> bool {
        get(WTSConnectState) == Some(WTSActive.0 as u32)
            && get(WTSClientProtocolType) == Some(WTS_PROTOCOL_TYPE_CONSOLE)
    }
}

#[cfg(all(windows, feature = "capture-windows"))]
pub use session::local_active;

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
            if matches!(self, Self::Benchmark { window: false }) {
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
            Self::Managed => crate::parsec::managed::ready()?,
            _ => {}
        }
        Ok(())
    }

    pub fn configured(mode: super::Mode) -> Result<Self> {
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
    pub request_idr: Arc<AtomicBool>,
}

impl Feed {
    pub async fn start(stream: Stream) -> Result<Self> {
        let lease = tokio::time::timeout(Duration::from_secs(4), CAPTURE.acquire())
            .await
            .context("previous capture worker still exiting")??;
        let (tx, frames) = mpsc::channel(1);
        let request_idr = Arc::new(AtomicBool::new(false));
        let flag = request_idr.clone();
        thread::Builder::new()
            .name("sunrise-capture".into())
            .spawn(move || {
                let _lease = lease;
                if let Err(err) = produce(stream, &tx, &flag) {
                    let _ = tx.blocking_send(Err(err));
                }
            })?;
        Ok(Self {
            frames,
            request_idr,
        })
    }
}

fn produce(stream: Stream, tx: &mpsc::Sender<Result<Frame>>, idr: &AtomicBool) -> Result<()> {
    if tx.is_closed() {
        return Ok(());
    }
    #[cfg(all(windows, feature = "capture-windows"))]
    if matches!(stream.source, Source::Managed) {
        let mut lease = stream
            .displays
            .as_ref()
            .context("no display manager")?
            .acquire()
            .inspect_err(|_| stream.stats.display_error.store(true, Ordering::Release))?;
        let source = Source::Parsec(lease.binding);
        // capture() drops WGC and the encoder before the lease is released.
        let result = capture(&stream, source, tx, idr);
        if result.is_err()
            && (stream.source.verify_display().is_err() || source.verify_display().is_err())
        {
            stream.stats.display_error.store(true, Ordering::Release);
        }
        lease.allow_reconnect = result.is_ok() && !stream.stats.finish.load(Ordering::Acquire);
        return result;
    }
    capture(&stream, stream.source, tx, idr)
}

fn capture(
    stream: &Stream,
    source: Source,
    tx: &mpsc::Sender<Result<Frame>>,
    idr: &AtomicBool,
) -> Result<()> {
    if tx.is_closed() {
        return Ok(());
    }
    ensure!(!source.disconnected(), "Windows session disconnected");
    let mut camera = match source.open(stream.quality) {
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
    tracing::info!(source = camera.description(), quality=?stream.quality, "capture opened");
    let interval = if source.is_file() {
        source.replay_interval(stream.quality)?
    } else {
        camera.frame_interval().max(Duration::from_millis(4))
    };
    let mut next = Instant::now();
    let mut session_check = next + Duration::from_secs(1);
    loop {
        thread::sleep(next.saturating_duration_since(Instant::now()));
        if tx.is_closed() {
            break;
        }
        if Instant::now() >= session_check {
            ensure!(!source.disconnected(), "Windows session disconnected");
            #[cfg(all(windows, feature = "capture-windows"))]
            if matches!(stream.source, Source::Managed) {
                crate::parsec::managed::ready()?;
            }
            source.verify_display()?;
            session_check = Instant::now() + Duration::from_secs(1);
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
        if idr.swap(false, Ordering::Relaxed) {
            camera.request_idr()?;
        }
        let begin = Instant::now();
        let frame = camera.next_frame()?;
        let ready = Instant::now();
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
