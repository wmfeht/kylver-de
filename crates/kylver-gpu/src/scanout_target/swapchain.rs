// SPDX-License-Identifier: MIT

use super::{
    ClientFormatInfo, GpuError, ScanoutDmabufDesc, ScanoutSlot, VulkanHostContext,
    import::import_scanout_slot, validate_scanout_desc,
};
use ash::vk;
use std::fmt;
use std::sync::atomic::Ordering;

impl fmt::Debug for ScanoutSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScanoutSlot")
            .field("slot_key", &self.slot_key)
            .field("generation", &self.generation)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format_info", &self.format_info)
            .field("modifier", &format_args!("{:#x}", self.modifier))
            .field("supports_sampling", &self.supports_sampling)
            .field("supports_copy_src", &self.supports_copy_src)
            .field("swaps_red_blue", &self.swaps_red_blue)
            .finish_non_exhaustive()
    }
}

impl ScanoutSlot {
    /// Returns the caller-assigned stable key identifying this scanout slot (e.g. DRM framebuffer
    /// handle or swapchain buffer handle).
    #[must_use]
    pub const fn slot_key(&self) -> u64 {
        self.slot_key
    }

    /// Returns a monotonic allocation generation that advances whenever this slot's backing
    /// texture is imported or recreated, enabling cached [`crate::BackdropBlurPipeline`] source
    /// bind groups.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the underlying renderable `wgpu::Texture`.
    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Returns the default `wgpu::TextureView` suitable for `SceneCompositor` render passes.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Returns the `wgpu::TextureFormat` of this scanout render target.
    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.format_info.wgpu_format
    }

    /// Returns full DRM/Vulkan/`wgpu` pixel format metadata for this slot.
    #[must_use]
    pub const fn format_info(&self) -> ClientFormatInfo {
        self.format_info
    }

    /// Returns the target width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the target height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns `(width, height)` in pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns the Linux DRM format modifier of the backing GBM buffer.
    #[must_use]
    pub const fn modifier(&self) -> u64 {
        self.modifier
    }

    /// Returns the non-owning raw `vk::Image` handle used for foreign-queue KMS handoff barriers.
    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.raw_image
    }

    /// Returns `true` if this scanout slot supports [`wgpu::TextureUsages::TEXTURE_BINDING`].
    #[must_use]
    pub const fn supports_sampling(&self) -> bool {
        self.supports_sampling
    }

    /// Returns `true` if this scanout slot supports [`wgpu::TextureUsages::COPY_SRC`].
    #[must_use]
    pub const fn supports_copy_src(&self) -> bool {
        self.supports_copy_src
    }

    /// Returns `true` once a release barrier has handed a rendered frame in this slot to KMS, so
    /// its pixels must survive the next acquire for damage-clipped partial rendering.
    #[must_use]
    pub fn has_defined_contents(&self) -> bool {
        self.contents_defined.load(Ordering::Acquire)
    }

    /// Records that this slot now holds a rendered frame (its image was released in `GENERAL`).
    pub(super) fn mark_contents_defined(&self) {
        self.contents_defined.store(true, Ordering::Release);
    }

    pub fn rollback_contents_defined(&self, was_defined: bool) {
        if !was_defined {
            self.contents_defined.store(false, Ordering::Release);
        }
    }

    /// Returns `true` when this slot's backing format (`XR30`/`AR30`) swaps red and blue channels
    /// relative to `wgpu::TextureFormat::Rgb10a2Unorm` and requires `swap_rb = true` during HDR
    /// output encoding.
    #[must_use]
    pub const fn swaps_red_blue(&self) -> bool {
        self.swaps_red_blue
    }

    fn matches_desc(&self, desc: &ScanoutDmabufDesc<'_>) -> bool {
        self.width == desc.width
            && self.height == desc.height
            && self.format_info.fourcc == desc.fourcc
            && self.modifier == desc.modifier
    }
}

