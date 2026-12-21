// SPDX-License-Identifier: MIT

//! Import a validated scanout descriptor and hand ownership to wgpu-hal.
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
use std::sync::atomic::AtomicBool;

use super::{
    ClientFormatInfo, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPlaneDesc, GpuError,
    MAX_DMABUF_PLANES, ScanoutDmabufDesc, ScanoutModifierCaps, ScanoutSlot, VulkanHostContext,
    VulkanInteropHandles, validate_scanout_modifier_props,
};
use crate::device::{decode_amd_modifier, describe_drm_modifier};
use ash::vk;
use tracing::{info, warn};

const SWAP_RB_VIEW_FORMATS: [vk::Format; 2] = [
    vk::Format::A2R10G10B10_UNORM_PACK32,
    vk::Format::A2B10G10R10_UNORM_PACK32,
];

const SWAP_RB_ONLY_COLOR_CAPS: ScanoutModifierCaps = ScanoutModifierCaps {
    supports_sampled: false,
    supports_transfer_src: false,
};

fn fallback_tilings(modifier: u64) -> &'static [vk::ImageTiling] {
    if modifier == DRM_FORMAT_MOD_LINEAR {
        &[vk::ImageTiling::LINEAR]
    } else {
        &[vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR]
    }
}

pub(super) fn swap_rb_tiling_supports_color_attachment(
    a2r_props: &vk::FormatProperties,
    a2b_props: &vk::FormatProperties,
    tiling: vk::ImageTiling,
) -> bool {
    let features = |props: &vk::FormatProperties| match tiling {
        vk::ImageTiling::LINEAR => props.linear_tiling_features,
        _ => props.optimal_tiling_features,
    };
    features(a2r_props).contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT)
        && features(a2b_props).contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT)
}

#[expect(
    unsafe_code,
    reason = "querying fallback tiling format features requires unsafe vkGetPhysicalDeviceFormatProperties"
)]
fn resolve_fallback_tilings(
    interop: &VulkanInteropHandles,
    modifier: u64,
    swaps_red_blue: bool,
) -> Result<Vec<vk::ImageTiling>, GpuError> {
    let candidates = fallback_tilings(modifier);
    if !swaps_red_blue {
        return Ok(candidates.to_vec());
    }
    let instance = interop.instance();
    let physical_device = interop.physical_device();
    // SAFETY: `instance` and `physical_device` are valid Vulkan handles.
    let a2r_props = unsafe {
        instance.get_physical_device_format_properties(
            physical_device,
            vk::Format::A2R10G10B10_UNORM_PACK32,
        )
    };
    // SAFETY: `instance` and `physical_device` are valid Vulkan handles.
    let a2b_props = unsafe {
        instance.get_physical_device_format_properties(
            physical_device,
            vk::Format::A2B10G10R10_UNORM_PACK32,
        )
    };
    let supported: Vec<vk::ImageTiling> = candidates
        .iter()
        .copied()
        .filter(|&tiling| swap_rb_tiling_supports_color_attachment(&a2r_props, &a2b_props, tiling))
        .collect();
    if supported.is_empty() {
        return Err(GpuError::ScanoutTarget(
            "fallback tiling does not support VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT on both A2R10G10B10_UNORM_PACK32 and A2B10G10R10_UNORM_PACK32"
                .to_owned(),
        ));
    }
    Ok(supported)
}

