// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use tracing::info;

use super::context_images::{
    DmabufImportParams, allocate_exported_linear_image, destroy_image_and_memories,
    dmabuf_plane_ids, import_dmabuf_image,
};
use super::context_init::init_transfer_handles;
use super::foreign_copy::ForeignCopySurfacePool;
use super::image_caches::{CachedImageKind, ImportedImageCaches};
use crate::client_import::{DmabufPlaneDesc, MAX_DMABUF_PLANES};
use crate::device::modifiers::{TransferFormatFeatures, query_transfer_format_features};
use crate::device::{DrmNodeId, with_vulkan_init_lock};
use crate::error::GpuError;
use crate::format_table::fourcc_to_client_format;

pub struct TransferDmabufDesc<'a> {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: &'a [DmabufPlaneDesc<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinearImageSpec {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub row_pitch: u64,
}

pub struct ExportedLinearImage {
    pub id: u64,
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub row_pitch: u64,
    pub offset: u64,
}

pub struct ImportedScanoutImage {
    pub(super) image: vk::Image,
    pub(super) memories: Vec<vk::DeviceMemory>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) plane_ids: [Option<(u64, u64)>; MAX_DMABUF_PLANES],
    pub(super) plane_count: usize,
    pub initialized: bool,
}

fn plane_ids_match(cached: &[Option<(u64, u64)>], incoming: &[Option<(u64, u64)>]) -> bool {
    !incoming.is_empty()
        && incoming.len() <= MAX_DMABUF_PLANES
        && cached.len() == incoming.len()
        && cached
            .iter()
            .zip(incoming.iter())
            .all(|(a, b)| matches!((a, b), (Some(lhs), Some(rhs)) if lhs == rhs))
}

impl ImportedScanoutImage {
    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.image
    }

    #[must_use]
    pub fn matches(&self, desc: &TransferDmabufDesc<'_>, plane_ids: &[Option<(u64, u64)>]) -> bool {
        let cached = self
            .plane_ids
            .get(..self.plane_count)
            .unwrap_or(&self.plane_ids);
        plane_ids_match(cached, plane_ids)
            && self.width == desc.width
            && self.height == desc.height
            && self.fourcc == desc.fourcc
            && self.modifier == desc.modifier
    }
}

pub struct VulkanTransferContext {
    target_node: DrmNodeId,
    _entry: ash::Entry,
    instance: Option<ash::Instance>,
    physical_device: vk::PhysicalDevice,
    device: Option<ash::Device>,
    queue_family_index: u32,
    queue: vk::Queue,
    supports_graphics: bool,
    supports_drm_modifier: bool,
    supports_queue_family_foreign: bool,
    supports_sync_fd_semaphore: bool,
    supports_sync_fd_fence: bool,
    supports_disjoint_multiplane: bool,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    ext_fence_fd: ash::khr::external_fence_fd::Device,
    command_pool: vk::CommandPool,
    command_buffer: vk::CommandBuffer,
    idle_export_fences: Vec<vk::Fence>,
    idle_semaphores: Vec<vk::Semaphore>,
    imported_images: ImportedImageCaches<ImportedScanoutImage>,
    owned_linear_images: HashMap<u64, (vk::Image, vk::DeviceMemory)>,
    foreign_copy_pool: HashMap<u64, ForeignCopySurfacePool>,
    next_owned_linear_id: u64,
    next_foreign_copy_gen: u64,
    device_lost: AtomicBool,
}

impl std::fmt::Debug for VulkanTransferContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanTransferContext")
            .field("target_node", &self.target_node)
            .field("queue_family_index", &self.queue_family_index)
            .field("supports_graphics", &self.supports_graphics)
            .field("supports_drm_modifier", &self.supports_drm_modifier)
            .field("device_lost", &self.is_device_lost())
            .field(
                "cached_scanout_count",
                &self.imported_images.len(CachedImageKind::Scanout),
            )
            .field(
                "cached_staging_count",
                &self.imported_images.len(CachedImageKind::Staging),
            )
            .field(
                "cached_foreign_client_count",
                &self.imported_images.len(CachedImageKind::ForeignClient),
            )
            .finish_non_exhaustive()
    }
}

