// SPDX-License-Identifier: MIT

use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};

use ash::vk;

use super::context::{
    ExportedLinearImage, ImportedScanoutImage, LinearImageSpec, TransferDmabufDesc,
    VulkanTransferContext,
};
use super::staging::build_linear_staging_plane_layout;
use crate::client_import::MAX_DMABUF_PLANES;
use crate::dmabuf_bridge::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;
use crate::format_table::fourcc_to_client_format;

#[expect(
    unsafe_code,
    reason = "destroying a VkImage and bound VkDeviceMemory requires unsafe ash calls"
)]
pub(super) fn destroy_image_and_memories(
    device: &ash::Device,
    image: vk::Image,
    memories: impl IntoIterator<Item = vk::DeviceMemory>,
) {
    // SAFETY: Callers drain queue (or mark device lost) and destroy image before freeing memory.
    unsafe { device.destroy_image(image, None) };
    for memory in memories {
        // SAFETY: `image` was destroyed above and `memory` was exclusively bound to it.
        unsafe { device.free_memory(memory, None) };
    }
}

pub(super) struct DmabufImportParams<'a> {
    pub(super) desc: &'a TransferDmabufDesc<'a>,
    pub(super) usage: vk::ImageUsageFlags,
    pub(super) label: &'static str,
}

fn select_import_tiling(supports_drm_modifier: bool, modifier: u64) -> vk::ImageTiling {
    if supports_drm_modifier && modifier != DRM_FORMAT_MOD_INVALID {
        vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
    } else if modifier == DRM_FORMAT_MOD_LINEAR {
        vk::ImageTiling::LINEAR
    } else {
        vk::ImageTiling::OPTIMAL
    }
}

fn dmabuf_buffer_id(fd: BorrowedFd<'_>) -> Option<(u64, u64)> {
    rustix::fs::fstat(fd).ok().map(|s| (s.st_dev, s.st_ino))
}

pub(super) fn dmabuf_plane_ids(
    planes: &[crate::client_import::DmabufPlaneDesc<'_>],
) -> [Option<(u64, u64)>; MAX_DMABUF_PLANES] {
    let mut ids = [None; MAX_DMABUF_PLANES];
    for (slot, plane) in ids.iter_mut().zip(planes.iter()) {
        *slot = dmabuf_buffer_id(plane.fd);
    }
    ids
}

fn planes_are_disjoint(
    planes: &[crate::client_import::DmabufPlaneDesc<'_>],
) -> Result<bool, GpuError> {
    if planes.len() <= 1 {
        return Ok(false);
    }
    let first_stat = rustix::fs::fstat(planes[0].fd).map_err(|err| {
        GpuError::ScanoutTarget(format!("fstat failed on transfer DMA-BUF plane 0: {err}"))
    })?;
    let first_id = (first_stat.st_dev, first_stat.st_ino);
    for (idx, plane) in planes.iter().enumerate().skip(1) {
        if plane.fd.as_raw_fd() == planes[0].fd.as_raw_fd() {
            continue;
        }
        let stat = rustix::fs::fstat(plane.fd).map_err(|err| {
            GpuError::ScanoutTarget(format!(
                "fstat failed on transfer DMA-BUF plane {idx}: {err}"
            ))
        })?;
        if (stat.st_dev, stat.st_ino) != first_id {
            return Ok(true);
        }
    }
    Ok(false)
}

fn memory_plane_aspect(plane_idx: usize) -> Result<vk::ImageAspectFlags, GpuError> {
    match plane_idx {
        0 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        1 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
        2 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
        3 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        other => Err(GpuError::ScanoutTarget(format!(
            "transfer DMA-BUF plane index {other} exceeds max ({MAX_DMABUF_PLANES})"
        ))),
    }
}

struct ValidatedImportSpec {
    vk_format: vk::Format,
    tiling: vk::ImageTiling,
    disjoint: bool,
}

fn validate_dmabuf_import(
    ctx: &VulkanTransferContext,
    params: &DmabufImportParams<'_>,
) -> Result<ValidatedImportSpec, GpuError> {
    let desc = params.desc;
    let format_info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::ScanoutTarget(format!(
            "unsupported {} fourcc {:#x}",
            params.label, desc.fourcc
        ))
    })?;
    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::ScanoutTarget(format!(
            "invalid {} plane count {}",
            params.label,
            desc.planes.len()
        )));
    }
    let disjoint = planes_are_disjoint(desc.planes)?;
    let tiling = select_import_tiling(ctx.supports_drm_modifier(), desc.modifier);
    let disjoint_supported =
        tiling == vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT && ctx.supports_disjoint_multiplane();
    if disjoint && !disjoint_supported {
        return Err(GpuError::ScanoutTarget(format!(
            "disjoint multi-plane {} DMA-BUF requires Vulkan >= 1.1 and VK_EXT_image_drm_format_modifier",
            params.label
        )));
    }
    Ok(ValidatedImportSpec {
        vk_format: format_info.vk_format,
        tiling,
        disjoint,
    })
}

