//! Zero-copy Vulkan external-memory DMA-BUF export bridge with transparent `Offscreen` RGBA8
//! fallback.
//!
//! On hardware Vulkan drivers supporting `VK_KHR_external_memory_fd` +
//! `VK_EXT_external_memory_dma_buf`, [`DmabufPanelTarget`] allocates a dedicated `VkImage` +
//! `VkDeviceMemory` backed by an exportable Linux DMA-BUF FD and wraps it directly as a
//! `wgpu::Texture` on the shared [`VulkanHostContext`] device. Ownership of `(VkImage,
//! VkDeviceMemory)` transfers to `wgpu-hal` via [`wgpu_hal::vulkan::TextureMemory::Dedicated`] so
//! GPU resources are released only after in-flight command buffers complete, while
//! [`ExportedDmabuf`] owns an [`OwnedFd`] closed cleanly on drop.
//!
//! On software Vulkan (`llvmpipe`) or drivers lacking DMA-BUF export support,
//! [`PanelRenderTarget`] transparently falls back to [`rune::render::Offscreen`] CPU readback
//! ([`PanelRenderOutput::Pixels`]).

use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd};

use ash::vk;
use rune::render::{OFFSCREEN_FORMAT, Offscreen};
use tracing::{debug, warn};

use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::error::GpuError;

/// DRM FourCC for little-endian `R8G8B8A8` (`AB24`, matching `wgpu::TextureFormat::Rgba8Unorm` /
/// `VK_FORMAT_R8G8B8A8_UNORM`).
pub const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

/// DRM FourCC for little-endian `B8G8R8A8` (`AR24`, matching `wgpu::TextureFormat::Bgra8Unorm` /
/// `VK_FORMAT_B8G8R8A8_UNORM`).
pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");

/// Linear (uncompressed row-major) DRM format modifier (`DRM_FORMAT_MOD_LINEAR`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// Invalid / implicit DRM format modifier sentinel (`DRM_FORMAT_MOD_INVALID`).
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Maps a `wgpu::TextureFormat` used by Rune offscreen targets to its matching Vulkan `vk::Format`
/// and Linux DRM FourCC.
///
/// # Errors
/// Returns [`GpuError::DmabufExport`] if `format` is not one of the supported 8-bit RGBA/BGRA
/// formats for DMA-BUF export.
pub fn wgpu_format_to_vk_and_drm(
    format: wgpu::TextureFormat,
) -> Result<(vk::Format, u32), GpuError> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm => Ok((vk::Format::R8G8B8A8_UNORM, DRM_FORMAT_ABGR8888)),
        wgpu::TextureFormat::Rgba8UnormSrgb => Ok((vk::Format::R8G8B8A8_SRGB, DRM_FORMAT_ABGR8888)),
        wgpu::TextureFormat::Bgra8Unorm => Ok((vk::Format::B8G8R8A8_UNORM, DRM_FORMAT_ARGB8888)),
        wgpu::TextureFormat::Bgra8UnormSrgb => Ok((vk::Format::B8G8R8A8_SRGB, DRM_FORMAT_ARGB8888)),
        other => Err(GpuError::DmabufExport(format!(
            "unsupported texture format {other:?} for DMA-BUF export"
        ))),
    }
}

/// Exported Linux DMA-BUF handle and plane-0 metadata suitable for `GlesRenderer::import_dmabuf`.
#[derive(Debug)]
pub struct ExportedDmabuf {
    /// Owned DMA-BUF file descriptor (closed automatically on drop).
    pub fd: OwnedFd,
    /// Surface width in pixels.
    pub width: u32,
    /// Surface height in pixels.
    pub height: u32,
    /// Row stride (pitch) in bytes.
    pub stride: u32,
    /// Plane-0 byte offset within the DMA-BUF.
    pub offset: u32,
    /// DRM FourCC pixel format (e.g. [`DRM_FORMAT_ABGR8888`]).
    pub fourcc: u32,
    /// DRM format modifier (e.g. [`DRM_FORMAT_MOD_LINEAR`]).
    pub modifier: u64,
}

impl ExportedDmabuf {
    /// Duplicates the DMA-BUF file descriptor (`F_DUPFD_CLOEXEC`) into an independent
    /// [`ExportedDmabuf`] handle with identical geometry and format metadata.
    ///
    /// # Errors
    /// Returns [`GpuError::DmabufExport`] if duplicating the file descriptor fails.
    pub fn try_clone(&self) -> Result<Self, GpuError> {
        let fd = rustix::io::fcntl_dupfd_cloexec(&self.fd, 0)
            .map_err(|err| GpuError::DmabufExport(format!("failed to dup DMA-BUF fd: {err}")))?;
        Ok(Self {
            fd,
            width: self.width,
            height: self.height,
            stride: self.stride,
            offset: self.offset,
            fourcc: self.fourcc,
            modifier: self.modifier,
        })
    }

