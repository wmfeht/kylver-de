//! Pooled double-buffered async and synchronous offscreen texture capture readback.
//!
//! Copies an arbitrary validated crop rectangle `[x, y, width, height]` from a composited
//! `wgpu::Texture` into a pooled `wgpu::Buffer` (`COPY_DST | MAP_READ`) staging ring, strips
//! `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` (256-byte) row pitch padding, converts BGRA8 sources to
//! RGBA8 when required, and forces opaque alpha (`255`) so PNG screenshots and H.264 video
//! recordings never appear transparent over dark applications.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytemuck::{Pod, Zeroable};
use tracing::warn;

use crate::client_import::MAX_DMABUF_PLANES;
use crate::device::{DrmFormatModifier, VulkanHostContext};
use crate::dmabuf_bridge::{
    CaptureTargetAccessMode, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, encode_capture_target_acquire, encode_capture_target_release,
    import_capture_dmabuf_target,
};
use crate::error::GpuError;
use crate::format_table::{
    ClientFormatInfo, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, fourcc_to_client_format,
};
use crate::scanout_target::ScanoutDmabufDesc;

/// Default number of pooled staging buffer slots in [`AsyncCaptureReadback`] (double-buffered).
pub const DEFAULT_CAPTURE_SLOT_COUNT: usize = 2;

/// Bytes per pixel for 8-bit 4-channel capture formats (`RGBA8` / `BGRA8`).
const BYTES_PER_PIXEL: u32 = 4;

/// Crop rectangle in output texture pixel coordinates for capture readback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureCropRect {
    /// Left X offset in pixels from the source texture origin.
    pub x: u32,
    /// Top Y offset in pixels from the source texture origin.
    pub y: u32,
    /// Crop width in pixels (must be non-zero).
    pub width: u32,
    /// Crop height in pixels (must be non-zero).
    pub height: u32,
}

impl CaptureCropRect {
    /// Creates a new [`CaptureCropRect`] at `(x, y)` with pixel dimensions `(width, height)`.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a full-frame [`CaptureCropRect`] covering `(0, 0, width, height)`.
    #[must_use]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Validates that this crop rectangle is non-empty and fits completely within `src_size`.
    ///
    /// # Errors
    /// Returns [`GpuError::InvalidDimensions`] if `src_size` has a zero dimension, if `self.width`
    /// or `self.height` is zero, or if `x + width > src_w` or `y + height > src_h` (including
    /// integer overflow).
    pub fn validate(&self, src_size: (u32, u32)) -> Result<(), GpuError> {
        let (src_w, src_h) = src_size;
        if src_w == 0 || src_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: src_w,
                height: src_h,
            });
        }
        if self.width == 0 || self.height == 0 {
            return Err(GpuError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        let Some(end_x) = self.x.checked_add(self.width) else {
            return Err(GpuError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        };
        let Some(end_y) = self.y.checked_add(self.height) else {
            return Err(GpuError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        };
        if end_x > src_w || end_y > src_h {
            return Err(GpuError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        Ok(())
    }
}

/// Source-texture pixel unpacking strategy normalizing capture output to opaque RGBA8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapturePixelFormat {
    /// Source texture stores `R, G, B, A` bytes (`Rgba8Unorm` / `Rgba8UnormSrgb`); alpha is forced
    /// to `255`.
    Rgba8Opaque,
    /// Source texture stores `B, G, R, A` bytes (`Bgra8Unorm` / `Bgra8UnormSrgb`); red and blue
    /// channels are swapped to RGBA8 and alpha is forced to `255`.
    Bgra8ToRgba8Opaque,
}

impl CapturePixelFormat {
    /// Resolves the [`CapturePixelFormat`] for an 8-bit RGBA or BGRA `wgpu::TextureFormat`.
    ///
    /// # Errors
    /// Returns [`GpuError::SurfacePresent`] if `format` is not an 8-bit RGBA or BGRA texture
    /// format supported by capture readback.
    pub fn from_wgpu_format(format: wgpu::TextureFormat) -> Result<Self, GpuError> {
        match format {
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => {
                Ok(Self::Rgba8Opaque)
            }
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
                Ok(Self::Bgra8ToRgba8Opaque)
            }
            other => Err(GpuError::SurfacePresent(format!(
                "unsupported capture source texture format {other:?}"
            ))),
        }
    }
}

/// Tightly packed opaque RGBA8 pixel buffer produced by [`AsyncCaptureReadback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReadbackResult {
    /// Captured crop width in pixels.
    pub width: u32,
    /// Captured crop height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel bytes (`width * height * 4`), with alpha normalized to `255`.
    pub rgba: Vec<u8>,
}

/// Ticket returned by [`AsyncCaptureReadback::encode_copy`] identifying the staging slot to map
/// once the caller's command encoder has been submitted to the GPU queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureSlotTicket {
    slot_index: usize,
    generation: u64,
}

impl CaptureSlotTicket {
    /// Returns the zero-based staging pool slot index reserved by this ticket.
    #[must_use]
    pub const fn slot_index(&self) -> usize {
        self.slot_index
    }

    /// Returns the monotonic generation token associated with this staging submission.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

/// Computes the overflow-checked row pitch in bytes aligned up to
/// [`wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`] (`256` bytes) for an RGBA8/BGRA8 row of `width` pixels.
///
/// # Errors
/// Returns [`GpuError::InvalidDimensions`] if `width == 0` or if byte-stride arithmetic overflows
/// `u32`.
pub fn aligned_bytes_per_row(width: u32) -> Result<u32, GpuError> {
    if width == 0 {
        return Err(GpuError::InvalidDimensions { width, height: 0 });
    }
    let unpadded = width
        .checked_mul(BYTES_PER_PIXEL)
        .ok_or(GpuError::InvalidDimensions { width, height: 0 })?;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let rem = unpadded % align;
    if rem == 0 {
        Ok(unpadded)
    } else {
        let pad = align - rem;
        unpadded
            .checked_add(pad)
            .ok_or(GpuError::InvalidDimensions { width, height: 0 })
    }
}

fn required_staging_layout(width: u32, height: u32) -> Result<(u32, u64), GpuError> {
    if width == 0 || height == 0 {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    let padded_row = aligned_bytes_per_row(width)?;
    let total_bytes = u64::from(padded_row)
        .checked_mul(u64::from(height))
        .ok_or(GpuError::InvalidDimensions { width, height })?;
    Ok((padded_row, total_bytes))
}

#[derive(Debug, Clone, Copy)]
struct CopyMetadata {
    generation: u64,
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    required_bytes: u64,
    pixel_format: CapturePixelFormat,
}

type MapOutcomeSlot = Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>>;

enum SlotState {
    Idle,
    Encoded(CopyMetadata),
    Mapping {
        meta: CopyMetadata,
        ready: Arc<AtomicBool>,
        outcome: MapOutcomeSlot,
    },
}

impl fmt::Debug for SlotState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("Idle"),
            Self::Encoded(meta) => f.debug_tuple("Encoded").field(meta).finish(),
            Self::Mapping { meta, ready, .. } => f
                .debug_struct("Mapping")
                .field("meta", meta)
                .field("ready", &ready.load(Ordering::Acquire))
                .finish_non_exhaustive(),
        }
    }
}

struct StagingSlot {
    buffer: Option<wgpu::Buffer>,
    capacity_bytes: u64,
    state: SlotState,
}

impl fmt::Debug for StagingSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagingSlot")
            .field("has_buffer", &self.buffer.is_some())
            .field("capacity_bytes", &self.capacity_bytes)
            .field("state", &self.state)
            .finish()
    }
}

impl StagingSlot {
    const fn new() -> Self {
        Self {
            buffer: None,
            capacity_bytes: 0,
            state: SlotState::Idle,
        }
    }

    const fn is_idle(&self) -> bool {
        matches!(self.state, SlotState::Idle)
    }
}

/// Pooled staging-buffer ring supporting both non-blocking double-buffered async capture readback
/// (for 30/60 fps video recording without VSync stalls) and synchronous one-shot readback (for
/// instant screenshots and `zwlr_screencopy_v1`).
#[derive(Debug)]
pub struct AsyncCaptureReadback {
    slots: Vec<StagingSlot>,
    mapping_order: VecDeque<usize>,
    next_slot_cursor: usize,
    next_generation: u64,
    buffer_allocation_count: u64,
}

impl Default for AsyncCaptureReadback {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncCaptureReadback {
    /// Creates a new [`AsyncCaptureReadback`] pool with [`DEFAULT_CAPTURE_SLOT_COUNT`] (`2`)
    /// lazily allocated staging slots.
    #[must_use]
    pub fn new() -> Self {
        Self::with_slot_count(DEFAULT_CAPTURE_SLOT_COUNT)
    }

    /// Creates a new [`AsyncCaptureReadback`] pool with `slot_count` (clamped to at least `1`)
    /// lazily allocated staging slots.
    #[must_use]
    pub fn with_slot_count(slot_count: usize) -> Self {
        let count = slot_count.max(1);
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(StagingSlot::new());
        }
        Self {
            slots,
            mapping_order: VecDeque::with_capacity(count),
            next_slot_cursor: 0,
            next_generation: 1,
            buffer_allocation_count: 0,
        }
    }