#[expect(
    unsafe_code,
    reason = "creating a DMA-BUF import VkImage requires unsafe ash call"
)]
fn create_import_image(
    ctx: &VulkanTransferContext,
    params: &DmabufImportParams<'_>,
    spec: &ValidatedImportSpec,
) -> Result<vk::Image, GpuError> {
    let desc = params.desc;
    let plane_layouts = build_plane_layouts(desc);
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(desc.modifier)
        .plane_layouts(&plane_layouts[..desc.planes.len()]);
    let flags = if spec.disjoint {
        vk::ImageCreateFlags::DISJOINT
    } else {
        vk::ImageCreateFlags::empty()
    };
    let mut create_info = base_image_info(desc, spec.vk_format, spec.tiling, params.usage)
        .flags(flags)
        .push_next(&mut ext_mem);
    if spec.tiling == vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT {
        create_info = create_info.push_next(&mut mod_info);
    }
    // SAFETY: `ctx.device()` is valid and all pNext structs outlive the call.
    unsafe { ctx.device().create_image(&create_info, None) }
        .map_err(|err| ctx.map_vk_err("vkCreateImage (transfer import)", err))
}

pub(super) fn import_dmabuf_image(
    ctx: &VulkanTransferContext,
    params: DmabufImportParams<'_>,
    plane_ids: [Option<(u64, u64)>; MAX_DMABUF_PLANES],
) -> Result<ImportedScanoutImage, GpuError> {
    let spec = validate_dmabuf_import(ctx, &params)?;
    let image = create_import_image(ctx, &params, &spec)?;
    let memories = if spec.disjoint {
        import_and_bind_disjoint_planes(ctx, image, params.desc)
    } else {
        import_and_bind_single_plane(ctx, image, params.desc.planes[0].fd)
    };
    let memories = match memories {
        Ok(mems) => mems,
        Err((allocated, err)) => {
            destroy_image_and_memories(ctx.device(), image, allocated);
            return Err(err);
        }
    };
    Ok(ImportedScanoutImage {
        image,
        memories,
        width: params.desc.width,
        height: params.desc.height,
        fourcc: params.desc.fourcc,
        modifier: params.desc.modifier,
        plane_ids,
        plane_count: params.desc.planes.len(),
        initialized: false,
    })
}

#[expect(
    unsafe_code,
    reason = "binding single-plane DMA-BUF memory requires unsafe ash calls"
)]
fn import_and_bind_single_plane(
    ctx: &VulkanTransferContext,
    image: vk::Image,
    plane_fd: BorrowedFd<'_>,
) -> Result<Vec<vk::DeviceMemory>, (Vec<vk::DeviceMemory>, GpuError)> {
    let device = ctx.device();
    // SAFETY: `image` is a valid image on `device`.
    let mem_reqs = unsafe { device.get_image_memory_requirements(image) };
    let memory = import_dmabuf_fd_memory(ctx, plane_fd, mem_reqs, Some(image))
        .map_err(|err| (Vec::new(), err))?;
    // SAFETY: `image` and `memory` are valid and compatible on `device`.
    if let Err(err) = unsafe { device.bind_image_memory(image, memory, 0) } {
        return Err((
            vec![memory],
            ctx.map_vk_err("vkBindImageMemory (transfer import)", err),
        ));
    }
    Ok(vec![memory])
}

