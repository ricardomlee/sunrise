//! A single owner per capture session. Never block the RTC worker on DXGI or NVENC.
use crate::media::{self, VideoSource};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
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
    #[cfg(all(windows, feature = "native-nvenc"))]
    Desktop,
    #[cfg(all(windows, feature = "capture-windows"))]
    FfmpegNvenc,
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
}
impl Quality {
    pub fn parse(value: &[u8]) -> Option<Self> {
        Some(match value {
            b"host" => Self::Host,
            b"saver" => Self::Saver,
            b"balanced" => Self::Balanced,
            b"sharp" => Self::Sharp,
            b"smooth" => Self::Smooth,
            _ => return None,
        })
    }

    #[cfg(any(test, all(windows, feature = "capture-windows")))]
    fn settings(self) -> Option<(u32, u32)> {
        Some(match self {
            Self::Host => return None,
            Self::Saver => (24, 6_000_000),
            Self::Balanced => (30, 12_000_000),
            Self::Sharp => (30, 25_000_000),
            Self::Smooth => (60, 32_000_000),
        })
    }
}

#[derive(Default)]
pub struct Stats {
    pub bytes: AtomicU64,
    pub display: AtomicUsize,
}

#[derive(Clone)]
pub struct Stream {
    pub source: Source,
    quality: Quality,
    pub stats: Arc<Stats>,
}
impl Stream {
    pub fn new(source: Source, quality: Quality) -> Self {
        Self {
            source,
            quality,
            stats: Arc::default(),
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

// Only query the state of this process's own Windows session. A failed
// query tells us nothing about capture availability, so still try capture.
#[cfg(all(windows, feature = "capture-windows"))]
fn current_session_disconnected() -> bool {
    use windows::{
        Win32::System::RemoteDesktop::{
            WTS_CONNECTSTATE_CLASS, WTS_CURRENT_SESSION, WTSConnectState, WTSDisconnected,
            WTSFreeMemory, WTSQuerySessionInformationW,
        },
        core::PWSTR,
    };
    let mut ptr = PWSTR::null();
    let mut len = 0;
    // SAFETY: the API allocates a result buffer on success. For WTSConnectState
    // the buffer holds a WTS_CONNECTSTATE_CLASS, not a string. Check its length,
    // copy the value and release the returned buffer exactly once.
    unsafe {
        if WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSConnectState,
            &mut ptr,
            &mut len,
        )
        .is_err()
            || ptr.is_null()
        {
            return false;
        }
        let disconnected = len as usize >= std::mem::size_of::<WTS_CONNECTSTATE_CLASS>()
            && ptr.0.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned() == WTSDisconnected;
        WTSFreeMemory(ptr.0.cast());
        disconnected
    }
}

impl Source {
    pub fn disconnected(self) -> bool {
        #[cfg(all(windows, feature = "capture-windows"))]
        if !matches!(self, Self::File) {
            return current_session_disconnected();
        }
        false
    }

    pub fn configured() -> Result<Self> {
        let name = env::var("SUNRISE_VIDEO_SOURCE").unwrap_or_else(|_| "native-nvenc".into());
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
                Ok(Self::FfmpegNvenc)
            }
            _ => anyhow::bail!(
                "unsupported video source {name}. Build on Windows with native-nvenc or set SUNRISE_VIDEO_SOURCE=file"
            ),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::File => "replay",
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Desktop => "desktop",
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::FfmpegNvenc => "desktop",
        }
    }

    fn open(self, _quality: Quality) -> Result<Box<dyn VideoSource>> {
        #[cfg(all(windows, feature = "capture-windows"))]
        let profile = _quality
            .settings()
            .map(|(fps, bitrate)| crate::encoder::WebQuality { fps, bitrate });
        match self {
            Self::File => {
                let source = media::AnnexBVideoSource::from_env();
                ensure!(
                    source.description().starts_with("Annex B"),
                    "test file is no longer readable"
                );
                Ok(Box::new(source))
            }
            #[cfg(all(windows, feature = "native-nvenc"))]
            Self::Desktop => crate::encoder::paced_native_nvenc_source(profile)
                .context("DXGI/NVENC unavailable in this Windows session"),
            #[cfg(all(windows, feature = "capture-windows"))]
            Self::FfmpegNvenc => crate::encoder::web_ffmpeg_source(profile),
        }
    }
}

pub struct Feed {
    pub frames: mpsc::Receiver<Result<Vec<u8>>>,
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

fn produce(stream: Stream, tx: &mpsc::Sender<Result<Vec<u8>>>, idr: &AtomicBool) -> Result<()> {
    let source = stream.source;
    if tx.is_closed() {
        return Ok(());
    }
    ensure!(!source.disconnected(), "Windows session disconnected");
    let mut camera = match source.open(stream.quality) {
        Ok(video) => video,
        Err(e) if !matches!(source, Source::File) && !tx.is_closed() => {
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
    stream.stats.display.store(
        camera.display_number().unwrap_or_default(),
        Ordering::Release,
    );
    tracing::info!(source = camera.description(), quality=?stream.quality, "capture opened");
    let interval = if matches!(source, Source::File) {
        Duration::from_secs_f64(1.0 / 30.0)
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
            session_check = Instant::now() + Duration::from_secs(1);
        }
        if idr.swap(false, Ordering::Relaxed) {
            camera.request_idr()?;
        }
        let frame = camera.next_frame()?;
        ensure!(!frame.data.is_empty(), "empty H.264 access unit");
        let size = frame.data.len() as u64;
        if tx.blocking_send(Ok(frame.data)).is_err() {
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
    fn profiles_are_bounded_and_explicit() {
        for (name, expected) in [
            ("host", None),
            ("saver", Some((24, 6_000_000))),
            ("balanced", Some((30, 12_000_000))),
            ("sharp", Some((30, 25_000_000))),
            ("smooth", Some((60, 32_000_000))),
        ] {
            assert_eq!(
                Quality::parse(name.as_bytes()).unwrap().settings(),
                expected
            );
        }
        for bad in ["", "saver -i x", "4k", "1000"] {
            assert_eq!(Quality::parse(bad.as_bytes()), None);
        }
    }

    #[tokio::test]
    async fn capture_must_wait_for_previous_worker() {
        let finishing = CAPTURE.acquire().await.unwrap();
        let waiting = Feed::start(Stream::new(Source::File, Quality::Host));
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
