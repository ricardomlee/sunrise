//! Self-owned window only. There is deliberately no monitor picker, HWND
//! argument, desktop capture fallback, cursor capture, or file output.
use super::{
    clock::{Clock, Event},
    gpu::{Gpu, Surface},
};
use crate::metrics::Frame;
use ::windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{DXGI_STATUS_OCCLUDED, HINSTANCE, HWND},
        Graphics::{
            Direct3D11::ID3D11Texture2D,
            Dxgi::{Common::*, *},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop, *},
        },
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{IInspectable, Interface, factory, w},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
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
    width: u32,
    height: u32,
    present_fps: Option<u32>,
    stop: &AtomicBool,
    activity: &Activity,
    tx: mpsc::SyncSender<GraphicsCaptureItem>,
) -> Result<()> {
    let _apartment = Apartment::enter()?;
    let gpu = Gpu::new(false)?;
    let window = unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        Window(CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Sunrise GPU benchmark"),
            WS_POPUP,
            24,
            24,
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
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ..Default::default()
    };
    eprintln!("window: create swap chain");
    let chain = unsafe {
        gpu.factory
            .CreateSwapChainForHwnd(&gpu.device, window.0, &desc, None, None)?
    };
    let target = unsafe { chain.GetBuffer::<ID3D11Texture2D>(0)? };
    let view = gpu.view(&target)?;
    let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
    eprintln!("window: create capture item");
    let item: GraphicsCaptureItem = unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
        interop.CreateForWindow(window.0)?
    };
    tx.send(item)
        .map_err(|_| anyhow::anyhow!("capture thread exited"))?;
    drop(tx);
    let period = present_fps.map(|rate| Duration::from_secs_f64(1. / f64::from(rate)));
    let mut next = Instant::now();
    let mut id = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            ensure!(IsWindow(Some(window.0)).as_bool(), "test window closed");
        }
        gpu.draw(&view, width, height, id);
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
struct Activity {
    presents: AtomicU64,
    busy: AtomicU64,
    occluded: AtomicU64,
    notifications: AtomicU64,
}
#[derive(Default, Clone, Copy)]
pub struct Counts {
    pub presents: u64,
    pub busy: u64,
    pub occluded: u64,
    pub notifications: u64,
}

struct Presenter {
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<Result<()>>>,
}
impl Presenter {
    fn start(
        w: u32,
        h: u32,
        present_fps: Option<u32>,
        activity: Arc<Activity>,
    ) -> Result<(Self, GraphicsCaptureItem)> {
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let task = thread::spawn(move || animate(w, h, present_fps, &stopping, &activity, tx));
        let mut presenter = Self {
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

const POOL_SIZE: i32 = 2;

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
}

pub struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    token: i64,
    available: Arc<Event>,
    activity: Arc<Activity>,
    replaced: std::cell::Cell<u64>,
    width: i32,
    height: i32,
    pub requested_short_interval: bool,
    _presenter: Presenter,
}
impl Capture {
    pub fn start(gpu: &Gpu, w: u32, h: u32, present_fps: Option<u32>) -> Result<Self> {
        ensure!(GraphicsCaptureSession::IsSupported()?, "WGC unsupported");
        eprintln!("window: start presenter");
        let activity = Arc::new(Activity::default());
        let (presenter, item) = Presenter::start(w, h, present_fps, activity.clone())?;
        let size = item.Size()?;
        ensure!(
            size.Width == w as i32 && size.Height == h as i32,
            "test window is {}x{}, requested {w}x{h}",
            size.Width,
            size.Height
        );
        let device: IDirect3DDevice = unsafe {
            CreateDirect3D11DeviceFromDXGIDevice(&gpu.device.cast::<IDXGIDevice>()?)?.cast()?
        };
        eprintln!("window: create frame pool");
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL_SIZE,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        let requested_short_interval = session
            .SetMinUpdateInterval(TimeSpan { Duration: 10_000 })
            .is_ok();
        // Never check out a frame in the callback. A callback cannot block
        // on the encoder or leave an outstanding surface during shutdown.
        let available = Arc::new(Event::new()?);
        let signal = available.clone();
        let events = activity.clone();
        let token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |_, _| {
            events.notifications.fetch_add(1, Ordering::Relaxed);
            signal.signal()
        }))?;
        let cap = Self {
            session,
            pool,
            token,
            available,
            activity,
            replaced: std::cell::Cell::new(0),
            width: size.Width,
            height: size.Height,
            requested_short_interval,
            _presenter: presenter,
        };
        eprintln!("window: start capture");
        cap.session.StartCapture()?;
        Ok(cap)
    }

    pub fn event(&self) -> &Event {
        &self.available
    }
    pub fn counts(&self) -> Counts {
        Counts {
            busy: self.activity.busy.load(Ordering::Relaxed),
            presents: self.activity.presents.load(Ordering::Relaxed),
            occluded: self.activity.occluded.load(Ordering::Relaxed),
            notifications: self.activity.notifications.load(Ordering::Relaxed),
        }
    }
    pub fn replaced(&self) -> u64 {
        self.replaced.get()
    }

    // Drop queued pictures at the phase boundary. Only compare WGC
    // timestamps with one another, never against our local start time.
    pub fn clear_pending(&self, mut after: u64) -> Result<u64> {
        for _ in 0..POOL_SIZE {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    after = after.max(u64::try_from(frame.SystemRelativeTime()?.Duration)?);
                    frame.Close()?;
                }
                Err(e) if e.code().is_ok() => break,
                Err(e) => return Err(e).context("clear WGC frame pool"),
            }
        }
        Ok(after)
    }
    pub fn acquire(
        &self,
        gpu: &Gpu,
        dst: &Surface,
        clock: &Clock,
        after: u64,
    ) -> Result<Option<Frame>> {
        // Auto-reset notifications can coalesce. Drain at most one pool,
        // keeping only the newest available surface and never waiting for it.
        let mut newest = None;
        for _ in 0..POOL_SIZE {
            let next = match self.pool.TryGetNextFrame() {
                Ok(frame) => frame,
                // WinRT returns a null interface with S_OK if the pool is empty.
                Err(e) if e.code().is_ok() => break,
                Err(e) => return Err(e).context("acquire WGC frame"),
            };
            if let Some(older) = newest.replace(next) {
                older.Close()?;
                self.replaced.set(self.replaced.get() + 1);
            }
        }
        let Some(frame) = newest else { return Ok(None) };
        let acquired = clock.now();
        let source = u64::try_from(frame.SystemRelativeTime()?.Duration)?;
        if source <= after {
            frame.Close()?;
            return Ok(None);
        }
        let size = frame.ContentSize()?;
        ensure!(
            size.Width == self.width && size.Height == self.height,
            "capture size changed"
        );
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = Default::default();
        unsafe { texture.GetDesc(&mut desc) };
        ensure!(
            desc.Width == self.width as u32
                && desc.Height == self.height as u32
                && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
            "incompatible capture texture"
        );
        // Copy before returning the surface to WGC. NVENC only ever sees
        // our pre-registered, independently owned texture.
        unsafe { gpu.context.CopyResource(&dst.texture, &texture) };
        drop(texture);
        drop(access);
        frame.Close()?;
        Ok(Some(Frame {
            source,
            acquired,
            ready: clock.now(),
            ..Default::default()
        }))
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        eprintln!("window: close pool");
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.pool.Close();
        eprintln!("window: close session");
        let _ = self.session.Close();
        eprintln!("window: stop presenter");
    }
}
