// SPDX-License-Identifier: MIT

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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tracing::warn;

mod blit;
mod formats;
mod slots;
mod staging;

use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{
    encode_capture_target_acquire, encode_capture_target_release, import_capture_dmabuf_target,
};
use crate::error::GpuError;
use crate::format_table::ClientFormatInfo;
use crate::scanout_target::ScanoutDmabufDesc;
use blit::{
    BlitCommands, CaptureBlitPipelines, barrier_error, validate_source_texture_for_blit,
    validate_target_layout,
};
pub use formats::{
    capture_dmabuf_formats_from_modifiers, is_hdr_capture_dmabuf_fourcc,
    is_supported_capture_dmabuf_fourcc, validate_capture_dmabuf_desc,
};
use slots::{CopyMetadata, MapOutcomeSlot, SlotState, StagingSlot};
use staging::{CroppedTexture, create_staging_buffer, validate_source_texture};

/// Default number of pooled staging buffer slots in [`AsyncCaptureReadback`] (double-buffered).
pub const DEFAULT_CAPTURE_SLOT_COUNT: usize = 2;

/// Bytes per pixel for 4-byte packed capture formats (`RGBA8`, `BGRA8`, `Rgb10a2Unorm`).
const BYTES_PER_PIXEL: u32 = 4;
/// Bytes per pixel for linear optical `Rgba16Float` HDR capture readback.
const BYTES_PER_PIXEL_F16: u32 = 8;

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
        let invalid_crop = || GpuError::InvalidDimensions {
            width: self.width,
            height: self.height,
        };
        if self.width == 0 || self.height == 0 {
            return Err(invalid_crop());
        }
        let end_x = self.x.checked_add(self.width).ok_or_else(invalid_crop)?;
        let end_y = self.y.checked_add(self.height).ok_or_else(invalid_crop)?;
        if end_x > src_w || end_y > src_h {
            return Err(invalid_crop());
        }
        Ok(())
    }
}

/// Source-texture pixel unpacking strategy for capture readback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapturePixelFormat {
    /// Source texture stores `R, G, B, A` bytes (`Rgba8Unorm` / `Rgba8UnormSrgb`); alpha is forced
    /// to `255`.
    Rgba8Opaque,
    /// Source texture stores `B, G, R, A` bytes (`Bgra8Unorm` / `Bgra8UnormSrgb`); red and blue
    /// channels are swapped to RGBA8 and alpha is forced to `255`.
    Bgra8ToRgba8Opaque,
    /// Packed 10-bit `Rgb10a2Unorm` words copied verbatim (4 bpp, never forcing byte 3 to `255`).
    ///
    /// Strictly returned only by [`Self::from_wgpu_hdr10_format`] /
    /// [`AsyncCaptureReadback::encode_copy_raw_pq10`], never from [`Self::from_wgpu_format`].
    Rgb10a2Raw,
}

impl CapturePixelFormat {
    /// Resolves the [`CapturePixelFormat`] for an 8-bit RGBA or BGRA `wgpu::TextureFormat`.
    ///
    /// Never returns [`Self::Rgb10a2Raw`] so 8-bit callers cannot accidentally alias 10-bit packed
    /// HDR10 words as RGBA8 bytes.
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

    /// Resolves [`CapturePixelFormat::Rgb10a2Raw`] strictly for `wgpu::TextureFormat::Rgb10a2Unorm`.
    ///
    /// # Errors
    /// Returns [`GpuError::SurfacePresent`] for any other format.
    pub fn from_wgpu_hdr10_format(format: wgpu::TextureFormat) -> Result<Self, GpuError> {
        if format == wgpu::TextureFormat::Rgb10a2Unorm {
            Ok(Self::Rgb10a2Raw)
        } else {
            Err(GpuError::SurfacePresent(format!(
                "unsupported HDR10 raw capture source format {format:?} (expected Rgb10a2Unorm)"
            )))
        }
    }
}

