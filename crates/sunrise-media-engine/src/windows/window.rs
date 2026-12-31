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
        Foundation::{HINSTANCE, HWND},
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
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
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
    stop: &AtomicBool,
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
            0,
            0,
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
    let chain = unsafe {
        gpu.factory
            .CreateSwapChainForHwnd(&gpu.device, window.0, &desc, None, None)?
    };
    let target = unsafe { chain.GetBuffer::<ID3D11Texture2D>(0)? };
    let view = gpu.view(&target)?;
    let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
    let item: GraphicsCaptureItem = unsafe {
        let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
        interop.CreateForWindow(window.0)?
    };
    tx.send(item)
        .map_err(|_| anyhow::anyhow!("capture thread exited"))?;
    drop(tx);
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
        unsafe { chain.Present(1, DXGI_PRESENT(0)).ok()? };
        id += 1;
    }
    Ok(())
}

struct Presenter {
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<Result<()>>>,
}
impl Presenter {
    fn start(w: u32, h: u32) -> Result<(Self, GraphicsCaptureItem)> {
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let task = thread::spawn(move || animate(w, h, &stopping, tx));
        let mut presenter = Self {
            stop,
            task: Some(task),
        };
        match rx.recv() {
            Ok(item) => Ok((presenter, item)),
            Err(_) => {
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

struct Latest {
    frame: Mutex<Option<::windows::core::Result<Direct3D11CaptureFrame>>>,
    available: Event,
    replaced: AtomicU64,
}

pub struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    token: i64,
    latest: Arc<Latest>,
    width: i32,
    height: i32,
    pub requested_short_interval: bool,
    _presenter: Presenter,
}
impl Capture {
    pub fn start(gpu: &Gpu, w: u32, h: u32) -> Result<Self> {
        ensure!(GraphicsCaptureSession::IsSupported()?, "WGC unsupported");
        let (presenter, item) = Presenter::start(w, h)?;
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
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            3,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        let requested_short_interval = session
            .SetMinUpdateInterval(TimeSpan { Duration: 10_000 })
            .is_ok();
        let latest = Arc::new(Latest {
            frame: Mutex::new(None),
            available: Event::new()?,
            replaced: AtomicU64::new(0),
        });
        let queue = latest.clone();
        let token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |sender, _| {
            let frame = sender.ok()?.TryGetNextFrame();
            if matches!(&frame, Err(e) if e.code().is_ok()) {
                return Ok(());
            }
            // No GPU submission, waiting or encoding under this lock.
            let old = queue.frame.lock().unwrap().replace(frame);
            if let Some(Ok(old)) = old {
                queue.replaced.fetch_add(1, Ordering::Relaxed);
                let _ = old.Close();
            }
            queue.available.signal()
        }))?;
        let cap = Self {
            session,
            pool,
            token,
            latest,
            width: size.Width,
            height: size.Height,
            requested_short_interval,
            _presenter: presenter,
        };
        cap.session.StartCapture()?;
        Ok(cap)
    }

    pub fn event(&self) -> &Event {
        &self.latest.available
    }
    pub fn replaced(&self) -> u64 {
        self.latest.replaced.load(Ordering::Relaxed)
    }

    pub fn acquire(
        &self,
        gpu: &Gpu,
        dst: &Surface,
        clock: &Clock,
        after: u64,
    ) -> Result<Option<Frame>> {
        let Some(frame) = self.latest.frame.lock().unwrap().take() else {
            return Ok(None);
        };
        let frame = frame.context("WGC frame")?;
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
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        self.latest.frame.lock().unwrap().take();
        let _ = self.pool.Close();
    }
}
