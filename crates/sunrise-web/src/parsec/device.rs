//! Narrow client for the preinstalled Parsec 0.45 VDD. Protocol reference:
//! https://github.com/nomi-san/parsec-vdd/blob/main/docs/PARSEC_VDD_RE.md
//! No installation, privilege changes, registry updates, mode or GPU commands.
use super::{manager::Slot, unique};
use anyhow::{Context, Result, ensure};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_GETIDLIST_FILTER_ENUMERATOR,
            CM_GETIDLIST_FILTER_PRESENT, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW,
            CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW, CR_SUCCESS,
        },
        Foundation::{ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE},
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, FILE_FLAG_WRITE_THROUGH,
            FILE_SHARE_MODE, OPEN_EXISTING,
        },
        System::{
            IO::{
                CancelIoEx, DeviceIoControl, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
            },
            Threading::CreateEventW,
        },
    },
    core::{GUID, PCWSTR, w},
};

const INTERFACE: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);
const ADD: u32 = 0x22e004;
const REMOVE: u32 = 0x22a008;
const PING: u32 = 0x22a00c;
const VERSION: u32 = 0x22e010;

fn interface() -> Result<Vec<u16>> {
    let mut len = 0;
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    // SAFETY: both queries share the same device selector. The second
    // receives a writable buffer with the capacity returned by the first.
    let mut list = unsafe {
        ensure!(
            CM_Get_Device_Interface_List_SizeW(&mut len, &INTERFACE, PCWSTR::null(), flags)
                == CR_SUCCESS,
            "cannot size VDD interface list"
        );
        let mut list = vec![0; len as usize];
        ensure!(
            CM_Get_Device_Interface_ListW(&INTERFACE, PCWSTR::null(), &mut list, flags)
                == CR_SUCCESS,
            "cannot enumerate VDD interfaces"
        );
        list
    };
    let size = unique(
        list.split(|&c| c == 0).filter(|s| !s.is_empty()),
        "Parsec VDD device interface",
    )?
    .len();
    ensure!(
        list.first() != Some(&0) && list.get(size) == Some(&0),
        "invalid VDD device path"
    );
    list.truncate(size + 1);
    Ok(list)
}

// Include present but inactive monitors. Active Windows display paths alone
// do not account for a screen another manager disabled in display settings.
pub fn monitor_count() -> Result<usize> {
    let mut len = 0;
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    // SAFETY: the constant enumerator is NUL terminated. The API is given
    // the returned number of UTF-16 units, with errors treated as conflicts.
    let list = unsafe {
        ensure!(
            CM_Get_Device_ID_List_SizeW(&mut len, w!("DISPLAY"), flags) == CR_SUCCESS,
            "cannot size the monitor list"
        );
        let mut list = vec![0; len as usize];
        ensure!(
            CM_Get_Device_ID_ListW(w!("DISPLAY"), &mut list, flags) == CR_SUCCESS,
            "cannot enumerate monitor devices"
        );
        list
    };
    Ok(list
        .split(|&c| c == 0)
        .filter(|s| {
            String::from_utf16_lossy(s)
                .to_ascii_uppercase()
                .starts_with("DISPLAY\\PSCCDD0\\")
        })
        .count())
}

pub struct Device(OwnedHandle);

impl Device {
    pub fn open() -> Result<Self> {
        let path = interface()?;
        // SAFETY: path is a single NUL-terminated interface path. Require
        // exclusive access. Never retry with a shared handle.
        let file = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_NO_BUFFERING,
                None,
            )
        }
        .context("cannot exclusively open Parsec VDD. Check for an existing manager")?;
        // SAFETY: CreateFileW returned a new kernel handle. Transfer ownership once.
        let device = Self(unsafe { OwnedHandle::from_raw_handle(file.0) });
        let version = device.request(VERSION, &[0; 32], 4, 1000)?;
        ensure!(
            version == 45,
            "unsupported Parsec VDD version {version}, expected 0.45"
        );
        Ok(device)
    }

    pub fn add(&self) -> Result<Slot> {
        Slot::new(self.request(ADD, &[0; 32], 4, 5500)?)
    }

    pub fn ping(&self) -> Result<()> {
        self.request(PING, &[0; 32], 0, 450).map(|_| ())
    }

    pub fn remove(&self, slot: Slot) -> Result<()> {
        self.request(REMOVE, &slot.removal(), 0, 5500).map(|_| ())
    }

    fn request(&self, code: u32, input: &[u8; 32], size: u32, timeout: u32) -> Result<u32> {
        let file = HANDLE(self.0.as_raw_handle());
        let mut result = 0u32;
        let mut bytes = 0;
        let out = (size != 0).then_some((&raw mut result).cast());
        // SAFETY: each request owns its own event and OVERLAPPED, including
        // concurrent pings. Neither the event nor the input/output buffers can
        // be released while the I/O is pending. Cancellation is asynchronous,
        // so even on timeout we wait for terminal completion before returning.
        unsafe {
            let event = OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0);
            let mut op = OVERLAPPED {
                hEvent: HANDLE(event.as_raw_handle()),
                ..Default::default()
            };
            if let Err(e) = DeviceIoControl(
                file,
                code,
                Some(input.as_ptr().cast()),
                32,
                out,
                size,
                None,
                Some(&mut op),
            ) {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(e.into());
                }
            }
            if let Err(wait) = GetOverlappedResultEx(file, &op, &mut bytes, timeout, false) {
                let _ = CancelIoEx(file, Some(&op));
                // If completion won the race, keep the actual result (especially ADD).
                GetOverlappedResult(file, &op, &mut bytes, true)
                    .with_context(|| format!("VDD request {code:x} failed: {wait}"))?;
            }
        }
        ensure!(bytes == size, "unexpected VDD response length {bytes}");
        Ok(result)
    }
}
