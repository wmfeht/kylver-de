// SPDX-License-Identifier: MIT

//! Reusable DMA-BUF descriptor plumbing and `memfd`-backed SHM buffer pool for `kylver-portal`.
//!
//! Provides two coordinated capture buffer paths for `ext-image-copy-capture-v1` → PipeWire
//! video streaming:
//!
//! - **DMA-BUF path:** Pure DRM FourCC ↔ `SPA_VIDEO_FORMAT` ↔ `wl_shm::Format` mapping,
//!   DRM format modifier intersection with `DRM_FORMAT_MOD_INVALID` fallback semantics,
//!   `/dev/dri/renderD*` device resolution by `dev_t`, and `zwp_linux_dmabuf_v1` `wl_buffer`
//!   import from supplied DMA-BUF plane descriptors.
//! - **SHM (`memfd`) fallback path:** 3-slot reusable buffer pool ([`DEFAULT_POOL_SLOTS`]) backed
//!   by `CLOEXEC` anonymous `memfd_create` descriptors exported simultaneously as
//!   `wl_shm_pool`/`wl_buffer` to the Wayland compositor and as `dup`ped `CLOEXEC` FDs for
//!   PipeWire `SPA_DATA_MemFd` — zero extra memcpy between capture and PipeWire delivery.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::FileExt,
    },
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

mod descriptor;
mod format;

pub use descriptor::{
    DEFAULT_DRM_DEVICE_DIR, DmabufDescriptor, DmabufPlane, MAX_DMABUF_PLANES, decode_dmabuf_dev_t,
    decode_dmabuf_modifiers, resolve_render_node_for_dev_t, resolve_render_node_in_dir,
};
pub use format::{
    BufferAllocationKind, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DmabufFormatOffer,
    FrameGeometry, NegotiatedFormat, PixelFormat, compute_frame_geometry, intersect_modifiers,
};

/// Default number of reusable buffer slots per capture stream.
pub const DEFAULT_POOL_SLOTS: usize = 3;

/// Upper bound on reusable buffer slots permitted in a single [`ShmBufferPool`].
pub const MAX_POOL_SLOTS: usize = 8;