    /// Returns the total number of staging slots in the pool.
    #[must_use]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Returns the number of staging slots currently idle and ready for [`Self::encode_copy`].
    #[must_use]
    pub fn idle_slot_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_idle()).count()
    }

    /// Returns the number of staging slots currently encoded or mapping asynchronously.
    #[must_use]
    pub fn in_flight_count(&self) -> usize {
        self.slots.len() - self.idle_slot_count()
    }

    /// Returns the total number of `wgpu::Buffer` staging allocations performed since creation or
    /// the last [`Self::reset_for_gpu_lost`].
    #[must_use]
    pub const fn buffer_allocation_count(&self) -> u64 {
        self.buffer_allocation_count
    }

    /// Discards all cached staging buffers and in-flight state cleanly on `GPU_LOST`.
    pub fn reset_for_gpu_lost(&mut self) {
        self.mapping_order.clear();
        for slot in &mut self.slots {
            slot.buffer = None;
            slot.capacity_bytes = 0;
            slot.state = SlotState::Idle;
        }
        self.next_slot_cursor = 0;
        self.buffer_allocation_count = 0;
    }

    /// Encodes a cropped `copy_texture_to_buffer` command into the caller's `encoder` targeting an
    /// idle pooled staging slot, growing that slot's `wgpu::Buffer` only when `crop` requires more
    /// bytes than its current capacity.
    ///
    /// After submitting `encoder` to `ctx.queue()`, call [`Self::begin_map`] with the returned
    /// [`CaptureSlotTicket`], then poll for completion via [`Self::try_poll_ready`].
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `src_size` does not match `src_texture`'s
    ///   dimensions, or if `src_size` or `crop` is empty or out of bounds.
    /// - Returns [`GpuError::SurfacePresent`] if `src_format` does not match `src_texture`'s
    ///   format, if `src_format` is not an 8-bit RGBA/BGRA format, or if `src_texture` lacks
    ///   [`wgpu::TextureUsages::COPY_SRC`].
    /// - Returns [`GpuError::Poll`] if all staging slots are currently busy.
    pub fn encode_copy(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
    ) -> Result<CaptureSlotTicket, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        crop.validate(src_size)?;
        validate_source_texture(src_texture, src_format, src_size)?;
        let pixel_format = CapturePixelFormat::from_wgpu_format(src_format)?;
        let (padded_bytes_per_row, required_bytes) =
            required_staging_layout(crop.width, crop.height)?;

        let slot_index = self.find_idle_slot().ok_or_else(|| {
            GpuError::Poll("all capture readback staging slots are busy".to_owned())
        })?;

        self.ensure_slot_capacity(ctx, slot_index, required_bytes);

        let generation = self.allocate_generation();
        let meta = CopyMetadata {
            generation,
            width: crop.width,
            height: crop.height,
            padded_bytes_per_row,
            required_bytes,
            pixel_format,
        };

        let slot = &mut self.slots[slot_index];
        let Some(buffer) = slot.buffer.as_ref() else {
            return Err(GpuError::Poll(
                "capture readback staging buffer missing after allocation".to_owned(),
            ));
        };

        encode_texture_crop_copy(encoder, src_texture, buffer, crop, padded_bytes_per_row);
        slot.state = SlotState::Encoded(meta);

        Ok(CaptureSlotTicket {
            slot_index,
            generation,
        })
    }

    /// Initiates asynchronous `MAP_READ` mapping for a slot previously reserved by
    /// [`Self::encode_copy`].
    ///
    /// Call this immediately after `ctx.queue().submit(...)` for the command encoder that recorded
    /// the copy. If `ticket` is stale (for example after [`Self::reset_for_gpu_lost`]), this
    /// method is a safe no-op.
    pub fn begin_map(&mut self, ticket: CaptureSlotTicket) {
        let Some(slot) = self.slots.get_mut(ticket.slot_index) else {
            warn!(
                slot_index = ticket.slot_index,
                "ignoring begin_map for out-of-range capture slot ticket"
            );
            return;
        };

        let SlotState::Encoded(meta) = slot.state else {
            warn!(
                slot_index = ticket.slot_index,
                generation = ticket.generation,
                "ignoring begin_map for capture slot not in Encoded state"
            );
            return;
        };
        if meta.generation != ticket.generation {
            warn!(
                slot_index = ticket.slot_index,
                expected = meta.generation,
                got = ticket.generation,
                "ignoring stale capture slot ticket in begin_map"
            );
            return;
        }

        let Some(buffer) = slot.buffer.as_ref() else {
            slot.state = SlotState::Idle;
            return;
        };

        let ready = Arc::new(AtomicBool::new(false));
        let outcome: MapOutcomeSlot = Arc::new(Mutex::new(None));
        let ready_cb = Arc::clone(&ready);
        let outcome_cb = Arc::clone(&outcome);

        buffer
            .slice(0..meta.required_bytes)
            .map_async(wgpu::MapMode::Read, move |res| {
                let mut guard = outcome_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = Some(res);
                drop(guard);
                ready_cb.store(true, Ordering::Release);
            });

        slot.state = SlotState::Mapping {
            meta,
            ready,
            outcome,
        };
        self.mapping_order.push_back(ticket.slot_index);
    }

    /// Non-blocking poll for the oldest asynchronously mapped capture frame.
    ///
    /// Drives `wgpu` with [`wgpu::PollType::Poll`] (never stalling VSync). When the oldest
    /// in-flight slot has finished mapping, this method strips 256-byte row padding, converts
    /// BGRA8→RGBA8 when needed, forces opaque alpha (`255`), unmaps the staging buffer, returns
    /// the slot to the idle pool, and yields `Ok(Some(result))`.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::Poll`] if `wgpu::Device::poll` fails or if the staging buffer map
    ///   callback reports an error.
    pub fn try_poll_ready(
        &mut self,
        ctx: &VulkanHostContext,
    ) -> Result<Option<CaptureReadbackResult>, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let Some(&slot_index) = self.mapping_order.front() else {
            return Ok(None);
        };

        if let Err(err) = ctx.device().poll(wgpu::PollType::Poll) {
            let _ = self.mapping_order.pop_front();
            self.evict_slot(slot_index);
            return Err(GpuError::Poll(format!(
                "non-blocking capture poll failed: {err}"
            )));
        }

        let is_ready = match &self.slots[slot_index].state {
            SlotState::Mapping { ready, .. } => ready.load(Ordering::Acquire),
            SlotState::Idle | SlotState::Encoded(_) => {
                // Defensive cleanup if state ever diverged.
                let _ = self.mapping_order.pop_front();
                return Ok(None);
            }
        };

        if !is_ready {
            return Ok(None);
        }

        let _ = self.mapping_order.pop_front();
        let prev_state = std::mem::replace(&mut self.slots[slot_index].state, SlotState::Idle);
        let SlotState::Mapping { meta, outcome, .. } = prev_state else {
            return Ok(None);
        };

        let map_result = outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        match map_result {
            Some(Ok(())) => {}
            Some(Err(err)) => {
                self.evict_slot(slot_index);
                return Err(GpuError::Poll(format!(
                    "async capture staging buffer map failed: {err}"
                )));
            }
            None => {
                self.evict_slot(slot_index);
                return Err(GpuError::Poll(
                    "async capture staging buffer signaled ready without outcome".to_owned(),
                ));
            }
        }

        let read_result = {
            let Some(buffer) = self.slots[slot_index].buffer.as_ref() else {
                self.evict_slot(slot_index);
                return Err(GpuError::Poll(
                    "capture staging buffer missing during unpack".to_owned(),
                ));
            };
            match read_mapped_buffer(buffer, meta) {
                Ok(res) => {
                    buffer.unmap();
                    Ok(res)
                }
                Err(err) => Err(err),
            }
        };

        match read_result {
            Ok(res) => Ok(Some(res)),
            Err(err) => {
                self.evict_slot(slot_index);
                Err(err)
            }
        }
    }

    /// Synchronous one-shot region readback for instant screenshots and `zwlr_screencopy_v1`.
    ///
    /// Reuses an idle pooled staging buffer when available (or allocates a one-shot temporary
    /// staging buffer if all async recording slots are currently in flight), submits the copy,
    /// waits for completion, and returns tightly packed opaque RGBA8 bytes.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `src_size` does not match `src_texture`'s
    ///   dimensions, or if `src_size` or `crop` is empty or out of bounds.
    /// - Returns [`GpuError::SurfacePresent`] if `src_format` does not match `src_texture`'s
    ///   format, if `src_format` is not an 8-bit RGBA/BGRA format, or if `src_texture` lacks
    ///   [`wgpu::TextureUsages::COPY_SRC`].
    /// - Returns [`GpuError::Poll`] if waiting for GPU completion or mapping the staging buffer
    ///   fails.
    pub fn read_region_sync(
        &mut self,
        ctx: &VulkanHostContext,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
    ) -> Result<CaptureReadbackResult, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        crop.validate(src_size)?;
        validate_source_texture(src_texture, src_format, src_size)?;
        let pixel_format = CapturePixelFormat::from_wgpu_format(src_format)?;
        let (padded_bytes_per_row, required_bytes) =
            required_staging_layout(crop.width, crop.height)?;

        let meta = CopyMetadata {
            generation: self.allocate_generation(),
            width: crop.width,
            height: crop.height,
            padded_bytes_per_row,
            required_bytes,
            pixel_format,
        };

        // Reuse an idle pooled slot when available; otherwise fall back to an ephemeral staging
        // buffer so an instant screenshot never stalls or clobbers an active async recording ring.
        let pooled_slot = self.find_idle_slot();
        if let Some(slot_index) = pooled_slot {
            self.ensure_slot_capacity(ctx, slot_index, required_bytes);
            let result = {
                let Some(buffer) = self.slots[slot_index].buffer.as_ref() else {
                    self.evict_slot(slot_index);
                    return Err(GpuError::Poll(
                        "capture readback staging buffer missing after allocation".to_owned(),
                    ));
                };
                read_region_sync_with_buffer(ctx, src_texture, buffer, crop, meta)
            };
            if result.is_err() {
                self.evict_slot(slot_index);
            }
            result
        } else {
            let temp_buffer = create_staging_buffer(ctx, required_bytes, "kylver-capture-sync-tmp");
            read_region_sync_with_buffer(ctx, src_texture, &temp_buffer, crop, meta)
        }
    }

    fn evict_slot(&mut self, slot_index: usize) {
        if let Some(slot) = self.slots.get_mut(slot_index) {
            slot.buffer = None;
            slot.capacity_bytes = 0;
            slot.state = SlotState::Idle;
        }
    }

    fn find_idle_slot(&mut self) -> Option<usize> {
        let len = self.slots.len();
        for offset in 0..len {
            let idx = (self.next_slot_cursor + offset) % len;
            if self.slots[idx].is_idle() {
                self.next_slot_cursor = (idx + 1) % len;
                return Some(idx);
            }
        }
        None
    }

    fn ensure_slot_capacity(
        &mut self,
        ctx: &VulkanHostContext,
        slot_index: usize,
        required_bytes: u64,
    ) {
        let slot = &mut self.slots[slot_index];
        if slot.buffer.is_some() && slot.capacity_bytes >= required_bytes {
            return;
        }
        slot.buffer = Some(create_staging_buffer(
            ctx,
            required_bytes,
            "kylver-capture-readback-slot",
        ));
        slot.capacity_bytes = required_bytes;
        self.buffer_allocation_count = self.buffer_allocation_count.saturating_add(1);
    }

    fn allocate_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        generation
    }
}

fn create_staging_buffer(
    ctx: &VulkanHostContext,
    size_bytes: u64,
    label: &'static str,
) -> wgpu::Buffer {
    ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size_bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

fn encode_texture_crop_copy(
    encoder: &mut wgpu::CommandEncoder,
    src_texture: &wgpu::Texture,
    dst_buffer: &wgpu::Buffer,
    crop: CaptureCropRect,
    padded_bytes_per_row: u32,
) {
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: src_texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: crop.x,
                y: crop.y,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: dst_buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(crop.height),
            },
        },
        wgpu::Extent3d {
            width: crop.width,
            height: crop.height,
            depth_or_array_layers: 1,
        },
    );
}

fn read_region_sync_with_buffer(
    ctx: &VulkanHostContext,
    src_texture: &wgpu::Texture,
    buffer: &wgpu::Buffer,
    crop: CaptureCropRect,
    meta: CopyMetadata,
) -> Result<CaptureReadbackResult, GpuError> {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-capture-readback-sync"),
        });
    encode_texture_crop_copy(
        &mut encoder,
        src_texture,
        buffer,
        crop,
        meta.padded_bytes_per_row,
    );
    let submission = ctx.queue().submit(Some(encoder.finish()));

    let outcome: MapOutcomeSlot = Arc::new(Mutex::new(None));
    let outcome_cb = Arc::clone(&outcome);
    buffer
        .slice(0..meta.required_bytes)
        .map_async(wgpu::MapMode::Read, move |res| {
            let mut guard = outcome_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(res);
        });

    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })
        .map_err(|err| GpuError::Poll(format!("synchronous capture poll failed: {err}")))?;

    let map_result = outcome
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();

    match map_result {
        Some(Ok(())) => {}
        Some(Err(err)) => {
            return Err(GpuError::Poll(format!(
                "synchronous capture staging buffer map failed: {err}"
            )));
        }
        None => {
            return Err(GpuError::Poll(
                "synchronous capture staging buffer map callback did not fire".to_owned(),
            ));
        }
    }

    let result = read_mapped_buffer(buffer, meta)?;
    buffer.unmap();
    Ok(result)
}

fn validate_source_texture(
    src_texture: &wgpu::Texture,
    src_format: wgpu::TextureFormat,
    src_size: (u32, u32),
) -> Result<(), GpuError> {
    if (src_texture.width(), src_texture.height()) != src_size {
        return Err(GpuError::InvalidDimensions {
            width: src_size.0,
            height: src_size.1,
        });
    }
    if src_texture.format() != src_format {
        return Err(GpuError::SurfacePresent(format!(
            "capture source texture format mismatch: declared {src_format:?}, actual {:?}",
            src_texture.format()
        )));
    }
    if !src_texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
        return Err(GpuError::SurfacePresent(
            "capture source texture is missing COPY_SRC usage".to_owned(),
        ));
    }
    Ok(())
}

fn read_mapped_buffer(
    buffer: &wgpu::Buffer,
    meta: CopyMetadata,
) -> Result<CaptureReadbackResult, GpuError> {
    let mapped = buffer
        .slice(0..meta.required_bytes)
        .get_mapped_range()
        .map_err(|err| GpuError::Poll(format!("failed to access mapped capture range: {err}")))?;
    let rgba = unpack_rows_to_opaque_rgba(
        &mapped,
        meta.width,
        meta.height,
        meta.padded_bytes_per_row,
        meta.pixel_format,
    );
    drop(mapped);
    Ok(CaptureReadbackResult {
        width: meta.width,
        height: meta.height,
        rgba,
    })
}

