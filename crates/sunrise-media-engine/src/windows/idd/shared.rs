//! One shared allocation on two D3D11 devices belonging to the same GPU.
//! The NT handle is unnamed, opened in-process and immediately closed.
use crate::windows::{
    direct::{HEIGHT, WIDTH},
    gpu::{Gpu, Surface},
};
use ::windows::{
    Win32::Graphics::{Direct3D11::*, Dxgi::*},
    core::{Interface, PCWSTR},
};
use anyhow::{Context, Result, ensure};
use std::os::windows::io::{FromRawHandle, OwnedHandle};

pub(super) struct Shared {
    writer: Surface,
    write_lock: IDXGIKeyedMutex,
    reader: IDXGIResource,
    read_lock: IDXGIKeyedMutex,
}

impl Shared {
    pub fn new(producer: &Gpu, consumer: &Gpu) -> Result<Self> {
        let misc = D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX;
        let writer = producer.surface_with_flags(WIDTH, HEIGHT, misc.0 as u32)?;
        let resource: IDXGIResource1 = writer.texture.cast()?;
        let device: ID3D11Device1 = consumer.device.cast()?;
        let reader: ID3D11Texture2D = unsafe {
            let handle = resource
                .CreateSharedHandle(
                    None,
                    DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                    PCWSTR::null(),
                )
                .context("create local DXGI NT handle")?;
            let _owner = OwnedHandle::from_raw_handle(handle.0);
            device
                .OpenSharedResource1(handle)
                .context("open on worker device")?
        };
        Ok(Self {
            write_lock: writer.texture.cast()?,
            writer,
            read_lock: reader.cast()?,
            reader: reader.cast()?,
        })
    }

    pub fn transfer<T>(
        &self,
        draw: impl FnOnce(&ID3D11RenderTargetView),
        consume: impl FnOnce(&IDXGIResource) -> Result<T>,
    ) -> Result<T> {
        // Initial key zero belongs to the producer. Return to zero only
        // after the synchronous worker unmaps and unregisters the input.
        acquire(&self.write_lock, 0)?;
        draw(&self.writer.view);
        unsafe { self.write_lock.ReleaseSync(1)? };
        acquire(&self.read_lock, 1)?;
        let result = consume(&self.reader);
        let release = unsafe { self.read_lock.ReleaseSync(0) };
        let value = result?;
        release?;
        Ok(value)
    }
}

fn acquire(mutex: &IDXGIKeyedMutex, key: u64) -> Result<()> {
    // WAIT_TIMEOUT and WAIT_ABANDONED are nonnegative. The generated
    // Result<()> wrapper loses this distinction, so require exactly S_OK.
    let status = unsafe { (mutex.vtable().AcquireSync)(mutex.as_raw(), key, 500) };
    ensure!(status.0 == 0, "shared mutex key {key} failed: {status:?}");
    Ok(())
}
