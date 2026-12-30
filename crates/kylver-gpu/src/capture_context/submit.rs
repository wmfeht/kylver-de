// SPDX-License-Identifier: MIT

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

use ash::vk;

use super::dmabuf::ImportedCaptureImage;
use super::pipelines::{
    FusedCaptureUniforms, FusedPipelineSet, FusedShaderVariant, find_memory_type_index,
};
use crate::dmabuf_bridge::CaptureTargetContents;
use crate::error::GpuError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FusedBlitReport {
    pub variant: FusedShaderVariant,
    pub dst_width: u32,
    pub dst_height: u32,
    pub dst_fourcc: u32,
    pub dst_modifier: u64,
    pub dispatch_groups: (u32, u32),
}

#[derive(Debug)]
pub struct CaptureContextSubmission {
    pub release_sync_fd: Option<OwnedFd>,
    pub src_pin: Arc<ImportedCaptureImage>,
    pub dst_pin: Arc<ImportedCaptureImage>,
    pub report: FusedBlitReport,
}

#[derive(Debug, Clone, Copy)]
pub struct FusedBlitParams {
    pub crop_rect: [u32; 4],
    pub damage_rect: [u32; 4],
    pub color_mode: u32,
    pub filter_mode: u32,
    pub flags: u32,
    pub transform: u32,
    pub cursor_rect: [f32; 4],
    pub hdr_params: [f32; 4],
    pub contents: CaptureTargetContents,
}

impl FusedBlitParams {
    pub(super) fn to_uniforms(
        self,
        src_size: (u32, u32),
        dst_size: (u32, u32),
    ) -> FusedCaptureUniforms {
        FusedCaptureUniforms {
            crop_rect: self.crop_rect,
            damage_rect: self.damage_rect,
            src_and_dst_size: [src_size.0, src_size.1, dst_size.0, dst_size.1],
            modes: [
                self.color_mode,
                self.filter_mode,
                self.flags,
                self.transform,
            ],
            cursor_rect: self.cursor_rect,
            hdr_params: self.hdr_params,
        }
    }
}

pub(super) struct InFlightFusedJob {
    fence: vk::Fence,
    command_buffer: vk::CommandBuffer,
    descriptor_pool: vk::DescriptorPool,
    uniform_buffer: vk::Buffer,
    uniform_memory: vk::DeviceMemory,
    wait_semaphores: Vec<vk::Semaphore>,
    signal_semaphore: Option<vk::Semaphore>,
    _src_pin: Arc<ImportedCaptureImage>,
    _dst_pin: Arc<ImportedCaptureImage>,
}

impl InFlightFusedJob {
    pub(super) fn new(
        res: DispatchedResources,
        src_pin: Arc<ImportedCaptureImage>,
        dst_pin: Arc<ImportedCaptureImage>,
    ) -> Self {
        Self {
            fence: res.fence,
            command_buffer: res.command_buffer,
            descriptor_pool: res.descriptor_pool,
            uniform_buffer: res.uniform_buffer,
            uniform_memory: res.uniform_memory,
            wait_semaphores: res.wait_semaphores,
            signal_semaphore: res.signal_semaphore,
            _src_pin: src_pin,
            _dst_pin: dst_pin,
        }
    }

    #[expect(
        unsafe_code,
        reason = "destroying retired Vulkan submission resources requires unsafe ash calls"
    )]
    pub(super) fn destroy(mut self, device: &ash::Device, command_pool: vk::CommandPool) {
        // SAFETY: Caller verified `self.fence` is signaled or device is being torn down after idle/lost.
        unsafe { device.free_command_buffers(command_pool, &[self.command_buffer]) };
        // SAFETY: Descriptor pool is no longer in use by live submissions.
        unsafe { device.destroy_descriptor_pool(self.descriptor_pool, None) };
        // SAFETY: Uniform buffer is no longer in use by live submissions.
        unsafe { device.destroy_buffer(self.uniform_buffer, None) };
        // SAFETY: Uniform buffer was just destroyed above.
        unsafe { device.free_memory(self.uniform_memory, None) };
        for sem in self.wait_semaphores.drain(..) {
            // SAFETY: Wait semaphore is retired after fence completion or teardown.
            unsafe { device.destroy_semaphore(sem, None) };
        }
        if let Some(sem) = self.signal_semaphore.take() {
            // SAFETY: Signal semaphore is retired after fence completion or teardown.
            unsafe { device.destroy_semaphore(sem, None) };
        }
        // SAFETY: Fence is signaled or device is torn down.
        unsafe { device.destroy_fence(self.fence, None) };
    }
}

