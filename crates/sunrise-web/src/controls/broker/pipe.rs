//! One non-inheritable local pipe, with one request in flight. Events only
//! wake the endpoints. Never treat an event as data or as authentication.
use super::foreground::elevated;
use crate::vdd::split;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, GENERIC_READ,
            GENERIC_WRITE, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{EqualSid, GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser},
        Storage::FileSystem::*,
        System::{Pipes::*, Threading::*},
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
    core::{HSTRING, PWSTR},
};

fn handle(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn user(process: HANDLE, buf: &mut [usize; 32]) -> Result<PSID> {
    let mut token = HANDLE::default();
    let mut size = 0;
    // SAFETY: the buffer is pointer-aligned, large enough for TOKEN_USER
    // and SECURITY_MAX_SID_SIZE. The returned SID points into caller storage.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
        let _guard = OwnedHandle::from_raw_handle(token.0);
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            size_of_val(buf) as u32,
            &mut size,
        )?;
        Ok((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

fn same_user(process: HANDLE) -> Result<()> {
    let (mut a, mut b) = ([0; 32], [0; 32]);
    unsafe {
        EqualSid(user(GetCurrentProcess(), &mut a)?, user(process, &mut b)?)?;
    }
    Ok(())
}

// Reject unknown/system foreground owners, including consent on a
// non-secure desktop. No window handle or process ID comes from the client.
pub(in crate::controls) fn check_foreground() -> Result<()> {
    let mut pid = 0;
    let mut path = [0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: query only; keep the process pinned during validation.
    unsafe {
        let window = GetForegroundWindow();
        ensure!(
            GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid != 0,
            "no foreground"
        );
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let _guard = OwnedHandle::from_raw_handle(process.0);
        same_user(process)?;
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        )?;
        let image = String::from_utf16(&path[..len as usize])?;
        let exe = image
            .rsplit('\\')
            .next()
            .context("missing foreground image")?
            .to_ascii_lowercase();
        ensure!(
            !matches!(
                exe.as_str(),
                "consent.exe"
                    | "credentialuibroker.exe"
                    | "logonui.exe"
                    | "winlogon.exe"
                    | "lockapp.exe"
            ) && GetForegroundWindow() == window,
            "protected or changed foreground"
        );
    }
    Ok(())
}

pub(super) fn require_level(admin: bool) -> Result<()> {
    ensure!(
        elevated(unsafe { GetCurrentProcess() }) == Some(admin),
        "start the public host as a standard user and the local input worker as administrator"
    );
    Ok(())
}

fn peer(pid: u32, admin: bool) -> Result<OwnedHandle> {
    let owner = split::peer(pid)?;
    same_user(handle(&owner))?;
    ensure!(
        elevated(handle(&owner)) == Some(admin),
        "incorrect input peer privilege"
    );
    Ok(owner)
}

fn name(pid: u32) -> HSTRING {
    HSTRING::from(format!(r"\\.\pipe\Sunrise-Desktop-Input-{pid}"))
}

struct Event(OwnedHandle);
impl Event {
    fn name(pid: u32, kind: &str) -> HSTRING {
        HSTRING::from(format!(r"Local\Sunrise-Desktop-Input-{pid}-{kind}"))
    }
    fn create(kind: &str) -> Result<Self> {
        unsafe {
            let h = CreateEventW(None, false, false, &Self::name(std::process::id(), kind))?;
            let status = GetLastError();
            let owned = OwnedHandle::from_raw_handle(h.0);
            ensure!(status != ERROR_ALREADY_EXISTS, "input signal exists");
            Ok(Self(owned))
        }
    }
    fn open(pid: u32, kind: &str, rights: SYNCHRONIZATION_ACCESS_RIGHTS) -> Result<Self> {
        unsafe {
            Ok(Self(OwnedHandle::from_raw_handle(
                OpenEventW(rights, false, &Self::name(pid, kind))?.0,
            )))
        }
    }
    fn signal(&self) -> Result<()> {
        unsafe {
            SetEvent(handle(&self.0))?;
        }
        Ok(())
    }
    fn wait(&self, ms: u32) -> Result<bool> {
        match unsafe { WaitForSingleObject(handle(&self.0), ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => bail!("input wait failed"),
        }
    }
}

pub(super) struct Pipe {
    file: File,
    _owner: OwnedHandle,
    request: Event,
    response: Event,
}
const CODE: [u8; 4] = *b"SI05";
const PASSWORD: [u8; 4] = *b"SP05";

impl Pipe {
    pub(super) fn accept() -> Result<(Self, bool)> {
        let request = Event::create("request")?;
        let response = Event::create("response")?;
        // First instance, one client, no remote access or inherited handle.
        let h = unsafe {
            CreateNamedPipeW(
                &name(std::process::id()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        ensure!(!h.is_invalid(), "input pipe unavailable");
        let mut file = unsafe { File::from_raw_handle(h.0) };
        eprintln!(
            "Waiting for local input worker. Host PID {}",
            std::process::id()
        );
        let until = Instant::now() + Duration::from_secs(35);
        loop {
            ensure!(Instant::now() < until, "no local input worker");
            match unsafe { ConnectNamedPipe(h, None) } {
                Ok(()) => break,
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
                Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => return Err(e.into()),
            }
        }
        let mut pid = 0;
        unsafe {
            GetNamedPipeClientProcessId(h, &mut pid)?;
        }
        let owner = peer(pid, true)?;
        let mut magic = [0; 4];
        ensure!(
            split::read(&mut file, &mut magic, until)? && matches!(magic, CODE | PASSWORD),
            "input worker preflight failed"
        );
        Ok((
            Self {
                file,
                _owner: owner,
                request,
                response,
            },
            magic == PASSWORD,
        ))
    }

    pub(super) fn connect(pid: u32, password: bool) -> Result<Self> {
        let owner = peer(pid, false)?;
        // Anonymous SQOS: the ordinary server must not impersonate the worker.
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
        ensure!(server == pid, "incorrect desktop host");
        let request = Event::open(pid, "request", SYNCHRONIZATION_SYNCHRONIZE)?;
        let response = Event::open(pid, "response", EVENT_MODIFY_STATE)?;
        file.write_all(if password { &PASSWORD } else { &CODE })?;
        Ok(Self {
            file,
            _owner: owner,
            request,
            response,
        })
    }

    pub(super) fn exchange(&mut self, packet: &super::Packet) -> Result<super::Reply> {
        self.file.write_all(packet)?;
        self.request.signal()?;
        let timeout = if matches!(packet[0], super::OPEN | super::REMEMBER) {
            1500
        } else {
            500
        };
        ensure!(self.response.wait(timeout)?, "input worker timeout");
        let mut ack = [0];
        self.file.read_exact(&mut ack)?;
        super::decode_reply(packet[0], ack[0])
    }

    pub(super) fn receive(&mut self) -> Result<Option<super::Packet>> {
        if !self.request.wait(100)? {
            // Check for a dead host even when no input is active.
            unsafe {
                PeekNamedPipe(handle(&self.file), None, 0, None, None, None)?;
            }
            return Ok(None);
        }
        let mut packet = [0; super::PACKET_SIZE];
        self.file.read_exact(&mut packet)?;
        Ok(Some(packet))
    }

    pub(super) fn reply(&mut self, ack: u8) -> Result<()> {
        self.file.write_all(&[ack])?;
        self.response.signal()
    }
}