/// Determines whether multi-plane DMA-BUF descriptors reference distinct underlying kernel
/// DMA-BUF objects (requiring `VK_IMAGE_CREATE_DISJOINT_BIT` and per-plane memory binds).
fn planes_are_disjoint(planes: &[DmabufPlaneDesc<'_>]) -> Result<bool, GpuError> {
    if planes.len() <= 1 {
        return Ok(false);
    }

    let first_stat = rustix::fs::fstat(planes[0].fd).map_err(|err| {
        GpuError::ScanoutTarget(format!("fstat failed on scanout DMA-BUF plane 0: {err}"))
    })?;
    let first_id = (first_stat.st_dev, first_stat.st_ino);

    for (idx, plane) in planes.iter().enumerate().skip(1) {
        if plane.fd.as_raw_fd() == planes[0].fd.as_raw_fd() {
            continue;
        }
        let stat = rustix::fs::fstat(plane.fd).map_err(|err| {
            GpuError::ScanoutTarget(format!(
                "fstat failed on scanout DMA-BUF plane {idx}: {err}"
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
            "scanout DMA-BUF plane index {other} exceeds maximum supported plane count ({MAX_DMABUF_PLANES})"
        ))),
    }
}

#[expect(
    unsafe_code,
    reason = "querying VkDrmFormatModifierPropertiesListEXT requires unsafe vkGetPhysicalDeviceFormatProperties2"
)]
fn query_and_validate_scanout_modifier(
    interop: &VulkanInteropHandles,
    vk_format: vk::Format,
    desc: &ScanoutDmabufDesc<'_>,
    is_disjoint: bool,
) -> Result<ScanoutModifierCaps, GpuError> {
    let count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `VK_EXT_image_drm_format_modifier` is enabled (which guarantees Vulkan >= 1.1 on
        // this context) and `mod_list` outlives `format_props`.
        unsafe {
            interop.instance().get_physical_device_format_properties2(
                interop.physical_device(),
                vk_format,
                &mut format_props,
            );
        }
        usize::try_from(mod_list.drm_format_modifier_count).unwrap_or(0)
    };

    if count == 0 {
        return Err(GpuError::ScanoutTarget(format!(
            "driver reports zero supported DRM format modifiers for {vk_format:?}"
        )));
    }

    let mut raw_props = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let actual_count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut raw_props);
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `raw_props` has initialized length `count` and stays live and unmoved while
        // mutably borrowed by `mod_list` across the call; `mod_list` outlives `format_props`.
        unsafe {
            interop.instance().get_physical_device_format_properties2(
                interop.physical_device(),
                vk_format,
                &mut format_props,
            );
        }
        usize::try_from(mod_list.drm_format_modifier_count)
            .unwrap_or(0)
            .min(raw_props.len())
    };

    validate_scanout_modifier_props(
        desc.modifier,
        desc.planes.len(),
        is_disjoint,
        &raw_props[..actual_count],
    )
}

fn import_interop(ctx: &VulkanHostContext) -> Result<&VulkanInteropHandles, GpuError> {
    if !ctx.supports_dmabuf_export() {
        return Err(GpuError::ScanoutTarget(
            "active VulkanHostContext does not support Linux DMA-BUF external memory".to_owned(),
        ));
    }
    let interop = ctx.interop().ok_or_else(|| {
        GpuError::ScanoutTarget("Vulkan interop handles are unavailable".to_owned())
    })?;
    if !interop.has_extension(ash::khr::external_memory_fd::NAME)
        || !interop.has_extension(ash::ext::external_memory_dma_buf::NAME)
    {
        return Err(GpuError::ScanoutTarget(
            "required VK_KHR_external_memory_fd / VK_EXT_external_memory_dma_buf extensions are not enabled"
                .to_owned(),
        ));
    }

    Ok(interop)
}

fn validate_implicit_layout(desc: &ScanoutDmabufDesc<'_>) -> Result<(), GpuError> {
    if desc.planes.len() > 1 {
        return Err(GpuError::ScanoutTarget(format!(
            "multi-plane scanout DMA-BUF ({} planes) requires VK_EXT_image_drm_format_modifier and a valid modifier",
            desc.planes.len()
        )));
    }
    if desc.planes[0].offset != 0 {
        return Err(GpuError::ScanoutTarget(format!(
            "non-zero scanout DMA-BUF plane 0 offset ({}) requires VK_EXT_image_drm_format_modifier",
            desc.planes[0].offset
        )));
    }
    Ok(())
}

struct ImagePlan<'a> {
    interop: &'a VulkanInteropHandles,
    desc: &'a ScanoutDmabufDesc<'a>,
    format_info: ClientFormatInfo,
    use_drm_modifier: bool,
    is_disjoint: bool,
    modifier_caps: ScanoutModifierCaps,
    fallback_tilings: Vec<vk::ImageTiling>,
}

