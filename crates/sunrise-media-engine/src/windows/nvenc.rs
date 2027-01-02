//! The producer owns D3D rendering and NVENC submission. A dedicated output
//! thread may retire independent shared slots in FIFO order. Never release
//! or recycle an input until its bitstream has been consumed and unmapped.
use super::{
    clock::{Clock, Event},
    gpu::{Gpu, Surface},
};
use crate::{Input, Mode, Options, Preset};
use ::windows::{
    Win32::{
        Graphics::{
            Direct3D11::{D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11Texture2D},
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
        System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
    },
    core::Interface,
};
use anyhow::{Context, Result, ensure};
use libloading::os::windows::Library;
use nvidia_video_codec_sdk::sys::nvEncodeAPI::*;
use std::{ffi::c_void, mem::MaybeUninit, ptr::null_mut};

type Ptr = *mut c_void;
type CreateInstance = unsafe extern "C" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;
const TUNING: NV_ENC_TUNING_INFO = NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
use sunrise_types::VideoCodec;

fn check(status: NVENCSTATUS, operation: &str) -> Result<()> {
    ensure!(
        status == NVENCSTATUS::NV_ENC_SUCCESS,
        "{operation}: {status:?}"
    );
    Ok(())
}

struct Session {
    raw: Ptr,
    format: NV_ENC_BUFFER_FORMAT,
    api: NV_ENCODE_API_FUNCTION_LIST,
    _driver: Library,
}

// All entry points come from the same pinned driver module and session.
// Fallible lookup is also used during best-effort cleanup.
macro_rules! call {
    ($session:expr,$func:ident $(,$arg:expr)* $(,)?) => {{
        match $session.api.$func {
            Some(f)=>check(unsafe{f($session.raw $(,$arg)*)},stringify!($func)),
            None=>Err(anyhow::anyhow!("missing {}",stringify!($func))),
        }
    }}
}

impl Session {
    fn new(device: &ID3D11Device, opt: &Options, mode: Mode) -> Result<Self> {
        let mut api = NV_ENCODE_API_FUNCTION_LIST {
            version: NV_ENCODE_API_FUNCTION_LIST_VER,
            ..Default::default()
        };
        let driver = unsafe {
            Library::load_with_flags("nvEncodeAPI64.dll", LOAD_LIBRARY_SEARCH_SYSTEM32.0)
        }
        .context("load NVIDIA system driver")?;
        unsafe {
            let create = driver.get::<CreateInstance>(b"NvEncodeAPICreateInstance\0")?;
            check(create(&mut api), "NvEncodeAPICreateInstance")?;
        }
        let mut params = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER,
            deviceType: NV_ENC_DEVICE_TYPE::NV_ENC_DEVICE_TYPE_DIRECTX,
            device: device.as_raw(),
            apiVersion: NVENCAPI_VERSION,
            ..Default::default()
        };
        let mut raw = null_mut();
        let open = api
            .nvEncOpenEncodeSessionEx
            .context("missing nvEncOpenEncodeSessionEx")?;
        check(
            unsafe { open(&mut params, &mut raw) },
            "nvEncOpenEncodeSessionEx",
        )?;
        let session = Session {
            raw,
            // NVENC names packed ARGB by word, DXGI names BGRA by byte.
            format: match opt.input {
                Input::Bgra => NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_ARGB,
                #[cfg(feature = "bench")]
                Input::Nv12 => NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_NV12,
            },
            api,
            _driver: driver,
        };
        session.configure(opt, mode, false)?;
        Ok(session)
    }

    fn configure(&self, opt: &Options, mode: Mode, reconfigure: bool) -> Result<()> {
        let codec = match opt.codec {
            VideoCodec::H264 => NV_ENC_CODEC_H264_GUID,
            VideoCodec::Hevc => NV_ENC_CODEC_HEVC_GUID,
            VideoCodec::Av1 => NV_ENC_CODEC_AV1_GUID,
        };
        let guid = match opt.preset {
            #[cfg(feature = "bench")]
            Preset::P1 => NV_ENC_PRESET_P1_GUID,
            Preset::P2 => NV_ENC_PRESET_P2_GUID,
            Preset::P3 => NV_ENC_PRESET_P3_GUID,
        };
        // Some SDK output enums have no valid zero variant. Never turn a
        // zero-filled preset, picture or lock struct into a Rust value.
        let mut preset = MaybeUninit::<NV_ENC_PRESET_CONFIG>::zeroed();
        let p = preset.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_PRESET_CONFIG_VER;
            (*p).presetCfg.version = NV_ENC_CONFIG_VER;
        }
        call!(self, nvEncGetEncodePresetConfigEx, codec, guid, TUNING, p)?;
        let cfg = unsafe { &mut (*p).presetCfg };
        // A one-frame CBR budget buys a much poorer full picture than a
        // predicted update on a static desktop. Let WebRTC request refreshes
        // explicitly instead of periodically discarding a sharp reference.
        cfg.gopLength = if opt.web_sdr {
            NVENC_INFINITE_GOPLENGTH
        } else {
            opt.fps
        };
        cfg.frameIntervalP = 1;
        let rc = &mut cfg.rcParams;
        rc.rateControlMode = NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_CBR;
        rc.averageBitRate = opt.bitrate;
        rc.maxBitRate = rc.averageBitRate;
        rc.vbvBufferSize = rc.averageBitRate / opt.fps;
        rc.vbvInitialDelay = rc.vbvBufferSize;
        rc.lookaheadDepth = 0;
        rc.set_enableLookahead(0);
        rc.set_zeroReorderDelay(1);
        rc.multiPass = NV_ENC_MULTI_PASS::NV_ENC_MULTI_PASS_DISABLED;
        // Read only the union member returned for this codec. Recreate
        // sequence headers on keyframes, including after a rate change.
        let vui = match opt.codec {
            VideoCodec::H264 => {
                let h = unsafe { &mut cfg.encodeCodecConfig.h264Config };
                h.set_repeatSPSPPS(1);
                h.idrPeriod = cfg.gopLength;
                Some(&mut h.h264VUIParameters)
            }
            VideoCodec::Hevc => {
                let h = unsafe { &mut cfg.encodeCodecConfig.hevcConfig };
                h.set_repeatSPSPPS(1);
                h.idrPeriod = cfg.gopLength;
                h.set_chromaFormatIDC(1);
                Some(&mut h.hevcVUIParameters)
            }
            VideoCodec::Av1 => {
                let av = unsafe { &mut cfg.encodeCodecConfig.av1Config };
                av.set_outputAnnexBFormat(0); // sized OBUs for the RTP packetizer
                av.set_repeatSeqHdr(1);
                av.set_enableBitstreamPadding(0);
                av.set_chromaFormatIDC(1);
                av.idrPeriod = cfg.gopLength;
                av.colorRange = 0;
                av.colorPrimaries = NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
                av.transferCharacteristics =
                    NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
                av.matrixCoefficients = NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT709;
                None
            }
        };
        if opt.web_sdr
            && let Some(vui) = vui
        {
            vui.videoSignalTypePresentFlag = 1;
            vui.videoFormat = NV_ENC_VUI_VIDEO_FORMAT::NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
            vui.videoFullRangeFlag = 0;
            vui.colourDescriptionPresentFlag = 1;
            vui.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
            vui.transferCharacteristics =
                NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
            vui.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT709;
        }
        let mut init = NV_ENC_INITIALIZE_PARAMS {
            version: NV_ENC_INITIALIZE_PARAMS_VER,
            encodeGUID: codec,
            presetGUID: guid,
            encodeWidth: opt.width,
            encodeHeight: opt.height,
            darWidth: opt.width,
            darHeight: opt.height,
            frameRateNum: opt.fps,
            frameRateDen: 1,
            enableEncodeAsync: u32::from(mode == Mode::Async),
            enablePTD: 1,
            encodeConfig: cfg,
            tuningInfo: TUNING,
            ..Default::default()
        };
        if reconfigure {
            // Rebuild the same preset at a frame boundary. All pointers into
            // the preset remain local to this synchronous driver call.
            let mut update = NV_ENC_RECONFIGURE_PARAMS {
                version: NV_ENC_RECONFIGURE_PARAMS_VER,
                reInitEncodeParams: init,
                ..Default::default()
            };
            if !opt.web_sdr {
                update.set_resetEncoder(1);
                update.set_forceIDR(1);
            }
            call!(self, nvEncReconfigureEncoder, &mut update)
        } else {
            call!(self, nvEncInitializeEncoder, &mut init)
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = call!(self, nvEncDestroyEncoder);
    }
}