#[expect(
    unsafe_code,
    reason = "querying per-plane requirements and binding disjoint multi-plane DMA-BUFs require unsafe ash calls"
)]
fn import_and_bind_disjoint_planes(
    ctx: &VulkanTransferContext,
    image: vk::Image,
    desc: &TransferDmabufDesc<'_>,
) -> Result<Vec<vk::DeviceMemory>, (Vec<vk::DeviceMemory>, GpuError)> {
    let device = ctx.device();
    let mut memories = Vec::with_capacity(desc.planes.len());
    for (idx, plane) in desc.planes.iter().enumerate() {
        let aspect = memory_plane_aspect(idx).map_err(|err| (memories.clone(), err))?;
        let mut plane_req_info =
            vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(aspect);
        let req_info2 = vk::ImageMemoryRequirementsInfo2::default()
            .image(image)
            .push_next(&mut plane_req_info);
        let mut mem_reqs2 = vk::MemoryRequirements2::default();
        // SAFETY: `image` is a valid disjoint modifier image on Vulkan >= 1.1.
        unsafe { device.get_image_memory_requirements2(&req_info2, &mut mem_reqs2) };
        // Per VUID-VkMemoryDedicatedAllocateInfo-image-01797, omit dedicated image for disjoint planes.
        let mem = import_dmabuf_fd_memory(ctx, plane.fd, mem_reqs2.memory_requirements, None)
            .map_err(|err| (memories.clone(), err))?;
        memories.push(mem);
    }
    let mut plane_infos = [
        vk::BindImagePlaneMemoryInfo::default()
            .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        vk::BindImagePlaneMemoryInfo::default()
            .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
        vk::BindImagePlaneMemoryInfo::default()
            .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
        vk::BindImagePlaneMemoryInfo::default()
            .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
    ];
    let bind_infos: Vec<vk::BindImageMemoryInfo<'_>> = memories
        .iter()
        .zip(plane_infos.iter_mut())
        .map(|(&memory, plane_info)| {
            vk::BindImageMemoryInfo::default()
                .image(image)
                .memory(memory)
                .memory_offset(0)
                .push_next(plane_info)
        })
        .collect();
    // SAFETY: `image` is valid disjoint image and each plane memory matches its plane requirements.
    if let Err(err) = unsafe { device.bind_image_memory2(&bind_infos) } {
        return Err((
            memories,
            ctx.map_vk_err("vkBindImageMemory2 (disjoint transfer import)", err),
        ));
    }
    Ok(memories)
}

fn build_plane_layouts(
    desc: &TransferDmabufDesc<'_>,
) -> [vk::SubresourceLayout; MAX_DMABUF_PLANES] {
    let mut plane_layouts = [vk::SubresourceLayout::default(); MAX_DMABUF_PLANES];
    for (slot, plane) in plane_layouts.iter_mut().zip(desc.planes.iter()) {
        slot.offset = u64::from(plane.offset);
        slot.row_pitch = u64::from(plane.stride);
        slot.size = 0;
    }
    plane_layouts
}

fn base_image_info(
    desc: &TransferDmabufDesc<'_>,
    vk_format: vk::Format,
    tiling: vk::ImageTiling,
    usage: vk::ImageUsageFlags,
) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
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
        .tiling(tiling)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
}

