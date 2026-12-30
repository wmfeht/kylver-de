// SPDX-License-Identifier: MIT

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;

use super::dmabuf::create_planar_storage_views;
use super::pipelines::find_memory_type_index;
use crate::dmabuf_bridge::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;
use crate::format_table::{
    P010StorageKind, PlanarCaptureFormatInfo, PlanarPlaneLayout,
    compute_aliased_linear_planar_layout, fourcc_to_planar_capture_format,
};

pub const DEFAULT_RECORDING_RING_SLOTS: usize = 3;

#[derive(Debug)]
pub struct ExportedPlanarDmabuf {
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<PlanarPlaneLayout>,
}

impl ExportedPlanarDmabuf {
    pub fn try_clone(&self) -> Result<Self, GpuError> {
        let fd = rustix::io::fcntl_dupfd_cloexec(&self.fd, 0).map_err(|err| {
            GpuError::DmabufExport(format!("failed to dup planar recording DMA-BUF fd: {err}"))
        })?;
        Ok(Self {
            fd,
            width: self.width,
            height: self.height,
            fourcc: self.fourcc,
            modifier: self.modifier,
            planes: self.planes.clone(),
        })
    }
}

pub struct RecordingRingSlot {
    drop_device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    plane_views: [vk::ImageView; 2],
    dmabuf: ExportedPlanarDmabuf,
    slot_index: usize,
    format_info: PlanarCaptureFormatInfo,
    contents_defined: AtomicBool,
}

impl std::fmt::Debug for RecordingRingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingRingSlot")
            .field("slot_index", &self.slot_index)
            .field("width", &self.dmabuf.width)
            .field("height", &self.dmabuf.height)
            .field("fourcc", &self.dmabuf.fourcc)
            .field("modifier", &format_args!("{:#x}", self.dmabuf.modifier))
            .field("contents_defined", &self.has_defined_contents())
            .finish_non_exhaustive()
    }
}

impl RecordingRingSlot {
    #[must_use]
    pub const fn slot_index(&self) -> usize {
        self.slot_index
    }

    #[must_use]
    pub const fn format_info(&self) -> PlanarCaptureFormatInfo {
        self.format_info
    }

    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.image
    }

    #[must_use]
    pub const fn plane_views(&self) -> [vk::ImageView; 2] {
        self.plane_views
    }

    #[must_use]
    pub const fn dmabuf(&self) -> &ExportedPlanarDmabuf {
        &self.dmabuf
    }

    pub fn export_dmabuf(&self) -> Result<ExportedPlanarDmabuf, GpuError> {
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

impl Drop for RecordingRingSlot {
    #[expect(
        unsafe_code,
        reason = "destroying RecordingRingSlot Vulkan views, image, and memory requires unsafe ash calls"
    )]
    fn drop(&mut self) {
        for view in self.plane_views {
            if view != vk::ImageView::null() {
                // SAFETY: `view` belongs to `self.drop_device` and all pins have released.
                unsafe { self.drop_device.destroy_image_view(view, None) };
            }
        }
        if self.image != vk::Image::null() {
            // SAFETY: Plane views were just destroyed above.
            unsafe { self.drop_device.destroy_image(self.image, None) };
        }
        if self.memory != vk::DeviceMemory::null() {
            // SAFETY: `self.image` was just destroyed above.
            unsafe { self.drop_device.free_memory(self.memory, None) };
        }
    }
}

pub(super) struct PlanarRingAllocEnv<'a> {
    pub(super) device: &'a ash::Device,
    pub(super) ext_mem_fd: &'a ash::khr::external_memory_fd::Device,
    pub(super) memory_properties: &'a vk::PhysicalDeviceMemoryProperties,
    pub(super) supports_drm_modifier: bool,
    pub(super) p010_kind: P010StorageKind,
}

#[derive(Debug)]
pub struct RecordingRingPool {
    slots: Vec<Arc<RecordingRingSlot>>,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    next_cursor: usize,
}

impl RecordingRingPool {
    pub(super) fn allocate(
        env: &PlanarRingAllocEnv<'_>,
        (width, height): (u32, u32),
        fourcc: u32,
        modifier: u64,
        slot_count: usize,
    ) -> Result<Self, GpuError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let info = fourcc_to_planar_capture_format(fourcc, env.p010_kind).ok_or_else(|| {
            GpuError::DmabufExport(format!(
                "unsupported planar recording FourCC {fourcc:#010x}"
            ))
        })?;
        let count = slot_count.max(1);
        let mut slots = Vec::with_capacity(count);
        for slot_index in 0..count {
            let slot = allocate_planar_slot(env, info, (width, height), modifier, slot_index)?;
            slots.push(Arc::new(slot));
        }
        Ok(Self {
            slots,
            width,
            height,
            fourcc,
            modifier,
            next_cursor: 0,
        })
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
    pub fn slot_arc(&self, index: usize) -> Option<Arc<RecordingRingSlot>> {
        self.slots.get(index).map(Arc::clone)
    }

