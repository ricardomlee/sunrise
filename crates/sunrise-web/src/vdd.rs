//! Dedicated owner for the VDD receiver. The live producer is paced by
//! IddCx. Only the synthetic composition-chain producer uses our timer.
use crate::{
    controls::Target,
    media::FrameTiming,
    video::{Frame, Stats},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
use sunrise_media_engine::{CaptureClock, VddFrame, VddSource, VddTarget};
use tokio::sync::mpsc;
mod checks;
mod sampling;
pub mod split;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};

const FIRST_FRAME_MS: u32 = 80;

// A static desktop can stop presenting before NVENC is armed. Ask DWM
// for one small repaint, never synthetic input or a periodic redraw.
// Call only on an unlocked console with a dedicated output at (0, 0).
fn request_initial_repaint() {
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{RDW_ALLCHILDREN, RDW_INVALIDATE, RedrawWindow},
    };
    let area = RECT {
        left: 0,
        top: 0,
        right: 16,
        bottom: 16,
    };
    unsafe {
        let _ = RedrawWindow(None, Some(&area), None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}

// A display power transition can unassign the swap chain. Only request
// continuous display availability on a dedicated virtual-only desktop.
// The capture thread restores its previous state at the end of the lease.
struct DisplayRequest(windows::Win32::System::Power::EXECUTION_STATE);

impl DisplayRequest {
    fn start() -> Result<Self> {
        let old = unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
        };
        ensure!(old.0 != 0, "display request failed");
        Ok(Self(old))
    }

    // Continuous registration alone can leave an already-expired Windows
    // display idle timer pending. Reset it once per verified desktop lease,
    // without generating input or changing the power plan.
    fn reset_idle(&self) -> Result<()> {
        let ok = unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
        ensure!(ok.0 != 0, "display idle reset failed");
        Ok(())
    }
}
impl Drop for DisplayRequest {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadExecutionState(self.0 | ES_CONTINUOUS);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Native,
    Desktop,
    #[cfg(feature = "bench")]
    Pattern,
    #[cfg(feature = "bench")]
    Split,
    #[cfg(feature = "bench")]
    Game,
    #[cfg(feature = "bench")]
    Offscreen,
}

impl Kind {
    pub fn offscreen(self) -> bool {
        #[cfg(feature = "bench")]
        return self == Self::Offscreen;
        #[cfg(not(feature = "bench"))]
        false
    }
    pub fn game(self) -> bool {
        #[cfg(feature = "bench")]
        return self == Self::Game;
        #[cfg(not(feature = "bench"))]
        false
    }
    pub fn worker(self) -> bool {
        #[cfg(feature = "bench")]
        return matches!(self, Self::Game | Self::Split | Self::Desktop);
        #[cfg(not(feature = "bench"))]
        {
            self == Self::Desktop
        }
    }
}

enum Source {
    Device(Box<VddSource>),
    Worker(Box<split::Reader>),
}

// This registration belongs to the calling thread. HANDLE is !Send, so
// the guard cannot be moved to a different executor thread for teardown.
#[must_use]
pub struct MediaSchedule(Registration);

enum Registration {
    Games(windows::Win32::Foundation::HANDLE),
    Fallback(windows::Win32::System::Threading::THREAD_PRIORITY),
}

impl Drop for MediaSchedule {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::*;
        // SAFETY: created on this private thread, reverted exactly once.
        let result = unsafe {
            match self.0 {
                Registration::Games(handle) => AvRevertMmThreadCharacteristics(handle),
                Registration::Fallback(old) => SetThreadPriority(GetCurrentThread(), old),
            }
        };
        if let Err(e) = result {
            tracing::warn!("cannot restore media thread scheduling: {e}");
        }
    }
}

// Only call on private media threads. Let Windows allocate a bounded
// multimedia scheduling budget using its existing Games task settings.
pub fn schedule_media_thread() -> Option<MediaSchedule> {
    use windows::Win32::System::Threading::*;
    let mut index = 0;
    // SAFETY: static, null-terminated task name and a writable task index.
    match unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Games"), &mut index) } {
        Ok(handle) => return Some(MediaSchedule(Registration::Games(handle))),
        Err(e) => tracing::warn!("MMCSS Games unavailable, using thread priority: {e}"),
    }
    fallback_schedule()
}

