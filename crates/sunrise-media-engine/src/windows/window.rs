//! Test pattern producer for every live source.
use super::gpu::Gpu;
use crate::Presentation;
use ::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use ::windows::{
    Graphics::Capture::GraphicsCaptureItem,
    Win32::{
        Foundation::{DXGI_STATUS_OCCLUDED, HINSTANCE, HWND, RECT},
        Graphics::Dxgi::{Common::*, *},
        System::{
            LibraryLoader::GetModuleHandleW,
            WinRT::{Graphics::Capture::IGraphicsCaptureItemInterop, *},
        },
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{factory, w},
};
use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub struct Apartment;
impl Apartment {
    pub fn enter() -> Result<Self> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

// CreateForWindow runs on the owning thread before the message pump. The
// caller receives an immutable capture item, never an externally supplied HWND.
fn animate(
    pattern: Pattern,
    replay: Option<PathBuf>,
    stop: &AtomicBool,
    activity: &Activity,
    tx: mpsc::SyncSender<Option<GraphicsCaptureItem>>,
) -> Result<()> {
    let Pattern {
        width,
        height,
        present_fps,
        presenter,
        cover,
        create_capture_item,
    } = pattern;
    let _apartment = create_capture_item.then(Apartment::enter).transpose()?;
    let gpu = Gpu::new(false)?;
    let clip = replay
        .as_deref()
        .map(|path| Clip::load(&gpu, path))
        .transpose()?;
    let window = unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let mut style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if cover.is_some() {
            style |= WS_EX_TOPMOST;
        }
        let (x, y) = cover.unwrap_or((24, 24));
        Window(CreateWindowExW(
            style,
            w!("STATIC"),
            w!("Sunrise GPU benchmark"),
            WS_POPUP,
            x,
            y,
            width as i32,
            height as i32,
            None,
            None,
            Some(instance),
            None,
        )?)
    };
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: match presenter {
            Presentation::Flip => DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Presentation::Blt => DXGI_SWAP_EFFECT_DISCARD,
        },
        ..Default::default()
    };
    eprintln!("window: create swap chain");
    let chain = unsafe {
        gpu.factory
            .CreateSwapChainForHwnd(&gpu.device, window.0, &desc, None, None)?
    };
    let target = unsafe { chain.GetBuffer::<ID3D11Texture2D>(0)? };
    let view = gpu.view(&target)?;
    // Only signal readiness once the opaque surface has been presented.
    // Monitor and duplication tests never require a window capture item.
    let draw = |id: u32| {
        if let Some(frames) = &clip {
            frames.draw(&gpu, &target, id);
        } else {
            gpu.draw(&view, width, height, id);
        }
    };
    draw(0);
    unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
        chain.Present(0, DXGI_PRESENT(0)).ok()?;
        if let Some((x, y)) = cover {
            let mut rect = RECT::default();
            GetWindowRect(window.0, &mut rect)?;
            ensure!(
                IsWindowVisible(window.0).as_bool()
                    && (rect.left, rect.top, rect.right, rect.bottom)
                        == (x, y, x + width as i32, y + height as i32),
                "test pattern does not cover the selected display"
            );
        }
    }
    let item = if create_capture_item {
        let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
        Some(unsafe { interop.CreateForWindow(window.0)? })
    } else {
        None
    };
    activity
        .handle
        .store(window.0.0 as isize, Ordering::Release);
    tx.send(item)
        .map_err(|_| anyhow::anyhow!("capture thread exited"))?;
    drop(tx);
    let period = present_fps.map(|rate| Duration::from_secs_f64(1. / f64::from(rate)));
    let mut next = Instant::now();
    let mut id = 1;
    while !stop.load(Ordering::Relaxed) {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            ensure!(IsWindow(Some(window.0)).as_bool(), "test window closed");
        }
        draw(id);
        // The paced control changes only our test window. It neither updates
        // system timer policy nor asks Windows to switch the display mode.
        let status = unsafe {
            if period.is_some() {
                chain.Present(0, DXGI_PRESENT_DO_NOT_WAIT)
            } else {
                chain.Present(1, DXGI_PRESENT(0))
            }
        };
        if status == DXGI_ERROR_WAS_STILL_DRAWING && period.is_some() {
            activity.busy.fetch_add(1, Ordering::Relaxed);
        } else if status == DXGI_STATUS_OCCLUDED {
            activity.occluded.fetch_add(1, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(10));
        } else {
            status.ok()?;
            activity.presents.fetch_add(1, Ordering::Relaxed);
            id += 1;
        }
        if let Some(period) = period {
            next += period;
            let now = Instant::now();
            // Skip missed deadlines instead of producing catch-up bursts.
            if now >= next {
                next = now + period;
            }
            thread::sleep(next - now);
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Activity {
    handle: AtomicIsize,
    presents: AtomicU64,
    busy: AtomicU64,
    occluded: AtomicU64,
    pub notifications: AtomicU64,
}
#[derive(Default, Clone, Copy)]
pub struct Counts {
    pub presents: u64,
    pub busy: u64,
    pub occluded: u64,
    pub notifications: u64,
}

pub struct Pattern {
    pub width: u32,
    pub height: u32,
    pub present_fps: Option<u32>,
    pub presenter: Presentation,
    pub cover: Option<(i32, i32)>,
    pub create_capture_item: bool,
}

pub struct Presenter {
    pub activity: Arc<Activity>,
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<Result<()>>>,
}
impl Presenter {
    pub fn counts(&self) -> Counts {
        Counts {
            busy: self.activity.busy.load(Ordering::Relaxed),
            presents: self.activity.presents.load(Ordering::Relaxed),
            occluded: self.activity.occluded.load(Ordering::Relaxed),
            notifications: self.activity.notifications.load(Ordering::Relaxed),
        }
    }
    pub fn active(&self) -> bool {
        self.task.as_ref().is_some_and(|t| !t.is_finished())
    }
    pub fn start(pattern: Pattern) -> Result<(Self, Option<GraphicsCaptureItem>)> {
        Self::begin(pattern, None)
    }
    fn begin(
        pattern: Pattern,
        replay: Option<PathBuf>,
    ) -> Result<(Self, Option<GraphicsCaptureItem>)> {
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let activity = Arc::new(Activity::default());
        let counts = activity.clone();
        let task = thread::spawn(move || animate(pattern, replay, &stopping, &counts, tx));
        let mut presenter = Self {
            activity,
            stop,
            task: Some(task),
        };
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(item) => Ok((presenter, item)),
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("test window setup timed out"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                presenter.join()?;
                bail!("test window failed to start")
            }
        }
    }
    fn join(&mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            task.join()
                .map_err(|_| anyhow::anyhow!("test window thread panicked"))??;
        }
        Ok(())
    }
}
impl Drop for Presenter {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

// The input or completion event wait can time out, but a stalled graphics
// call (including Close/Present) cannot. Limit this standalone benchmark's
// lifetime without touching any other process or detaching a stuck window.
pub struct Watchdog {
    completed: Arc<AtomicU64>,
    _stop: mpsc::Sender<()>,
}

impl Watchdog {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        let completed = Arc::new(AtomicU64::new(0));
        let count = completed.clone();
        thread::spawn(move || {
            let mut last = 0;
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                rx.recv_timeout(Duration::from_secs(10))
            {
                let current = count.load(Ordering::Relaxed);
                if current == last {
                    eprintln!(
                        "window: no completion for 10s, {current} frames completed including warmup"
                    );
                    std::process::exit(2);
                }
                last = current;
            }
        });
        Self {
            completed,
            _stop: tx,
        }
    }
    pub fn progress(&self, n: usize) {
        self.completed.store(n as u64, Ordering::Relaxed);
    }
    pub fn completed(&self) -> usize {
        self.completed.load(Ordering::Relaxed) as usize
    }
}

