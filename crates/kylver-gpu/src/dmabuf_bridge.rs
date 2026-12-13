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

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};

use ash::vk;
use rune::render::{OFFSCREEN_FORMAT, Offscreen};
use tracing::{debug, warn};

use crate::client_import::{DmabufPlaneDesc, MAX_DMABUF_PLANES};
use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::error::GpuError;
use crate::format_table::ClientFormatInfo;
use crate::scanout_target::ScanoutDmabufDesc;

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

// ============================================================================
// Client Destination DMA-BUF Import & Foreign-Queue Barriers for Capture Blit
// ============================================================================

/// Capabilities confirmed for a DRM format modifier when importing a client-supplied DMA-BUF as a
/// zero-copy screen-capture destination target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureModifierCaps {
    /// Whether `VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT` is supported (enables
    /// [`wgpu::TextureUsages::RENDER_ATTACHMENT`] for the single-pass WGSL capture blit shader).
    pub supports_color_attachment: bool,
    /// Whether `VK_FORMAT_FEATURE_TRANSFER_DST_BIT` is supported (enables
    /// [`wgpu::TextureUsages::COPY_DST`] for direct `copy_texture_to_texture` fast paths).
    pub supports_transfer_dst: bool,
}

/// Validates a requested `(modifier, plane_count, is_disjoint)` tuple against driver-reported
/// `VkDrmFormatModifierPropertiesEXT` entries for a capture destination DMA-BUF format.
///
/// Requires at least one of `VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT` or
/// `VK_FORMAT_FEATURE_TRANSFER_DST_BIT`, exact `drmFormatModifierPlaneCount` match, and
/// `VK_FORMAT_FEATURE_DISJOINT_BIT` when `is_disjoint` is `true`.
///
/// # Errors
/// Returns [`GpuError::DmabufImport`] if the modifier is unsupported, lacks both
/// `COLOR_ATTACHMENT` and `TRANSFER_DST`, mismatches `plane_count`, or lacks `DISJOINT` for
/// disjoint planes.
pub fn validate_capture_modifier_props(
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
    props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Result<CaptureModifierCaps, GpuError> {
    let entry = props
        .iter()
        .find(|prop| prop.drm_format_modifier == modifier)
        .ok_or_else(|| {
            GpuError::DmabufImport(format!(
                "capture DMA-BUF modifier {modifier:#x} is not supported by the active Vulkan driver"
            ))
        })?;

    let features = entry.drm_format_modifier_tiling_features;
    let supports_color_attachment = features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
    let supports_transfer_dst = features.contains(vk::FormatFeatureFlags::TRANSFER_DST);
    if !supports_color_attachment && !supports_transfer_dst {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF modifier {modifier:#x} lacks both COLOR_ATTACHMENT and TRANSFER_DST"
        )));
    }

    let expected_planes = usize::try_from(entry.drm_format_modifier_plane_count).unwrap_or(0);
    if plane_count != expected_planes {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF plane count {plane_count} does not match driver drmFormatModifierPlaneCount {expected_planes} for modifier {modifier:#x}"
        )));
    }

    if is_disjoint && !features.contains(vk::FormatFeatureFlags::DISJOINT) {
        return Err(GpuError::DmabufImport(format!(
            "disjoint capture DMA-BUF planes requested for modifier {modifier:#x}, but driver lacks VK_FORMAT_FEATURE_DISJOINT_BIT"
        )));
    }

    Ok(CaptureModifierCaps {
        supports_color_attachment,
        supports_transfer_dst,
    })
}

/// Active Vulkan layout/access mode selected for an [`ImportedCaptureTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureTargetAccessMode {
    /// Target is acquired into `TRANSFER_DST_OPTIMAL` for `copy_texture_to_texture`.
    CopyDst,
    /// Target is acquired into `COLOR_ATTACHMENT_OPTIMAL` for the WGSL blit render pass.
    RenderAttachment,
}

/// Temporarily imported client-supplied Linux DMA-BUF wrapped as a writable `wgpu::Texture`
/// (`RENDER_ATTACHMENT` and/or `COPY_DST`) for zero-copy GPU-to-DMA-BUF capture blits.
pub(crate) struct ImportedCaptureTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    raw_image: vk::Image,
    supports_copy_dst: bool,
    supports_render_attachment: bool,
    access_mode: CaptureTargetAccessMode,
}

