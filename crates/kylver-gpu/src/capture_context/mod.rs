// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use tracing::info;

use crate::client_import::ClientBufferId;
use crate::device::{CompositorQueuePriority, DrmNodeId, VulkanHostContext, with_vulkan_init_lock};
use crate::error::GpuError;
use crate::format_table::P010StorageKind;
use crate::scanout_target::ScanoutDmabufDesc;

mod dmabuf;
mod init;
mod pipelines;
mod recording_ring;
mod submit;

use dmabuf::{
    BoundedLruImageCache, DmabufImportEnv, import_destination_dmabuf, import_source_dmabuf,
};
pub use dmabuf::{DEFAULT_CAPTURE_CONTEXT_CACHE_CAPACITY, ImportedCaptureImage};
use init::{derive_host_match_hint, init_capture_handles};
use pipelines::FusedPipelineSet;
pub use pipelines::{
    CAPTURE_FUSED_WGSL, FUSED_COLOR_HDR_TO_PQ10, FUSED_COLOR_HDR_TO_SDR, FUSED_COLOR_PASSTHROUGH,
    FUSED_FILTER_AREA_DOWNSCALE, FUSED_FILTER_BILINEAR, FUSED_FILTER_NEAREST_1TO1,
    FUSED_FLAG_CURSOR_PREMULTIPLIED, FUSED_FLAG_CURSOR_SDR_TO_LINEAR, FUSED_FLAG_ENCODE_SRGB,
    FUSED_FLAG_FORCE_OPAQUE, FUSED_FLAG_FULL_RANGE_YUV, FUSED_FLAG_HAS_CURSOR,
    FUSED_FLAG_PRESERVE_CONTENTS, FUSED_FLAG_SRC_PQ10, FUSED_FLAG_SRC_SWAP_RB, FUSED_FLAG_SWAP_RB,
    FusedCaptureUniforms, FusedShaderVariant, HDR_COMMON_WGSL, build_fused_capture_wgsl,
    compile_fused_capture_spv,
};
use recording_ring::PlanarRingAllocEnv;
pub use recording_ring::{
    DEFAULT_RECORDING_RING_SLOTS, ExportedPlanarDmabuf, RecordingRingPool, RecordingRingSlot,
};
pub use submit::{CaptureContextSubmission, FusedBlitParams, FusedBlitReport};
use submit::{
    FusedImageHandles, InFlightFusedJob, SubmitEnv, reclaim_completed_jobs, record_and_submit_fused,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureContextCapabilities {
    pub adapter_name: String,
    pub is_software_rasterizer: bool,
    pub drm_node: Option<DrmNodeId>,
    pub dedicated_compute_queue: bool,
    pub effective_queue_priority: CompositorQueuePriority,
    pub supports_dmabuf: bool,
    pub supports_drm_modifier: bool,
    pub supports_queue_family_foreign: bool,
    pub supports_sync_fd_semaphore: bool,
    pub supports_sync_fd_fence: bool,
    pub supports_storage_extended_formats: bool,
    pub supports_storage_write_without_format: bool,
    pub p010_storage_kind: P010StorageKind,
}

pub struct VulkanCaptureContext {
    _entry: ash::Entry,
    instance: Option<ash::Instance>,
    device: Option<ash::Device>,
    queue_family_index: u32,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    pipelines: Option<FusedPipelineSet>,
    source_cache: BoundedLruImageCache<u64>,
    dest_cache: BoundedLruImageCache<ClientBufferId>,
    in_flight: Vec<InFlightFusedJob>,
    capabilities: CaptureContextCapabilities,
    device_lost: AtomicBool,
}

impl std::fmt::Debug for VulkanCaptureContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanCaptureContext")
            .field("capabilities", &self.capabilities)
            .field("source_cache_len", &self.source_cache.len())
            .field("dest_cache_len", &self.dest_cache.len())
            .field("in_flight_len", &self.in_flight.len())
            .field("device_lost", &self.is_device_lost())
            .finish_non_exhaustive()
    }
}

