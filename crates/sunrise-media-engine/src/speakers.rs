//! System output only. Open, read and release on the capture thread.
use anyhow::{Context, Result};
use std::time::Duration;
use sunrise_types::PcmAudioFrame;
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_FRAME_SAMPLES_PER_CHANNEL: usize = 960;
const AUDIO_CAPTURE_WAIT_TIMEOUT: Duration = Duration::from_millis(100);
pub struct WasapiLoopbackCapture {
    audio_client: windows::Win32::Media::Audio::IAudioClient,
    capture_client: windows::Win32::Media::Audio::IAudioCaptureClient,
    format: WasapiSampleFormat,
    pending: Vec<f32>,
    description: String,
    // COM must outlive the capture and audio clients.
    _com: ComApartment,
}

impl WasapiLoopbackCapture {
    pub fn new() -> Result<Self> {
        use windows::Win32::{
            Media::Audio::{
                AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient,
                IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
            },
            System::Com::{CLSCTX_ALL, CoCreateInstance},
        };

        let com = ComApartment::new()?;
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .context("failed to create Windows MMDeviceEnumerator")?;
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .context("failed to open default Windows render endpoint")?;
        let audio_client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .context("failed to activate default render endpoint audio client")?;
        let mix_format_ptr = unsafe { audio_client.GetMixFormat() }
            .context("failed to read default render endpoint mix format")?;
        let mix_format = unsafe { WasapiMixFormat::from_ptr(mix_format_ptr) };
        if let Err(err) = mix_format.validate_for_opus_rtp() {
            unsafe {
                windows::Win32::System::Com::CoTaskMemFree(Some(mix_format_ptr.cast()));
            }
            return Err(err);
        }

        let buffer_duration_100ns = 200_000_i64;
        let initialize_result = unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                buffer_duration_100ns,
                0,
                mix_format_ptr,
                None,
            )
        };
        unsafe {
            windows::Win32::System::Com::CoTaskMemFree(Some(mix_format_ptr.cast()));
        }
        initialize_result.context("failed to initialize WASAPI shared loopback capture")?;
        let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
            .context("failed to acquire WASAPI capture client")?;
        unsafe { audio_client.Start() }.context("failed to start WASAPI loopback capture")?;

        Ok(Self {
            _com: com,
            audio_client,
            capture_client,
            format: mix_format.sample_format,
            pending: Vec::new(),
            description: format!(
                "WASAPI loopback {} Hz {}ch {:?}",
                mix_format.sample_rate, mix_format.channels, mix_format.sample_format
            ),
        })
    }

    fn read_available_packets(&mut self) -> Result<()> {
        use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;

        loop {
            let packet_frames = unsafe { self.capture_client.GetNextPacketSize() }
                .context("failed to query WASAPI loopback packet size")?;
            if packet_frames == 0 {
                return Ok(());
            }

            let mut data = std::ptr::null_mut();
            let mut frames = 0_u32;
            let mut flags = 0_u32;
            unsafe {
                self.capture_client
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
            }
            .context("failed to read WASAPI loopback packet")?;
            let result = self.copy_packet(
                data,
                frames,
                flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0,
            );
            unsafe { self.capture_client.ReleaseBuffer(frames) }
                .context("failed to release WASAPI loopback packet")?;
            result?;
        }
    }

    fn copy_packet(&mut self, data: *mut u8, frames: u32, silent: bool) -> Result<()> {
        let sample_count = frames as usize * usize::from(AUDIO_CHANNELS);
        if silent || data.is_null() {
            self.pending.extend(std::iter::repeat_n(0.0, sample_count));
            return Ok(());
        }

        match self.format {
            WasapiSampleFormat::Float32 => {
                let samples =
                    unsafe { std::slice::from_raw_parts(data.cast::<f32>(), sample_count) };
                self.pending.extend(samples.iter().copied());
            }
            WasapiSampleFormat::Int16 => {
                let samples =
                    unsafe { std::slice::from_raw_parts(data.cast::<i16>(), sample_count) };
                self.pending
                    .extend(samples.iter().map(|sample| f32::from(*sample) / 32768.0));
            }
            WasapiSampleFormat::Unsupported => {
                anyhow::bail!("cannot copy unsupported WASAPI sample format")
            }
        }
        Ok(())
    }
}

impl Drop for WasapiLoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            self.audio_client.Stop().ok();
        }
    }
}

unsafe impl Send for WasapiLoopbackCapture {}