struct Slot {
    input: Option<Surface>,
    retained: Option<ID3D11Texture2D>,
    registered: Ptr,
    mapped: Ptr,
    output: Ptr,
    event: Option<Event>,
    pending: bool,
    locked: bool,
}
fn event_params(event: &Event) -> NV_ENC_EVENT_PARAMS {
    NV_ENC_EVENT_PARAMS {
        version: NV_ENC_EVENT_PARAMS_VER,
        completionEvent: event.handle().0,
        ..Default::default()
    }
}
impl Slot {
    fn register(
        &self,
        s: &Session,
        texture: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<Ptr> {
        let mut r = NV_ENC_REGISTER_RESOURCE {
            version: NV_ENC_REGISTER_RESOURCE_VER,
            resourceType: NV_ENC_INPUT_RESOURCE_TYPE::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            resourceToRegister: texture.as_raw(),
            width,
            height,
            bufferFormat: s.format,
            bufferUsage: NV_ENC_BUFFER_USAGE::NV_ENC_INPUT_IMAGE,
            ..Default::default()
        };
        call!(s, nvEncRegisterResource, &mut r)?;
        ensure!(!r.registeredResource.is_null(), "empty NVENC registration");
        Ok(r.registeredResource)
    }
    fn release(&mut self, s: &Session, unregister: bool) -> Result<()> {
        if self.locked {
            call!(s, nvEncUnlockBitstream, self.output)?;
            self.locked = false;
        }
        if !self.mapped.is_null() {
            call!(s, nvEncUnmapInputResource, self.mapped)?;
            self.mapped = null_mut();
        }
        if unregister && !self.registered.is_null() {
            call!(s, nvEncUnregisterResource, self.registered)?;
            self.registered = null_mut();
            self.retained = None;
        }
        Ok(())
    }
    fn map_and_submit(
        &mut self,
        session: &Session,
        width: u32,
        height: u32,
        id: u32,
    ) -> Result<()> {
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: NV_ENC_MAP_INPUT_RESOURCE_VER,
            registeredResource: self.registered,
            ..Default::default()
        };
        call!(session, nvEncMapInputResource, &mut map)?;
        self.mapped = map.mappedResource;
        ensure!(!self.mapped.is_null(), "empty NVENC mapping");
        if session.format == NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_NV12 {
            ensure!(
                map.mappedBufferFmt == session.format,
                "NVENC did not map NV12"
            );
        }
        let mut params = MaybeUninit::<NV_ENC_PIC_PARAMS>::zeroed();
        let p = params.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_PIC_PARAMS_VER;
            (*p).inputWidth = width;
            (*p).inputHeight = height;
            (*p).inputPitch = width; // DirectX does not expose the physical pitch.
            (*p).frameIdx = id;
            (*p).inputTimeStamp = u64::from(id) + 1;
            (*p).inputDuration = 1;
            (*p).inputBuffer = self.mapped;
            (*p).outputBitstream = self.output;
            (*p).completionEvent = self.completion();
            (*p).bufferFmt = map.mappedBufferFmt;
            (*p).pictureStruct = NV_ENC_PIC_STRUCT::NV_ENC_PIC_STRUCT_FRAME;
            if id == 0 {
                (*p).encodePicFlags = NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_FORCEIDR as u32
                    | NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS as u32;
            }
        }
        call!(session, nvEncEncodePicture, p)?;
        self.pending = true;
        Ok(())
    }

    fn collect(
        &mut self,
        session: &Session,
        id: u32,
        clock: &Clock,
        unregister: bool,
        nonblocking: bool,
        consume: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(u64, usize, u32)> {
        ensure!(self.pending, "empty encoder slot");
        let mut lock = MaybeUninit::<NV_ENC_LOCK_BITSTREAM>::zeroed();
        let p = lock.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_LOCK_BITSTREAM_VER;
            (*p).outputBitstream = self.output;
            if nonblocking {
                // doNotWait is bit zero. Do not construct a reference to
                // the whole output struct before NVENC fills its enums.
                (*p)._bitfield_1.set(0, 1, 1);
            }
        }
        call!(session, nvEncLockBitstream, p)?;
        self.pending = false;
        self.locked = true;
        let timestamp = clock.now();
        // The driver owns these bytes and guarantees their validity only
        // until unlock. The sink cannot retain a reference across release.
        // The API return is NVENCSTATUS. The separate per-picture hardware
        // field is an opaque u32. Retain it for diagnostics and validate data.
        let (bytes, hw_status, result) = unsafe {
            ensure!(
                (*p).outputTimeStamp == u64::from(id) + 1,
                "NVENC timestamp mismatch at {id}"
            );
            let n = (*p).bitstreamSizeInBytes as usize;
            let data = (*p).bitstreamBufferPtr;
            ensure!(n > 0 && !data.is_null(), "empty bitstream");
            let packet = std::slice::from_raw_parts(data.cast::<u8>(), n);
            (n, (*p).hwEncodeStatus, consume(packet))
        };
        self.release(session, unregister)?;
        result.with_context(|| {
            format!("invalid picture {id} (hwEncodeStatus={hw_status}, bytes={bytes})")
        })?;
        Ok((timestamp, bytes, hw_status))
    }

    fn completion(&self) -> Ptr {
        self.event.as_ref().map_or(null_mut(), |e| e.handle().0)
    }
}

