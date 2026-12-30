// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::hash::Hash;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
use std::sync::Arc;

use ash::vk;

use super::pipelines::find_memory_type_index;
use crate::client_import::MAX_DMABUF_PLANES;
use crate::dmabuf_bridge::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;
use crate::format_table::{
    P010StorageKind, PlanarCaptureFormatInfo, fourcc_to_client_format,
    fourcc_to_planar_capture_format, is_planar_capture_fourcc,
};
use crate::scanout_target::ScanoutDmabufDesc;

pub const DEFAULT_CAPTURE_CONTEXT_CACHE_CAPACITY: usize = 64;

pub struct ImportedCaptureImage {
    drop_device: ash::Device,
    image: vk::Image,
    memories: Vec<vk::DeviceMemory>,
    plane_views: [vk::ImageView; 2],
    view_count: usize,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    is_planar: bool,
    storage_writable: bool,
    p010_storage_kind: Option<P010StorageKind>,
}

impl std::fmt::Debug for ImportedCaptureImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportedCaptureImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fourcc", &self.fourcc)
            .field("modifier", &format_args!("{:#x}", self.modifier))
            .field("is_planar", &self.is_planar)
            .field("storage_writable", &self.storage_writable)
            .field("p010_storage_kind", &self.p010_storage_kind)
            .finish_non_exhaustive()
    }
}

impl ImportedCaptureImage {
    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.image
    }

    #[must_use]
    pub const fn primary_view(&self) -> vk::ImageView {
        self.plane_views[0]
    }

    #[must_use]
    pub const fn secondary_view(&self) -> Option<vk::ImageView> {
        if self.view_count >= 2 {
            Some(self.plane_views[1])
        } else {
            None
        }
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
    pub const fn fourcc(&self) -> u32 {
        self.fourcc
    }

    #[must_use]
    pub const fn modifier(&self) -> u64 {
        self.modifier
    }

    #[must_use]
    pub const fn is_planar(&self) -> bool {
        self.is_planar
    }

    #[must_use]
    pub const fn storage_writable(&self) -> bool {
        self.storage_writable
    }

    #[must_use]
    pub const fn p010_storage_kind(&self) -> Option<P010StorageKind> {
        self.p010_storage_kind
    }

    #[must_use]
    pub const fn matches_desc(&self, desc: &ScanoutDmabufDesc<'_>) -> bool {
        self.width == desc.width
            && self.height == desc.height
            && self.fourcc == desc.fourcc
            && self.modifier == desc.modifier
    }

    #[cfg(test)]
    pub(super) fn null_for_test(
        drop_device: ash::Device,
        width: u32,
        height: u32,
        fourcc: u32,
        modifier: u64,
    ) -> Self {
        Self {
            drop_device,
            image: vk::Image::null(),
            memories: Vec::new(),
            plane_views: [vk::ImageView::null(), vk::ImageView::null()],
            view_count: 0,
            width,
            height,
            fourcc,
            modifier,
            is_planar: false,
            storage_writable: true,
            p010_storage_kind: None,
        }
    }
}

impl Drop for ImportedCaptureImage {
    #[expect(
        unsafe_code,
        reason = "destroying imported capture VkImageView, VkImage, and VkDeviceMemory requires unsafe ash calls"
    )]
    fn drop(&mut self) {
        // Destroy views -> image -> memory in Vulkan spec order.
        for &view in &self.plane_views[..self.view_count] {
            if view != vk::ImageView::null() {
                // SAFETY: `view` belongs to `self.drop_device` and is retired before drop.
                unsafe { self.drop_device.destroy_image_view(view, None) };
            }
        }
        if self.image != vk::Image::null() {
            // SAFETY: Plane views were just destroyed; `self.image` belongs to `self.drop_device`.
            unsafe { self.drop_device.destroy_image(self.image, None) };
        }
        for memory in self.memories.drain(..) {
            // SAFETY: `self.image` was just destroyed; `memory` was bound exclusively to it.
            unsafe { self.drop_device.free_memory(memory, None) };
        }
    }
}

#[derive(Debug)]
struct CacheEntry<V> {
    value: Arc<V>,
    last_used: u64,
}

