//! Persistent D3D11 textures shared by DXGI and WGC capture.
//! NVENC sees the same resource across frame releases and idle refreshes.
use anyhow::{Context, Result, anyhow, bail};
use windows::{
    Win32::Graphics::{
        Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile, ID3DBlob, ID3DInclude},
        Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_COMPARISON_NEVER,
            D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_SAMPLER_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11ClassInstance,
            ID3D11ClassLinkage, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
            ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11Texture2D,
            ID3D11VertexShader,
        },
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_SAMPLE_DESC,
        },
    },
    core::PCSTR,
};
use windows_capture::{
    dxgi_duplication_api::{
        DxgiDuplicationApi, DxgiDuplicationFormat, DxgiDuplicationFrame,
        Error as DxgiDuplicationError,
    },
    monitor::Monitor,
};
// WGC recycles the borrowed surface after its callback. Keep one private
// texture on the same D3D11 device. No Map, readback or CPU color conversion.
pub struct GameTexture {
    stage: TextureStage,
    size: (u32, u32),
}

impl GameTexture {
    pub fn output(&self, requested: Option<(u32, u32)>) -> Result<&ID3D11Texture2D> {
        anyhow::ensure!(
            requested.is_none_or(|size| size == self.size),
            "display size changed during capture"
        );
        Ok(self.stage.texture())
    }
    pub fn update(
        slot: &mut Option<Self>,
        frame: &windows_capture::frame::Frame<'_>,
    ) -> Result<()> {
        let size = (frame.width(), frame.height());
        if frame.color_format() != windows_capture::settings::ColorFormat::Bgra8
            || size.0 == 0
            || size.1 == 0
        {
            bail!("invalid WGC game surface");
        }
        let format = DxgiDuplicationFormat::Bgra8;
        let texture = match slot {
            Some(t) if t.size != size => bail!("WGC display size changed"),
            Some(t) => t,
            None => slot.insert(Self {
                stage: TextureStage::Copy(D3D11CopyFrameBuffer::new(
                    frame.device(),
                    frame.device_context(),
                    size.0,
                    size.1,
                    format,
                )?),
                size,
            }),
        };
        let TextureStage::Copy(buffer) = &texture.stage else {
            unreachable!("WGC always requests BGRA8")
        };
        buffer.copy_from(frame.as_raw_texture(), format)
    }
}

/// Web game mode owns the output texture across DXGI ReleaseFrame and
/// idle ticks. NVENC maps that same texture after each GPU update.
pub struct GameDesktop {
    source: DxgiDuplicationApi,
    stage: TextureStage,
    size: (u32, u32),
}

