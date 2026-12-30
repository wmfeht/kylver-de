// SPDX-License-Identifier: MIT

use ash::vk;

use super::super::dmabuf::create_planar_storage_views;
use super::super::pipelines::{
    FUSED_COLOR_HDR_TO_PQ10, FUSED_COLOR_HDR_TO_SDR, FUSED_COLOR_PASSTHROUGH,
    FUSED_FILTER_AREA_DOWNSCALE, FUSED_FILTER_NEAREST_1TO1, FUSED_FLAG_CURSOR_PREMULTIPLIED,
    FUSED_FLAG_CURSOR_SDR_TO_LINEAR, FUSED_FLAG_FULL_RANGE_YUV, FUSED_FLAG_HAS_CURSOR,
    FUSED_FLAG_PRESERVE_CONTENTS, FUSED_FLAG_SRC_PQ10, FusedShaderVariant, find_memory_type_index,
};
use super::super::submit::{FusedBlitParams, FusedImageHandles};
use super::super::{DEFAULT_RECORDING_RING_SLOTS, VulkanCaptureContext};
use crate::client_import::ClientBufferId;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{CaptureTargetContents, DRM_FORMAT_MOD_LINEAR};
use crate::format_table::{
    DRM_FORMAT_NV12, NV12_CAPTURE_FORMAT_INFO, P010_UINT_CAPTURE_FORMAT_INFO,
    P010_UNORM_CAPTURE_FORMAT_INFO, PlanarCaptureFormatInfo,
};

const PQ_MAX_NITS: f64 = 10_000.0;
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 32.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 128.0;
const PQ_C3: f64 = 2392.0 / 128.0;

struct GpuImage {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    views: Vec<vk::ImageView>,
}

impl Drop for GpuImage {
    #[expect(
        unsafe_code,
        reason = "destroying test VkImageView, VkImage, and VkDeviceMemory requires unsafe ash calls"
    )]
    fn drop(&mut self) {
        for &view in &self.views {
            // SAFETY: Test view belongs to `self.device` and all dispatches completed.
            unsafe { self.device.destroy_image_view(view, None) };
        }
        // SAFETY: All views referencing `self.image` were destroyed above.
        unsafe { self.device.destroy_image(self.image, None) };
        // SAFETY: `self.image` was destroyed above.
        unsafe { self.device.free_memory(self.memory, None) };
    }
}

#[expect(
    unsafe_code,
    reason = "recording a single pipeline barrier in test helper requires unsafe ash call"
)]
fn cmd_barrier(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    barrier: vk::ImageMemoryBarrier<'_>,
) {
    // SAFETY: Caller supplies a live recording command buffer and image handle.
    unsafe {
        device.cmd_pipeline_barrier(
            cmd,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

#[expect(
    unsafe_code,
    reason = "running one-shot Vulkan test transfer command buffers requires unsafe ash calls"
)]
fn run_oneshot(
    device: &ash::Device,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    record: impl FnOnce(vk::CommandBuffer),
) {
    let alloc = vk::CommandBufferAllocateInfo::default()
        .command_pool(cmd_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: `cmd_pool` belongs to `device`.
    let cmd = unsafe { device.allocate_command_buffers(&alloc) }.expect("alloc cmd")[0];
    let begin =
        vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
    // SAFETY: `cmd` was freshly allocated.
    unsafe { device.begin_command_buffer(cmd, &begin) }.expect("begin cmd");
    record(cmd);
    // SAFETY: `cmd` is recording and balanced.
    unsafe { device.end_command_buffer(cmd) }.expect("end cmd");
    // SAFETY: `device` is live.
    let fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }
        .expect("create fence");
    let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
    // SAFETY: `queue`, `submit`, and `fence` are valid on `device`.
    unsafe { device.queue_submit(queue, &[submit], fence) }.expect("submit oneshot");
    // SAFETY: `fence` was just submitted on `device`.
    unsafe { device.wait_for_fences(&[fence], true, u64::MAX) }.expect("wait oneshot");
    // SAFETY: `fence` is signaled and no longer waited on.
    unsafe { device.destroy_fence(fence, None) };
    // SAFETY: Command buffer finished executing on the GPU.
    unsafe { device.free_command_buffers(cmd_pool, &[cmd]) };
}

#[expect(
    unsafe_code,
    reason = "creating host-coherent Vulkan test staging buffers requires unsafe ash calls"
)]
fn create_staging_buffer(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    size: u64,
    usage: vk::BufferUsageFlags,
    initial: Option<&[u8]>,
) -> (vk::Buffer, vk::DeviceMemory) {
    let info = vk::BufferCreateInfo::default()
        .size(size)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    // SAFETY: `device` is live.
    let buffer = unsafe { device.create_buffer(&info, None) }.expect("create staging");
    // SAFETY: `buffer` belongs to `device`.
    let reqs = unsafe { device.get_buffer_memory_requirements(buffer) };
    let mem_type = find_memory_type_index(
        mem_props,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
    )
    .expect("host-coherent staging memory");
    let alloc = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);
    // SAFETY: `alloc` matches `reqs`.
    let memory = unsafe { device.allocate_memory(&alloc, None) }.expect("alloc staging");
    // SAFETY: `buffer` is unbound and `memory` matches `reqs`.
    unsafe { device.bind_buffer_memory(buffer, memory, 0) }.expect("bind");
    if let Some(bytes) = initial {
        // SAFETY: `memory` is host-coherent and large enough for `size`.
        let ptr = unsafe { device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) }
            .expect("map staging");
        // SAFETY: Mapped region is valid and writable for `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len()) };
        // SAFETY: `memory` is currently mapped.
        unsafe { device.unmap_memory(memory) };
    }
    (buffer, memory)
}

