// SPDX-License-Identifier: MIT

use super::*;

impl DmabufPanelTarget {
    /// Allocates an exportable Vulkan image matching [`rune::render::OFFSCREEN_FORMAT`] +
    /// dedicated DMA-BUF memory, wraps it as a `wgpu::Texture` on `ctx`, and exports its Linux
    /// DMA-BUF FD and plane layout.
    ///
    /// # Errors
    /// Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0`, or
    /// [`GpuError::DmabufExport`] if the active context or Vulkan driver does not support
    /// DMA-BUF export for [`rune::render::OFFSCREEN_FORMAT`] render targets.
    pub fn new(ctx: &VulkanHostContext, width: u32, height: u32) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        if !ctx.supports_dmabuf_export() {
            return Err(GpuError::DmabufExport(
                "active VulkanHostContext does not support DMA-BUF export".to_owned(),
            ));
        }
        let interop = ctx.interop().ok_or_else(|| {
            GpuError::DmabufExport("Vulkan interop handles are unavailable".to_owned())
        })?;
        let (vk_format, fourcc) = wgpu_format_to_vk_and_drm(OFFSCREEN_FORMAT)?;

        let (vk_image, used_drm_modifier) =
            create_exportable_image(interop, width, height, vk_format)?;

        // Declare `memory_guard` BEFORE `image_guard` so on any error unwind `image_guard`
        // destroys `VkImage` before `memory_guard` frees `VkDeviceMemory` (Vulkan spec order).
        let mut memory_guard = VkMemoryGuard::empty(interop.device());
        let mut image_guard = VkImageGuard::new(interop.device(), vk_image);

        let vk_memory = allocate_panel_memory(interop, vk_image, &mut memory_guard)?;
        let (modifier, stride, offset) = panel_layout(interop, vk_image, used_drm_modifier, width)?;
        let fd = export_panel_fd(interop, vk_memory)?;
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = wrap_panel_texture(ctx, extent, &mut image_guard, &mut memory_guard)?;
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let dmabuf = ExportedDmabuf {
            fd,
            width,
            height,
            stride,
            offset,
            fourcc,
            modifier,
        };

        debug!(
            width,
            height,
            stride = dmabuf.stride,
            offset = dmabuf.offset,
            modifier = format_args!("{:#x}", dmabuf.modifier),
            "allocated zero-copy Vulkan DMA-BUF panel render target"
        );

        Ok(Self {
            view,
            _texture: texture,
            dmabuf,
            width,
            height,
        })
    }
}

