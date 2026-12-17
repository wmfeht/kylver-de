// SPDX-License-Identifier: MIT

use super::*;

struct CaptureImage<'a> {
    interop: &'a VulkanInteropHandles,
    desc: &'a ScanoutDmabufDesc<'a>,
    format_info: ClientFormatInfo,
    is_disjoint: bool,
}

type UsageAttempt = (vk::ImageUsageFlags, bool, bool);

fn usage_attempts(modifier_caps: CaptureModifierCaps, prefer_copy_dst: bool) -> Vec<UsageAttempt> {
    let mut usage_attempts: Vec<UsageAttempt> = Vec::with_capacity(3);
    if modifier_caps.supports_color_attachment && modifier_caps.supports_transfer_dst {
        usage_attempts.push((
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST,
            true,
            true,
        ));
    }
    if prefer_copy_dst && modifier_caps.supports_transfer_dst {
        usage_attempts.push((vk::ImageUsageFlags::TRANSFER_DST, false, true));
    }
    if modifier_caps.supports_color_attachment {
        usage_attempts.push((vk::ImageUsageFlags::COLOR_ATTACHMENT, true, false));
    }
    if !prefer_copy_dst && modifier_caps.supports_transfer_dst {
        usage_attempts.push((vk::ImageUsageFlags::TRANSFER_DST, false, true));
    }
    usage_attempts
}

impl CaptureImage<'_> {
    fn bind(
        &self,
        vk_image: vk::Image,
        memory_guard: &mut VkCaptureMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let interop = self.interop;
        let binding = CaptureBinding {
            interop,
            ext_mem_fd: ash::khr::external_memory_fd::Device::new(
                interop.instance(),
                interop.device(),
            ),
            vk_image,
        };
        if self.is_disjoint {
            binding.bind_planes(self.desc.planes, memory_guard)
        } else {
            binding.bind_dedicated(self.desc.planes[0].fd, memory_guard)
        }
    }

    fn info<'a>(
        &self,
        tiling: vk::ImageTiling,
        usage: vk::ImageUsageFlags,
    ) -> vk::ImageCreateInfo<'a> {
        let Self {
            desc,
            is_disjoint,
            format_info,
            ..
        } = *self;
        let base_flags = if is_disjoint {
            vk::ImageCreateFlags::DISJOINT
        } else {
            vk::ImageCreateFlags::empty()
        };
        let extent = vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        };
        vk::ImageCreateInfo::default()
            .flags(base_flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format_info.vk_format)
            .extent(extent)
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
        reason = "creating a capture destination DMA-BUF VkImage and checking linear subresource layout require unsafe ash calls"
    )]
    fn with_modifier(
        &self,
        usage_attempts: &[UsageAttempt],
    ) -> Result<(vk::Image, bool, bool), GpuError> {
        let Self { interop, desc, .. } = *self;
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
        for &(usage, render_att, copy_dst) in usage_attempts {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(desc.modifier)
                .plane_layouts(active_layouts);
            let create_info = self
                .info(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT, usage)
                .push_next(&mut ext_mem_info)
                .push_next(&mut drm_mod_info);

            // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are
            // enabled on `interop.device()`, and all `pNext` structs live on the stack across the
            // call.
            match unsafe { interop.device().create_image(&create_info, None) } {
                Ok(image) => return Ok((image, render_att, copy_dst)),
                Err(vk::Result::ERROR_DEVICE_LOST) => return Err(GpuError::DeviceLost),
                Err(err) => {
                    warn!(
                        ?usage,
                        modifier = format_args!("{:#x}", desc.modifier),
                        error = %err,
                        "vkCreateImage (capture DRM_FORMAT_MODIFIER_EXT) failed for usage; trying narrower fallback"
                    );
                    last_err = Some(err);
                }
            }
        }

        Err(GpuError::DmabufImport(format!(
            "vkCreateImage (capture DRM_FORMAT_MODIFIER_EXT {:#x}) failed: {}",
            desc.modifier,
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )))
    }

    #[expect(unsafe_code, reason = "creating fallback Vulkan images requires ash")]
    fn fallback(
        &self,
        usage_attempts: &[UsageAttempt],
    ) -> Result<(vk::Image, bool, bool), GpuError> {
        let Self { interop, desc, .. } = *self;
        let tilings: &[vk::ImageTiling] = if desc.modifier == DRM_FORMAT_MOD_LINEAR {
            &[vk::ImageTiling::LINEAR]
        } else {
            &[vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR]
        };

        let mut last_err = None;
        for &tiling in tilings {
            for &(usage, render_att, copy_dst) in usage_attempts {
                let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                    .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                let create_info = self.info(tiling, usage).push_next(&mut ext_mem_info);

                // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
                // `ext_mem_info` lives on the stack across the call.
                match unsafe { interop.device().create_image(&create_info, None) } {
                    Ok(image) => {
                        let image = if tiling == vk::ImageTiling::LINEAR {
                            self.check_linear(image)?
                        } else {
                            image
                        };
                        return Ok((image, render_att, copy_dst));
                    }
                    Err(vk::Result::ERROR_DEVICE_LOST) => return Err(GpuError::DeviceLost),
                    Err(err) => last_err = Some(err),
                }
            }
        }

        Err(GpuError::DmabufImport(format!(
            "vkCreateImage (capture fallback tiling) failed: {}",
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )))
    }

    #[expect(unsafe_code, reason = "querying a linear image layout requires ash")]
    fn check_linear(&self, image: vk::Image) -> Result<vk::Image, GpuError> {
        let Self { interop, desc, .. } = *self;
        let mut guard = VkCaptureImageGuard::new(interop.device(), image);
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
                "linear capture DMA-BUF layout mismatch: driver expects offset={}, row_pitch={}, client supplied offset={}, stride={}",
                layout.offset, layout.row_pitch, desc.planes[0].offset, desc.planes[0].stride
            )));
        }
        guard.disarm().ok_or_else(|| {
            GpuError::DmabufImport("capture linear VkImage guard disarmed unexpectedly".to_owned())
        })
    }
}