impl VulkanTransferContext {
    pub fn new_for_drm_node(target_node: DrmNodeId) -> Result<Self, GpuError> {
        with_vulkan_init_lock(|| {
            let h = init_transfer_handles(target_node)?;
            let ext_mem_fd = ash::khr::external_memory_fd::Device::new(&h.instance, &h.device);
            let ext_sem_fd = ash::khr::external_semaphore_fd::Device::new(&h.instance, &h.device);
            let ext_fence_fd = ash::khr::external_fence_fd::Device::new(&h.instance, &h.device);
            info!(
                major = target_node.major,
                minor = target_node.minor,
                queue_family_index = h.queue_family_index,
                supports_graphics = h.supports_graphics,
                supports_drm_modifier = h.supports_drm_modifier,
                supports_queue_family_foreign = h.supports_queue_family_foreign,
                "initialized dedicated ash VulkanTransferContext"
            );
            Ok(Self {
                target_node,
                _entry: h.entry,
                instance: Some(h.instance),
                physical_device: h.physical_device,
                device: Some(h.device),
                queue_family_index: h.queue_family_index,
                queue: h.queue,
                supports_graphics: h.supports_graphics,
                supports_drm_modifier: h.supports_drm_modifier,
                supports_queue_family_foreign: h.supports_queue_family_foreign,
                supports_sync_fd_semaphore: h.supports_sync_fd_semaphore,
                supports_sync_fd_fence: h.supports_sync_fd_fence,
                supports_disjoint_multiplane: h.supports_disjoint_multiplane,
                memory_properties: h.memory_properties,
                ext_mem_fd,
                ext_sem_fd,
                ext_fence_fd,
                command_pool: h.command_pool,
                command_buffer: h.command_buffer,
                idle_export_fences: Vec::new(),
                idle_semaphores: Vec::new(),
                imported_images: ImportedImageCaches::new(),
                owned_linear_images: HashMap::new(),
                foreign_copy_pool: HashMap::new(),
                next_owned_linear_id: 1,
                next_foreign_copy_gen: 1,
                device_lost: AtomicBool::new(false),
            })
        })
    }

    #[must_use]
    pub const fn target_node(&self) -> DrmNodeId {
        self.target_node
    }

    #[must_use]
    pub const fn supports_graphics_blit(&self) -> bool {
        self.supports_graphics
    }

    #[must_use]
    pub const fn supports_drm_modifier(&self) -> bool {
        self.supports_drm_modifier
    }

    #[must_use]
    pub const fn supports_queue_family_foreign(&self) -> bool {
        self.supports_queue_family_foreign
    }

    #[must_use]
    pub const fn supports_sync_fd_semaphore(&self) -> bool {
        self.supports_sync_fd_semaphore
    }

    #[must_use]
    pub const fn supports_sync_fd_fence(&self) -> bool {
        self.supports_sync_fd_fence
    }

    #[must_use]
    pub const fn supports_disjoint_multiplane(&self) -> bool {
        self.supports_disjoint_multiplane
    }

    pub(super) fn mark_scanout_initialized(&mut self, slot_key: u64) {
        if let Some(dst) = self
            .imported_images
            .get_mut(CachedImageKind::Scanout, slot_key)
        {
            dst.initialized = true;
        }
    }