#[derive(Debug)]
pub(super) struct BoundedLruImageCache<K> {
    entries: HashMap<K, CacheEntry<ImportedCaptureImage>>,
    capacity: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl<K: Eq + Hash + Copy> BoundedLruImageCache<K> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity: capacity.max(1),
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub(super) fn get_or_import(
        &mut self,
        key: K,
        desc: &ScanoutDmabufDesc<'_>,
        import: impl FnOnce() -> Result<ImportedCaptureImage, GpuError>,
    ) -> Result<Arc<ImportedCaptureImage>, GpuError> {
        if let Some(entry) = self.entries.get_mut(&key)
            && entry.value.matches_desc(desc)
        {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            self.hits += 1;
            return Ok(Arc::clone(&entry.value));
        }
        self.misses += 1;
        let value = Arc::new(import()?);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(&k, _)| k);
            if let Some(k) = victim {
                let _ = self.entries.remove(&k);
                self.evictions += 1;
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            CacheEntry {
                value: Arc::clone(&value),
                last_used: self.clock,
            },
        );
        Ok(value)
    }

    pub(super) fn evict_keys(&mut self, keys: &[K]) -> usize {
        let mut removed = 0;
        for key in keys {
            if self.entries.remove(key).is_some() {
                removed += 1;
            }
        }
        removed
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) const fn hits_misses_evictions(&self) -> (u64, u64, u64) {
        (self.hits, self.misses, self.evictions)
    }
}

pub(super) struct DmabufImportEnv<'a> {
    pub(super) device: &'a ash::Device,
    pub(super) ext_mem_fd: &'a ash::khr::external_memory_fd::Device,
    pub(super) memory_properties: &'a vk::PhysicalDeviceMemoryProperties,
    pub(super) supports_drm_modifier: bool,
    pub(super) p010_kind: P010StorageKind,
}

pub(super) fn import_source_dmabuf(
    env: &DmabufImportEnv<'_>,
    desc: &ScanoutDmabufDesc<'_>,
) -> Result<ImportedCaptureImage, GpuError> {
    let info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::DmabufImport(format!(
            "unsupported source capture DMA-BUF FourCC {:#010x}",
            desc.fourcc
        ))
    })?;
    import_packed_image(
        env,
        desc,
        info.vk_format,
        vk::ImageUsageFlags::SAMPLED,
        false,
    )
}

pub(super) fn import_destination_dmabuf(
    env: &DmabufImportEnv<'_>,
    desc: &ScanoutDmabufDesc<'_>,
) -> Result<ImportedCaptureImage, GpuError> {
    if is_planar_capture_fourcc(desc.fourcc) {
        let planar =
            fourcc_to_planar_capture_format(desc.fourcc, env.p010_kind).ok_or_else(|| {
                GpuError::DmabufImport(format!(
                    "unsupported planar destination DMA-BUF FourCC {:#010x}",
                    desc.fourcc
                ))
            })?;
        return import_planar_storage_image(env, desc, planar);
    }
    let info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::DmabufImport(format!(
            "unsupported destination capture DMA-BUF FourCC {:#010x}",
            desc.fourcc
        ))
    })?;
    import_packed_image(
        env,
        desc,
        info.vk_format,
        vk::ImageUsageFlags::STORAGE,
        true,
    )
}

#[expect(
    unsafe_code,
    reason = "importing a packed DMA-BUF VkImage and creating its VkImageView require unsafe ash calls"
)]
fn import_packed_image(
    env: &DmabufImportEnv<'_>,
    desc: &ScanoutDmabufDesc<'_>,
    vk_format: vk::Format,
    usage: vk::ImageUsageFlags,
    storage_writable: bool,
) -> Result<ImportedCaptureImage, GpuError> {
    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::DmabufImport(format!(
            "invalid DMA-BUF plane count {} for capture import",
            desc.planes.len()
        )));
    }
    let use_modifier = env.supports_drm_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    let mut plane_layouts = [vk::SubresourceLayout::default(); MAX_DMABUF_PLANES];
    for (slot, plane) in plane_layouts.iter_mut().zip(desc.planes.iter()) {
        slot.offset = u64::from(plane.offset);
        slot.row_pitch = u64::from(plane.stride);
    }
    let active_layouts = &plane_layouts[..desc.planes.len()];
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(desc.modifier)
        .plane_layouts(active_layouts);
    let mut create_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem);
    if use_modifier {
        create_info = create_info
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .push_next(&mut mod_info);
    } else {
        create_info = create_info.tiling(if desc.modifier == DRM_FORMAT_MOD_LINEAR {
            vk::ImageTiling::LINEAR
        } else {
            vk::ImageTiling::OPTIMAL
        });
    }
    // SAFETY: `env.device` is live and all `pNext` structs stay on the stack across the call.
    let image = unsafe { env.device.create_image(&create_info, None) }
        .map_err(|err| map_vk_err(err, "capture vkCreateImage (packed)"))?;
    let memory = match bind_single_fd_memory(env, image, desc.planes[0].fd) {
        Ok(mem) => mem,
        Err(err) => {
            // SAFETY: No views exist and `image` is unbound.
            unsafe { env.device.destroy_image(image, None) };
            return Err(err);
        }
    };
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk_format)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    // SAFETY: `image` is bound to `memory`.
    let view = unsafe { env.device.create_image_view(&view_info, None) }.map_err(|err| {
        // SAFETY: `image` has no views and belongs to `env.device`.
        unsafe { env.device.destroy_image(image, None) };
        // SAFETY: `image` was just destroyed so `memory` is no longer bound.
        unsafe { env.device.free_memory(memory, None) };
        map_vk_err(err, "capture vkCreateImageView (packed)")
    })?;
    Ok(ImportedCaptureImage {
        drop_device: env.device.clone(),
        image,
        memories: vec![memory],
        plane_views: [view, vk::ImageView::null()],
        view_count: 1,
        width: desc.width,
        height: desc.height,
        fourcc: desc.fourcc,
        modifier: desc.modifier,
        is_planar: false,
        storage_writable,
        p010_storage_kind: None,
    })
}