fn unpack_rows_to_opaque_rgba(
    mapped: &[u8],
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    pixel_format: CapturePixelFormat,
) -> Vec<u8> {
    let row_bytes = (width as usize) * (BYTES_PER_PIXEL as usize);
    let padded_row = padded_bytes_per_row as usize;
    let mut rgba = vec![0_u8; row_bytes * (height as usize)];

    for row in 0..(height as usize) {
        let src_start = row * padded_row;
        let src_row = &mapped[src_start..src_start + row_bytes];
        let dst_start = row * row_bytes;
        let dst_row = &mut rgba[dst_start..dst_start + row_bytes];

        match pixel_format {
            CapturePixelFormat::Rgba8Opaque => {
                dst_row.copy_from_slice(src_row);
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = u8::MAX;
                }
            }
            CapturePixelFormat::Bgra8ToRgba8Opaque => {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = u8::MAX;
                }
            }
        }
    }

    rgba
}

// ============================================================================
// Zero-Copy GPU-to-DMA-BUF Capture Blitter (`DmabufCaptureBlitter`)
// ============================================================================

/// Embedded WGSL source for the single-pass zero-copy GPU capture blit shader.
pub const CAPTURE_BLIT_WGSL: &str = include_str!("shaders/capture_blit.wgsl");

/// Supported 8-bit Linux DRM FourCC codes for zero-copy GPU-to-DMA-BUF capture blits in canonical
/// advertisement order.
const CAPTURE_DMABUF_FOURCCS: [u32; 4] = [
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XRGB8888,
    DRM_FORMAT_ABGR8888,
    DRM_FORMAT_XBGR8888,
];

/// Shader bitflag requesting red/blue channel swizzle in [`CAPTURE_BLIT_WGSL`].
const BLIT_FLAG_SWAP_RB: u32 = 1;
/// Shader bitflag forcing output alpha to `1.0` (used for `XRGB8888` / `XBGR8888`).
const BLIT_FLAG_FORCE_OPAQUE: u32 = 2;
/// Shader bitflag encoding linear RGB to sRGB (used when sampling an sRGB source into a UNORM
/// DMA-BUF capture destination).
const BLIT_FLAG_ENCODE_SRGB: u32 = 4;

/// Renderable/copyable Linux DRM `(fourcc, modifiers)` entry advertised for zero-copy GPU-to-DMA-BUF
/// screen capture (`zwlr_screencopy_v1` v3 and `ext-image-copy-capture-v1`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaptureDmabufFormat {
    /// Linux DRM FourCC pixel format code (`AR24`, `XR24`, `AB24`, or `XB24`).
    pub fourcc: u32,
    /// Deduplicated list of supported DRM format modifiers for [`Self::fourcc`], with
    /// [`DRM_FORMAT_MOD_LINEAR`] placed first when supported.
    pub modifiers: Vec<u64>,
}

/// Filters probed Vulkan [`DrmFormatModifier`] entries into the renderable 8-bit capture formats
/// (`ARGB8888`, `XRGB8888`, `ABGR8888`, `XBGR8888`) suitable for [`DmabufCaptureBlitter`].
///
/// Returns an empty list whenever `supports_dmabuf_export` is `false` (for example on `llvmpipe`
/// software Vulkan or headless fallback contexts), allowing callers to cleanly advertise `wl_shm`
/// only.
#[must_use]
pub fn capture_dmabuf_formats_from_modifiers(
    modifiers: &[DrmFormatModifier],
    supports_dmabuf_export: bool,
) -> Vec<CaptureDmabufFormat> {
    if !supports_dmabuf_export {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(CAPTURE_DMABUF_FOURCCS.len());
    for fourcc in CAPTURE_DMABUF_FOURCCS {
        let mut supported_mods: Vec<u64> = Vec::new();
        let mut has_linear = false;
        for entry in modifiers {
            if entry.fourcc != fourcc || !entry.renderable {
                continue;
            }
            if entry.modifier == DRM_FORMAT_MOD_LINEAR {
                has_linear = true;
            } else if !supported_mods.contains(&entry.modifier) {
                supported_mods.push(entry.modifier);
            }
        }
        if has_linear {
            supported_mods.insert(0, DRM_FORMAT_MOD_LINEAR);
        }
        if !supported_mods.is_empty() {
            out.push(CaptureDmabufFormat {
                fourcc,
                modifiers: supported_mods,
            });
        }
    }
    out
}

/// GPU execution strategy chosen by [`DmabufCaptureBlitter`] for a source/destination format pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureBlitStrategy {
    /// Zero-shader `wgpu::CommandEncoder::copy_texture_to_texture` fast path when source and
    /// destination formats match exactly and neither swizzle nor opaque-alpha forcing is required.
    DirectCopy,
    /// Single-pass fullscreen WGSL blit ([`CAPTURE_BLIT_WGSL`]) handling crop, RGBA/BGRA format
    /// conversion, opaque alpha forcing (`XRGB`/`XBGR`), and sRGB encoding in one GPU pass.
    ShaderBlit,
}

/// Resolved execution plan for a single zero-copy capture blit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureBlitPlan {
    /// Selected GPU execution path ([`CaptureBlitStrategy::DirectCopy`] vs
    /// [`CaptureBlitStrategy::ShaderBlit`]).
    pub strategy: CaptureBlitStrategy,
    /// Whether the WGSL shader should explicitly swap red and blue channels.
    pub swap_rb: bool,
    /// Whether the WGSL shader must force alpha to `1.0` (`XRGB8888` / `XBGR8888`).
    pub force_opaque: bool,
    /// Whether the WGSL shader must encode linear RGB samples back to sRGB (when `src_format` is
    /// `*Srgb` while the destination DMA-BUF is `*Unorm`).
    pub encode_srgb: bool,
}

impl CaptureBlitPlan {
    /// Packs shader flags into the uniform bitmask expected by [`CAPTURE_BLIT_WGSL`].
    #[must_use]
    pub const fn shader_flags(&self) -> u32 {
        let mut flags = 0_u32;
        if self.swap_rb {
            flags |= BLIT_FLAG_SWAP_RB;
        }
        if self.force_opaque {
            flags |= BLIT_FLAG_FORCE_OPAQUE;
        }
        if self.encode_srgb {
            flags |= BLIT_FLAG_ENCODE_SRGB;
        }
        flags
    }
}

/// Summary returned by [`DmabufCaptureBlitter::blit_to_dmabuf`] after GPU completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureBlitReport {
    /// Execution strategy used for the blit.
    pub strategy: CaptureBlitStrategy,
    /// Captured destination width in pixels.
    pub width: u32,
    /// Captured destination height in pixels.
    pub height: u32,
    /// Destination Linux DRM FourCC pixel format.
    pub dst_fourcc: u32,
    /// Destination Linux DRM format modifier.
    pub dst_modifier: u64,
}

/// Returns `true` if `fourcc` is one of the 8-bit 4-channel capture formats supported by
/// [`DmabufCaptureBlitter`] (`ARGB8888`, `XRGB8888`, `ABGR8888`, `XBGR8888`).
#[must_use]
pub const fn is_supported_capture_dmabuf_fourcc(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888
    )
}

/// Validates a client-supplied destination [`ScanoutDmabufDesc`] against `crop` and
/// `max_texture_dimension_2d` purely on the CPU before touching Vulkan.
///
/// # Errors
/// - Returns [`GpuError::InvalidDimensions`] if `desc.width == 0 || desc.height == 0`, if
///   dimensions exceed `max_texture_dimension_2d`, or if `(desc.width, desc.height)` does not
///   match `(crop.width, crop.height)`.
/// - Returns [`GpuError::DmabufImport`] if the FourCC is unsupported for 8-bit capture blits, if
///   the plane count is not in `1..=MAX_DMABUF_PLANES`, if any plane has zero stride, or if a
///   linear/implicit modifier buffer has `planes[0].stride < width * 4`.
pub fn validate_capture_dmabuf_desc(
    desc: &ScanoutDmabufDesc<'_>,
    crop: CaptureCropRect,
    max_texture_dimension_2d: u32,
) -> Result<ClientFormatInfo, GpuError> {
    if desc.width == 0
        || desc.height == 0
        || desc.width > max_texture_dimension_2d
        || desc.height > max_texture_dimension_2d
    {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }
    if desc.width != crop.width || desc.height != crop.height {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }

    if !is_supported_capture_dmabuf_fourcc(desc.fourcc) {
        return Err(GpuError::DmabufImport(format!(
            "unsupported capture destination DRM FourCC {:#010x} ({:?})",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        )));
    }
    let format_info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::DmabufImport(format!(
            "capture destination DRM FourCC {:#010x} missing from format table",
            desc.fourcc
        ))
    })?;

    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::DmabufImport(format!(
            "invalid capture DMA-BUF plane count {} (expected 1..={MAX_DMABUF_PLANES})",
            desc.planes.len()
        )));
    }

    for (idx, plane) in desc.planes.iter().enumerate() {
        if plane.stride == 0 {
            return Err(GpuError::DmabufImport(format!(
                "capture DMA-BUF plane {idx} has zero stride"
            )));
        }
    }

    let min_row_bytes = desc
        .width
        .checked_mul(format_info.bytes_per_pixel)
        .ok_or_else(|| GpuError::DmabufImport("capture row byte size overflow".to_owned()))?;
    if (desc.modifier == DRM_FORMAT_MOD_LINEAR || desc.modifier == DRM_FORMAT_MOD_INVALID)
        && desc.planes[0].stride < min_row_bytes
    {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF plane 0 stride {} is smaller than width * bpp ({min_row_bytes})",
            desc.planes[0].stride
        )));
    }

    Ok(format_info)
}

/// Pure strategy selector choosing between zero-shader [`CaptureBlitStrategy::DirectCopy`] and
/// single-pass WGSL [`CaptureBlitStrategy::ShaderBlit`] for a source texture and capture
/// destination format.
///
/// # Errors
/// Returns [`GpuError::SurfacePresent`] if `src_format` is not an 8-bit RGBA/BGRA format, or
/// [`GpuError::DmabufImport`] if `dst_format` is unsupported or neither execution strategy is
/// satisfied by the available texture usages.
pub fn select_capture_blit_plan(
    src_format: wgpu::TextureFormat,
    src_usage: wgpu::TextureUsages,
    dst_format: ClientFormatInfo,
    dst_supports_copy_dst: bool,
    dst_supports_render_attachment: bool,
) -> Result<CaptureBlitPlan, GpuError> {
    let _ = CapturePixelFormat::from_wgpu_format(src_format)?;
    if !is_supported_capture_dmabuf_fourcc(dst_format.fourcc) {
        return Err(GpuError::DmabufImport(format!(
            "unsupported capture destination FourCC {:#010x}",
            dst_format.fourcc
        )));
    }

    let force_opaque = dst_format.is_opaque;
    let swap_rb = dst_format.swaps_red_blue();
    let encode_srgb = src_format.is_srgb();

    let can_direct_copy = src_format == dst_format.wgpu_format
        && !force_opaque
        && !swap_rb
        && !encode_srgb
        && src_usage.contains(wgpu::TextureUsages::COPY_SRC)
        && dst_supports_copy_dst;

    if can_direct_copy {
        return Ok(CaptureBlitPlan {
            strategy: CaptureBlitStrategy::DirectCopy,
            swap_rb: false,
            force_opaque: false,
            encode_srgb: false,
        });
    }

    if src_usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) && dst_supports_render_attachment {
        return Ok(CaptureBlitPlan {
            strategy: CaptureBlitStrategy::ShaderBlit,
            swap_rb,
            force_opaque,
            encode_srgb,
        });
    }

    Err(GpuError::DmabufImport(format!(
        "cannot blit capture from {src_format:?} (usage {src_usage:?}) into {:?}: direct copy eligible={}, shader blit eligible={}",
        dst_format.fourcc_bytes(),
        can_direct_copy,
        src_usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) && dst_supports_render_attachment
    )))
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct CaptureBlitUniforms {
    crop_origin: [u32; 2],
    src_size: [u32; 2],
    flags: u32,
    _pad: [u32; 3],
}

struct CaptureBlitPipelines {
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    pipeline_bgra8: wgpu::RenderPipeline,
    pipeline_rgba8: wgpu::RenderPipeline,
}

impl fmt::Debug for CaptureBlitPipelines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureBlitPipelines")
            .finish_non_exhaustive()
    }
}