#[expect(
    unsafe_code,
    reason = "destroying a test staging buffer and memory requires unsafe ash calls"
)]
fn destroy_staging_buffer(device: &ash::Device, buf: vk::Buffer, mem: vk::DeviceMemory) {
    // SAFETY: Staging transfer completed before destruction.
    unsafe { device.destroy_buffer(buf, None) };
    // SAFETY: `buf` was destroyed above.
    unsafe { device.free_memory(mem, None) };
}

#[expect(
    unsafe_code,
    reason = "allocating Vulkan test images and uploading initial pixel data require unsafe ash calls"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit test image specification"
)]
fn create_packed_image(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    width: u32,
    height: u32,
    format: vk::Format,
    usage: vk::ImageUsageFlags,
    initial_bytes: Option<&[u8]>,
) -> GpuImage {
    let img_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(usage | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: `device` is live.
    let image = unsafe { device.create_image(&img_info, None) }.expect("create image");
    // SAFETY: `image` belongs to `device`.
    let reqs = unsafe { device.get_image_memory_requirements(image) };
    let mem_type = find_memory_type_index(
        mem_props,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| {
        find_memory_type_index(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        )
    })
    .expect("image memory type");
    let alloc = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);
    // SAFETY: `alloc` matches `reqs`.
    let memory = unsafe { device.allocate_memory(&alloc, None) }.expect("alloc image");
    // SAFETY: `image` is unbound and `memory` matches `reqs`.
    unsafe { device.bind_image_memory(image, memory, 0) }.expect("bind");
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(color_range(vk::ImageAspectFlags::COLOR));
    // SAFETY: `image` is bound to `memory`.
    let view = unsafe { device.create_image_view(&view_info, None) }.expect("create view");
    upload_or_transition(
        device,
        mem_props,
        queue,
        cmd_pool,
        image,
        vk::ImageAspectFlags::COLOR,
        width,
        height,
        initial_bytes,
    );
    GpuImage {
        device: device.clone(),
        image,
        memory,
        views: vec![view],
    }
}

#[expect(
    unsafe_code,
    reason = "creating a multi-planar test VkImage with per-plane STORAGE views requires unsafe ash calls"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit planar test image specification"
)]
fn try_create_planar_image(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    width: u32,
    height: u32,
    info: PlanarCaptureFormatInfo,
    sentinels: Option<(&[u8], &[u8])>,
) -> Option<GpuImage> {
    let format_list = info.format_list();
    let mut list_info = vk::ImageFormatListCreateInfo::default().view_formats(&format_list);
    let img_info = vk::ImageCreateInfo::default()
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
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(
            vk::ImageUsageFlags::STORAGE
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
        )
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut list_info);
    // SAFETY: `device` is live and `list_info` stays on the stack.
    let image = unsafe { device.create_image(&img_info, None) }.ok()?;
    // SAFETY: `image` belongs to `device`.
    let reqs = unsafe { device.get_image_memory_requirements(image) };
    let mem_type = find_memory_type_index(
        mem_props,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| {
        find_memory_type_index(
            mem_props,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        )
    })?;
    let alloc = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);
    // SAFETY: `alloc` matches `reqs`.
    let memory = unsafe { device.allocate_memory(&alloc, None) }.ok()?;
    // SAFETY: `image` is unbound and `memory` matches `reqs`.
    if unsafe { device.bind_image_memory(image, memory, 0) }.is_err() {
        // SAFETY: `image` has no views.
        unsafe { device.destroy_image(image, None) };
        // SAFETY: `image` was destroyed above.
        unsafe { device.free_memory(memory, None) };
        return None;
    }
    let Ok((v0, v1)) = create_planar_storage_views(device, image, info) else {
        // SAFETY: No views exist.
        unsafe { device.destroy_image(image, None) };
        // SAFETY: `image` was destroyed above.
        unsafe { device.free_memory(memory, None) };
        return None;
    };
    if let Some((y_data, uv_data)) = sentinels {
        upload_or_transition(
            device,
            mem_props,
            queue,
            cmd_pool,
            image,
            vk::ImageAspectFlags::PLANE_0,
            width,
            height,
            Some(y_data),
        );
        upload_or_transition(
            device,
            mem_props,
            queue,
            cmd_pool,
            image,
            vk::ImageAspectFlags::PLANE_1,
            width.div_ceil(2),
            height.div_ceil(2),
            Some(uv_data),
        );
    } else {
        upload_or_transition(
            device,
            mem_props,
            queue,
            cmd_pool,
            image,
            vk::ImageAspectFlags::COLOR,
            width,
            height,
            None,
        );
    }
    Some(GpuImage {
        device: device.clone(),
        image,
        memory,
        views: vec![v0, v1],
    })
}

fn color_range(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: aspect,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}

