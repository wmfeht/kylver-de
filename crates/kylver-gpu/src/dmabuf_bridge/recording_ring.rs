// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use tracing::debug;

use super::ExportedDmabuf;
use super::panel::{
    VkImageGuard, VkMemoryGuard, allocate_panel_memory, export_panel_fd, panel_layout,
};
use crate::capture_context::DEFAULT_RECORDING_RING_SLOTS;
use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::dmabuf_bridge::DRM_FORMAT_MOD_LINEAR;
use crate::error::GpuError;
use crate::format_table::{
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, fourcc_to_client_format,
};

fn validate_packed_ring_fourcc(fourcc: u32) -> Result<(vk::Format, u32), GpuError> {
    if !matches!(
        fourcc,
        DRM_FORMAT_XBGR8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_XBGR2101010
    ) {
        return Err(GpuError::DmabufExport(format!(
            "unsupported packed recording ring FourCC {fourcc:#010x}"
        )));
    }
    let info = fourcc_to_client_format(fourcc).ok_or_else(|| {
        GpuError::DmabufExport(format!(
            "packed recording ring FourCC {fourcc:#010x} missing from format table"
        ))
    })?;
    Ok((info.vk_format, info.bytes_per_pixel))
}

pub struct PackedRecordingRingSlot {
    drop_device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    dmabuf: ExportedDmabuf,
    slot_index: usize,
    contents_defined: AtomicBool,
}

impl std::fmt::Debug for PackedRecordingRingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackedRecordingRingSlot")
            .field("slot_index", &self.slot_index)
            .field("width", &self.dmabuf.width)
            .field("height", &self.dmabuf.height)
            .field("fourcc", &format_args!("{:#010x}", self.dmabuf.fourcc))
            .field("modifier", &format_args!("{:#x}", self.dmabuf.modifier))
            .field("contents_defined", &self.has_defined_contents())
            .finish_non_exhaustive()
    }
}

impl PackedRecordingRingSlot {
    #[must_use]
    pub const fn slot_index(&self) -> usize {
        self.slot_index
    }

    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.image
    }

    #[must_use]
    pub const fn dmabuf(&self) -> &ExportedDmabuf {
        &self.dmabuf
    }

    pub fn export_dmabuf(&self) -> Result<ExportedDmabuf, GpuError> {
        self.dmabuf.try_clone()
    }

    #[must_use]
    pub fn has_defined_contents(&self) -> bool {
        self.contents_defined.load(Ordering::Acquire)
    }

    pub fn mark_contents_defined(&self) {
        self.contents_defined.store(true, Ordering::Release);
    }

    pub fn rollback_contents_defined(&self, was_defined: bool) {
        if !was_defined {
            self.contents_defined.store(false, Ordering::Release);
        }
    }
}

impl Drop for PackedRecordingRingSlot {
    #[expect(
        unsafe_code,
        reason = "destroying PackedRecordingRingSlot Vulkan image and memory requires unsafe ash calls"
    )]
    fn drop(&mut self) {
        if self.image != vk::Image::null() {
            // SAFETY: `self.image` belongs to `self.drop_device` and all pins have released.
            unsafe { self.drop_device.destroy_image(self.image, None) };
        }
        if self.memory != vk::DeviceMemory::null() {
            // SAFETY: `self.image` was just destroyed above.
            unsafe { self.drop_device.free_memory(self.memory, None) };
        }
    }
}

#[derive(Debug)]
pub struct PackedRecordingRingPool {
    slots: Vec<Arc<PackedRecordingRingSlot>>,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    next_cursor: usize,
}