impl VulkanCaptureContext {
    pub fn from_host_lazy(host: &VulkanHostContext) -> Result<Self, GpuError> {
        let hint = derive_host_match_hint(host);
        let p010_storage_kind = host
            .capture_format_modifiers()
            .iter()
            .find_map(|m| m.p010_storage_kind)
            .unwrap_or(P010StorageKind::Uint16);
        with_vulkan_init_lock(|| {
            let h = init_capture_handles(hint)?;
            let ext_mem_fd = ash::khr::external_memory_fd::Device::new(&h.instance, &h.device);
            let ext_sem_fd = ash::khr::external_semaphore_fd::Device::new(&h.instance, &h.device);
            let pipelines = FusedPipelineSet::new(&h.device, &h.memory_properties)?;
            let capabilities = CaptureContextCapabilities {
                adapter_name: h.adapter_name,
                is_software_rasterizer: h.is_software_rasterizer,
                drm_node: h.drm_node,
                dedicated_compute_queue: h.dedicated_compute_queue,
                effective_queue_priority: h.effective_queue_priority,
                supports_dmabuf: h.supports_dmabuf,
                supports_drm_modifier: h.supports_drm_modifier,
                supports_queue_family_foreign: h.supports_queue_family_foreign,
                supports_sync_fd_semaphore: h.supports_sync_fd_semaphore,
                supports_sync_fd_fence: h.supports_sync_fd_fence,
                supports_storage_extended_formats: h.supports_storage_extended_formats,
                supports_storage_write_without_format: h.supports_storage_write_without_format,
                p010_storage_kind,
            };
            info!(
                adapter = %capabilities.adapter_name,
                dedicated_compute = capabilities.dedicated_compute_queue,
                priority = ?capabilities.effective_queue_priority,
                dmabuf = capabilities.supports_dmabuf,
                "initialized VulkanCaptureContext"
            );
            Ok(Self {
                _entry: h.entry,
                instance: Some(h.instance),
                device: Some(h.device),
                queue_family_index: h.queue_family_index,
                queue: h.queue,
                command_pool: h.command_pool,
                memory_properties: h.memory_properties,
                ext_mem_fd,
                ext_sem_fd,
                pipelines: Some(pipelines),
                source_cache: BoundedLruImageCache::new(DEFAULT_CAPTURE_CONTEXT_CACHE_CAPACITY),
                dest_cache: BoundedLruImageCache::new(DEFAULT_CAPTURE_CONTEXT_CACHE_CAPACITY),
                in_flight: Vec::new(),
                capabilities,
                device_lost: AtomicBool::new(false),
            })
        })
    }

    #[must_use]
    pub const fn capabilities(&self) -> &CaptureContextCapabilities {
        &self.capabilities
    }

    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    pub fn mark_lost(&self) {
        self.device_lost.store(true, Ordering::Release);
    }

    pub fn evict_client_buffers(&mut self, ids: &[ClientBufferId]) -> usize {
        self.dest_cache.evict_keys(ids)
    }

    pub fn evict_sources(&mut self, cache_keys: &[u64]) -> usize {
        self.source_cache.evict_keys(cache_keys)
    }

    #[must_use]
    pub fn cache_counts(&self) -> (usize, usize) {
        (self.source_cache.len(), self.dest_cache.len())
    }

    pub fn reclaim_completed(&mut self) -> usize {
        let Some(device) = self.device.as_ref() else {
            return 0;
        };
        reclaim_completed_jobs(device, self.command_pool, &mut self.in_flight)
    }

    pub fn reset_for_gpu_lost(&mut self) {
        self.mark_lost();
        self.source_cache.clear();
        self.dest_cache.clear();
        if let Some(device) = self.device.as_ref() {
            for job in self.in_flight.drain(..) {
                job.destroy(device, self.command_pool);
            }
        }
    }