/// Imports a pre-validated client-supplied destination [`ScanoutDmabufDesc`] into `ctx` as an
/// [`ImportedCaptureTarget`] with `RENDER_ATTACHMENT` and/or `COPY_DST` usages.
pub(crate) fn import_capture_dmabuf_target(
    ctx: &VulkanHostContext,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    prefer_copy_dst: bool,
) -> Result<ImportedCaptureTarget, GpuError> {
    let interop = capture_interop(ctx)?;
    let (use_drm_modifier, is_disjoint, modifier_caps) =
        capture_layout(ctx, interop, desc, format_info)?;
    let image = CaptureImage {
        interop,
        desc,
        format_info,
        is_disjoint,
    };
    let attempts = usage_attempts(modifier_caps, prefer_copy_dst);
    let (vk_image, supports_render_attachment, supports_copy_dst) = if use_drm_modifier {
        image.with_modifier(&attempts)?
    } else {
        image.fallback(&attempts)?
    };

    // Declare `memory_guard` BEFORE `image_guard` so on any error unwind `image_guard` destroys
    // `VkImage` before `memory_guard` frees any bound `VkDeviceMemory` (Vulkan spec order).
    let mut memory_guard = VkCaptureMemoryListGuard::new(interop.device());
    let mut image_guard = VkCaptureImageGuard::new(interop.device(), vk_image);

    image.bind(vk_image, &mut memory_guard)?;
    let access_mode = select_access(
        prefer_copy_dst,
        supports_render_attachment,
        supports_copy_dst,
    )?;
    let usage = CaptureUsage {
        supports_render_attachment,
        supports_copy_dst,
        access_mode,
    };
    let descriptors = usage.descriptors(desc, format_info);
    let (owned_image, texture) =
        image.wrap(ctx, descriptors, (&mut image_guard, &mut memory_guard))?;
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    debug!(
        width = desc.width,
        height = desc.height,
        fourcc = ?format_info.fourcc_bytes(),
        modifier = format_args!("{:#x}", desc.modifier),
        planes = desc.planes.len(),
        disjoint = is_disjoint,
        supports_render_attachment,
        supports_copy_dst,
        ?access_mode,
        "imported client capture destination DMA-BUF into writable wgpu::Texture"
    );

    Ok(ImportedCaptureTarget {
        view,
        texture,
        raw_image: owned_image,
        supports_copy_dst,
        supports_render_attachment,
        access_mode,
    })
}