impl PackedRecordingRingPool {
    pub fn allocate(
        ctx: &VulkanHostContext,
        (width, height): (u32, u32),
        fourcc: u32,
        slot_count: usize,
    ) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let (vk_format, bpp) = validate_packed_ring_fourcc(fourcc)?;
        if !ctx.supports_dmabuf_export() {
            return Err(GpuError::DmabufExport(
                "active VulkanHostContext does not support packed recording DMA-BUF export"
                    .to_owned(),
            ));
        }
        let interop = ctx.interop().ok_or_else(|| {
            GpuError::DmabufExport("Vulkan interop handles are unavailable".to_owned())
        })?;
        let count = slot_count.max(1);
        let mut slots = Vec::with_capacity(count);
        for slot_index in 0..count {
            let slot = allocate_packed_slot(
                interop,
                (width, height),
                (fourcc, vk_format, bpp),
                slot_index,
            )?;
            slots.push(Arc::new(slot));
        }
        let modifier = slots
            .first()
            .map_or(DRM_FORMAT_MOD_LINEAR, |slot| slot.dmabuf.modifier);
        debug!(
            width,
            height,
            fourcc = format_args!("{fourcc:#010x}"),
            modifier = format_args!("{modifier:#x}"),
            slots = count,
            "allocated packed recording DMA-BUF ring pool"
        );
        Ok(Self {
            slots,
            width,
            height,
            fourcc,
            modifier,
            next_cursor: 0,
        })
    }

    pub fn allocate_default(
        ctx: &VulkanHostContext,
        size: (u32, u32),
        fourcc: u32,
    ) -> Result<Self, GpuError> {
        Self::allocate(ctx, size, fourcc, DEFAULT_RECORDING_RING_SLOTS)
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
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[must_use]
    pub const fn fourcc(&self) -> u32 {
        self.fourcc
    }

    #[must_use]
    pub const fn modifier(&self) -> u64 {
        self.modifier
    }

    #[must_use]
    pub fn slot_arc(&self, index: usize) -> Option<Arc<PackedRecordingRingSlot>> {
        self.slots.get(index).map(Arc::clone)
    }

    #[must_use]
    pub fn next_slot(&mut self) -> Option<Arc<PackedRecordingRingSlot>> {
        if self.slots.is_empty() {
            return None;
        }
        let idx = self.next_cursor % self.slots.len();
        self.next_cursor = (idx + 1) % self.slots.len();
        Some(Arc::clone(&self.slots[idx]))
    }

    pub fn clear(&mut self) {
        self.slots.clear();
        self.next_cursor = 0;
    }
}

#[expect(
    unsafe_code,
    reason = "creating a DMA-BUF exportable packed VkImage requires unsafe ash::Device::create_image"
)]
fn create_exportable_packed_image(
    interop: &VulkanInteropHandles,
    width: u32,
    height: u32,
    vk_format: vk::Format,
) -> Result<(vk::Image, bool), GpuError> {
    let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::TRANSFER_DST
        | vk::ImageUsageFlags::TRANSFER_SRC
        | vk::ImageUsageFlags::SAMPLED;
    let extent = vk::Extent3D {
        width,
        height,
        depth: 1,
    };

    if interop.has_extension(ash::ext::image_drm_format_modifier::NAME) {
        let modifiers = [DRM_FORMAT_MOD_LINEAR];
        let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut modifier_list =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
        let create_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_mem_info)
            .push_next(&mut modifier_list);

        // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are
        // enabled on `interop.device()`, and all `pNext` structs live on the stack across the call.
        if let Ok(image) = unsafe { interop.device().create_image(&create_info, None) } {
            return Ok((image, true));
        }
    }

    let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let create_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(extent)
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::LINEAR)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem_info);

    // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
    // `ext_mem_info` lives on the stack across the call.
    let image = unsafe { interop.device().create_image(&create_info, None) }.map_err(|err| {
        GpuError::DmabufExport(format!("packed ring vkCreateImage failed: {err}"))
    })?;
    Ok((image, false))
}