#[expect(
    unsafe_code,
    reason = "uploading initial test image bytes via staging buffer requires unsafe ash calls"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit upload helper arguments"
)]
fn upload_or_transition(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    width: u32,
    height: u32,
    initial_bytes: Option<&[u8]>,
) {
    let staging = initial_bytes.map(|bytes| {
        create_staging_buffer(
            device,
            mem_props,
            bytes.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            Some(bytes),
        )
    });
    run_oneshot(device, queue, cmd_pool, |cmd| {
        let range = color_range(aspect);
        if let Some((buf, _)) = staging {
            let to_dst = vk::ImageMemoryBarrier::default()
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range);
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: aspect,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                });
            let to_gen = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range);
            cmd_barrier(
                device,
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                to_dst,
            );
            // SAFETY: `image` is in TRANSFER_DST_OPTIMAL and `buf` holds the image bytes.
            unsafe {
                device.cmd_copy_buffer_to_image(
                    cmd,
                    buf,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            }
            cmd_barrier(
                device,
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                to_gen,
            );
        } else {
            let to_gen = vk::ImageMemoryBarrier::default()
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range);
            cmd_barrier(
                device,
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                to_gen,
            );
        }
    });
    if let Some((buf, mem)) = staging {
        destroy_staging_buffer(device, buf, mem);
    }
}

#[expect(
    unsafe_code,
    reason = "copying test image aspect back to a host-visible buffer requires unsafe ash calls"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit readback helper arguments"
)]
fn readback_aspect(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    width: u32,
    height: u32,
    bytes_per_texel: u32,
) -> Vec<u8> {
    let byte_len = u64::from(width) * u64::from(height) * u64::from(bytes_per_texel);
    let (buf, mem) = create_staging_buffer(
        device,
        mem_props,
        byte_len,
        vk::BufferUsageFlags::TRANSFER_DST,
        None,
    );
    run_oneshot(device, queue, cmd_pool, |cmd| {
        let range = color_range(aspect);
        let to_src = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(range);
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: aspect,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            });
        let back = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
            .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)
            .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(range);
        cmd_barrier(
            device,
            cmd,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::TRANSFER,
            to_src,
        );
        // SAFETY: `image` is in TRANSFER_SRC_OPTIMAL and `buf` is sized for `byte_len`.
        unsafe {
            device.cmd_copy_image_to_buffer(
                cmd,
                image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buf,
                &[region],
            );
        }
        cmd_barrier(
            device,
            cmd,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            back,
        );
    });
    let mut out = vec![0_u8; usize::try_from(byte_len).expect("fits usize")];
    // SAFETY: `mem` is host-coherent and the copy finished in `run_oneshot`.
    let ptr = unsafe { device.map_memory(mem, 0, byte_len, vk::MemoryMapFlags::empty()) }
        .expect("map readback");
    // SAFETY: Mapped range is readable for `out.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), out.len()) };
    // SAFETY: `mem` is currently mapped.
    unsafe { device.unmap_memory(mem) };
    destroy_staging_buffer(device, buf, mem);
    out
}

fn init_live_ctx() -> Option<VulkanCaptureContext> {
    let host = VulkanHostContext::new().ok()?;
    VulkanCaptureContext::from_host_lazy(&host).ok()
}

fn base_params(
    crop: [u32; 4],
    color_mode: u32,
    filter_mode: u32,
    flags: u32,
    transform: u32,
) -> FusedBlitParams {
    FusedBlitParams {
        crop_rect: crop,
        damage_rect: [0, 0, 0, 0],
        color_mode,
        filter_mode,
        flags,
        transform,
        cursor_rect: [0.0; 4],
        hdr_params: [203.0, 1000.0, 2.2, 0.0],
        contents: CaptureTargetContents::Discard,
    }
}

fn bt709_ref(r: u8, g: u8, b: u8, full_range: bool) -> (u8, u8, u8) {
    let (rf, gf, bf) = (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    );
    let y = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
    let cb = (bf - y) / 1.8556;
    let cr = (rf - y) / 1.5748;
    let (yn, un, vn) = if full_range {
        (y * 255.0, (cb + 0.5) * 255.0, (cr + 0.5) * 255.0)
    } else {
        (16.0 + 219.0 * y, 128.0 + 224.0 * cb, 128.0 + 224.0 * cr)
    };
    (
        yn.round().clamp(0.0, 255.0) as u8,
        un.round().clamp(0.0, 255.0) as u8,
        vn.round().clamp(0.0, 255.0) as u8,
    )
}

fn pq_encode(nits: f64) -> f64 {
    let l = (nits / PQ_MAX_NITS).clamp(0.0, 1.0);
    if l <= 0.0 {
        return 0.0;
    }
    let y = l.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

fn pq_decode_nits(pq: f64) -> f64 {
    let p = pq.clamp(0.0, 1.0);
    if p <= 0.0 {
        return 0.0;
    }
    let e = p.powf(1.0 / PQ_M2);
    let num = (e - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * e).max(1e-6);
    (num / den).powf(1.0 / PQ_M1) * PQ_MAX_NITS
}

fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = bits & 0x007F_FFFF;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let shifted = (mant | 0x0080_0000) >> (1 - exp + 13);
        return sign | (shifted as u16);
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exp as u16) << 10) | (((mant + 0x1000) >> 13) as u16)
}

