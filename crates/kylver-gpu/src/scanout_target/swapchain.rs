// SPDX-License-Identifier: MIT

use super::{
    ClientFormatInfo, GpuError, ScanoutDmabufDesc, ScanoutSlot, VulkanHostContext,
    import::import_scanout_slot, validate_scanout_desc,
};
use crate::wgpu;
use ash::vk;
use std::fmt;
use std::sync::Arc;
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
    #[must_use]
    pub const fn slot_key(&self) -> u64 {
        self.slot_key
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.format_info.wgpu_format
    }

    #[must_use]
    pub const fn format_info(&self) -> ClientFormatInfo {
        self.format_info
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[must_use]
    pub const fn modifier(&self) -> u64 {
        self.modifier
    }

    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.raw_image
    }

    #[must_use]
    pub const fn supports_sampling(&self) -> bool {
        self.supports_sampling
    }

    #[must_use]
    pub const fn supports_copy_src(&self) -> bool {
        self.supports_copy_src
    }

    #[must_use]
    pub fn has_defined_contents(&self) -> bool {
        self.contents_defined.load(Ordering::Acquire)
    }

    pub(super) fn mark_contents_defined(&self) {
        self.contents_defined.store(true, Ordering::Release);
    }

    pub fn rollback_contents_defined(&self, was_defined: bool) {
        if !was_defined {
            self.contents_defined.store(false, Ordering::Release);
        }
    }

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

#[derive(Debug)]
pub struct ScanoutSwapchain {
    slots: Vec<Arc<ScanoutSlot>>,
    next_generation: u64,
}

impl Default for ScanoutSwapchain {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanoutSwapchain {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            next_generation: 1,
        }
    }

    pub fn import_slot(
        &mut self,
        ctx: &VulkanHostContext,
        slot_key: u64,
        desc: &ScanoutDmabufDesc<'_>,
    ) -> Result<&ScanoutSlot, GpuError> {
        self.import_slot_with_swap_rb(ctx, slot_key, desc, false)
    }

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
                return Ok(self.slots[existing_idx].as_ref());
            }
            let max_dim = ctx.device().limits().max_texture_dimension_2d;
            let format_info = validate_scanout_desc(desc, max_dim, allow_swap_rb)?;
            let mut replacement = import_scanout_slot(ctx, slot_key, desc, format_info)?;
            replacement.generation = self.next_generation;
            self.next_generation = self.next_generation.wrapping_add(1).max(1);
            self.slots[existing_idx] = Arc::new(replacement);
            return Ok(self.slots[existing_idx].as_ref());
        }

        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let format_info = validate_scanout_desc(desc, max_dim, allow_swap_rb)?;
        let mut imported = import_scanout_slot(ctx, slot_key, desc, format_info)?;
        imported.generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.slots.push(Arc::new(imported));
        let idx = self.slots.len() - 1;
        Ok(self.slots[idx].as_ref())
    }

    #[must_use]
    pub fn get_slot(&self, slot_key: u64) -> Option<&ScanoutSlot> {
        self.slots
            .iter()
            .find(|s| s.slot_key == slot_key)
            .map(Arc::as_ref)
    }

    #[must_use]
    pub fn get_slot_arc(&self, slot_key: u64) -> Option<Arc<ScanoutSlot>> {
        self.slots
            .iter()
            .find(|s| s.slot_key == slot_key)
            .map(Arc::clone)
    }

    pub fn remove_slot(&mut self, slot_key: u64) -> bool {
        if let Some(idx) = self.slots.iter().position(|s| s.slot_key == slot_key) {
            self.slots.swap_remove(idx);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }

    #[cfg(test)]
    pub(super) fn push_slot_for_test(&mut self, slot: Arc<ScanoutSlot>) {
        self.slots.push(slot);
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}
