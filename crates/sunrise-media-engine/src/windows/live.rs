//! Game streaming. An IddCx surface is borrowed only for the copy. The
//! encoder owns one private GPU allocation across changes and heartbeats.
use super::{
    clock::Clock,
    gpu::{Gpu, Surface},
    nvenc::BgraEncoder,
    vdd_client::{Device, VddTarget},
};
#[cfg(feature = "bench")]
use super::{
    direct::{HEIGHT, WIDTH},
    idd::swapchain::chain,
    window::{Pattern, Presenter},
};
use crate::{
    cadence::{SECOND, Sequence},
    vdd_stream::*,
};
#[cfg(feature = "bench")]
use ::windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use ::windows::{
    Win32::Graphics::{
        Direct3D11::{D3D11_USAGE_DEFAULT, ID3D11Texture2D},
        Dxgi::IDXGIResource,
    },
    core::{IUnknown, Interface},
};
use anyhow::{Context, Result, ensure};
use std::time::{Duration, Instant};
use sunrise_types::VideoCodec;

#[cfg(any(feature = "driver-allocator", test))]
mod scheduling;

pub(super) struct Producer {
    #[cfg(feature = "driver-allocator")]
    scheduling: scheduling::Schedule,
    encoder: BgraEncoder,
    private: Surface,
    generation: u32,
    ids: Sequence,
    sequence: u32,
    pending: Option<u64>,
    last: Option<u64>,
    cadence: crate::cadence::Sampling,
    _schedule: Option<Schedule>,
}

// The swap-chain pump owns the encoder and this registration on one
// thread. Never change the priority of a WDF callback or a pool thread.
struct Schedule(::windows::Win32::Foundation::HANDLE);

impl Schedule {
    fn start() -> Option<Self> {
        use ::windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let mut task = 0;
        // SAFETY: a static, terminated task name and writable index.
        unsafe { AvSetMmThreadCharacteristicsW(::windows::core::w!("Games"), &mut task) }
            .ok()
            .map(Self)
    }
}