impl GameDesktop {
    pub fn open(monitor: Monitor) -> Result<Option<Self>> {
        let mut source = DxgiDuplicationApi::new(monitor)?;
        let (stage, size) = {
            let frame = match source.acquire_next_frame(750) {
                Ok(frame) => frame,
                // WGC on the same display can supply an idle initial frame
                // without a CPU snapshot. It can also normalize RGBA to BGRA.
                Err(DxgiDuplicationError::Timeout) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            if frame.format() != DxgiDuplicationFormat::Bgra8
                && !needs_bgra_gpu_conversion(frame.format())
            {
                return Ok(None);
            }
            let stage = TextureStage::new(
                frame.device(),
                frame.device_context(),
                frame.width(),
                frame.height(),
                frame.format(),
            )?;
            stage.update_from_frame(&frame)?;
            (stage, (frame.width(), frame.height()))
        };
        Ok(Some(Self {
            source,
            stage,
            size,
        }))
    }

    pub fn bgra(&self) -> &ID3D11Texture2D {
        self.stage.texture()
    }

    pub fn refresh(&mut self) -> Result<Option<u64>> {
        match self.source.acquire_next_frame(0) {
            Ok(frame) => {
                if (frame.width(), frame.height()) != self.size {
                    bail!("DXGI game display size changed");
                }
                self.stage.update_from_frame(&frame)?;
                // Pointer-only acquisitions do not mark a new desktop image.
                let ticks = frame.frame_info().LastPresentTime;
                Ok((ticks > 0).then_some(ticks as u64))
            }
            Err(DxgiDuplicationError::Timeout) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

pub enum TextureStage {
    Copy(D3D11CopyFrameBuffer),
    Convert(Bgra8GpuConverter),
}

impl TextureStage {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        source_format: DxgiDuplicationFormat,
    ) -> Result<Self> {
        if needs_bgra_gpu_conversion(source_format) {
            Ok(Self::Convert(Bgra8GpuConverter::new(
                device, context, width, height, false,
            )?))
        } else {
            Ok(Self::Copy(D3D11CopyFrameBuffer::new(
                device,
                context,
                width,
                height,
                source_format,
            )?))
        }
    }

    pub fn update_from_frame(&self, frame: &DxgiDuplicationFrame<'_>) -> Result<()> {
        match self {
            Self::Copy(buffer) => buffer.copy_from(frame.texture(), frame.format()),
            Self::Convert(converter) => converter.convert(frame.texture()).map(|_| ()),
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        match self {
            Self::Copy(buffer) => &buffer.device,
            Self::Convert(converter) => &converter.device,
        }
    }

    pub fn texture(&self) -> &ID3D11Texture2D {
        match self {
            Self::Copy(buffer) => &buffer.texture,
            Self::Convert(converter) => &converter.output_texture,
        }
    }

    pub fn copy_format(&self) -> Option<DxgiDuplicationFormat> {
        match self {
            Self::Copy(b) => Some(b.source_format),
            Self::Convert(_) => None,
        }
    }
    pub fn pitch(&self) -> u32 {
        match self {
            Self::Copy(buffer) => buffer.width * 4,
            Self::Convert(converter) => converter.width * 4,
        }
    }
}

pub struct D3D11CopyFrameBuffer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    source_format: DxgiDuplicationFormat,
    width: u32,
}

impl D3D11CopyFrameBuffer {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        source_format: DxgiDuplicationFormat,
    ) -> Result<Self> {
        let mut texture = None;
        let texture_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: copy_texture_format(source_format)?,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        unsafe {
            device
                .CreateTexture2D(&texture_desc, None, Some(&mut texture))
                .context("failed to create persistent NVENC input texture")?;
        }
        let texture = texture.context("D3D11 returned no persistent NVENC input texture")?;

        Ok(Self {
            device: device.clone(),
            context: context.clone(),
            texture,
            source_format,
            width,
        })
    }

    fn copy_from(
        &self,
        input: &ID3D11Texture2D,
        input_format: DxgiDuplicationFormat,
    ) -> Result<()> {
        if input_format != self.source_format {
            bail!(
                "capture frame format changed from {:?} to {:?}",
                self.source_format,
                input_format
            );
        }
        unsafe {
            self.context.CopyResource(&self.texture, input);
        }
        Ok(())
    }
}

pub struct Bgra8GpuConverter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output_texture: ID3D11Texture2D,
    render_target: ID3D11RenderTargetView,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    width: u32,
    height: u32,
}

impl Bgra8GpuConverter {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        resize_sdr: bool,
    ) -> Result<Self> {
        let mut output_texture = None;
        let texture_desc = D3D11_TEXTURE2D_DESC {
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
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        unsafe {
            device
                .CreateTexture2D(&texture_desc, None, Some(&mut output_texture))
                .context("failed to create GPU BGRA conversion texture")?;
        }
        let output_texture =
            output_texture.context("D3D11 returned no GPU BGRA conversion texture")?;

        let mut render_target = None;
        unsafe {
            device
                .CreateRenderTargetView(&output_texture, None, Some(&mut render_target))
                .context("failed to create GPU BGRA conversion render target")?;
        }
        let render_target =
            render_target.context("D3D11 returned no GPU BGRA conversion render target")?;

        let vertex_bytecode = compile_shader(
            GPU_CONVERTER_HLSL,
            c"vs_main".as_ptr().cast(),
            c"vs_5_0".as_ptr().cast(),
        )
        .context("failed to compile GPU conversion vertex shader")?;
        let pixel_bytecode = compile_shader(
            GPU_CONVERTER_HLSL,
            if resize_sdr { c"ps_scale" } else { c"ps_main" }
                .as_ptr()
                .cast(),
            c"ps_5_0".as_ptr().cast(),
        )
        .context("failed to compile GPU conversion pixel shader")?;

        let mut vertex_shader = None;
        let mut pixel_shader = None;
        unsafe {
            device
                .CreateVertexShader(
                    &vertex_bytecode,
                    None::<&ID3D11ClassLinkage>,
                    Some(&mut vertex_shader),
                )
                .context("failed to create GPU conversion vertex shader")?;
            device
                .CreatePixelShader(
                    &pixel_bytecode,
                    None::<&ID3D11ClassLinkage>,
                    Some(&mut pixel_shader),
                )
                .context("failed to create GPU conversion pixel shader")?;
        }
        let vertex_shader =
            vertex_shader.context("D3D11 returned no GPU conversion vertex shader")?;
        let pixel_shader = pixel_shader.context("D3D11 returned no GPU conversion pixel shader")?;

        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
        };
        let mut sampler = None;
        unsafe {
            device
                .CreateSamplerState(&sampler_desc, Some(&mut sampler))
                .context("failed to create GPU conversion sampler")?;
        }
        let sampler = sampler.context("D3D11 returned no GPU conversion sampler")?;

        Ok(Self {
            device: device.clone(),
            context: context.clone(),
            output_texture,
            render_target,
            vertex_shader,
            pixel_shader,
            sampler,
            width,
            height,
        })
    }