// Local Web timing fixture. Upload a one-second reference once, outside
// the measured interval. Subsequent frames stay on the GPU.
const W: u32 = 1920;
const H: u32 = 1080;
const FRAMES: u32 = 60;
struct Clip(Vec<ID3D11Texture2D>);
impl Clip {
    fn load(gpu: &Gpu, path: &Path) -> Result<Self> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.len() == u64::from(W * H * 4 * FRAMES),
            "expected 60 BGRA 1080p frames"
        );
        let mut data = vec![0u8; (W * H * 4) as usize];
        let mut frames = Vec::with_capacity(FRAMES as usize);
        for _ in 0..FRAMES {
            file.read_exact(&mut data)?;
            let surface = gpu.surface(W, H)?;
            unsafe {
                gpu.context.UpdateSubresource(
                    &surface.texture,
                    0,
                    None,
                    data.as_ptr().cast(),
                    W * 4,
                    0,
                );
            }
            frames.push(surface.texture);
        }
        Ok(Self(frames))
    }
    fn draw(&self, gpu: &Gpu, dst: &ID3D11Texture2D, id: u32) {
        unsafe {
            gpu.context
                .CopyResource(dst, &self.0[(id % FRAMES) as usize]);
        }
    }
}

pub struct GpuReplay {
    gpu: Gpu,
    frames: Clip,
    texture: ID3D11Texture2D,
}
impl GpuReplay {
    pub fn open(path: &Path) -> Result<Self> {
        let gpu = Gpu::new(false)?;
        let frames = Clip::load(&gpu, path)?;
        let texture = gpu.surface(W, H)?.texture;
        Ok(Self {
            gpu,
            frames,
            texture,
        })
    }
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
    pub fn draw(&self, id: u32) {
        self.frames.draw(&self.gpu, &self.texture, id);
    }
}

/// Keeps the producer alive until the consumer's capture session closes.
/// Only the newly created popup can supply this capture item.
pub struct ReplayWindow(Presenter);
impl ReplayWindow {
    pub fn open(path: &Path, fps: u32) -> Result<(Self, GraphicsCaptureItem)> {
        ensure!(matches!(fps, 60 | 120), "invalid presenter rate");
        let (owner, item) = Presenter::begin(
            Pattern {
                width: W,
                height: H,
                present_fps: Some(fps),
                presenter: Presentation::Flip,
                cover: None,
                create_capture_item: true,
            },
            Some(path.into()),
        )?;
        Ok((Self(owner), item.context("no replay capture item")?))
    }
    pub fn handle(&self) -> isize {
        self.0.activity.handle.load(Ordering::Acquire)
    }
    /// Successful, busy and occluded presents from this test window only.
    pub fn present_counts(&self) -> [u64; 3] {
        let c = self.0.counts();
        [c.presents, c.busy, c.occluded]
    }
}
