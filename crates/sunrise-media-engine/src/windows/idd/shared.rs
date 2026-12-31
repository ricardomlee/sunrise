//! One shared allocation on two D3D11 devices belonging to the same GPU.
//! The NT handle is unnamed, opened in-process and immediately closed.
use crate::windows::gpu::{Gpu, Surface};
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
    read_held: bool,
}

impl Shared {
    pub fn new(producer: &Gpu, consumer: &Gpu, width: u32, height: u32) -> Result<Self> {
        let misc = D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX;
        let writer = producer.surface_with_flags(width, height, misc.0 as u32)?;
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
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { reader.GetDesc(&mut desc) };
        ensure!(
            (desc.Width, desc.Height) == (width, height),
            "reopened shared texture size mismatch"
        );
        Ok(Self {
            write_lock: writer.texture.cast()?,
            writer,
            read_lock: reader.cast()?,
            reader: reader.cast()?,
            read_held: false,
        })
    }

    pub fn transfer<T>(
        &mut self,
        draw: impl FnOnce(&ID3D11RenderTargetView),
        consume: impl FnOnce(&IDXGIResource) -> Result<T>,
    ) -> Result<T> {
        self.draw_and_acquire(draw)?;
        let result = consume(&self.reader);
        self.release()?;
        result
    }

    pub fn draw_and_acquire(&mut self, draw: impl FnOnce(&ID3D11RenderTargetView)) -> Result<()> {
        ensure!(!self.read_held, "shared texture is still in use");
        acquire(&self.write_lock, 0)?;
        draw(&self.writer.view);
        unsafe { self.write_lock.ReleaseSync(1)? };
        acquire(&self.read_lock, 1)?;
        self.read_held = true;
        Ok(())
    }

    pub fn input(&self) -> Result<ID3D11Texture2D> {
        ensure!(self.read_held, "shared input is unlocked");
        Ok(self.reader.cast()?)
    }

    pub fn release(&mut self) -> Result<()> {
        ensure!(self.read_held, "double release of shared input");
        unsafe { self.read_lock.ReleaseSync(0)? };
        self.read_held = false;
        Ok(())
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // After an aborted run the encoder has already been destroyed.
        if self.read_held {
            let _ = self.release();
        }
    }
}

fn acquire(mutex: &IDXGIKeyedMutex, key: u64) -> Result<()> {
    // WAIT_TIMEOUT and WAIT_ABANDONED are nonnegative. The generated
    // Result<()> wrapper loses this distinction, so require exactly S_OK.
    let status = unsafe { (mutex.vtable().AcquireSync)(mutex.as_raw(), key, 500) };
    ensure!(status.0 == 0, "shared mutex key {key} failed: {status:?}");
    Ok(())
}