impl CaptureBlitPipelines {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-capture-blit-wgsl"),
            source: wgpu::ShaderSource::Wgsl(CAPTURE_BLIT_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-capture-blit-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<
                            CaptureBlitUniforms,
                        >()
                            as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-capture-blit-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-capture-blit-uniforms"),
            size: std::mem::size_of::<CaptureBlitUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let pipeline_bgra8 = create_capture_blit_pipeline(
            device,
            &pipeline_layout,
            &shader,
            wgpu::TextureFormat::Bgra8Unorm,
            "kylver-capture-blit-bgra8",
        );
        let pipeline_rgba8 = create_capture_blit_pipeline(
            device,
            &pipeline_layout,
            &shader,
            wgpu::TextureFormat::Rgba8Unorm,
            "kylver-capture-blit-rgba8",
        );

        Self {
            bind_group_layout,
            uniform_buffer,
            pipeline_bgra8,
            pipeline_rgba8,
        }
    }

    fn pipeline_for(&self, format: wgpu::TextureFormat) -> Result<&wgpu::RenderPipeline, GpuError> {
        match format {
            wgpu::TextureFormat::Bgra8Unorm => Ok(&self.pipeline_bgra8),
            wgpu::TextureFormat::Rgba8Unorm => Ok(&self.pipeline_rgba8),
            other => Err(GpuError::DmabufImport(format!(
                "unsupported capture blit destination wgpu format {other:?}"
            ))),
        }
    }
}

fn create_capture_blit_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    target_format: wgpu::TextureFormat,
    label: &'static str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Zero-copy GPU-to-DMA-BUF screen-capture blitter supporting both direct
/// `copy_texture_to_texture` fast paths and single-pass WGSL crop/swizzle/opaque-alpha blits
/// ([`CAPTURE_BLIT_WGSL`]) with zero CPU staging buffers or `MAP_READ` stalls.
///
/// Lazily allocates its WGSL render pipelines on first shader blit and discards them cleanly on
/// [`Self::reset_for_gpu_lost`].
#[derive(Debug, Default)]
pub struct DmabufCaptureBlitter {
    pipelines: Option<CaptureBlitPipelines>,
}

impl DmabufCaptureBlitter {
    /// Creates a new [`DmabufCaptureBlitter`] with zero initial GPU allocations.
    #[must_use]
    pub const fn new() -> Self {
        Self { pipelines: None }
    }

    /// Discards cached WGSL blit pipelines and uniform buffers cleanly on `GPU_LOST`.
    pub fn reset_for_gpu_lost(&mut self) {
        self.pipelines = None;
    }

    /// Blits `crop` from `src_texture` directly into a client-supplied destination Linux DMA-BUF
    /// (`dst`) on the GPU with zero CPU readback.
    ///
    /// Brackets destination access with `VK_QUEUE_FAMILY_FOREIGN_EXT` (or `EXTERNAL` / `IGNORED`)
    /// acquire and release barriers and synchronizes GPU completion before returning so Wayland
    /// capture clients never read partially written frames.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `src_size`, `crop`, or `dst` dimensions are
    ///   empty, mismatched, or out of bounds.
    /// - Returns [`GpuError::SurfacePresent`] if `src_format` is unsupported or mismatches
    ///   `src_texture`.
    /// - Returns [`GpuError::DmabufImport`] if `ctx` does not support DMA-BUF external memory
    ///   (e.g. `llvmpipe`), if `dst` fails plane/stride/modifier validation, or if Vulkan import
    ///   fails.
    /// - Returns [`GpuError::Poll`] if waiting for GPU completion fails.
    pub fn blit_to_dmabuf(
        &mut self,
        ctx: &VulkanHostContext,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
        dst: &ScanoutDmabufDesc<'_>,
    ) -> Result<CaptureBlitReport, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        crop.validate(src_size)?;
        validate_source_texture_for_blit(src_texture, src_format, src_size)?;
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let dst_format = validate_capture_dmabuf_desc(dst, crop, max_dim)?;

        if !ctx.supports_dmabuf_export() {
            return Err(GpuError::DmabufImport(
                "active VulkanHostContext does not support zero-copy DMA-BUF capture blit"
                    .to_owned(),
            ));
        }

        let prefer_copy_dst = src_format == dst_format.wgpu_format
            && !dst_format.is_opaque
            && !dst_format.swaps_red_blue()
            && !src_format.is_srgb()
            && src_texture.usage().contains(wgpu::TextureUsages::COPY_SRC);

        let target = import_capture_dmabuf_target(ctx, dst, dst_format, prefer_copy_dst)?;
        let plan = select_capture_blit_plan(
            src_format,
            src_texture.usage(),
            dst_format,
            target.supports_copy_dst(),
            target.supports_render_attachment(),
        )?;

        // Ensure the imported target's initial layout transition matches the selected strategy.
        let layout_matches = matches!(
            (plan.strategy, target.access_mode()),
            (
                CaptureBlitStrategy::DirectCopy,
                CaptureTargetAccessMode::CopyDst
            ) | (
                CaptureBlitStrategy::ShaderBlit,
                CaptureTargetAccessMode::RenderAttachment
            )
        );
        if !layout_matches {
            return Err(GpuError::DmabufImport(format!(
                "capture DMA-BUF target access mode {:?} does not match selected strategy {:?}",
                target.access_mode(),
                plan.strategy
            )));
        }

        let acquire_cmd = encode_capture_target_acquire(ctx, &target).ok_or_else(|| {
            if ctx.gpu_lost() {
                GpuError::DeviceLost
            } else {
                GpuError::DmabufImport(
                    "failed to encode Vulkan foreign-queue acquire barrier for capture destination DMA-BUF"
                        .to_owned(),
                )
            }
        })?;
        let blit_cmd = self.encode_blit_commands(
            ctx,
            src_texture,
            src_size,
            crop,
            target.texture(),
            target.view(),
            dst_format.wgpu_format,
            plan,
        )?;
        let release_cmd = encode_capture_target_release(ctx, &target).ok_or_else(|| {
            if ctx.gpu_lost() {
                GpuError::DeviceLost
            } else {
                GpuError::DmabufImport(
                    "failed to encode Vulkan foreign-queue release barrier for capture destination DMA-BUF"
                        .to_owned(),
                )
            }
        })?;

        let submission = ctx.queue().submit([acquire_cmd, blit_cmd, release_cmd]);
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|err| {
                GpuError::Poll(format!("waiting for DMA-BUF capture blit failed: {err}"))
            })?;

        drop(target);

        Ok(CaptureBlitReport {
            strategy: plan.strategy,
            width: dst.width,
            height: dst.height,
            dst_fourcc: dst.fourcc,
            dst_modifier: dst.modifier,
        })
    }

    /// Executes the exact [`select_capture_blit_plan`] + direct-copy / WGSL shader blit pipeline
    /// from `src_texture` into an arbitrary `wgpu::Texture` destination and waits for completion.
    ///
    /// Works identically on both hardware Vulkan and `llvmpipe` software Vulkan, enabling
    /// pixel-exact verification of cropping, RGBA↔BGRA conversion, opaque alpha forcing, and sRGB
    /// encoding without requiring kernel DMA-BUF allocation.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`],
    /// [`GpuError::SurfacePresent`], [`GpuError::DmabufImport`], or [`GpuError::Poll`] on
    /// validation or GPU execution failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the explicit source/crop/destination texture contract for zero-copy capture blit"
    )]
    pub fn blit_to_texture(
        &mut self,
        ctx: &VulkanHostContext,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
        dst_texture: &wgpu::Texture,
        dst_format: ClientFormatInfo,
    ) -> Result<CaptureBlitPlan, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        crop.validate(src_size)?;
        validate_source_texture_for_blit(src_texture, src_format, src_size)?;

        if dst_texture.width() != crop.width || dst_texture.height() != crop.height {
            return Err(GpuError::InvalidDimensions {
                width: dst_texture.width(),
                height: dst_texture.height(),
            });
        }
        if dst_texture.format() != dst_format.wgpu_format {
            return Err(GpuError::DmabufImport(format!(
                "capture destination texture format {:?} does not match {:?}",
                dst_texture.format(),
                dst_format.wgpu_format
            )));
        }

        let dst_usage = dst_texture.usage();
        let plan = select_capture_blit_plan(
            src_format,
            src_texture.usage(),
            dst_format,
            dst_usage.contains(wgpu::TextureUsages::COPY_DST),
            dst_usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT),
        )?;

        let dst_view = dst_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let blit_cmd = self.encode_blit_commands(
            ctx,
            src_texture,
            src_size,
            crop,
            dst_texture,
            &dst_view,
            dst_format.wgpu_format,
            plan,
        )?;
        let submission = ctx.queue().submit([blit_cmd]);
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|err| {
                GpuError::Poll(format!("waiting for capture texture blit failed: {err}"))
            })?;

        Ok(plan)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "encodes either direct texture copy or single-pass WGSL blit for a validated capture plan"
    )]
    fn encode_blit_commands(
        &mut self,
        ctx: &VulkanHostContext,
        src_texture: &wgpu::Texture,
        src_size: (u32, u32),
        crop: CaptureCropRect,
        dst_texture: &wgpu::Texture,
        dst_view: &wgpu::TextureView,
        dst_wgpu_format: wgpu::TextureFormat,
        plan: CaptureBlitPlan,
    ) -> Result<wgpu::CommandBuffer, GpuError> {
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-capture-dmabuf-blit"),
            });

        match plan.strategy {
            CaptureBlitStrategy::DirectCopy => {
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: src_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: crop.x,
                            y: crop.y,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: dst_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d {
                        width: crop.width,
                        height: crop.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
            CaptureBlitStrategy::ShaderBlit => {
                let pipelines = self
                    .pipelines
                    .get_or_insert_with(|| CaptureBlitPipelines::new(ctx.device()));
                let pipeline = pipelines.pipeline_for(dst_wgpu_format)?;

                let uniforms = CaptureBlitUniforms {
                    crop_origin: [crop.x, crop.y],
                    src_size: [src_size.0, src_size.1],
                    flags: plan.shader_flags(),
                    _pad: [0; 3],
                };
                ctx.queue().write_buffer(
                    &pipelines.uniform_buffer,
                    0,
                    bytemuck::bytes_of(&uniforms),
                );

                let src_view = src_texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bind_group = ctx.device().create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("kylver-capture-blit-bg"),
                    layout: &pipelines.bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: pipelines.uniform_buffer.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&src_view),
                        },
                    ],
                });

                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("kylver-capture-blit-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: dst_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }

        Ok(encoder.finish())
    }
}

