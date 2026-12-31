//! One thread owns the D3D context and the entire NVENC session. Registration
//! spans the pool lifetime. A mapping, unlike a registration, owns the input
//! exclusively from encode submission through bitstream consumption.
use super::{
    clock::{Clock, Event},
    gpu::{Gpu, Surface},
};
use crate::{Mode, Options};
use ::windows::{Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32, core::Interface};
use anyhow::{Context, Result, ensure};
use libloading::os::windows::Library;
use nvidia_video_codec_sdk::sys::nvEncodeAPI::*;
use std::{ffi::c_void, mem::MaybeUninit, ptr::null_mut};

type Ptr = *mut c_void;
type CreateInstance = unsafe extern "C" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;
const FORMAT: NV_ENC_BUFFER_FORMAT = NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_ARGB;
const TUNING: NV_ENC_TUNING_INFO = NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
const PRESET: GUID = NV_ENC_PRESET_P3_GUID;
const CODEC: GUID = NV_ENC_CODEC_H264_GUID;

fn check(status: NVENCSTATUS, operation: &str) -> Result<()> {
    ensure!(
        status == NVENCSTATUS::NV_ENC_SUCCESS,
        "{operation}: {status:?}"
    );
    Ok(())
}

struct Session {
    raw: Ptr,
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
    fn new(gpu: &Gpu, opt: &Options, mode: Mode) -> Result<Self> {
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
            device: gpu.device.as_raw(),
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
            api,
            _driver: driver,
        };
        session.init(opt, mode)?;
        Ok(session)
    }

    fn init(&self, opt: &Options, mode: Mode) -> Result<()> {
        // Some SDK output enums have no valid zero variant. Never turn a
        // zero-filled preset, picture or lock struct into a Rust value.
        let mut preset = MaybeUninit::<NV_ENC_PRESET_CONFIG>::zeroed();
        let p = preset.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_PRESET_CONFIG_VER;
            (*p).presetCfg.version = NV_ENC_CONFIG_VER;
        }
        call!(self, nvEncGetEncodePresetConfigEx, CODEC, PRESET, TUNING, p)?;
        let cfg = unsafe { &mut (*p).presetCfg };
        cfg.gopLength = opt.fps;
        cfg.frameIntervalP = 1;
        let rc = &mut cfg.rcParams;
        rc.rateControlMode = NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_CBR;
        rc.averageBitRate = opt.mbps * 1_000_000;
        rc.maxBitRate = rc.averageBitRate;
        rc.vbvBufferSize = rc.averageBitRate / opt.fps;
        rc.vbvInitialDelay = rc.vbvBufferSize;
        rc.lookaheadDepth = 0;
        rc.set_enableLookahead(0);
        rc.set_zeroReorderDelay(1);
        rc.multiPass = NV_ENC_MULTI_PASS::NV_ENC_MULTI_PASS_DISABLED;
        let h264 = unsafe { &mut cfg.encodeCodecConfig.h264Config };
        h264.set_repeatSPSPPS(1);
        h264.idrPeriod = opt.fps;
        let mut init = NV_ENC_INITIALIZE_PARAMS {
            version: NV_ENC_INITIALIZE_PARAMS_VER,
            encodeGUID: CODEC,
            presetGUID: PRESET,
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
        call!(self, nvEncInitializeEncoder, &mut init)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = call!(self, nvEncDestroyEncoder);
    }
}

struct Slot {
    input: Option<Surface>,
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
        texture: &::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<Ptr> {
        let mut r = NV_ENC_REGISTER_RESOURCE {
            version: NV_ENC_REGISTER_RESOURCE_VER,
            resourceType: NV_ENC_INPUT_RESOURCE_TYPE::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            resourceToRegister: texture.as_raw(),
            width,
            height,
            bufferFormat: FORMAT,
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
        }
        Ok(())
    }
    fn completion(&self) -> Ptr {
        self.event.as_ref().map_or(null_mut(), |e| e.handle().0)
    }
}