    fn convert(&self, input: &ID3D11Texture2D) -> Result<&ID3D11Texture2D> {
        let mut shader_resource = None;
        unsafe {
            self.device
                .CreateShaderResourceView(input, None, Some(&mut shader_resource))
                .context("failed to create GPU conversion shader resource")?;
        }
        let shader_resource =
            shader_resource.context("D3D11 returned no GPU conversion shader resource view")?;

        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.width as f32,
            Height: self.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.IASetInputLayout(None);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context
                .VSSetShader(&self.vertex_shader, None::<&[Option<ID3D11ClassInstance>]>);
            self.context
                .PSSetShader(&self.pixel_shader, None::<&[Option<ID3D11ClassInstance>]>);
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context
                .PSSetShaderResources(0, Some(&[Some(shader_resource)]));
            self.context
                .OMSetRenderTargets(Some(&[Some(self.render_target.clone())]), None);
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, Some(&[None]));
            self.context
                .OMSetRenderTargets(Some(&[None]), None::<&ID3D11DepthStencilView>);
        }

        Ok(&self.output_texture)
    }
}
fn copy_texture_format(format: DxgiDuplicationFormat) -> Result<DXGI_FORMAT> {
    match format {
        DxgiDuplicationFormat::Bgra8 => Ok(DXGI_FORMAT_B8G8R8A8_UNORM),
        DxgiDuplicationFormat::Bgra8Srgb => Ok(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB),
        DxgiDuplicationFormat::Rgba8 => Ok(DXGI_FORMAT_R8G8B8A8_UNORM),
        DxgiDuplicationFormat::Rgba8Srgb => Ok(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
        DxgiDuplicationFormat::Rgba16F
        | DxgiDuplicationFormat::Rgb10A2
        | DxgiDuplicationFormat::Rgb10XrA2 => {
            bail!("HDR/10-bit formats require the GPU BGRA conversion stage")
        }
    }
}

pub fn needs_bgra_gpu_conversion(format: DxgiDuplicationFormat) -> bool {
    matches!(
        format,
        DxgiDuplicationFormat::Rgba16F
            | DxgiDuplicationFormat::Rgb10A2
            | DxgiDuplicationFormat::Rgb10XrA2
    )
}

fn compile_shader(source: &[u8], entry: *const u8, target: *const u8) -> Result<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR(c"sunrise_gpu_converter.hlsl".as_ptr().cast()),
            None,
            None::<&ID3DInclude>,
            PCSTR(entry),
            PCSTR(target),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(err) = result {
        let message = errors
            .as_ref()
            .map(blob_string)
            .unwrap_or_else(|| "no shader compiler diagnostics".to_string());
        return Err(anyhow!("D3DCompile failed: {err}; {message}"));
    }
    let code = code.context("D3DCompile returned no shader bytecode")?;
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

fn blob_string(blob: &ID3DBlob) -> String {
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    String::from_utf8_lossy(bytes).trim().to_string()
}

const GPU_CONVERTER_HLSL: &[u8] = br#"
struct VsOut {
    float4 position : SV_POSITION;
    float2 uv : TEXCOORD0;
};

VsOut vs_main(uint vertex_id : SV_VertexID) {
    float2 positions[3] = {
        float2(-1.0, -1.0),
        float2(-1.0,  3.0),
        float2( 3.0, -1.0)
    };
    float2 uvs[3] = {
        float2(0.0, 1.0),
        float2(0.0, -1.0),
        float2(2.0, 1.0)
    };

    VsOut output;
    output.position = float4(positions[vertex_id], 0.0, 1.0);
    output.uv = uvs[vertex_id];
    return output;
}

Texture2D<float4> source_texture : register(t0);
SamplerState source_sampler : register(s0);

float4 ps_scale(VsOut input) : SV_Target {
    return float4(source_texture.Sample(source_sampler, input.uv).rgb, 1.0);
}

float4 ps_main(VsOut input) : SV_Target {
    float4 color = source_texture.Sample(source_sampler, input.uv);
    color.rgb = max(color.rgb, 0.0);
    color.rgb = color.rgb / (1.0 + color.rgb);
    color.rgb = pow(saturate(color.rgb), 1.0 / 2.2);
    return float4(color.rgb, 1.0);
}
"#;

use windows_capture::{graphics_capture_api::GraphicsCaptureApi, settings::DrawBorderSettings};
// Windows 10 2004 supports capture but not IsBorderRequired. Asking
// windows-capture for a non-default border there aborts session creation.
// Query once when opening the source, never on the frame delivery path.
pub fn wgc_border() -> DrawBorderSettings {
    border_for(GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false))
}

fn border_for(can_configure: bool) -> DrawBorderSettings {
    if can_configure {
        DrawBorderSettings::WithoutBorder
    } else {
        DrawBorderSettings::Default
    }
}
pub fn capture_cursor_from_env() -> Result<bool> {
    match std::env::var("SUNRISE_CAPTURE_CURSOR") {
        Ok(value) => parse_env_bool(&value).with_context(|| {
            format!("failed to parse SUNRISE_CAPTURE_CURSOR={value:?} as a boolean")
        }),
        Err(std::env::VarError::NotPresent) => Ok(true),
        Err(err) => Err(anyhow::anyhow!(
            "failed to read SUNRISE_CAPTURE_CURSOR: {err}"
        )),
    }
}

fn parse_env_bool(value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("expected one of 1/0, true/false, yes/no, or on/off"),
    }
}
