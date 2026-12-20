// SPDX-License-Identifier: MIT

use super::*;

/// Imports a client Linux DMA-BUF into `ctx` via `VK_EXT_external_memory_dma_buf` +
/// `VK_KHR_external_memory_fd` (and `VK_EXT_image_drm_format_modifier` when supported and
/// `modifier != DRM_FORMAT_MOD_INVALID`) and wraps it as a `wgpu::Texture`.
pub(super) fn import_dmabuf_texture(
    ctx: &VulkanHostContext,
    desc: &ClientDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    generation: u64,
) -> Result<ImportedClientTexture, GpuError> {
    let interop = import_interop(ctx)?;
    let use_drm_modifier =
        ctx.capabilities().supports_drm_format_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    let is_disjoint = validate_layout(interop, desc, format_info, use_drm_modifier)?;
    let image = SampledImage {
        interop,
        desc,
        format_info,
        is_disjoint,
    };
    let vk_image = image.create(use_drm_modifier)?;

    // Declare `memory_guard` BEFORE `image_guard` so on any error unwind `image_guard` destroys
    // `VkImage` before `memory_guard` frees any bound `VkDeviceMemory` (Vulkan spec order).
    let mut memory_guard = VkMemoryListGuard::new(interop.device());
    let mut image_guard = VkImageGuard::new(interop.device(), vk_image);

    image.bind(vk_image, &mut memory_guard)?;
    let (owned_image, texture) = image.wrap(ctx, &mut image_guard, &mut memory_guard)?;
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    debug!(
        width = desc.width,
        height = desc.height,
        fourcc = ?format_info.fourcc_bytes(),
        modifier = format_args!("{:#x}", desc.modifier),
        planes = desc.planes.len(),
        disjoint = is_disjoint,
        use_drm_modifier,
        "imported client Linux DMA-BUF into wgpu::Texture"
    );

    Ok(ImportedClientTexture {
        view,
        texture,
        width: desc.width,
        height: desc.height,
        format: format_info,
        is_dmabuf: true,
        raw_image: Some(owned_image),
        generation,
        upload_revision: 1,
    })
}

fn import_interop(ctx: &VulkanHostContext) -> Result<&VulkanInteropHandles, GpuError> {
    if !ctx.supports_dmabuf_export() {
        return Err(GpuError::DmabufImport(
            "active VulkanHostContext does not support Linux DMA-BUF external memory".to_owned(),
        ));
    }
    let interop = ctx.interop().ok_or_else(|| {
        GpuError::DmabufImport("Vulkan interop handles are unavailable".to_owned())
    })?;
    if !interop.has_extension(ash::khr::external_memory_fd::NAME)
        || !interop.has_extension(ash::ext::external_memory_dma_buf::NAME)
    {
        return Err(GpuError::DmabufImport(
            "required VK_KHR_external_memory_fd / VK_EXT_external_memory_dma_buf extensions are not enabled"
                .to_owned(),
        ));
    }
    Ok(interop)
}

fn validate_layout(
    interop: &VulkanInteropHandles,
    desc: &ClientDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    use_drm_modifier: bool,
) -> Result<bool, GpuError> {
    if !use_drm_modifier {
        if desc.planes.len() > 1 {
            return Err(GpuError::DmabufImport(format!(
                "multi-plane DMA-BUF ({} planes) requires VK_EXT_image_drm_format_modifier and a valid modifier",
                desc.planes.len()
            )));
        }
        // Per Vulkan spec `VUID-vkBindImageMemory-memory-01509`, dedicated external-memory binds
        // require `memoryOffset == 0`. Non-zero plane offsets require explicit DRM modifier plane
        // layouts via `VK_EXT_image_drm_format_modifier`.
        if desc.planes[0].offset != 0 {
            return Err(GpuError::DmabufImport(format!(
                "non-zero DMA-BUF plane 0 offset ({}) requires VK_EXT_image_drm_format_modifier",
                desc.planes[0].offset
            )));
        }
        return Ok(false);
    }
    let is_disjoint = planes_are_disjoint(desc.planes)?;
    query_and_validate_drm_modifier(interop, format_info.vk_format, desc, is_disjoint)?;
    Ok(is_disjoint)
}