fn allocate_packed_slot(
    interop: &VulkanInteropHandles,
    (width, height): (u32, u32),
    (fourcc, vk_format, bpp): (u32, vk::Format, u32),
    slot_index: usize,
) -> Result<PackedRecordingRingSlot, GpuError> {
    let (vk_image, used_drm_modifier) =
        create_exportable_packed_image(interop, width, height, vk_format)?;
    // Declare `memory_guard` before `image_guard` so unwind destroys `VkImage` before `VkDeviceMemory`.
    let mut memory_guard = VkMemoryGuard::empty(interop.device());
    let mut image_guard = VkImageGuard::new(interop.device(), vk_image);

    let vk_memory = allocate_panel_memory(interop, vk_image, &mut memory_guard)?;
    let (modifier, stride, offset) =
        panel_layout(interop, vk_image, used_drm_modifier, width, bpp)?;
    let fd: OwnedFd = export_panel_fd(interop, vk_memory)?;

    Ok(PackedRecordingRingSlot {
        drop_device: interop.device().clone(),
        image: image_guard.disarm(),
        memory: memory_guard.disarm(),
        dmabuf: ExportedDmabuf {
            fd,
            width,
            height,
            stride,
            offset,
            fourcc,
            modifier,
        },
        slot_index,
        contents_defined: AtomicBool::new(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888};
    use crate::format_table::DRM_FORMAT_NV12;

    #[test]
    fn packed_ring_fourcc_validation_accepts_xbgr_xrgb_xb30_and_rejects_others() {
        assert_eq!(
            validate_packed_ring_fourcc(DRM_FORMAT_XBGR8888).expect("XB24"),
            (vk::Format::R8G8B8A8_UNORM, 4)
        );
        assert_eq!(
            validate_packed_ring_fourcc(DRM_FORMAT_XRGB8888).expect("XR24"),
            (vk::Format::B8G8R8A8_UNORM, 4)
        );
        assert_eq!(
            validate_packed_ring_fourcc(DRM_FORMAT_XBGR2101010).expect("XB30"),
            (vk::Format::A2B10G10R10_UNORM_PACK32, 4)
        );
        for bad in [DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_NV12] {
            assert!(
                validate_packed_ring_fourcc(bad).is_err(),
                "fourcc {bad:#010x} must be rejected"
            );
        }
    }

    #[test]
    fn packed_ring_rejects_zero_dimensions_and_pins_slots_across_clear() {
        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        assert!(matches!(
            PackedRecordingRingPool::allocate(&ctx, (0, 64), DRM_FORMAT_XBGR8888, 3),
            Err(GpuError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            PackedRecordingRingPool::allocate(&ctx, (64, 0), DRM_FORMAT_XBGR2101010, 3),
            Err(GpuError::InvalidDimensions { .. })
        ));
        if !ctx.supports_dmabuf_export() {
            assert!(matches!(
                PackedRecordingRingPool::allocate_default(&ctx, (64, 64), DRM_FORMAT_XBGR8888),
                Err(GpuError::DmabufExport(_))
            ));
            return;
        }
        for fourcc in [
            DRM_FORMAT_XBGR8888,
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_XBGR2101010,
        ] {
            let mut pool = PackedRecordingRingPool::allocate_default(&ctx, (64, 64), fourcc)
                .expect("allocate packed recording ring");
            assert_eq!(pool.len(), DEFAULT_RECORDING_RING_SLOTS);
            assert_eq!(pool.size(), (64, 64));
            assert_eq!(pool.fourcc(), fourcc);

            let s0 = pool.next_slot().expect("slot 0");
            let s1 = pool.next_slot().expect("slot 1");
            let s2 = pool.next_slot().expect("slot 2");
            let s0_again = pool.next_slot().expect("wrap to slot 0");
            assert_eq!(
                [
                    s0.slot_index(),
                    s1.slot_index(),
                    s2.slot_index(),
                    s0_again.slot_index()
                ],
                [0, 1, 2, 0]
            );
            assert!(!s0.has_defined_contents());
            s0.mark_contents_defined();
            assert!(s0.has_defined_contents());
            s0.rollback_contents_defined(false);
            assert!(!s0.has_defined_contents());
            let dup = s0.export_dmabuf().expect("dup packed dmabuf");
            assert_eq!(dup.fourcc, fourcc);
            assert!(dup.stride >= 64 * 4);

            // Clearing the pool evicts pool references while pinned Arc handles stay valid.
            let weak_s1 = Arc::downgrade(&s1);
            drop(s1);
            assert_eq!(Arc::strong_count(&s0), 3);
            pool.clear();
            assert!(pool.is_empty());
            assert!(weak_s1.upgrade().is_none());
            assert_eq!(Arc::strong_count(&s0), 2);
            drop(s0_again);
            assert_eq!(Arc::strong_count(&s0), 1);
            drop(s0);
            drop(s2);
        }
    }
}