/// Errors produced during format negotiation, geometry validation, DMA-BUF import, or `memfd`
/// pool operations.
#[derive(Debug, Error)]
pub enum PoolError {
    /// Frame dimensions or stride are invalid (zero, negative, or inconsistent).
    #[error("invalid frame geometry {width}x{height}: {reason}")]
    InvalidGeometry {
        /// Requested frame width in pixels.
        width: u32,
        /// Requested frame height in pixels.
        height: u32,
        /// Human-readable validation failure reason.
        reason: &'static str,
    },
    /// Checked arithmetic overflow occurred while computing stride or buffer byte size.
    #[error("checked arithmetic overflow for {width}x{height} during {operation}")]
    ArithmeticOverflow {
        /// Requested frame width in pixels.
        width: u32,
        /// Requested frame height in pixels.
        height: u32,
        /// Name of the checked operation that overflowed.
        operation: &'static str,
    },
    /// Pool slot count was zero or exceeded [`MAX_POOL_SLOTS`].
    #[error("invalid buffer pool slot count {requested} (valid range: 1..={MAX_POOL_SLOTS})")]
    InvalidSlotCount {
        /// Caller-requested slot count.
        requested: usize,
    },
    /// Buffer slot index was out of range for the pool.
    #[error("buffer slot index {index} out of range (pool has {slot_count} slots)")]
    InvalidSlotIndex {
        /// Requested slot index.
        index: usize,
        /// Current slot count in the pool.
        slot_count: usize,
    },
    /// Buffer slot state transition violated the `Free -> Capturing -> QueuedInPipeWire -> Free`
    /// lifecycle.
    #[error("invalid buffer slot {index} transition from {from:?} to {to:?}")]
    InvalidSlotTransition {
        /// Slot index involved in the transition.
        index: usize,
        /// Current slot state.
        from: BufferSlotState,
        /// Attempted target slot state.
        to: BufferSlotState,
    },
    /// Neither DMA-BUF nor SHM yielded a mutually supported pixel format.
    #[error("no compatible capture pixel format found between compositor and consumer")]
    NoCompatibleFormat,
    /// Provided DMA-BUF descriptor was invalid (empty planes, too many planes, or mismatched
    /// geometry).
    #[error("invalid DMA-BUF descriptor: {0}")]
    InvalidDmabufDescriptor(&'static str),
    /// Supplied byte slice was smaller than required by the frame geometry.
    #[error("buffer too small: expected at least {expected} bytes, got {actual}")]
    BufferTooSmall {
        /// Minimum required byte count.
        expected: usize,
        /// Actual provided byte count.
        actual: usize,
    },
    /// `memfd_create` system call failed.
    #[error("memfd_create failed: {0}")]
    MemfdCreate(#[source] io::Error),
    /// `ftruncate` on a newly allocated `memfd` failed.
    #[error("memfd ftruncate failed: {0}")]
    MemfdTruncate(#[source] io::Error),
    /// Duplicating a buffer FD with `CLOEXEC` failed.
    #[error("failed to duplicate buffer FD with CLOEXEC: {0}")]
    FdDup(#[source] io::Error),
    /// Reading or writing `memfd` buffer bytes failed.
    #[error("memfd I/O failed: {0}")]
    MemfdIo(#[source] io::Error),
    /// `zwp_linux_dmabuf_v1` global version does not support `create_immed` (requires v2+).
    #[error("zwp_linux_dmabuf_v1 version {version} does not support create_immed (requires >= 2)")]
    UnsupportedDmabufVersion {
        /// Bound `zwp_linux_dmabuf_v1` protocol version.
        version: u32,
    },
}

/// Constructs a 32-bit DRM FourCC code from four ASCII bytes.
#[must_use]
pub const fn fourcc_code(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

impl PixelFormat {
    /// Converts a raw pixel buffer laid out in `self` with row pitch `stride` into tightly packed
    /// `RGBA8` (`[R, G, B, A]`) bytes suitable for [`image::RgbaImage`] and PNG encoding.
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

/// Negotiates the best capture format and transport (`Dmabuf` vs `MemFd`) between compositor
/// session constraints and consumer offers.
///
/// When `allow_dmabuf` is `true`, prefers a shared DMA-BUF `(fourcc, modifier)` pair — preferring
/// concrete modifiers ahead of [`DRM_FORMAT_MOD_INVALID`]. When DMA-BUF is disabled, unavailable
/// (e.g. `llvmpipe`/headless), or has no compatible modifier intersection, falls back cleanly to
/// `memfd` SHM using the compositor's advertised `wl_shm::Format` list.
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

/// Imports a validated [`DmabufDescriptor`] into the Wayland compositor as a `wl_buffer` via
/// `zwp_linux_dmabuf_v1::create_params` + `zwp_linux_buffer_params_v1::create_immed`.
///
/// The temporary `zwp_linux_buffer_params_v1` object is destroyed immediately after `create_immed`.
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

/// Ownership state of a single slot inside [`ShmBufferPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferSlotState {
    /// Slot is idle and available for the next Wayland capture frame.
    Free,
    /// Slot is currently attached to an in-flight `ext_image_copy_capture_frame_v1`.
    Capturing,
    /// Slot has been handed to PipeWire (`SPA_DATA_MemFd`) and awaits consumer release.
    QueuedInPipeWire,
}

/// Summary count of buffer slots in each [`BufferSlotState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSlotCounts {
    /// Number of slots currently [`BufferSlotState::Free`].
    pub free: usize,
    /// Number of slots currently [`BufferSlotState::Capturing`].
    pub capturing: usize,
    /// Number of slots currently [`BufferSlotState::QueuedInPipeWire`].
    pub queued_in_pipewire: usize,
}

/// A single `memfd`-backed shared-memory capture buffer slot.
///
/// Backed by an anonymous `CLOEXEC` `memfd` sized to `geometry.byte_size`, lazily bound as a
/// Wayland `wl_shm_pool`/`wl_buffer` pair and exportable via [`Self::dup_cloexec_fd`] directly
/// into PipeWire `SPA_DATA_MemFd`.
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

    /// Returns this slot's zero-based pool index.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Returns the validated frame geometry of this slot.
    #[must_use]
    pub const fn geometry(&self) -> FrameGeometry {
        self.geometry
    }

    /// Returns the pixel format of this slot.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Returns the current lifecycle state of this slot.
    #[must_use]
    pub const fn state(&self) -> BufferSlotState {
        self.state
    }

    /// Returns a `CLOEXEC`-duplicated [`OwnedFd`] pointing to the underlying `memfd`, suitable
    /// for zero-copy export into PipeWire `SPA_DATA_MemFd`.
    pub fn dup_cloexec_fd(&self) -> Result<OwnedFd, PoolError> {
        self.file
            .as_fd()
            .try_clone_to_owned()
            .map_err(PoolError::FdDup)
    }

    /// Reads the raw pixel bytes from offset `0` of this slot's `memfd` into `out`.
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

    /// Reads this slot's `memfd` pixels and converts them into tightly packed `RGBA8` bytes.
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

    /// Writes raw pixel bytes at offset `0` of this slot's `memfd`.
    pub fn write_bytes(&self, data: &[u8]) -> Result<(), PoolError> {
        if data.len() > self.geometry.byte_size {
            return Err(PoolError::BufferTooSmall {
                expected: data.len(),
                actual: self.geometry.byte_size,
            });
        }
        self.file.write_all_at(data, 0).map_err(PoolError::MemfdIo)
    }

    /// Creates (or returns the cached) Wayland `wl_buffer` backed by this slot's `memfd`.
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

    /// Destroys any attached Wayland `wl_buffer` and `wl_shm_pool` proxies.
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

/// Reusable multi-slot `memfd` SHM buffer pool for a single screen or window capture stream.
#[derive(Debug)]
pub struct ShmBufferPool {
    slots: Vec<ShmBufferSlot>,
    geometry: FrameGeometry,
    format: PixelFormat,
    generation: u64,
}

impl ShmBufferPool {
    /// Allocates a new `memfd` buffer pool with `slot_count` slots (`1..=MAX_POOL_SLOTS`).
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

    /// Allocates a new `memfd` buffer pool with [`DEFAULT_POOL_SLOTS`] (`3`) reusable slots.
    pub fn new_default(width: u32, height: u32, format: PixelFormat) -> Result<Self, PoolError> {
        Self::new(width, height, format, DEFAULT_POOL_SLOTS)
    }

    /// Returns the number of slots in this pool.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` when the pool contains zero slots (always `false` for valid pools).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Returns the current validated frame geometry.
    #[must_use]
    pub const fn geometry(&self) -> FrameGeometry {
        self.geometry
    }

    /// Returns the current pixel format.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Returns the monotonic generation counter incremented on every [`Self::resize`].
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns counts of slots in each [`BufferSlotState`].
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

    /// Returns an immutable reference to slot `index`, if in range.
    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&ShmBufferSlot> {
        self.slots.get(index)
    }

    /// Returns a mutable reference to slot `index`, if in range.
    #[must_use]
    pub fn slot_mut(&mut self, index: usize) -> Option<&mut ShmBufferSlot> {
        self.slots.get_mut(index)
    }

    /// Borrows the first [`BufferSlotState::Free`] slot, transitioning it to
    /// [`BufferSlotState::Capturing`].
    ///
    /// Returns `None` if all slots are currently busy capturing or queued in PipeWire.
    pub fn acquire_for_capture(&mut self) -> Option<usize> {
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.state == BufferSlotState::Free)?;
        slot.state = BufferSlotState::Capturing;
        Some(slot.index)
    }

    /// Transitions slot `index` from [`BufferSlotState::Capturing`] to
    /// [`BufferSlotState::QueuedInPipeWire`] once Wayland capture completes and the FD is handed
    /// off to PipeWire.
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

    /// Returns slot `index` back to [`BufferSlotState::Free`] after capture failure, one-shot
    /// completion, or PipeWire buffer release.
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

    /// Reallocates all slots for a new `(width, height, format)`, cleanly destroying all previous
    /// Wayland proxies and `memfd` descriptors and advancing [`Self::generation`].
    ///
    /// If the new geometry is invalid or allocation fails, the existing pool remains intact.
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

    /// Explicitly destroys Wayland proxies across all slots before disconnecting.
    pub fn destroy_wayland(&mut self) {
        for slot in &mut self.slots {
            slot.destroy_wayland();
        }
    }
}

#[cfg(test)]
mod tests;