impl<'a> ImagePlan<'a> {
    fn new(
        ctx: &'a VulkanHostContext,
        desc: &'a ScanoutDmabufDesc<'a>,
        format_info: ClientFormatInfo,
    ) -> Result<Self, GpuError> {
        let interop = import_interop(ctx)?;
        let use_drm_modifier = ctx.capabilities().supports_drm_format_modifier
            && desc.modifier != DRM_FORMAT_MOD_INVALID;
        let swaps_red_blue = format_info.swaps_red_blue();
        let (is_disjoint, modifier_caps, fallback_tilings) = if use_drm_modifier {
            let disjoint = planes_are_disjoint(desc.planes)?;
            let mut caps = query_and_validate_scanout_modifier(
                interop,
                format_info.vk_format,
                desc,
                disjoint,
            )?;
            if swaps_red_blue {
                let _ = query_and_validate_scanout_modifier(
                    interop,
                    vk::Format::A2B10G10R10_UNORM_PACK32,
                    desc,
                    disjoint,
                )?;
                // `XR30`/`AR30` scanout slots are strictly written by `HdrOutputEncodePass` and
                // never sampled or copied, preventing `VUID-VkImageViewCreateInfo-usage-02274`.
                caps = SWAP_RB_ONLY_COLOR_CAPS;
            }
            (disjoint, caps, Vec::new())
        } else {
            validate_implicit_layout(desc)?;
            let tilings = resolve_fallback_tilings(interop, desc.modifier, swaps_red_blue)?;
            let caps = if swaps_red_blue {
                SWAP_RB_ONLY_COLOR_CAPS
            } else {
                ScanoutModifierCaps {
                    supports_sampled: true,
                    supports_transfer_src: true,
                }
            };
            (false, caps, tilings)
        };
        Ok(Self {
            interop,
            desc,
            format_info,
            use_drm_modifier,
            is_disjoint,
            modifier_caps,
            fallback_tilings,
        })
    }
}

pub(super) fn import_scanout_slot(
    ctx: &VulkanHostContext,
    slot_key: u64,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
) -> Result<ScanoutSlot, GpuError> {
    let plan = ImagePlan::new(ctx, desc, format_info)?;
    let interop = plan.interop;
    let (vk_image, supports_sampling, supports_copy_src) = plan.create_scanout_vk_image()?;
    // Declare `memory_guard` BEFORE `image_guard` so on any error unwind `image_guard` destroys
    // `VkImage` before `memory_guard` frees any bound `VkDeviceMemory` (Vulkan spec order).
    let mut memory_guard = VkMemoryListGuard::new(interop.device());
    let mut image_guard = VkImageGuard::new(interop.device(), vk_image);

    let importer = MemoryImporter::new(ctx, interop);
    if plan.is_disjoint {
        importer.allocate_planes(vk_image, desc, &mut memory_guard)?;
        importer.bind_planes(vk_image, &memory_guard)?;
    } else {
        importer.bind_dedicated(vk_image, desc, &mut memory_guard)?;
    }
    let descriptors = texture_descriptors(desc, format_info, supports_copy_src, supports_sampling);
    let texture = importer.wrap_texture(&mut image_guard, &mut memory_guard, &descriptors)?;
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    let amd_info = decode_amd_modifier(desc.modifier);
    if amd_info.is_some_and(|i| i.is_pipe_aligned_non_displayable()) {
        warn!(target: "kylver_gpu::scanout_target",
            slot_key,
            modifier_desc = %describe_drm_modifier(desc.modifier),
            "scanout slot uses pipe-aligned AMD DCC modifier without retile bit"
        );
    }
    info!(target: "kylver_gpu::scanout_target",
        slot_key,
        width = desc.width,
        height = desc.height,
        fourcc = ?format_info.fourcc_bytes(),
        modifier = format_args!("{:#x}", desc.modifier),
        modifier_desc = %describe_drm_modifier(desc.modifier),
        amd_dcc = amd_info.is_some_and(|i| i.dcc),
        amd_dcc_retile = amd_info.is_some_and(|i| i.dcc_retile),
        amd_dcc_pipe_align = amd_info.is_some_and(|i| i.dcc_pipe_align),
        planes = desc.planes.len(),
        disjoint = plan.is_disjoint,
        use_drm_modifier = plan.use_drm_modifier,
        supports_sampling,
        supports_copy_src,
        "imported GBM scanout DMA-BUF slot into renderable wgpu::Texture"
    );

    Ok(ScanoutSlot {
        view,
        texture,
        slot_key,
        width: desc.width,
        height: desc.height,
        format_info,
        modifier: desc.modifier,
        raw_image: vk_image,
        supports_sampling,
        supports_copy_src,
        swaps_red_blue: format_info.swaps_red_blue(),
        generation: 0,
        contents_defined: AtomicBool::new(false),
    })
}

