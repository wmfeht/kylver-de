// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt,
    },
    path::PathBuf,
};

use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use thiserror::Error;
use wayland_client::{
    Dispatch, Proxy, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
    },
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

mod allocator;
mod descriptor;
mod format;
mod sync;

pub use allocator::{AllocatedDmabuf, DmabufAllocatorBackend, GbmAllocator};
pub use descriptor::{
    DEFAULT_DRM_DEVICE_DIR, DEFAULT_SYSFS_DEV_CHAR_DIR, DmabufDescriptor, DmabufPlane,
    MAX_DMABUF_PLANES, decode_dmabuf_dev_t, decode_dmabuf_modifiers, plane_byte_size,
    resolve_render_node_for_dev_t, resolve_render_node_in_dir, resolve_render_node_in_dirs,
};
pub use format::{
    BufferAllocationKind, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DmabufFormatOffer,
    FrameGeometry, NegotiatedFormat, PixelFormat, PlaneGeometry, compute_frame_geometry,
    intersect_modifiers,
};
pub use sync::{
    DMA_BUF_IOCTL_EXPORT_SYNC_FILE, DMA_BUF_IOCTL_IMPORT_SYNC_FILE, DMA_BUF_SYNC_READ,
    DMA_BUF_SYNC_WRITE, DRM_IOCTL_SYNCOBJ_CREATE, DRM_IOCTL_SYNCOBJ_DESTROY,
    DRM_IOCTL_SYNCOBJ_EVENTFD, DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD,
    DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL, DRM_IOCTL_SYNCOBJ_TRANSFER, DRM_SYNCOBJ_CREATE_SIGNALED,
    DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_EXPORT_SYNC_FILE, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE,
    DmabufSyncFileExport, SyncOps, TimelineCursor, export_dmabuf_sync_file,
    export_dmabuf_sync_file_with_ops, import_dmabuf_sync_file, import_dmabuf_sync_file_with_ops,
    is_sync_ioctl_unsupported, syncobj_create, syncobj_create_with_ops, syncobj_destroy,
    syncobj_destroy_with_ops, syncobj_eventfd, syncobj_eventfd_with_ops, syncobj_fd_to_handle,
    syncobj_fd_to_handle_with_ops, syncobj_handle_to_fd, syncobj_handle_to_fd_with_ops,
    syncobj_timeline_signal, syncobj_timeline_signal_with_ops, syncobj_transfer,
    syncobj_transfer_with_ops,
};

pub const DEFAULT_POOL_SLOTS: usize = 4;

pub const MAX_POOL_SLOTS: usize = 8;