    #[must_use]
    pub const fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    #[must_use]
    pub const fn raw_queue(&self) -> vk::Queue {
        self.queue
    }

    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    pub fn mark_device_lost(&self) {
        self.device_lost.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_scanout_initialized(&self, slot_key: u64) -> bool {
        self.imported_images
            .get(CachedImageKind::Scanout, slot_key)
            .is_some_and(|img| img.initialized)
    }

    pub fn query_transfer_features(&self, fourcc: u32, modifier: u64) -> TransferFormatFeatures {
        let (Some(instance), Some(info)) =
            (self.instance.as_ref(), fourcc_to_client_format(fourcc))
        else {
            return TransferFormatFeatures::default();
        };
        query_transfer_format_features(
            instance,
            self.physical_device,
            (info.vk_format, modifier),
            self.supports_drm_modifier,
        )
    }

    pub(super) fn device(&self) -> &ash::Device {
        self.device.as_ref().expect("live VulkanTransferContext")
    }

    pub(super) const fn ext_mem_fd(&self) -> &ash::khr::external_memory_fd::Device {
        &self.ext_mem_fd
    }

    pub(super) const fn ext_sem_fd(&self) -> &ash::khr::external_semaphore_fd::Device {
        &self.ext_sem_fd
    }

    pub(super) const fn ext_fence_fd(&self) -> &ash::khr::external_fence_fd::Device {
        &self.ext_fence_fd
    }

    pub(super) const fn command_buffer(&self) -> vk::CommandBuffer {
        self.command_buffer
    }

    pub(super) fn find_memory_type_index(
        &self,
        type_bits: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Option<u32> {
        self.memory_properties
            .memory_types_as_slice()
            .iter()
            .enumerate()
            .find_map(|(idx, mem_type)| {
                let bit = 1_u32.checked_shl(u32::try_from(idx).ok()?)?;
                ((type_bits & bit) != 0 && mem_type.property_flags.contains(flags))
                    .then(|| u32::try_from(idx).ok())
                    .flatten()
            })
    }

    pub fn clear_imported_caches(&mut self) -> Vec<u64> {
        self.wait_queue_idle_unless_lost();
        self.drain_image_map(CachedImageKind::Scanout);
        self.drain_image_map(CachedImageKind::Staging);
        self.drain_image_map(CachedImageKind::ForeignClient);
        self.drain_foreign_copy_pool()
    }

    pub(super) fn next_foreign_copy_gen(&mut self) -> u64 {
        let id = self.next_foreign_copy_gen;
        self.next_foreign_copy_gen = self.next_foreign_copy_gen.saturating_add(1).max(1);
        id
    }

    pub(super) fn foreign_copy_surface(&self, pool_key: u64) -> Option<&ForeignCopySurfacePool> {
        self.foreign_copy_pool.get(&pool_key)
    }

    pub(super) fn foreign_copy_surface_mut(
        &mut self,
        pool_key: u64,
    ) -> &mut ForeignCopySurfacePool {
        self.foreign_copy_pool.entry(pool_key).or_default()
    }

    pub(super) fn remove_foreign_copy_surface(
        &mut self,
        pool_key: u64,
    ) -> Option<ForeignCopySurfacePool> {
        self.foreign_copy_pool.remove(&pool_key)
    }

    pub(super) fn foreign_copy_count(&self) -> usize {
        self.foreign_copy_pool.len()
    }

    pub(super) fn drain_foreign_copy_pool(&mut self) -> Vec<u64> {
        let mut evicted_ids = Vec::new();
        let Some(device) = self.device.as_ref() else {
            for pool in self.foreign_copy_pool.values() {
                evicted_ids.extend(pool.slot_ids());
            }
            self.foreign_copy_pool.clear();
            return evicted_ids;
        };
        for (_, mut pool) in self.foreign_copy_pool.drain() {
            for entry in pool.drain_entries() {
                evicted_ids.push(entry.id);
                destroy_image_and_memories(device, entry.image, [entry.memory]);
            }
        }
        evicted_ids
    }

    pub fn evict_staging_images(&mut self) {
        self.wait_queue_idle_unless_lost();
        self.drain_image_map(CachedImageKind::Staging);
    }

    pub fn clear_imported_scanout_images(&mut self) {
        self.wait_queue_idle_unless_lost();
        self.drain_image_map(CachedImageKind::Scanout);
    }

    pub fn clear_imported_foreign_client_images(&mut self) {
        self.wait_queue_idle_unless_lost();
        self.drain_image_map(CachedImageKind::ForeignClient);
    }

    pub fn evict_foreign_client_images(&mut self, client_keys: &[u64]) -> usize {
        if client_keys.is_empty() {
            return 0;
        }
        let removed = self
            .imported_images
            .remove_keys(CachedImageKind::ForeignClient, client_keys);
        if removed.is_empty() {
            return 0;
        }
        self.wait_queue_idle_unless_lost();
        if let Some(device) = self.device.as_ref() {
            for entry in removed {
                destroy_image_and_memories(device, entry.image, entry.memories);
            }
            return client_keys.len();
        }
        0
    }

    #[expect(
        unsafe_code,
        reason = "draining a Vulkan queue requires unsafe ash::Device::queue_wait_idle"
    )]
    pub(super) fn wait_queue_idle_unless_lost(&self) {
        if self.is_device_lost() {
            return;
        }
        let Some(device) = self.device.as_ref() else {
            return;
        };
        // SAFETY: `device` and `queue` are valid live handles and device is not lost.
        if unsafe { device.queue_wait_idle(self.queue) } == Err(vk::Result::ERROR_DEVICE_LOST) {
            self.mark_device_lost();
        }
    }