#[expect(
    unsafe_code,
    reason = "importing a multi-planar NV12/P010 DMA-BUF VkImage with per-plane STORAGE views requires unsafe ash calls"
)]
fn import_planar_storage_image(
    env: &DmabufImportEnv<'_>,
    desc: &ScanoutDmabufDesc<'_>,
    info: PlanarCaptureFormatInfo,
) -> Result<ImportedCaptureImage, GpuError> {
    if desc.planes.is_empty() || desc.planes.len() > 2 {
        return Err(GpuError::DmabufImport(format!(
            "invalid planar DMA-BUF plane count {} (expected 1 or 2)",
            desc.planes.len()
        )));
    }
    let use_modifier = env.supports_drm_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    let format_list = info.format_list();
    let mut list_info = vk::ImageFormatListCreateInfo::default().view_formats(&format_list);
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut plane_layouts = [vk::SubresourceLayout::default(); 2];
    for (slot, plane) in plane_layouts.iter_mut().zip(desc.planes.iter()) {
        slot.offset = u64::from(plane.offset);
        slot.row_pitch = u64::from(plane.stride);
    }
    let active_layouts = &plane_layouts[..desc.planes.len()];
    let mut mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(desc.modifier)
        .plane_layouts(active_layouts);
    let mut create_info = vk::ImageCreateInfo::default()
        .flags(vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE)
        .image_type(vk::ImageType::TYPE_2D)
        .format(info.vk_format)
        .extent(vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(vk::ImageUsageFlags::STORAGE)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem)
        .push_next(&mut list_info);
    if use_modifier {
        create_info = create_info
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .push_next(&mut mod_info);
    } else {
        create_info = create_info.tiling(vk::ImageTiling::LINEAR);
    }
    // SAFETY: `env.device` is live and all `pNext` structs stay on the stack across the call.
    let image = unsafe { env.device.create_image(&create_info, None) }
        .map_err(|err| map_vk_err(err, "capture vkCreateImage (planar)"))?;
    let memory = match bind_single_fd_memory(env, image, desc.planes[0].fd) {
        Ok(mem) => mem,
        Err(err) => {
            // SAFETY: No views exist and `image` is unbound.
            unsafe { env.device.destroy_image(image, None) };
            return Err(err);
        }
    };
    let (view0, view1) = match create_planar_storage_views(env.device, image, info) {
        Ok(views) => views,
        Err(err) => {
            // SAFETY: No views exist and `image` belongs to `env.device`.
            unsafe { env.device.destroy_image(image, None) };
            // SAFETY: `image` was just destroyed so `memory` is no longer bound.
            unsafe { env.device.free_memory(memory, None) };
            return Err(err);
        }
    };
    Ok(ImportedCaptureImage {
        drop_device: env.device.clone(),
        image,
        memories: vec![memory],
        plane_views: [view0, view1],
        view_count: 2,
        width: desc.width,
        height: desc.height,
        fourcc: desc.fourcc,
        modifier: desc.modifier,
        is_planar: true,
        storage_writable: true,
        p010_storage_kind: info.p010_storage_kind,
    })
}