    pub fn allocate_recording_ring(
        &self,
        size: (u32, u32),
        fourcc: u32,
        modifier: u64,
        slot_count: usize,
    ) -> Result<RecordingRingPool, GpuError> {
        if self.is_device_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = self.device.as_ref().ok_or(GpuError::DeviceLost)?;
        let env = PlanarRingAllocEnv {
            device,
            ext_mem_fd: &self.ext_mem_fd,
            memory_properties: &self.memory_properties,
            supports_drm_modifier: self.capabilities.supports_drm_modifier,
            p010_kind: self.capabilities.p010_storage_kind,
        };
        RecordingRingPool::allocate(&env, size, fourcc, modifier, slot_count)
    }

    pub fn submit_fused_dmabuf_blit(
        &mut self,
        src_cache_key: u64,
        src_desc: &ScanoutDmabufDesc<'_>,
        dst_buffer_id: ClientBufferId,
        dst_desc: &ScanoutDmabufDesc<'_>,
        params: FusedBlitParams,
        wait_sync_fds: Vec<OwnedFd>,
    ) -> Result<CaptureContextSubmission, GpuError> {
        if self.is_device_lost() {
            return Err(GpuError::DeviceLost);
        }
        self.reclaim_completed();
        let variant =
            FusedShaderVariant::from_fourcc(dst_desc.fourcc, self.capabilities.p010_storage_kind)
                .ok_or_else(|| {
                GpuError::DmabufImport(format!(
                    "unsupported fused capture destination FourCC {:#010x}",
                    dst_desc.fourcc
                ))
            })?;
        let device = self.device.as_ref().ok_or(GpuError::DeviceLost)?;
        let import_env = DmabufImportEnv {
            device,
            ext_mem_fd: &self.ext_mem_fd,
            memory_properties: &self.memory_properties,
            supports_drm_modifier: self.capabilities.supports_drm_modifier,
            p010_kind: self.capabilities.p010_storage_kind,
        };
        let src_pin = self
            .source_cache
            .get_or_import(src_cache_key, src_desc, || {
                import_source_dmabuf(&import_env, src_desc)
            })?;
        let dst_pin = self.dest_cache.get_or_import(dst_buffer_id, dst_desc, || {
            import_destination_dmabuf(&import_env, dst_desc)
        })?;
        let pipelines = self.pipelines.as_mut().ok_or(GpuError::DeviceLost)?;
        let mut submit_env = SubmitEnv {
            device,
            queue: self.queue,
            queue_family_index: self.queue_family_index,
            command_pool: self.command_pool,
            ext_sem_fd: &self.ext_sem_fd,
            memory_properties: &self.memory_properties,
            supports_queue_family_foreign: self.capabilities.supports_queue_family_foreign,
            supports_sync_fd_semaphore: self.capabilities.supports_sync_fd_semaphore,
            pipelines,
        };
        let res = record_and_submit_fused(
            &mut submit_env,
            variant,
            FusedImageHandles {
                src_image: src_pin.raw_image(),
                src_view: src_pin.primary_view(),
                src_size: (src_pin.width(), src_pin.height()),
                dst_image: dst_pin.raw_image(),
                dst_views: [
                    dst_pin.primary_view(),
                    dst_pin.secondary_view().unwrap_or(vk::ImageView::null()),
                ],
                dst_size: (dst_pin.width(), dst_pin.height()),
                cursor_view: None,
                external_ownership: true,
            },
            params,
            wait_sync_fds,
        )
        .inspect_err(|err| {
            if matches!(err, GpuError::DeviceLost) {
                self.mark_lost();
            }
        })?;
        let release_sync_fd = res.release_sync_fd;
        let dispatch_groups = res.dispatch_groups;
        let res_no_fd = submit::DispatchedResources {
            release_sync_fd: None,
            ..res
        };
        self.in_flight.push(InFlightFusedJob::new(
            res_no_fd,
            Arc::clone(&src_pin),
            Arc::clone(&dst_pin),
        ));
        Ok(CaptureContextSubmission {
            release_sync_fd,
            src_pin,
            dst_pin,
            report: FusedBlitReport {
                variant,
                dst_width: dst_desc.width,
                dst_height: dst_desc.height,
                dst_fourcc: dst_desc.fourcc,
                dst_modifier: dst_desc.modifier,
                dispatch_groups,
            },
        })
    }