#[derive(Debug, Error)]
pub enum PoolError {
    #[error("invalid frame geometry {width}x{height}: {reason}")]
    InvalidGeometry {
        width: u32,
        height: u32,
        reason: &'static str,
    },
    #[error("checked arithmetic overflow for {width}x{height} during {operation}")]
    ArithmeticOverflow {
        width: u32,
        height: u32,
        operation: &'static str,
    },
    #[error("invalid buffer pool slot count {requested} (valid range: 1..={MAX_POOL_SLOTS})")]
    InvalidSlotCount { requested: usize },
    #[error("buffer slot index {index} out of range (pool has {slot_count} slots)")]
    InvalidSlotIndex { index: usize, slot_count: usize },
    #[error("invalid buffer slot {index} transition from {from:?} to {to:?}")]
    InvalidSlotTransition {
        index: usize,
        from: BufferSlotState,
        to: BufferSlotState,
    },
    #[error("no compatible capture pixel format found between compositor and consumer")]
    NoCompatibleFormat,
    #[error("format {format:?} cannot be converted to RGBA8 on CPU (requires packed 8-bit RGB)")]
    UnsupportedCpuConversion { format: PixelFormat },
    #[error("invalid DMA-BUF descriptor: {0}")]
    InvalidDmabufDescriptor(&'static str),
    #[error("buffer too small: expected at least {expected} bytes, got {actual}")]
    BufferTooSmall { expected: usize, actual: usize },
    #[error("memfd_create failed: {0}")]
    MemfdCreate(#[source] io::Error),
    #[error("memfd ftruncate failed: {0}")]
    MemfdTruncate(#[source] io::Error),
    #[error("failed to duplicate buffer FD with CLOEXEC: {0}")]
    FdDup(#[source] io::Error),
    #[error("memfd I/O failed: {0}")]
    MemfdIo(#[source] io::Error),
    #[error("zwp_linux_dmabuf_v1 version {version} does not support create_immed (requires >= 2)")]
    UnsupportedDmabufVersion { version: u32 },
    #[error("no DRM render node resolved for device {dev_t:?}")]
    NoRenderNode { dev_t: Option<u64> },
    #[error("failed to open DRM render node {path}: {source}")]
    RenderNodeOpen {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to create GBM device for {path}: {source}")]
    GbmDeviceCreate {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("pixel format fourcc 0x{fourcc:08x} is not supported by drm-fourcc")]
    UnsupportedGbmFormat { fourcc: u32 },
    #[error("GBM buffer allocation failed for {format:?} (modifier 0x{modifier:016x}): {source}")]
    GbmAllocation {
        format: PixelFormat,
        modifier: u64,
        #[source]
        source: io::Error,
    },
    #[error("GBM returned invalid plane count {count} (valid range: 1..={MAX_DMABUF_PLANES})")]
    GbmInvalidPlaneCount { count: u32 },
    #[error("failed to export DMA-BUF fd for GBM plane {plane_idx}")]
    GbmFdExport { plane_idx: u32 },
    #[error("syncobj timeline point overflow")]
    TimelinePointOverflow,
    #[error("syncobj timeline point {requested} must be strictly greater than {previous}")]
    NonMonotonicTimelinePoint { previous: u64, requested: u64 },
}

#[must_use]
pub const fn fourcc_code(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

impl PixelFormat {
    pub fn convert_to_rgba8(
        self,
        src: &[u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<Vec<u8>, PoolError> {
        let source = format::SourceFrame {
            width,
            height,
            stride,
            format: self,
        };
        source.convert_to_rgba8(src)
    }
}

pub fn select_capture_format(
    width: u32,
    height: u32,
    compositor_dmabuf: &[DmabufFormatOffer],
    consumer_dmabuf: &[DmabufFormatOffer],
    compositor_shm: &[wl_shm::Format],
    allow_dmabuf: bool,
) -> Result<NegotiatedFormat, PoolError> {
    let dmabuf = if allow_dmabuf {
        format::preferred_dmabuf(compositor_dmabuf, consumer_dmabuf)
    } else {
        None
    };
    let (format, allocation) = dmabuf
        .or_else(|| {
            PixelFormat::PREFERRED_ORDER
                .into_iter()
                .find(|format| compositor_shm.contains(&format.to_wl_shm()))
                .map(|format| (format, BufferAllocationKind::MemFd))
        })
        .ok_or(PoolError::NoCompatibleFormat)?;
    Ok(NegotiatedFormat {
        format,
        geometry: compute_frame_geometry(width, height, format)?,
        allocation,
    })
}

pub fn import_dmabuf_wl_buffer<D, PU, BU>(
    dmabuf_global: &ZwpLinuxDmabufV1,
    desc: &DmabufDescriptor,
    qh: &QueueHandle<D>,
    params_udata: PU,
    buffer_udata: BU,
) -> Result<WlBuffer, PoolError>
where
    D: Dispatch<ZwpLinuxBufferParamsV1, PU> + Dispatch<WlBuffer, BU> + 'static,
    PU: Send + Sync + 'static,
    BU: Send + Sync + 'static,
{
    let version = dmabuf_global.version();
    if version < 2 {
        return Err(PoolError::UnsupportedDmabufVersion { version });
    }
    let geom = desc.validate()?;
    let modifier_hi = (desc.modifier >> 32) as u32;
    let modifier_lo = desc.modifier as u32;

    let params = dmabuf_global.create_params(qh, params_udata);
    for plane in &desc.planes {
        params.add(
            plane.fd.as_fd(),
            plane.plane_idx,
            plane.offset,
            plane.stride,
            modifier_hi,
            modifier_lo,
        );
    }

    let buffer = params.create_immed(
        geom.width_i32(),
        geom.height_i32(),
        desc.format.to_fourcc(),
        zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
        buffer_udata,
    );
    params.destroy();
    Ok(buffer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferSlotState {
    Free,
    Capturing,
    QueuedInPipeWire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSlotCounts {
    pub free: usize,
    pub capturing: usize,
    pub queued_in_pipewire: usize,
}

#[derive(Debug)]
pub struct ShmBufferSlot {
    index: usize,
    file: File,
    geometry: FrameGeometry,
    format: PixelFormat,
    state: BufferSlotState,
    wl_pool: Option<WlShmPool>,
    wl_buffer: Option<WlBuffer>,
}

impl ShmBufferSlot {
    fn allocate(
        index: usize,
        geometry: FrameGeometry,
        format: PixelFormat,
    ) -> Result<Self, PoolError> {
        let name = format!("kylver-portal-shm-{index}");
        let owned_fd = memfd_create(name, MemfdFlags::CLOEXEC)
            .map_err(|err| PoolError::MemfdCreate(io::Error::from(err)))?;
        let byte_size_u64 =
            u64::try_from(geometry.byte_size).map_err(|_| PoolError::ArithmeticOverflow {
                width: geometry.width,
                height: geometry.height,
                operation: "byte_size to u64",
            })?;
        ftruncate(&owned_fd, byte_size_u64)
            .map_err(|err| PoolError::MemfdTruncate(io::Error::from(err)))?;

        Ok(Self {
            index,
            file: File::from(owned_fd),
            geometry,
            format,
            state: BufferSlotState::Free,
            wl_pool: None,
            wl_buffer: None,
        })
    }

    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    #[must_use]
    pub const fn geometry(&self) -> FrameGeometry {
        self.geometry
    }

    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    #[must_use]
    pub const fn state(&self) -> BufferSlotState {
        self.state
    }

    pub fn dup_cloexec_fd(&self) -> Result<OwnedFd, PoolError> {
        self.file
            .as_fd()
            .try_clone_to_owned()
            .map_err(PoolError::FdDup)
    }

    pub fn read_bytes(&self, out: &mut [u8]) -> Result<(), PoolError> {
        if out.len() < self.geometry.byte_size {
            return Err(PoolError::BufferTooSmall {
                expected: self.geometry.byte_size,
                actual: out.len(),
            });
        }
        self.file
            .read_exact_at(&mut out[..self.geometry.byte_size], 0)
            .map_err(PoolError::MemfdIo)
    }

    pub fn read_rgba8(&self) -> Result<Vec<u8>, PoolError> {
        let mut raw = vec![0_u8; self.geometry.byte_size];
        self.read_bytes(&mut raw)?;
        self.format.convert_to_rgba8(
            &raw,
            self.geometry.width,
            self.geometry.height,
            self.geometry.stride,
        )
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<(), PoolError> {
        if data.len() > self.geometry.byte_size {
            return Err(PoolError::BufferTooSmall {
                expected: data.len(),
                actual: self.geometry.byte_size,
            });
        }
        self.file.write_all_at(data, 0).map_err(PoolError::MemfdIo)
    }

    pub fn ensure_wl_buffer<D, PU, BU>(
        &mut self,
        shm: &WlShm,
        qh: &QueueHandle<D>,
        pool_udata: PU,
        buffer_udata: BU,
    ) -> WlBuffer
    where
        D: Dispatch<WlShmPool, PU> + Dispatch<WlBuffer, BU> + 'static,
        PU: Send + Sync + 'static,
        BU: Send + Sync + 'static,
    {
        if let Some(ref buffer) = self.wl_buffer
            && buffer.is_alive()
        {
            return buffer.clone();
        }
        self.destroy_wayland();

        let pool = shm.create_pool(
            self.file.as_fd(),
            self.geometry.byte_size_i32(),
            qh,
            pool_udata,
        );
        let buffer = pool.create_buffer(
            0,
            self.geometry.width_i32(),
            self.geometry.height_i32(),
            self.geometry.stride_i32(),
            self.format.to_wl_shm(),
            qh,
            buffer_udata,
        );
        self.wl_pool = Some(pool);
        self.wl_buffer = Some(buffer.clone());
        buffer
    }

    pub fn destroy_wayland(&mut self) {
        if let Some(buffer) = self.wl_buffer.take() {
            buffer.destroy();
        }
        if let Some(pool) = self.wl_pool.take() {
            pool.destroy();
        }
    }
}

impl Drop for ShmBufferSlot {
    fn drop(&mut self) {
        self.destroy_wayland();
    }
}

#[derive(Debug)]
pub struct ShmBufferPool {
    slots: Vec<ShmBufferSlot>,
    geometry: FrameGeometry,
    format: PixelFormat,
    generation: u64,
}

impl ShmBufferPool {
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        slot_count: usize,
    ) -> Result<Self, PoolError> {
        if slot_count == 0 || slot_count > MAX_POOL_SLOTS {
            return Err(PoolError::InvalidSlotCount {
                requested: slot_count,
            });
        }
        let geometry = compute_frame_geometry(width, height, format)?;
        let mut slots = Vec::with_capacity(slot_count);
        for index in 0..slot_count {
            slots.push(ShmBufferSlot::allocate(index, geometry, format)?);
        }
        Ok(Self {
            slots,
            geometry,
            format,
            generation: 1,
        })
    }

    pub fn new_default(width: u32, height: u32, format: PixelFormat) -> Result<Self, PoolError> {
        Self::new(width, height, format, DEFAULT_POOL_SLOTS)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    #[must_use]
    pub const fn geometry(&self) -> FrameGeometry {
        self.geometry
    }

    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn counts(&self) -> PoolSlotCounts {
        let mut free = 0;
        let mut capturing = 0;
        let mut queued_in_pipewire = 0;
        for slot in &self.slots {
            match slot.state {
                BufferSlotState::Free => free += 1,
                BufferSlotState::Capturing => capturing += 1,
                BufferSlotState::QueuedInPipeWire => queued_in_pipewire += 1,
            }
        }
        PoolSlotCounts {
            free,
            capturing,
            queued_in_pipewire,
        }
    }

    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&ShmBufferSlot> {
        self.slots.get(index)
    }

    #[must_use]
    pub fn slot_mut(&mut self, index: usize) -> Option<&mut ShmBufferSlot> {
        self.slots.get_mut(index)
    }

    pub fn acquire_for_capture(&mut self) -> Option<usize> {
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.state == BufferSlotState::Free)?;
        slot.state = BufferSlotState::Capturing;
        Some(slot.index)
    }

    pub fn mark_queued_in_pipewire(&mut self, index: usize) -> Result<(), PoolError> {
        let slot_count = self.slots.len();
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(PoolError::InvalidSlotIndex { index, slot_count })?;
        if slot.state != BufferSlotState::Capturing {
            return Err(PoolError::InvalidSlotTransition {
                index,
                from: slot.state,
                to: BufferSlotState::QueuedInPipeWire,
            });
        }
        slot.state = BufferSlotState::QueuedInPipeWire;
        Ok(())
    }

    pub fn release_slot(&mut self, index: usize) -> Result<(), PoolError> {
        let slot_count = self.slots.len();
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(PoolError::InvalidSlotIndex { index, slot_count })?;
        if slot.state == BufferSlotState::Free {
            return Err(PoolError::InvalidSlotTransition {
                index,
                from: slot.state,
                to: BufferSlotState::Free,
            });
        }
        slot.state = BufferSlotState::Free;
        Ok(())
    }

    pub fn resize(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<(), PoolError> {
        let new_geometry = compute_frame_geometry(width, height, format)?;
        if new_geometry == self.geometry && format == self.format {
            return Ok(());
        }

        let slot_count = self.slots.len();
        let mut new_slots = Vec::with_capacity(slot_count);
        for index in 0..slot_count {
            new_slots.push(ShmBufferSlot::allocate(index, new_geometry, format)?);
        }

        for slot in &mut self.slots {
            slot.destroy_wayland();
        }
        self.slots = new_slots;
        self.geometry = new_geometry;
        self.format = format;
        self.generation = self.generation.saturating_add(1);
        Ok(())
    }

    pub fn destroy_wayland(&mut self) {
        for slot in &mut self.slots {
            slot.destroy_wayland();
        }
    }
}

#[derive(Debug)]
pub struct ExternalBufferSlot {
    wl_buffer: WlBuffer,
    wl_pool: Option<WlShmPool>,
}

impl ExternalBufferSlot {
    #[must_use]
    pub const fn new(wl_buffer: WlBuffer, wl_pool: Option<WlShmPool>) -> Self {
        Self { wl_buffer, wl_pool }
    }

    #[must_use]
    pub const fn wl_buffer(&self) -> &WlBuffer {
        &self.wl_buffer
    }

    #[must_use]
    pub const fn wl_pool(&self) -> Option<&WlShmPool> {
        self.wl_pool.as_ref()
    }
}

impl Drop for ExternalBufferSlot {
    fn drop(&mut self) {
        self.wl_buffer.destroy();
        if let Some(pool) = self.wl_pool.take() {
            pool.destroy();
        }
    }
}

#[derive(Debug, Default)]
pub struct ExternalSlotRegistry {
    slots: HashMap<u64, ExternalBufferSlot>,
}

impl ExternalSlotRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn insert(&mut self, slot_id: u64, wl_buffer: WlBuffer, wl_pool: Option<WlShmPool>) {
        // Dropping any displaced ExternalBufferSlot destroys its WlBuffer and optional WlShmPool.
        let _ = self
            .slots
            .insert(slot_id, ExternalBufferSlot::new(wl_buffer, wl_pool));
    }

    #[must_use]
    pub fn get(&self, slot_id: u64) -> Option<&WlBuffer> {
        self.slots.get(&slot_id).map(ExternalBufferSlot::wl_buffer)
    }

    #[must_use]
    pub fn get_slot(&self, slot_id: u64) -> Option<&ExternalBufferSlot> {
        self.slots.get(&slot_id)
    }

    pub fn remove(&mut self, slot_id: u64) -> bool {
        self.slots.remove(&slot_id).is_some()
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

#[cfg(test)]
mod tests;