/// Determines whether multi-plane DMA-BUF descriptors reference distinct underlying kernel
/// DMA-BUF objects (requiring `VK_IMAGE_CREATE_DISJOINT_BIT` and per-plane memory binds).
pub(super) fn planes_are_disjoint(planes: &[DmabufPlaneDesc<'_>]) -> Result<bool, GpuError> {
    if planes.len() <= 1 {
        return Ok(false);
    }

    let first_stat = rustix::fs::fstat(planes[0].fd)
        .map_err(|err| GpuError::DmabufImport(format!("fstat failed on DMA-BUF plane 0: {err}")))?;
    let first_id = (first_stat.st_dev, first_stat.st_ino);

    for (idx, plane) in planes.iter().enumerate().skip(1) {
        if plane.fd.as_raw_fd() == planes[0].fd.as_raw_fd() {
            continue;
        }
        let stat = rustix::fs::fstat(plane.fd).map_err(|err| {
            GpuError::DmabufImport(format!("fstat failed on DMA-BUF plane {idx}: {err}"))
        })?;
        if (stat.st_dev, stat.st_ino) != first_id {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Maps a DMA-BUF plane index (`0..=3`) to its `VK_EXT_image_drm_format_modifier` memory plane
/// aspect flag.
fn memory_plane_aspect(plane_idx: usize) -> Result<vk::ImageAspectFlags, GpuError> {
    match plane_idx {
        0 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        1 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
        2 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
        3 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        other => Err(GpuError::DmabufImport(format!(
            "DMA-BUF plane index {other} exceeds maximum supported plane count ({MAX_DMABUF_PLANES})"
        ))),
    }
}

/// Validates a requested `(modifier, plane_count, is_disjoint)` tuple against driver-reported
/// `VkDrmFormatModifierPropertiesEXT` entries for a Vulkan format.
pub(super) fn validate_drm_modifier_props(
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
    props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Result<(), GpuError> {
    let entry = props
        .iter()
        .find(|prop| prop.drm_format_modifier == modifier)
        .ok_or_else(|| {
            GpuError::DmabufImport(format!(
                "DRM format modifier {modifier:#x} is not supported by the active Vulkan driver"
            ))
        })?;

    let features = entry.drm_format_modifier_tiling_features;
    if !features.contains(required_sample_features()) {
        return Err(GpuError::DmabufImport(format!(
            "DRM format modifier {modifier:#x} does not support both VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT and VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT"
        )));
    }

    let expected_planes = usize::try_from(entry.drm_format_modifier_plane_count).unwrap_or(0);
    if plane_count != expected_planes {
        return Err(GpuError::DmabufImport(format!(
            "DMA-BUF plane count {plane_count} does not match driver drmFormatModifierPlaneCount {expected_planes} for modifier {modifier:#x}"
        )));
    }

    if is_disjoint && !features.contains(vk::FormatFeatureFlags::DISJOINT) {
        return Err(GpuError::DmabufImport(format!(
            "disjoint DMA-BUF planes requested for modifier {modifier:#x}, but driver lacks VK_FORMAT_FEATURE_DISJOINT_BIT"
        )));
    }

    Ok(())
}

/// Queries `vkGetPhysicalDeviceFormatProperties2` + `VkDrmFormatModifierPropertiesListEXT` for
/// `vk_format` and verifies that `modifier`, `plane_count`, and `is_disjoint` are supported by the
/// active Vulkan physical device before calling `vkCreateImage`.
#[expect(
    unsafe_code,
    reason = "querying VkDrmFormatModifierPropertiesListEXT requires unsafe vkGetPhysicalDeviceFormatProperties2"
)]
fn query_and_validate_drm_modifier(
    interop: &VulkanInteropHandles,
    vk_format: vk::Format,
    desc: &ClientDmabufDesc<'_>,
    is_disjoint: bool,
) -> Result<(), GpuError> {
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
        return Err(GpuError::DmabufImport(format!(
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

    validate_drm_modifier_props(
        desc.modifier,
        desc.planes.len(),
        is_disjoint,
        &raw_props[..actual_count],
    )
}

struct SampledImage<'a> {
    interop: &'a VulkanInteropHandles,
    desc: &'a ClientDmabufDesc<'a>,
    format_info: ClientFormatInfo,
    is_disjoint: bool,
}

impl SampledImage<'_> {
    /// Creates a sampled-only `VkImage` configured for external DMA-BUF memory import.
    ///
    /// On the `VK_IMAGE_TILING_LINEAR` fallback path, also verifies via `vkGetImageSubresourceLayout`
    /// that the driver's linear `row_pitch` matches `desc.planes[0].stride` and `offset == 0` so
    /// stride-mismatched linear buffers are rejected cleanly instead of rendering skewed pixels.
    fn create(&self, use_drm_modifier: bool) -> Result<vk::Image, GpuError> {
        let Self {
            desc,
            format_info,
            is_disjoint,
            ..
        } = *self;
        let mut base_flags = vk::ImageCreateFlags::empty();
        if is_disjoint {
            base_flags |= vk::ImageCreateFlags::DISJOINT;
        }
        if format_info.swaps_red_blue() {
            base_flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
        }

        let extent = vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        };

        let info = vk::ImageCreateInfo::default()
            .flags(base_flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format_info.vk_format)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        if use_drm_modifier {
            self.with_modifier(info)
        } else {
            self.fallback(info)
        }
    }

    #[expect(
        unsafe_code,
        reason = "creating a DMA-BUF importable VkImage requires unsafe ash calls"
    )]
    fn with_modifier(&self, info: vk::ImageCreateInfo<'_>) -> Result<vk::Image, GpuError> {
        let Self {
            interop,
            desc,
            format_info,
            ..
        } = *self;
        let mut plane_layouts = [vk::SubresourceLayout::default(); MAX_DMABUF_PLANES];
        for (slot, plane) in plane_layouts.iter_mut().zip(desc.planes.iter()) {
            slot.offset = u64::from(plane.offset);
            slot.row_pitch = u64::from(plane.stride);
            slot.size = 0;
            slot.array_pitch = 0;
            slot.depth_pitch = 0;
        }
        let active_layouts = &plane_layouts[..desc.planes.len()];
        let view_formats = [format_info.vk_format, vk::Format::A2B10G10R10_UNORM_PACK32];

        let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(desc.modifier)
            .plane_layouts(active_layouts);
        let mut format_list = vk::ImageFormatListCreateInfo::default().view_formats(&view_formats);

        let mut create_info = info
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .push_next(&mut ext_mem_info)
            .push_next(&mut drm_mod_info);
        if format_info.swaps_red_blue() {
            create_info = create_info.push_next(&mut format_list);
        }

        // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are
        // enabled on `interop.device()`, and all `pNext` structs live on the stack across the
        // call.
        unsafe { interop.device().create_image(&create_info, None) }.map_err(|err| {
            GpuError::DmabufImport(format!(
                "vkCreateImage (DRM_FORMAT_MODIFIER_EXT {:#x}) failed: {err}",
                desc.modifier
            ))
        })
    }

    #[expect(
        unsafe_code,
        reason = "querying fallback format properties and creating fallback Vulkan images require ash"
    )]
    fn fallback(&self, info: vk::ImageCreateInfo<'_>) -> Result<vk::Image, GpuError> {
        let Self {
            interop,
            desc,
            format_info,
            ..
        } = *self;
        let candidates: &[vk::ImageTiling] = if desc.modifier == DRM_FORMAT_MOD_LINEAR {
            &[vk::ImageTiling::LINEAR]
        } else {
            &[vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR]
        };
        // SAFETY: `interop.instance()` and `interop.physical_device()` are valid Vulkan handles.
        let props = unsafe {
            interop.instance().get_physical_device_format_properties(
                interop.physical_device(),
                format_info.vk_format,
            )
        };
        let tilings: Vec<vk::ImageTiling> = candidates
            .iter()
            .copied()
            .filter(|&tiling| fallback_tiling_supports_linear_sampling(&props, tiling))
            .collect();
        if tilings.is_empty() {
            return Err(GpuError::DmabufImport(format!(
                "fallback tiling for {:?} does not support both VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT and VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT",
                format_info.vk_format
            )));
        }

        let mut last_err = None;
        for tiling in tilings {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let create_info = info.tiling(tiling).push_next(&mut ext_mem_info);

            // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
            // `ext_mem_info` lives on the stack across the call.
            match unsafe { interop.device().create_image(&create_info, None) } {
                Ok(image) => {
                    if tiling == vk::ImageTiling::LINEAR {
                        return self.check_linear(image);
                    }
                    return Ok(image);
                }
                Err(err) => last_err = Some(err),
            }
        }

        Err(GpuError::DmabufImport(format!(
            "vkCreateImage (fallback tiling) failed: {}",
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )))
    }

    #[expect(
        unsafe_code,
        reason = "querying a linear Vulkan image layout requires ash"
    )]
    fn check_linear(&self, image: vk::Image) -> Result<vk::Image, GpuError> {
        let Self { interop, desc, .. } = *self;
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
            return Err(GpuError::DmabufImport(format!(
                "linear fallback layout mismatch: driver expects offset={}, row_pitch={}, client supplied offset={}, stride={}",
                layout.offset, layout.row_pitch, desc.planes[0].offset, desc.planes[0].stride
            )));
        }
        Ok(guard.disarm())
    }

    fn bind(
        &self,
        vk_image: vk::Image,
        memory_guard: &mut VkMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let Self {
            interop,
            desc,
            is_disjoint,
            ..
        } = *self;
        let ext_mem_fd =
            ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());

        let binding = ImageBinding {
            interop,
            ext_mem_fd,
            vk_image,
        };
        if is_disjoint {
            binding.bind_planes(desc.planes, memory_guard)
        } else {
            binding.bind_dedicated(desc.planes[0].fd, memory_guard)
        }
    }

    fn descriptors(
        &self,
    ) -> (
        wgpu_hal::TextureDescriptor<'static>,
        wgpu::TextureDescriptor<'static>,
    ) {
        let Self {
            desc, format_info, ..
        } = *self;
        let extent = wgpu::Extent3d {
            width: desc.width,
            height: desc.height,
            depth_or_array_layers: 1,
        };
        // Keep imported client textures strictly sampled (`RESOURCE` / `TEXTURE_BINDING`) so `wgpu`
        // never transitions them out of `SHADER_READ_ONLY_OPTIMAL` (e.g. to `TRANSFER_SRC_OPTIMAL`),
        // keeping `record_foreign_queue_release`'s `old_layout = SHADER_READ_ONLY_OPTIMAL` exact.
        let hal_desc = wgpu_hal::TextureDescriptor {
            label: Some("kylver-client-dmabuf"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: format_info.wgpu_format,
            usage: wgpu::TextureUses::RESOURCE,
            memory_flags: wgpu_hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };
        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some("kylver-client-dmabuf"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: format_info.wgpu_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        (hal_desc, wgpu_desc)
    }

    #[expect(
        unsafe_code,
        reason = "importing a Linux DMA-BUF into Vulkan external memory and wrapping it via wgpu-hal requires unsafe ash and wgpu-hal calls"
    )]
    fn wrap(
        &self,
        ctx: &VulkanHostContext,
        image_guard: &mut VkImageGuard<'_>,
        memory_guard: &mut VkMemoryListGuard<'_>,
    ) -> Result<(vk::Image, wgpu::Texture), GpuError> {
        let interop = self.interop;
        let (hal_desc, wgpu_desc) = self.descriptors();

        // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
        // underlying `wgpu_hal::vulkan::Device`.
        let hal_device_guard = unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| {
                GpuError::DmabufImport("wgpu device is not backed by wgpu-hal Vulkan".to_owned())
            })?;

        // Disarm RAII guards strictly after `as_hal` succeeds: subsequent ownership transfer to
        // `wgpu-hal` is infallible.
        let owned_image = image_guard.disarm();
        let owned_memories = memory_guard.disarm();

        let (drop_callback, texture_memory): (
            Option<wgpu_hal::DropCallback>,
            wgpu_hal::vulkan::TextureMemory,
        ) = if owned_memories.len() == 1 {
            (
                None,
                wgpu_hal::vulkan::TextureMemory::Dedicated(owned_memories[0]),
            )
        } else {
            let drop_device = interop.device().clone();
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
        };

        // SAFETY:
        // - `owned_image` and its bound memory were created on this exact Vulkan device with format
        //   and usages compatible with `hal_desc`.
        // - Either `TextureMemory::Dedicated` (with `drop_callback = None`) or `TextureMemory::External`
        //   (with a `DropCallback` freeing image + all plane memories) hands complete lifecycle
        //   ownership to `wgpu-hal::vulkan::Device::destroy_texture`.
        let hal_texture = unsafe {
            hal_device_guard.texture_from_raw(owned_image, &hal_desc, drop_callback, texture_memory)
        };
        drop(hal_device_guard);

        // SAFETY: `hal_texture` was constructed on `ctx.device()` with `hal_desc` matching
        // `wgpu_desc`. Passing `TextureUses::RESOURCE` preserves the client's existing DMA-BUF image
        // contents (avoiding a destructive `UNDEFINED` layout transition); callers record
        // `record_foreign_queue_acquire` before sampling and `record_foreign_queue_release` afterward.
        let texture = unsafe {
            ctx.device()
                .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                    hal_texture,
                    &wgpu_desc,
                    wgpu::TextureUses::RESOURCE,
                )
        };
        Ok((owned_image, texture))
    }
}