pub(super) struct SubmitEnv<'a> {
    pub(super) device: &'a ash::Device,
    pub(super) queue: vk::Queue,
    pub(super) queue_family_index: u32,
    pub(super) command_pool: vk::CommandPool,
    pub(super) ext_sem_fd: &'a ash::khr::external_semaphore_fd::Device,
    pub(super) memory_properties: &'a vk::PhysicalDeviceMemoryProperties,
    pub(super) supports_queue_family_foreign: bool,
    pub(super) supports_sync_fd_semaphore: bool,
    pub(super) pipelines: &'a mut FusedPipelineSet,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FusedImageHandles {
    pub(super) src_image: vk::Image,
    pub(super) src_view: vk::ImageView,
    pub(super) src_size: (u32, u32),
    pub(super) dst_image: vk::Image,
    pub(super) dst_views: [vk::ImageView; 2],
    pub(super) dst_size: (u32, u32),
    pub(super) cursor_view: Option<vk::ImageView>,
    pub(super) external_ownership: bool,
}

pub(super) struct DispatchedResources {
    pub(super) fence: vk::Fence,
    pub(super) command_buffer: vk::CommandBuffer,
    pub(super) descriptor_pool: vk::DescriptorPool,
    pub(super) uniform_buffer: vk::Buffer,
    pub(super) uniform_memory: vk::DeviceMemory,
    pub(super) wait_semaphores: Vec<vk::Semaphore>,
    pub(super) signal_semaphore: Option<vk::Semaphore>,
    pub(super) release_sync_fd: Option<OwnedFd>,
    pub(super) dispatch_groups: (u32, u32),
}