struct TextureDescriptors {
    hal: wgpu_hal::TextureDescriptor<'static>,
    wgpu: wgpu::TextureDescriptor<'static>,
}

fn texture_descriptors(
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    supports_copy_src: bool,
    supports_sampling: bool,
) -> TextureDescriptors {
    let extent = wgpu::Extent3d {
        width: desc.width,
        height: desc.height,
        depth_or_array_layers: 1,
    };

    let mut hal_usage = wgpu::TextureUses::COLOR_TARGET;
    let mut wgpu_usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if supports_copy_src {
        hal_usage |= wgpu::TextureUses::COPY_SRC;
        wgpu_usage |= wgpu::TextureUsages::COPY_SRC;
    }
    if supports_sampling {
        hal_usage |= wgpu::TextureUses::RESOURCE;
        wgpu_usage |= wgpu::TextureUsages::TEXTURE_BINDING;
    }

    let hal_desc = wgpu_hal::TextureDescriptor {
        label: Some("kylver-drm-scanout-slot"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format_info.wgpu_format,
        usage: hal_usage,
        memory_flags: wgpu_hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("kylver-drm-scanout-slot"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format_info.wgpu_format,
        usage: wgpu_usage,
        view_formats: &[],
    };

    TextureDescriptors {
        hal: hal_desc,
        wgpu: wgpu_desc,
    }
}

struct MemoryImporter<'a> {
    ctx: &'a VulkanHostContext,
    interop: &'a VulkanInteropHandles,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
}

impl<'a> MemoryImporter<'a> {
    fn new(ctx: &'a VulkanHostContext, interop: &'a VulkanInteropHandles) -> Self {
        let ext_mem_fd =
            ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());
        Self {
            ctx,
            interop,
            ext_mem_fd,
        }
    }

    #[expect(
        unsafe_code,
        reason = "querying DMA-BUF FD memory properties and importing an external FD into VkDeviceMemory require unsafe ash calls"
    )]
    fn allocate_scanout_dmabuf_memory(
        &self,
        plane_fd: BorrowedFd<'_>,
        mem_reqs: vk::MemoryRequirements,
        dedicated_image: Option<vk::Image>,
    ) -> Result<vk::DeviceMemory, GpuError> {
        let interop = self.interop;
        let ext_mem_fd = &self.ext_mem_fd;
        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: `VK_KHR_external_memory_fd` and `VK_EXT_external_memory_dma_buf` are enabled on
        // `interop.device()` and `plane_fd` is a valid borrowed file descriptor for the duration of
        // this call.
        unsafe {
            ext_mem_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                plane_fd.as_raw_fd(),
                &mut fd_props,
            )
        }
        .map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::ScanoutTarget(format!("vkGetMemoryFdPropertiesKHR failed: {err}"))
            }
        })?;

        let compatible_bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
        let memory_type_index = interop
        .find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| {
            interop.find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::empty())
        })
        .ok_or_else(|| {
            GpuError::ScanoutTarget(format!(
                "no compatible Vulkan memory type for scanout image bits {:#x} & dmabuf fd bits {:#x}",
                mem_reqs.memory_type_bits, fd_props.memory_type_bits
            ))
        })?;

        // Duplicate the caller's FD before passing it to `vkAllocateMemory`: Vulkan takes ownership of
        // the FD only on success; on failure `dup_fd` drops and closes cleanly without leaking.
        let dup_fd = rustix::io::fcntl_dupfd_cloexec(plane_fd, 0).map_err(|err| {
            GpuError::ScanoutTarget(format!("failed to dup scanout DMA-BUF fd: {err}"))
        })?;
        let raw_fd = dup_fd.as_raw_fd();

        let mut import_fd_info = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(raw_fd);
        let mut dedicated_info =
            dedicated_image.map(|image| vk::MemoryDedicatedAllocateInfo::default().image(image));

        let mut alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(mem_reqs.size)
            .memory_type_index(memory_type_index)
            .push_next(&mut import_fd_info);
        if let Some(ref mut dedicated) = dedicated_info {
            alloc_info = alloc_info.push_next(dedicated);
        }

        // SAFETY: `alloc_info` references stack-pinned valid `ImportMemoryFdInfoKHR` (with valid owned
        // `raw_fd`) and optional `MemoryDedicatedAllocateInfo` on `interop.device()`.
        let vk_memory =
            unsafe { interop.device().allocate_memory(&alloc_info, None) }.map_err(|err| {
                if err == vk::Result::ERROR_DEVICE_LOST {
                    GpuError::DeviceLost
                } else {
                    GpuError::ScanoutTarget(format!(
                        "vkAllocateMemory (scanout import) failed: {err}"
                    ))
                }
            })?;

        // Vulkan now owns `raw_fd`; release Rust's `OwnedFd` without closing it.
        let _transferred_fd = dup_fd.into_raw_fd();

        Ok(vk_memory)
    }
}

