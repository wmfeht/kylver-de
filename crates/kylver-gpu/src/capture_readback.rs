// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tracing::warn;

mod blit;
mod formats;
mod slots;
mod staging;
mod target_cache;

use crate::client_import::ClientBufferId;
use crate::device::VulkanHostContext;
use crate::direct_scanout::{OutputTransform, ScanoutTransfer};
use crate::dmabuf_bridge::{
    CaptureTargetContents, import_capture_dmabuf_target, record_capture_target_acquire,
    record_capture_target_release,
};
use crate::error::GpuError;
use crate::explicit_sync::{AcquireSyncHandle, ExplicitSyncPool};
use crate::format_table::{ClientFormatInfo, is_planar_capture_fourcc};
use crate::scanout_target::ScanoutDmabufDesc;
use blit::{
    BlitCommands, CaptureBlitPipelines, UniformRingLease, barrier_error,
    validate_source_texture_for_blit, validate_target_layout,
};
pub use formats::{
    capture_dmabuf_formats_from_modifiers, capture_dmabuf_formats_from_storage_modifiers,
    is_hdr_capture_dmabuf_fourcc, is_supported_capture_dmabuf_fourcc, validate_capture_dmabuf_desc,
    validate_capture_dmabuf_desc_scalable, validate_planar_capture_dmabuf_desc,
};
use slots::{CopyMetadata, MapOutcomeSlot, SlotState, StagingSlot};
use staging::{CroppedTexture, create_staging_buffer, validate_source_texture};
pub use target_cache::{
    CaptureBlitCacheStats, CaptureDmabufTargetCache, CaptureTargetPin,
    DEFAULT_CAPTURE_DMABUF_CACHE_CAPACITY,
};

pub const DEFAULT_CAPTURE_SLOT_COUNT: usize = 2;