fn pack_f16_rgba(pixels: &[[f32; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 8);
    for px in pixels {
        for &c in px {
            out.extend_from_slice(&f32_to_f16(c).to_le_bytes());
        }
    }
    out
}

fn assert_near_u8(actual: u8, expected: u8, tol: i32, ctx: &str) {
    let diff = (i32::from(actual) - i32::from(expected)).abs();
    assert!(
        diff <= tol,
        "{ctx}: actual={actual} expected={expected} (diff={diff} > tol={tol})"
    );
}

#[test]
fn nv12_bt709_limited_and_full_range_accuracy() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping nv12_bt709_limited_and_full_range_accuracy: no Vulkan device");
        return;
    };
    let (w, h) = (16_u32, 8_u32);
    let swatches = [
        [0_u8, 0, 0, 255],
        [255, 255, 255, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [128, 128, 128, 255],
        [220, 140, 60, 255],
        [40, 190, 210, 255],
    ];
    let mut src_bytes = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let color = swatches[((x / 2) as usize) % swatches.len()];
            let off = ((y * w + x) * 4) as usize;
            src_bytes[off..off + 4].copy_from_slice(&color);
        }
    }
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let Some(dst) =
        try_create_planar_image(&dev, &mem, q, pool, w, h, NV12_CAPTURE_FORMAT_INFO, None)
    else {
        eprintln!("skipping nv12_bt709_limited_and_full_range_accuracy: NV12 STORAGE unsupported");
        return;
    };

    for full_range in [false, true] {
        let flags = if full_range {
            FUSED_FLAG_FULL_RANGE_YUV
        } else {
            0
        };
        ctx.run_fused_test_dispatch(
            FusedShaderVariant::Nv12,
            FusedImageHandles {
                src_image: src.image,
                src_view: src.views[0],
                src_size: (w, h),
                dst_image: dst.image,
                dst_views: [dst.views[0], dst.views[1]],
                dst_size: (w, h),
                cursor_view: None,
                external_ownership: false,
            },
            base_params(
                [0, 0, w, h],
                FUSED_COLOR_PASSTHROUGH,
                FUSED_FILTER_NEAREST_1TO1,
                flags,
                0,
            ),
        )
        .expect("NV12 dispatch");
        let y_plane = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst.image,
            vk::ImageAspectFlags::PLANE_0,
            w,
            h,
            1,
        );
        let uv_plane = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst.image,
            vk::ImageAspectFlags::PLANE_1,
            w / 2,
            h / 2,
            2,
        );
        for block in 0..8_u32 {
            let [r, g, b, _] = swatches[block as usize];
            let (ey, eu, ev) = bt709_ref(r, g, b, full_range);
            let ay = y_plane[(block * 2) as usize];
            let au = uv_plane[(block * 2) as usize];
            let av = uv_plane[(block * 2 + 1) as usize];
            assert_near_u8(ay, ey, 1, &format!("NV12 Y full={full_range} blk={block}"));
            assert_near_u8(au, eu, 1, &format!("NV12 U full={full_range} blk={block}"));
            assert_near_u8(av, ev, 1, &format!("NV12 V full={full_range} blk={block}"));
        }
    }
}

#[test]
fn p010_bt2020_pq_bit_exact_and_linear_error() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping p010_bt2020_pq_bit_exact_and_linear_error: no Vulkan device");
        return;
    };
    let (w, h) = (16_u32, 4_u32);
    let nit_levels = [0.0_f32, 1.0, 10.0, 100.0, 203.0, 500.0, 1000.0, 4000.0];
    let mut pixels = vec![[0.0_f32; 4]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let nits = nit_levels[((x / 2) as usize) % nit_levels.len()];
            pixels[(y * w + x) as usize] = [nits, nits, nits, 1.0];
        }
    }
    let src_bytes = pack_f16_rgba(&pixels);
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let mut tested_any = false;
    for (variant, info) in [
        (FusedShaderVariant::P010Uint, P010_UINT_CAPTURE_FORMAT_INFO),
        (
            FusedShaderVariant::P010Unorm,
            P010_UNORM_CAPTURE_FORMAT_INFO,
        ),
    ] {
        let Some(dst) = try_create_planar_image(&dev, &mem, q, pool, w, h, info, None) else {
            eprintln!("note: {variant:?} STORAGE image unsupported on this driver");
            continue;
        };
        tested_any = true;
        ctx.run_fused_test_dispatch(
            variant,
            FusedImageHandles {
                src_image: src.image,
                src_view: src.views[0],
                src_size: (w, h),
                dst_image: dst.image,
                dst_views: [dst.views[0], dst.views[1]],
                dst_size: (w, h),
                cursor_view: None,
                external_ownership: false,
            },
            base_params(
                [0, 0, w, h],
                FUSED_COLOR_HDR_TO_PQ10,
                FUSED_FILTER_NEAREST_1TO1,
                0,
                0,
            ),
        )
        .expect("P010 dispatch");
        let y_bytes = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst.image,
            vk::ImageAspectFlags::PLANE_0,
            w,
            h,
            2,
        );
        let uv_bytes = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst.image,
            vk::ImageAspectFlags::PLANE_1,
            w / 2,
            h / 2,
            4,
        );
        for block in 0..8_u32 {
            let nits = f64::from(nit_levels[block as usize]);
            let pq = pq_encode(nits);
            let exp_y10 = (64.0 + 876.0 * pq).round().clamp(0.0, 1023.0) as i32;
            let yi = (block * 2) as usize * 2;
            let raw_y = u16::from_le_bytes([y_bytes[yi], y_bytes[yi + 1]]);
            assert_eq!(
                raw_y & 0x3F,
                0,
                "{variant:?} low 6 bits must be zero: {raw_y:#x}"
            );
            let got_y10 = i32::from(raw_y >> 6);
            assert!(
                (got_y10 - exp_y10).abs() <= 1,
                "{variant:?} nits={nits}: got={got_y10} exp={exp_y10}"
            );
            let uvi = block as usize * 4;
            let raw_u = u16::from_le_bytes([uv_bytes[uvi], uv_bytes[uvi + 1]]);
            let raw_v = u16::from_le_bytes([uv_bytes[uvi + 2], uv_bytes[uvi + 3]]);
            assert_eq!(raw_u & 0x3F, 0);
            assert_eq!(raw_v & 0x3F, 0);
            assert!((i32::from(raw_u >> 6) - 512).abs() <= 1);
            assert!((i32::from(raw_v >> 6) - 512).abs() <= 1);
            if nits > 1.0 {
                // Compare against the quantized PQ code error relative to the exact 10-bit code center.
                let ref_nits = pq_decode_nits((f64::from(exp_y10) - 64.0) / 876.0);
                let got_nits = pq_decode_nits((f64::from(got_y10) - 64.0) / 876.0);
                let rel_err = (got_nits - ref_nits).abs() / ref_nits;
                assert!(
                    rel_err < 0.005,
                    "{variant:?} nits={nits}: linear rel_err={rel_err:.5} (got={got_y10} exp={exp_y10})"
                );
            }
        }
    }
    if !tested_any {
        eprintln!(
            "skipping p010_bt2020_pq_bit_exact_and_linear_error: no P010 STORAGE variant supported"
        );
    }
}

