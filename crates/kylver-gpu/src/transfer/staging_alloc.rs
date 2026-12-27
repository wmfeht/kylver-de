// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};

use ash::vk;
use tracing::debug;

use super::context::{LinearImageSpec, VulkanTransferContext};
use super::staging::{
    CrossGpuStagingSlot, StagingAllocationSide, StagingSlotParts, align_linear_row_pitch,
    build_linear_staging_plane_layout_with_offset,
};
use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::dmabuf_bridge::{DRM_FORMAT_MOD_LINEAR, ExportedDmabuf};
use crate::error::GpuError;
use crate::format_table::{ClientFormatInfo, fourcc_to_client_format};

const SWAP_RB_VIEW_FORMATS: [vk::Format; 2] = [
    vk::Format::A2R10G10B10_UNORM_PACK32,
    vk::Format::A2B10G10R10_UNORM_PACK32,
];

static NEXT_STAGING_KEY: AtomicU64 = AtomicU64::new(1);

struct SlotGeometry {
    width: u32,
    height: u32,
    format_info: ClientFormatInfo,
    row_pitch: u64,
}

pub(super) fn allocate_staging_slot(
    render_ctx: &VulkanHostContext,
    spec: LinearImageSpec,
    transfer_fallback: Option<&mut VulkanTransferContext>,
) -> Result<CrossGpuStagingSlot, GpuError> {
    let format_info = fourcc_to_client_format(spec.fourcc).ok_or_else(|| {
        GpuError::DmabufExport(format!("unsupported staging fourcc {:#x}", spec.fourcc))
    })?;
    let requested_pitch = align_linear_row_pitch(spec.width, format_info.bytes_per_pixel);
    let geom = SlotGeometry {
        width: spec.width,
        height: spec.height,
        format_info,
        row_pitch: requested_pitch,
    };
    match allocate_render_linear_slot(render_ctx, &geom) {
        Ok(slot) => Ok(slot),
        Err(render_err) => {
            let Some(transfer_ctx) = transfer_fallback else {
                return Err(render_err);
            };
            debug!(
                error = %render_err,
                requested_pitch,
                "render GPU rejected explicit linear row_pitch; falling back to display-side host-visible allocation"
            );
            allocate_display_fallback_slot(render_ctx, transfer_ctx, &geom)
        }
    }
}

fn allocate_render_linear_slot(
    render_ctx: &VulkanHostContext,
    geom: &SlotGeometry,
) -> Result<CrossGpuStagingSlot, GpuError> {
    if !render_ctx.supports_dmabuf_export() {
        return Err(GpuError::DmabufExport(
            "render VulkanHostContext does not support DMA-BUF export".to_owned(),
        ));
    }
    let interop = render_ctx.interop().ok_or_else(|| {
        GpuError::DmabufExport("render Vulkan interop handles unavailable".to_owned())
    })?;
    let vk_image = create_render_explicit_linear_image(interop, geom, geom.row_pitch, 0)?;
    let mut mem_guard = StagingMemoryGuard {
        device: interop.device(),
        memory: None,
    };
    let mut img_guard = StagingImageGuard {
        device: interop.device(),
        image: Some(vk_image),
    };
    let memory = allocate_host_accessible_export_memory(interop, vk_image, &mut mem_guard)?;
    let (stride, offset) = query_linear_stride_and_offset(interop, vk_image, geom)?;
    let fd = export_memory_dmabuf_fd(interop, memory)?;
    let texture = wrap_staging_texture(render_ctx, geom, &mut img_guard, &mut mem_guard)?;
    Ok(finalize_slot(FinalizeSlotInput {
        texture,
        raw_image: vk_image,
        exported: ExportedDmabuf {
            fd,
            width: geom.width,
            height: geom.height,
            stride,
            offset,
            fourcc: geom.format_info.fourcc,
            modifier: DRM_FORMAT_MOD_LINEAR,
        },
        format_info: geom.format_info,
        row_pitch: u64::from(stride),
        allocation_side: StagingAllocationSide::RenderLinear,
        display_owned_linear_id: None,
    }))
}