    #[cfg(test)]
    fn device_and_queue_for_test(
        &self,
    ) -> (
        &ash::Device,
        vk::Queue,
        u32,
        vk::CommandPool,
        &vk::PhysicalDeviceMemoryProperties,
    ) {
        (
            self.device.as_ref().expect("live device"),
            self.queue,
            self.queue_family_index,
            self.command_pool,
            &self.memory_properties,
        )
    }

    #[cfg(test)]
    #[expect(
        unsafe_code,
        reason = "waiting for test compute dispatch completion and freeing test resources require unsafe ash calls"
    )]
    fn run_fused_test_dispatch(
        &mut self,
        variant: FusedShaderVariant,
        images: FusedImageHandles,
        params: FusedBlitParams,
    ) -> Result<FusedBlitReport, GpuError> {
        let device = self.device.as_ref().ok_or(GpuError::DeviceLost)?;
        let pipelines = self.pipelines.as_mut().ok_or(GpuError::DeviceLost)?;
        let mut submit_env = SubmitEnv {
            device,
            queue: self.queue,
            queue_family_index: self.queue_family_index,
            command_pool: self.command_pool,
            ext_sem_fd: &self.ext_sem_fd,
            memory_properties: &self.memory_properties,
            supports_queue_family_foreign: false,
            supports_sync_fd_semaphore: false,
            pipelines,
        };
        let res = record_and_submit_fused(&mut submit_env, variant, images, params, Vec::new())?;
        // SAFETY: `res.fence` belongs to `device`.
        unsafe { device.wait_for_fences(&[res.fence], true, u64::MAX) }
            .map_err(|err| GpuError::Poll(format!("test fence wait failed: {err}")))?;
        // SAFETY: Fence wait completed above.
        unsafe { device.free_command_buffers(self.command_pool, &[res.command_buffer]) };
        // SAFETY: Fence wait completed above.
        unsafe { device.destroy_descriptor_pool(res.descriptor_pool, None) };
        // SAFETY: Fence wait completed above.
        unsafe { device.destroy_buffer(res.uniform_buffer, None) };
        // SAFETY: Uniform buffer was just destroyed above.
        unsafe { device.free_memory(res.uniform_memory, None) };
        // SAFETY: Fence is signaled and no longer waited on.
        unsafe { device.destroy_fence(res.fence, None) };
        Ok(FusedBlitReport {
            variant,
            dst_width: images.dst_size.0,
            dst_height: images.dst_size.1,
            dst_fourcc: 0,
            dst_modifier: 0,
            dispatch_groups: res.dispatch_groups,
        })
    }
}

impl Drop for VulkanCaptureContext {
    #[expect(
        unsafe_code,
        reason = "destroying VulkanCaptureContext device, command pool, pipelines, and instance requires unsafe ash calls"
    )]
    fn drop(&mut self) {
        let mut pipelines = self.pipelines.take();
        let in_flight = std::mem::take(&mut self.in_flight);
        self.source_cache.clear();
        self.dest_cache.clear();
        let device = self.device.take();
        let instance = self.instance.take();
        let command_pool = self.command_pool;
        let is_lost = self.is_device_lost();
        with_vulkan_init_lock(|| {
            if let Some(dev) = device {
                if !is_lost {
                    // SAFETY: Ensure no in-flight capture compute work references handles before teardown.
                    let _ = unsafe { dev.device_wait_idle() };
                }
                for job in in_flight {
                    job.destroy(&dev, command_pool);
                }
                if let Some(ref mut p) = pipelines {
                    p.destroy(&dev);
                }
                // SAFETY: All command buffers allocated from `command_pool` have been freed.
                unsafe { dev.destroy_command_pool(command_pool, None) };
                // SAFETY: All child handles created on `dev` have been destroyed above.
                unsafe { dev.destroy_device(None) };
            }
            if let Some(inst) = instance {
                // SAFETY: Child `VkDevice` was just destroyed above.
                unsafe { inst.destroy_instance(None) };
            }
        });
    }
}

#[cfg(test)]
mod tests;