fn capture_interop(ctx: &VulkanHostContext) -> Result<&VulkanInteropHandles, GpuError> {
    if ctx.gpu_lost() {
        return Err(GpuError::DeviceLost);
    }
    if !ctx.supports_dmabuf_export() {
        return Err(GpuError::DmabufImport(
            "active VulkanHostContext does not support Linux DMA-BUF capture blits".to_owned(),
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

fn validate_implicit_layout(desc: &ScanoutDmabufDesc<'_>) -> Result<(), GpuError> {
    if desc.planes.len() > 1 {
        return Err(GpuError::DmabufImport(format!(
            "multi-plane capture DMA-BUF ({} planes) requires VK_EXT_image_drm_format_modifier and a valid modifier",
            desc.planes.len()
        )));
    }
    if desc.planes[0].offset != 0 {
        return Err(GpuError::DmabufImport(format!(
            "non-zero capture DMA-BUF plane 0 offset ({}) requires VK_EXT_image_drm_format_modifier",
            desc.planes[0].offset
        )));
    }
    Ok(())
}

fn select_access(
    prefer_copy_dst: bool,
    supports_render_attachment: bool,
    supports_copy_dst: bool,
) -> Result<CaptureTargetAccessMode, GpuError> {
    let access_mode = if prefer_copy_dst && supports_copy_dst {
        CaptureTargetAccessMode::CopyDst
    } else if supports_render_attachment {
        CaptureTargetAccessMode::RenderAttachment
    } else if supports_copy_dst {
        CaptureTargetAccessMode::CopyDst
    } else {
        return Err(GpuError::DmabufImport(
            "imported capture DMA-BUF lacks both RENDER_ATTACHMENT and COPY_DST usages".to_owned(),
        ));
    };
    Ok(access_mode)
}

struct CaptureUsage {
    supports_render_attachment: bool,
    supports_copy_dst: bool,
    access_mode: CaptureTargetAccessMode,
}

struct CaptureDescriptors {
    hal_desc: wgpu_hal::TextureDescriptor<'static>,
    wgpu_desc: wgpu::TextureDescriptor<'static>,
    initial_uses: wgpu::TextureUses,
}

impl CaptureUsage {
    fn descriptors(
        self,
        desc: &ScanoutDmabufDesc<'_>,
        format_info: ClientFormatInfo,
    ) -> CaptureDescriptors {
        let Self {
            supports_render_attachment,
            supports_copy_dst,
            access_mode,
        } = self;
        let mut hal_usage = wgpu::TextureUses::empty();
        let mut wgpu_usage = wgpu::TextureUsages::empty();
        if supports_render_attachment {
            hal_usage |= wgpu::TextureUses::COLOR_TARGET;
            wgpu_usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
        }
        if supports_copy_dst {
            hal_usage |= wgpu::TextureUses::COPY_DST;
            wgpu_usage |= wgpu::TextureUsages::COPY_DST;
        }
        let initial_uses = match access_mode {
            CaptureTargetAccessMode::CopyDst => wgpu::TextureUses::COPY_DST,
            CaptureTargetAccessMode::RenderAttachment => wgpu::TextureUses::COLOR_TARGET,
        };

        let extent = wgpu::Extent3d {
            width: desc.width,
            height: desc.height,
            depth_or_array_layers: 1,
        };
        let hal_desc = wgpu_hal::TextureDescriptor {
            label: Some("kylver-capture-dst-dmabuf"),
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
            label: Some("kylver-capture-dst-dmabuf"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: format_info.wgpu_format,
            usage: wgpu_usage,
            view_formats: &[],
        };
        CaptureDescriptors {
            hal_desc,
            wgpu_desc,
            initial_uses,
        }
    }
}

impl CaptureImage<'_> {
    #[expect(
        unsafe_code,
        reason = "importing a client capture destination DMA-BUF into Vulkan external memory and wrapping it as a wgpu::Texture requires unsafe ash and wgpu-hal calls"
    )]
    fn wrap(
        &self,
        ctx: &VulkanHostContext,
        descriptors: CaptureDescriptors,
        guards: (
            &mut VkCaptureImageGuard<'_>,
            &mut VkCaptureMemoryListGuard<'_>,
        ),
    ) -> Result<(vk::Image, wgpu::Texture), GpuError> {
        let (image_guard, memory_guard) = guards;
        let interop = self.interop;
        let CaptureDescriptors {
            hal_desc,
            wgpu_desc,
            initial_uses,
        } = descriptors;

        // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
        // underlying `wgpu_hal::vulkan::Device`.
        let hal_device_guard = unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| {
                GpuError::DmabufImport("wgpu device is not backed by wgpu-hal Vulkan".to_owned())
            })?;

        let Some(owned_image) = image_guard.disarm() else {
            return Err(GpuError::DmabufImport(
                "capture destination VkImage missing before ownership transfer".to_owned(),
            ));
        };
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
        // - Complete lifecycle ownership transfers to `wgpu-hal::vulkan::Device::destroy_texture`.
        let hal_texture = unsafe {
            hal_device_guard.texture_from_raw(owned_image, &hal_desc, drop_callback, texture_memory)
        };
        drop(hal_device_guard);

        // SAFETY: `hal_texture` was constructed on `ctx.device()` with `hal_desc` matching
        // `wgpu_desc`. Callers submit `encode_capture_target_acquire` immediately before the capture
        // copy/blit pass (transitioning to `initial_uses`) and `encode_capture_target_release`
        // immediately after.
        let texture = unsafe {
            ctx.device()
                .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                    hal_texture,
                    &wgpu_desc,
                    initial_uses,
                )
        };
        Ok((owned_image, texture))
    }
}