fn fallback_schedule() -> Option<MediaSchedule> {
    use windows::Win32::System::Threading::*;
    // SAFETY: this private thread owns the pseudo-handle and the guard.
    let thread = unsafe { GetCurrentThread() };
    let old = THREAD_PRIORITY(unsafe { GetThreadPriority(thread) });
    // Also covers THREAD_PRIORITY_ERROR_RETURN (i32::MAX).
    if old.0 >= THREAD_PRIORITY_ABOVE_NORMAL.0 {
        return None;
    }
    if let Err(e) = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) } {
        tracing::warn!("keeping default media thread priority: {e}");
        return None;
    }
    Some(MediaSchedule(Registration::Fallback(old)))
}

// WTS can block on RPC. While NVENC is working, request one check
// for this picture. Only use that result if QPC proves both queries
// started after acquisition. Never carry a check across pictures.
struct SessionCheck {
    started: u64,
    session: u32,
    rpc_us: u32,
}

/// One helper per control lease. For every non-release action overlap the
/// two WTS queries, then check the current console and desktop.
/// No predicted or cached capture-side result may authorize control.
pub(super) struct InputChecks(checks::Checks<()>);

impl InputChecks {
    pub(super) fn start() -> Result<Self> {
        Ok(Self(checks::Checks::spawn(crate::session::check_protocol)?))
    }

    pub(super) fn position(&mut self, output: VddTarget) -> Result<(i32, i32)> {
        let (session, position) = self
            .0
            .verify_with(|| Ok((crate::session::active_session()?, output.position()?)))?;
        crate::session::still_ready(session)?;
        Ok(position)
    }
}

impl SessionCheck {
    fn covers(&self, acquired: u64, verified: u64) -> bool {
        // The driver and CaptureClock use 100 ns units. Reject anything
        // older than 4 ms, duplicates, and any clock inconsistency.
        acquired != 0
            && acquired < self.started
            && (self.started..=self.started.saturating_add(40_000)).contains(&verified)
    }
}

// Legacy VDDs expose a non-blocking, single-slot device read. Pace empty
// reads against the last *encoder completion*, not the time we received
// it. A short burst of IOCTLs near the next 120 Hz boundary avoids an
// extra Windows scheduler tick on the handoff. Never spin on an idle VDD.
#[derive(Default)]
struct DevicePacer {
    predicted: Option<Instant>,
    last_fast_work: Option<Duration>,
    pin: Option<ConsolePin>,
    retries: u8,
    checks: Option<checks::Checks>,
}

// The pin alone never authorizes a picture. For at most 32 ms from
// the start of a good WTS query we can verify the live console locally
// while the next WTS request is still pending or missed its prediction.
#[derive(Clone, Copy)]
struct ConsolePin {
    session: u32,
    started: u64,
}

impl ConsolePin {
    fn permits_local(self, acquired: u64, now: u64) -> bool {
        acquired > self.started && acquired <= now && now.saturating_sub(self.started) < 320_000
    }
}

impl DevicePacer {
    const READ_MARGIN: Duration = Duration::from_micros(650);

    fn observe(&mut self, picture: &VddFrame, fps: u32, waiting: bool) {
        let work = picture.capture + picture.encode;
        // The blocking read can span two driver waits at 60 fps. Predict
        // against the acquisition time, never against an empty response.
        let interval = match (fps, waiting) {
            (120, _) => Some(Duration::from_nanos(8_333_333)),
            (60, true) => Some(Duration::from_nanos(16_666_667)),
            _ => None,
        };
        let anchor = picture.sampled.zip(interval);
        // A delayed encode can outlive the prediction budget.
        // With a posted read only the WTS helper depends on the estimate.
        // Carry one normal duration across an isolated slow encode, always
        // anchored to the new acquisition. Never reuse a session result.
        let budget = Duration::from_millis(if fps == 60 { 4 } else { 3 });
        let fast = (anchor.is_some() && work <= budget).then_some(work);
        let estimate = fast.or(self.last_fast_work);
        self.last_fast_work = if waiting { fast } else { None };
        self.predicted = anchor
            .zip(if waiting { estimate } else { fast })
            .and_then(|((t, interval), duration)| t.checked_add(duration + interval));
        self.retries = 12;
    }