impl WasapiLoopbackCapture {
    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn next_frame(&mut self) -> Result<PcmAudioFrame> {
        let expected_samples = AUDIO_FRAME_SAMPLES_PER_CHANNEL * usize::from(AUDIO_CHANNELS);
        let deadline = std::time::Instant::now() + AUDIO_CAPTURE_WAIT_TIMEOUT;
        while self.pending.len() < expected_samples && std::time::Instant::now() < deadline {
            self.read_available_packets()?;
            if self.pending.len() < expected_samples {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if self.pending.len() < expected_samples {
            self.pending.resize(expected_samples, 0.0);
        }

        let samples = self.pending.drain(..expected_samples).collect();
        Ok(PcmAudioFrame {
            samples,
            sample_rate: AUDIO_SAMPLE_RATE,
            channels: AUDIO_CHANNELS,
        })
    }
}

struct ComApartment {
    uninitialize: bool,
}

impl ComApartment {
    fn new() -> Result<Self> {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        hr.ok().context("failed to initialize COM for WASAPI")?;
        Ok(Self { uninitialize: true })
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninitialize {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum WasapiSampleFormat {
    Float32,
    Int16,
    Unsupported,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct WasapiMixFormat {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    block_align: u16,
    sample_format: WasapiSampleFormat,
}

impl WasapiMixFormat {
    unsafe fn from_ptr(format: *const windows::Win32::Media::Audio::WAVEFORMATEX) -> Self {
        use windows::Win32::Media::{
            Audio::{WAVE_FORMAT_PCM, WAVEFORMATEXTENSIBLE},
            KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE},
            Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
        };

        let tag = unsafe { std::ptr::addr_of!((*format).wFormatTag).read_unaligned() };
        let sample_rate = unsafe { std::ptr::addr_of!((*format).nSamplesPerSec).read_unaligned() };
        let channels = unsafe { std::ptr::addr_of!((*format).nChannels).read_unaligned() };
        let bits_per_sample =
            unsafe { std::ptr::addr_of!((*format).wBitsPerSample).read_unaligned() };
        let block_align = unsafe { std::ptr::addr_of!((*format).nBlockAlign).read_unaligned() };

        let sample_format = if u32::from(tag) == WAVE_FORMAT_IEEE_FLOAT {
            WasapiSampleFormat::Float32
        } else if u32::from(tag) == WAVE_FORMAT_PCM {
            WasapiSampleFormat::Int16
        } else if u32::from(tag) == WAVE_FORMAT_EXTENSIBLE {
            let extensible = format.cast::<WAVEFORMATEXTENSIBLE>();
            let sub_format =
                unsafe { std::ptr::addr_of!((*extensible).SubFormat).read_unaligned() };
            if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                WasapiSampleFormat::Float32
            } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM {
                WasapiSampleFormat::Int16
            } else {
                WasapiSampleFormat::Unsupported
            }
        } else {
            WasapiSampleFormat::Unsupported
        };

        Self {
            sample_rate,
            channels,
            bits_per_sample,
            block_align,
            sample_format,
        }
    }

    fn validate_for_opus_rtp(&self) -> Result<()> {
        if self.sample_rate != AUDIO_SAMPLE_RATE || self.channels != AUDIO_CHANNELS {
            anyhow::bail!(
                "WASAPI mix format is {} Hz {}ch; Sunrise currently requires {} Hz {}ch",
                self.sample_rate,
                self.channels,
                AUDIO_SAMPLE_RATE,
                AUDIO_CHANNELS
            );
        }
        match (self.sample_format, self.bits_per_sample) {
            (WasapiSampleFormat::Float32, 32) | (WasapiSampleFormat::Int16, 16) => Ok(()),
            _ => anyhow::bail!(
                "unsupported WASAPI mix format {:?}/{} bits; expected float32 or int16",
                self.sample_format,
                self.bits_per_sample
            ),
        }
    }
}
#[test]
fn wasapi_mix_format_gate_accepts_only_current_opus_rtp_shape() {
    assert!(
        WasapiMixFormat {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 32,
            block_align: 8,
            sample_format: WasapiSampleFormat::Float32,
        }
        .validate_for_opus_rtp()
        .is_ok()
    );
    assert!(
        WasapiMixFormat {
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 32,
            block_align: 8,
            sample_format: WasapiSampleFormat::Float32,
        }
        .validate_for_opus_rtp()
        .is_err()
    );
}