    /// Returns a borrowed view of the DMA-BUF file descriptor.
    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Output produced by rendering an out-of-process Rune panel into its host target.
#[derive(Debug)]
pub enum PanelRenderOutput {
    /// Zero-copy Vulkan external-memory DMA-BUF ready for compositor import.
    Dmabuf(ExportedDmabuf),
    /// Tightly packed RGBA8 pixel fallback from `Offscreen::read`.
    Pixels {
        /// Surface width in pixels.
        width: u32,
        /// Surface height in pixels.
        height: u32,
        /// Tightly packed RGBA8 pixel bytes (`width * height * 4`).
        rgba: Vec<u8>,
    },
}

impl PanelRenderOutput {
    /// Returns the output width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        match self {
            Self::Dmabuf(dmabuf) => dmabuf.width,
            Self::Pixels { width, .. } => *width,
        }
    }

    /// Returns the output height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        match self {
            Self::Dmabuf(dmabuf) => dmabuf.height,
            Self::Pixels { height, .. } => *height,
        }
    }

    /// Returns `true` if this output is a zero-copy DMA-BUF handle.
    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        matches!(self, Self::Dmabuf(_))
    }

    /// Returns the exported DMA-BUF metadata if this output is [`Self::Dmabuf`].
    #[must_use]
    pub const fn as_dmabuf(&self) -> Option<&ExportedDmabuf> {
        match self {
            Self::Dmabuf(dmabuf) => Some(dmabuf),
            Self::Pixels { .. } => None,
        }
    }

    /// Returns tightly packed RGBA8 pixels if this output is [`Self::Pixels`].
    #[must_use]
    pub fn as_pixels(&self) -> Option<&[u8]> {
        match self {
            Self::Dmabuf(_) => None,
            Self::Pixels { rgba, .. } => Some(rgba.as_slice()),
        }
    }
}

/// A `wgpu::Texture` backed by an exportable Vulkan external-memory DMA-BUF image.
pub struct DmabufPanelTarget {
    // Keep `view` before `texture` so views drop before their parent texture.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    dmabuf: ExportedDmabuf,
    width: u32,
    height: u32,
}

impl std::fmt::Debug for DmabufPanelTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmabufPanelTarget")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("dmabuf", &self.dmabuf)
            .finish_non_exhaustive()
    }
}