    fn too_early(&self, now: Instant) -> bool {
        self.predicted
            .is_some_and(|due| due.saturating_duration_since(now) > Self::READ_MARGIN)
    }

    fn checks(&mut self) -> Result<&mut checks::Checks> {
        Ok(match &mut self.checks {
            Some(checks) => checks,
            slot @ None => slot.insert(checks::Checks::start()?),
        })
    }

    fn before_read(&mut self, refresh: bool, waiting: bool) -> Result<()> {
        if waiting {
            // Get the request into UMDF while the next surface is still
            // pending. Only the helper sleeps until the estimated encode.
            let now = Instant::now();
            if !refresh && let Some(delay) = self.check_in(now) {
                // Allow another 200 us for the helper's timer wake on
                // longer encodes. Never advance a short encode's check
                // into the previous frame or move the device read.
                let advance = self.last_fast_work.map_or(Duration::ZERO, |work| {
                    work.saturating_sub(Duration::from_micros(2100))
                        .min(Duration::from_micros(200))
                });
                self.checks()?
                    .begin_at(now + delay.saturating_sub(advance))?;
            }
            return Ok(());
        }
        // Each legacy poll makes a round trip through UMDF. Avoid early
        // requests unless a refresh or slow encode invalidated the estimate.
        while !refresh && self.too_early(Instant::now()) {
            self.idle()?;
        }
        Ok(())
    }

    fn delay(&mut self, now: Instant) -> Duration {
        if let Some(due) = self.predicted {
            let lead = due.saturating_duration_since(now);
            // Starting the short retry burst too early exhausts it before
            // NVENC finishes. Sleep through the predictable part, then
            // keep the first empty read from costing a full millisecond.
            let margin = Self::READ_MARGIN;
            if lead > margin {
                return (lead - margin).min(Duration::from_millis(4));
            }
            if now.saturating_duration_since(due) < Duration::from_millis(2) {
                if self.retries > 0 {
                    self.retries -= 1;
                    return Duration::ZERO;
                }
                return Duration::from_micros(200);
            }
        }
        Duration::from_millis(1)
    }

    fn check_in(&self, now: Instant) -> Option<Duration> {
        let lead = self.predicted?.checked_duration_since(now)?;
        if self.checks.as_ref().is_some_and(checks::Checks::pending)
            // The helper no longer holds up the device read. Even a
            // partial overlap avoids issuing both RPCs after pickup.
            || lead < Duration::from_micros(200)
        {
            return None;
        }
        // Aim inside the encode interval. A late wake prioritizes the read.
        Some(lead.saturating_sub(Duration::from_micros(1600)))
    }

    fn idle(&mut self) -> Result<()> {
        let now = Instant::now();
        let delay = match self.check_in(now) {
            Some(d) if d.is_zero() => {
                self.checks()?.begin()?;
                self.delay(Instant::now())
            }
            Some(d) => d.min(Duration::from_millis(4)),
            None => self.delay(now),
        };
        if delay.is_zero() {
            thread::yield_now();
        } else {
            thread::sleep(delay);
        }
        Ok(())
    }

    fn take_check(&mut self) -> Result<Option<SessionCheck>> {
        match &mut self.checks {
            Some(checks) => checks.take(),
            None => Ok(None),
        }
    }

    fn received(
        &mut self,
        picture: &VddFrame,
        fps: u32,
        waiting: bool,
        clock: &CaptureClock,
    ) -> Result<CheckTiming> {
        self.observe(picture, fps, waiting);
        self.verify(picture.sampled_qpc, waiting && fps == 120, clock)
    }