const BYTES_PER_PIXEL: u32 = 4;
const BYTES_PER_PIXEL_F16: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureCropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl CaptureCropRect {
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapturePixelFormat {
    Rgba8Opaque,
    Bgra8ToRgba8Opaque,
    Rgb10a2Raw,
}

impl CapturePixelFormat {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReadbackResult {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub pixel_format: CapturePixelFormat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReadbackF16Result {
    pub width: u32,
    pub height: u32,
    pub rgba_f16: Vec<u16>,
}

#[derive(Debug, Clone, Copy)]
pub struct MappedCaptureFrame<'a> {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub padded_bytes_per_row: u32,
    pub pixel_format: CapturePixelFormat,
    pub data: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureSlotTicket {
    slot_index: usize,
    generation: u64,
}

impl CaptureSlotTicket {
    #[must_use]
    pub const fn slot_index(&self) -> usize {
        self.slot_index
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

pub fn aligned_bytes_per_row(width: u32) -> Result<u32, GpuError> {
    aligned_bytes_per_row_for_bpp(width, BYTES_PER_PIXEL)
}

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
    #[must_use]
    pub fn new() -> Self {
        Self::with_slot_count(DEFAULT_CAPTURE_SLOT_COUNT)
    }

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

    #[must_use]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn idle_slot_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_idle()).count()
    }

    #[must_use]
    pub fn in_flight_count(&self) -> usize {
        self.slots.len() - self.idle_slot_count()
    }

    #[must_use]
    pub const fn buffer_allocation_count(&self) -> u64 {
        self.buffer_allocation_count
    }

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

// Zero-Copy GPU-to-DMA-BUF Capture Blitter (`DmabufCaptureBlitter`)

pub const CAPTURE_BLIT_WGSL: &str = concat!(
    include_str!("shaders/hdr_common.wgsl"),
    include_str!("shaders/capture_blit.wgsl"),
);

const BLIT_FLAG_SWAP_RB: u32 = 1;
const BLIT_FLAG_FORCE_OPAQUE: u32 = 2;
const BLIT_FLAG_ENCODE_SRGB: u32 = 4;
const BLIT_FLAG_HDR_TO_SDR_TONEMAP: u32 = 8;
const BLIT_FLAG_HDR_TO_PQ10: u32 = 16;
pub const BLIT_FLAG_SRC_PQ10: u32 = 32;
pub const BLIT_FLAG_SRC_SWAP_RB: u32 = 64;

#[must_use]
pub const fn src_fourcc_swaps_rb(fourcc: u32) -> bool {
    matches!(
        fourcc,
        crate::format_table::DRM_FORMAT_XRGB2101010 | crate::format_table::DRM_FORMAT_ARGB2101010
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureColorTransform {
    PassThrough,
    HdrToSdrTonemap,
    HdrToPq10,
    Pq10ToSdrTonemap,
    Pq10ToLinearF16,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrCaptureTonemapParams {
    pub sdr_white_nits: f32,
    pub source_max_nits: f32,
    pub sdr_oetf_mode: u32,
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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaptureDmabufFormat {
    pub fourcc: u32,
    pub modifiers: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureBlitStrategy {
    DirectCopy,
    ShaderBlit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureBlitPlan {
    pub strategy: CaptureBlitStrategy,
    pub swap_rb: bool,
    pub force_opaque: bool,
    pub encode_srgb: bool,
    pub color_transform: CaptureColorTransform,
}

impl CaptureBlitPlan {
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
            CaptureColorTransform::Pq10ToSdrTonemap => {
                flags |= BLIT_FLAG_SRC_PQ10 | BLIT_FLAG_HDR_TO_SDR_TONEMAP;
            }
            CaptureColorTransform::Pq10ToLinearF16 => {
                flags |= BLIT_FLAG_SRC_PQ10;
            }
        }
        flags
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureBlitReport {
    pub strategy: CaptureBlitStrategy,
    pub width: u32,
    pub height: u32,
    pub dst_fourcc: u32,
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
        (wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::Rgba16Float)
        | (wgpu::TextureFormat::Rgb10a2Unorm, wgpu::TextureFormat::Rgb10a2Unorm) => {
            Ok(CaptureColorTransform::PassThrough)
        }
        (
            wgpu::TextureFormat::Rgb10a2Unorm,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm,
        ) => Ok(CaptureColorTransform::Pq10ToSdrTonemap),
        (wgpu::TextureFormat::Rgb10a2Unorm, wgpu::TextureFormat::Rgba16Float) => {
            Ok(CaptureColorTransform::Pq10ToLinearF16)
        }
        (s, d) if is_8bit_capture_format(s) && is_8bit_capture_format(d) => {
            Ok(CaptureColorTransform::PassThrough)
        }
        _ => Err(GpuError::DmabufImport(format!(
            "unsupported capture blit format pair {src_format:?} -> {dst_format:?}"
        ))),
    }
}

pub fn select_capture_blit_plan(
    src_format: wgpu::TextureFormat,
    src_usage: wgpu::TextureUsages,
    dst_format: ClientFormatInfo,
    dst_supports_copy_dst: bool,
    dst_supports_render_attachment: bool,
) -> Result<CaptureBlitPlan, GpuError> {
    if !matches!(
        src_format,
        wgpu::TextureFormat::Rgba16Float | wgpu::TextureFormat::Rgb10a2Unorm
    ) {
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

pub fn select_capture_blit_plan_with_src_swap(
    src_format: wgpu::TextureFormat,
    src_usage: wgpu::TextureUsages,
    dst_format: ClientFormatInfo,
    dst_supports_copy_dst: bool,
    dst_supports_render_attachment: bool,
    src_swap_rb: bool,
) -> Result<CaptureBlitPlan, GpuError> {
    let plan = select_capture_blit_plan(
        src_format,
        src_usage,
        dst_format,
        dst_supports_copy_dst && !src_swap_rb,
        dst_supports_render_attachment,
    )?;
    if src_swap_rb && plan.strategy == CaptureBlitStrategy::DirectCopy {
        if !can_shader_blit(src_usage, dst_supports_render_attachment) {
            return Err(GpuError::DmabufImport(format!(
                "cannot swap RB channels from {src_format:?} (usage {src_usage:?}) into {:?}: shader blit unavailable",
                dst_format.fourcc_bytes()
            )));
        }
        return Ok(CaptureBlitPlan {
            strategy: CaptureBlitStrategy::ShaderBlit,
            ..plan
        });
    }
    Ok(plan)
}

fn can_shader_blit(usage: wgpu::TextureUsages, renderable: bool) -> bool {
    usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) && renderable
}

fn requires_conversion(force_opaque: bool, swap_rb: bool, encode_srgb: bool) -> bool {
    force_opaque || swap_rb || encode_srgb
}

#[derive(Debug)]
pub struct CaptureSourceDmabuf<'a> {
    pub desc: ScanoutDmabufDesc<'a>,
    pub cache_key: u64,
    pub ready_sync_fd: Option<OwnedFd>,
    pub source_transform: OutputTransform,
    pub transfer: ScanoutTransfer,
}

#[derive(Debug)]
pub struct CaptureSourceSurface<'a> {
    pub wgpu_texture: Option<(&'a wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    pub external_dmabuf: Option<CaptureSourceDmabuf<'a>>,
    pub src_swap_rb: bool,
}

impl<'a> CaptureSourceSurface<'a> {
    #[must_use]
    pub const fn from_wgpu(
        texture: &'a wgpu::Texture,
        format: wgpu::TextureFormat,
        size: (u32, u32),
    ) -> Self {
        Self {
            wgpu_texture: Some((texture, format, size)),
            external_dmabuf: None,
            src_swap_rb: false,
        }
    }

    #[must_use]
    pub const fn from_dmabuf(dmabuf: CaptureSourceDmabuf<'a>) -> Self {
        Self {
            wgpu_texture: None,
            external_dmabuf: Some(dmabuf),
            src_swap_rb: false,
        }
    }

    #[must_use]
    pub const fn with_src_swap_rb(mut self, src_swap_rb: bool) -> Self {
        self.src_swap_rb = src_swap_rb;
        self
    }
}

#[derive(Debug)]
pub struct DmabufBlitRequest<'a> {
    pub source: CaptureSourceSurface<'a>,
    pub crop: CaptureCropRect,
    pub dst_buffer_id: Option<ClientBufferId>,
    pub dst: ScanoutDmabufDesc<'a>,
    pub contents: CaptureTargetContents,
    pub hdr_tonemap: Option<HdrCaptureTonemapParams>,
}

#[derive(Debug)]
pub struct EncodedDmabufBlit {
    command_buffer: wgpu::CommandBuffer,
    target_pin: CaptureTargetPin,
    uniform_lease: Option<UniformRingLease>,
    report: CaptureBlitReport,
}

impl EncodedDmabufBlit {
    #[must_use]
    pub const fn report(&self) -> CaptureBlitReport {
        self.report
    }

    #[must_use]
    pub const fn target_pin(&self) -> &CaptureTargetPin {
        &self.target_pin
    }

    fn into_parts(
        self,
    ) -> (
        wgpu::CommandBuffer,
        CaptureTargetPin,
        Option<UniformRingLease>,
        CaptureBlitReport,
    ) {
        (
            self.command_buffer,
            self.target_pin,
            self.uniform_lease,
            self.report,
        )
    }
}

#[derive(Debug)]
pub struct AsyncDmabufBlitSubmission {
    pub release_sync_fd: Option<OwnedFd>,
    pub submission: Option<wgpu::SubmissionIndex>,
    pub target_pin: CaptureTargetPin,
    pub report: CaptureBlitReport,
    _uniform_lease: Option<UniformRingLease>,
}

pub fn submit_dmabuf_blit_async(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    encoded: EncodedDmabufBlit,
    acquire_waits: Vec<AcquireSyncHandle>,
) -> Result<AsyncDmabufBlitSubmission, GpuError> {
    let (command_buffer, target_pin, uniform_lease, report) = encoded.into_parts();
    if ctx.gpu_lost() {
        for wait in acquire_waits {
            explicit_sync.cancel_acquire(wait);
        }
        return Err(GpuError::DeviceLost);
    }
    let signal = if explicit_sync.is_explicit() {
        match explicit_sync.prepare_release_sync() {
            Ok(handle) => Some(handle),
            Err(err) => {
                for wait in acquire_waits {
                    explicit_sync.cancel_acquire(wait);
                }
                return Err(err);
            }
        }
    } else {
        None
    };
    let result =
        explicit_sync.submit_wgpu_with_sync(ctx, [command_buffer], acquire_waits, signal)?;
    Ok(AsyncDmabufBlitSubmission {
        release_sync_fd: result.release_sync_fd,
        submission: Some(result.submission),
        target_pin,
        report,
        _uniform_lease: uniform_lease,
    })
}

fn prefers_copy_dst(
    src_format: wgpu::TextureFormat,
    src_usage: wgpu::TextureUsages,
    dst_format: ClientFormatInfo,
) -> bool {
    let is_passthrough = matches!(
        derive_capture_color_transform(src_format, dst_format.wgpu_format),
        Ok(CaptureColorTransform::PassThrough)
    );
    is_passthrough
        && src_format == dst_format.wgpu_format
        && !dst_format.is_opaque
        && !dst_format.swaps_red_blue()
        && !src_format.is_srgb()
        && src_usage.contains(wgpu::TextureUsages::COPY_SRC)
}

#[must_use]
pub fn should_use_fused_capture_context(
    req: &DmabufBlitRequest<'_>,
    dst_storage_writable: bool,
) -> bool {
    if is_planar_capture_fourcc(req.dst.fourcc) {
        return true;
    }
    if !dst_storage_writable {
        // Keep the graphics render pass for DCC/CCS-compressed non-storage-writable RGB targets.
        return false;
    }
    if req.dst.width != req.crop.width || req.dst.height != req.crop.height {
        return true;
    }
    if let Some(ext) = req.source.external_dmabuf.as_ref() {
        return req.source.wgpu_texture.is_none()
            || ext.source_transform != OutputTransform::Normal
            || ext.transfer == ScanoutTransfer::St2084Pq;
    }
    false
}

#[derive(Debug, Default)]
pub struct DmabufCaptureBlitter {
    pipelines: Option<CaptureBlitPipelines>,
    target_cache: CaptureDmabufTargetCache,
}

impl DmabufCaptureBlitter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pipelines: None,
            target_cache: CaptureDmabufTargetCache::new(),
        }
    }

    pub fn evict_targets(&mut self, ids: &[ClientBufferId]) -> usize {
        self.target_cache.evict_ids(ids)
    }

    #[must_use]
    pub fn cache_stats(&self) -> CaptureBlitCacheStats {
        self.target_cache.stats()
    }

    pub fn reset_for_gpu_lost(&mut self) {
        self.pipelines = None;
        self.target_cache.clear();
    }

    pub fn route_via_capture_context(
        &mut self,
        capture_ctx: &mut crate::capture_context::VulkanCaptureContext,
        req: &DmabufBlitRequest<'_>,
        params: crate::capture_context::FusedBlitParams,
        dst_storage_writable: bool,
        max_texture_dimension_2d: u32,
        wait_sync_fds: Vec<OwnedFd>,
    ) -> Result<Option<crate::capture_context::CaptureContextSubmission>, GpuError> {
        if !should_use_fused_capture_context(req, dst_storage_writable) {
            return Ok(None);
        }
        let src = req.source.external_dmabuf.as_ref().ok_or_else(|| {
            GpuError::DmabufImport(
                "fused VulkanCaptureContext routing requires an external DMA-BUF source".to_owned(),
            )
        })?;
        req.crop.validate((src.desc.width, src.desc.height))?;
        if is_planar_capture_fourcc(req.dst.fourcc) {
            let _ = validate_planar_capture_dmabuf_desc(
                &req.dst,
                max_texture_dimension_2d,
                capture_ctx.capabilities().p010_storage_kind,
            )?;
        } else if !dst_storage_writable {
            return Err(GpuError::DmabufImport(format!(
                "capture destination FourCC {:#010x} requires storage write access for fused compute",
                req.dst.fourcc
            )));
        } else {
            let _ = validate_capture_dmabuf_desc_scalable(
                &req.dst,
                req.crop,
                max_texture_dimension_2d,
                true,
            )?;
        }
        let dst_buffer_id = req.dst_buffer_id.ok_or_else(|| {
            GpuError::DmabufImport(
                "fused VulkanCaptureContext routing requires a destination ClientBufferId"
                    .to_owned(),
            )
        })?;
        capture_ctx
            .submit_fused_dmabuf_blit(
                src.cache_key,
                &src.desc,
                dst_buffer_id,
                &req.dst,
                params,
                wait_sync_fds,
            )
            .map(Some)
    }

    pub fn encode_dmabuf_blit(
        &mut self,
        ctx: &VulkanHostContext,
        req: &DmabufBlitRequest<'_>,
    ) -> Result<EncodedDmabufBlit, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (src_texture, src_format, src_size) = req.source.wgpu_texture.ok_or_else(|| {
            GpuError::DmabufImport(
                "DMA-BUF capture blit requires a wgpu source texture on this context".to_owned(),
            )
        })?;
        req.crop.validate(src_size)?;
        validate_source_texture_for_blit(src_texture, src_format, src_size)?;
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let dst_format = validate_capture_dmabuf_desc(&req.dst, req.crop, max_dim)?;

        if !ctx.supports_dmabuf_export() {
            return Err(GpuError::DmabufImport(
                "active VulkanHostContext does not support zero-copy DMA-BUF capture blit"
                    .to_owned(),
            ));
        }

        let prefer_copy_dst = !req.source.src_swap_rb
            && prefers_copy_dst(src_format, src_texture.usage(), dst_format);
        let target_pin = match req.dst_buffer_id {
            Some(buffer_id) => self.target_cache.get_or_import(
                ctx,
                buffer_id,
                &req.dst,
                dst_format,
                prefer_copy_dst,
            )?,
            None => CaptureTargetPin::new(Arc::new(import_capture_dmabuf_target(
                ctx,
                &req.dst,
                dst_format,
                prefer_copy_dst,
            )?)),
        };
        self.encode_dmabuf_blit_with_pin(ctx, req, target_pin, dst_format)
    }

    pub(crate) fn encode_dmabuf_blit_with_pin(
        &mut self,
        ctx: &VulkanHostContext,
        req: &DmabufBlitRequest<'_>,
        target_pin: CaptureTargetPin,
        dst_format: ClientFormatInfo,
    ) -> Result<EncodedDmabufBlit, GpuError> {
        let (src_texture, src_format, src_size) = req.source.wgpu_texture.ok_or_else(|| {
            GpuError::DmabufImport(
                "DMA-BUF capture blit requires a wgpu source texture on this context".to_owned(),
            )
        })?;
        let target = target_pin.target();
        let plan = select_capture_blit_plan_with_src_swap(
            src_format,
            src_texture.usage(),
            dst_format,
            target.supports_copy_dst(),
            target.supports_render_attachment(),
            req.source.src_swap_rb,
        )?;
        validate_target_layout(target, plan)?;

        let for_copy_dst = plan.strategy == CaptureBlitStrategy::DirectCopy;
        let blit = BlitCommands {
            src_texture,
            src_size,
            crop: req.crop,
            dst_texture: target.texture(),
            dst_view: target.view(),
            dst_wgpu_format: dst_format.wgpu_format,
            plan,
            src_swap_rb: req.source.src_swap_rb,
            contents: req.contents,
            hdr_tonemap: req.hdr_tonemap,
        };
        let (command_buffer, uniform_lease) =
            self.encode_dmabuf_blit_batch(ctx, target, for_copy_dst, req.contents, &blit)?;
        Ok(EncodedDmabufBlit {
            command_buffer,
            target_pin,
            uniform_lease,
            report: CaptureBlitReport {
                strategy: plan.strategy,
                width: req.dst.width,
                height: req.dst.height,
                dst_fourcc: req.dst.fourcc,
                dst_modifier: req.dst.modifier,
            },
        })
    }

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
        let req = DmabufBlitRequest {
            source: CaptureSourceSurface::from_wgpu(src_texture, src_format, src_size),
            crop,
            dst_buffer_id: None,
            dst: *dst,
            contents: CaptureTargetContents::Discard,
            hdr_tonemap,
        };
        let encoded = self.encode_dmabuf_blit(ctx, &req)?;
        let (cmd, target_pin, uniform_lease, report) = encoded.into_parts();
        let submission = ctx.queue().submit([cmd]);
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|err| {
                GpuError::Poll(format!("waiting for DMA-BUF capture blit failed: {err}"))
            })?;
        drop(uniform_lease);
        drop(target_pin);
        Ok(report)
    }

    fn encode_dmabuf_blit_batch(
        &mut self,
        ctx: &VulkanHostContext,
        target: &crate::dmabuf_bridge::ImportedCaptureTarget,
        for_copy_dst: bool,
        contents: CaptureTargetContents,
        blit: &BlitCommands<'_>,
    ) -> Result<(wgpu::CommandBuffer, Option<UniformRingLease>), GpuError> {
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-capture-dmabuf-blit"),
            });
        if !record_capture_target_acquire(ctx, &mut encoder, target, for_copy_dst, contents) {
            return Err(barrier_error(ctx, "acquire"));
        }
        let uniform_lease = blit.encode_into(ctx, &mut encoder, &mut self.pipelines, false)?;
        if !record_capture_target_release(ctx, &mut encoder, target, for_copy_dst, contents) {
            return Err(barrier_error(ctx, "release"));
        }
        Ok((encoder.finish(), uniform_lease))
    }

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
        let (plan, uniform_lease) = self.encode_blit_to_texture_inner(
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
        drop(uniform_lease);
        Ok(plan)
    }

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
        let (plan, _lease) = self.encode_blit_to_texture_inner(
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
        )?;
        Ok(plan)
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
    ) -> Result<(CaptureBlitPlan, Option<UniformRingLease>), GpuError> {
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
        let lease = BlitCommands {
            src_texture,
            src_size,
            crop,
            dst_texture,
            dst_view: &dst_view,
            dst_wgpu_format: dst_format.wgpu_format,
            plan,
            src_swap_rb: false,
            contents: CaptureTargetContents::Discard,
            hdr_tonemap,
        }
        .encode_into(ctx, encoder, &mut self.pipelines, per_call_uniforms)?;
        Ok((plan, lease))
    }
}

#[cfg(test)]
mod tests;