struct ImageBinding<'a> {
    interop: &'a VulkanInteropHandles,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
    vk_image: vk::Image,
}

#[expect(
    unsafe_code,
    reason = "querying image requirements, importing DMA-BUF memory and binding it require unsafe ash calls"
)]
impl ImageBinding<'_> {
    fn bind_planes(
        &self,
        planes: &[DmabufPlaneDesc<'_>],
        memory_guard: &mut VkMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let Self {
            interop, vk_image, ..
        } = *self;
        for (plane_idx, plane) in planes.iter().enumerate() {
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
            let vk_memory = self.allocate(plane.fd, mem_reqs2.memory_requirements, None)?;
            memory_guard.push(vk_memory);
        }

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
            GpuError::DmabufImport(format!("vkBindImageMemory2 (disjoint) failed: {err}"))
        })?;
        Ok(())
    }

    fn bind_dedicated(
        &self,
        fd: BorrowedFd<'_>,
        memory_guard: &mut VkMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let Self {
            interop, vk_image, ..
        } = *self;
        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let vk_memory = self.allocate(fd, mem_reqs, Some(vk_image))?;
        memory_guard.push(vk_memory);

        // SAFETY: `vk_image` and `vk_memory` are valid handles on `interop.device()`, allocated
        // for `mem_reqs` with a compatible memory type index and `memoryOffset == 0` (matching
        // `MemoryDedicatedAllocateInfo` and `VUID-vkBindImageMemory-memory-01509`).
        unsafe { interop.device().bind_image_memory(vk_image, vk_memory, 0) }
            .map_err(|err| GpuError::DmabufImport(format!("vkBindImageMemory failed: {err}")))?;
        Ok(())
    }

    /// Duplicates `plane_fd` via `F_DUPFD_CLOEXEC`, queries `vkGetMemoryFdPropertiesKHR`, and imports
    /// the DMA-BUF FD into a Vulkan `VkDeviceMemory` allocation.
    ///
    /// Guarantees strict FD ownership hygiene: on `vkAllocateMemory` error the duplicated `OwnedFd` is
    /// closed automatically via Drop; on success ownership transfers to Vulkan via `into_raw_fd()` so
    /// it is never double-closed.
    fn allocate(
        &self,
        plane_fd: BorrowedFd<'_>,
        mem_reqs: vk::MemoryRequirements,
        dedicated_image: Option<vk::Image>,
    ) -> Result<vk::DeviceMemory, GpuError> {
        let Self {
            interop,
            ref ext_mem_fd,
            ..
        } = *self;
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
            GpuError::DmabufImport(format!("vkGetMemoryFdPropertiesKHR failed: {err}"))
        })?;

        let compatible_bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
        let memory_type_index = interop
            .find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|| {
                interop.find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::empty())
            })
            .ok_or_else(|| {
                GpuError::DmabufImport(format!(
                    "no compatible Vulkan memory type for image bits {:#x} & dmabuf fd bits {:#x}",
                    mem_reqs.memory_type_bits, fd_props.memory_type_bits
                ))
            })?;

        // Duplicate the caller's FD before passing it to `vkAllocateMemory` because Vulkan takes
        // ownership of the imported FD upon success. If `vkAllocateMemory` fails, `dup_fd` drops and
        // closes cleanly without leaking; if it succeeds, `into_raw_fd()` disarms Drop.
        let dup_fd = rustix::io::fcntl_dupfd_cloexec(plane_fd, 0)
            .map_err(|err| GpuError::DmabufImport(format!("failed to dup DMA-BUF fd: {err}")))?;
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
                GpuError::DmabufImport(format!("vkAllocateMemory (import) failed: {err}"))
            })?;

        // Vulkan now owns `raw_fd`; release Rust's `OwnedFd` without closing it.
        let _transferred_fd = dup_fd.into_raw_fd();

        Ok(vk_memory)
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
        reason = "destroying a VkImage on import error unwind requires unsafe ash::Device::destroy_image"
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
        reason = "freeing VkDeviceMemory on import error unwind requires unsafe ash::Device::free_memory"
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