    #[must_use]
    pub fn next_slot(&mut self) -> Option<Arc<RecordingRingSlot>> {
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
    reason = "allocating a contiguous DMA-BUF-exportable NV12/P010 VkImage and exporting its fd require unsafe ash calls"
)]
fn allocate_planar_slot(
    env: &PlanarRingAllocEnv<'_>,
    info: PlanarCaptureFormatInfo,
    (width, height): (u32, u32),
    modifier: u64,
    slot_index: usize,
) -> Result<RecordingRingSlot, GpuError> {
    let use_modifier = env.supports_drm_modifier && modifier != DRM_FORMAT_MOD_INVALID;
    let format_list = info.format_list();
    let mut list_info = vk::ImageFormatListCreateInfo::default().view_formats(&format_list);
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_list = vk::ImageDrmFormatModifierListCreateInfoEXT::default()
        .drm_format_modifiers(std::slice::from_ref(&modifier));
    let mut create_info = vk::ImageCreateInfo::default()
        .flags(vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE)
        .image_type(vk::ImageType::TYPE_2D)
        .format(info.vk_format)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem)
        .push_next(&mut list_info);
    if use_modifier {
        create_info = create_info
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .push_next(&mut mod_list);
    } else {
        create_info = create_info.tiling(vk::ImageTiling::LINEAR);
    }
    // SAFETY: `env.device` is live and all `pNext` structs live on the stack across the call.
    let image = unsafe { env.device.create_image(&create_info, None) }.map_err(|err| {
        GpuError::DmabufExport(format!("planar ring vkCreateImage failed: {err}"))
    })?;
    // SAFETY: `image` was just created on `env.device`.
    let mem_reqs = unsafe { env.device.get_image_memory_requirements(image) };
    let mem_type = find_memory_type_index(
        env.memory_properties,
        mem_reqs.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| {
        find_memory_type_index(
            env.memory_properties,
            mem_reqs.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        )
    })
    .ok_or_else(|| {
        // SAFETY: `image` is unbound.
        unsafe { env.device.destroy_image(image, None) };
        GpuError::DmabufExport("no compatible memory type for planar recording ring".to_owned())
    })?;
    let mut export_info = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut export_info)
        .push_next(&mut dedicated);
    // SAFETY: `alloc_info` references live stack `pNext` structs matching `mem_reqs`.
    let memory = unsafe { env.device.allocate_memory(&alloc_info, None) }.map_err(|err| {
        // SAFETY: `image` is unbound.
        unsafe { env.device.destroy_image(image, None) };
        GpuError::DmabufExport(format!("planar ring vkAllocateMemory failed: {err}"))
    })?;
    // SAFETY: `memory` matches `mem_reqs` with offset 0.
    if let Err(err) = unsafe { env.device.bind_image_memory(image, memory, 0) } {
        // SAFETY: `image` has no views and belongs to `env.device`.
        unsafe { env.device.destroy_image(image, None) };
        // SAFETY: `image` was just destroyed so `memory` is unused.
        unsafe { env.device.free_memory(memory, None) };
        return Err(GpuError::DmabufExport(format!(
            "planar ring vkBindImageMemory failed: {err}"
        )));
    }
    let plane_views = match create_planar_storage_views(env.device, image, info) {
        Ok(views) => views,
        Err(err) => {
            // SAFETY: No views exist and `image` belongs to `env.device`.
            unsafe { env.device.destroy_image(image, None) };
            // SAFETY: `image` was just destroyed so `memory` is unused.
            unsafe { env.device.free_memory(memory, None) };
            return Err(err);
        }
    };
    let planes =
        query_planar_subresource_layouts(env.device, image, info, (width, height), use_modifier)?;
    let get_fd_info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    // SAFETY: `memory` was allocated with `ExportMemoryAllocateInfo(DMA_BUF_EXT)`.
    let raw_fd = unsafe { env.ext_mem_fd.get_memory_fd(&get_fd_info) }.map_err(|err| {
        // SAFETY: Plane 0 view was created above and never submitted.
        unsafe { env.device.destroy_image_view(plane_views.0, None) };
        // SAFETY: Plane 1 view was created above and never submitted.
        unsafe { env.device.destroy_image_view(plane_views.1, None) };
        // SAFETY: Both views were just destroyed.
        unsafe { env.device.destroy_image(image, None) };
        // SAFETY: `image` was just destroyed.
        unsafe { env.device.free_memory(memory, None) };
        GpuError::DmabufExport(format!("planar ring vkGetMemoryFdKHR failed: {err}"))
    })?;
    // SAFETY: `vkGetMemoryFdKHR` returns a fresh owned fd on success.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    Ok(RecordingRingSlot {
        drop_device: env.device.clone(),
        image,
        memory,
        plane_views: [plane_views.0, plane_views.1],
        dmabuf: ExportedPlanarDmabuf {
            fd,
            width,
            height,
            fourcc: info.fourcc,
            modifier: if use_modifier {
                modifier
            } else {
                DRM_FORMAT_MOD_LINEAR
            },
            planes,
        },
        slot_index,
        format_info: info,
        contents_defined: AtomicBool::new(false),
    })
}

#[expect(
    unsafe_code,
    reason = "querying driver-chosen planar subresource layouts requires unsafe vkGetImageSubresourceLayout"
)]
fn query_planar_subresource_layouts(
    device: &ash::Device,
    image: vk::Image,
    info: PlanarCaptureFormatInfo,
    (width, height): (u32, u32),
    use_modifier: bool,
) -> Result<Vec<PlanarPlaneLayout>, GpuError> {
    if use_modifier {
        let mut planes = Vec::with_capacity(2);
        for aspect in [
            vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
        ] {
            let sub = vk::ImageSubresource {
                aspect_mask: aspect,
                mip_level: 0,
                array_layer: 0,
            };
            // SAFETY: `image` was created with `DRM_FORMAT_MODIFIER_EXT` on `device`.
            let layout = unsafe { device.get_image_subresource_layout(image, sub) };
            let stride = u32::try_from(layout.row_pitch).map_err(|_| {
                GpuError::DmabufExport("planar modifier row_pitch overflows u32".to_owned())
            })?;
            planes.push(PlanarPlaneLayout {
                offset: layout.offset,
                stride,
                size: layout.size,
            });
        }
        return Ok(planes);
    }
    let fallback = compute_aliased_linear_planar_layout(width, height, info.luma_bytes_per_sample)?;
    Ok(vec![fallback.plane0, fallback.plane1])
}
