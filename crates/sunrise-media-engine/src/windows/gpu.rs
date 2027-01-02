use ::windows::Win32::Foundation::LUID;
#[cfg(feature = "bench")]
use ::windows::Win32::Foundation::RECT;
use ::windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};
use anyhow::{Context, Result, bail, ensure};

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext1,
    #[cfg(feature = "bench")]
    pub factory: IDXGIFactory2,
    #[cfg(feature = "bench")]
    pub name: String,
}
pub struct Surface {
    pub texture: ID3D11Texture2D,
    #[cfg(feature = "bench")]
    pub view: ID3D11RenderTargetView,
    width: u32,
    height: u32,
}

impl Gpu {
    #[cfg(feature = "bench")]
    pub fn new(shared: bool) -> Result<Self> {
        Self::for_adapter(shared, None)
    }

    pub fn for_adapter(shared: bool, selected: Option<LUID>) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
            for index in 0.. {
                let adapter = match factory.EnumAdapters1(index) {
                    Ok(adapter) => adapter,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = adapter.GetDesc1()?;
                if desc.VendorId != 0x10de || selected.is_some_and(|id| id != desc.AdapterLuid) {
                    continue;
                }
                #[cfg(feature = "bench")]
                let name = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .to_owned();
                let mut device = None;
                let mut context = None;
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
                let device = device.context("no D3D device")?;
                let context: ID3D11DeviceContext1 = context.context("no D3D context")?.cast()?;
                if shared {
                    let _ = context
                        .cast::<ID3D11Multithread>()?
                        .SetMultithreadProtected(true);
                }
                return Ok(Self {
                    device,
                    context,
                    #[cfg(feature = "bench")]
                    factory,
                    #[cfg(feature = "bench")]
                    name,
                });
            }
        }
        bail!("no NVIDIA DXGI adapter found")
    }

    #[cfg(feature = "bench")]
    pub fn view(&self, texture: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
        let mut view = None;
        unsafe {
            self.device
                .CreateRenderTargetView(texture, None, Some(&mut view))?
        };
        view.context("missing render target")
    }

    pub fn surface(&self, width: u32, height: u32) -> Result<Surface> {
        self.surface_with_flags(width, height, 0)
    }

    pub fn surface_with_flags(&self, width: u32, height: u32, misc: u32) -> Result<Surface> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            MiscFlags: misc,
            ..Default::default()
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?
        };
        let texture = texture.context("missing GPU texture")?;
        Ok(Surface {
            width,
            height,
            #[cfg(feature = "bench")]
            view: self.view(&texture)?,
            texture,
        })
    }

    // Both screen sources enqueue the same GPU copy before NVENC maps
    // its own surface. Reject a changed source instead of issuing a void
    // CopyResource call with incompatible dimensions.
    pub fn copy_surface(&self, dst: &Surface, input: &ID3D11Texture2D) -> Result<()> {
        let mut desc = Default::default();
        unsafe { input.GetDesc(&mut desc) };
        ensure!(
            desc.Width == dst.width
                && desc.Height == dst.height
                && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
                && desc.SampleDesc.Count == 1
                && desc.ArraySize == 1
                && desc.MipLevels == 1,
            "incompatible capture texture"
        );
        unsafe { self.context.CopyResource(&dst.texture, input) };
        Ok(())
    }

    // One deterministic workload for both the off-screen and window runs.
    // The CPU submits rectangles only. No pixel buffer is mapped or uploaded.
    #[cfg(feature = "bench")]
    pub fn draw(&self, view: &ID3D11RenderTargetView, w: u32, h: u32, id: u32) {
        let (w, h) = (w as i32, h as i32);
        unsafe {
            self.context
                .ClearRenderTargetView(view, &[0.025, 0.045, 0.09, 1.]);
        }
        for band in 0..8 {
            let mut rects = [RECT::default(); 16];
            for (i, r) in rects.iter_mut().enumerate() {
                let left = (id as i32 * (3 + band) + i as i32 * w / 16 + band * 53) % w;
                let top = band * h / 8 + (i as i32 % 3) * h / 128;
                *r = RECT {
                    left,
                    top,
                    right: (left + w / 24).min(w),
                    bottom: (top + h / 11).min(h),
                };
            }
            let color = [
                0.12 + band as f32 * 0.11,
                0.7,
                0.95 - band as f32 * 0.09,
                1.,
            ];
            unsafe { self.context.ClearView(view, &color, Some(&rects)) };
        }
    }
}