fn capture_planes_are_disjoint(planes: &[DmabufPlaneDesc<'_>]) -> Result<bool, GpuError> {
    if planes.len() <= 1 {
        return Ok(false);
    }

    let first_stat = rustix::fs::fstat(planes[0].fd).map_err(|err| {
        GpuError::DmabufImport(format!("fstat failed on capture DMA-BUF plane 0: {err}"))
    })?;
    let first_id = (first_stat.st_dev, first_stat.st_ino);

    for (idx, plane) in planes.iter().enumerate().skip(1) {
        if plane.fd.as_raw_fd() == planes[0].fd.as_raw_fd() {
            continue;
        }
        let stat = rustix::fs::fstat(plane.fd).map_err(|err| {
            GpuError::DmabufImport(format!(
                "fstat failed on capture DMA-BUF plane {idx}: {err}"
            ))
        })?;
        if (stat.st_dev, stat.st_ino) != first_id {
            return Ok(true);
        }
    }

    Ok(false)
}

fn capture_memory_plane_aspect(plane_idx: usize) -> Result<vk::ImageAspectFlags, GpuError> {
    match plane_idx {
        0 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        1 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
        2 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
        3 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        other => Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF plane index {other} exceeds maximum supported plane count ({MAX_DMABUF_PLANES})"
        ))),
    }
}

#[expect(
    unsafe_code,
    reason = "querying VkDrmFormatModifierPropertiesListEXT requires unsafe vkGetPhysicalDeviceFormatProperties2"
)]
fn query_and_validate_capture_modifier(
    interop: &VulkanInteropHandles,
    vk_format: vk::Format,
    desc: &ScanoutDmabufDesc<'_>,
    is_disjoint: bool,
) -> Result<CaptureModifierCaps, GpuError> {
    let count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `VK_EXT_image_drm_format_modifier` is enabled (requiring Vulkan >= 1.1) and
        // `mod_list` outlives `format_props`.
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

    validate_capture_modifier_props(
        desc.modifier,
        desc.planes.len(),
        is_disjoint,
        &raw_props[..actual_count],
    )
}

struct CaptureBinding<'a> {
    interop: &'a VulkanInteropHandles,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
    vk_image: vk::Image,
}