fn allocate_display_fallback_slot(
    render_ctx: &VulkanHostContext,
    transfer_ctx: &mut VulkanTransferContext,
    geom: &SlotGeometry,
) -> Result<CrossGpuStagingSlot, GpuError> {
    let exported = transfer_ctx.allocate_host_visible_linear_image(LinearImageSpec {
        width: geom.width,
        height: geom.height,
        fourcc: geom.format_info.fourcc,
        row_pitch: geom.row_pitch,
    })?;
    let owned_id = exported.id;
    let res = wrap_display_fallback_in_render(render_ctx, geom, exported);
    if res.is_err() {
        let _ = transfer_ctx.free_host_visible_linear_image(owned_id);
    }
    res
}

fn wrap_display_fallback_in_render(
    render_ctx: &VulkanHostContext,
    geom: &SlotGeometry,
    exported: super::context::ExportedLinearImage,
) -> Result<CrossGpuStagingSlot, GpuError> {
    let interop = render_ctx.interop().ok_or_else(|| {
        GpuError::DmabufImport("render Vulkan interop handles unavailable".to_owned())
    })?;
    let vk_image =
        create_render_explicit_linear_image(interop, geom, exported.row_pitch, exported.offset)?;
    let mut mem_guard = StagingMemoryGuard {
        device: interop.device(),
        memory: None,
    };
    let mut img_guard = StagingImageGuard {
        device: interop.device(),
        image: Some(vk_image),
    };
    import_display_dmabuf_into_render(interop, vk_image, exported.fd.as_fd(), &mut mem_guard)?;
    let texture = wrap_staging_texture(render_ctx, geom, &mut img_guard, &mut mem_guard)?;
    let stride = u32::try_from(exported.row_pitch)
        .map_err(|_| GpuError::DmabufImport("fallback row_pitch overflows u32".to_owned()))?;
    let offset = u32::try_from(exported.offset)
        .map_err(|_| GpuError::DmabufImport("fallback offset overflows u32".to_owned()))?;
    Ok(finalize_slot(FinalizeSlotInput {
        texture,
        raw_image: vk_image,
        exported: ExportedDmabuf {
            fd: exported.fd,
            width: geom.width,
            height: geom.height,
            stride,
            offset,
            fourcc: geom.format_info.fourcc,
            modifier: DRM_FORMAT_MOD_LINEAR,
        },
        format_info: geom.format_info,
        row_pitch: exported.row_pitch,
        allocation_side: StagingAllocationSide::DisplayHostVisible,
        display_owned_linear_id: Some(exported.id),
    }))
}

struct FinalizeSlotInput {
    texture: wgpu::Texture,
    raw_image: vk::Image,
    exported: ExportedDmabuf,
    format_info: ClientFormatInfo,
    row_pitch: u64,
    allocation_side: StagingAllocationSide,
    display_owned_linear_id: Option<u64>,
}

fn finalize_slot(input: FinalizeSlotInput) -> CrossGpuStagingSlot {
    let view = input
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());
    let staging_key = NEXT_STAGING_KEY.fetch_add(1, Ordering::Relaxed);
    CrossGpuStagingSlot::from_parts(StagingSlotParts {
        staging_key,
        view,
        texture: input.texture,
        raw_image: input.raw_image,
        exported: input.exported,
        format_info: input.format_info,
        row_pitch: input.row_pitch,
        allocation_side: input.allocation_side,
        display_owned_linear_id: input.display_owned_linear_id,
    })
}

