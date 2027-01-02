//! Two-process local IddCx capture. The device owner never opens
//! a network listener. It only sends the selected source's encoded pictures
//! to the specified instance of this executable in this console session.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{Condvar, Mutex, MutexGuard, OnceLock},
    thread,
    time::{Duration, Instant},
};
use sunrise_media_engine::{CaptureClock, VddFrame, VddSource, VddTarget};
use sunrise_types::VideoCodec;
use windows::{
    Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, GENERIC_READ,
            GENERIC_WRITE, HANDLE,
        },
        Storage::FileSystem::*,
        System::{Pipes::*, RemoteDesktop::ProcessIdToSessionId, Threading::*},
    },
    core::{HSTRING, PWSTR},
};

const MAX: usize = 256 * 1024;
const OPEN: u32 = 1;
const NEXT: u32 = 2;
const REFRESH: u32 = 3;
const CLOSE: u32 = 4;
// Authenticated desktop only. Hold the display request and return its
// identity without opening the driver's direct producer.
const PIN_DISPLAY: u32 = 5;
const SELECT_MODE: u32 = 6;
mod mode;
mod watchdog;
pub(crate) use mode::select_mode;
const MAGIC: [u8; 4] = *b"VD04";
// Game handshakes also identify the process selected by the local operator.
const GAME_MAGIC: [u8; 4] = *b"VG05";
const PACED_MAGIC: [u8; 4] = *b"VS06";
const DESKTOP_MAGIC: [u8; 4] = *b"VS05";
const H264_ONLY_MAGIC: [u8; 4] = *b"VH05";
// A replacement worker probes again. This hint only avoids negotiating
// an unsupported codec. Each encoder OPEN still requires a tagged reply.
type Capability = tokio::sync::watch::Sender<Option<[u8; 4]>>;
static DIRECT_CODECS: std::sync::LazyLock<Capability> =
    std::sync::LazyLock::new(|| Capability::new(None));

async fn wait_for_codecs(state: &Capability) -> bool {
    // Unknown while the worker is starting. A slow handshake must not be
    // mistaken for a legacy driver. Already-known capabilities never wait.
    let mut receiver = state.subscribe();
    matches!(
        tokio::time::timeout(
            Duration::from_millis(1200),
            receiver.wait_for(Option::is_some)
        ).await,
        Ok(Ok(ready)) if matches!(*ready, Some(DESKTOP_MAGIC | PACED_MAGIC))
    )
}

pub(super) fn device_paces() -> bool {
    *DIRECT_CODECS.borrow() == Some(PACED_MAGIC)
}

pub(crate) async fn direct_codecs() -> bool {
    wait_for_codecs(&DIRECT_CODECS).await
}

// The original 36 bytes followed by thirteen u32 timing fields. Both
// endpoints verify the same executable and agree on this version first.
const HEADER: usize = 36 + 13 * 4;
// An all-zero header marks a missed desktop picture.
// Normal static repeats still arrive every 250 ms.
const NO_PICTURE: [u8; HEADER] = [0; HEADER];

fn device_not_ready(e: &anyhow::Error) -> bool {
    e.downcast_ref::<windows::core::Error>()
        .is_some_and(|err| err.code() == windows::Win32::Foundation::ERROR_NOT_READY.to_hresult())
}

fn micros(begin: u64, end: u64) -> u32 {
    (end.saturating_sub(begin) / 10).min(u64::from(u32::MAX)) as u32
}
struct Link {
    available: Condvar,
    pipe: Mutex<Channel>,
    picture: OwnedHandle,
    _game: Option<Game>,
}
// All state, including handshake and resynchronization, is protected by
// the same exclusive lock as OPEN through CLOSE. Never parse a late reply
// as a new lease or reuse the previous worker's picture event.
struct Channel {
    file: File,
    ready: bool,
    pending: bool,
}
impl std::ops::Deref for Channel {
    type Target = File;
    fn deref(&self) -> &File {
        &self.file
    }
}
impl std::ops::DerefMut for Channel {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.file
    }
}

