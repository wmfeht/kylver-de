// SPDX-License-Identifier: MIT

//! wl_shm buffer ownership, retirement and reuse.

use std::io::{Seek, SeekFrom, Write};

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::wl_shm;

use super::*;

/// Safe `wl_shm` backing buffer backed by `memfd_create` (with `tempfile` fallback), tracking
/// compositor ownership via `busy: Arc<AtomicBool>` cleared on `wl_buffer::Event::Release`.
pub(super) struct ShmFrameBuffer {
    file: File,
    pool: WlShmPool,
    pub(super) buffer: WlBuffer,
    width: u32,
    height: u32,
    byte_len: usize,
    busy: Arc<AtomicBool>,
}

impl ShmFrameBuffer {
    fn create(
        shm: &WlShm,
        qh: &QueueHandle<WaylandLockState>,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        if !is_valid_lock_configure_dimensions(width, height) {
            return None;
        }
        let w = width;
        let h = height;
        let stride = w.checked_mul(4)?;
        let byte_len = stride.checked_mul(h)? as usize;
        let size_i32 = i32::try_from(byte_len).ok()?;
        let w_i32 = i32::try_from(w).ok()?;
        let h_i32 = i32::try_from(h).ok()?;
        let stride_i32 = i32::try_from(stride).ok()?;

        let file = create_shm_backing_file(byte_len)?;
        let busy = Arc::new(AtomicBool::new(false));
        let pool = shm.create_pool(file.as_fd(), size_i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            w_i32,
            h_i32,
            stride_i32,
            wl_shm::Format::Xrgb8888,
            qh,
            Arc::clone(&busy),
        );
        Some(Self {
            file,
            pool,
            buffer,
            width: w,
            height: h,
            byte_len,
            busy,
        })
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    pub(super) fn mark_busy(&self) {
        self.busy.store(true, Ordering::Release);
    }

    pub(super) fn write_pixels(&mut self, pixels: &[u8]) -> bool {
        if pixels.len() != self.byte_len || self.is_busy() {
            return false;
        }
        self.file.seek(SeekFrom::Start(0)).is_ok()
            && self.file.write_all(pixels).is_ok()
            && self.file.flush().is_ok()
    }

    pub(super) fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

fn create_shm_backing_file(byte_len: usize) -> Option<File> {
    let file = memfd_create(c"kylver-lock-shm", MemfdFlags::CLOEXEC)
        .map(File::from)
        .ok()?;
    file.set_len(byte_len as u64).ok()?;
    Some(file)
}

fn reap_released(retired_buffers: &mut Vec<ShmFrameBuffer>) {
    let mut still_busy = Vec::new();
    for buf in retired_buffers.drain(..) {
        if buf.is_busy() {
            still_busy.push(buf);
        } else {
            buf.destroy();
        }
    }
    *retired_buffers = still_busy;
}

fn retain_size(
    buffers: &mut Vec<ShmFrameBuffer>,
    retired_buffers: &mut Vec<ShmFrameBuffer>,
    (width, height): (u32, u32),
) {
    let mut matching = Vec::new();
    for buf in buffers.drain(..) {
        if buf.width == width && buf.height == height {
            matching.push(buf);
        } else if buf.is_busy() {
            retired_buffers.push(buf);
        } else {
            buf.destroy();
        }
    }
    *buffers = matching;
}

impl LockSurfaceSlot {
    pub(super) fn reap_retired(&mut self) {
        if let LockSurfaceBackend::Shm {
            retired_buffers, ..
        } = &mut self.backend
        {
            reap_released(retired_buffers);
        }
    }

    pub(super) fn acquire_free_shm_buffer(
        &mut self,
        shm: &WlShm,
        qh: &QueueHandle<WaylandLockState>,
        size: (u32, u32),
    ) -> Option<usize> {
        let LockSurfaceBackend::Shm {
            buffers,
            retired_buffers,
        } = &mut self.backend
        else {
            return None;
        };

        retain_size(buffers, retired_buffers, size);
        reap_released(retired_buffers);
        if let Some(idx) = buffers.iter().position(|b| !b.is_busy()) {
            return Some(idx);
        }
        if buffers.len() >= 3 {
            return None;
        }
        let fresh = ShmFrameBuffer::create(shm, qh, size.0, size.1)?;
        buffers.push(fresh);
        Some(buffers.len() - 1)
    }
}