impl DmabufPanelTarget {
    /// Allocates an exportable Vulkan image matching [`rune::render::OFFSCREEN_FORMAT`] +
    /// dedicated DMA-BUF memory, wraps it as a `wgpu::Texture` on `ctx`, and exports its Linux
    /// DMA-BUF FD and plane layout.
    ///
    /// # Errors
    /// Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0`, or
    /// [`GpuError::DmabufExport`] if the active context or Vulkan driver does not support
    /// DMA-BUF export for [`rune::render::OFFSCREEN_FORMAT`] render targets.
    #[expect(
        unsafe_code,
        reason = "Vulkan external-memory DMA-BUF allocation, FD export, and wgpu-hal texture wrapping require unsafe ash and wgpu-hal calls"
    )]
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

        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let memory_type_index = interop
            .find_memory_type_index(
                mem_reqs.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .or_else(|| {
                interop.find_memory_type_index(
                    mem_reqs.memory_type_bits,
                    vk::MemoryPropertyFlags::empty(),
                )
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

        let (modifier, subresource_aspect) = if used_drm_modifier {
            let modifier_loader = ash::ext::image_drm_format_modifier::Device::new(
                interop.instance(),
                interop.device(),
            );
            let mut props = vk::ImageDrmFormatModifierPropertiesEXT::default();
            // SAFETY: `VK_EXT_image_drm_format_modifier` is enabled and `vk_image` was created
            // with `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT`.
            unsafe {
                modifier_loader.get_image_drm_format_modifier_properties(vk_image, &mut props)
            }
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

        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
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
        let hal_device_guard = unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }
            .ok_or_else(|| {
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

    /// Returns the `wgpu::TextureView` to render Rune panel passes into.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Returns the target width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the target height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns a reference to the master [`ExportedDmabuf`] metadata and FD.
    #[must_use]
    pub const fn dmabuf(&self) -> &ExportedDmabuf {
        &self.dmabuf
    }

    /// Produces a cloned [`ExportedDmabuf`] handle sharing the underlying kernel DMA-BUF buffer.
    ///
    /// # Errors
    /// Returns [`GpuError::DmabufExport`] if duplicating the FD fails.
    pub fn export_dmabuf(&self) -> Result<ExportedDmabuf, GpuError> {
        self.dmabuf.try_clone()
    }
}

/// Panel render target selecting either zero-copy Vulkan DMA-BUF export or `Offscreen` pixel
/// readback fallback.
pub enum PanelRenderTarget {
    /// Zero-copy Vulkan external-memory DMA-BUF target.
    Dmabuf(DmabufPanelTarget),
    /// Standard `wgpu` offscreen render target with CPU RGBA8 readback.
    Offscreen(Offscreen),
}

impl std::fmt::Debug for PanelRenderTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dmabuf(target) => f.debug_tuple("Dmabuf").field(target).finish(),
            Self::Offscreen(offscreen) => f
                .debug_struct("Offscreen")
                .field("width", &offscreen.width)
                .field("height", &offscreen.height)
                .finish(),
        }
    }
}

impl PanelRenderTarget {
    /// Creates a render target for a `(width, height)` panel on `ctx`.
    ///
    /// When `prefer_dmabuf` is `true` and `ctx.supports_dmabuf_export()` is `true`, attempts to
    /// create a [`DmabufPanelTarget`] and transparently falls back to [`Offscreen`] if the driver
    /// rejects external-memory DMA-BUF image creation.
    ///
    /// # Errors
    /// Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0`.
    pub fn new(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        prefer_dmabuf: bool,
    ) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }

        if prefer_dmabuf && ctx.supports_dmabuf_export() {
            match DmabufPanelTarget::new(ctx, width, height) {
                Ok(dmabuf_target) => return Ok(Self::Dmabuf(dmabuf_target)),
                Err(err) => {
                    warn!(
                        width,
                        height,
                        error = %err,
                        "DMA-BUF panel target allocation failed; falling back to Offscreen RGBA8 readback"
                    );
                }
            }
        }

        Ok(Self::Offscreen(Offscreen::new(ctx.device(), width, height)))
    }

    /// Returns the `wgpu::TextureView` to render Rune draw commands into.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        match self {
            Self::Dmabuf(target) => target.view(),
            Self::Offscreen(target) => &target.view,
        }
    }

    /// Returns the target width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        match self {
            Self::Dmabuf(target) => target.width(),
            Self::Offscreen(target) => target.width,
        }
    }

    /// Returns the target height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        match self {
            Self::Dmabuf(target) => target.height(),
            Self::Offscreen(target) => target.height,
        }
    }

    /// Returns `true` if this target uses zero-copy Vulkan DMA-BUF export.
    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        matches!(self, Self::Dmabuf(_))
    }

    /// Returns a reference to the master [`ExportedDmabuf`] handle when this target is backed by
    /// Vulkan external-memory DMA-BUF export.
    #[must_use]
    pub const fn dmabuf(&self) -> Option<&ExportedDmabuf> {
        match self {
            Self::Dmabuf(target) => Some(target.dmabuf()),
            Self::Offscreen(_) => None,
        }
    }

    /// Encodes any post-draw copy commands required before submission (no-op for DMA-BUF targets;
    /// copies into the staging readback buffer for [`Self::Offscreen`]).
    pub fn encode_post_draw(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Self::Offscreen(target) = self {
            target.copy(encoder);
        }
    }

    /// Blocks until the GPU finishes executing `submission` on `ctx` without duplicating any
    /// DMA-BUF file descriptor.
    ///
    /// Used on subsequent frames rendered into an already-exported [`Self::Dmabuf`] target so the
    /// compositor can safely sample the cached `EGLImage` / `GlesTexture` with zero per-frame FD
    /// duplication or re-import churn.
    ///
    /// # Errors
    /// Returns [`GpuError::Poll`] if waiting for GPU completion fails.
    pub fn wait_for_submission(
        &self,
        ctx: &VulkanHostContext,
        submission: wgpu::SubmissionIndex,
    ) -> Result<(), GpuError> {
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|err| GpuError::Poll(err.to_string()))?;
        Ok(())
    }

    /// Completes the submitted frame and produces either a zero-copy [`PanelRenderOutput::Dmabuf`]
    /// or tightly packed [`PanelRenderOutput::Pixels`].
    ///
    /// # Errors
    /// Returns [`GpuError::Poll`] if waiting for GPU completion fails, or
    /// [`GpuError::DmabufExport`] if duplicating the DMA-BUF FD fails.
    pub fn finish_output(
        &self,
        ctx: &VulkanHostContext,
        submission: wgpu::SubmissionIndex,
    ) -> Result<PanelRenderOutput, GpuError> {
        match self {
            Self::Dmabuf(target) => {
                self.wait_for_submission(ctx, submission)?;
                Ok(PanelRenderOutput::Dmabuf(target.export_dmabuf()?))
            }
            Self::Offscreen(target) => {
                let rgba = target.read(ctx.device());
                Ok(PanelRenderOutput::Pixels {
                    width: target.width,
                    height: target.height,
                    rgba,
                })
            }
        }
    }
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