    fn verify(&mut self, acquired: u64, posted: bool, clock: &CaptureClock) -> Result<CheckTiming> {
        let now = clock.now();
        let pin = self
            .pin
            .filter(|p| posted && p.permits_local(acquired, now));
        // Never overwrite, cancel or ignore a pending WTS query. Even
        // late failures stop delivery. First frames, heartbeats, older
        // drivers and expired pins always take the strict WTS path.
        let check = match (&mut self.checks, pin) {
            (Some(checks), Some(_)) => checks.poll()?,
            _ => self.take_check()?,
        };
        let verified = clock.now();
        let mut timing = CheckTiming {
            verified,
            session: 0,
            rpc_us: check.as_ref().map_or(0, |c| c.rpc_us),
            used: false,
            local: false,
        };
        if let Some(c) = &check
            && let Some(p) = self.pin
        {
            ensure!(c.session == p.session, "WTS session changed");
        }
        if let Some(c) = check.filter(|c| c.covers(acquired, verified)) {
            crate::session::still_ready(c.session)?;
            timing.used = true;
            timing.session = c.session;
            self.pin = Some(ConsolePin {
                session: c.session,
                started: c.started,
            });
        } else {
            if let Some(p) = pin {
                crate::session::verify_local(p.session)?;
                // Check for an error that arrived during the local check.
                // Such a reply never renews the pin.
                if let Some(checks) = &mut self.checks
                    && let Some(c) = checks.poll()?
                {
                    ensure!(c.session == p.session, "WTS session changed");
                    timing.rpc_us = c.rpc_us;
                }
                if p.permits_local(acquired, clock.now()) {
                    timing.session = p.session;
                    timing.local = true;
                    return Ok(timing);
                }
                if let Some(c) = self.take_check()? {
                    ensure!(c.session == p.session, "WTS session changed");
                }
            }
            let started = clock.now();
            let session = crate::session::console_session()?;
            if let Some(p) = self.pin {
                ensure!(session == p.session, "console session changed");
            }
            crate::session::still_ready(session)?;
            self.pin = Some(ConsolePin { session, started });
            timing.session = session;
        }
        Ok(timing)
    }
}

struct CheckTiming {
    verified: u64,
    session: u32,
    rpc_us: u32,
    used: bool,
    local: bool,
}

impl Source {
    fn start(kind: Kind, fps: u32, bps: u32, codec: sunrise_types::VideoCodec) -> Result<Self> {
        if !kind.offscreen() {
            crate::session::ready()?;
        }
        let source = match kind {
            Kind::Native => VddSource::open(fps, bps)?,
            #[cfg(feature = "bench")]
            Kind::Pattern => VddSource::pattern(fps, bps)?,
            #[cfg(feature = "bench")]
            Kind::Offscreen => VddSource::offscreen(fps, bps)?,
            _ => {
                return Ok(Self::Worker(Box::new(split::Reader::open(
                    fps,
                    bps,
                    kind == Kind::Desktop,
                    codec,
                )?)));
            }
        };
        Ok(Self::Device(Box::new(source)))
    }
    fn target(&self) -> Option<VddTarget> {
        match self {
            Self::Device(device) => device.target(),
            Self::Worker(reader) => reader.output,
        }
    }
    fn poll(&mut self, bps: u32, refresh: bool) -> Result<Option<VddFrame>> {
        match self {
            Self::Device(device) => device.poll(bps, refresh),
            Self::Worker(reader) => reader.read_frame(bps, refresh),
        }
    }
}