/// Tightly packed 4-bpp pixel buffer produced by [`AsyncCaptureReadback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReadbackResult {
    /// Captured crop width in pixels.
    pub width: u32,
    /// Captured crop height in pixels.
    pub height: u32,
    /// Tightly packed pixel bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
    /// Exact pixel layout stored in [`Self::rgba`].
    pub pixel_format: CapturePixelFormat,
}

/// Tightly packed 8-bpp IEEE 754 binary16 pixel buffer produced by
/// [`AsyncCaptureReadback::read_region_f16_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReadbackF16Result {
    /// Captured crop width in pixels.
    pub width: u32,
    /// Captured crop height in pixels.
    pub height: u32,
    /// Tightly packed `RGBA16F` half-float values (`width * height * 4` `u16`s).
    pub rgba_f16: Vec<u16>,
}

/// Borrowed view over a completed, mapped async capture staging buffer.
#[derive(Debug, Clone, Copy)]
pub struct MappedCaptureFrame<'a> {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub padded_bytes_per_row: u32,
    pub pixel_format: CapturePixelFormat,
    pub data: &'a [u8],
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
    aligned_bytes_per_row_for_bpp(width, BYTES_PER_PIXEL)
}

/// Computes the overflow-checked row pitch in bytes aligned up to
/// [`wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`] (`256` bytes) for `width` pixels at `bpp` bytes/pixel.
///
/// # Errors
/// Returns [`GpuError::InvalidDimensions`] if `width == 0`, `bpp == 0`, or arithmetic overflows.
pub fn aligned_bytes_per_row_for_bpp(width: u32, bpp: u32) -> Result<u32, GpuError> {
    if width == 0 || bpp == 0 {
        return Err(GpuError::InvalidDimensions { width, height: 0 });
    }
    let unpadded = width
        .checked_mul(bpp)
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

fn required_staging_layout_for_bpp(
    width: u32,
    height: u32,
    bpp: u32,
) -> Result<(u32, u64), GpuError> {
    if width == 0 || height == 0 {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    let padded_row = aligned_bytes_per_row_for_bpp(width, bpp)?;
    let total_bytes = u64::from(padded_row)
        .checked_mul(u64::from(height))
        .ok_or(GpuError::InvalidDimensions { width, height })?;
    Ok((padded_row, total_bytes))
}

fn required_staging_layout(width: u32, height: u32) -> Result<(u32, u64), GpuError> {
    required_staging_layout_for_bpp(width, height, BYTES_PER_PIXEL)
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
        self.encode_copy_with_format(ctx, encoder, src_texture, src_size, crop, pixel_format)
    }

    /// Encodes a verbatim 4-bpp copy from an `Rgb10a2Unorm` HDR10 capture target into an idle
    /// pooled staging slot without overwriting the upper 6 bits of Blue (`pixel_format =
    /// CapturePixelFormat::Rgb10a2Raw`).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`],
    /// [`GpuError::SurfacePresent`], or [`GpuError::Poll`].
    pub fn encode_copy_raw_pq10(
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
        let pixel_format = CapturePixelFormat::from_wgpu_hdr10_format(src_format)?;
        self.encode_copy_with_format(ctx, encoder, src_texture, src_size, crop, pixel_format)
    }

    fn encode_copy_with_format(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        src_texture: &wgpu::Texture,
        _src_size: (u32, u32),
        crop: CaptureCropRect,
        pixel_format: CapturePixelFormat,
    ) -> Result<CaptureSlotTicket, GpuError> {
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

        CroppedTexture { src_texture, crop }.encode_copy(encoder, buffer, padded_bytes_per_row);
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
        self.try_poll_ready_with(ctx, staging::unpack_mapped_frame)
    }

    pub fn try_poll_ready_with<R>(
        &mut self,
        ctx: &VulkanHostContext,
        on_ready: impl FnOnce(MappedCaptureFrame<'_>) -> R,
    ) -> Result<Option<R>, GpuError> {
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

        let result = self.slots[slot_index].finish_mapping_with(meta, &outcome, on_ready);
        if result.is_err() {
            self.evict_slot(slot_index);
        }
        result.map(Some)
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
        let source = CroppedTexture { src_texture, crop };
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
                source.read_sync(ctx, buffer, meta)
            };
            if result.is_err() {
                self.evict_slot(slot_index);
            }
            result
        } else {
            let temp_buffer = create_staging_buffer(ctx, required_bytes, "kylver-capture-sync-tmp");
            source.read_sync(ctx, &temp_buffer, meta)
        }
    }

    /// Synchronous 8-bpp `Rgba16Float` region readback for dual HDR + SDR screenshots.
    ///
    /// Reuses an idle pooled staging buffer when available (falling back to an ephemeral buffer
    /// if all async recording slots are busy), strips 256-byte row alignment padding, and returns
    /// tightly packed IEEE 754 binary16 values (`width * height * 4` `u16`s).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`],
    /// [`GpuError::SurfacePresent`] (if `src_format != Rgba16Float`), or [`GpuError::Poll`].
    pub fn read_region_f16_sync(
        &mut self,
        ctx: &VulkanHostContext,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
    ) -> Result<CaptureReadbackF16Result, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        crop.validate(src_size)?;
        validate_source_texture(src_texture, src_format, src_size)?;
        if src_format != wgpu::TextureFormat::Rgba16Float {
            return Err(GpuError::SurfacePresent(format!(
                "read_region_f16_sync requires Rgba16Float, got {src_format:?}"
            )));
        }
        let (padded_bytes_per_row, required_bytes) =
            required_staging_layout_for_bpp(crop.width, crop.height, BYTES_PER_PIXEL_F16)?;
        let meta = CopyMetadata {
            generation: self.allocate_generation(),
            width: crop.width,
            height: crop.height,
            padded_bytes_per_row,
            required_bytes,
            pixel_format: CapturePixelFormat::Rgba8Opaque,
        };
        let source = CroppedTexture { src_texture, crop };
        if let Some(slot_index) = self.find_idle_slot() {
            self.ensure_slot_capacity(ctx, slot_index, required_bytes);
            let result = {
                let Some(buffer) = self.slots[slot_index].buffer.as_ref() else {
                    self.evict_slot(slot_index);
                    return Err(GpuError::Poll(
                        "capture f16 staging buffer missing after allocation".to_owned(),
                    ));
                };
                source.read_f16_sync(ctx, buffer, meta)
            };
            if result.is_err() {
                self.evict_slot(slot_index);
            }
            result
        } else {
            let temp_buffer =
                create_staging_buffer(ctx, required_bytes, "kylver-capture-f16-sync-tmp");
            source.read_f16_sync(ctx, &temp_buffer, meta)
        }
    }
}

