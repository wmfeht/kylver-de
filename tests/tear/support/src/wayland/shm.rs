// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write;
use std::ops::Deref;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{MemfdFlags, memfd_create};
use tear_host::Failure;
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
use wayland_client::{Dispatch, QueueHandle};

fn memfd_file(name: &str, bytes: &[u8]) -> Result<File, Failure> {
    let fd = memfd_create(name, MemfdFlags::CLOEXEC)
        .map_err(|e| Failure::assert("memfd", format!("memfd_create({name}) failed: {e}")))?;
    let mut file = File::from(fd);
    file.write_all(bytes)
        .map_err(|e| Failure::assert("shm-write", format!("write memfd({name}) failed: {e}")))?;
    Ok(file)
}

pub fn memfd_with_bytes(name: &str, bytes: &[u8]) -> Result<OwnedFd, String> {
    memfd_file(name, bytes)
        .map(OwnedFd::from)
        .map_err(|e| e.message)
}

#[derive(Clone, Copy)]
pub struct ShmSpec {
    pub width: u32,
    pub height: u32,
    pub format: wl_shm::Format,
    pub pixel: [u8; 4],
}

impl ShmSpec {
    pub const fn argb(width: u32, height: u32, pixel: [u8; 4]) -> Self {
        Self {
            width,
            height,
            format: wl_shm::Format::Argb8888,
            pixel,
        }
    }

    fn bytes_per_pixel(self) -> u32 {
        match self.format {
            wl_shm::Format::Rgb565 => 2,
            wl_shm::Format::C8 => 1,
            _ => 4,
        }
    }

    fn pixels(self, byte_len: usize) -> Vec<u8> {
        if self.bytes_per_pixel() == 4 {
            self.pixel.repeat(byte_len / 4)
        } else {
            vec![self.pixel[0]; byte_len]
        }
    }
}

pub struct ShmBuffer {
    pub _file: File,
    pub pool: wl_shm_pool::WlShmPool,
    pub buffer: wl_buffer::WlBuffer,
    pub width: i32,
    pub height: i32,
}

impl ShmBuffer {
    pub fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

pub struct OwnedShmBuffer(ShmBuffer);

impl Deref for OwnedShmBuffer {
    type Target = ShmBuffer;

    fn deref(&self) -> &ShmBuffer {
        &self.0
    }
}

impl Drop for OwnedShmBuffer {
    fn drop(&mut self) {
        self.0.buffer.destroy();
        self.0.pool.destroy();
    }
}

fn to_i32(what: &str, value: u32) -> Result<i32, Failure> {
    i32::try_from(value)
        .map_err(|e| Failure::assert("shm-size", format!("{what} exceeds i32: {e}")))
}

pub fn create_shm_buffer_from_spec<S>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<S>,
    spec: ShmSpec,
) -> Result<ShmBuffer, Failure>
where
    S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let stride = spec.width.saturating_mul(spec.bytes_per_pixel());
    let byte_len = to_i32("byte_len", stride.saturating_mul(spec.height))?;
    let width = to_i32("width", spec.width)?;
    let height = to_i32("height", spec.height)?;
    let stride = to_i32("stride", stride)?;
    let file = memfd_file("kylver-tear-shm", &spec.pixels(byte_len as usize))?;
    let pool = shm.create_pool(file.as_fd(), byte_len, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, spec.format, qh, ());
    Ok(ShmBuffer {
        _file: file,
        pool,
        buffer,
        width,
        height,
    })
}

pub fn create_shm_buffer<S>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<S>,
    width: i32,
    height: i32,
) -> Result<ShmBuffer, Failure>
where
    S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let spec = ShmSpec::argb(width.max(1) as u32, height.max(1) as u32, [0xff; 4]);
    create_shm_buffer_from_spec(shm, qh, spec)
}

pub fn create_owned_shm_buffer<S>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<S>,
    spec: ShmSpec,
) -> Result<OwnedShmBuffer, String>
where
    S: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    create_shm_buffer_from_spec(shm, qh, spec)
        .map(OwnedShmBuffer)
        .map_err(|e| e.message)
}