impl ImportedCaptureTarget {
    #[must_use]
    pub(crate) const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    #[must_use]
    pub(crate) const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[must_use]
    pub(crate) const fn supports_copy_dst(&self) -> bool {
        self.supports_copy_dst
    }

    #[must_use]
    pub(crate) const fn supports_render_attachment(&self) -> bool {
        self.supports_render_attachment
    }

    #[must_use]
    pub(crate) const fn access_mode(&self) -> CaptureTargetAccessMode {
        self.access_mode
    }
}

/// Builds a `VkImageMemoryBarrier` acquiring queue-family ownership of a capture destination
/// `VkImage` from `VK_QUEUE_FAMILY_FOREIGN_EXT` into `queue_family_index` and transitioning its
/// layout from `UNDEFINED` to either `TRANSFER_DST_OPTIMAL` (`for_copy_dst == true`) or
/// `COLOR_ATTACHMENT_OPTIMAL` (`for_copy_dst == false`).
pub fn capture_dst_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
    for_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    build_capture_dst_acquire_barrier(
        image,
        vk::QUEUE_FAMILY_FOREIGN_EXT,
        queue_family_index,
        for_copy_dst,
    )
}

/// Builds a `VkImageMemoryBarrier` releasing queue-family ownership of a capture destination
/// `VkImage` from `queue_family_index` back to `VK_QUEUE_FAMILY_FOREIGN_EXT` and transitioning its
/// layout from either `TRANSFER_DST_OPTIMAL` (`from_copy_dst == true`) or
/// `COLOR_ATTACHMENT_OPTIMAL` (`from_copy_dst == false`) to `GENERAL` for client DMA-BUF reading.
pub fn capture_dst_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
    from_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    build_capture_dst_release_barrier(
        image,
        vk::QUEUE_FAMILY_FOREIGN_EXT,
        queue_family_index,
        from_copy_dst,
    )
}

fn build_capture_dst_acquire_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
    for_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    let (src_qf, dst_qf) = if external_queue_family == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (external_queue_family, local_queue_family)
    };
    let (dst_access, new_layout) = if for_copy_dst {
        (
            vk::AccessFlags::TRANSFER_WRITE,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        )
    } else {
        (
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        )
    };
    vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::empty())
        .dst_access_mask(dst_access)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(new_layout)
        .src_queue_family_index(src_qf)
        .dst_queue_family_index(dst_qf)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn build_capture_dst_release_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
    from_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    let (src_qf, dst_qf) = if external_queue_family == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (local_queue_family, external_queue_family)
    };
    let (src_access, old_layout) = if from_copy_dst {
        (
            vk::AccessFlags::TRANSFER_WRITE,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        )
    } else {
        (
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        )
    };
    vk::ImageMemoryBarrier::default()
        .src_access_mask(src_access)
        .dst_access_mask(vk::AccessFlags::empty())
        .old_layout(old_layout)
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(src_qf)
        .dst_queue_family_index(dst_qf)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn select_capture_external_queue_family(ctx: &VulkanHostContext) -> u32 {
    if ctx.supports_dmabuf_export() {
        if ctx.capabilities().supports_queue_family_foreign {
            vk::QUEUE_FAMILY_FOREIGN_EXT
        } else {
            vk::QUEUE_FAMILY_EXTERNAL
        }
    } else {
        vk::QUEUE_FAMILY_IGNORED
    }
}

/// Encodes a standalone `wgpu::CommandBuffer` containing the foreign-queue acquire barrier for
/// `target`, ready to submit immediately before the capture copy or blit pass.
#[must_use]
#[expect(
    unsafe_code,
    reason = "recording a capture destination acquire barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