#[expect(
    unsafe_code,
    reason = "recording and submitting a fused compute capture dispatch with SYNC_FD barriers requires unsafe ash calls"
)]
pub(super) fn record_and_submit_fused(
    env: &mut SubmitEnv<'_>,
    variant: FusedShaderVariant,
    images: FusedImageHandles,
    params: FusedBlitParams,
    wait_sync_fds: Vec<OwnedFd>,
) -> Result<DispatchedResources, GpuError> {
    let pipeline = env.pipelines.ensure_pipeline(env.device, variant)?;
    let pipeline_layout = env.pipelines.pipeline_layout_for(variant);
    let set_layout = env.pipelines.descriptor_layout_for(variant);
    let uniforms = params.to_uniforms(images.src_size, images.dst_size);
    let (uniform_buffer, uniform_memory) =
        create_host_uniform_buffer(env.device, env.memory_properties, &uniforms)?;
    let (descriptor_pool, descriptor_set) =
        allocate_and_write_descriptor_set(env, variant, set_layout, uniform_buffer, images)?;
    let command_buffer = allocate_command_buffer(env.device, env.command_pool)?;
    let dispatch_groups = (
        images.dst_size.0.div_ceil(16),
        images.dst_size.1.div_ceil(16),
    );
    let begin_info =
        vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    // SAFETY: `command_buffer` was freshly allocated on `env.device`.
    unsafe { env.device.begin_command_buffer(command_buffer, &begin_info) }
        .map_err(|err| GpuError::DeviceInit(format!("vkBeginCommandBuffer failed: {err}")))?;
    env.pipelines
        .ensure_dummy_cursor_general(env.device, command_buffer);

    let external_qf = if images.external_ownership {
        if env.supports_queue_family_foreign {
            vk::QUEUE_FAMILY_FOREIGN_EXT
        } else {
            vk::QUEUE_FAMILY_EXTERNAL
        }
    } else {
        vk::QUEUE_FAMILY_IGNORED
    };
    let (src_acq_qf, dst_acq_qf) = if external_qf == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (external_qf, env.queue_family_index)
    };
    let dst_old_layout = match params.contents {
        CaptureTargetContents::Discard => vk::ImageLayout::UNDEFINED,
        CaptureTargetContents::Preserve => vk::ImageLayout::GENERAL,
    };
    let acquire_barriers = [
        // Source is always sampled strictly read-only in GENERAL -> GENERAL so concurrent KMS scanout is untouched.
        image_barrier(
            images.src_image,
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::GENERAL,
            vk::AccessFlags::empty(),
            vk::AccessFlags::SHADER_READ,
            src_acq_qf,
            dst_acq_qf,
        ),
        image_barrier(
            images.dst_image,
            dst_old_layout,
            vk::ImageLayout::GENERAL,
            vk::AccessFlags::empty(),
            vk::AccessFlags::SHADER_WRITE,
            src_acq_qf,
            dst_acq_qf,
        ),
    ];
    // SAFETY: Both images are live on `env.device` and match the barriers' queue ownership.
    unsafe {
        env.device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &acquire_barriers,
        );
    }
    // SAFETY: `pipeline` matches `pipeline_layout` and `command_buffer` is recording.
    unsafe {
        env.device
            .cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::COMPUTE, pipeline);
    }
    // SAFETY: `descriptor_set` matches `pipeline_layout` set 0.
    unsafe {
        env.device.cmd_bind_descriptor_sets(
            command_buffer,
            vk::PipelineBindPoint::COMPUTE,
            pipeline_layout,
            0,
            &[descriptor_set],
            &[],
        );
    }
    // SAFETY: Pipeline and descriptors are bound on the compute command buffer.
    unsafe {
        env.device
            .cmd_dispatch(command_buffer, dispatch_groups.0, dispatch_groups.1, 1);
    }

    let (src_rel_qf, dst_rel_qf) = if external_qf == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (env.queue_family_index, external_qf)
    };
    let release_barriers = [
        image_barrier(
            images.src_image,
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::GENERAL,
            vk::AccessFlags::SHADER_READ,
            vk::AccessFlags::empty(),
            src_rel_qf,
            dst_rel_qf,
        ),
        image_barrier(
            images.dst_image,
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::GENERAL,
            vk::AccessFlags::SHADER_WRITE,
            vk::AccessFlags::empty(),
            src_rel_qf,
            dst_rel_qf,
        ),
    ];
    // SAFETY: Same live images and command buffer.
    unsafe {
        env.device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &release_barriers,
        );
    }
    // SAFETY: `command_buffer` is recording and balanced.
    unsafe { env.device.end_command_buffer(command_buffer) }
        .map_err(|err| GpuError::DeviceInit(format!("vkEndCommandBuffer failed: {err}")))?;

    let fence = create_fence(env.device)?;
    let wait_semaphores = if env.supports_sync_fd_semaphore {
        import_wait_semaphores(env.device, env.ext_sem_fd, wait_sync_fds)?
    } else {
        drop(wait_sync_fds);
        Vec::new()
    };
    let signal_semaphore = if env.supports_sync_fd_semaphore && images.external_ownership {
        Some(create_exportable_semaphore(env.device)?)
    } else {
        None
    };
    let wait_stages = vec![vk::PipelineStageFlags::COMPUTE_SHADER; wait_semaphores.len()];
    let signal_slice = signal_semaphore.as_slice();
    let submit_info = vk::SubmitInfo::default()
        .wait_semaphores(&wait_semaphores)
        .wait_dst_stage_mask(&wait_stages)
        .command_buffers(std::slice::from_ref(&command_buffer))
        .signal_semaphores(signal_slice);
    // SAFETY: `command_buffer`, semaphores, and `fence` are valid handles on `env.device`.
    unsafe { env.device.queue_submit(env.queue, &[submit_info], fence) }.map_err(|err| {
        if err == vk::Result::ERROR_DEVICE_LOST {
            GpuError::DeviceLost
        } else {
            GpuError::SyncObj(format!("capture vkQueueSubmit failed: {err}"))
        }
    })?;

    let release_sync_fd = match signal_semaphore {
        Some(sem) => export_semaphore_sync_fd(env.ext_sem_fd, sem)?,
        None => None,
    };
    Ok(DispatchedResources {
        fence,
        command_buffer,
        descriptor_pool,
        uniform_buffer,
        uniform_memory,
        wait_semaphores,
        signal_semaphore,
        release_sync_fd,
        dispatch_groups,
    })
}