fn required_sample_features() -> vk::FormatFeatureFlags {
    vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
}

fn fallback_tiling_supports_linear_sampling(
    props: &vk::FormatProperties,
    tiling: vk::ImageTiling,
) -> bool {
    let features = match tiling {
        vk::ImageTiling::LINEAR => props.linear_tiling_features,
        _ => props.optimal_tiling_features,
    };
    features.contains(required_sample_features())
}

#[cfg(test)]
mod tests {
    use super::fallback_tiling_supports_linear_sampling;
    use ash::vk;

    #[test]
    fn fallback_tiling_filter_requires_sampled_image_and_linear_filter() {
        let sampled_only = vk::FormatFeatureFlags::SAMPLED_IMAGE;
        let sample_linear = vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        let color_only = vk::FormatFeatureFlags::COLOR_ATTACHMENT;

        let linear_only_props = vk::FormatProperties {
            linear_tiling_features: sample_linear,
            optimal_tiling_features: sampled_only,
            buffer_features: vk::FormatFeatureFlags::empty(),
        };
        assert!(fallback_tiling_supports_linear_sampling(
            &linear_only_props,
            vk::ImageTiling::LINEAR
        ));
        assert!(!fallback_tiling_supports_linear_sampling(
            &linear_only_props,
            vk::ImageTiling::OPTIMAL
        ));

        let optimal_only_props = vk::FormatProperties {
            linear_tiling_features: color_only,
            optimal_tiling_features: sample_linear,
            buffer_features: vk::FormatFeatureFlags::empty(),
        };
        assert!(!fallback_tiling_supports_linear_sampling(
            &optimal_only_props,
            vk::ImageTiling::LINEAR
        ));
        assert!(fallback_tiling_supports_linear_sampling(
            &optimal_only_props,
            vk::ImageTiling::OPTIMAL
        ));
    }
}