/// A move-only borrow of a single external-input slot. Its lifetime keeps
/// the owning session, DLL, output buffer and event alive across both threads.
#[cfg(feature = "bench")]
pub(super) struct Lane<'s> {
    session: &'s Session,
    slot: &'s mut Slot,
    width: u32,
    height: u32,
}

// SAFETY: lanes are disjoint mutable borrows, never shared between threads.
// Only the producer maps/submits. The FIFO output thread waits/locks/unmaps
// another slot on the same NVENC session, as supported by the Windows async
// API. Both D3D11 devices use multithread protection. Session teardown needs
// exclusive access to the encoder and therefore follows the thread join.
#[cfg(feature = "bench")]
unsafe impl Send for Lane<'_> {}

#[cfg(feature = "bench")]
impl Lane<'_> {
    pub fn submit(&mut self, texture: &ID3D11Texture2D, id: u32) -> Result<()> {
        let slot = &mut self.slot;
        ensure!(
            !slot.pending && slot.registered.is_null() && slot.retained.is_none(),
            "busy shared input"
        );
        slot.retained = Some(texture.clone());
        slot.registered = slot.register(self.session, texture, self.width, self.height)?;
        slot.map_and_submit(self.session, self.width, self.height, id)
    }

    pub fn complete(
        &mut self,
        id: u32,
        clock: &Clock,
        consume: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(u64, usize, u32)> {
        ensure!(self.slot.pending, "no shared input submitted");
        let asynchronous = self.slot.event.is_some();
        if let Some(event) = &self.slot.event {
            event.wait()?;
        }
        let result = self
            .slot
            .collect(self.session, id, clock, true, asynchronous, consume);
        // A successful wait has consumed the auto-reset event even if lock
        // fails. Teardown must not wait for that same signal again.
        if asynchronous {
            self.slot.pending = false;
        }
        result
    }
}