pub(crate) fn encode_capture_target_acquire(
    ctx: &VulkanHostContext,
    target: &ImportedCaptureTarget,
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() || target.raw_image == vk::Image::null() {
        return None;
    }
    let interop = ctx.interop()?;
    let for_copy_dst = matches!(target.access_mode, CaptureTargetAccessMode::CopyDst);
    let external_qf = select_capture_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let barrier = [build_capture_dst_acquire_barrier(
        target.raw_image,
        external_qf,
        local_qf,
        for_copy_dst,
    )];
    let dst_stage = if for_copy_dst {
        vk::PipelineStageFlags::TRANSFER
    } else {
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
    };

    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-capture-dst-acquire-barrier"),
        });

    let record = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`; we never
        // manually destroy the returned command buffer.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        if cmd_buf == vk::CommandBuffer::null() {
            return false;
        }
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`,
        // `external_qf` was selected against `ctx.capabilities()`, and `target.raw_image` is alive
        // for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barrier,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    let recorded = unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) };
    recorded.then(|| encoder.finish())
}

/// Encodes a standalone `wgpu::CommandBuffer` containing the foreign-queue release barrier for
/// `target`, ready to submit immediately after the capture copy or blit pass.
#[must_use]
#[expect(
    unsafe_code,
    reason = "recording a capture destination release barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
pub(crate) fn encode_capture_target_release(
    ctx: &VulkanHostContext,
    target: &ImportedCaptureTarget,
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() || target.raw_image == vk::Image::null() {
        return None;
    }
    let interop = ctx.interop()?;
    let from_copy_dst = matches!(target.access_mode, CaptureTargetAccessMode::CopyDst);
    let external_qf = select_capture_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let barrier = [build_capture_dst_release_barrier(
        target.raw_image,
        external_qf,
        local_qf,
        from_copy_dst,
    )];
    let src_stage = if from_copy_dst {
        vk::PipelineStageFlags::TRANSFER
    } else {
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
    };

    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-capture-dst-release-barrier"),
        });

    let record = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`; we never
        // manually destroy the returned command buffer.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        if cmd_buf == vk::CommandBuffer::null() {
            return false;
        }
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`,
        // `external_qf` was selected against `ctx.capabilities()`, and `target.raw_image` is alive
        // for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                src_stage,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barrier,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    let recorded = unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) };
    recorded.then(|| encoder.finish())
}

/// Imports a pre-validated client-supplied destination [`ScanoutDmabufDesc`] into `ctx` as an
/// [`ImportedCaptureTarget`] with `RENDER_ATTACHMENT` and/or `COPY_DST` usages.
#[expect(
    unsafe_code,
    reason = "importing a client capture destination DMA-BUF into Vulkan external memory and wrapping it as a wgpu::Texture requires unsafe ash and wgpu-hal calls"
)]
pub(crate) fn import_capture_dmabuf_target(
    ctx: &VulkanHostContext,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    prefer_copy_dst: bool,
) -> Result<ImportedCaptureTarget, GpuError> {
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

    let use_drm_modifier =
        ctx.capabilities().supports_drm_format_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    if !use_drm_modifier {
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
    }

    let is_disjoint = if use_drm_modifier {
        capture_planes_are_disjoint(desc.planes)?
    } else {
        false
    };

    let modifier_caps = if use_drm_modifier {
        query_and_validate_capture_modifier(
            interop,
            format_info.vk_format,
            desc.modifier,
            desc.planes.len(),
            is_disjoint,
        )?
    } else {
        CaptureModifierCaps {
            supports_color_attachment: true,
            supports_transfer_dst: true,
        }
    };

    let (vk_image, supports_render_attachment, supports_copy_dst) = create_capture_vk_image(
        interop,
        desc,
        format_info,
        use_drm_modifier,
        is_disjoint,
        modifier_caps,
        prefer_copy_dst,
    )?;

    // Declare `memory_guard` BEFORE `image_guard` so on any error unwind `image_guard` destroys
    // `VkImage` before `memory_guard` frees any bound `VkDeviceMemory` (Vulkan spec order).
    let mut memory_guard = VkCaptureMemoryListGuard::new(interop.device());
    let mut image_guard = VkCaptureImageGuard::new(interop.device(), vk_image);

    let ext_mem_fd =
        ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());

    if is_disjoint {
        for (plane_idx, plane) in desc.planes.iter().enumerate() {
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

            let vk_memory = allocate_capture_dmabuf_memory(
                interop,
                &ext_mem_fd,
                plane.fd,
                mem_reqs2.memory_requirements,
                None,
            )?;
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
    } else {
        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let vk_memory = allocate_capture_dmabuf_memory(
            interop,
            &ext_mem_fd,
            desc.planes[0].fd,
            mem_reqs,
            Some(vk_image),
        )?;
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
    }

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

    // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
    // underlying `wgpu_hal::vulkan::Device`.
    let hal_device_guard =
        unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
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
            .create_texture_from_hal::<wgpu_hal::api::Vulkan>(hal_texture, &wgpu_desc, initial_uses)
    };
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
    modifier: u64,
    plane_count: usize,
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
        modifier,
        plane_count,
        is_disjoint,
        &raw_props[..actual_count],
    )
}