fn validate_source_texture_for_blit(
    src_texture: &wgpu::Texture,
    src_format: wgpu::TextureFormat,
    src_size: (u32, u32),
) -> Result<(), GpuError> {
    if (src_texture.width(), src_texture.height()) != src_size {
        return Err(GpuError::InvalidDimensions {
            width: src_size.0,
            height: src_size.1,
        });
    }
    if src_texture.format() != src_format {
        return Err(GpuError::SurfacePresent(format!(
            "capture source texture format mismatch: declared {src_format:?}, actual {:?}",
            src_texture.format()
        )));
    }
    let _ = CapturePixelFormat::from_wgpu_format(src_format)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{
        AsyncCaptureReadback, CaptureCropRect, CapturePixelFormat, CaptureReadbackResult,
        DEFAULT_CAPTURE_SLOT_COUNT, aligned_bytes_per_row,
    };
    use crate::device::VulkanHostContext;
    use crate::error::GpuError;

    /// Uploads a deterministic per-pixel pattern into a GPU texture with the requested `format`.
    /// Each pixel `(x, y)` encodes `(r, g, b, a)` with deliberately non-opaque alpha `(x ^ y) & 0x7F`
    /// so tests prove alpha is normalized to `255` and BGRA→RGBA channel swizzling is exact.
    fn upload_pattern_texture(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        frame_tag: u8,
    ) -> wgpu::Texture {
        let is_bgra = matches!(
            format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );

        let mut data = vec![0_u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let r = ((x.wrapping_mul(3).wrapping_add(u32::from(frame_tag))) & 0xFF) as u8;
                let g = ((y.wrapping_mul(5).wrapping_add(17)) & 0xFF) as u8;
                let b = (((x.wrapping_add(y)).wrapping_mul(7)) & 0xFF) as u8;
                let a = ((x ^ y) & 0x7F) as u8; // deliberately semi-transparent / zero alpha!
                let idx = ((y * width + x) * 4) as usize;
                if is_bgra {
                    data[idx] = b;
                    data[idx + 1] = g;
                    data[idx + 2] = r;
                    data[idx + 3] = a;
                } else {
                    data[idx] = r;
                    data[idx + 1] = g;
                    data[idx + 2] = b;
                    data[idx + 3] = a;
                }
            }
        }

        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-capture-src"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        texture
    }

    fn assert_matches_pattern(
        result: &CaptureReadbackResult,
        crop: CaptureCropRect,
        frame_tag: u8,
    ) {
        assert_eq!(result.width, crop.width);
        assert_eq!(result.height, crop.height);
        assert_eq!(
            result.rgba.len(),
            (crop.width * crop.height * 4) as usize,
            "captured RGBA buffer must be tightly packed"
        );
        for ly in 0..crop.height {
            for lx in 0..crop.width {
                let x = crop.x + lx;
                let y = crop.y + ly;
                let expected_r =
                    ((x.wrapping_mul(3).wrapping_add(u32::from(frame_tag))) & 0xFF) as u8;
                let expected_g = ((y.wrapping_mul(5).wrapping_add(17)) & 0xFF) as u8;
                let expected_b = (((x.wrapping_add(y)).wrapping_mul(7)) & 0xFF) as u8;
                let idx = ((ly * crop.width + lx) * 4) as usize;
                let actual = &result.rgba[idx..idx + 4];
                assert_eq!(
                    actual,
                    [expected_r, expected_g, expected_b, 255],
                    "pixel mismatch at crop local ({lx}, {ly}) / src ({x}, {y})"
                );
            }
        }
    }

    fn poll_until_ready(
        readback: &mut AsyncCaptureReadback,
        ctx: &VulkanHostContext,
    ) -> CaptureReadbackResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = readback
                .try_poll_ready(ctx)
                .expect("try_poll_ready must succeed")
            {
                return result;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for async capture readback to become ready"
            );
            thread::yield_now();
        }
    }

    #[test]
    fn aligned_bytes_per_row_handles_exact_unaligned_zero_and_overflow() {
        assert_eq!(aligned_bytes_per_row(1).expect("1px"), 256);
        assert_eq!(aligned_bytes_per_row(33).expect("33px"), 256);
        assert_eq!(aligned_bytes_per_row(64).expect("64px"), 256);
        assert_eq!(aligned_bytes_per_row(65).expect("65px"), 512);
        assert_eq!(aligned_bytes_per_row(333).expect("333px"), 1536);

        assert!(matches!(
            aligned_bytes_per_row(0),
            Err(GpuError::InvalidDimensions { width: 0, .. })
        ));
        assert!(matches!(
            aligned_bytes_per_row(u32::MAX),
            Err(GpuError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            aligned_bytes_per_row((u32::MAX / 4) - 1),
            Err(GpuError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn crop_validation_rejects_zero_and_out_of_bounds_cleanly() {
        assert!(
            CaptureCropRect::new(0, 0, 96, 64)
                .validate((96, 64))
                .is_ok()
        );
        assert!(
            CaptureCropRect::new(11, 7, 33, 19)
                .validate((96, 64))
                .is_ok()
        );

        let invalid_cases = [
            (CaptureCropRect::new(0, 0, 0, 10), (96, 64)),
            (CaptureCropRect::new(0, 0, 10, 0), (96, 64)),
            (CaptureCropRect::new(0, 0, 10, 10), (0, 64)),
            (CaptureCropRect::new(0, 0, 10, 10), (96, 0)),
            (CaptureCropRect::new(64, 0, 33, 19), (96, 64)), // 64 + 33 = 97 > 96
            (CaptureCropRect::new(0, 46, 33, 19), (96, 64)), // 46 + 19 = 65 > 64
            (CaptureCropRect::new(u32::MAX, 0, 2, 2), (96, 64)), // overflow
            (CaptureCropRect::new(0, u32::MAX, 2, 2), (96, 64)), // overflow
        ];

        for (crop, src_size) in invalid_cases {
            assert!(
                matches!(
                    crop.validate(src_size),
                    Err(GpuError::InvalidDimensions { .. })
                ),
                "expected InvalidDimensions for crop={crop:?}, src_size={src_size:?}"
            );
        }
    }

    #[test]
    fn pixel_format_maps_rgba8_and_bgra8_and_rejects_unsupported() {
        assert_eq!(
            CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Rgba8Unorm)
                .expect("Rgba8Unorm"),
            CapturePixelFormat::Rgba8Opaque
        );
        assert_eq!(
            CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Rgba8UnormSrgb)
                .expect("Rgba8UnormSrgb"),
            CapturePixelFormat::Rgba8Opaque
        );
        assert_eq!(
            CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Bgra8Unorm)
                .expect("Bgra8Unorm"),
            CapturePixelFormat::Bgra8ToRgba8Opaque
        );
        assert_eq!(
            CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Bgra8UnormSrgb)
                .expect("Bgra8UnormSrgb"),
            CapturePixelFormat::Bgra8ToRgba8Opaque
        );
        assert!(matches!(
            CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Rgba16Float),
            Err(GpuError::SurfacePresent(_))
        ));
    }

    #[test]
    fn sync_readback_unaligned_crop_rgba8_and_bgra8_forces_opaque_alpha() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut readback = AsyncCaptureReadback::new();
        assert_eq!(readback.slot_count(), DEFAULT_CAPTURE_SLOT_COUNT);
        assert_eq!(readback.buffer_allocation_count(), 0);

        let src_size = (96_u32, 64_u32);
        let crop = CaptureCropRect::new(13, 11, 33, 19); // 33 * 4 = 132 (unaligned!)

        // Rgba8Unorm source
        let rgba_tex = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            5,
        );
        let rgba_res = readback
            .read_region_sync(
                &ctx,
                &rgba_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            )
            .expect("sync readback Rgba8Unorm");
        assert_matches_pattern(&rgba_res, crop, 5);

        // Bgra8Unorm source (must swap B<->R and force alpha = 255)
        let bgra_tex = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Bgra8Unorm,
            19,
        );
        let bgra_res = readback
            .read_region_sync(
                &ctx,
                &bgra_tex,
                wgpu::TextureFormat::Bgra8Unorm,
                src_size,
                crop,
            )
            .expect("sync readback Bgra8Unorm");
        assert_matches_pattern(&bgra_res, crop, 19);

        // Also test a larger unaligned crop (333x211 from 400x256, 333*4 = 1332 -> padded 1536)
        let large_size = (400_u32, 256_u32);
        let large_crop = CaptureCropRect::new(29, 17, 333, 211);
        let large_tex = upload_pattern_texture(
            &ctx,
            large_size.0,
            large_size.1,
            wgpu::TextureFormat::Bgra8Unorm,
            42,
        );
        let large_res = readback
            .read_region_sync(
                &ctx,
                &large_tex,
                wgpu::TextureFormat::Bgra8Unorm,
                large_size,
                large_crop,
            )
            .expect("sync readback 333x211 Bgra8Unorm");
        assert_matches_pattern(&large_res, large_crop, 42);

        // Invalid crops must return Err(GpuError::InvalidDimensions)
        assert!(matches!(
            readback.read_region_sync(
                &ctx,
                &rgba_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                CaptureCropRect::new(0, 0, 0, 19),
            ),
            Err(GpuError::InvalidDimensions { width: 0, .. })
        ));
        assert!(matches!(
            readback.read_region_sync(
                &ctx,
                &rgba_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                CaptureCropRect::new(80, 10, 33, 19),
            ),
            Err(GpuError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn async_double_buffered_readback_reuses_slots_without_extra_allocations() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut readback = AsyncCaptureReadback::with_slot_count(2);
        assert_eq!(readback.idle_slot_count(), 2);
        assert_eq!(readback.buffer_allocation_count(), 0);

        let src_size = (96_u32, 64_u32);
        let crop = CaptureCropRect::new(7, 5, 33, 19);

        let tex_a = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            1,
        );
        let tex_b = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Bgra8Unorm,
            2,
        );

        // Submit 2 back-to-back async copies filling both double-buffered slots.
        let mut enc_1 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-async-cap-1"),
            });
        let ticket_1 = readback
            .encode_copy(
                &ctx,
                &mut enc_1,
                &tex_a,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            )
            .expect("encode slot 0");
        ctx.queue().submit(Some(enc_1.finish()));
        readback.begin_map(ticket_1);

        let mut enc_2 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-async-cap-2"),
            });
        let ticket_2 = readback
            .encode_copy(
                &ctx,
                &mut enc_2,
                &tex_b,
                wgpu::TextureFormat::Bgra8Unorm,
                src_size,
                crop,
            )
            .expect("encode slot 1");
        ctx.queue().submit(Some(enc_2.finish()));
        readback.begin_map(ticket_2);

        assert_ne!(ticket_1.slot_index(), ticket_2.slot_index());
        assert_eq!(readback.idle_slot_count(), 0);
        assert_eq!(readback.in_flight_count(), 2);
        assert_eq!(readback.buffer_allocation_count(), 2);

        // Third concurrent copy while both slots are busy must fail cleanly (no panic).
        let mut enc_busy = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-async-cap-busy"),
            });
        assert!(matches!(
            readback.encode_copy(
                &ctx,
                &mut enc_busy,
                &tex_a,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            ),
            Err(GpuError::Poll(_))
        ));

        // Poll both frames in strict FIFO order.
        let res_1 = poll_until_ready(&mut readback, &ctx);
        assert_matches_pattern(&res_1, crop, 1);
        assert_eq!(readback.idle_slot_count(), 1);

        let res_2 = poll_until_ready(&mut readback, &ctx);
        assert_matches_pattern(&res_2, crop, 2);
        assert_eq!(readback.idle_slot_count(), 2);
        assert!(
            readback
                .try_poll_ready(&ctx)
                .expect("poll when empty")
                .is_none()
        );

        // Run two more back-to-back frames at the same dimensions: must reuse both pooled buffers
        // with ZERO additional buffer allocations!
        let tex_c = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            33,
        );
        let tex_d = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Bgra8Unorm,
            44,
        );

        let mut enc_3 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-async-cap-3"),
            });
        let ticket_3 = readback
            .encode_copy(
                &ctx,
                &mut enc_3,
                &tex_c,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            )
            .expect("encode frame 3");
        ctx.queue().submit(Some(enc_3.finish()));
        readback.begin_map(ticket_3);

        let mut enc_4 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-async-cap-4"),
            });
        let ticket_4 = readback
            .encode_copy(
                &ctx,
                &mut enc_4,
                &tex_d,
                wgpu::TextureFormat::Bgra8Unorm,
                src_size,
                crop,
            )
            .expect("encode frame 4");
        ctx.queue().submit(Some(enc_4.finish()));
        readback.begin_map(ticket_4);

        assert_eq!(
            readback.buffer_allocation_count(),
            2,
            "reusing pooled slots for identical crop sizes must perform zero extra buffer allocations"
        );

        let res_3 = poll_until_ready(&mut readback, &ctx);
        assert_matches_pattern(&res_3, crop, 33);
        let res_4 = poll_until_ready(&mut readback, &ctx);
        assert_matches_pattern(&res_4, crop, 44);
        assert_eq!(readback.idle_slot_count(), 2);

        // Simulate GPU_LOST + reset_for_gpu_lost
        ctx.mark_lost();
        assert!(matches!(
            readback.read_region_sync(
                &ctx,
                &tex_a,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            ),
            Err(GpuError::DeviceLost)
        ));
        readback.reset_for_gpu_lost();
        assert_eq!(readback.idle_slot_count(), 2);
        assert_eq!(readback.in_flight_count(), 0);
        assert_eq!(readback.buffer_allocation_count(), 0);
    }

    #[test]
    fn sync_readback_succeeds_while_async_pool_is_busy_and_grows_only_when_larger() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut readback = AsyncCaptureReadback::with_slot_count(1);

        let src_size = (128_u32, 96_u32);
        let small_crop = CaptureCropRect::new(4, 4, 24, 16);
        let large_crop = CaptureCropRect::new(8, 8, 80, 48);

        let tex = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            7,
        );

        // Occupy the single pooled slot with an async readback.
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-async-occupy"),
            });
        let ticket = readback
            .encode_copy(
                &ctx,
                &mut enc,
                &tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                small_crop,
            )
            .expect("encode into single slot");
        ctx.queue().submit(Some(enc.finish()));
        readback.begin_map(ticket);
        assert_eq!(readback.idle_slot_count(), 0);
        assert_eq!(readback.buffer_allocation_count(), 1);

        // A synchronous screenshot while all async slots are busy must still succeed via an
        // ephemeral staging buffer without clobbering the in-flight async capture!
        let sync_res = readback
            .read_region_sync(
                &ctx,
                &tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                large_crop,
            )
            .expect("sync readback while async slot is busy");
        assert_matches_pattern(&sync_res, large_crop, 7);

        let async_res = poll_until_ready(&mut readback, &ctx);
        assert_matches_pattern(&async_res, small_crop, 7);
        assert_eq!(readback.idle_slot_count(), 1);

        // Growing the pooled slot for a larger crop reallocates once; shrinking back to a smaller
        // crop reuses the larger buffer with zero reallocation.
        let grown = readback
            .read_region_sync(
                &ctx,
                &tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                large_crop,
            )
            .expect("sync readback growing pooled slot");
        assert_matches_pattern(&grown, large_crop, 7);
        assert_eq!(readback.buffer_allocation_count(), 2);

        let shrunk = readback
            .read_region_sync(
                &ctx,
                &tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                small_crop,
            )
            .expect("sync readback reusing larger pooled slot");
        assert_matches_pattern(&shrunk, small_crop, 7);
        assert_eq!(
            readback.buffer_allocation_count(),
            2,
            "shrinking crop must reuse existing larger staging buffer without reallocating"
        );
    }

    #[test]
    fn validates_source_texture_size_format_and_copy_src_usage() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut readback = AsyncCaptureReadback::new();

        let src_size = (64_u32, 48_u32);
        let crop = CaptureCropRect::new(4, 4, 16, 16);
        let valid_tex = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            3,
        );
        let no_copy_src_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-no-copy-src"),
            size: wgpu::Extent3d {
                width: src_size.0,
                height: src_size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-validate-src"),
            });

        // 1. Mismatched declared src_size vs actual texture dimensions
        assert!(matches!(
            readback.encode_copy(
                &ctx,
                &mut enc,
                &valid_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (32, 32),
                crop,
            ),
            Err(GpuError::InvalidDimensions {
                width: 32,
                height: 32
            })
        ));
        assert!(matches!(
            readback.read_region_sync(
                &ctx,
                &valid_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (32, 32),
                crop,
            ),
            Err(GpuError::InvalidDimensions {
                width: 32,
                height: 32
            })
        ));

        // 2. Mismatched declared src_format vs actual texture format
        assert!(matches!(
            readback.encode_copy(
                &ctx,
                &mut enc,
                &valid_tex,
                wgpu::TextureFormat::Bgra8Unorm,
                src_size,
                crop,
            ),
            Err(GpuError::SurfacePresent(_))
        ));
        assert!(matches!(
            readback.read_region_sync(
                &ctx,
                &valid_tex,
                wgpu::TextureFormat::Bgra8Unorm,
                src_size,
                crop,
            ),
            Err(GpuError::SurfacePresent(_))
        ));

        // 3. Missing TextureUsages::COPY_SRC
        assert!(matches!(
            readback.encode_copy(
                &ctx,
                &mut enc,
                &no_copy_src_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            ),
            Err(GpuError::SurfacePresent(_))
        ));
        assert!(matches!(
            readback.read_region_sync(
                &ctx,
                &no_copy_src_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            ),
            Err(GpuError::SurfacePresent(_))
        ));
        assert_eq!(
            readback.buffer_allocation_count(),
            0,
            "rejected textures must not allocate any staging buffers"
        );
    }

    #[test]
    fn stale_duplicate_out_of_range_tickets_and_mid_flight_gpu_lost_reset_are_safe() {
        let mut ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut readback = AsyncCaptureReadback::with_slot_count(2);

        let src_size = (64_u32, 48_u32);
        let crop = CaptureCropRect::new(2, 2, 20, 14);
        let tex_1 = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            11,
        );

        // Out-of-range ticket must be ignored safely.
        readback.begin_map(super::CaptureSlotTicket {
            slot_index: 99,
            generation: 1,
        });
        assert_eq!(readback.idle_slot_count(), 2);

        // Encode slot 0 -> Mapping, encode slot 1 -> leave in Encoded (mid-flight mix!).
        let mut enc_0 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-midflight-0"),
            });
        let ticket_0_pre_reset = readback
            .encode_copy(
                &ctx,
                &mut enc_0,
                &tex_1,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            )
            .expect("encode slot 0");
        ctx.queue().submit(Some(enc_0.finish()));
        readback.begin_map(ticket_0_pre_reset);

        // Duplicate begin_map on an already-Mapping slot must be a no-op (no duplicate queue entry).
        readback.begin_map(ticket_0_pre_reset);
        assert_eq!(readback.mapping_order.len(), 1);

        let mut enc_1 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-midflight-1"),
            });
        let ticket_1_pre_reset = readback
            .encode_copy(
                &ctx,
                &mut enc_1,
                &tex_1,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            )
            .expect("encode slot 1");
        drop(enc_1); // intentionally unsubmitted Encoded slot when GPU_LOST hits

        assert_eq!(readback.idle_slot_count(), 0);
        assert_eq!(readback.in_flight_count(), 2);
        assert_eq!(readback.buffer_allocation_count(), 2);

        // Trigger GPU_LOST + reset while slot 0 is Mapping and slot 1 is Encoded.
        ctx.mark_lost();
        readback.reset_for_gpu_lost();
        assert_eq!(readback.idle_slot_count(), 2);
        assert_eq!(readback.in_flight_count(), 0);
        assert_eq!(readback.buffer_allocation_count(), 0);
        assert!(readback.mapping_order.is_empty());

        // Recreate GPU context cleanly.
        ctx.recreate().expect("recreate VulkanHostContext");
        assert!(
            readback
                .try_poll_ready(&ctx)
                .expect("poll after reset")
                .is_none()
        );

        // Re-encode slot 0 on the recreated context; passing pre-reset ticket_0 (same slot_index 0,
        // older generation) or ticket_1 must NOT map or disturb the newly encoded slot 0!
        let tex_2 = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            77,
        );
        let mut enc_post = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-post-reset"),
            });
        let ticket_post = readback
            .encode_copy(
                &ctx,
                &mut enc_post,
                &tex_2,
                wgpu::TextureFormat::Rgba8Unorm,
                src_size,
                crop,
            )
            .expect("encode post-reset slot 0");
        assert_eq!(ticket_post.slot_index(), ticket_0_pre_reset.slot_index());
        assert_ne!(ticket_post.generation(), ticket_0_pre_reset.generation());

        // Stale tickets ignored before submitting & mapping the real post-reset ticket.
        readback.begin_map(ticket_0_pre_reset);
        readback.begin_map(ticket_1_pre_reset);
        assert!(
            readback.mapping_order.is_empty(),
            "stale pre-reset tickets must be rejected even after same-slot re-encoding"
        );

        ctx.queue().submit(Some(enc_post.finish()));
        readback.begin_map(ticket_post);
        let res = poll_until_ready(&mut readback, &ctx);
        assert_matches_pattern(&res, crop, 77);
        assert_eq!(readback.buffer_allocation_count(), 1);
    }

    #[test]
    fn poisoned_pooled_slot_buffer_is_evicted_on_map_failure() {
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut readback = AsyncCaptureReadback::with_slot_count(1);

        let src_size = (64_u32, 48_u32);
        let crop = CaptureCropRect::new(0, 0, 16, 16);
        let tex = upload_pattern_texture(
            &ctx,
            src_size.0,
            src_size.1,
            wgpu::TextureFormat::Rgba8Unorm,
            9,
        );

        // Prime slot 0 so it holds a real pooled staging buffer.
        let initial = readback
            .read_region_sync(&ctx, &tex, wgpu::TextureFormat::Rgba8Unorm, src_size, crop)
            .expect("initial sync capture");
        assert_matches_pattern(&initial, crop, 9);
        assert_eq!(readback.buffer_allocation_count(), 1);
        assert!(readback.slots[0].buffer.is_some());

        // Inject a signaled-ready Mapping state whose outcome is `None` (map error path):
        // try_poll_ready must return Err(GpuError::Poll) AND evict slot 0's staging buffer so
        // no potentially poisoned/mapped buffer can ever be reused.
        readback.slots[0].state = super::SlotState::Mapping {
            meta: super::CopyMetadata {
                generation: 999,
                width: crop.width,
                height: crop.height,
                padded_bytes_per_row: 256,
                required_bytes: 256 * u64::from(crop.height),
                pixel_format: CapturePixelFormat::Rgba8Opaque,
            },
            ready: Arc::new(AtomicBool::new(true)),
            outcome: Arc::new(Mutex::new(None)),
        };
        readback.mapping_order.push_back(0);

        assert!(matches!(
            readback.try_poll_ready(&ctx),
            Err(GpuError::Poll(_))
        ));
        assert!(
            readback.slots[0].buffer.is_none(),
            "failed map/read must evict the pooled staging buffer"
        );
        assert_eq!(readback.slots[0].capacity_bytes, 0);
        assert_eq!(readback.idle_slot_count(), 1);

        // Next capture allocates a fresh buffer cleanly and succeeds.
        let recovered = readback
            .read_region_sync(&ctx, &tex, wgpu::TextureFormat::Rgba8Unorm, src_size, crop)
            .expect("capture after slot eviction must allocate fresh buffer and succeed");
        assert_matches_pattern(&recovered, crop, 9);
        assert_eq!(readback.buffer_allocation_count(), 2);
    }

    #[test]
    fn capture_dmabuf_formats_filters_renderable_8bit_prioritizes_linear_and_empty_when_unsupported()
     {
        use crate::device::DrmFormatModifier;
        use crate::dmabuf_bridge::{
            DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR,
        };
        use crate::format_table::{
            DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
        };

        let tiled = 0x0100_0000_0000_0001_u64;
        let sample_only = 0x0100_0000_0000_0002_u64;
        let probed = vec![
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XBGR8888,
                modifier: tiled,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_ARGB8888,
                modifier: tiled,
                sampleable: true,
                renderable: true,
            },
            // Duplicate tiled entry must be deduplicated.
            DrmFormatModifier {
                fourcc: DRM_FORMAT_ARGB8888,
                modifier: tiled,
                sampleable: false,
                renderable: true,
            },
            // Non-renderable entry must be omitted.
            DrmFormatModifier {
                fourcc: DRM_FORMAT_ARGB8888,
                modifier: sample_only,
                sampleable: true,
                renderable: false,
            },
            // Linear must be placed first for ARGB8888.
            DrmFormatModifier {
                fourcc: DRM_FORMAT_ARGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
            },
            // 10-bit format must be excluded from 8-bit capture blit list.
            DrmFormatModifier {
                fourcc: DRM_FORMAT_ARGB2101010,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: false,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_ABGR8888,
                modifier: sample_only,
                sampleable: true,
                renderable: false,
            },
        ];

        // Software Vulkan / unsupported export strictly returns empty.
        assert!(super::capture_dmabuf_formats_from_modifiers(&probed, false).is_empty());

        let formats = super::capture_dmabuf_formats_from_modifiers(&probed, true);
        assert_eq!(
            formats,
            vec![
                super::CaptureDmabufFormat {
                    fourcc: DRM_FORMAT_ARGB8888,
                    modifiers: vec![DRM_FORMAT_MOD_LINEAR, tiled],
                },
                super::CaptureDmabufFormat {
                    fourcc: DRM_FORMAT_XRGB8888,
                    modifiers: vec![DRM_FORMAT_MOD_LINEAR],
                },
                super::CaptureDmabufFormat {
                    fourcc: DRM_FORMAT_XBGR8888,
                    modifiers: vec![tiled],
                },
            ]
        );
    }

    #[test]
    fn validate_capture_dmabuf_desc_checks_dimensions_fourcc_planes_and_stride() {
        use std::os::fd::AsFd;

        use crate::client_import::DmabufPlaneDesc;
        use crate::dmabuf_bridge::{
            DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
        };
        use crate::format_table::{
            DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
        };
        use crate::scanout_target::ScanoutDmabufDesc;

        let dummy_file = std::fs::File::open("/dev/null").expect("open /dev/null");
        let valid_plane = [DmabufPlaneDesc {
            fd: dummy_file.as_fd(),
            offset: 0,
            stride: 64 * 4,
        }];
        let crop = CaptureCropRect::new(4, 6, 64, 48);

        for fourcc in [
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_ABGR8888,
            DRM_FORMAT_XBGR8888,
        ] {
            let desc = ScanoutDmabufDesc {
                width: 64,
                height: 48,
                fourcc,
                modifier: DRM_FORMAT_MOD_LINEAR,
                planes: &valid_plane,
            };
            let info = super::validate_capture_dmabuf_desc(&desc, crop, 4096)
                .expect("valid 8-bit capture descriptor must pass");
            assert_eq!(info.fourcc, fourcc);
        }

        // Crop mismatch rejected.
        let wrong_dims = ScanoutDmabufDesc {
            width: 32,
            height: 48,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &valid_plane,
        };
        assert!(matches!(
            super::validate_capture_dmabuf_desc(&wrong_dims, crop, 4096),
            Err(GpuError::InvalidDimensions { .. })
        ));

        // Exceeding max_texture_dimension_2d rejected.
        let too_large = ScanoutDmabufDesc {
            width: 64,
            height: 48,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &valid_plane,
        };
        assert!(matches!(
            super::validate_capture_dmabuf_desc(&too_large, crop, 32),
            Err(GpuError::InvalidDimensions { .. })
        ));

        // 10-bit FourCC rejected for 8-bit capture blitter.
        let ten_bit = ScanoutDmabufDesc {
            width: 64,
            height: 48,
            fourcc: DRM_FORMAT_ARGB2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &valid_plane,
        };
        assert!(matches!(
            super::validate_capture_dmabuf_desc(&ten_bit, crop, 4096),
            Err(GpuError::DmabufImport(_))
        ));

        // Empty planes rejected.
        let empty_planes = ScanoutDmabufDesc {
            width: 64,
            height: 48,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[],
        };
        assert!(matches!(
            super::validate_capture_dmabuf_desc(&empty_planes, crop, 4096),
            Err(GpuError::DmabufImport(_))
        ));

        // Linear stride smaller than width * 4 rejected.
        let short_stride_plane = [DmabufPlaneDesc {
            fd: dummy_file.as_fd(),
            offset: 0,
            stride: 64 * 4 - 4,
        }];
        for modifier in [DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID] {
            let short_stride = ScanoutDmabufDesc {
                width: 64,
                height: 48,
                fourcc: DRM_FORMAT_ARGB8888,
                modifier,
                planes: &short_stride_plane,
            };
            assert!(matches!(
                super::validate_capture_dmabuf_desc(&short_stride, crop, 4096),
                Err(GpuError::DmabufImport(_))
            ));
        }

        // Non-linear tiled modifier allows driver-defined stride > 0.
        let tiled_plane = [DmabufPlaneDesc {
            fd: dummy_file.as_fd(),
            offset: 0,
            stride: 128,
        }];
        let tiled = ScanoutDmabufDesc {
            width: 64,
            height: 48,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: 0x0100_0000_0000_0001,
            planes: &tiled_plane,
        };
        assert!(super::validate_capture_dmabuf_desc(&tiled, crop, 4096).is_ok());
    }

    #[test]
    fn validate_capture_modifier_props_and_foreign_queue_barriers() {
        use ash::vk::{self, Handle};

        use crate::dmabuf_bridge::{
            CaptureModifierCaps, DRM_FORMAT_MOD_LINEAR, capture_dst_acquire_barrier,
            capture_dst_release_barrier, validate_capture_modifier_props,
        };

        let tiled = 0x0100_0000_0000_0009_u64;
        let props = [
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(
                    vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::TRANSFER_DST,
                ),
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(tiled)
                .drm_format_modifier_plane_count(2)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::COLOR_ATTACHMENT),
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(0xDEAD_BEEF)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
        ];

        assert_eq!(
            validate_capture_modifier_props(DRM_FORMAT_MOD_LINEAR, 1, false, &props)
                .expect("linear modifier valid"),
            CaptureModifierCaps {
                supports_color_attachment: true,
                supports_transfer_dst: true,
            }
        );
        assert_eq!(
            validate_capture_modifier_props(tiled, 2, false, &props)
                .expect("non-disjoint 2-plane tiled modifier valid"),
            CaptureModifierCaps {
                supports_color_attachment: true,
                supports_transfer_dst: false,
            }
        );
        // Missing DISJOINT bit must fail when disjoint planes requested.
        assert!(matches!(
            validate_capture_modifier_props(tiled, 2, true, &props),
            Err(GpuError::DmabufImport(_))
        ));
        // Wrong plane count must fail.
        assert!(matches!(
            validate_capture_modifier_props(tiled, 1, false, &props),
            Err(GpuError::DmabufImport(_))
        ));
        // Sampled-only modifier without COLOR_ATTACHMENT or TRANSFER_DST must fail.
        assert!(matches!(
            validate_capture_modifier_props(0xDEAD_BEEF, 1, false, &props),
            Err(GpuError::DmabufImport(_))
        ));
        // Unknown modifier must fail.
        assert!(matches!(
            validate_capture_modifier_props(0x1234, 1, false, &props),
            Err(GpuError::DmabufImport(_))
        ));

        let fake_img = vk::Image::from_raw(42);
        let acq_copy = capture_dst_acquire_barrier(fake_img, 3, true);
        assert_eq!(
            acq_copy.src_queue_family_index,
            vk::QUEUE_FAMILY_FOREIGN_EXT
        );
        assert_eq!(acq_copy.dst_queue_family_index, 3);
        assert_eq!(acq_copy.old_layout, vk::ImageLayout::UNDEFINED);
        assert_eq!(acq_copy.new_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL);

        let rel_copy = capture_dst_release_barrier(fake_img, 3, true);
        assert_eq!(rel_copy.src_queue_family_index, 3);
        assert_eq!(
            rel_copy.dst_queue_family_index,
            vk::QUEUE_FAMILY_FOREIGN_EXT
        );
        assert_eq!(rel_copy.old_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        assert_eq!(rel_copy.new_layout, vk::ImageLayout::GENERAL);

        let acq_att = capture_dst_acquire_barrier(fake_img, 1, false);
        assert_eq!(
            acq_att.new_layout,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        );
        let rel_att = capture_dst_release_barrier(fake_img, 1, false);
        assert_eq!(
            rel_att.old_layout,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        );
        assert_eq!(rel_att.new_layout, vk::ImageLayout::GENERAL);
    }

    #[test]
    fn select_capture_blit_plan_matrix_chooses_direct_copy_or_shader_blit() {
        use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888};
        use crate::format_table::{
            DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, fourcc_to_client_format,
        };

        let argb = fourcc_to_client_format(DRM_FORMAT_ARGB8888).expect("AR24");
        let xrgb = fourcc_to_client_format(DRM_FORMAT_XRGB8888).expect("XR24");
        let abgr = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");
        let xbgr = fourcc_to_client_format(DRM_FORMAT_XBGR8888).expect("XB24");
        let both_src = wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING;

        // Exact format match + non-opaque => DirectCopy.
        assert_eq!(
            super::select_capture_blit_plan(
                wgpu::TextureFormat::Bgra8Unorm,
                both_src,
                argb,
                true,
                true,
            )
            .expect("Bgra8 -> AR24"),
            super::CaptureBlitPlan {
                strategy: super::CaptureBlitStrategy::DirectCopy,
                swap_rb: false,
                force_opaque: false,
                encode_srgb: false,
            }
        );
        assert_eq!(
            super::select_capture_blit_plan(
                wgpu::TextureFormat::Rgba8Unorm,
                both_src,
                abgr,
                true,
                true,
            )
            .expect("Rgba8 -> AB24"),
            super::CaptureBlitPlan {
                strategy: super::CaptureBlitStrategy::DirectCopy,
                swap_rb: false,
                force_opaque: false,
                encode_srgb: false,
            }
        );

        // Opaque target forces ShaderBlit with force_opaque = true even when wgpu format matches.
        let xrgb_plan = super::select_capture_blit_plan(
            wgpu::TextureFormat::Bgra8Unorm,
            both_src,
            xrgb,
            true,
            true,
        )
        .expect("Bgra8 -> XR24");
        assert_eq!(xrgb_plan.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(xrgb_plan.force_opaque);
        assert!(!xrgb_plan.encode_srgb);

        // Cross-format Rgba8 -> ARGB8888 requires ShaderBlit (GPU attachment swizzle).
        let cross_plan = super::select_capture_blit_plan(
            wgpu::TextureFormat::Rgba8Unorm,
            both_src,
            argb,
            true,
            true,
        )
        .expect("Rgba8 -> AR24");
        assert_eq!(cross_plan.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(!cross_plan.force_opaque);

        // sRGB source into UNORM target forces ShaderBlit with encode_srgb = true.
        let srgb_plan = super::select_capture_blit_plan(
            wgpu::TextureFormat::Bgra8UnormSrgb,
            both_src,
            xbgr,
            true,
            true,
        )
        .expect("Bgra8Srgb -> XB24");
        assert_eq!(srgb_plan.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(srgb_plan.force_opaque);
        assert!(srgb_plan.encode_srgb);

        // Missing COPY_DST falls back cleanly to ShaderBlit when RENDER_ATTACHMENT is supported.
        let render_only = super::select_capture_blit_plan(
            wgpu::TextureFormat::Bgra8Unorm,
            both_src,
            argb,
            false,
            true,
        )
        .expect("render-only fallback");
        assert_eq!(render_only.strategy, super::CaptureBlitStrategy::ShaderBlit);

        // Missing TEXTURE_BINDING when ShaderBlit is required returns clean error.
        assert!(matches!(
            super::select_capture_blit_plan(
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureUsages::COPY_SRC,
                xrgb,
                true,
                true,
            ),
            Err(GpuError::DmabufImport(_))
        ));
    }

    #[test]
    fn llvmpipe_and_headless_report_empty_capture_dmabuf_formats_and_fail_dmabuf_blit_cleanly() {
        use std::os::fd::AsFd;

        use crate::client_import::DmabufPlaneDesc;
        use crate::dmabuf_bridge::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};
        use crate::scanout_target::ScanoutDmabufDesc;

        let headless = VulkanHostContext::new_headless_fallback().expect("init headless fallback");
        assert!(
            headless.capture_dmabuf_formats().is_empty(),
            "headless fallback must report empty capture_dmabuf_formats for wl_shm fallback"
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        if ctx.capabilities().is_software_rasterizer {
            assert!(
                ctx.capture_dmabuf_formats().is_empty(),
                "llvmpipe software Vulkan must report empty capture_dmabuf_formats"
            );
        }

        // Calling blit_to_dmabuf on a context without DMA-BUF support returns a clean
        // GpuError::DmabufImport so callers fall back to wl_shm without panicking.
        let src = headless.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("test-src"),
            size: wgpu::Extent3d {
                width: 32,
                height: 24,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let dummy_file = std::fs::File::open("/dev/null").expect("open /dev/null");
        let plane = [DmabufPlaneDesc {
            fd: dummy_file.as_fd(),
            offset: 0,
            stride: 32 * 4,
        }];
        let dst = ScanoutDmabufDesc {
            width: 32,
            height: 24,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &plane,
        };
        let mut blitter = super::DmabufCaptureBlitter::new();
        assert!(matches!(
            blitter.blit_to_dmabuf(
                &headless,
                &src,
                wgpu::TextureFormat::Rgba8Unorm,
                (32, 24),
                CaptureCropRect::full(32, 24),
                &dst,
            ),
            Err(GpuError::DmabufImport(_))
        ));
    }

    #[test]
    fn dmabuf_capture_blitter_direct_copy_and_wgsl_shader_blit_are_pixel_exact() {
        use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888};
        use crate::format_table::{DRM_FORMAT_XRGB8888, fourcc_to_client_format};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let src_w = 48_u32;
        let src_h = 36_u32;
        let crop = CaptureCropRect::new(7, 5, 29, 23);

        // Source texture in Rgba8Unorm with non-opaque alpha (a = 64) to prove alpha preservation
        // on DirectCopy and opaque forcing (a = 255) on XRGB8888 ShaderBlit.
        let src_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("capture-blit-src-rgba8"),
            size: wgpu::Extent3d {
                width: src_w,
                height: src_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        let mut src_bytes = vec![0_u8; (src_w * src_h * 4) as usize];
        for y in 0..src_h {
            for x in 0..src_w {
                let idx = ((y * src_w + x) * 4) as usize;
                src_bytes[idx] = ((x * 5 + 11) & 0xFF) as u8;
                src_bytes[idx + 1] = ((y * 7 + 19) & 0xFF) as u8;
                src_bytes[idx + 2] = (((x + y) * 3 + 31) & 0xFF) as u8;
                src_bytes[idx + 3] = 64;
            }
        }
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &src_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &src_bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(src_w * 4),
                rows_per_image: Some(src_h),
            },
            wgpu::Extent3d {
                width: src_w,
                height: src_h,
                depth_or_array_layers: 1,
            },
        );

        let mut blitter = super::DmabufCaptureBlitter::new();

        // 1. DirectCopy path: Rgba8Unorm -> ABGR8888 (Rgba8Unorm, non-opaque).
        let dst_abgr = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("capture-blit-dst-abgr"),
            size: wgpu::Extent3d {
                width: crop.width,
                height: crop.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let abgr_info = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");
        let plan_direct = blitter
            .blit_to_texture(
                &ctx,
                &src_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (src_w, src_h),
                crop,
                &dst_abgr,
                abgr_info,
            )
            .expect("DirectCopy blit_to_texture");
        assert_eq!(plan_direct.strategy, super::CaptureBlitStrategy::DirectCopy);

        // Read raw bytes (without forcing alpha) to verify exact byte copy.
        let direct_raw = read_raw_texture_bytes(&ctx, &dst_abgr, crop.width, crop.height);
        for dy in 0..crop.height {
            for dx in 0..crop.width {
                let sx = crop.x + dx;
                let sy = crop.y + dy;
                let s_idx = ((sy * src_w + sx) * 4) as usize;
                let d_idx = ((dy * crop.width + dx) * 4) as usize;
                assert_eq!(
                    &direct_raw[d_idx..d_idx + 4],
                    &src_bytes[s_idx..s_idx + 4],
                    "DirectCopy pixel mismatch at ({dx}, {dy})"
                );
            }
        }

        // 2. ShaderBlit path: Rgba8Unorm -> XRGB8888 (Bgra8Unorm + force_opaque).
        let dst_xrgb = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("capture-blit-dst-xrgb"),
            size: wgpu::Extent3d {
                width: crop.width,
                height: crop.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let xrgb_info = fourcc_to_client_format(DRM_FORMAT_XRGB8888).expect("XR24");
        let plan_xrgb = blitter
            .blit_to_texture(
                &ctx,
                &src_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (src_w, src_h),
                crop,
                &dst_xrgb,
                xrgb_info,
            )
            .expect("ShaderBlit XRGB8888 blit_to_texture");
        assert_eq!(plan_xrgb.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(plan_xrgb.force_opaque);

        let xrgb_raw = read_raw_texture_bytes(&ctx, &dst_xrgb, crop.width, crop.height);
        for dy in 0..crop.height {
            for dx in 0..crop.width {
                let sx = crop.x + dx;
                let sy = crop.y + dy;
                let s_idx = ((sy * src_w + sx) * 4) as usize;
                let d_idx = ((dy * crop.width + dx) * 4) as usize;
                // Bgra8Unorm stores little-endian [B, G, R, A] with A forced to 255.
                assert_eq!(
                    &xrgb_raw[d_idx..d_idx + 4],
                    &[
                        src_bytes[s_idx + 2],
                        src_bytes[s_idx + 1],
                        src_bytes[s_idx],
                        255,
                    ],
                    "ShaderBlit XRGB8888 pixel mismatch at ({dx}, {dy})"
                );
            }
        }

        // 3. Reset pipelines on GPU_LOST and verify ARGB8888 preserves alpha = 64.
        blitter.reset_for_gpu_lost();
        let argb_info = fourcc_to_client_format(DRM_FORMAT_ARGB8888).expect("AR24");
        let plan_argb = blitter
            .blit_to_texture(
                &ctx,
                &src_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (src_w, src_h),
                crop,
                &dst_xrgb,
                argb_info,
            )
            .expect("ShaderBlit ARGB8888 after reset");
        assert_eq!(plan_argb.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(!plan_argb.force_opaque);

        let argb_raw = read_raw_texture_bytes(&ctx, &dst_xrgb, crop.width, crop.height);
        assert_eq!(
            &argb_raw[0..4],
            &[
                src_bytes[((crop.y * src_w + crop.x) * 4) as usize + 2],
                src_bytes[((crop.y * src_w + crop.x) * 4) as usize + 1],
                src_bytes[((crop.y * src_w + crop.x) * 4) as usize],
                64,
            ]
        );
    }

    #[test]
    fn dmabuf_capture_blitter_srgb_source_encodes_iec_61966_to_unorm_within_one_lsb() {
        use crate::dmabuf_bridge::DRM_FORMAT_ARGB8888;
        use crate::format_table::{DRM_FORMAT_XRGB8888, fourcc_to_client_format};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let src_w = 32_u32;
        let src_h = 16_u32;
        let crop = CaptureCropRect::new(4, 2, 16, 12);

        // Build deterministic sRGB test ramp covering the full [0, 255] dynamic range including
        // the linear IEC 61966-2-1 toe (<= 10), midtones, and highlights, with non-opaque alpha.
        let mut rgba_srgb_bytes = vec![0_u8; (src_w * src_h * 4) as usize];
        let mut bgra_srgb_bytes = vec![0_u8; (src_w * src_h * 4) as usize];
        for y in 0..src_h {
            for x in 0..src_w {
                let idx = ((y * src_w + x) * 4) as usize;
                let r = ((x * 8 + (y & 7)) & 0xFF) as u8;
                let g = ((y * 16 + (x & 15)) & 0xFF) as u8;
                let b = (((x + y) * 11) & 0xFF) as u8;
                let a = 96_u8;
                rgba_srgb_bytes[idx] = r;
                rgba_srgb_bytes[idx + 1] = g;
                rgba_srgb_bytes[idx + 2] = b;
                rgba_srgb_bytes[idx + 3] = a;

                bgra_srgb_bytes[idx] = b;
                bgra_srgb_bytes[idx + 1] = g;
                bgra_srgb_bytes[idx + 2] = r;
                bgra_srgb_bytes[idx + 3] = a;
            }
        }

        let make_src = |label: &str, format: wgpu::TextureFormat, bytes: &[u8]| {
            let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: src_w,
                    height: src_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            ctx.queue().write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(src_w * 4),
                    rows_per_image: Some(src_h),
                },
                wgpu::Extent3d {
                    width: src_w,
                    height: src_h,
                    depth_or_array_layers: 1,
                },
            );
            tex
        };

        let src_bgra_srgb = make_src(
            "capture-blit-src-bgra8-srgb",
            wgpu::TextureFormat::Bgra8UnormSrgb,
            &bgra_srgb_bytes,
        );
        let src_rgba_srgb = make_src(
            "capture-blit-src-rgba8-srgb",
            wgpu::TextureFormat::Rgba8UnormSrgb,
            &rgba_srgb_bytes,
        );

        let dst_bgra = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("capture-blit-dst-bgra8-unorm-srgb-test"),
            size: wgpu::Extent3d {
                width: crop.width,
                height: crop.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });

        let mut blitter = super::DmabufCaptureBlitter::new();

        // 1. Bgra8UnormSrgb -> XRGB8888 (Bgra8Unorm + encode_srgb + force_opaque).
        let xrgb_info = fourcc_to_client_format(DRM_FORMAT_XRGB8888).expect("XR24");
        let plan_bgra = blitter
            .blit_to_texture(
                &ctx,
                &src_bgra_srgb,
                wgpu::TextureFormat::Bgra8UnormSrgb,
                (src_w, src_h),
                crop,
                &dst_bgra,
                xrgb_info,
            )
            .expect("Bgra8UnormSrgb -> XRGB8888 ShaderBlit");
        assert_eq!(plan_bgra.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(plan_bgra.encode_srgb);
        assert!(plan_bgra.force_opaque);

        let out_bgra = read_raw_texture_bytes(&ctx, &dst_bgra, crop.width, crop.height);
        for dy in 0..crop.height {
            for dx in 0..crop.width {
                let sx = crop.x + dx;
                let sy = crop.y + dy;
                let s_idx = ((sy * src_w + sx) * 4) as usize;
                let d_idx = ((dy * crop.width + dx) * 4) as usize;
                for ch in 0..3 {
                    let expected = bgra_srgb_bytes[s_idx + ch];
                    let actual = out_bgra[d_idx + ch];
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "Bgra8UnormSrgb -> XRGB8888 channel {ch} mismatch at ({dx}, {dy}): got {actual}, expected {expected}"
                    );
                }
                assert_eq!(
                    out_bgra[d_idx + 3],
                    255,
                    "XRGB8888 alpha must be forced opaque at ({dx}, {dy})"
                );
            }
        }

        // 2. Rgba8UnormSrgb -> ARGB8888 (Bgra8Unorm + encode_srgb + preserves alpha = 96).
        let argb_info = fourcc_to_client_format(DRM_FORMAT_ARGB8888).expect("AR24");
        let plan_rgba = blitter
            .blit_to_texture(
                &ctx,
                &src_rgba_srgb,
                wgpu::TextureFormat::Rgba8UnormSrgb,
                (src_w, src_h),
                crop,
                &dst_bgra,
                argb_info,
            )
            .expect("Rgba8UnormSrgb -> ARGB8888 ShaderBlit");
        assert_eq!(plan_rgba.strategy, super::CaptureBlitStrategy::ShaderBlit);
        assert!(plan_rgba.encode_srgb);
        assert!(!plan_rgba.force_opaque);

        let out_rgba = read_raw_texture_bytes(&ctx, &dst_bgra, crop.width, crop.height);
        for dy in 0..crop.height {
            for dx in 0..crop.width {
                let sx = crop.x + dx;
                let sy = crop.y + dy;
                let s_idx = ((sy * src_w + sx) * 4) as usize;
                let d_idx = ((dy * crop.width + dx) * 4) as usize;
                // Output is Bgra8Unorm ([B, G, R, A]); input is Rgba8UnormSrgb ([R, G, B, A]).
                let expected_bgra = [
                    rgba_srgb_bytes[s_idx + 2],
                    rgba_srgb_bytes[s_idx + 1],
                    rgba_srgb_bytes[s_idx],
                ];
                for ch in 0..3 {
                    let expected = expected_bgra[ch];
                    let actual = out_rgba[d_idx + ch];
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "Rgba8UnormSrgb -> ARGB8888 channel {ch} mismatch at ({dx}, {dy}): got {actual}, expected {expected}"
                    );
                }
                assert_eq!(
                    out_rgba[d_idx + 3],
                    96,
                    "ARGB8888 alpha must be preserved at ({dx}, {dy})"
                );
            }
        }
    }

    fn read_raw_texture_bytes(
        ctx: &VulkanHostContext,
        tex: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let padded_row = aligned_bytes_per_row(width).expect("aligned row");
        let total_bytes = u64::from(padded_row) * u64::from(height);
        let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("test-raw-readback"),
            size: total_bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("test-raw-readback-enc"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let sub = ctx.queue().submit([encoder.finish()]);
        let slice = staging.slice(..);
        slice.map_async(wgpu::MapMode::Read, |res| {
            res.expect("map raw staging buffer");
        });
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            })
            .expect("poll raw staging");
        let mapped = slice.get_mapped_range().expect("get mapped range");
        let row_bytes = (width * 4) as usize;
        let mut out = vec![0_u8; row_bytes * (height as usize)];
        for y in 0..(height as usize) {
            let src_start = y * (padded_row as usize);
            let dst_start = y * row_bytes;
            out[dst_start..dst_start + row_bytes]
                .copy_from_slice(&mapped[src_start..src_start + row_bytes]);
        }
        drop(mapped);
        staging.unmap();
        out
    }
}