#[test]
fn hdr_to_sdr_nv12_matches_packed_rgba8_parity() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping hdr_to_sdr_nv12_matches_packed_rgba8_parity: no Vulkan device");
        return;
    };
    let (w, h) = (16_u32, 4_u32);
    let hdr_swatches = [
        [203.0_f32, 203.0, 203.0, 1.0],
        [500.0, 150.0, 50.0, 1.0],
        [20.0, 200.0, 40.0, 1.0],
        [1000.0, 1000.0, 1000.0, 1.0],
    ];
    let mut pixels = vec![[0.0_f32; 4]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            pixels[(y * w + x) as usize] = hdr_swatches[((x / 4) as usize) % hdr_swatches.len()];
        }
    }
    let src_bytes = pack_f16_rgba(&pixels);
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let dst_rgb = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE,
        None,
    );
    let Some(dst_nv12) =
        try_create_planar_image(&dev, &mem, q, pool, w, h, NV12_CAPTURE_FORMAT_INFO, None)
    else {
        eprintln!("skipping hdr_to_sdr_nv12_matches_packed_rgba8_parity: NV12 STORAGE unsupported");
        return;
    };
    let params = base_params(
        [0, 0, w, h],
        FUSED_COLOR_HDR_TO_SDR,
        FUSED_FILTER_NEAREST_1TO1,
        0,
        0,
    );
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Rgba8,
        FusedImageHandles {
            src_image: src.image,
            src_view: src.views[0],
            src_size: (w, h),
            dst_image: dst_rgb.image,
            dst_views: [dst_rgb.views[0], vk::ImageView::null()],
            dst_size: (w, h),
            cursor_view: None,
            external_ownership: false,
        },
        params,
    )
    .expect("HDR->SDR RGBA8");
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Nv12,
        FusedImageHandles {
            src_image: src.image,
            src_view: src.views[0],
            src_size: (w, h),
            dst_image: dst_nv12.image,
            dst_views: [dst_nv12.views[0], dst_nv12.views[1]],
            dst_size: (w, h),
            cursor_view: None,
            external_ownership: false,
        },
        params,
    )
    .expect("HDR->SDR NV12");
    let rgba = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst_rgb.image,
        vk::ImageAspectFlags::COLOR,
        w,
        h,
        4,
    );
    let y_plane = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst_nv12.image,
        vk::ImageAspectFlags::PLANE_0,
        w,
        h,
        1,
    );
    let uv_plane = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst_nv12.image,
        vk::ImageAspectFlags::PLANE_1,
        w / 2,
        h / 2,
        2,
    );
    for px in 0..(w * h) as usize {
        let (ey, eu, ev) = bt709_ref(rgba[px * 4], rgba[px * 4 + 1], rgba[px * 4 + 2], false);
        assert_near_u8(y_plane[px], ey, 1, &format!("HDR->SDR Y px={px}"));
        let x = px as u32 % w;
        let y = px as u32 / w;
        if x.is_multiple_of(2) && y.is_multiple_of(2) {
            let uvi = ((y / 2) * (w / 2) + (x / 2)) as usize * 2;
            assert_near_u8(uv_plane[uvi], eu, 1, &format!("HDR->SDR U ({x},{y})"));
            assert_near_u8(uv_plane[uvi + 1], ev, 1, &format!("HDR->SDR V ({x},{y})"));
        }
    }
}

#[test]
fn area_downscale_2to1_averages_source_checkerboard() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping area_downscale_2to1_averages_source_checkerboard: no Vulkan device");
        return;
    };
    let (sw, sh) = (128_u32, 72_u32);
    let (dw, dh) = (64_u32, 36_u32);
    let mut src_bytes = vec![0_u8; (sw * sh * 4) as usize];
    for y in 0..sh {
        for x in 0..sw {
            let val = if (x + y) % 2 == 0 { 255_u8 } else { 0_u8 };
            let off = ((y * sw + x) * 4) as usize;
            src_bytes[off..off + 4].copy_from_slice(&[val, val, val, 255]);
        }
    }
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        sw,
        sh,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let dst = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        dw,
        dh,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE,
        None,
    );
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Rgba8,
        FusedImageHandles {
            src_image: src.image,
            src_view: src.views[0],
            src_size: (sw, sh),
            dst_image: dst.image,
            dst_views: [dst.views[0], vk::ImageView::null()],
            dst_size: (dw, dh),
            cursor_view: None,
            external_ownership: false,
        },
        base_params(
            [0, 0, sw, sh],
            FUSED_COLOR_PASSTHROUGH,
            FUSED_FILTER_AREA_DOWNSCALE,
            0,
            0,
        ),
    )
    .expect("area downscale");
    let out = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst.image,
        vk::ImageAspectFlags::COLOR,
        dw,
        dh,
        4,
    );
    for y in 2..(dh - 2) {
        for x in 2..(dw - 2) {
            let off = ((y * dw + x) * 4) as usize;
            assert_near_u8(out[off], 128, 12, &format!("downscale avg ({x},{y})"));
        }
    }
}