// ============================================================================
// Zero-Copy GPU-to-DMA-BUF Capture Blitter (`DmabufCaptureBlitter`)
// ============================================================================

/// Embedded WGSL source for the single-pass zero-copy GPU capture blit shader.
pub const CAPTURE_BLIT_WGSL: &str = concat!(
    include_str!("shaders/hdr_common.wgsl"),
    include_str!("shaders/capture_blit.wgsl"),
);

/// Shader bitflag requesting red/blue channel swizzle in [`CAPTURE_BLIT_WGSL`].
const BLIT_FLAG_SWAP_RB: u32 = 1;
/// Shader bitflag forcing output alpha to `1.0` (used for `XRGB8888` / `XBGR8888`).
const BLIT_FLAG_FORCE_OPAQUE: u32 = 2;
/// Shader bitflag encoding linear RGB to sRGB (used when sampling an sRGB source into a UNORM
/// DMA-BUF capture destination).
const BLIT_FLAG_ENCODE_SRGB: u32 = 4;
/// Shader bitflag running BT.2390 -> Rec.709 + inverse-matched SDR OETF (`Rgba16Float -> 8-bit`).
const BLIT_FLAG_HDR_TO_SDR_TONEMAP: u32 = 8;
/// Shader bitflag running ST 2084 PQ Inverse EOTF (`Rgba16Float -> Rgb10a2Unorm`).
const BLIT_FLAG_HDR_TO_PQ10: u32 = 16;