#[expect(
    unsafe_code,
    reason = "creating per-plane STORAGE VkImageViews with VkImageViewUsageCreateInfo requires unsafe ash calls"
)]
pub(super) fn create_planar_storage_views(
    device: &ash::Device,
    image: vk::Image,
    info: PlanarCaptureFormatInfo,
) -> Result<(vk::ImageView, vk::ImageView), GpuError> {
    let view0 = create_single_plane_view(
        device,
        image,
        info.plane0_view_format,
        vk::ImageAspectFlags::PLANE_0,
    )?;
    let view1 = match create_single_plane_view(
        device,
        image,
        info.plane1_view_format,
        vk::ImageAspectFlags::PLANE_1,
    ) {
        Ok(v) => v,
        Err(err) => {
            // SAFETY: `view0` was just created on `device`.
            unsafe { device.destroy_image_view(view0, None) };
            return Err(err);
        }
    };
    Ok((view0, view1))
}

#[expect(
    unsafe_code,
    reason = "creating a single-plane STORAGE VkImageView requires unsafe ash call"
)]
fn create_single_plane_view(
    device: &ash::Device,
    image: vk::Image,
    format: vk::Format,
    aspect: vk::ImageAspectFlags,
) -> Result<vk::ImageView, GpuError> {
    let mut usage_info =
        vk::ImageViewUsageCreateInfo::default().usage(vk::ImageUsageFlags::STORAGE);
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: aspect,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
        .push_next(&mut usage_info);
    // SAFETY: `image` is a live multi-planar image created with `MUTABLE_FORMAT | EXTENDED_USAGE`.
    unsafe { device.create_image_view(&view_info, None) }
        .map_err(|err| map_vk_err(err, "capture vkCreateImageView (planar plane)"))
}

#[expect(
    unsafe_code,
    reason = "importing DMA-BUF fd into VkDeviceMemory and binding to VkImage require unsafe ash calls"
)]
fn bind_single_fd_memory(
    env: &DmabufImportEnv<'_>,
    image: vk::Image,
    fd: BorrowedFd<'_>,
) -> Result<vk::DeviceMemory, GpuError> {
    // SAFETY: `image` is a valid image on `env.device`.
    let mem_reqs = unsafe { env.device.get_image_memory_requirements(image) };
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: `VK_KHR_external_memory_fd` is enabled and `fd` is borrowed across the call.
    unsafe {
        env.ext_mem_fd.get_memory_fd_properties(
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
            fd.as_raw_fd(),
            &mut fd_props,
        )
    }
    .map_err(|err| map_vk_err(err, "vkGetMemoryFdPropertiesKHR (capture)"))?;
    let compatible = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
    let mem_type = find_memory_type_index(
        env.memory_properties,
        compatible,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| {
        find_memory_type_index(
            env.memory_properties,
            compatible,
            vk::MemoryPropertyFlags::empty(),
        )
    })
    .ok_or_else(|| {
        GpuError::DmabufImport("no compatible memory type for capture DMA-BUF".to_owned())
    })?;
    let dup_fd = rustix::io::fcntl_dupfd_cloexec(fd, 0)
        .map_err(|err| GpuError::DmabufImport(format!("dup capture DMA-BUF fd failed: {err}")))?;
    let raw_fd = dup_fd.as_raw_fd();
    let mut import_fd = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(raw_fd);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut import_fd)
        .push_next(&mut dedicated);
    // SAFETY: `alloc_info` references live stack `pNext` structs and valid `raw_fd`.
    let memory = unsafe { env.device.allocate_memory(&alloc_info, None) }
        .map_err(|err| map_vk_err(err, "vkAllocateMemory (capture)"))?;
    // Vulkan now owns `raw_fd`.
    let _transferred = dup_fd.into_raw_fd();
    // SAFETY: `image` and `memory` match `mem_reqs` with offset 0.
    unsafe { env.device.bind_image_memory(image, memory, 0) }.map_err(|err| {
        // SAFETY: Free memory if bind failed.
        unsafe { env.device.free_memory(memory, None) };
        map_vk_err(err, "vkBindImageMemory (capture)")
    })?;
    Ok(memory)
}

fn map_vk_err(err: vk::Result, op: &str) -> GpuError {
    if err == vk::Result::ERROR_DEVICE_LOST {
        GpuError::DeviceLost
    } else {
        GpuError::DmabufImport(format!("{op} failed: {err}"))
    }
}