#[expect(
    unsafe_code,
    reason = "importing a GBM scanout DMA-BUF into Vulkan external memory and wrapping it as a renderable wgpu::Texture requires unsafe ash and wgpu-hal calls"
)]
impl MemoryImporter<'_> {
    fn allocate_planes(
        &self,
        vk_image: vk::Image,
        desc: &ScanoutDmabufDesc<'_>,
        memory_guard: &mut VkMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let interop = self.interop;
        for (plane_idx, plane) in desc.planes.iter().enumerate() {
            let plane_aspect = memory_plane_aspect(plane_idx)?;
            let mut plane_req_info =
                vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(plane_aspect);
            let req_info2 = vk::ImageMemoryRequirementsInfo2::default()
                .image(vk_image)
                .push_next(&mut plane_req_info);
            let mut mem_reqs2 = vk::MemoryRequirements2::default();
            // SAFETY: `vk_image` was created with `VK_IMAGE_CREATE_DISJOINT_BIT` and
            // `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` on Vulkan >= 1.1; `plane_req_info`
            // outlives `req_info2`.
            unsafe {
                interop
                    .device()
                    .get_image_memory_requirements2(&req_info2, &mut mem_reqs2);
            }

            // Per Vulkan spec `VUID-VkMemoryDedicatedAllocateInfo-image-01797`, disjoint images
            // must NOT chain `VkMemoryDedicatedAllocateInfo::image`.
            let vk_memory =
                self.allocate_scanout_dmabuf_memory(plane.fd, mem_reqs2.memory_requirements, None)?;
            memory_guard.push(vk_memory);
        }

        Ok(())
    }

    fn bind_planes(
        &self,
        vk_image: vk::Image,
        memory_guard: &VkMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let interop = self.interop;
        let mut bind_plane_infos = [
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        ];
        let bind_infos: Vec<vk::BindImageMemoryInfo<'_>> = memory_guard
            .memories()
            .iter()
            .zip(bind_plane_infos.iter_mut())
            .map(|(&memory, plane_info)| {
                vk::BindImageMemoryInfo::default()
                    .image(vk_image)
                    .memory(memory)
                    .memory_offset(0)
                    .push_next(plane_info)
            })
            .collect();

        // SAFETY: `vk_image` is a valid disjoint image on `interop.device()`, each plane memory
        // matches its plane requirements, and `bind_plane_infos` outlives `bind_infos`.
        unsafe { interop.device().bind_image_memory2(&bind_infos) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::ScanoutTarget(format!("vkBindImageMemory2 (disjoint) failed: {err}"))
            }
        })?;
        Ok(())
    }

    fn bind_dedicated(
        &self,
        vk_image: vk::Image,
        desc: &ScanoutDmabufDesc<'_>,
        memory_guard: &mut VkMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let interop = self.interop;
        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let vk_memory =
            self.allocate_scanout_dmabuf_memory(desc.planes[0].fd, mem_reqs, Some(vk_image))?;
        memory_guard.push(vk_memory);

        // SAFETY: `vk_image` and `vk_memory` are valid handles on `interop.device()`, allocated
        // for `mem_reqs` with a compatible memory type index and `memoryOffset == 0`.
        unsafe { interop.device().bind_image_memory(vk_image, vk_memory, 0) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::ScanoutTarget(format!("vkBindImageMemory failed: {err}"))
            }
        })?;
        Ok(())
    }

    fn texture_memory(
        &self,
        owned_image: vk::Image,
        owned_memories: Vec<vk::DeviceMemory>,
    ) -> (
        Option<wgpu_hal::DropCallback>,
        wgpu_hal::vulkan::TextureMemory,
    ) {
        if owned_memories.len() == 1 {
            (
                None,
                wgpu_hal::vulkan::TextureMemory::Dedicated(owned_memories[0]),
            )
        } else {
            let drop_device = self.interop.device().clone();
            let callback: wgpu_hal::DropCallback = Box::new(move || {
                // SAFETY: `wgpu-hal` invokes `DropCallback` only after all GPU commands referencing
                // `owned_image` have completed. Destroy the image before freeing bound plane memories.
                unsafe { drop_device.destroy_image(owned_image, None) };
                for memory in owned_memories {
                    // SAFETY: `owned_image` was just destroyed and `memory` was bound exclusively to
                    // it on `drop_device`.
                    unsafe { drop_device.free_memory(memory, None) };
                }
            });
            (Some(callback), wgpu_hal::vulkan::TextureMemory::External)
        }
    }

    fn wrap_texture(
        &self,
        image_guard: &mut VkImageGuard<'_>,
        memory_guard: &mut VkMemoryListGuard<'_>,
        descriptors: &TextureDescriptors,
    ) -> Result<wgpu::Texture, GpuError> {
        let ctx = self.ctx;
        // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
        // underlying `wgpu_hal::vulkan::Device`.
        let hal_device_guard = unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| {
                GpuError::ScanoutTarget("wgpu device is not backed by wgpu-hal Vulkan".to_owned())
            })?;

        // Disarm RAII guards strictly after `as_hal` succeeds: subsequent ownership transfer to
        // `wgpu-hal` is infallible.
        let owned_image = image_guard.disarm();
        let owned_memories = memory_guard.disarm();

        let (drop_callback, texture_memory) = self.texture_memory(owned_image, owned_memories);
        // SAFETY:
        // - `owned_image` and its bound memory were created on this exact Vulkan device with format
        //   and usages compatible with `hal_desc`.
        // - Either `TextureMemory::Dedicated` (with `drop_callback = None`) or `TextureMemory::External`
        //   (with a `DropCallback` freeing image + all plane memories) hands complete lifecycle
        //   ownership to `wgpu-hal::vulkan::Device::destroy_texture`.
        let hal_texture = unsafe {
            hal_device_guard.texture_from_raw(
                owned_image,
                &descriptors.hal,
                drop_callback,
                texture_memory,
            )
        };
        drop(hal_device_guard);

        // SAFETY: `hal_texture` was constructed on `ctx.device()` with `hal_desc` matching
        // `wgpu_desc`. Callers submit `encode_scanout_acquire` before rendering (transitioning to
        // `COLOR_ATTACHMENT_OPTIMAL`, matching `TextureUses::COLOR_TARGET`) and `encode_scanout_release`
        // afterward for DRM/KMS scanout handoff.
        let texture = unsafe {
            ctx.device()
                .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                    hal_texture,
                    &descriptors.wgpu,
                    wgpu::TextureUses::COLOR_TARGET,
                )
        };
        Ok(texture)
    }
}