/// Color conversion applied by [`DmabufCaptureBlitter`] derived strictly from
/// `(src_format, dst_format)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureColorTransform {
    /// Same-space copy or channel swizzle (`8-bit -> 8-bit` or `Rgba16Float -> Rgba16Float`).
    PassThrough,
    /// Linear optical BT.2020 `Rgba16Float` -> BT.2390 -> Rec.709 + inverse-matched SDR OETF.
    HdrToSdrTonemap,
    /// Linear optical BT.2020 `Rgba16Float` -> ST 2084 PQ 10-bit (`XB30`/`AB30`).
    HdrToPq10,
}

/// Parameters controlling HDR capture tone mapping inside [`DmabufCaptureBlitter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrCaptureTonemapParams {
    /// Target SDR diffuse white reference luminance in cd/m².
    pub sdr_white_nits: f32,
    /// Scene-derived peak source luminance in cd/m² (equal to `sdr_white_nits` for pure-SDR
    /// auto-bypass).
    pub source_max_nits: f32,
    /// SDR OETF mode (`0` = sRGB piecewise, `1` = Gamma 2.2, `2` = Gamma 2.4, `3` = Power).
    pub sdr_oetf_mode: u32,
    /// Power exponent when `sdr_oetf_mode == 3`.
    pub sdr_oetf_gamma: f32,
}

impl Default for HdrCaptureTonemapParams {
    fn default() -> Self {
        Self {
            sdr_white_nits: kylver_tokens::hdr::DEFAULT_SDR_WHITE_NITS,
            source_max_nits: kylver_tokens::hdr::DEFAULT_SDR_WHITE_NITS,
            sdr_oetf_mode: crate::compositor::SDR_EOTF_GAMMA22,
            sdr_oetf_gamma: 2.2,
        }
    }
}

impl HdrCaptureTonemapParams {
    /// Builds [`HdrCaptureTonemapParams`] from white/peak luminances and an
    /// [`kylver_tokens::hdr::SdrEotfMode`].
    #[must_use]
    pub fn from_eotf(
        sdr_white_nits: f32,
        source_max_nits: f32,
        eotf: kylver_tokens::hdr::SdrEotfMode,
    ) -> Self {
        let (sdr_oetf_mode, sdr_oetf_gamma) =
            crate::compositor::QuadColorUniforms::sdr_eotf_params(eotf);
        Self {
            sdr_white_nits,
            source_max_nits,
            sdr_oetf_mode,
            sdr_oetf_gamma,
        }
    }
}

/// Renderable/copyable Linux DRM `(fourcc, modifiers)` entry advertised for zero-copy GPU-to-DMA-BUF
/// screen capture (`zwlr_screencopy_v1` v3 and `ext-image-copy-capture-v1`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaptureDmabufFormat {
    /// Linux DRM FourCC pixel format code (`AR24`, `XR24`, `AB24`, `XB24`, `XB30`, `AB30`, `AB4H`,
    /// or `XB4H`).
    pub fourcc: u32,
    /// Deduplicated list of supported DRM format modifiers for [`Self::fourcc`], with
    /// [`crate::dmabuf_bridge::DRM_FORMAT_MOD_LINEAR`] placed first when supported.
    pub modifiers: Vec<u64>,
}

/// GPU execution strategy chosen by [`DmabufCaptureBlitter`] for a source/destination format pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureBlitStrategy {
    /// Zero-shader `wgpu::CommandEncoder::copy_texture_to_texture` fast path when source and
    /// destination formats match exactly and neither swizzle nor opaque-alpha forcing is required.
    DirectCopy,
    /// Single-pass fullscreen WGSL blit ([`CAPTURE_BLIT_WGSL`]) handling crop, RGBA/BGRA format
    /// conversion, opaque alpha forcing, sRGB encoding, and HDR tone mapping/PQ encoding.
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
    /// Whether the WGSL shader must force alpha to `1.0` (`XRGB*` / `XBGR*` / `XB30` / `XB4H`).
    pub force_opaque: bool,
    /// Whether the WGSL shader must encode linear RGB samples back to sRGB (when `src_format` is
    /// `*Srgb` while the destination DMA-BUF is `*Unorm`).
    pub encode_srgb: bool,
    /// Color conversion derived strictly from `(src_format, dst_format)`.
    pub color_transform: CaptureColorTransform,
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
        match self.color_transform {
            CaptureColorTransform::PassThrough => {}
            CaptureColorTransform::HdrToSdrTonemap => flags |= BLIT_FLAG_HDR_TO_SDR_TONEMAP,
            CaptureColorTransform::HdrToPq10 => flags |= BLIT_FLAG_HDR_TO_PQ10,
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

fn is_8bit_capture_format(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba8Unorm
            | wgpu::TextureFormat::Rgba8UnormSrgb
            | wgpu::TextureFormat::Bgra8Unorm
            | wgpu::TextureFormat::Bgra8UnormSrgb
    )
}