fn image_barrier(
    image: vk::Image,
    old_layout: vk::ImageLayout,
    new_layout: vk::ImageLayout,
    src_access: vk::AccessFlags,
    dst_access: vk::AccessFlags,
    src_queue_family: u32,
    dst_queue_family: u32,
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_queue_family_index(src_queue_family)
        .dst_queue_family_index(dst_queue_family)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

#[expect(
    unsafe_code,
    reason = "checking VkFence status requires unsafe vkGetFenceStatus"
)]
pub(super) fn reclaim_completed_jobs(
    device: &ash::Device,
    command_pool: vk::CommandPool,
    in_flight: &mut Vec<InFlightFusedJob>,
) -> usize {
    let mut reclaimed = 0;
    let mut i = 0;
    while i < in_flight.len() {
        // SAFETY: `fence` is valid and owned by `in_flight[i]`.
        let status = unsafe { device.get_fence_status(in_flight[i].fence) };
        if matches!(status, Ok(true)) {
            let job = in_flight.swap_remove(i);
            job.destroy(device, command_pool);
            reclaimed += 1;
        } else {
            i += 1;
        }
    }
    reclaimed
}

#[expect(
    unsafe_code,
    reason = "allocating and writing a host-visible uniform buffer requires unsafe ash calls"
)]
fn create_host_uniform_buffer(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    uniforms: &FusedCaptureUniforms,
) -> Result<(vk::Buffer, vk::DeviceMemory), GpuError> {
    let bytes = bytemuck::bytes_of(uniforms);
    let info = vk::BufferCreateInfo::default()
        .size(bytes.len() as u64)
        .usage(vk::BufferUsageFlags::UNIFORM_BUFFER)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    // SAFETY: `device` is live.
    let buffer = unsafe { device.create_buffer(&info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("uniform vkCreateBuffer failed: {err}")))?;
    // SAFETY: `buffer` was just created on `device`.
    let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
    let mem_type = find_memory_type_index(
        mem_props,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
    )
    .ok_or_else(|| {
        // SAFETY: `buffer` is unbound.
        unsafe { device.destroy_buffer(buffer, None) };
        GpuError::DeviceInit("no host-coherent memory type for fused uniform buffer".to_owned())
    })?;
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);
    // SAFETY: `alloc_info` matches `reqs`.
    let memory = unsafe { device.allocate_memory(&alloc_info, None) }.map_err(|err| {
        // SAFETY: `buffer` is unbound.
        unsafe { device.destroy_buffer(buffer, None) };
        GpuError::DeviceInit(format!("uniform vkAllocateMemory failed: {err}"))
    })?;
    // SAFETY: `memory` matches `reqs` and `buffer` is unbound.
    unsafe { device.bind_buffer_memory(buffer, memory, 0) }.map_err(|err| {
        // SAFETY: `buffer` is unbound and belongs to `device`.
        unsafe { device.destroy_buffer(buffer, None) };
        // SAFETY: `buffer` was just destroyed.
        unsafe { device.free_memory(memory, None) };
        GpuError::DeviceInit(format!("uniform vkBindBufferMemory failed: {err}"))
    })?;
    // SAFETY: `memory` is host-coherent and large enough for `bytes`.
    let ptr =
        unsafe { device.map_memory(memory, 0, bytes.len() as u64, vk::MemoryMapFlags::empty()) }
            .map_err(|err| {
                // SAFETY: `buffer` belongs to `device`.
                unsafe { device.destroy_buffer(buffer, None) };
                // SAFETY: `buffer` was just destroyed.
                unsafe { device.free_memory(memory, None) };
                GpuError::DeviceInit(format!("uniform vkMapMemory failed: {err}"))
            })?;
    // SAFETY: Mapped range is valid and writable for `bytes.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len()) };
    // SAFETY: `memory` is currently mapped.
    unsafe { device.unmap_memory(memory) };
    Ok((buffer, memory))
}