impl Link {
    fn acquire(&self) -> Result<MutexGuard<'_, Channel>> {
        let file = self
            .pipe
            .lock()
            .map_err(|_| anyhow::anyhow!("capture pipe failed"))?;
        // The supervisor can replace a dead owner while capture is waiting.
        // Wake as soon as its handshake succeeds, not on the next backoff tick.
        let file = if !file.ready || file.pending {
            self.available
                .wait_timeout_while(file, Duration::from_millis(750), |c| !c.ready || c.pending)
                .map_err(|_| anyhow::anyhow!("capture pipe failed"))?
                .0
        } else {
            file
        };
        ensure!(
            file.ready && !file.pending,
            "waiting for desktop capture worker"
        );
        Ok(file)
    }

    fn listen(&self) {
        loop {
            let mut idle_ms = 50;
            if let Ok(mut channel) = self.pipe.try_lock() {
                let h = HANDLE(channel.as_raw_handle());
                let connected = channel.ready && !channel.pending && pipe_alive(h);
                if !connected {
                    if channel.ready {
                        tracing::warn!("capture worker disconnected, awaiting replacement");
                        DIRECT_CODECS.send_replace(None);
                        channel.ready = false;
                        channel.pending = false;
                        unsafe {
                            let _ = DisconnectNamedPipe(h);
                        }
                    }
                    match accept_desktop(&mut channel.file, HANDLE(self.picture.as_raw_handle())) {
                        Ok(false) => idle_ms = 15,
                        Ok(true) => {
                            channel.ready = true;
                            self.available.notify_all();
                            tracing::info!("desktop capture worker ready");
                        }
                        Err(err) => {
                            tracing::warn!("capture handshake failed: {err:#}");
                            unsafe {
                                let _ = DisconnectNamedPipe(h);
                            }
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(idle_ms));
        }
    }
}

fn pipe_alive(h: HANDLE) -> bool {
    unsafe { PeekNamedPipe(h, None, 0, None, None, None).is_ok() }
}

fn accept_desktop(file: &mut File, signal: HANDLE) -> Result<bool> {
    let h = HANDLE(file.as_raw_handle());
    match unsafe { ConnectNamedPipe(h, None) } {
        // A nonblocking pipe can also report success on entering listen state.
        Ok(()) if !pipe_alive(h) => return Ok(false),
        Ok(()) => (),
        Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => return Ok(false),
        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => (),
        Err(e) => return Err(e.into()),
    }
    let mut pid = 0;
    unsafe { GetNamedPipeClientProcessId(h, &mut pid)? };
    let _owner = peer(pid)?;
    let mut magic = [0; 4];
    ensure!(
        read(file, &mut magic, Instant::now() + Duration::from_secs(2))?
            && matches!(magic, PACED_MAGIC | DESKTOP_MAGIC | H264_ONLY_MAGIC),
        "invalid desktop worker"
    );
    unsafe {
        ResetEvent(signal)?;
    }
    DIRECT_CODECS.send_replace(Some(magic));
    Ok(true)
}

static LINK: OnceLock<Link> = OnceLock::new();

fn signal_name(pid: u32) -> HSTRING {
    HSTRING::from(format!(r"Local\Sunrise-IddCx-Picture-{pid}"))
}

fn profile_rate(fps: u32) -> Result<u32> {
    match fps {
        60 => Ok(24_000_000),
        120 => Ok(45_000_000),
        _ => bail!("bad test cadence"),
    }
}

// Only the desktop OPEN includes a budget. Low byte is fps, middle
// 16 bits are kbit/s, high byte is the immutable codec. NEXT and REFRESH still carry full bit/s.
fn open_profile(value: u32, desktop: bool) -> Result<(u32, u32, VideoCodec)> {
    if !desktop {
        return Ok((value, profile_rate(value)?, VideoCodec::H264));
    }
    let fps = value & 255;
    let max = profile_rate(fps)?;
    let codec = VideoCodec::from_wire_id(value >> 24).context("invalid desktop codec")?;
    let kbps = (value >> 8) & 0xffff;
    ensure!(
        (2000..=max / 1000).contains(&kbps),
        "invalid desktop budget"
    );
    Ok((fps, kbps * 1000, codec))
}

fn name(pid: u32) -> HSTRING {
    HSTRING::from(format!(r"\\.\pipe\Sunrise-Desktop-Capture-{pid}"))
}

pub(crate) fn peer(pid: u32) -> Result<OwnedHandle> {
    ensure!(pid > 0 && pid != std::process::id(), "invalid peer");
    let mut session = u32::MAX;
    let mut buf = vec![0u16; 32768];
    let mut size = buf.len() as u32;
    // The open process reference pins the identity during connection.
    unsafe {
        ProcessIdToSessionId(pid, &mut session)?;
        ensure!(
            session == crate::session::console_session()?,
            "another console"
        );
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let owner = OwnedHandle::from_raw_handle(h.0);
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size)?;
        let path = std::path::PathBuf::from(String::from_utf16(&buf[..size as usize])?);
        ensure!(
            path == std::env::current_exe()?,
            "different worker executable"
        );
        Ok(owner)
    }
}

pub(crate) fn read(file: &mut File, data: &mut [u8], until: Instant) -> Result<bool> {
    receive_idle(file, data, Some(until), || Duration::from_millis(25))
}

fn receive_idle(
    file: &mut File,
    mut data: &mut [u8],
    mut until: Option<Instant>,
    mut on_idle: impl FnMut() -> Duration,
) -> Result<bool> {
    while !data.is_empty() {
        ensure!(
            until.is_none_or(|t| Instant::now() < t),
            "local IddCx pipe deadline"
        );
        let mut available = 0;
        if let Err(e) = unsafe {
            PeekNamedPipe(
                HANDLE(file.as_raw_handle()),
                None,
                0,
                None,
                Some(&mut available),
                None,
            )
        } {
            if e.code() == ERROR_BROKEN_PIPE.to_hresult() {
                return Ok(false);
            }
            return Err(e).context("inspect local pipe");
        }
        if available == 0 {
            thread::sleep(if until.is_none() {
                on_idle()
            } else {
                Duration::from_micros(250)
            });
            continue;
        }
        until.get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
        let n = file.read(data)?;
        ensure!(n > 0, "pipe closed during message");
        data = &mut data[n..];
    }
    Ok(true)
}

pub fn prepare(game: bool, desktop: bool) -> Result<()> {
    ensure!(!(desktop && game), "ambiguous desktop request");
    // Auto-reset, one outstanding read. Signal only after the complete
    // frame has been written. This removes the receiver's polling delay.
    let picture = unsafe {
        let h = CreateEventW(None, false, false, &signal_name(std::process::id()))?;
        let status = windows::Win32::Foundation::GetLastError();
        let owned = OwnedHandle::from_raw_handle(h.0);
        ensure!(
            status != windows::Win32::Foundation::ERROR_ALREADY_EXISTS,
            "duplicate frame signal"
        );
        owned
    };
    // One local server only. An existing name is always an error.
    let h = unsafe {
        CreateNamedPipeW(
            &name(std::process::id()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT,
            1,
            4096,
            (2 * MAX) as u32,
            0,
            None,
        )
    };
    ensure!(!h.is_invalid(), "cannot create local capture pipe");
    let mut file = unsafe { File::from_raw_handle(h.0) };
    eprintln!(
        "Waiting for local capture worker. Host PID {}",
        std::process::id()
    );
    if desktop {
        // Publish the listener independently of worker availability. The
        // input broker and authenticated web service have their own lifetimes.
        ensure!(
            LINK.set(Link {
                available: Condvar::new(),
                pipe: Mutex::new(Channel {
                    file,
                    ready: false,
                    pending: false
                }),
                picture,
                _game: None,
            })
            .is_ok(),
            "duplicate desktop worker"
        );
        thread::Builder::new()
            .name("sunrise-capture-link".into())
            .spawn(|| LINK.get().unwrap().listen())?;
        return Ok(());
    }
    let until = Instant::now() + Duration::from_secs(35);
    loop {
        ensure!(Instant::now() < until, "no local IddCx worker");
        match unsafe { ConnectNamedPipe(h, None) } {
            Ok(()) => break,
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
            Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e).context(
                "accept capture worker (if the worker exited during startup, check vdd-status and confirm the console display is awake)"
            ),
        }
    }
    let mut pid = 0;
    unsafe { GetNamedPipeClientProcessId(h, &mut pid).context("capture worker PID")? };
    let _owner = peer(pid)?;
    let mut handshake = [0; 4];
    ensure!(
        read(&mut file, &mut handshake, until)?
            && handshake == if game { GAME_MAGIC } else { MAGIC },
        "IddCx preflight failed (check vdd-status and confirm the console display is awake)"
    );
    let pinned = if game {
        let mut bytes = [0; 4];
        ensure!(read(&mut file, &mut bytes, until)?, "missing game identity");
        Some(Game::pin(u32::from_le_bytes(bytes))?)
    } else {
        None
    };
    ensure!(
        LINK.set(Link {
            available: Condvar::new(),
            pipe: Mutex::new(Channel {
                file,
                ready: true,
                pending: false
            }),
            picture,
            _game: pinned,
        })
        .is_ok(),
        "duplicate IddCx test"
    );
    Ok(())
}

fn request(f: &mut File, op: u32, value: u32) -> Result<()> {
    let word = (op as u64) | ((value as u64) << 32);
    f.write_all(&word.to_le_bytes())?;
    Ok(())
}

pub struct Reader {
    pub(crate) output: Option<VddTarget>,
    first_desktop_frame: bool,
    fps: u32,
    file: MutexGuard<'static, Channel>,
    picture: &'static OwnedHandle,
    clock: CaptureClock,
    preflight: super::DevicePacer,
    last_sample: u64,
    #[cfg(feature = "bench")]
    timing: Option<std::io::BufWriter<File>>,
}

// Same lease order as the sender trace. Only the unprivileged host
// writes diagnostics, in relative microseconds. No system QPC values.
#[cfg(feature = "bench")]
fn trace_handoff() -> Option<std::io::BufWriter<File>> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT_ID: AtomicU32 = AtomicU32::new(0);
    let dir = crate::benchmark::config().trace.as_ref()?;
    let i = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut out =
        std::io::BufWriter::new(File::create_new(dir.join(format!("handoff-{i}.csv"))).ok()?);
    writeln!(out, "bytes,encode_us,pickup_us,validation_us,ipc_us,wts_us,join_us,session_us,window_us,max_read_us,empty_reads,used_check,display_us,request_us,dispatch_us,lock_us,wait_us,driver_us,return_us,preflight_us,used_preflight,device_local,host_local").ok()?;
    Some(out)
}
impl Reader {
    pub fn open(fps: u32, bps: u32, desktop: bool, codec: VideoCodec) -> Result<Self> {
        // Only desktop OPEN includes the initial budget. Apply it to the
        // first keyframe as well. A new codec requires a new OPEN.
        let value = if desktop {
            fps | ((bps / 1000) << 8) | (codec.wire_id() << 24)
        } else {
            fps
        };
        Self::acquire(OPEN, value, desktop, fps)
    }
    pub fn pin_desktop() -> Result<Self> {
        Self::acquire(PIN_DISPLAY, 0, true, 0)
    }
    fn acquire(op: u32, value: u32, desktop: bool, fps: u32) -> Result<Self> {
        let link = LINK.get().context("missing worker")?;
        let mut file = link.acquire()?;
        let clock = CaptureClock::new()?;
        file.pending = desktop;
        request(&mut file, op, value)?;
        let mut reader = Self {
            output: None,
            first_desktop_frame: desktop,
            fps,
            file,
            clock,
            preflight: super::DevicePacer::default(),
            last_sample: 0,
            picture: &link.picture,
            #[cfg(feature = "bench")]
            timing: trace_handoff(),
        };
        if desktop {
            // Only the authenticated local worker can supply this identity.
            // Resolve it again here before allowing desktop input.
            let mut fields = [0u32; 3];
            let until = Instant::now() + Duration::from_secs(7);
            for value in &mut fields {
                let mut bytes = [0; 4];
                ensure!(
                    read(&mut reader.file, &mut bytes, until)?,
                    "desktop worker stopped"
                );
                *value = u32::from_le_bytes(bytes);
            }
            reader.file.pending = false;
            ensure!(fields != [u32::MAX; 3], "desktop worker refused capture");
            reader.output = Some(VddTarget::bind_sole_output(fields)?);
        }
        Ok(reader)
    }
    pub fn read_frame(&mut self, bps: u32, idr: bool) -> Result<Option<VddFrame>> {
        #[cfg(feature = "bench")]
        let checking = self.clock.now();
        // The host still validates each request before writing to the
        // pipe. Overlap its own WTS preflight with the previous picture.
        // A result must postdate that picture's acquisition and pass
        // the same freshness test as the independent device-side check.
        // At 60 fps overlap WTS with encoding, but still join the fresh
        // check. Only the original 120 fps path can use a short console pin.
        let timed = self.fps == 120 && self.preflight.predicted.is_some();
        let check = self
            .preflight
            .verify(self.last_sample, timed, &self.clock)?;
        #[cfg(feature = "bench")]
        let preflight_us = check.rpc_us;
        #[cfg(feature = "bench")]
        let used_preflight = u32::from(check.used);
        let session = check.session;
        #[cfg(feature = "bench")]
        let request_us = micros(checking, self.clock.now());
        // Arm at most one check for the *next* request. Never hold up
        // this one to hit an estimate or speculate across a lease.
        self.preflight.before_read(idr, true)?;
        self.file.pending = true;
        request(&mut self.file, if idr { REFRESH } else { NEXT }, bps)?;
        // A stalled worker cannot send NO_PICTURE. Abandon its pipe only
        // after giving it time to finish an ordinary idle-frame request.
        let until =
            Instant::now() + Duration::from_millis(if self.output.is_some() { 1100 } else { 4000 });
        use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        let signal = HANDLE(self.picture.as_raw_handle());
        let first = std::mem::take(&mut self.first_desktop_frame);
        let mut repaint = first;
        let status = loop {
            let status = unsafe {
                WaitForSingleObject(signal, if repaint { super::FIRST_FRAME_MS } else { 100 })
            };
            if status != WAIT_TIMEOUT || Instant::now() >= until {
                break status;
            }
            ensure!(
                pipe_alive(HANDLE(self.file.as_raw_handle())),
                "capture worker exited"
            );
            if repaint {
                crate::session::still_ready(session)?;
                ensure!(
                    self.output.is_some_and(VddTarget::is_only_output),
                    "VDD changed during startup"
                );
                super::request_initial_repaint();
                repaint = false;
            }
        };
        ensure!(status == WAIT_OBJECT_0, "capture worker timed out");
        let mut header = [0u8; HEADER];
        ensure!(
            read(&mut self.file, &mut header, until)?,
            "IddCx worker exited"
        );
        if self.output.is_some() && header == NO_PICTURE {
            self.file.pending = false;
            self.preflight.verify(0, false, &self.clock)?;
            crate::session::still_ready(session)?;
            return Ok(None);
        }
        let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let size = word(0) as usize;
        ensure!((1..=MAX).contains(&size), "invalid picture size");
        let mut data = vec![0u8; size];
        ensure!(
            read(&mut self.file, &mut data, until)?,
            "incomplete picture"
        );
        self.file.pending = false;
        let sampled_qpc = u64::from_le_bytes(header[4..12].try_into().unwrap());
        #[cfg(feature = "bench")]
        if let Some(out) = self.timing.as_mut() {
            let consumed = self.clock.now();
            let picked = u64::from_le_bytes(header[20..28].try_into().unwrap());
            let sent = u64::from_le_bytes(header[28..36].try_into().unwrap());
            let pickup = if sampled_qpc == 0 {
                0
            } else {
                (picked.saturating_sub(sampled_qpc) / 10)
                    .saturating_sub(u64::from(word(12)) + u64::from(word(16)))
            };
            let _ = writeln!(
                out,
                "{size},{},{pickup},{},{},{},{},{},{},{},{},{},{},{request_us},{},{},{},{},{},{preflight_us},{used_preflight},{},{}",
                word(16),
                micros(picked, sent),
                micros(sent, consumed),
                word(36),
                word(40),
                word(44),
                word(48),
                word(52),
                word(56),
                word(60) & 1,
                word(64),
                word(68),
                word(72),
                word(76),
                word(80),
                word(84),
                word(60) >> 1,
                u32::from(check.local)
            );
        }
        let sampled = if sampled_qpc == 0 {
            None
        } else {
            Some(self.clock.captured(sampled_qpc).context("bad QPC stamp")?)
        };
        // The device owner verified the current console and desktop
        // after polling, before writing this frame. Recheck locally too.
        crate::session::still_ready(session)?;
        let frame = VddFrame {
            data,
            sampled,
            sampled_qpc,
            capture: Duration::from_micros(word(12) as u64),
            encode: Duration::from_micros(word(16) as u64),
        };
        self.last_sample = sampled_qpc;
        // A timed reply does not imply an 8.33 ms frame period.
        if header[68..HEADER].iter().any(|&byte| byte != 0) {
            self.preflight.observe(&frame, self.fps, true);
        } else {
            // Keep any pending result so an error cannot be discarded.
            self.preflight.predicted = None;
            self.preflight.last_fast_work = None;
        }
        Ok(Some(frame))
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        if !self.file.pending && request(&mut self.file, CLOSE, 0).is_err() {
            self.file.pending = true;
        }
    }
}