fn derive_capture_color_transform(
    src_format: wgpu::TextureFormat,
    dst_format: wgpu::TextureFormat,
) -> Result<CaptureColorTransform, GpuError> {
    match (src_format, dst_format) {
        (
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm,
        ) => Ok(CaptureColorTransform::HdrToSdrTonemap),
        (wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::Rgb10a2Unorm) => {
            Ok(CaptureColorTransform::HdrToPq10)
        }
        (wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::Rgba16Float) => {
            Ok(CaptureColorTransform::PassThrough)
        }
        (s, d) if is_8bit_capture_format(s) && is_8bit_capture_format(d) => {
            Ok(CaptureColorTransform::PassThrough)
        }
        _ => Err(GpuError::DmabufImport(format!(
            "unsupported capture blit format pair {src_format:?} -> {dst_format:?}"
        ))),
    }
}

/// Pure strategy selector choosing between zero-shader [`CaptureBlitStrategy::DirectCopy`] and
/// single-pass WGSL [`CaptureBlitStrategy::ShaderBlit`] for a source texture and capture
/// destination format.
///
/// # Errors
/// Returns [`GpuError::SurfacePresent`] if `src_format` is neither 8-bit RGBA/BGRA nor
/// `Rgba16Float`, or [`GpuError::DmabufImport`] if the destination format or `(src, dst)` pair is
/// unsupported or neither execution strategy is satisfied by the available texture usages.
pub fn select_capture_blit_plan(
    src_format: wgpu::TextureFormat,
    src_usage: wgpu::TextureUsages,
    dst_format: ClientFormatInfo,
    dst_supports_copy_dst: bool,
    dst_supports_render_attachment: bool,
) -> Result<CaptureBlitPlan, GpuError> {
    if src_format != wgpu::TextureFormat::Rgba16Float {
        let _ = CapturePixelFormat::from_wgpu_format(src_format)?;
    }
    if !is_supported_capture_dmabuf_fourcc(dst_format.fourcc) {
        return Err(GpuError::DmabufImport(format!(
            "unsupported capture destination FourCC {:#010x}",
            dst_format.fourcc
        )));
    }

    let color_transform = derive_capture_color_transform(src_format, dst_format.wgpu_format)?;
    let force_opaque = dst_format.is_opaque;
    let swap_rb = dst_format.swaps_red_blue();
    let encode_srgb = src_format.is_srgb();

    let can_direct_copy = color_transform == CaptureColorTransform::PassThrough
        && src_format == dst_format.wgpu_format
        && !requires_conversion(force_opaque, swap_rb, encode_srgb)
        && src_usage.contains(wgpu::TextureUsages::COPY_SRC)
        && dst_supports_copy_dst;

    if can_direct_copy {
        return Ok(CaptureBlitPlan {
            strategy: CaptureBlitStrategy::DirectCopy,
            swap_rb: false,
            force_opaque: false,
            encode_srgb: false,
            color_transform,
        });
    }

    if can_shader_blit(src_usage, dst_supports_render_attachment) {
        return Ok(CaptureBlitPlan {
            strategy: CaptureBlitStrategy::ShaderBlit,
            swap_rb,
            force_opaque,
            encode_srgb,
            color_transform,
        });
    }

    Err(GpuError::DmabufImport(format!(
        "cannot blit capture from {src_format:?} (usage {src_usage:?}) into {:?}: direct copy eligible={}, shader blit eligible={}",
        dst_format.fourcc_bytes(),
        can_direct_copy,
        can_shader_blit(src_usage, dst_supports_render_attachment)
    )))
}