    fn drain_image_map(&mut self, kind: CachedImageKind) {
        let Some(device) = self.device.as_ref() else {
            return;
        };
        for entry in self.imported_images.drain(kind) {
            destroy_image_and_memories(device, entry.image, entry.memories);
        }
    }

    pub fn import_or_get_scanout_image(
        &mut self,
        slot_key: u64,
        desc: &TransferDmabufDesc<'_>,
    ) -> Result<&mut ImportedScanoutImage, GpuError> {
        let params = DmabufImportParams {
            desc,
            usage: vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            label: "scanout",
        };
        self.import_or_get_cached_image(CachedImageKind::Scanout, slot_key, params)
    }

    pub fn import_or_get_staging_image(
        &mut self,
        staging_key: u64,
        desc: &TransferDmabufDesc<'_>,
    ) -> Result<vk::Image, GpuError> {
        let params = DmabufImportParams {
            desc,
            usage: vk::ImageUsageFlags::TRANSFER_SRC,
            label: "staging",
        };
        self.import_or_get_cached_image(CachedImageKind::Staging, staging_key, params)
            .map(|e| e.raw_image())
    }

    pub fn import_or_get_foreign_client_image(
        &mut self,
        client_key: u64,
        desc: &TransferDmabufDesc<'_>,
    ) -> Result<vk::Image, GpuError> {
        let params = DmabufImportParams {
            desc,
            usage: vk::ImageUsageFlags::TRANSFER_SRC,
            label: "foreign-client",
        };
        self.import_or_get_cached_image(CachedImageKind::ForeignClient, client_key, params)
            .map(|e| e.raw_image())
    }

    fn import_or_get_cached_image(
        &mut self,
        kind: CachedImageKind,
        key: u64,
        params: DmabufImportParams<'_>,
    ) -> Result<&mut ImportedScanoutImage, GpuError> {
        let plane_count = params.desc.planes.len();
        let plane_ids = dmabuf_plane_ids(params.desc.planes);
        let matches = plane_count <= MAX_DMABUF_PLANES
            && self
                .imported_images
                .get(kind, key)
                .is_some_and(|e| e.matches(params.desc, &plane_ids[..plane_count]));
        if !matches {
            if let Some(old) = self.imported_images.remove(kind, key) {
                self.wait_queue_idle_unless_lost();
                destroy_image_and_memories(self.device(), old.image, old.memories);
            }
            let imported = import_dmabuf_image(self, params, plane_ids)?;
            self.imported_images.insert(kind, key, imported);
        }
        Ok(self
            .imported_images
            .get_mut(kind, key)
            .expect("cached image inserted"))
    }

    pub fn allocate_host_visible_linear_image(
        &mut self,
        spec: LinearImageSpec,
    ) -> Result<ExportedLinearImage, GpuError> {
        if self.is_device_lost() {
            return Err(GpuError::DeviceLost);
        }
        let id = self.next_owned_linear_id;
        self.next_owned_linear_id = self.next_owned_linear_id.saturating_add(1);
        let (exported, image, memory) = allocate_exported_linear_image(self, spec, id)?;
        self.owned_linear_images.insert(id, (image, memory));
        Ok(exported)
    }

    pub fn free_host_visible_linear_image(&mut self, id: u64) -> bool {
        let Some((image, memory)) = self.owned_linear_images.remove(&id) else {
            return false;
        };
        self.wait_queue_idle_unless_lost();
        if let Some(device) = self.device.as_ref() {
            destroy_image_and_memories(device, image, [memory]);
        }
        true
    }

    #[must_use]
    pub fn owned_linear_image_count(&self) -> usize {
        self.owned_linear_images.len()
    }