#[expect(
    unsafe_code,
    reason = "binding exportable Vulkan memory requires unsafe ash calls"
)]
fn allocate_panel_memory(
    interop: &VulkanInteropHandles,
    vk_image: vk::Image,
    memory_guard: &mut VkMemoryGuard<'_>,
) -> Result<vk::DeviceMemory, GpuError> {
    // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
    let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

    let memory_type_index = interop
        .find_memory_type_index(
            mem_reqs.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .or_else(|| {
            interop
                .find_memory_type_index(mem_reqs.memory_type_bits, vk::MemoryPropertyFlags::empty())
        })
        .ok_or_else(|| {
            GpuError::DmabufExport(format!(
                "no compatible Vulkan memory type for bits {:#x}",
                mem_reqs.memory_type_bits
            ))
        })?;

    let mut export_alloc_info = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().image(vk_image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(memory_type_index)
        .push_next(&mut export_alloc_info)
        .push_next(&mut dedicated_info);

    // SAFETY: `alloc_info` references stack-pinned valid `ExportMemoryAllocateInfo` and
    // `MemoryDedicatedAllocateInfo` structs for the live `vk_image` on `interop.device()`.
    let vk_memory = unsafe { interop.device().allocate_memory(&alloc_info, None) }
        .map_err(|err| GpuError::DmabufExport(format!("vkAllocateMemory failed: {err}")))?;
    memory_guard.set(vk_memory);

    // SAFETY: `vk_image` and `vk_memory` are valid handles on `interop.device()`, `vk_memory`
    // was allocated with size `mem_reqs.size` and a compatible `memory_type_index`.
    unsafe { interop.device().bind_image_memory(vk_image, vk_memory, 0) }
        .map_err(|err| GpuError::DmabufExport(format!("vkBindImageMemory failed: {err}")))?;
    Ok(vk_memory)
}

#[expect(
    unsafe_code,
    reason = "querying the image modifier and subresource layout requires ash"
)]
fn panel_layout(
    interop: &VulkanInteropHandles,
    vk_image: vk::Image,
    used_drm_modifier: bool,
    width: u32,
) -> Result<(u64, u32, u32), GpuError> {
    let (modifier, subresource_aspect) = if used_drm_modifier {
        let modifier_loader =
            ash::ext::image_drm_format_modifier::Device::new(interop.instance(), interop.device());
        let mut props = vk::ImageDrmFormatModifierPropertiesEXT::default();
        // SAFETY: `VK_EXT_image_drm_format_modifier` is enabled and `vk_image` was created
        // with `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT`.
        unsafe { modifier_loader.get_image_drm_format_modifier_properties(vk_image, &mut props) }
            .map_err(|err| {
            GpuError::DmabufExport(format!(
                "vkGetImageDrmFormatModifierPropertiesEXT failed: {err}"
            ))
        })?;
        (
            props.drm_format_modifier,
            vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
        )
    } else {
        (DRM_FORMAT_MOD_LINEAR, vk::ImageAspectFlags::COLOR)
    };

    let subresource = vk::ImageSubresource {
        aspect_mask: subresource_aspect,
        mip_level: 0,
        array_layer: 0,
    };
    // SAFETY: `vk_image` uses linear or DRM-modifier tiling with a single mip/layer and
    // `subresource.aspect_mask` matches its tiling mode.
    let layout = unsafe {
        interop
            .device()
            .get_image_subresource_layout(vk_image, subresource)
    };

    let stride = u32::try_from(layout.row_pitch).map_err(|_| {
        GpuError::DmabufExport(format!(
            "exported row_pitch {} overflows u32",
            layout.row_pitch
        ))
    })?;
    let offset = u32::try_from(layout.offset).map_err(|_| {
        GpuError::DmabufExport(format!("exported offset {} overflows u32", layout.offset))
    })?;
    let min_stride = width.saturating_mul(4);
    if stride < min_stride {
        return Err(GpuError::DmabufExport(format!(
            "exported stride {stride} is smaller than width * 4 ({min_stride})"
        )));
    }
    Ok((modifier, stride, offset))
}

#[expect(
    unsafe_code,
    reason = "exporting a Vulkan memory fd and taking ownership require unsafe calls"
)]
fn export_panel_fd(
    interop: &VulkanInteropHandles,
    vk_memory: vk::DeviceMemory,
) -> Result<OwnedFd, GpuError> {
    let ext_mem_fd =
        ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());
    let get_fd_info = vk::MemoryGetFdInfoKHR::default()
        .memory(vk_memory)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    // SAFETY: `VK_KHR_external_memory_fd` is enabled and `vk_memory` was allocated with
    // `ExternalMemoryHandleTypeFlags::DMA_BUF_EXT`.
    let raw_fd = unsafe { ext_mem_fd.get_memory_fd(&get_fd_info) }
        .map_err(|err| GpuError::DmabufExport(format!("vkGetMemoryFdKHR failed: {err}")))?;
    if raw_fd < 0 {
        return Err(GpuError::DmabufExport(format!(
            "vkGetMemoryFdKHR returned invalid fd {raw_fd}"
        )));
    }
    // SAFETY: `raw_fd` is a freshly exported, non-negative, caller-owned Linux DMA-BUF file
    // descriptor returned by `vkGetMemoryFdKHR`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    Ok(fd)
}