#[expect(
    unsafe_code,
    reason = "creating an explicit-pitch linear DMA-BUF VkImage requires unsafe ash call"
)]
fn create_render_explicit_linear_image(
    interop: &VulkanInteropHandles,
    geom: &SlotGeometry,
    row_pitch: u64,
    offset: u64,
) -> Result<vk::Image, GpuError> {
    if !interop.has_extension(ash::ext::image_drm_format_modifier::NAME) {
        return Err(GpuError::DmabufExport(
            "render GPU lacks VK_EXT_image_drm_format_modifier for explicit linear pitch"
                .to_owned(),
        ));
    }
    let swaps_rb = geom.format_info.swaps_red_blue();
    let flags = if swaps_rb {
        vk::ImageCreateFlags::MUTABLE_FORMAT
    } else {
        vk::ImageCreateFlags::empty()
    };
    let plane_layouts = [build_linear_staging_plane_layout_with_offset(
        row_pitch, offset,
    )];
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
        .plane_layouts(&plane_layouts);
    let mut format_list =
        vk::ImageFormatListCreateInfo::default().view_formats(&SWAP_RB_VIEW_FORMATS);
    let mut info = vk::ImageCreateInfo::default()
        .flags(flags)
        .image_type(vk::ImageType::TYPE_2D)
        .format(geom.format_info.vk_format)
        .extent(vk::Extent3D {
            width: geom.width,
            height: geom.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem)
        .push_next(&mut mod_info);
    if swaps_rb {
        info = info.push_next(&mut format_list);
    }
    // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are enabled
    // and all chained pNext structs live on the stack across the call.
    unsafe { interop.device().create_image(&info, None) }.map_err(|err| {
        if err == vk::Result::ERROR_DEVICE_LOST {
            GpuError::DeviceLost
        } else {
            GpuError::DmabufExport(format!(
                "vkCreateImage (explicit linear pitch {row_pitch}) failed: {err}"
            ))
        }
    })
}

fn find_host_export_memory_type(
    interop: &VulkanInteropHandles,
    bits: u32,
) -> Result<u32, GpuError> {
    let host_coherent =
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    interop
        .find_memory_type_index(bits, host_coherent)
        .or_else(|| interop.find_memory_type_index(bits, vk::MemoryPropertyFlags::HOST_VISIBLE))
        .or_else(|| interop.find_memory_type_index(bits, vk::MemoryPropertyFlags::DEVICE_LOCAL))
        .or_else(|| interop.find_memory_type_index(bits, vk::MemoryPropertyFlags::empty()))
        .ok_or_else(|| {
            GpuError::DmabufExport("no compatible memory type for linear staging".to_owned())
        })
}

#[expect(
    unsafe_code,
    reason = "allocating host/GTT-accessible exportable memory requires unsafe ash calls"
)]
fn allocate_host_accessible_export_memory(
    interop: &VulkanInteropHandles,
    vk_image: vk::Image,
    memory_guard: &mut StagingMemoryGuard<'_>,
) -> Result<vk::DeviceMemory, GpuError> {
    // SAFETY: `vk_image` is a valid image on `interop.device()`.
    let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };
    let mem_type = find_host_export_memory_type(interop, mem_reqs.memory_type_bits)?;
    let mut export_info = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(vk_image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut export_info)
        .push_next(&mut dedicated);
    // SAFETY: `alloc_info` references stack-pinned valid structs on `interop.device()`.
    let memory = unsafe { interop.device().allocate_memory(&alloc_info, None) }.map_err(|err| {
        if err == vk::Result::ERROR_DEVICE_LOST {
            GpuError::DeviceLost
        } else {
            GpuError::DmabufExport(format!("vkAllocateMemory (staging) failed: {err}"))
        }
    })?;
    memory_guard.memory = Some(memory);
    // SAFETY: `vk_image` and `memory` are valid and compatible on `interop.device()`.
    unsafe { interop.device().bind_image_memory(vk_image, memory, 0) }.map_err(|err| {
        if err == vk::Result::ERROR_DEVICE_LOST {
            GpuError::DeviceLost
        } else {
            GpuError::DmabufExport(format!("vkBindImageMemory (staging) failed: {err}"))
        }
    })?;
    Ok(memory)
}