#[expect(
    unsafe_code,
    reason = "importing a DMA-BUF fd into VkDeviceMemory requires unsafe ash calls"
)]
fn import_dmabuf_fd_memory(
    ctx: &VulkanTransferContext,
    plane_fd: BorrowedFd<'_>,
    mem_reqs: vk::MemoryRequirements,
    dedicated_image: Option<vk::Image>,
) -> Result<vk::DeviceMemory, GpuError> {
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: `VK_KHR_external_memory_fd` is enabled and `plane_fd` is valid for this call.
    unsafe {
        ctx.ext_mem_fd().get_memory_fd_properties(
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
            plane_fd.as_raw_fd(),
            &mut fd_props,
        )
    }
    .map_err(|err| ctx.map_vk_err("vkGetMemoryFdPropertiesKHR (transfer)", err))?;
    let compatible = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
    let mem_type = ctx
        .find_memory_type_index(compatible, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| ctx.find_memory_type_index(compatible, vk::MemoryPropertyFlags::empty()))
        .ok_or_else(|| {
            GpuError::ScanoutTarget(format!(
                "no compatible memory type for transfer DMA-BUF import (img={:#x}, fd={:#x})",
                mem_reqs.memory_type_bits, fd_props.memory_type_bits
            ))
        })?;
    let dup_fd = rustix::io::fcntl_dupfd_cloexec(plane_fd, 0).map_err(|err| {
        GpuError::ScanoutTarget(format!("failed to dup transfer DMA-BUF fd: {err}"))
    })?;
    let raw_fd = dup_fd.as_raw_fd();
    let mut import_fd = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(raw_fd);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default();
    let mut alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut import_fd);
    if let Some(image) = dedicated_image {
        dedicated = dedicated.image(image);
        alloc_info = alloc_info.push_next(&mut dedicated);
    }
    // SAFETY: `alloc_info` references stack-pinned valid structs with caller-owned `raw_fd`.
    let memory = unsafe { ctx.device().allocate_memory(&alloc_info, None) }
        .map_err(|err| ctx.map_vk_err("vkAllocateMemory (transfer import)", err))?;
    let _transferred = dup_fd.into_raw_fd();
    Ok(memory)
}

#[expect(
    unsafe_code,
    reason = "allocating a host-visible linear DMA-BUF exportable image on the display GPU requires unsafe ash calls"
)]
pub(super) fn allocate_exported_linear_image_with_usage(
    ctx: &VulkanTransferContext,
    spec: LinearImageSpec,
    id: u64,
    usage: vk::ImageUsageFlags,
) -> Result<(ExportedLinearImage, vk::Image, vk::DeviceMemory), GpuError> {
    let format_info = fourcc_to_client_format(spec.fourcc).ok_or_else(|| {
        GpuError::DmabufExport(format!("unsupported staging fourcc {:#x}", spec.fourcc))
    })?;
    let plane_layouts = [build_linear_staging_plane_layout(spec.row_pitch)];
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
        .plane_layouts(&plane_layouts);
    let tiling = if ctx.supports_drm_modifier() {
        vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
    } else {
        vk::ImageTiling::LINEAR
    };
    let desc = TransferDmabufDesc {
        width: spec.width,
        height: spec.height,
        fourcc: spec.fourcc,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[],
    };
    let mut info =
        base_image_info(&desc, format_info.vk_format, tiling, usage).push_next(&mut ext_mem);
    if tiling == vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT {
        info = info.push_next(&mut mod_info);
    }
    let device = ctx.device();
    // SAFETY: Extensions are verified enabled and pNext structs live on the stack.
    let image = unsafe { device.create_image(&info, None) }
        .map_err(|err| ctx.map_vk_err("vkCreateImage (D host-visible linear staging)", err))?;
    let (memory, fd, actual_pitch, offset) =
        match bind_export_host_visible_memory(ctx, image, spec.row_pitch) {
            Ok(res) => res,
            Err((maybe_memory, err)) => {
                destroy_image_and_memories(device, image, maybe_memory);
                return Err(err);
            }
        };
    Ok((
        ExportedLinearImage {
            id,
            fd,
            width: spec.width,
            height: spec.height,
            fourcc: spec.fourcc,
            modifier: DRM_FORMAT_MOD_LINEAR,
            row_pitch: actual_pitch,
            offset,
        },
        image,
        memory,
    ))
}

pub(super) fn allocate_exported_linear_image(
    ctx: &VulkanTransferContext,
    spec: LinearImageSpec,
    id: u64,
) -> Result<(ExportedLinearImage, vk::Image, vk::DeviceMemory), GpuError> {
    allocate_exported_linear_image_with_usage(
        ctx,
        spec,
        id,
        vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::COLOR_ATTACHMENT,
    )
}