pub fn produce(
    stats: &Stats,
    tx: &mpsc::Sender<Result<Frame>>,
    kind: Kind,
    fps: u32,
    bitrate: u32,
    negotiated: Option<VddTarget>,
    codec: sunrise_types::VideoCodec,
) -> Result<()> {
    let offscreen = kind.offscreen();
    let _schedule = if offscreen {
        None
    } else {
        schedule_media_thread()
    };
    // Only a verified display determines the extraction rate. Preserve
    // the requested rate across a game modeset and recompute on each OPEN.
    let expected = if kind == Kind::Native {
        Some(VddSource::checked_target()?)
    } else {
        negotiated
    };
    // 0.3.0.4 selects raw textures before NVENC. Only older devices
    // need the single-slot compatibility timer and bitrate compensation.
    let mut sampling = expected
        .and_then(|out| sampling::Sampler::new(out.mode(), fps))
        .filter(|_| match kind {
            Kind::Desktop => !split::device_paces(),
            Kind::Native => !VddSource::supports_pacing(),
            #[cfg(feature = "bench")]
            _ => false,
        });
    let device_fps = if sampling.is_some() { 120 } else { fps };
    let encoder_bps = |bps| sampling::encoder_bps(bps, device_fps, fps);
    let mut source = Source::start(kind, device_fps, encoder_bps(bitrate), codec)?;
    let clock = CaptureClock::new()?;
    let mut pacer = DevicePacer::default();
    let target = source.target();
    let _display_request = target
        .filter(|output| output.is_only_output())
        .map(|_| DisplayRequest::start())
        .transpose()?;
    if let Some(output) = target {
        output.position()?;
        ensure!(
            expected.is_none_or(|t| t == output),
            "VDD changed after selection"
        );
        stats.set_display(Some(Target::Vdd(output)))?;
    }
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut next = Instant::now();
    let mut verify = next;
    let mut last = next;
    let mut awaiting_first = kind == Kind::Native;
    while !tx.is_closed() {
        // During a confirmed local viewer pause, slow admission before the
        // encoder. Keep reading every 400 ms so the driver and split worker
        // stay live. Their one encoded reference is never discarded.
        if stats.clock_hold.load(Ordering::Relaxed)
            && !stats.request_idr.load(Ordering::Relaxed)
            && last.elapsed() < Duration::from_millis(400)
        {
            thread::sleep(Duration::from_millis(2));
            if offscreen {
                next = Instant::now();
            }
            continue;
        }
        if offscreen {
            thread::sleep(next.saturating_duration_since(Instant::now()));
            let now = Instant::now();
            // Preserve phase through small overruns. Never queue a burst
            // of missed synthetic ticks after a long interruption.
            next = (next + interval).max(now + interval / 2);
        }
        if tx.is_closed() {
            break;
        }
        if let Some(output) = target
            && Instant::now() >= verify
        {
            crate::session::ready()?;
            output.position()?;
            verify = Instant::now() + Duration::from_millis(500);
        }
        ensure!(
            last.elapsed() < Duration::from_secs(4),
            "VDD stopped producing pictures"
        );
        // A late synchronous NVENC completion can land just after the
        // synthetic deadline. Give the RTC thread one handoff opportunity
        // before skipping a whole tick. Never build an extra frame queue.
        if offscreen && tx.capacity() == 0 && last.elapsed() < Duration::from_micros(250) {
            thread::sleep(Duration::from_micros(100));
        }
        if tx.capacity() == 0 {
            if offscreen {
                stats.meter.skip();
            } else {
                // Polling a full sender while the device owns its own
                // cadence is not evidence of a skipped display frame.
                thread::sleep(Duration::from_micros(250));
            }
            continue;
        }
        if let Some(sample) = &sampling
            && !stats.request_idr.load(Ordering::Acquire)
            && let Some(delay) = sample.wait(Instant::now())
        {
            thread::sleep(delay);
            if tx.is_closed() {
                break;
            }
        }
        let bps = stats.bitrate.load(Ordering::Relaxed);
        let refresh = stats.request_idr.swap(false, Ordering::Relaxed);
        let waiting = matches!(&source, Source::Device(d) if d.read_timing().is_some());
        pacer.before_read(refresh, waiting)?;
        let Some(pic) = source.poll(encoder_bps(bps), refresh)? else {
            if kind == Kind::Desktop {
                // An empty desktop transaction ends this lease. Drop the
                // reader before reopening, never queue another read behind it.
                anyhow::bail!("IddCx lease lost its picture");
            }
            if awaiting_first && last.elapsed() >= Duration::from_millis(FIRST_FRAME_MS.into()) {
                awaiting_first = false;
                crate::session::ready()?;
                if let Some(output) = target
                    && output.is_only_output()
                    && output.position()? == (0, 0)
                {
                    request_initial_repaint();
                }
            }
            if !offscreen && !waiting {
                pacer.idle()?;
            }
            continue;
        };
        awaiting_first = false;
        last = Instant::now();
        if let Some(sample) = &mut sampling {
            sample.received(last, pic.sampled, refresh);
        }
        // Split readers do their own per-frame checks on both sides
        // of the pipe. In-process capture performs them here.
        if !kind.worker() && !kind.offscreen() {
            pacer.received(&pic, device_fps, waiting, &clock)?;
        }
        let ready = pic
            .sampled
            .and_then(|at| at.checked_add(pic.capture + pic.encode))
            .unwrap_or(last);
        ensure!(ready <= last, "VDD timing ahead of delivery");
        let timing = FrameTiming {
            backend: if offscreen { "vdd-control" } else { "iddcx" },
            sampled: pic.sampled,
            capture: pic.sampled.map(|_| pic.capture),
            encode: Some(pic.encode),
        };
        let size = u64::try_from(pic.data.len()).context("invalid VDD frame size")?;
        if tx
            .blocking_send(Ok(Frame {
                data: pic.data,
                timing,
                ready,
            }))
            .is_err()
        {
            break;
        }
        stats.bytes.fetch_add(size, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_restores_the_worker_between_streams() {
        thread::spawn(|| {
            use windows::Win32::System::Threading::*;
            let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let initial = priority();
            for _ in 0..2 {
                let guard = fallback_schedule();
                assert_eq!(priority(), initial.max(THREAD_PRIORITY_ABOVE_NORMAL.0));
                assert!(fallback_schedule().is_none());
                drop(guard);
                assert_eq!(priority(), initial);
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn only_new_acquisitions_inside_a_bounded_console_pin_can_use_local_validation() {
        let pin = ConsolePin {
            session: 1,
            started: 90,
        };
        assert!(pin.permits_local(91, 320089));
        assert!(!pin.permits_local(91, 320090));
        assert!(!pin.permits_local(0, 180));
        assert!(!pin.permits_local(90, 180));
        assert!(!pin.permits_local(181, 180));
        assert!(!pin.permits_local(91, 89));
    }

    #[test]
    fn session_check_is_bound_to_an_acquired_picture() {
        let check = SessionCheck {
            started: 300,
            session: 1,
            rpc_us: 0,
        };
        assert!(check.covers(299, 301));
        assert!(check.covers(299, 40_300));
        assert!(!check.covers(0, 301));
        assert!(!check.covers(300, 301));
        assert!(!check.covers(301, 302));
        assert!(!check.covers(299, 299));
        assert!(!check.covers(299, 40_301));
    }

    #[test]
    fn only_attempt_wts_during_predicted_encode() {
        let now = Instant::now();
        let mut p = DevicePacer::default();
        assert_eq!(p.check_in(now), None);
        p.predicted = Some(now + Duration::from_millis(3));
        assert_eq!(p.check_in(now), Some(Duration::from_micros(1400)));
        let due = now + Duration::from_micros(1500);
        assert_eq!(p.check_in(due), Some(Duration::ZERO));
        assert_eq!(
            p.check_in(now + Duration::from_micros(2100)),
            Some(Duration::ZERO)
        );
        assert_eq!(p.check_in(now + Duration::from_micros(2850)), None);
        assert_eq!(p.check_in(now + Duration::from_millis(4)), None);
    }

    #[test]
    fn posted_read_predicts_one_slow_encode_without_extending_its_delay() {
        let now = Instant::now();
        let mut p = DevicePacer::default();
        let mut pic = VddFrame {
            data: vec![],
            sampled: Some(now),
            sampled_qpc: 1,
            capture: Duration::from_micros(20),
            encode: Duration::from_micros(2280),
        };
        let next = now + Duration::from_millis(8);
        p.observe(&pic, 120, true);
        pic.sampled = Some(next);
        pic.encode = Duration::from_micros(3034);
        p.observe(&pic, 120, true);
        assert_eq!(p.check_in(next), Some(Duration::from_nanos(9_033_333)));
        p.observe(&pic, 120, true);
        assert!(p.predicted.is_none());
        for (fps, sampled, waiting) in [
            (60, Some(next), false),
            (120, None, true),
            (120, Some(next), false),
        ] {
            pic.sampled = Some(now);
            pic.encode = Duration::from_millis(2);
            p.observe(&pic, 120, true);
            pic.sampled = sampled;
            pic.encode = Duration::from_millis(4);
            p.observe(&pic, fps, waiting);
            assert!(p.predicted.is_none());
            assert!(p.last_fast_work.is_none());
        }
    }

    #[test]
    fn posted_sixty_uses_the_whole_frame_period() {
        let now = Instant::now();
        let mut p = DevicePacer::default();
        let mut pic = VddFrame {
            data: vec![],
            sampled: Some(now),
            sampled_qpc: 1,
            capture: Duration::ZERO,
            encode: Duration::from_micros(3400),
        };
        p.observe(&pic, 60, true);
        assert_eq!(p.predicted, Some(now + Duration::from_nanos(20_066_667)));
        assert_eq!(
            p.check_in(now + Duration::from_millis(12)),
            Some(Duration::from_nanos(6_466_667))
        );
        pic.sampled = None;
        p.observe(&pic, 60, true);
        assert!(p.predicted.is_none());
        pic.sampled = Some(now);
        p.observe(&pic, 60, false);
        assert!(p.predicted.is_none());
    }

    #[test]
    fn a_late_or_idle_sample_cannot_keep_a_prediction_alive() -> Result<()> {
        let mut p = DevicePacer::default();
        let mut pic = VddFrame {
            data: vec![],
            sampled: Some(Instant::now() - Duration::from_millis(30)),
            sampled_qpc: 1,
            capture: Duration::ZERO,
            encode: Duration::from_millis(2),
        };
        p.observe(&pic, 120, true);
        p.before_read(false, true)?;
        assert!(p.take_check()?.is_none());
        pic.sampled = None;
        pic.sampled_qpc = 0;
        p.observe(&pic, 120, true);
        assert!(p.last_fast_work.is_none());
        pic.sampled = Some(Instant::now());
        pic.sampled_qpc = 2;
        pic.encode = Duration::from_millis(5);
        p.observe(&pic, 120, true);
        assert!(p.predicted.is_none());
        pic.encode = Duration::from_millis(2);
        p.observe(&pic, 120, true);
        p.before_read(true, true)?;
        assert!(p.take_check()?.is_none());
        Ok(())
    }

    #[test]
    fn bounded_vdd_reads_are_only_for_fresh_120hz_pictures() {
        let now = Instant::now();
        let mut p = DevicePacer::default();
        let mut pic = VddFrame {
            data: vec![],
            sampled: Some(now),
            sampled_qpc: 1,
            capture: Duration::ZERO,
            encode: Duration::from_millis(2),
        };
        assert!(!p.delay(now).is_zero());
        p.observe(&pic, 120, false);
        // All offsets below are relative to the previous bitstream.
        let now = now + pic.capture + pic.encode;
        assert!(p.too_early(now + Duration::from_millis(7)));
        assert!(!p.too_early(now + Duration::from_micros(7700)));
        assert_eq!(p.delay(now), Duration::from_millis(4));
        assert_eq!(
            p.delay(now + Duration::from_millis(7)),
            Duration::from_nanos(683_333)
        );
        for _ in 0..12 {
            assert!(p.delay(now + Duration::from_millis(9)).is_zero());
        }
        assert_eq!(
            p.delay(now + Duration::from_millis(9)),
            Duration::from_micros(200)
        );
        assert_eq!(
            p.delay(now + Duration::from_millis(11)),
            Duration::from_millis(1)
        );
        p.observe(&pic, 120, false);
        assert!(!p.delay(now + Duration::from_millis(12)).is_zero());
        p.observe(&pic, 60, false);
        assert!(!p.too_early(now));
        assert!(!p.delay(now + Duration::from_millis(9)).is_zero());
        pic.encode = Duration::from_millis(5);
        p.observe(&pic, 120, false);
        assert!(!p.too_early(now));
        pic.encode = Duration::from_millis(2);
        pic.sampled = None;
        p.observe(&pic, 120, false);
        assert!(!p.too_early(now));
        assert!(!p.delay(now + Duration::from_millis(9)).is_zero());
    }
}