#[expect(
    unsafe_code,
    reason = "creating a descriptor pool, allocating a descriptor set, and writing bindings require unsafe ash calls"
)]
fn allocate_and_write_descriptor_set(
    env: &SubmitEnv<'_>,
    variant: FusedShaderVariant,
    layout: vk::DescriptorSetLayout,
    uniform_buffer: vk::Buffer,
    images: FusedImageHandles,
) -> Result<(vk::DescriptorPool, vk::DescriptorSet), GpuError> {
    let storage_count = if variant.is_planar() { 2 } else { 1 };
    let pool_sizes = [
        vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(1),
        vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(2),
        vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::SAMPLER)
            .descriptor_count(1),
        vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::STORAGE_IMAGE)
            .descriptor_count(storage_count),
    ];
    let pool_info = vk::DescriptorPoolCreateInfo::default()
        .max_sets(1)
        .pool_sizes(&pool_sizes);
    // SAFETY: `env.device` is live.
    let pool = unsafe { env.device.create_descriptor_pool(&pool_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("vkCreateDescriptorPool failed: {err}")))?;
    let alloc_info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(pool)
        .set_layouts(std::slice::from_ref(&layout));
    // SAFETY: `pool` has capacity 1 for `layout`.
    let set = unsafe { env.device.allocate_descriptor_sets(&alloc_info) }.map_err(|err| {
        // SAFETY: Destroy empty pool on failure.
        unsafe { env.device.destroy_descriptor_pool(pool, None) };
        GpuError::DeviceInit(format!("vkAllocateDescriptorSets failed: {err}"))
    })?[0];

    let ubo_info = vk::DescriptorBufferInfo::default()
        .buffer(uniform_buffer)
        .offset(0)
        .range(size_of::<FusedCaptureUniforms>() as u64);
    let src_info = vk::DescriptorImageInfo::default()
        .image_view(images.src_view)
        .image_layout(vk::ImageLayout::GENERAL);
    let sampler_info = vk::DescriptorImageInfo::default().sampler(env.pipelines.sampler());
    let cursor_info = vk::DescriptorImageInfo::default()
        .image_view(
            images
                .cursor_view
                .unwrap_or_else(|| env.pipelines.dummy_cursor_view()),
        )
        .image_layout(vk::ImageLayout::GENERAL);
    let dst0_info = vk::DescriptorImageInfo::default()
        .image_view(images.dst_views[0])
        .image_layout(vk::ImageLayout::GENERAL);
    let dst1_info = vk::DescriptorImageInfo::default()
        .image_view(images.dst_views[1])
        .image_layout(vk::ImageLayout::GENERAL);

    let mut writes = vec![
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .buffer_info(std::slice::from_ref(&ubo_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(1)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(std::slice::from_ref(&src_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(2)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .image_info(std::slice::from_ref(&sampler_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(3)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(std::slice::from_ref(&cursor_info)),
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(4)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .image_info(std::slice::from_ref(&dst0_info)),
    ];
    if variant.is_planar() {
        writes.push(
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(5)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(std::slice::from_ref(&dst1_info)),
        );
    }
    // SAFETY: All referenced buffers/views/sampler are valid for the duration of `update_descriptor_sets`.
    unsafe { env.device.update_descriptor_sets(&writes, &[]) };
    Ok((pool, set))
}

#[expect(
    unsafe_code,
    reason = "allocating a command buffer requires unsafe vkAllocateCommandBuffers"
)]
fn allocate_command_buffer(
    device: &ash::Device,
    command_pool: vk::CommandPool,
) -> Result<vk::CommandBuffer, GpuError> {
    let alloc = vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: `command_pool` is valid on `device`.
    Ok(unsafe { device.allocate_command_buffers(&alloc) }
        .map_err(|err| GpuError::DeviceInit(format!("vkAllocateCommandBuffers failed: {err}")))?[0])
}

#[expect(unsafe_code, reason = "creating VkFence requires unsafe ash call")]
fn create_fence(device: &ash::Device) -> Result<vk::Fence, GpuError> {
    // SAFETY: `device` is live.
    unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }
        .map_err(|err| GpuError::SyncObj(format!("capture vkCreateFence failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating exportable VkSemaphore requires unsafe ash call"
)]
fn create_exportable_semaphore(device: &ash::Device) -> Result<vk::Semaphore, GpuError> {
    let mut export = vk::ExportSemaphoreCreateInfo::default()
        .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
    // SAFETY: `device` is live and `export` lives on the stack.
    unsafe { device.create_semaphore(&info, None) }
        .map_err(|err| GpuError::SyncObj(format!("capture vkCreateSemaphore failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "importing SYNC_FD wait semaphores requires unsafe vkImportSemaphoreFdKHR"
)]
fn import_wait_semaphores(
    device: &ash::Device,
    ext_sem_fd: &ash::khr::external_semaphore_fd::Device,
    fds: Vec<OwnedFd>,
) -> Result<Vec<vk::Semaphore>, GpuError> {
    let mut semaphores = Vec::with_capacity(fds.len());
    for fd in fds {
        // SAFETY: `device` is live.
        let sem = unsafe { device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
            .map_err(|err| GpuError::SyncObj(format!("wait vkCreateSemaphore failed: {err}")))?;
        let raw_fd = fd.as_raw_fd();
        let info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(sem)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .fd(raw_fd);
        // SAFETY: `sem` is valid and `raw_fd` is a live owned fd.
        if let Err(err) = unsafe { ext_sem_fd.import_semaphore_fd(&info) } {
            // SAFETY: `sem` was just created and never submitted.
            unsafe { device.destroy_semaphore(sem, None) };
            return Err(GpuError::SyncObj(format!(
                "capture vkImportSemaphoreFdKHR failed: {err}"
            )));
        }
        let _transferred = fd.into_raw_fd();
        semaphores.push(sem);
    }
    Ok(semaphores)
}

#[expect(
    unsafe_code,
    reason = "exporting SYNC_FD from signaled VkSemaphore requires unsafe vkGetSemaphoreFdKHR"
)]
fn export_semaphore_sync_fd(
    ext_sem_fd: &ash::khr::external_semaphore_fd::Device,
    semaphore: vk::Semaphore,
) -> Result<Option<OwnedFd>, GpuError> {
    let info = vk::SemaphoreGetFdInfoKHR::default()
        .semaphore(semaphore)
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    // SAFETY: `semaphore` was created exportable and just submitted for signaling.
    let raw_fd = unsafe { ext_sem_fd.get_semaphore_fd(&info) }
        .map_err(|err| GpuError::SyncObj(format!("capture vkGetSemaphoreFdKHR failed: {err}")))?;
    if raw_fd == -1 {
        Ok(None)
    } else if raw_fd < -1 {
        Err(GpuError::SyncObj(format!(
            "capture vkGetSemaphoreFdKHR returned invalid fd {raw_fd}"
        )))
    } else {
        // SAFETY: `vkGetSemaphoreFdKHR` transfers ownership of `raw_fd` on success.
        Ok(Some(unsafe { OwnedFd::from_raw_fd(raw_fd) }))
    }
}
