//! Explicit BGRA -> NV12 on NVENC's D3D11 device. The shared input stays
//! locked until the corresponding output has retired, just as for BGRA.
use crate::{Options, windows::gpu::Gpu};
use ::windows::{
    Win32::Graphics::{Direct3D11::*, Dxgi::Common::*},
    core::Interface,
};
use anyhow::{Context, Result, ensure};
use std::mem::ManuallyDrop;

const RGB: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
const YUV: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709;

pub(super) struct Converter {
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    caps: ID3D11VideoProcessorEnumerator,
    device: ID3D11Device,
    output_desc: D3D11_TEXTURE2D_DESC,
}

// One destination for every encoder lane, never shared by pending jobs.
pub(super) struct Views {
    source: ID3D11VideoProcessorInputView,
    destination: ID3D11VideoProcessorOutputView,
    texture: ID3D11Texture2D,
}

impl Converter {
    pub fn new(gpu: &Gpu, opt: &Options) -> Result<Self> {
        let video: ID3D11VideoDevice = gpu.device.cast()?;
        let context: ID3D11VideoContext1 = gpu.context.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: opt.fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: opt.width,
            InputHeight: opt.height,
            OutputFrameRate: rate,
            OutputWidth: opt.width,
            OutputHeight: opt.height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let caps = unsafe { video.CreateVideoProcessorEnumerator(&desc)? };
        let processor = unsafe {
            let supported = caps
                .cast::<ID3D11VideoProcessorEnumerator1>()?
                .CheckVideoProcessorFormatConversion(
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    RGB,
                    DXGI_FORMAT_NV12,
                    YUV,
                )?;
            ensure!(
                supported.as_bool(),
                "GPU does not support BGRA to BT.709 NV12"
            );
            let p = video.CreateVideoProcessor(&caps, 0)?;
            context.VideoProcessorSetStreamFrameFormat(&p, 0, desc.InputFrameFormat);
            context.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false);
            context.VideoProcessorSetStreamColorSpace1(&p, 0, RGB);
            context.VideoProcessorSetOutputColorSpace1(&p, YUV);
            p
        };
        Ok(Self {
            video,
            context,
            processor,
            caps,
            device: gpu.device.clone(),
            output_desc: D3D11_TEXTURE2D_DESC {
                Width: opt.width,
                Height: opt.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            },
        })
    }

    // Called once per lane on the first keyed acquisition in warmup.
    pub fn bind(&self, bgra: &ID3D11Texture2D) -> Result<Views> {
        let mut source = None;
        let mut destination = None;
        let mut texture = None;
        let src_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let dst_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        unsafe {
            self.video
                .CreateVideoProcessorInputView(bgra, &self.caps, &src_desc, Some(&mut source))
                .context("bind shared BGRA input")?;
            self.device
                .CreateTexture2D(&self.output_desc, None, Some(&mut texture))
                .context("allocate NV12 destination")?;
        }
        let texture = texture.context("no NV12 texture")?;
        unsafe {
            self.video
                .CreateVideoProcessorOutputView(
                    &texture,
                    &self.caps,
                    &dst_desc,
                    Some(&mut destination),
                )
                .context("bind NV12 destination")?;
        }
        Ok(Views {
            source: source.context("missing BGRA view")?,
            destination: destination.context("missing NV12 view")?,
            texture,
        })
    }

    pub fn enqueue<'a>(&self, views: &'a Views, id: u32) -> Result<&'a ID3D11Texture2D> {
        // The generated bindings use ManuallyDrop for COM fields in this
        // descriptor. Balance the temporary AddRef even on a failed blit.
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            InputFrameOrField: id,
            pInputSurface: ManuallyDrop::new(Some(views.source.clone())),
            ..Default::default()
        };
        let result = unsafe {
            self.context.VideoProcessorBlt(
                &self.processor,
                &views.destination,
                id,
                std::slice::from_ref(&stream),
            )
        };
        drop(ManuallyDrop::into_inner(stream.pInputSurface));
        result.context("enqueue NV12 conversion")?;
        Ok(&views.texture)
    }
}
