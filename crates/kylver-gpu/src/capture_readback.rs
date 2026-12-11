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

use tracing::warn;

use crate::device::VulkanHostContext;
use crate::error::GpuError;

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
}
