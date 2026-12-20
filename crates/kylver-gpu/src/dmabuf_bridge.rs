// SPDX-License-Identifier: MIT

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
use crate::format_table::{ClientFormatInfo, DRM_FORMAT_ABGR16161616F};
use crate::scanout_target::ScanoutDmabufDesc;

mod barriers;
mod capture;
mod panel;
pub use barriers::{capture_dst_acquire_barrier, capture_dst_release_barrier};
pub(crate) use barriers::{encode_capture_target_acquire, encode_capture_target_release};
pub(crate) use capture::import_capture_dmabuf_target;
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

/// Maps a `wgpu::TextureFormat` used by offscreen or HDR targets to its matching Vulkan
/// `vk::Format` and Linux DRM FourCC.
///
/// # Errors
/// Returns [`GpuError::DmabufExport`] if `format` is not one of the supported 8-bit RGBA/BGRA or
/// FP16 `Rgba16Float` formats for DMA-BUF export.
pub fn wgpu_format_to_vk_and_drm(
    format: wgpu::TextureFormat,
) -> Result<(vk::Format, u32), GpuError> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm => Ok((vk::Format::R8G8B8A8_UNORM, DRM_FORMAT_ABGR8888)),
        wgpu::TextureFormat::Rgba8UnormSrgb => Ok((vk::Format::R8G8B8A8_SRGB, DRM_FORMAT_ABGR8888)),
        wgpu::TextureFormat::Bgra8Unorm => Ok((vk::Format::B8G8R8A8_UNORM, DRM_FORMAT_ARGB8888)),
        wgpu::TextureFormat::Bgra8UnormSrgb => Ok((vk::Format::B8G8R8A8_SRGB, DRM_FORMAT_ARGB8888)),
        wgpu::TextureFormat::Rgba16Float => {
            Ok((vk::Format::R16G16B16A16_SFLOAT, DRM_FORMAT_ABGR16161616F))
        }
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