#[test]
fn rotated_transforms_90_180_270_map_quadrants() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping rotated_transforms_90_180_270_map_quadrants: no Vulkan device");
        return;
    };
    let size = 16_u32;
    let red = [255_u8, 0, 0, 255];
    let green = [0_u8, 255, 0, 255];
    let blue = [0_u8, 0, 255, 255];
    let yellow = [255_u8, 255, 0, 255];
    let mut src_bytes = vec![0_u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let c = match (x < size / 2, y < size / 2) {
                (true, true) => red,
                (false, true) => green,
                (true, false) => blue,
                (false, false) => yellow,
            };
            let off = ((y * size + x) * 4) as usize;
            src_bytes[off..off + 4].copy_from_slice(&c);
        }
    }
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        size,
        size,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let dst = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        size,
        size,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE,
        None,
    );
    // Check sample positions against inverse UV formula in capture_fused.wgsl:
    // transform=1: src=(1-v, u) => TL(0,0) gets src(1,0)=green, TR gets yellow, BL gets red, BR gets blue.
    // transform=2: src=(1-u, 1-v) => TL gets yellow, TR gets blue, BL gets green, BR gets red.
    // transform=3: src=(v, 1-u) => TL gets blue, TR gets red, BL gets yellow, BR gets green.
    for (transform, exp_tl, exp_tr, exp_bl, exp_br) in [
        (1_u32, green, yellow, red, blue),
        (2_u32, yellow, blue, green, red),
        (3_u32, blue, red, yellow, green),
    ] {
        ctx.run_fused_test_dispatch(
            FusedShaderVariant::Rgba8,
            FusedImageHandles {
                src_image: src.image,
                src_view: src.views[0],
                src_size: (size, size),
                dst_image: dst.image,
                dst_views: [dst.views[0], vk::ImageView::null()],
                dst_size: (size, size),
                cursor_view: None,
                external_ownership: false,
            },
            base_params(
                [0, 0, size, size],
                FUSED_COLOR_PASSTHROUGH,
                FUSED_FILTER_NEAREST_1TO1,
                0,
                transform,
            ),
        )
        .expect("rotated dispatch");
        let out = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst.image,
            vk::ImageAspectFlags::COLOR,
            size,
            size,
            4,
        );
        let px = |x: u32, y: u32| -> [u8; 4] {
            let off = ((y * size + x) * 4) as usize;
            [out[off], out[off + 1], out[off + 2], out[off + 3]]
        };
        assert_eq!(px(2, 2), exp_tl, "t={transform} TL");
        assert_eq!(px(13, 2), exp_tr, "t={transform} TR");
        assert_eq!(px(2, 13), exp_bl, "t={transform} BL");
        assert_eq!(px(13, 13), exp_br, "t={transform} BR");
    }
}