type UsageAttempt = (vk::ImageUsageFlags, bool, bool);
// Attempt full usages first (`COLOR_ATTACHMENT | TRANSFER_SRC | SAMPLED`), falling back
// cleanly if the driver rejects `SAMPLED` or `TRANSFER_SRC` on a scanout modifier.
fn usage_attempts(modifier_caps: ScanoutModifierCaps) -> Vec<UsageAttempt> {
    let mut list = Vec::with_capacity(3);
    if modifier_caps.supports_sampled && modifier_caps.supports_transfer_src {
        list.push((
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::SAMPLED,
            true,
            true,
        ));
    }
    if modifier_caps.supports_transfer_src {
        list.push((
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            false,
            true,
        ));
    }
    if modifier_caps.supports_sampled && !modifier_caps.supports_transfer_src {
        list.push((
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            true,
            false,
        ));
    }
    list.push((vk::ImageUsageFlags::COLOR_ATTACHMENT, false, false));
    list
}

impl ImagePlan<'_> {
    /// Creates a renderable `VkImage` (`COLOR_ATTACHMENT` + optional `TRANSFER_SRC` + optional
    /// `SAMPLED`) configured for external DMA-BUF memory import.
    ///
    /// Returns `(vk_image, supports_sampling, supports_copy_src)`.
    fn create_scanout_vk_image(&self) -> Result<(vk::Image, bool, bool), GpuError> {
        let attempts = usage_attempts(self.modifier_caps);
        if self.use_drm_modifier {
            self.create_with_modifier(&attempts)
        } else {
            self.create_fallback(&attempts)
        }
    }

    fn image_info(
        &self,
        tiling: vk::ImageTiling,
        usage: vk::ImageUsageFlags,
    ) -> vk::ImageCreateInfo<'_> {
        let desc = self.desc;
        let mut base_flags = vk::ImageCreateFlags::empty();
        if self.is_disjoint {
            base_flags |= vk::ImageCreateFlags::DISJOINT;
        }
        if self.format_info.swaps_red_blue() {
            base_flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
        }
        let extent = vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        };

        vk::ImageCreateInfo::default()
            .flags(base_flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(self.format_info.vk_format)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(tiling)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
    }
}