pub struct Encoder {
    // Drop session before freeing any textures/events even on a driver failure.
    session: Session,
    slots: Vec<Slot>,
    #[cfg(feature = "bench")]
    mode: Mode,
    width: u32,
    height: u32,
    pub registrations: usize,
}

impl Encoder {
    // On a failed synthetic input, ask the session before any cleanup call
    // can replace the diagnostic. Never retrieve vendor text for display IO.
    #[cfg(feature = "bench")]
    pub(super) fn last_error(&self) -> String {
        let Some(get) = self.session.api.nvEncGetLastErrorString else {
            return String::new();
        };
        let message = unsafe { get(self.session.raw) };
        if message.is_null() {
            return String::new();
        }
        // SAFETY: NVENC owns this NUL-terminated message until the next call.
        let raw = unsafe { std::ffi::CStr::from_ptr(message) };
        let text: String = raw
            .to_string_lossy()
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        if text.is_empty() {
            text
        } else {
            format!(", driver={text}")
        }
    }

    #[cfg(feature = "bench")]
    pub fn new(gpu: &Gpu, opt: &Options, mode: Mode) -> Result<Self> {
        Self::create(
            gpu,
            opt,
            mode,
            false,
            if mode == Mode::Async { 4 } else { 1 },
        )
    }