#[test]
fn fused_cursor_alpha_over_sdr_and_hdr_parity() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping fused_cursor_alpha_over_sdr_and_hdr_parity: no Vulkan device");
        return;
    };
    let (w, h) = (16_u32, 16_u32);
    let mut sdr_src = vec![0_u8; (w * h * 4) as usize];
    for p in sdr_src.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&[0, 100, 200, 255]);
    }
    let mut cursor_bytes = vec![0_u8; (4 * 4 * 4) as usize];
    for p in cursor_bytes.as_chunks_mut::<4>().0 {
        // Premultiplied ~50% alpha red cursor (128, 0, 0, 128).
        p.copy_from_slice(&[128, 0, 0, 128]);
    }
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&sdr_src),
    );
    let cursor = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        4,
        4,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&cursor_bytes),
    );
    let dst = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE,
        None,
    );

    let mut params = base_params(
        [0, 0, w, h],
        FUSED_COLOR_PASSTHROUGH,
        FUSED_FILTER_NEAREST_1TO1,
        FUSED_FLAG_HAS_CURSOR | FUSED_FLAG_CURSOR_PREMULTIPLIED,
        0,
    );
    params.cursor_rect = [4.0, 4.0, 4.0, 4.0];
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Rgba8,
        FusedImageHandles {
            src_image: src.image,
            src_view: src.views[0],
            src_size: (w, h),
            dst_image: dst.image,
            dst_views: [dst.views[0], vk::ImageView::null()],
            dst_size: (w, h),
            cursor_view: Some(cursor.views[0]),
            external_ownership: false,
        },
        params,
    )
    .expect("SDR cursor dispatch");
    let out = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst.image,
        vk::ImageAspectFlags::COLOR,
        w,
        h,
        4,
    );
    let inside = ((5 * w + 5) * 4) as usize;
    let outside = ((w + 1) * 4) as usize;
    let ca: f64 = 128.0 / 255.0;
    assert_near_u8(out[inside], (128.0_f64).round() as u8, 1, "SDR cursor R");
    assert_near_u8(
        out[inside + 1],
        (100.0_f64 * (1.0 - ca)).round() as u8,
        1,
        "SDR cursor G",
    );
    assert_near_u8(
        out[inside + 2],
        (200.0_f64 * (1.0 - ca)).round() as u8,
        1,
        "SDR cursor B",
    );
    assert_eq!(&out[outside..outside + 4], &[0, 100, 200, 255]);

    // HDR PQ source + SDR cursor blended in linear nits space.
    let bg_pq = pq_encode(203.0) as f32;
    let hdr_pixels = vec![[bg_pq, bg_pq, bg_pq, 1.0]; (w * h) as usize];
    let hdr_src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::SAMPLED,
        Some(&pack_f16_rgba(&hdr_pixels)),
    );
    let hdr_dst = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R16G16B16A16_SFLOAT,
        vk::ImageUsageFlags::STORAGE,
        None,
    );
    let mut hdr_params = base_params(
        [0, 0, w, h],
        FUSED_COLOR_HDR_TO_PQ10,
        FUSED_FILTER_NEAREST_1TO1,
        FUSED_FLAG_SRC_PQ10
            | FUSED_FLAG_HAS_CURSOR
            | FUSED_FLAG_CURSOR_PREMULTIPLIED
            | FUSED_FLAG_CURSOR_SDR_TO_LINEAR,
        0,
    );
    hdr_params.cursor_rect = [4.0, 4.0, 4.0, 4.0];
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Rgba16Float,
        FusedImageHandles {
            src_image: hdr_src.image,
            src_view: hdr_src.views[0],
            src_size: (w, h),
            dst_image: hdr_dst.image,
            dst_views: [hdr_dst.views[0], vk::ImageView::null()],
            dst_size: (w, h),
            cursor_view: Some(cursor.views[0]),
            external_ownership: false,
        },
        hdr_params,
    )
    .expect("HDR cursor dispatch");
    let hdr_out = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        hdr_dst.image,
        vk::ImageAspectFlags::COLOR,
        w,
        h,
        8,
    );
    let r_in = crate::compositor::f16_to_f32(u16::from_le_bytes([
        hdr_out[inside * 2],
        hdr_out[inside * 2 + 1],
    ]));
    let g_in = crate::compositor::f16_to_f32(u16::from_le_bytes([
        hdr_out[inside * 2 + 2],
        hdr_out[inside * 2 + 3],
    ]));
    assert!(
        r_in > g_in + 0.05,
        "HDR cursor R ({r_in}) should exceed G ({g_in}) inside cursor rect"
    );
}

#[test]
fn partial_damage_preserve_leaves_sentinel_pixels_untouched() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!(
            "skipping partial_damage_preserve_leaves_sentinel_pixels_untouched: no Vulkan device"
        );
        return;
    };
    let (w, h) = (16_u32, 16_u32);
    let mut src_bytes = vec![0_u8; (w * h * 4) as usize];
    for p in src_bytes.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&[240, 240, 240, 255]);
    }
    let sentinel_rgba = [0x11_u8, 0x22, 0x33, 0xFF];
    let mut dst_init = vec![0_u8; (w * h * 4) as usize];
    for p in dst_init.as_chunks_mut::<4>().0 {
        p.copy_from_slice(&sentinel_rgba);
    }
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let dst = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE,
        Some(&dst_init),
    );

    let mut params = base_params(
        [0, 0, w, h],
        FUSED_COLOR_PASSTHROUGH,
        FUSED_FILTER_NEAREST_1TO1,
        FUSED_FLAG_PRESERVE_CONTENTS,
        0,
    );
    params.damage_rect = [4, 4, 8, 8];
    params.contents = CaptureTargetContents::Preserve;
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Rgba8,
        FusedImageHandles {
            src_image: src.image,
            src_view: src.views[0],
            src_size: (w, h),
            dst_image: dst.image,
            dst_views: [dst.views[0], vk::ImageView::null()],
            dst_size: (w, h),
            cursor_view: None,
            external_ownership: false,
        },
        params,
    )
    .expect("Preserve RGBA8 dispatch");
    let out = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst.image,
        vk::ImageAspectFlags::COLOR,
        w,
        h,
        4,
    );
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let inside = (4..12).contains(&x) && (4..12).contains(&y);
            let exp = if inside {
                [240, 240, 240, 255]
            } else {
                sentinel_rgba
            };
            assert_eq!(&out[off..off + 4], &exp, "Preserve mismatch at ({x},{y})");
        }
    }

    let y_sent = vec![0xA5_u8; (w * h) as usize];
    let uv_sent = vec![0x5A_u8; ((w / 2) * (h / 2) * 2) as usize];
    if let Some(dst_nv12) = try_create_planar_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        NV12_CAPTURE_FORMAT_INFO,
        Some((&y_sent, &uv_sent)),
    ) {
        ctx.run_fused_test_dispatch(
            FusedShaderVariant::Nv12,
            FusedImageHandles {
                src_image: src.image,
                src_view: src.views[0],
                src_size: (w, h),
                dst_image: dst_nv12.image,
                dst_views: [dst_nv12.views[0], dst_nv12.views[1]],
                dst_size: (w, h),
                cursor_view: None,
                external_ownership: false,
            },
            params,
        )
        .expect("Preserve NV12 dispatch");
        let y_out = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst_nv12.image,
            vk::ImageAspectFlags::PLANE_0,
            w,
            h,
            1,
        );
        let uv_out = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst_nv12.image,
            vk::ImageAspectFlags::PLANE_1,
            w / 2,
            h / 2,
            2,
        );
        let (ey, eu, ev) = bt709_ref(240, 240, 240, false);
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let inside = (4..12).contains(&x) && (4..12).contains(&y);
                if inside {
                    assert_near_u8(y_out[idx], ey, 1, &format!("NV12 Y inside ({x},{y})"));
                } else {
                    assert_eq!(y_out[idx], 0xA5, "NV12 Y sentinel clobbered at ({x},{y})");
                }
            }
        }
        for cy in 0..(h / 2) {
            for cx in 0..(w / 2) {
                let idx = (cy * (w / 2) + cx) as usize * 2;
                let inside = (2..6).contains(&cx) && (2..6).contains(&cy);
                if inside {
                    assert_near_u8(uv_out[idx], eu, 1, "NV12 U inside");
                    assert_near_u8(uv_out[idx + 1], ev, 1, "NV12 V inside");
                } else {
                    assert_eq!(
                        &uv_out[idx..idx + 2],
                        &[0x5A, 0x5A],
                        "NV12 UV sentinel clobbered at ({cx},{cy})"
                    );
                }
            }
        }
    }
}