#[expect(
    unsafe_code,
    reason = "querying image requirements, importing DMA-BUF memory and binding it require unsafe ash calls"
)]
impl CaptureBinding<'_> {
    fn bind_planes(
        &self,
        planes: &[DmabufPlaneDesc<'_>],
        memory_guard: &mut VkCaptureMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let Self {
            interop, vk_image, ..
        } = *self;
        for (plane_idx, plane) in planes.iter().enumerate() {
            let plane_aspect = capture_memory_plane_aspect(plane_idx)?;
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
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::DmabufImport(format!(
                    "vkBindImageMemory2 (capture disjoint) failed: {err}"
                ))
            }
        })?;
        Ok(())
    }

    fn bind_dedicated(
        &self,
        fd: BorrowedFd<'_>,
        memory_guard: &mut VkCaptureMemoryListGuard<'_>,
    ) -> Result<(), GpuError> {
        let Self {
            interop, vk_image, ..
        } = *self;
        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let vk_memory = self.allocate(fd, mem_reqs, Some(vk_image))?;
        memory_guard.push(vk_memory);

        // SAFETY: `vk_image` and `vk_memory` are valid handles on `interop.device()`, allocated
        // for `mem_reqs` with a compatible memory type index and `memoryOffset == 0`.
        unsafe { interop.device().bind_image_memory(vk_image, vk_memory, 0) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::DmabufImport(format!("vkBindImageMemory (capture) failed: {err}"))
            }
        })?;
        Ok(())
    }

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
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::DmabufImport(format!(
                    "vkGetMemoryFdPropertiesKHR (capture) failed: {err}"
                ))
            }
        })?;

        let compatible_bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
        let memory_type_index = interop
        .find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| {
            interop.find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::empty())
        })
        .ok_or_else(|| {
            GpuError::DmabufImport(format!(
                "no compatible Vulkan memory type for capture image bits {:#x} & dmabuf fd bits {:#x}",
                mem_reqs.memory_type_bits, fd_props.memory_type_bits
            ))
        })?;

        // Duplicate the caller's FD before passing it to `vkAllocateMemory`: Vulkan takes ownership of
        // the FD only on success; on failure `dup_fd` drops and closes cleanly without leaking.
        let dup_fd = rustix::io::fcntl_dupfd_cloexec(plane_fd, 0).map_err(|err| {
            GpuError::DmabufImport(format!("failed to dup capture DMA-BUF fd: {err}"))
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
                    GpuError::DmabufImport(format!(
                        "vkAllocateMemory (capture import) failed: {err}"
                    ))
                }
            })?;

        // Vulkan now owns `raw_fd`; release Rust's `OwnedFd` without closing it.
        let _transferred_fd = dup_fd.into_raw_fd();

        Ok(vk_memory)
    }
}

/// Panic-free RAII guard destroying a `VkImage` unless disarmed upon ownership transfer.
struct VkCaptureImageGuard<'a> {
    device: &'a ash::Device,
    image: Option<vk::Image>,
}

impl<'a> VkCaptureImageGuard<'a> {
    const fn new(device: &'a ash::Device, image: vk::Image) -> Self {
        Self {
            device,
            image: Some(image),
        }
    }

    fn disarm(&mut self) -> Option<vk::Image> {
        self.image.take()
    }
}

impl Drop for VkCaptureImageGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "destroying a VkImage on capture import error unwind requires unsafe ash::Device::destroy_image"
    )]
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            // SAFETY: `image` was created on `self.device`, was never transferred to `wgpu-hal`,
            // and is not referenced by any submitted command buffer.
            unsafe { self.device.destroy_image(image, None) };
        }
    }
}

/// Panic-free RAII guard freeing imported `VkDeviceMemory` allocations unless disarmed.
struct VkCaptureMemoryListGuard<'a> {
    device: &'a ash::Device,
    memories: Vec<vk::DeviceMemory>,
}

impl<'a> VkCaptureMemoryListGuard<'a> {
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

impl Drop for VkCaptureMemoryListGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "freeing VkDeviceMemory on capture import error unwind requires unsafe ash::Device::free_memory"
    )]
    fn drop(&mut self) {
        for memory in self.memories.drain(..) {
            // SAFETY: `memory` was allocated on `self.device`, was never transferred to `wgpu-hal`,
            // and `VkCaptureImageGuard` (declared after this guard) has already destroyed any bound image.
            unsafe { self.device.free_memory(memory, None) };
        }
    }
}

fn capture_layout(
    ctx: &VulkanHostContext,
    interop: &VulkanInteropHandles,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
) -> Result<(bool, bool, CaptureModifierCaps), GpuError> {
    let use_drm_modifier =
        ctx.capabilities().supports_drm_format_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    if !use_drm_modifier {
        validate_implicit_layout(desc)?;
    }
    let is_disjoint = if use_drm_modifier {
        capture_planes_are_disjoint(desc.planes)?
    } else {
        false
    };

    let modifier_caps = if use_drm_modifier {
        query_and_validate_capture_modifier(interop, format_info.vk_format, desc, is_disjoint)?
    } else {
        CaptureModifierCaps {
            supports_color_attachment: true,
            supports_transfer_dst: true,
        }
    };

    Ok((use_drm_modifier, is_disjoint, modifier_caps))
}