    #[cfg(feature = "bench")]
    pub(super) fn borrowed(gpu: &Gpu, opt: &Options) -> Result<Self> {
        Self::create(gpu, opt, Mode::Serial, true, 1)
    }

    #[cfg(feature = "bench")]
    pub(super) fn shared(gpu: &Gpu, opt: &Options, asynchronous: bool) -> Result<Self> {
        let mode = if asynchronous {
            Mode::Async
        } else {
            Mode::Serial
        };
        Self::create(gpu, opt, mode, true, 4)
    }

    #[cfg(feature = "bench")]
    pub(super) fn lanes(&mut self) -> Result<Vec<Lane<'_>>> {
        ensure!(
            self.slots.len() == 4 && self.slots.iter().all(|s| s.input.is_none()),
            "shared lanes require external input"
        );
        Ok(self
            .slots
            .iter_mut()
            .map(|slot| Lane {
                session: &self.session,
                slot,
                width: self.width,
                height: self.height,
            })
            .collect())
    }

    #[cfg(feature = "bench")]
    fn create(gpu: &Gpu, opt: &Options, mode: Mode, external: bool, count: usize) -> Result<Self> {
        Self::allocate(&gpu.device, opt, mode, count, (!external).then_some(gpu))
    }

    fn allocate(
        device: &ID3D11Device,
        opt: &Options,
        mode: Mode,
        count: usize,
        pool: Option<&Gpu>,
    ) -> Result<Self> {
        let mut enc = Self {
            session: Session::new(device, opt, mode)?,
            slots: Vec::with_capacity(4),
            #[cfg(feature = "bench")]
            mode,
            width: opt.width,
            height: opt.height,
            registrations: 0,
        };
        for _ in 0..count {
            enc.slots.push(Slot {
                retained: None,
                input: pool
                    .map(|gpu| gpu.surface(opt.width, opt.height))
                    .transpose()?,
                registered: null_mut(),
                mapped: null_mut(),
                output: null_mut(),
                event: None,
                pending: false,
                locked: false,
            });
            let slot = enc.slots.last_mut().unwrap();
            let mut out = NV_ENC_CREATE_BITSTREAM_BUFFER {
                version: NV_ENC_CREATE_BITSTREAM_BUFFER_VER,
                ..Default::default()
            };
            call!(enc.session, nvEncCreateBitstreamBuffer, &mut out)?;
            slot.output = out.bitstreamBuffer;
            if mode == Mode::Async {
                let event = Event::new()?;
                call!(
                    enc.session,
                    nvEncRegisterAsyncEvent,
                    &mut event_params(&event)
                )?;
                slot.event = Some(event);
            }
            if pool.is_some() && mode != Mode::Serial {
                slot.registered = slot.register(
                    &enc.session,
                    &slot.input.as_ref().context("missing pooled input")?.texture,
                    opt.width,
                    opt.height,
                )?;
                enc.registrations += 1;
            }
        }
        Ok(enc)
    }

    #[cfg(feature = "bench")]
    pub fn len(&self) -> usize {
        self.slots.len()
    }
    #[cfg(feature = "bench")]
    pub fn event(&self, i: usize) -> Option<&Event> {
        self.slots[i].event.as_ref()
    }
    #[cfg(feature = "bench")]
    pub fn input(&self, i: usize) -> Result<&Surface> {
        let slot = &self.slots[i];
        ensure!(
            slot.mapped.is_null() && !slot.pending,
            "attempted to overwrite NVENC input"
        );
        slot.input
            .as_ref()
            .context("no internal input for borrowed encoder")
    }

    #[cfg(feature = "bench")]
    pub fn submit(&mut self, i: usize, id: u32) -> Result<()> {
        self.submit_input(i, id, None)
    }

    #[cfg(feature = "bench")]
    fn submit_input(
        &mut self,
        i: usize,
        id: u32,
        external: Option<&ID3D11Texture2D>,
    ) -> Result<()> {
        let slot = &mut self.slots[i];
        ensure!(!slot.pending && slot.mapped.is_null(), "busy encoder slot");
        ensure!(
            external.is_some() == slot.input.is_none(),
            "input ownership mismatch"
        );
        if self.mode == Mode::Serial {
            let texture = external
                .or_else(|| slot.input.as_ref().map(|input| &input.texture))
                .context("missing direct input")?;
            slot.registered = slot.register(&self.session, texture, self.width, self.height)?;
            self.registrations += 1;
        }
        slot.map_and_submit(&self.session, self.width, self.height, id)
    }

    // Borrow only for this synchronous operation. The caller tears down
    // this encoder on error before releasing the OS frame.
    #[cfg(feature = "bench")]
    pub(super) fn encode_borrowed(
        &mut self,
        texture: &ID3D11Texture2D,
        id: u32,
        clock: &Clock,
        consume: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(u64, u64, usize)> {
        self.submit_input(0, id, Some(texture))?;
        let submitted = clock.now();
        let (locked, n, _) = self.retire(0, id, clock, consume)?;
        ensure!(
            self.slots[0].registered.is_null()
                && self.slots[0].mapped.is_null()
                && !self.slots[0].locked,
            "borrowed input retained"
        );
        Ok((submitted, locked, n))
    }

    // Called in submission order, after the corresponding async event if any.
    #[cfg(feature = "bench")]
    pub fn retire(
        &mut self,
        i: usize,
        id: u32,
        clock: &Clock,
        consume: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(u64, usize, u32)> {
        self.slots[i].collect(
            &self.session,
            id,
            clock,
            self.mode == Mode::Serial,
            false,
            consume,
        )
    }

    #[cfg(feature = "bench")]
    pub fn finish(&self) -> Result<()> {
        ensure!(
            self.slots.iter().all(|s| !s.pending),
            "EOS before draining all slots"
        );
        let mut params = MaybeUninit::<NV_ENC_PIC_PARAMS>::zeroed();
        let p = params.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_PIC_PARAMS_VER;
            (*p).encodePicFlags = NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_EOS as u32;
            (*p).completionEvent = self.slots[0].completion();
        }
        call!(self.session, nvEncEncodePicture, p)?;
        if let Some(event) = self.event(0) {
            event.wait()?;
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let s = &self.session;
        for slot in &mut self.slots {
            if slot.pending {
                if slot.event.is_none() {
                    continue;
                }
                if let Some(event) = &slot.event {
                    // Leave a timed-out mapping to session teardown. Never
                    // return it to D3D while the encoder may still own it.
                    if event.wait().is_err() {
                        continue;
                    }
                }
            }
            let _ = slot.release(s, true);
            if let Some(event) = &slot.event {
                let _ = call!(s, nvEncUnregisterAsyncEvent, &mut event_params(event));
            }
            if !slot.output.is_null() {
                let _ = call!(s, nvEncDestroyBitstreamBuffer, slot.output);
            }
        }
    }
}

/// A single persistent BGRA capture surface registered once on its own
/// device. The caller serializes updates with encode(). No lookahead,
/// conversion pass, frame reordering, or wait for a subsequent input.
pub struct BgraEncoder {
    encoder: Encoder,
    options: Options,
    clock: Clock,
    index: u32,
}

impl BgraEncoder {
    pub fn game(texture: &ID3D11Texture2D, fps: u32, bitrate: u32) -> Result<Self> {
        Self::from_bgra(texture, fps, bitrate, false, VideoCodec::H264)
    }

    /// SDR desktop and synthetic Web fixtures. The driver and the offline
    /// encoders retain their own stream contracts.
    pub fn web_sdr(texture: &ID3D11Texture2D, fps: u32, bitrate: u32) -> Result<Self> {
        Self::web_codec(texture, fps, bitrate, VideoCodec::H264)
    }

    pub fn web_codec(
        texture: &ID3D11Texture2D,
        fps: u32,
        bitrate: u32,
        codec: VideoCodec,
    ) -> Result<Self> {
        Self::from_bgra(texture, fps, bitrate, true, codec)
    }

    fn from_bgra(
        texture: &ID3D11Texture2D,
        fps: u32,
        bitrate: u32,
        web_sdr: bool,
        codec: VideoCodec,
    ) -> Result<Self> {
        ensure!(
            matches!(fps, 60 | 120) && (1_000_000..=100_000_000).contains(&bitrate),
            "unsupported game rate"
        );
        let mut desc = Default::default();
        unsafe { texture.GetDesc(&mut desc) };
        let opt = Options {
            width: desc.Width,
            height: desc.Height,
            fps,
            bitrate,
            // Spend a little more of a 16.7 ms frame on spatial detail.
            // Keep the 8.3 ms path, queue depth and bitrate limits unchanged.
            preset: if web_sdr && fps == 60 {
                Preset::P3
            } else {
                Preset::P2
            },
            web_sdr,
            codec,
            ..Default::default()
        };
        Self::for_quality(texture, &opt)
    }

    pub(super) fn for_quality(texture: &ID3D11Texture2D, opt: &Options) -> Result<Self> {
        let mut desc = Default::default();
        unsafe { texture.GetDesc(&mut desc) };
        ensure!(
            desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
                && desc.Usage == D3D11_USAGE_DEFAULT
                && desc.ArraySize == 1
                && desc.MipLevels == 1
                && desc.SampleDesc.Count == 1
                && desc.Width == opt.width
                && desc.Height == opt.height
                && desc.Width % 2 == 0
                && desc.Height % 2 == 0
                && opt.input == Input::Bgra,
            "game encoder requires a single even-sized BGRA8 D3D11 texture"
        );
        let device = unsafe { texture.GetDevice()? };
        let mut encoder = Encoder::allocate(&device, opt, Mode::Async, 1, None)?;
        let slot = &mut encoder.slots[0];
        slot.retained = Some(texture.clone());
        slot.registered = slot.register(&encoder.session, texture, opt.width, opt.height)?;
        Ok(Self {
            encoder,
            options: opt.clone(),
            clock: Clock::new()?,
            index: 0,
        })
    }

    /// Only call between completed pictures, on the encoder owner thread.
    /// Web RTC callers explicitly request an IDR when repairing packet
    /// loss. A budget change alone should not lose the reference image.
    pub fn set_bitrate(&mut self, bitrate: u32) -> Result<()> {
        ensure!(
            (1_000_000..=100_000_000).contains(&bitrate),
            "invalid game bitrate"
        );
        if bitrate == self.options.bitrate {
            return Ok(());
        }
        let slot = &self.encoder.slots[0];
        ensure!(
            !slot.pending && slot.mapped.is_null() && !slot.locked,
            "busy game slot"
        );
        let mut next = self.options.clone();
        next.bitrate = bitrate;
        self.encoder.session.configure(&next, Mode::Async, true)?;
        self.options = next;
        if !self.options.web_sdr {
            self.request_idr();
        }
        Ok(())
    }

    pub fn request_idr(&mut self) {
        // There is never a pending picture between calls. ID zero forces
        // SPS/PPS + IDR and output timestamps are checked within each call.
        self.index = 0;
    }

    pub fn encode(&mut self) -> Result<Vec<u8>> {
        let id = self.index;
        let enc = &mut self.encoder;
        let slot = &mut enc.slots[0];
        ensure!(
            !slot.pending && slot.mapped.is_null() && !slot.locked,
            "game slot unavailable"
        );
        slot.map_and_submit(&enc.session, enc.width, enc.height, id)?;
        slot.event.as_ref().context("missing game event")?.wait()?;
        let mut data = Vec::new();
        let result = slot.collect(&enc.session, id, &self.clock, false, true, |packet| {
            crate::bitstream::validate_web(packet, id == 0, self.options.codec)?;
            data.extend_from_slice(packet);
            Ok(())
        });
        slot.pending = false;
        result?;
        self.index = id.wrapping_add(1);
        Ok(data)
    }

    #[cfg(feature = "bench")]
    pub(super) fn finish(&self) -> Result<()> {
        self.encoder.finish()
    }
}

#[cfg(feature = "bench")]
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    #[test]
    #[ignore = "requires D3D11 and NVENC"]
    fn web_sdr_keeps_a_still_reference_until_refresh_requested() -> Result<()> {
        let gpu = Gpu::new(false)?;
        let surface = gpu.surface(1920, 1080)?;
        let image = vec![0xff223344u32; 1920 * 1080];
        unsafe {
            gpu.context.UpdateSubresource(
                &surface.texture,
                0,
                None,
                image.as_ptr().cast(),
                1920 * 4,
                0,
            );
        }
        for fps in [60, 120] {
            let mut encoder = BgraEncoder::web_sdr(&surface.texture, fps, 12_000_000)?;
            crate::bitstream::validate_picture(&encoder.encode()?, true)?;
            for i in 1..=fps + 3 {
                if i == fps + 1 {
                    encoder.set_bitrate(16_000_000)?;
                } else if i == fps + 2 {
                    encoder.set_bitrate(10_000_000)?;
                }
                let unit = encoder.encode()?;
                let picture = unit
                    .windows(4)
                    .find(|w| w[..3] == [0, 0, 1] && matches!(w[3] & 31, 1 | 5));
                assert_eq!(picture.map(|w| w[3] & 31), Some(1), "{fps} fps, frame {i}");
            }
            encoder.set_bitrate(4_000_000)?;
            encoder.request_idr();
            crate::bitstream::validate_picture(&encoder.encode()?, true)?;
            encoder.finish()?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires D3D11, NVENC, ffprobe and ffmpeg"]
    fn web_sdr_color_survives_reconfiguration() -> Result<()> {
        let gpu = Gpu::new(false)?;
        let surface = gpu.surface(1920, 1080)?;
        let row = [
            0xff000000u32,
            0xffffffff,
            0xffff0000,
            0xff00ff00,
            0xff0000ff,
        ];
        let pixels: Vec<_> = (0..1920 * 1080).map(|i| row[(i % 1920) / 384]).collect();
        // One tightly packed BGRA8 row per scanline on the synthetic texture.
        unsafe {
            gpu.context.UpdateSubresource(
                &surface.texture,
                0,
                None,
                pixels.as_ptr().cast(),
                1920 * 4,
                0,
            );
        }
        for (codec, format) in [
            (VideoCodec::H264, "h264"),
            (VideoCodec::Av1, "obu"),
            (VideoCodec::Hevc, "hevc"),
        ] {
            eprintln!("checking {codec:?}");
            let mut encoder = BgraEncoder::web_codec(&surface.texture, 60, 12_000_000, codec)?;
            for bps in [12_000_000, 5_000_000, 40_000_000] {
                encoder.set_bitrate(bps)?;
                encoder.request_idr();
                let idr = encoder.encode()?;
                let pipe = |exe: &str, args: &[&str]| -> Result<Vec<u8>> {
                    let mut child = Command::new(exe)
                        .args(["-v", "error", "-f", format, "-i", "pipe:0"])
                        .args(args)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()?;
                    child.stdin.take().unwrap().write_all(&idr)?;
                    let output = child.wait_with_output()?;
                    ensure!(output.status.success(), "{exe} failed");
                    Ok(output.stdout)
                };
                let fields = String::from_utf8(pipe(
                    "ffprobe",
                    &[
                        "-show_entries",
                        "stream=color_range,color_space,color_transfer,color_primaries,pix_fmt",
                    ],
                )?)?;
                for key in [
                    "color_range=tv",
                    "color_space=bt709",
                    "color_transfer=bt709",
                    "color_primaries=bt709",
                    "pix_fmt=yuv420p",
                ] {
                    assert!(fields.lines().any(|f| f == key), "{bps} {fields}");
                }
                let raw = pipe(
                    "ffmpeg",
                    &[
                        "-frames:v",
                        "1",
                        "-pix_fmt",
                        "yuv420p",
                        "-f",
                        "rawvideo",
                        "pipe:1",
                    ],
                )?;
                // Limited-range BT.709 Y', Cb, Cr at the centre of each bar.
                let area = 1920 * 1080;
                assert_eq!(raw.len(), area * 3 / 2);
                for (i, expected) in [
                    [16, 128, 128],
                    [235, 128, 128],
                    [63, 102, 240],
                    [173, 42, 26],
                    [32, 240, 118],
                ]
                .into_iter()
                .enumerate()
                {
                    let x = i * 384 + 192;
                    let uv = area + 270 * 960 + x / 2;
                    let actual = [raw[540 * 1920 + x], raw[uv], raw[uv + area / 4]];
                    assert!(
                        actual
                            .into_iter()
                            .zip(expected)
                            .all(|(v, w)| v.abs_diff(w) <= 3),
                        "{bps} {i} {actual:?}"
                    );
                }
            }
            encoder.finish()?;
        }
        Ok(())
    }
}