#[test]
fn odd_dimensions_clamp_edges_defensively() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!("skipping odd_dimensions_clamp_edges_defensively: no Vulkan device");
        return;
    };
    let (w, h) = (15_u32, 13_u32);
    let mut src_bytes = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            src_bytes[off..off + 4].copy_from_slice(&[
                ((x * 16).min(255)) as u8,
                ((y * 18).min(255)) as u8,
                120,
                255,
            ]);
        }
    }
    let (dev, q, _qf, pool, mem) = ctx.device_and_queue_for_test();
    let dev = dev.clone();
    let mem = *mem;
    let src = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::SAMPLED,
        Some(&src_bytes),
    );
    let dst = create_packed_image(
        &dev,
        &mem,
        q,
        pool,
        w,
        h,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE,
        None,
    );
    ctx.run_fused_test_dispatch(
        FusedShaderVariant::Rgba8,
        FusedImageHandles {
            src_image: src.image,
            src_view: src.views[0],
            src_size: (w, h),
            dst_image: dst.image,
            dst_views: [dst.views[0], vk::ImageView::null()],
            dst_size: (w, h),
            cursor_view: None,
            external_ownership: false,
        },
        base_params(
            [0, 0, w, h],
            FUSED_COLOR_PASSTHROUGH,
            FUSED_FILTER_NEAREST_1TO1,
            0,
            0,
        ),
    )
    .expect("odd RGB dispatch");
    let out = readback_aspect(
        &dev,
        &mem,
        q,
        pool,
        dst.image,
        vk::ImageAspectFlags::COLOR,
        w,
        h,
        4,
    );
    assert_eq!(out, src_bytes);

    if let Some(dst_nv12) =
        try_create_planar_image(&dev, &mem, q, pool, 16, 14, NV12_CAPTURE_FORMAT_INFO, None)
    {
        ctx.run_fused_test_dispatch(
            FusedShaderVariant::Nv12,
            FusedImageHandles {
                src_image: src.image,
                src_view: src.views[0],
                src_size: (w, h),
                dst_image: dst_nv12.image,
                dst_views: [dst_nv12.views[0], dst_nv12.views[1]],
                dst_size: (w, h),
                cursor_view: None,
                external_ownership: false,
            },
            base_params(
                [0, 0, w, h],
                FUSED_COLOR_PASSTHROUGH,
                FUSED_FILTER_NEAREST_1TO1,
                0,
                0,
            ),
        )
        .expect("odd NV12 edge clamp dispatch");
        let y_out = readback_aspect(
            &dev,
            &mem,
            q,
            pool,
            dst_nv12.image,
            vk::ImageAspectFlags::PLANE_0,
            16,
            14,
            1,
        );
        let (ey, _, _) = bt709_ref(14 * 16, 12 * 18, 120, false);
        assert_near_u8(y_out[(12 * 16 + 14) as usize], ey, 1, "odd edge Y");
    }
}

#[test]
fn lazy_context_eviction_reset_and_recording_ring_safety() {
    let Some(mut ctx) = init_live_ctx() else {
        eprintln!(
            "skipping lazy_context_eviction_reset_and_recording_ring_safety: no Vulkan device"
        );
        return;
    };
    assert!(!ctx.is_device_lost());
    assert_eq!(ctx.evict_client_buffers(&[ClientBufferId(1)]), 0);
    assert_eq!(ctx.evict_sources(&[42]), 0);
    assert_eq!(ctx.reclaim_completed(), 0);

    match ctx.allocate_recording_ring(
        (64, 64),
        DRM_FORMAT_NV12,
        DRM_FORMAT_MOD_LINEAR,
        DEFAULT_RECORDING_RING_SLOTS,
    ) {
        Ok(mut ring) => {
            assert_eq!(ring.len(), DEFAULT_RECORDING_RING_SLOTS);
            let pinned = ring.next_slot().expect("slot 0");
            assert!(!pinned.has_defined_contents());
            pinned.mark_contents_defined();
            assert!(pinned.has_defined_contents());
            pinned.rollback_contents_defined(false);
            assert!(!pinned.has_defined_contents());
            ring.clear();
            assert!(ring.is_empty());
            drop(pinned);
        }
        Err(err) => {
            eprintln!("skipping planar recording ring DMA-BUF export on this driver: {err}");
        }
    }

    ctx.reset_for_gpu_lost();
    assert!(ctx.is_device_lost());
    assert!(matches!(
        ctx.allocate_recording_ring((64, 64), DRM_FORMAT_NV12, DRM_FORMAT_MOD_LINEAR, 3),
        Err(crate::error::GpuError::DeviceLost)
    ));
}