#[expect(
    unsafe_code,
    reason = "importing display-allocated DMA-BUF fd into render Vulkan context requires unsafe ash calls"
)]
fn import_display_dmabuf_into_render(
    interop: &VulkanInteropHandles,
    vk_image: vk::Image,
    fd: BorrowedFd<'_>,
    memory_guard: &mut StagingMemoryGuard<'_>,
) -> Result<(), GpuError> {
    let ext_mem_fd =
        ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());
    // SAFETY: `vk_image` is valid on `interop.device()`.
    let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: `VK_KHR_external_memory_fd` is enabled and `fd` is borrowed live.
    unsafe {
        ext_mem_fd.get_memory_fd_properties(
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
            fd.as_raw_fd(),
            &mut fd_props,
        )
    }
    .map_err(|err| {
        GpuError::DmabufImport(format!(
            "vkGetMemoryFdPropertiesKHR (staging) failed: {err}"
        ))
    })?;
    let compatible = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
    let mem_type = interop
        .find_memory_type_index(compatible, vk::MemoryPropertyFlags::HOST_VISIBLE)
        .or_else(|| interop.find_memory_type_index(compatible, vk::MemoryPropertyFlags::empty()))
        .ok_or_else(|| {
            GpuError::DmabufImport("no compatible memory type for staging fallback".to_owned())
        })?;
    let dup_fd = rustix::io::fcntl_dupfd_cloexec(fd, 0)
        .map_err(|err| GpuError::DmabufImport(format!("failed to dup fallback fd: {err}")))?;
    let raw_fd = dup_fd.as_raw_fd();
    let mut import_fd = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(raw_fd);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(vk_image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut import_fd)
        .push_next(&mut dedicated);
    // SAFETY: `alloc_info` references valid stack-pinned structs with caller-owned `raw_fd`.
    let memory = unsafe { interop.device().allocate_memory(&alloc_info, None) }.map_err(|err| {
        GpuError::DmabufImport(format!("vkAllocateMemory (staging fallback) failed: {err}"))
    })?;
    let _transferred = dup_fd.into_raw_fd();
    memory_guard.memory = Some(memory);
    // SAFETY: `vk_image` and `memory` are valid and compatible on `interop.device()`.
    unsafe { interop.device().bind_image_memory(vk_image, memory, 0) }.map_err(|err| {
        GpuError::DmabufImport(format!(
            "vkBindImageMemory (staging fallback) failed: {err}"
        ))
    })?;
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "querying staging image subresource layout requires unsafe ash call"
)]
fn query_linear_stride_and_offset(
    interop: &VulkanInteropHandles,
    vk_image: vk::Image,
    geom: &SlotGeometry,
) -> Result<(u32, u32), GpuError> {
    let subresource = vk::ImageSubresource {
        aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
        mip_level: 0,
        array_layer: 0,
    };
    // SAFETY: `vk_image` was created with `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT`.
    let layout = unsafe {
        interop
            .device()
            .get_image_subresource_layout(vk_image, subresource)
    };
    let stride = u32::try_from(layout.row_pitch)
        .map_err(|_| GpuError::DmabufExport("staging row_pitch overflows u32".to_owned()))?;
    let offset = u32::try_from(layout.offset)
        .map_err(|_| GpuError::DmabufExport("staging offset overflows u32".to_owned()))?;
    let min_stride = geom.width.saturating_mul(geom.format_info.bytes_per_pixel);
    if stride < min_stride {
        return Err(GpuError::DmabufExport(format!(
            "staging stride {stride} smaller than minimum {min_stride}"
        )));
    }
    Ok((stride, offset))
}