#[expect(
    unsafe_code,
    reason = "creating a renderable DMA-BUF VkImage and checking linear subresource layout require unsafe ash calls"
)]
impl ImagePlan<'_> {
    fn create_with_modifier(
        &self,
        usage_attempts: &[UsageAttempt],
    ) -> Result<(vk::Image, bool, bool), GpuError> {
        let desc = self.desc;
        let interop = self.interop;
        let mut plane_layouts = [vk::SubresourceLayout::default(); MAX_DMABUF_PLANES];
        for (slot, plane) in plane_layouts.iter_mut().zip(desc.planes.iter()) {
            slot.offset = u64::from(plane.offset);
            slot.row_pitch = u64::from(plane.stride);
            slot.size = 0;
            slot.array_pitch = 0;
            slot.depth_pitch = 0;
        }
        let active_layouts = &plane_layouts[..desc.planes.len()];

        let mut last_err = None;
        for &(usage, sampled, copy_src) in usage_attempts {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(desc.modifier)
                .plane_layouts(active_layouts);
            let mut format_list;
            let mut create_info = self
                .image_info(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT, usage)
                .push_next(&mut ext_mem_info)
                .push_next(&mut drm_mod_info);
            if self.format_info.swaps_red_blue() {
                format_list =
                    vk::ImageFormatListCreateInfo::default().view_formats(&SWAP_RB_VIEW_FORMATS);
                create_info = create_info.push_next(&mut format_list);
            }

            // SAFETY: `VK_EXT_image_drm_format_modifier` (which guarantees Vulkan >= 1.2 or
            // `VK_KHR_image_format_list`) and `VK_EXT_external_memory_dma_buf` are enabled on
            // `interop.device()`, and all `pNext` structs live on the stack across the call.
            match unsafe { interop.device().create_image(&create_info, None) } {
                Ok(image) => return Ok((image, sampled, copy_src)),
                Err(vk::Result::ERROR_DEVICE_LOST) => return Err(GpuError::DeviceLost),
                Err(err) => {
                    warn!(target: "kylver_gpu::scanout_target",
                        ?usage,
                        modifier = format_args!("{:#x}", desc.modifier),
                        error = %err,
                        "vkCreateImage (scanout DRM_FORMAT_MODIFIER_EXT) failed for usage; trying narrower fallback"
                    );
                    last_err = Some(err);
                }
            }
        }

        Err(GpuError::ScanoutTarget(format!(
            "vkCreateImage (scanout DRM_FORMAT_MODIFIER_EXT {:#x}) failed: {}",
            desc.modifier,
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )))
    }

    fn create_fallback(
        &self,
        usage_attempts: &[UsageAttempt],
    ) -> Result<(vk::Image, bool, bool), GpuError> {
        let interop = self.interop;
        // Intentionally omit `VkImageFormatListCreateInfo` on the fallback path (matching
        // `client_import/dmabuf.rs`) so Vulkan 1.1 drivers lacking `VK_KHR_image_format_list`
        // never violate `VUID-VkImageCreateInfo-pNext-pNext`.
        let mut last_err = None;
        for &tiling in &self.fallback_tilings {
            for &(usage, sampled, copy_src) in usage_attempts {
                let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                    .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                let create_info = self.image_info(tiling, usage).push_next(&mut ext_mem_info);

                // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
                // `ext_mem_info` lives on the stack across the call.
                match unsafe { interop.device().create_image(&create_info, None) } {
                    Ok(image) => {
                        let image = self.check_layout(image, tiling)?;
                        return Ok((image, sampled, copy_src));
                    }
                    Err(vk::Result::ERROR_DEVICE_LOST) => return Err(GpuError::DeviceLost),
                    Err(err) => last_err = Some(err),
                }
            }
        }

        Err(GpuError::ScanoutTarget(format!(
            "vkCreateImage (scanout fallback tiling) failed: {}",
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )))
    }

    fn check_layout(
        &self,
        image: vk::Image,
        tiling: vk::ImageTiling,
    ) -> Result<vk::Image, GpuError> {
        if tiling != vk::ImageTiling::LINEAR {
            return Ok(image);
        }
        let interop = self.interop;
        let desc = self.desc;
        let mut guard = VkImageGuard::new(interop.device(), image);
        let subresource = vk::ImageSubresource {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            array_layer: 0,
        };
        // SAFETY: `image` is a valid `VK_IMAGE_TILING_LINEAR` color image on
        // `interop.device()`.
        let layout = unsafe {
            interop
                .device()
                .get_image_subresource_layout(image, subresource)
        };
        if layout.offset != 0 || layout.row_pitch != u64::from(desc.planes[0].stride) {
            return Err(GpuError::ScanoutTarget(format!(
                "linear scanout fallback layout mismatch: driver expects offset={}, row_pitch={}, GBM supplied offset={}, stride={}",
                layout.offset, layout.row_pitch, desc.planes[0].offset, desc.planes[0].stride
            )));
        }
        Ok(guard.disarm())
    }
}