impl Drop for Schedule {
    fn drop(&mut self) {
        use ::windows::Win32::System::Threading::AvRevertMmThreadCharacteristics;
        // SAFETY: the pump drops its own successful registration once.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

impl Producer {
    fn new(gpu: &Gpu, t: Ticket, surface: &IDXGIResource) -> Result<Self> {
        let input: ID3D11Texture2D = surface.cast()?;
        let mut desc = Default::default();
        unsafe { input.GetDesc(&mut desc) };
        ensure!(
            crate::modes::SIZES.contains(&(desc.Width, desc.Height)),
            "unlisted swap chain size"
        );
        let private = gpu.surface(desc.Width, desc.Height)?;
        // Use the Web single-frame VBV, SDR metadata and rate-change
        // semantics. No software readback or additional encoder.
        let encoder = BgraEncoder::web_codec(&private.texture, t.fps, t.bitrate, t.codec)?;
        Ok(Self {
            #[cfg(feature = "driver-allocator")]
            scheduling: scheduling::Schedule::default(),
            encoder,
            private,
            generation: t.generation,
            ids: Sequence::default(),
            sequence: 0,
            pending: None,
            last: None,
            cadence: crate::cadence::Sampling::default(),
            _schedule: cfg!(feature = "driver-allocator")
                .then(Schedule::start)
                .flatten(),
        })
    }

    pub(super) fn pump(
        slot: &mut Option<Self>,
        bridge: &Bridge,
        gpu: &Gpu,
        clock: &Clock,
        current: Option<Ticket>,
        surface: Option<(&IDXGIResource, u32)>,
        protected: bool,
    ) -> Result<bool> {
        let Some(t) = current else {
            *slot = None;
            return Ok(false);
        };
        ensure!(!protected, "protected VDD surface");
        if slot.as_ref().is_none_or(|s| s.generation != t.generation) {
            *slot = None;
            // An empty poll after a modeset carries no dimensions. Wait for the
            // first real surface, then allocate exactly once for the lease.
            let Some((first, _)) = surface else {
                return Ok(false);
            };
            *slot = Some(Self::new(gpu, t, first)?);
        }
        let s = slot.as_mut().unwrap();
        let now = clock.now();
        #[cfg(feature = "driver-allocator")]
        s.scheduling.poll(now);
        let mut copied = false;
        if let Some((src, number)) = surface
            && s.ids.observe(number)?
        {
            let tex: ID3D11Texture2D = src.cast()?;
            let owner: IUnknown = unsafe { tex.GetDevice()? }.cast()?;
            let mut desc = Default::default();
            unsafe { tex.GetDesc(&mut desc) };
            ensure!(
                owner == gpu.device.cast::<IUnknown>()?
                    && desc.Usage == D3D11_USAGE_DEFAULT
                    && desc.CPUAccessFlags == 0,
                "foreign or non-GPU VDD surface"
            );
            gpu.copy_surface(&s.private, &tex)?;
            s.pending = Some(now);
            copied = true;
        }
        // A full slot holds the next encoded reference. Coalesce only raw
        // changes, including a final update followed by an idle compositor.
        let elapsed = s.last.map_or(u64::MAX, |last| now.saturating_sub(last));
        let due = if let Some(at) = s.pending
            && t.sample_hz != 0
        {
            s.cadence.due(now, at, t.sample_hz)
        } else if s.pending.is_some() {
            t.fps == 120 || elapsed >= SECOND / 60 - SECOND / 500
        } else {
            elapsed >= SECOND / 4
        };
        let Some(ticket) =
            bridge.ticket(t.generation, s.last.is_some() || s.pending.is_some(), due)
        else {
            if copied {
                unsafe { gpu.context.Flush() };
            }
            return Ok(false);
        };
        s.encoder.set_bitrate(ticket.bitrate)?;
        if ticket.refresh {
            s.encoder.request_idr();
        }
        let begin = clock.now();
        let data = s.encoder.encode()?;
        let completed = clock.now();
        let encode_us = ((completed - begin) / 10) as u32;
        #[cfg(feature = "driver-allocator")]
        let measure = s.pending.is_some() && !ticket.refresh;
        bridge.publish(
            t.generation,
            Picture {
                capture_us: s.pending.map_or(0, |at| ((begin - at) / 10) as u32),
                sequence: s.sequence,
                sampled: s.pending.take().unwrap_or(0),
                encode_us,
                data,
            },
        )?;
        #[cfg(feature = "driver-allocator")]
        if measure {
            s.scheduling.picture(gpu, completed, encode_us, t.fps);
        }
        if t.sample_hz != 0 {
            s.cadence.admitted(now, t.fps, ticket.refresh);
        }
        s.last = Some(now);
        s.sequence = s.sequence.wrapping_add(1);
        Ok(true)
    }
}

// The control owns an unattached swap chain, never a desktop or a WDF device.
// Exercise the same admission, packet layout, validation and refresh handling.
#[cfg(feature = "bench")]
struct Control {
    producer: Option<Producer>,
    bridge: Bridge,
    chain: IDXGISwapChain1,
    gpu: Gpu,
    id: u32,
}
#[cfg(feature = "bench")]
impl Control {
    fn step(&mut self, clock: &Clock) -> Result<()> {
        let texture: ID3D11Texture2D = unsafe { self.chain.GetBuffer(0)? };
        let view = self.gpu.view(&texture)?;
        self.gpu.draw(&view, WIDTH, HEIGHT, self.id);
        Producer::pump(
            &mut self.producer,
            &self.bridge,
            &self.gpu,
            clock,
            self.bridge.current(),
            Some((&texture.cast()?, self.id)),
            false,
        )?;
        self.id = self.id.wrapping_add(1);
        Ok(())
    }
}

enum Input {
    Device(Device),
    #[cfg(feature = "bench")]
    Control(Box<Control>),
}
pub struct VddSource {
    input: Input,
    #[cfg(feature = "bench")]
    pattern: Option<Presenter>,
    ticket: Ticket,
    buf: Vec<u8>,
    expected: u32,
    clock: Clock,
}

pub struct VddFrame {
    pub data: Vec<u8>,
    pub sampled: Option<Instant>,
    /// System-wide QPC timestamp in 100 ns units. Zero means idle repeat.
    pub sampled_qpc: u64,
    pub encode: Duration,
    pub capture: Duration,
}

impl VddSource {
    /// Explicit display-on request for an unlocked console with only
    /// one active Sunrise output. Never use for a passive status query.
    pub fn wake_sole_output() -> Result<bool> {
        super::vdd_client::wake()
    }
    /// Protocol capability only. A GPU may still reject a format at OPEN.
    pub fn supports_direct_codecs() -> bool {
        super::vdd_client::supports_direct_codecs()
    }
    pub fn supports_pacing() -> bool {
        super::vdd_client::supports_pacing()
    }
    pub fn check_device() -> Result<()> {
        Self::checked_target().map(|_| ())
    }
    /// Query the idle display identity without starting a capture lease.
    pub fn checked_target() -> Result<VddTarget> {
        Ok(Device::open()?.target)
    }
    pub fn open(fps: u32, bitrate: u32) -> Result<Self> {
        Self::open_codec(fps, bitrate, VideoCodec::H264)
    }
    pub fn open_codec(fps: u32, bitrate: u32, codec: VideoCodec) -> Result<Self> {
        Self::new(Input::Device(Device::open()?), fps, bitrate, codec)
    }
    #[cfg(feature = "bench")]
    /// Local hardware validation only. Pin our non-activating test window
    /// before starting the stream. Never choose a different display.
    pub fn pattern(fps: u32, bitrate: u32) -> Result<Self> {
        let device = Device::open()?;
        let pos = device.target.position()?;
        let (presenter, _) = Presenter::start(Pattern {
            width: WIDTH,
            height: HEIGHT,
            present_fps: Some(120),
            presenter: crate::Presentation::Flip,
            cover: Some(pos),
            create_capture_item: false,
        })?;
        std::thread::sleep(Duration::from_millis(150));
        ensure!(
            device.target.position()? == pos
                && presenter.active()
                && presenter.counts().presents > 0,
            "VDD pattern unavailable"
        );
        let mut source = Self::new(Input::Device(device), fps, bitrate, VideoCodec::H264)?;
        source.pattern = Some(presenter);
        Ok(source)
    }
    #[cfg(feature = "bench")]
    pub fn offscreen(fps: u32, bitrate: u32) -> Result<Self> {
        Self::offscreen_codec(fps, bitrate, VideoCodec::H264)
    }
    #[cfg(feature = "bench")]
    fn offscreen_codec(fps: u32, bitrate: u32, codec: VideoCodec) -> Result<Self> {
        let gpu = Gpu::new(true)?;
        let control = Control {
            chain: chain(&gpu)?,
            gpu,
            producer: None,
            bridge: Bridge::default(),
            id: 0,
        };
        Self::new(Input::Control(Box::new(control)), fps, bitrate, codec)
    }
    fn new(input: Input, fps: u32, bitrate: u32, codec: VideoCodec) -> Result<Self> {
        let (generation, sample_hz) = match &input {
            Input::Device(d) => (d.generation, d.sampling_rate(fps)),
            #[cfg(feature = "bench")]
            Input::Control(_) => (1, 0),
        };
        let ticket = Ticket {
            sample_hz,
            codec,
            generation,
            fps,
            bitrate,
            refresh: false,
        };
        ticket.validate()?;
        let size = LIMIT
            + if matches!(input, Input::Device(_)) {
                super::vdd_client::PREFIX
            } else {
                0
            };
        let mut s = Self {
            input,
            #[cfg(feature = "bench")]
            pattern: None,
            ticket,
            buf: vec![0; size],
            expected: 0,
            clock: Clock::new()?,
        };
        ensure!(
            s.exchange(START)?.is_none(),
            "unexpected first VDD response"
        );
        Ok(s)
    }
    pub fn target(&self) -> Option<VddTarget> {
        match &self.input {
            Input::Device(d) => Some(d.target),
            #[cfg(feature = "bench")]
            Input::Control(_) => None,
        }
    }
    /// Timed VDD IOCTL in microseconds, split into dispatch, first
    /// lock, wait including reacquisition, remaining driver work and return.
    pub fn read_timing(&self) -> Option<[u32; 5]> {
        match &self.input {
            #[cfg(feature = "bench")]
            Input::Control(_) => None,
            Input::Device(d) => d.timing,
        }
    }
    fn exchange(&mut self, action: u32) -> Result<Option<Picture>> {
        let reply = match &mut self.input {
            #[cfg(feature = "bench")]
            Input::Control(c) => {
                let n = c.bridge.exchange(action, self.ticket, &mut self.buf)?;
                self.buf.get(..n).context("oversize VDD response")?
            }
            Input::Device(d) => d.exchange(action, self.ticket, &mut self.buf, &self.clock)?,
        };
        decode_reply(
            reply,
            self.ticket.generation,
            self.expected,
            self.ticket.codec,
        )
    }
    pub fn poll(&mut self, bitrate: u32, refresh: bool) -> Result<Option<VddFrame>> {
        #[cfg(feature = "bench")]
        if let Some(presenter) = &self.pattern {
            ensure!(
                presenter.active() && presenter.counts().occluded == 0,
                "VDD pattern stopped or occluded"
            );
        }
        self.ticket.bitrate = bitrate;
        self.ticket.refresh = refresh;
        self.ticket.validate()?;
        // Submit the request before drawing the next synthetic picture.
        let picture = self.exchange(READ)?;
        self.ticket.refresh = false;
        #[cfg(feature = "bench")]
        let picture = if let Input::Control(c) = &mut self.input {
            ensure!(picture.is_none(), "undrained synthetic packet");
            c.step(&self.clock)?;
            self.exchange(READ)?
        } else {
            picture
        };
        let Some(pic) = picture else { return Ok(None) };
        self.expected = self.expected.wrapping_add(1);
        let sampled = if pic.sampled == 0 {
            None
        } else {
            Some(
                self.clock
                    .captured(pic.sampled)
                    .context("invalid QPC timestamp")?,
            )
        };
        Ok(Some(VddFrame {
            data: pic.data,
            sampled,
            sampled_qpc: pic.sampled,
            encode: Duration::from_micros(u64::from(pic.encode_us)),
            capture: Duration::from_micros(u64::from(pic.capture_us)),
        }))
    }
}
impl Drop for VddSource {
    fn drop(&mut self) {
        let _ = self.exchange(STOP);
    }
}

#[cfg(all(test, feature = "bench"))]
#[test]
#[ignore = "requires NVIDIA hardware capable of all three formats"]
fn offscreen_direct_codecs() -> Result<()> {
    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
        for fps in [60, 120] {
            let mut src = VddSource::offscreen_codec(fps, 12_000_000, codec)?;
            // Feed the same synthetic BGRA frames directly to the Web
            // encoder as a control. Compare before RTP packetization.
            let Input::Control(c) = &src.input else {
                unreachable!()
            };
            let texture: ID3D11Texture2D = unsafe { c.chain.GetBuffer(0)? };
            let copy = c.gpu.surface(WIDTH, HEIGHT)?;
            let mut reference = BgraEncoder::web_codec(&copy.texture, fps, 12_000_000, codec)?;
            let mut identical = 0;
            let mut frames = 0;
            let mut times = Vec::new();
            for i in 0..48 {
                let refresh = i == 24;
                let bps = match i {
                    0..16 => 12_000_000,
                    16..32 => 5_000_000,
                    _ => 20_000_000,
                };
                if let Some(frame) = src.poll(bps, refresh)? {
                    crate::bitstream::validate_web(&frame.data, i == 0 || refresh, codec)?;
                    let Input::Control(c) = &src.input else {
                        unreachable!()
                    };
                    c.gpu.copy_surface(&copy, &texture)?;
                    reference.set_bitrate(bps)?;
                    if refresh {
                        reference.request_idr();
                    }
                    identical += usize::from(frame.data == reference.encode()?);
                    frames += 1;
                    times.push(frame.encode.as_micros());
                } else {
                    ensure!(i != 0 && !refresh, "keyframe not delivered");
                }
                if fps == 60 {
                    std::thread::sleep(Duration::from_millis(16));
                }
            }
            ensure!(frames == 48, "missing offscreen frames");
            times.sort_unstable();
            println!(
                "{codec:?} {fps} fps, {frames} frames, {identical} byte-identical, median {} us",
                times[24]
            );
        }
    }
    Ok(())
}