#[expect(
    unsafe_code,
    reason = "transferring a bound Vulkan image to wgpu-hal requires unsafe calls"
)]
fn wrap_panel_texture(
    ctx: &VulkanHostContext,
    extent: wgpu::Extent3d,
    image_guard: &mut VkImageGuard<'_>,
    memory_guard: &mut VkMemoryGuard<'_>,
) -> Result<wgpu::Texture, GpuError> {
    let hal_desc = wgpu_hal::TextureDescriptor {
        label: Some("kylver-panel-dmabuf"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUses::COLOR_TARGET
            | wgpu::TextureUses::COPY_SRC
            | wgpu::TextureUses::RESOURCE,
        memory_flags: wgpu_hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("kylver-panel-dmabuf"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };

    // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
    // underlying `wgpu_hal::vulkan::Device`.
    let hal_device_guard =
        unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
            GpuError::DmabufExport("wgpu device is not backed by wgpu-hal Vulkan".to_owned())
        })?;

    // Disarm RAII guards only after `as_hal` succeeds: the next two operations are infallible
    // and transfer full ownership of `(vk_image, vk_memory)` to `wgpu-hal`.
    let owned_image = image_guard.disarm();
    let owned_memory = memory_guard.disarm();

    // SAFETY:
    // - `owned_image` and `owned_memory` were created on this exact Vulkan device and bound
    //   together with `vk_format` (derived directly from `OFFSCREEN_FORMAT`) and usages
    //   matching `hal_desc`.
    // - Passing `None` for `drop_callback` and `TextureMemory::Dedicated(owned_memory)` hands
    //   cleanup ownership of both `vk_image` and `vk_memory` to `wgpu-hal::vulkan::Device::destroy_texture`.
    let hal_texture = unsafe {
        hal_device_guard.texture_from_raw(
            owned_image,
            &hal_desc,
            None,
            wgpu_hal::vulkan::TextureMemory::Dedicated(owned_memory),
        )
    };
    drop(hal_device_guard);

    // SAFETY: `hal_texture` was just constructed on `ctx.device()` with `hal_desc` matching
    // `wgpu_desc`, and the Vulkan image starts in `VK_IMAGE_LAYOUT_UNDEFINED` (`UNINITIALIZED`).
    let texture = unsafe {
        ctx.device()
            .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                hal_texture,
                &wgpu_desc,
                wgpu::TextureUses::UNINITIALIZED,
            )
    };
    Ok(texture)
}

/// Creates a DMA-BUF-exportable `VkImage`, preferring `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT`
/// with `DRM_FORMAT_MOD_LINEAR` when `VK_EXT_image_drm_format_modifier` is enabled, and falling
/// back to `VK_IMAGE_TILING_LINEAR`.
///
/// Returns `(vk_image, used_drm_modifier_tiling)`.
#[expect(
    unsafe_code,
    reason = "creating a DMA-BUF exportable VkImage requires unsafe ash::Device::create_image"
)]
fn create_exportable_image(
    interop: &VulkanInteropHandles,
    width: u32,
    height: u32,
    vk_format: vk::Format,
) -> Result<(vk::Image, bool), GpuError> {
    let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::TRANSFER_SRC
        | vk::ImageUsageFlags::SAMPLED;
    let extent = vk::Extent3D {
        width,
        height,
        depth: 1,
    };

    if interop.has_extension(ash::ext::image_drm_format_modifier::NAME) {
        let modifiers = [DRM_FORMAT_MOD_LINEAR];
        let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut modifier_list =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
        let create_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_mem_info)
            .push_next(&mut modifier_list);

        // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are
        // enabled on `interop.device()`, and all `pNext` structs live on the stack across the call.
        if let Ok(image) = unsafe { interop.device().create_image(&create_info, None) } {
            return Ok((image, true));
        }
    }

    let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let create_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(extent)
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::LINEAR)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem_info);

    // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
    // `ext_mem_info` lives on the stack across the call.
    let image = unsafe { interop.device().create_image(&create_info, None) }
        .map_err(|err| GpuError::DmabufExport(format!("vkCreateImage failed: {err}")))?;
    Ok((image, false))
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
        reason = "destroying a VkImage on error unwind requires unsafe ash::Device::destroy_image"
    )]
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            // SAFETY: `image` was created on `self.device`, was never transferred to `wgpu-hal`,
            // and is not referenced by any submitted GPU command buffer.
            unsafe { self.device.destroy_image(image, None) };
        }
    }
}

/// RAII cleanup guard freeing a `VkDeviceMemory` unless disarmed upon ownership transfer to
/// `wgpu-hal`.
struct VkMemoryGuard<'a> {
    device: &'a ash::Device,
    memory: Option<vk::DeviceMemory>,
}

impl<'a> VkMemoryGuard<'a> {
    const fn empty(device: &'a ash::Device) -> Self {
        Self {
            device,
            memory: None,
        }
    }

    fn set(&mut self, memory: vk::DeviceMemory) {
        self.memory = Some(memory);
    }

    fn disarm(&mut self) -> vk::DeviceMemory {
        self.memory
            .take()
            .expect("VkMemoryGuard must hold memory before disarm")
    }
}

impl Drop for VkMemoryGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "freeing VkDeviceMemory on error unwind requires unsafe ash::Device::free_memory"
    )]
    fn drop(&mut self) {
        if let Some(memory) = self.memory.take() {
            // SAFETY: `memory` was allocated on `self.device`, was never transferred to `wgpu-hal`,
            // and `VkImageGuard` (declared after this guard) has already destroyed any bound image.
            unsafe { self.device.free_memory(memory, None) };
        }
    }
}