/// RAII cleanup guard destroying a `VkImage` unless disarmed upon ownership transfer to `wgpu-hal`.
struct VkImageGuard<'a> {
    device: &'a ash::Device,
    image: Option<vk::Image>,
}

impl<'a> VkImageGuard<'a> {
    const fn new(device: &'a ash::Device, image: vk::Image) -> Self {
        Self {
            device,
            image: Some(image),
        }
    }

    fn disarm(&mut self) -> vk::Image {
        self.image
            .take()
            .expect("VkImageGuard must only be disarmed once")
    }
}

impl Drop for VkImageGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "destroying a VkImage on scanout import error unwind requires unsafe ash::Device::destroy_image"
    )]
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            // SAFETY: `image` was created on `self.device`, was never transferred to `wgpu-hal`,
            // and is not referenced by any submitted command buffer.
            unsafe { self.device.destroy_image(image, None) };
        }
    }
}

/// RAII cleanup guard freeing one or more imported `VkDeviceMemory` allocations unless disarmed
/// upon ownership transfer to `wgpu-hal`.
struct VkMemoryListGuard<'a> {
    device: &'a ash::Device,
    memories: Vec<vk::DeviceMemory>,
}

impl<'a> VkMemoryListGuard<'a> {
    const fn new(device: &'a ash::Device) -> Self {
        Self {
            device,
            memories: Vec::new(),
        }
    }

    fn push(&mut self, memory: vk::DeviceMemory) {
        self.memories.push(memory);
    }

    fn memories(&self) -> &[vk::DeviceMemory] {
        &self.memories
    }

    fn disarm(&mut self) -> Vec<vk::DeviceMemory> {
        std::mem::take(&mut self.memories)
    }
}

impl Drop for VkMemoryListGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "freeing VkDeviceMemory on scanout import error unwind requires unsafe ash::Device::free_memory"
    )]
    fn drop(&mut self) {
        for memory in self.memories.drain(..) {
            // SAFETY: `memory` was allocated on `self.device`, was never transferred to
            // `wgpu-hal`, and `VkImageGuard` (declared after this guard) has already destroyed any
            // bound image.
            unsafe { self.device.free_memory(memory, None) };
        }
    }
}