#[expect(
    unsafe_code,
    reason = "exporting staging DMA-BUF fd requires unsafe ash call"
)]
fn export_memory_dmabuf_fd(
    interop: &VulkanInteropHandles,
    memory: vk::DeviceMemory,
) -> Result<OwnedFd, GpuError> {
    let ext_mem_fd =
        ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());
    let info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    // SAFETY: `VK_KHR_external_memory_fd` is enabled and `memory` is DMA-BUF exportable.
    let raw_fd = unsafe { ext_mem_fd.get_memory_fd(&info) }.map_err(|err| {
        GpuError::DmabufExport(format!("vkGetMemoryFdKHR (staging) failed: {err}"))
    })?;
    if raw_fd < 0 {
        return Err(GpuError::DmabufExport(format!(
            "vkGetMemoryFdKHR (staging) returned invalid fd {raw_fd}"
        )));
    }
    // SAFETY: `raw_fd` is a freshly exported non-negative caller-owned DMA-BUF FD.
    Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

#[expect(
    unsafe_code,
    reason = "wrapping staging VkImage into wgpu::Texture requires unsafe wgpu-hal calls"
)]
fn wrap_staging_texture(
    render_ctx: &VulkanHostContext,
    geom: &SlotGeometry,
    image_guard: &mut StagingImageGuard<'_>,
    memory_guard: &mut StagingMemoryGuard<'_>,
) -> Result<wgpu::Texture, GpuError> {
    let extent = wgpu::Extent3d {
        width: geom.width,
        height: geom.height,
        depth_or_array_layers: 1,
    };
    let hal_desc = wgpu_hal::TextureDescriptor {
        label: Some("kylver-cross-gpu-staging"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: geom.format_info.wgpu_format,
        usage: wgpu::TextureUses::COLOR_TARGET | wgpu::TextureUses::COPY_SRC,
        memory_flags: wgpu_hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("kylver-cross-gpu-staging"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: geom.format_info.wgpu_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    // SAFETY: `render_ctx.device()` is live and backed by Vulkan.
    let hal_device =
        unsafe { render_ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
            GpuError::DmabufExport("render wgpu device is not backed by Vulkan".to_owned())
        })?;
    let owned_image = image_guard.image.take().expect("live image guard");
    let owned_memory = memory_guard.memory.take().expect("live memory guard");
    // SAFETY: `owned_image` and `owned_memory` belong to this exact Vulkan device and match
    // `hal_desc`; ownership transfers completely to `wgpu-hal`.
    let hal_texture = unsafe {
        hal_device.texture_from_raw(
            owned_image,
            &hal_desc,
            None,
            wgpu_hal::vulkan::TextureMemory::Dedicated(owned_memory),
        )
    };
    drop(hal_device);
    // SAFETY: `hal_texture` matches `wgpu_desc` and starts in `UNINITIALIZED` (`UNDEFINED`).
    Ok(unsafe {
        render_ctx
            .device()
            .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                hal_texture,
                &wgpu_desc,
                wgpu::TextureUses::UNINITIALIZED,
            )
    })
}

struct StagingImageGuard<'a> {
    device: &'a ash::Device,
    image: Option<vk::Image>,
}

impl Drop for StagingImageGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "destroying a staging VkImage on error unwind requires unsafe ash call"
    )]
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            // SAFETY: `image` was created on `self.device` and not handed to `wgpu-hal`.
            unsafe { self.device.destroy_image(image, None) };
        }
    }
}

struct StagingMemoryGuard<'a> {
    device: &'a ash::Device,
    memory: Option<vk::DeviceMemory>,
}

impl Drop for StagingMemoryGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "freeing staging VkDeviceMemory on error unwind requires unsafe ash call"
    )]
    fn drop(&mut self) {
        if let Some(memory) = self.memory.take() {
            // SAFETY: `StagingImageGuard` drops after this guard so bound image is destroyed first.
            unsafe { self.device.free_memory(memory, None) };
        }
    }
}