pub struct Encoder {
    // Drop session before freeing any textures/events even on a driver failure.
    session: Session,
    slots: Vec<Slot>,
    mode: Mode,
    width: u32,
    height: u32,
    pub registrations: usize,
}

impl Encoder {
    // On a failed synthetic input, ask the session before any cleanup call
    // can replace the diagnostic. Never retrieve vendor text for display IO.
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

    pub fn new(gpu: &Gpu, opt: &Options, mode: Mode) -> Result<Self> {
        Self::create(gpu, opt, mode, false)
    }

    pub(super) fn borrowed(gpu: &Gpu, opt: &Options) -> Result<Self> {
        Self::create(gpu, opt, Mode::Serial, true)
    }

    fn create(gpu: &Gpu, opt: &Options, mode: Mode, external: bool) -> Result<Self> {
        let mut enc = Self {
            session: Session::new(gpu, opt, mode)?,
            slots: Vec::with_capacity(4),
            mode,
            width: opt.width,
            height: opt.height,
            registrations: 0,
        };
        let count = if mode == Mode::Async { 4 } else { 1 };
        for _ in 0..count {
            enc.slots.push(Slot {
                input: (!external)
                    .then(|| gpu.surface(opt.width, opt.height))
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
            if mode != Mode::Serial {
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

    pub fn len(&self) -> usize {
        self.slots.len()
    }
    pub fn event(&self, i: usize) -> Option<&Event> {
        self.slots[i].event.as_ref()
    }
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

    pub fn submit(&mut self, i: usize, id: u32) -> Result<()> {
        self.submit_input(i, id, None)
    }

    fn submit_input(
        &mut self,
        i: usize,
        id: u32,
        external: Option<&::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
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
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: NV_ENC_MAP_INPUT_RESOURCE_VER,
            registeredResource: slot.registered,
            ..Default::default()
        };
        call!(self.session, nvEncMapInputResource, &mut map)?;
        slot.mapped = map.mappedResource;
        let mut params = MaybeUninit::<NV_ENC_PIC_PARAMS>::zeroed();
        let p = params.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_PIC_PARAMS_VER;
            (*p).inputWidth = self.width;
            (*p).inputHeight = self.height;
            (*p).inputPitch = self.width; // DirectX does not expose the physical pitch.
            (*p).frameIdx = id;
            (*p).inputTimeStamp = u64::from(id) + 1;
            (*p).inputDuration = 1;
            (*p).inputBuffer = slot.mapped;
            (*p).outputBitstream = slot.output;
            (*p).completionEvent = slot.completion();
            (*p).bufferFmt = map.mappedBufferFmt;
            (*p).pictureStruct = NV_ENC_PIC_STRUCT::NV_ENC_PIC_STRUCT_FRAME;
            if id == 0 {
                (*p).encodePicFlags = NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_FORCEIDR as u32
                    | NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS as u32;
            }
        }
        call!(self.session, nvEncEncodePicture, p)?;
        slot.pending = true;
        Ok(())
    }

    // Borrow only for this synchronous operation. The caller tears down
    // this encoder on error before releasing the OS frame.
    pub(super) fn encode_borrowed(
        &mut self,
        texture: &::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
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
    pub fn retire(
        &mut self,
        i: usize,
        id: u32,
        clock: &Clock,
        consume: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(u64, usize, u32)> {
        let slot = &mut self.slots[i];
        ensure!(slot.pending, "empty encoder slot");
        let mut lock = MaybeUninit::<NV_ENC_LOCK_BITSTREAM>::zeroed();
        let p = lock.as_mut_ptr();
        unsafe {
            (*p).version = NV_ENC_LOCK_BITSTREAM_VER;
            (*p).outputBitstream = slot.output;
        }
        call!(self.session, nvEncLockBitstream, p)?;
        slot.pending = false;
        slot.locked = true;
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
        slot.release(&self.session, self.mode == Mode::Serial)?;
        result.with_context(|| {
            format!("invalid picture {id} (hwEncodeStatus={hw_status}, bytes={bytes})")
        })?;
        Ok((timestamp, bytes, hw_status))
    }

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