fn find_host_visible_memory_type(ctx: &VulkanTransferContext, bits: u32) -> Result<u32, GpuError> {
    ctx.find_memory_type_index(
        bits,
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
    )
    .or_else(|| ctx.find_memory_type_index(bits, vk::MemoryPropertyFlags::HOST_VISIBLE))
    .or_else(|| ctx.find_memory_type_index(bits, vk::MemoryPropertyFlags::empty()))
    .ok_or_else(|| {
        GpuError::DmabufExport("no host-visible memory type for linear staging".to_owned())
    })
}

type BindExportResult =
    Result<(vk::DeviceMemory, OwnedFd, u64, u64), (Option<vk::DeviceMemory>, GpuError)>;

#[expect(
    unsafe_code,
    reason = "allocating and exporting host-visible DMA-BUF memory requires unsafe ash calls"
)]
fn bind_export_host_visible_memory(
    ctx: &VulkanTransferContext,
    image: vk::Image,
    requested_pitch: u64,
) -> BindExportResult {
    let device = ctx.device();
    // SAFETY: `image` is a valid image on `device`.
    let mem_reqs = unsafe { device.get_image_memory_requirements(image) };
    let mem_type =
        find_host_visible_memory_type(ctx, mem_reqs.memory_type_bits).map_err(|err| (None, err))?;
    let mut export_info = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut export_info)
        .push_next(&mut dedicated);
    // SAFETY: `alloc_info` references stack-pinned valid structs on `device`.
    let memory = unsafe { device.allocate_memory(&alloc_info, None) }.map_err(|err| {
        (
            None,
            ctx.map_vk_err("vkAllocateMemory (D linear staging)", err),
        )
    })?;
    // SAFETY: `image` and `memory` are valid and compatible on `device`.
    if let Err(err) = unsafe { device.bind_image_memory(image, memory, 0) } {
        return Err((
            Some(memory),
            ctx.map_vk_err("vkBindImageMemory (D linear staging)", err),
        ));
    }
    let fd = export_memory_fd(ctx, memory).map_err(|err| (Some(memory), err))?;
    let (actual_pitch, offset) = query_exported_linear_layout(ctx, image, requested_pitch);
    Ok((memory, fd, actual_pitch, offset))
}

#[expect(
    unsafe_code,
    reason = "exporting DMA-BUF fd from VkDeviceMemory requires unsafe ash call"
)]
fn export_memory_fd(
    ctx: &VulkanTransferContext,
    memory: vk::DeviceMemory,
) -> Result<OwnedFd, GpuError> {
    let get_fd_info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    // SAFETY: `VK_KHR_external_memory_fd` is enabled and `memory` is DMA-BUF exportable.
    let raw_fd = unsafe { ctx.ext_mem_fd().get_memory_fd(&get_fd_info) }
        .map_err(|err| ctx.map_vk_err("vkGetMemoryFdKHR (D linear staging)", err))?;
    if raw_fd < 0 {
        return Err(GpuError::DmabufExport(format!(
            "vkGetMemoryFdKHR returned invalid fd {raw_fd}"
        )));
    }
    // SAFETY: `raw_fd` is a freshly exported non-negative caller-owned DMA-BUF FD.
    Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

#[expect(
    unsafe_code,
    reason = "querying exported linear subresource layout requires unsafe ash call"
)]
fn query_exported_linear_layout(
    ctx: &VulkanTransferContext,
    image: vk::Image,
    requested_pitch: u64,
) -> (u64, u64) {
    let aspect = if ctx.supports_drm_modifier() {
        vk::ImageAspectFlags::MEMORY_PLANE_0_EXT
    } else {
        vk::ImageAspectFlags::COLOR
    };
    // SAFETY: `image` is valid linear/modifier image on `device`.
    let layout = unsafe {
        ctx.device().get_image_subresource_layout(
            image,
            vk::ImageSubresource {
                aspect_mask: aspect,
                mip_level: 0,
                array_layer: 0,
            },
        )
    };
    let pitch = if layout.row_pitch > 0 {
        layout.row_pitch
    } else {
        requested_pitch
    };
    (pitch, layout.offset)
}