// Pin the requested process until the end of the test. A game benchmark
// uses the whole display, so overlays can still appear. Refuse a window
// that no longer covers the dedicated output. Keyboard focus may still
// belong to the shell on a headless console.
struct Game {
    pid: u32,
    _owner: OwnedHandle,
}

impl Game {
    fn pin(pid: u32) -> Result<Self> {
        ensure!(pid > 0 && pid != std::process::id(), "invalid game PID");
        let owner = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
            OwnedHandle::from_raw_handle(h.0)
        };
        let mut session = u32::MAX;
        unsafe {
            ProcessIdToSessionId(pid, &mut session)?;
        }
        ensure!(
            session == crate::session::console_session()?,
            "game is outside console"
        );
        Ok(Self { pid, _owner: owner })
    }

    fn verify(&self) -> Result<windows::Win32::Foundation::HWND> {
        use windows::Win32::{
            Foundation::{POINT, RECT},
            Graphics::Gdi::ClientToScreen,
            UI::WindowsAndMessaging::*,
        };
        unsafe {
            let window = WindowFromPoint(POINT { x: 960, y: 540 });
            let mut id = 0;
            GetWindowThreadProcessId(window, Some(&mut id));
            ensure!(
                id == self.pid && IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool(),
                "game no longer visible"
            );
            let mut rect = RECT::default();
            let mut p = POINT::default();
            GetClientRect(window, &mut rect)?;
            ClientToScreen(window, &mut p).ok()?;
            for y in [0, 540, 1079] {
                for x in [0, 960, 1919] {
                    ensure!(WindowFromPoint(POINT { x, y }) == window, "game covered");
                }
            }
            ensure!(
                p.x == 0 && p.y == 0 && rect.right == 1920 && rect.bottom == 1080,
                "game must cover the 1080p output"
            );
            Ok(window)
        }
    }
}