#[expect(
    unsafe_code,
    reason = "creating a capture destination DMA-BUF VkImage and checking linear subresource layout require unsafe ash calls"
)]
fn create_capture_vk_image(
    interop: &VulkanInteropHandles,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    use_drm_modifier: bool,
    is_disjoint: bool,
    modifier_caps: CaptureModifierCaps,
    prefer_copy_dst: bool,
) -> Result<(vk::Image, bool, bool), GpuError> {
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

    let mut usage_attempts: Vec<(vk::ImageUsageFlags, bool, bool)> = Vec::with_capacity(3);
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

    if use_drm_modifier {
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
        for &(usage, render_att, copy_dst) in &usage_attempts {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(desc.modifier)
                .plane_layouts(active_layouts);
            let create_info = vk::ImageCreateInfo::default()
                .flags(base_flags)
                .image_type(vk::ImageType::TYPE_2D)
                .format(format_info.vk_format)
                .extent(extent)
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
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

        return Err(GpuError::DmabufImport(format!(
            "vkCreateImage (capture DRM_FORMAT_MODIFIER_EXT {:#x}) failed: {}",
            desc.modifier,
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )));
    }

    let tilings: &[vk::ImageTiling] = if desc.modifier == DRM_FORMAT_MOD_LINEAR {
        &[vk::ImageTiling::LINEAR]
    } else {
        &[vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR]
    };

    let mut last_err = None;
    for &tiling in tilings {
        for &(usage, render_att, copy_dst) in &usage_attempts {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let create_info = vk::ImageCreateInfo::default()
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
                .push_next(&mut ext_mem_info);

            // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
            // `ext_mem_info` lives on the stack across the call.
            match unsafe { interop.device().create_image(&create_info, None) } {
                Ok(image) => {
                    if tiling == vk::ImageTiling::LINEAR {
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
                        if layout.offset != 0
                            || layout.row_pitch != u64::from(desc.planes[0].stride)
                        {
                            return Err(GpuError::DmabufImport(format!(
                                "linear capture DMA-BUF layout mismatch: driver expects offset={}, row_pitch={}, client supplied offset={}, stride={}",
                                layout.offset,
                                layout.row_pitch,
                                desc.planes[0].offset,
                                desc.planes[0].stride
                            )));
                        }
                        if let Some(owned) = guard.disarm() {
                            return Ok((owned, render_att, copy_dst));
                        }
                        return Err(GpuError::DmabufImport(
                            "capture linear VkImage guard disarmed unexpectedly".to_owned(),
                        ));
                    }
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

#[expect(
    unsafe_code,
    reason = "querying DMA-BUF FD memory properties and importing an external FD into VkDeviceMemory require unsafe ash calls"
)]
fn allocate_capture_dmabuf_memory(
    interop: &VulkanInteropHandles,
    ext_mem_fd: &ash::khr::external_memory_fd::Device,
    plane_fd: BorrowedFd<'_>,
    mem_reqs: vk::MemoryRequirements,
    dedicated_image: Option<vk::Image>,
) -> Result<vk::DeviceMemory, GpuError> {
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
                GpuError::DmabufImport(format!("vkAllocateMemory (capture import) failed: {err}"))
            }
        })?;

    // Vulkan now owns `raw_fd`; release Rust's `OwnedFd` without closing it.
    let _transferred_fd = dup_fd.into_raw_fd();

    Ok(vk_memory)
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