    pub(super) fn acquire_idle_semaphore(&mut self) -> Result<vk::Semaphore, GpuError> {
        if let Some(sem) = self.idle_semaphores.pop() {
            return Ok(sem);
        }
        self.create_sync_fd_semaphore()
    }

    pub(super) fn return_idle_semaphore(&mut self, sem: vk::Semaphore) {
        self.idle_semaphores.push(sem);
    }

    #[expect(
        unsafe_code,
        reason = "destroying a Vulkan semaphore requires unsafe ash::Device::destroy_semaphore"
    )]
    pub(super) fn destroy_semaphore(&self, sem: vk::Semaphore) {
        // SAFETY: `sem` belongs to `self.device()` and is not referenced by a pending submission.
        unsafe { self.device().destroy_semaphore(sem, None) };
    }

    #[expect(
        unsafe_code,
        reason = "creating a SYNC_FD external VkSemaphore requires unsafe ash::Device::create_semaphore"
    )]
    fn create_sync_fd_semaphore(&self) -> Result<vk::Semaphore, GpuError> {
        let mut export_info = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let create_info = vk::SemaphoreCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled and `export_info` lives on the stack.
        unsafe { self.device().create_semaphore(&create_info, None) }
            .map_err(|err| self.map_vk_err("vkCreateSemaphore (transfer SYNC_FD)", err))
    }

    pub(super) fn acquire_exportable_fence(&mut self) -> Result<vk::Fence, GpuError> {
        if let Some(fence) = self.idle_export_fences.pop() {
            return Ok(fence);
        }
        self.create_exportable_fence()
    }

    pub(super) fn return_exportable_fence(&mut self, fence: vk::Fence) {
        self.idle_export_fences.push(fence);
    }

    #[expect(
        unsafe_code,
        reason = "creating an exportable VkFence requires unsafe ash::Device::create_fence"
    )]
    fn create_exportable_fence(&self) -> Result<vk::Fence, GpuError> {
        let mut export_info = vk::ExportFenceCreateInfo::default()
            .handle_types(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
        let create_info = vk::FenceCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `create_info` and `export_info` live on the stack across the call.
        unsafe { self.device().create_fence(&create_info, None) }
            .map_err(|err| self.map_vk_err("vkCreateFence (transfer)", err))
    }

    pub(super) fn map_vk_err(&self, op: &str, err: vk::Result) -> GpuError {
        if err == vk::Result::ERROR_DEVICE_LOST {
            self.mark_device_lost();
            GpuError::DeviceLost
        } else {
            GpuError::ScanoutTarget(format!("{op} failed: {err}"))
        }
    }

    #[expect(
        unsafe_code,
        reason = "destroying VulkanTransferContext handles requires unsafe ash calls"
    )]
    fn destroy_inner(&mut self) {
        self.wait_queue_idle_unless_lost();
        self.drain_image_map(CachedImageKind::Scanout);
        self.drain_image_map(CachedImageKind::Staging);
        self.drain_image_map(CachedImageKind::ForeignClient);
        let _ = self.drain_foreign_copy_pool();
        if let Some(device) = self.device.take() {
            for (_, (image, memory)) in self.owned_linear_images.drain() {
                destroy_image_and_memories(&device, image, [memory]);
            }
            for sem in self.idle_semaphores.drain(..) {
                // SAFETY: Device is idle (or lost); no submission references `sem`.
                unsafe { device.destroy_semaphore(sem, None) };
            }
            for fence in self.idle_export_fences.drain(..) {
                // SAFETY: Device is idle (or lost); no submission references `fence`.
                unsafe { device.destroy_fence(fence, None) };
            }
            // SAFETY: Device is idle (or lost); command pool destroys its allocated command buffer.
            unsafe { device.destroy_command_pool(self.command_pool, None) };
            // SAFETY: All child handles created on `device` are destroyed above.
            unsafe { device.destroy_device(None) };
        }
        if let Some(instance) = self.instance.take() {
            // SAFETY: `device` is already destroyed above.
            unsafe { instance.destroy_instance(None) };
        }
    }
}

impl Drop for VulkanTransferContext {
    fn drop(&mut self) {
        if self.device.is_none() && self.instance.is_none() {
            return;
        }
        with_vulkan_init_lock(|| {
            self.destroy_inner();
        });
    }
}