pub fn worker(pid: u32, game_pid: Option<u32>, desktop: bool) -> Result<()> {
    #[cfg(not(feature = "bench"))]
    ensure!(desktop && game_pid.is_none(), "desktop worker required");
    ensure!(
        !desktop || game_pid.is_none(),
        "desktop worker takes only a host PID"
    );
    crate::session::ready()?;
    let _owner = peer(pid)?;
    ensure!(game_pid != Some(pid), "host cannot be the game");
    let game = game_pid.map(Game::pin).transpose()?;
    // Anonymous SQOS prevents impersonation by the web process.
    let h = unsafe {
        CreateFileW(
            &name(pid),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            None,
        )?
    };
    let mut file = unsafe { File::from_raw_handle(h.0) };
    let mut server = 0;
    unsafe {
        GetNamedPipeServerProcessId(h, &mut server)?;
        SetNamedPipeHandleState(h, Some(&PIPE_NOWAIT), None, None)?;
    }
    ensure!(server == pid, "wrong capture host");
    let picture = unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, false, &signal_name(pid))?;
        OwnedHandle::from_raw_handle(h.0)
    };
    // Desktop validation belongs to SELECT/OPEN. A temporary unassign
    // during a game's mode switch must not prevent a replacement handshake.
    if !desktop {
        VddSource::check_device()?;
    }
    // A desktop worker can outlive many streams. Release its Games
    // registration while waiting for a viewer, including after a retry.
    let mut _schedule = None;
    let mut display_request = None;
    file.write_all(if desktop {
        if VddSource::supports_pacing() {
            &PACED_MAGIC
        } else if VddSource::supports_direct_codecs() {
            &DESKTOP_MAGIC
        } else {
            &H264_ONLY_MAGIC
        }
    } else if game.is_some() {
        &GAME_MAGIC
    } else {
        &MAGIC
    })?;
    if let Some(game) = &game {
        file.write_all(&game.pid.to_le_bytes())?;
    }
    let watchdog = desktop.then(watchdog::Watchdog::start).transpose()?;
    #[cfg(test)]
    let mut stall_at = desktop && std::env::var_os("SUNRISE_TEST_STALL").is_some();
    #[cfg(test)]
    let mut requests = 0u32;
    let mut modes = mode::Lease::default();
    let mut handoff_until = Instant::now();
    let mut source = None;
    let mut fps = 0;
    let mut pacer = super::DevicePacer::default();
    // Benchmark deadlines do not apply to an explicit desktop worker.
    let end = Instant::now() + Duration::from_secs(if game.is_some() { 2400 } else { 600 });
    let mut verify = Instant::now();
    let mut packet = Vec::with_capacity(MAX + HEADER);
    #[cfg(test)]
    let mut simulate_timeout = desktop && std::env::var_os("SUNRISE_TEST_EMPTY_LEASE").is_some();
    let clock = CaptureClock::new()?;
    'commands: loop {
        if let Some(watchdog) = &watchdog {
            watchdog.idle();
        }
        let mut args = [0u8; 8];
        let idle = if source.is_some() { 2 } else { 25 };
        let deadline = Instant::now() + Duration::from_secs(idle);
        let until = if desktop {
            source.is_some().then_some(deadline)
        } else {
            Some(end.min(deadline))
        };
        if !receive_idle(&mut file, &mut args, until, || {
            if display_request.is_none() {
                modes.on_idle()
            }
            // SELECT and CLOSE are often followed immediately by OPEN.
            // Keep the normal idle cadence outside this short handoff.
            if Instant::now() < handoff_until {
                Duration::from_millis(1)
            } else {
                Duration::from_millis(25)
            }
        })? {
            return Ok(());
        }
        let op = u32::from_le_bytes(args[..4].try_into()?);
        let value = u32::from_le_bytes(args[4..].try_into()?);
        if let Some(watchdog) = &watchdog {
            watchdog.begin(op);
        }
        match op {
            SELECT_MODE if desktop && source.is_none() && display_request.is_none() => {
                // A display transition may be refused. Keep the worker and
                // listener alive and return an explicit failure to this viewer.
                let reply = match modes.select(value) {
                    Ok(target) => {
                        let [lo, hi, id] = target.identity();
                        [lo, hi, id, target.mode().id().unwrap()]
                    }
                    Err(err) => {
                        tracing::warn!("native display unavailable: {err:#}");
                        [u32::MAX; 4]
                    }
                };
                handoff_until = Instant::now() + Duration::from_millis(100);
                for field in reply {
                    file.write_all(&field.to_le_bytes())?;
                }
            }
            PIN_DISPLAY | OPEN if desktop && source.is_none() && display_request.is_none() => {
                let profile = if op == OPEN {
                    Some(open_profile(value, true)?)
                } else {
                    ensure!(value == 0, "invalid desktop pin");
                    None
                };
                let opened = (|| -> Result<_> {
                    crate::session::ready()?;
                    let power = super::DisplayRequest::start()?;
                    VddSource::wake_sole_output()?;
                    crate::session::ready()?;
                    let src = profile
                        .map(|(rate, bps, codec)| VddSource::open_codec(rate, bps, codec))
                        .transpose()?;
                    let target = match &src {
                        Some(s) => s.target().context("missing desktop display")?,
                        None => VddSource::checked_target()?,
                    };
                    ensure!(
                        target.is_only_output() && target.position()? == (0, 0),
                        "dedicated Sunrise display required"
                    );
                    modes.check(target)?;
                    power.reset_idle()?;
                    Ok((target, src, power))
                })();
                // Refuse this lease without breaking the authenticated pipe.
                // Reader::drop sends CLOSE even if validation failed.
                let fields = match opened {
                    Ok((target, src, power)) => {
                        if let Some((rate, _, _)) = profile {
                            fps = rate;
                            _schedule = super::schedule_media_thread();
                            pacer = super::DevicePacer::default();
                            verify = Instant::now();
                        }
                        display_request = Some(power);
                        source = src;
                        target.identity()
                    }
                    Err(e) => {
                        tracing::warn!("desktop capture unavailable: {e:#}");
                        [u32::MAX; 3]
                    }
                };
                for field in fields {
                    file.write_all(&field.to_le_bytes())?;
                }
            }
            #[cfg(feature = "bench")]
            OPEN if !desktop && source.is_none() => {
                crate::session::ready()?;
                let (value_fps, bps, _) = open_profile(value, false)?;
                _schedule = super::schedule_media_thread();
                fps = value_fps;
                pacer = super::DevicePacer::default();
                source = Some(if let Some(game) = &game {
                    game.verify()?;
                    let src = VddSource::open(fps, bps)?;
                    let target = src.target().context("missing game display")?;
                    ensure!(
                        target.is_only_output() && target.position()? == (0, 0),
                        "dedicated Sunrise display required"
                    );
                    if display_request.is_none() {
                        display_request = Some(super::DisplayRequest::start()?);
                    }
                    src
                } else {
                    VddSource::pattern(fps, bps)?
                });
                verify = Instant::now();
            }
            CLOSE if value == 0 => {
                source = None;
                _schedule = None;
                if desktop {
                    display_request = None;
                    modes.closed();
                    handoff_until = Instant::now() + Duration::from_millis(100);
                }
                pacer = super::DevicePacer::default();
            }
            NEXT | REFRESH => {
                let src = source.as_mut().context("no active capture")?;
                #[cfg(test)]
                if stall_at {
                    requests += 1;
                    if requests == 205 {
                        stall_at = false;
                        thread::sleep(Duration::from_secs(10));
                    }
                }
                let mut refresh = op == REFRESH;
                let deadline =
                    Instant::now() + Duration::from_millis(if desktop { 420 } else { 3000 });
                #[cfg(test)]
                let deadline = if std::mem::take(&mut simulate_timeout) {
                    Instant::now()
                } else {
                    deadline
                };
                let (mut max_read_us, mut empty_reads, mut display_us) = (0, 0u32, 0u32);
                let waiting = src.read_timing().is_some();
                let mut longest = [0; 5];
                let frame = loop {
                    if Instant::now() >= deadline {
                        ensure!(desktop, "no IddCx frame");
                        // Finish this request on the original pipe. Dropping
                        // the worker here would also terminate the listener.
                        // Only an empty poll can take this path. Session,
                        // device and display failures still stop delivery.
                        pacer.verify(0, false, &clock)?;
                        file.write_all(&NO_PICTURE)?;
                        unsafe {
                            SetEvent(HANDLE(picture.as_raw_handle()))?;
                        }
                        continue 'commands;
                    }
                    if Instant::now() >= verify {
                        let begin = clock.now();
                        crate::session::ready()?;
                        let target = src.target().context("no VDD")?;
                        if desktop && !target.is_only_output() {
                            // Complete this transaction without emitting a stale
                            // picture. The host revalidates before the next OPEN.
                            file.write_all(&NO_PICTURE)?;
                            unsafe {
                                SetEvent(HANDLE(picture.as_raw_handle()))?;
                            }
                            continue 'commands;
                        }
                        if !desktop {
                            target.position()?;
                            ensure!(
                                game.is_none() || target.is_only_output(),
                                "game display changed"
                            );
                        }
                        verify = Instant::now() + Duration::from_millis(500);
                        display_us = display_us.saturating_add(micros(begin, clock.now()));
                    }
                    pacer.before_read(refresh, waiting)?;
                    let begin = clock.now();
                    let next = match src.poll(value, refresh) {
                        Ok(frame) => frame,
                        Err(e)
                            if desktop
                                && (device_not_ready(&e)
                                    || src.target().is_some_and(|t| !t.is_only_output())) =>
                        {
                            // Unassign may race the device read. Only reply with
                            // an empty header; the host independently checks the path.
                            pacer.verify(0, false, &clock)?;
                            tracing::warn!("IddCx no longer ready: {e:#}");
                            file.write_all(&NO_PICTURE)?;
                            unsafe {
                                SetEvent(HANDLE(picture.as_raw_handle()))?;
                            }
                            continue 'commands;
                        }
                        Err(e) => return Err(e),
                    };
                    let elapsed = micros(begin, clock.now());
                    if elapsed >= max_read_us {
                        max_read_us = elapsed;
                        longest = src.read_timing().unwrap_or_default();
                    }
                    if let Some(frame) = next {
                        break frame;
                    }
                    empty_reads = empty_reads.saturating_add(1);
                    refresh = false;
                    if !waiting {
                        pacer.idle()?;
                    }
                };
                let picked = clock.now();
                let check = pacer.received(&frame, fps, waiting, &clock)?;
                let checked = clock.now();
                if let Some(game) = &game {
                    game.verify()?;
                }
                let window_us = micros(checked, clock.now());
                ensure!(frame.data.len() <= MAX, "oversize picture");
                packet.clear();
                packet.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
                packet.extend_from_slice(&frame.sampled_qpc.to_le_bytes());
                packet.extend_from_slice(&(frame.capture.as_micros() as u32).to_le_bytes());
                packet.extend_from_slice(&(frame.encode.as_micros() as u32).to_le_bytes());
                packet.extend_from_slice(&picked.to_le_bytes());
                packet.extend_from_slice(&clock.now().to_le_bytes());
                for value in [
                    check.rpc_us,
                    micros(picked, check.verified),
                    micros(check.verified, checked),
                    window_us,
                    max_read_us,
                    empty_reads,
                    u32::from(check.used) | (u32::from(check.local) << 1),
                    display_us,
                ] {
                    packet.extend_from_slice(&value.to_le_bytes());
                }
                for field in longest {
                    packet.extend_from_slice(&field.to_le_bytes());
                }
                debug_assert_eq!(packet.len(), HEADER);
                packet.extend_from_slice(&frame.data);
                file.write_all(&packet)?;
                unsafe {
                    SetEvent(HANDLE(picture.as_raw_handle()))?;
                }
            }
            _ => bail!("invalid IddCx test request"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn codec_offer_waits_for_handshake_and_observes_replacement() {
        let state = Capability::new(None);
        let connect = async {
            tokio::task::yield_now().await;
            state.send_replace(Some(PACED_MAGIC));
        };
        let (supported, ()) = tokio::join!(wait_for_codecs(&state), connect);
        assert!(supported);
        state.send_replace(Some(DESKTOP_MAGIC));
        assert!(wait_for_codecs(&state).await);
        state.send_replace(Some(H264_ONLY_MAGIC));
        assert!(!wait_for_codecs(&state).await);
    }

    #[test]
    fn game_capture_requires_a_different_process_and_its_own_handshake() {
        assert!(Game::pin(0).is_err());
        assert!(Game::pin(std::process::id()).is_err());
        assert_ne!(MAGIC, GAME_MAGIC);
        for other in [MAGIC, GAME_MAGIC] {
            assert_ne!(PACED_MAGIC, other);
            assert_ne!(DESKTOP_MAGIC, other);
            assert_ne!(H264_ONLY_MAGIC, other);
        }
        assert!(worker(1, Some(2), true).is_err());
    }

    #[test]
    fn desktop_open_limits_first_frame_and_is_distinct_from_game_open() {
        assert_eq!(
            open_profile(60 | (5000 << 8), true).unwrap(),
            (60, 5_000_000, VideoCodec::H264)
        );
        assert_eq!(
            open_profile(120 | (12000 << 8), true).unwrap(),
            (120, 12_000_000, VideoCodec::H264)
        );
        assert_eq!(
            open_profile(60, false).unwrap(),
            (60, 24_000_000, VideoCodec::H264)
        );
        for codec in [VideoCodec::Av1, VideoCodec::Hevc] {
            let bits = (codec.wire_id() << 24) | (45000 << 8) | 120;
            assert_eq!(open_profile(bits, true).unwrap(), (120, 45_000_000, codec));
            assert!(open_profile(bits, false).is_err());
        }
        assert!(open_profile(60 | (12000 << 8) | (3 << 24), true).is_err());
        for value in [
            60,
            60 | (1999 << 8),
            60 | (24001 << 8),
            120 | (45001 << 8),
            u32::MAX,
        ] {
            assert!(open_profile(value, true).is_err());
        }
        assert!(open_profile(60 | (5000 << 8), false).is_err());
    }

    #[test]
    fn worker_requires_a_separate_process_and_supported_game_profile() {
        assert!(peer(0).is_err());
        assert!(peer(std::process::id()).is_err());
        assert!(profile_rate(30).is_err());
        assert!(profile_rate(u32::MAX).is_err());
        assert_eq!(profile_rate(60).unwrap(), 24_000_000);
        assert_eq!(profile_rate(120).unwrap(), 45_000_000);
    }

    #[test]
    fn local_pipe_distinguishes_idle_deadline_and_peer_close() -> Result<()> {
        let key = name(std::process::id());
        let h = unsafe {
            CreateNamedPipeW(
                &key,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        ensure!(!h.is_invalid(), "create test pipe");
        let mut server = unsafe { File::from_raw_handle(h.0) };
        let h = unsafe {
            CreateFileW(
                &key,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                None,
            )?
        };
        let mut client = unsafe { File::from_raw_handle(h.0) };
        unsafe { SetNamedPipeHandleState(h, Some(&PIPE_NOWAIT), None, None)? };
        let mut received = [0u8; 8];
        let deadline = || Instant::now() + Duration::from_secs(1);
        assert!(
            read(
                &mut client,
                &mut received,
                Instant::now() + Duration::from_millis(5)
            )
            .is_err()
        );
        request(&mut server, OPEN, 120)?;
        assert!(read(&mut client, &mut received, deadline())?);
        assert_eq!(received, [1, 0, 0, 0, 120, 0, 0, 0]);
        drop(server);
        assert!(!read(&mut client, &mut received, deadline())?);
        Ok(())
    }
}