/// Per-output cache of pre-allocated GBM scanout DMA-BUF slots imported once as renderable
/// `wgpu::Texture`s (typically triple-buffered, 3–4 slots) with zero per-frame imports or
/// allocations in steady state.
#[derive(Debug)]
pub struct ScanoutSwapchain {
    slots: Vec<ScanoutSlot>,
    next_generation: u64,
}

impl Default for ScanoutSwapchain {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanoutSwapchain {
    /// Creates an empty [`ScanoutSwapchain`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            next_generation: 1,
        }
    }

    /// Imports `desc` as a renderable [`ScanoutSlot`] keyed by `slot_key` if not already cached
    /// (or if dimensions/format/modifier changed), returning a reference to the cached slot with
    /// zero per-frame allocations on cache hits.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `desc.width == 0 || desc.height == 0` or
    ///   dimensions exceed `max_texture_dimension_2d`.
    /// - Returns [`GpuError::ScanoutTarget`] if the FourCC, plane count, stride, offset, DRM
    ///   modifier features, or Vulkan external-memory import fails.
    pub fn import_slot(
        &mut self,
        ctx: &VulkanHostContext,
        slot_key: u64,
        desc: &ScanoutDmabufDesc<'_>,
    ) -> Result<&ScanoutSlot, GpuError> {
        self.import_slot_with_swap_rb(ctx, slot_key, desc, false)
    }

    /// Variant of [`Self::import_slot`] allowing `XR30`/`AR30` (`swaps_red_blue()`) scanout
    /// targets when `allow_swap_rb` is `true` (strictly for HDR outputs driven by
    /// `HdrOutputEncodePass`).
    ///
    /// # Errors
    /// Same as [`Self::import_slot`]; rejects `swaps_red_blue()` formats when `allow_swap_rb` is
    /// `false`.
    pub fn import_slot_with_swap_rb(
        &mut self,
        ctx: &VulkanHostContext,
        slot_key: u64,
        desc: &ScanoutDmabufDesc<'_>,
        allow_swap_rb: bool,
    ) -> Result<&ScanoutSlot, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        if let Some(existing_idx) = self.slots.iter().position(|s| s.slot_key == slot_key) {
            let existing = &self.slots[existing_idx];
            if existing.matches_desc(desc) && (!existing.swaps_red_blue() || allow_swap_rb) {
                return Ok(&self.slots[existing_idx]);
            }
            let max_dim = ctx.device().limits().max_texture_dimension_2d;
            let format_info = validate_scanout_desc(desc, max_dim, allow_swap_rb)?;
            let mut replacement = import_scanout_slot(ctx, slot_key, desc, format_info)?;
            replacement.generation = self.next_generation;
            self.next_generation = self.next_generation.wrapping_add(1).max(1);
            self.slots[existing_idx] = replacement;
            return Ok(&self.slots[existing_idx]);
        }

        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let format_info = validate_scanout_desc(desc, max_dim, allow_swap_rb)?;
        let mut imported = import_scanout_slot(ctx, slot_key, desc, format_info)?;
        imported.generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.slots.push(imported);
        let idx = self.slots.len() - 1;
        Ok(&self.slots[idx])
    }

    /// Looks up a previously imported [`ScanoutSlot`] by `slot_key`.
    #[must_use]
    pub fn get_slot(&self, slot_key: u64) -> Option<&ScanoutSlot> {
        self.slots.iter().find(|s| s.slot_key == slot_key)
    }

    /// Removes a single slot by `slot_key`, returning `true` if a slot was removed.
    pub fn remove_slot(&mut self, slot_key: u64) -> bool {
        if let Some(idx) = self.slots.iter().position(|s| s.slot_key == slot_key) {
            self.slots.swap_remove(idx);
            true
        } else {
            false
        }
    }

    /// Drops all imported scanout slots (call on output resize, VT resume, or before recreating
    /// [`VulkanHostContext`] on `GPU_LOST`).
    pub fn clear(&mut self) {
        self.slots.clear();
    }

    /// Returns the number of currently imported scanout slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` if no scanout slots are currently imported.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}