fn can_shader_blit(usage: wgpu::TextureUsages, renderable: bool) -> bool {
    usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) && renderable
}

fn requires_conversion(force_opaque: bool, swap_rb: bool, encode_srgb: bool) -> bool {
    force_opaque || swap_rb || encode_srgb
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
    #[expect(
        clippy::too_many_arguments,
        reason = "extends DMA-BUF blit with optional HDR tone-mapping parameters"
    )]
    pub fn blit_to_dmabuf(
        &mut self,
        ctx: &VulkanHostContext,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
        dst: &ScanoutDmabufDesc<'_>,
        hdr_tonemap: Option<HdrCaptureTonemapParams>,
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

        let is_passthrough = matches!(
            derive_capture_color_transform(src_format, dst_format.wgpu_format),
            Ok(CaptureColorTransform::PassThrough)
        );
        let prefer_copy_dst = is_passthrough
            && src_format == dst_format.wgpu_format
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

        validate_target_layout(&target, plan)?;
        let acquire_cmd = encode_capture_target_acquire(ctx, &target)
            .ok_or_else(|| barrier_error(ctx, "acquire"))?;
        let blit_cmd = BlitCommands {
            src_texture,
            src_size,
            crop,
            dst_texture: target.texture(),
            dst_view: target.view(),
            dst_wgpu_format: dst_format.wgpu_format,
            plan,
            hdr_tonemap,
        }
        .encode(ctx, &mut self.pipelines)?;
        let release_cmd = encode_capture_target_release(ctx, &target)
            .ok_or_else(|| barrier_error(ctx, "release"))?;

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
        hdr_tonemap: Option<HdrCaptureTonemapParams>,
    ) -> Result<CaptureBlitPlan, GpuError> {
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-capture-texture-blit"),
            });
        let plan = self.encode_blit_to_texture_inner(
            ctx,
            &mut encoder,
            src_texture,
            src_format,
            src_size,
            crop,
            dst_texture,
            dst_format,
            hdr_tonemap,
            false,
        )?;
        let submission = ctx.queue().submit([encoder.finish()]);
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

    /// Non-blocking variant of [`Self::blit_to_texture`] encoding the blit directly into the
    /// caller's `encoder` (zero `device.poll(Wait)` stalls).
    ///
    /// Allocates a tiny per-call uniform buffer when executing `ShaderBlit` so multiple capture
    /// blits in one `CommandEncoder` never clobber each other's uniforms.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`],
    /// [`GpuError::SurfacePresent`], or [`GpuError::DmabufImport`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors blit_to_texture with caller-supplied CommandEncoder for single-submit pipelining"
    )]
    pub fn encode_blit_to_texture(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
        dst_texture: &wgpu::Texture,
        dst_format: ClientFormatInfo,
        hdr_tonemap: Option<HdrCaptureTonemapParams>,
    ) -> Result<CaptureBlitPlan, GpuError> {
        self.encode_blit_to_texture_inner(
            ctx,
            encoder,
            src_texture,
            src_format,
            src_size,
            crop,
            dst_texture,
            dst_format,
            hdr_tonemap,
            true,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared validation and encoding helper for blit_to_texture and encode_blit_to_texture"
    )]
    fn encode_blit_to_texture_inner(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        src_texture: &wgpu::Texture,
        src_format: wgpu::TextureFormat,
        src_size: (u32, u32),
        crop: CaptureCropRect,
        dst_texture: &wgpu::Texture,
        dst_format: ClientFormatInfo,
        hdr_tonemap: Option<HdrCaptureTonemapParams>,
        per_call_uniforms: bool,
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
        BlitCommands {
            src_texture,
            src_size,
            crop,
            dst_texture,
            dst_view: &dst_view,
            dst_wgpu_format: dst_format.wgpu_format,
            plan,
            hdr_tonemap,
        }
        .encode_into(ctx, encoder, &mut self.pipelines, per_call_uniforms)?;
        Ok(plan)
    }
}

#[cfg(test)]
mod tests;
