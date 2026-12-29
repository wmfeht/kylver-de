// SPDX-License-Identifier: MIT

use crate::wgpu;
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
mod hdr_scene;
mod panel;
mod recording_ring;
pub use barriers::{
    CaptureTargetContents, capture_dst_acquire_barrier, capture_dst_acquire_barrier_with_contents,
    capture_dst_release_barrier,
};
pub(crate) use barriers::{record_capture_target_acquire, record_capture_target_release};
pub(crate) use capture::import_capture_dmabuf_target;
pub use hdr_scene::{
    ExportedHdrSceneSlot, HDR_SCENE_SLOT_FORMAT, encode_hdr_scene_acquire,
    encode_hdr_scene_release, record_hdr_scene_acquire, record_hdr_scene_release,
};
pub use recording_ring::{PackedRecordingRingPool, PackedRecordingRingSlot};
pub const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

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

#[derive(Debug)]
pub struct ExportedDmabuf {
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub fourcc: u32,
    pub modifier: u64,
}

impl ExportedDmabuf {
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

    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

#[derive(Debug)]
pub enum PanelRenderOutput {
    Dmabuf(ExportedDmabuf),
    Pixels {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

impl PanelRenderOutput {
    #[must_use]
    pub const fn width(&self) -> u32 {
        match self {
            Self::Dmabuf(dmabuf) => dmabuf.width,
            Self::Pixels { width, .. } => *width,
        }
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        match self {
            Self::Dmabuf(dmabuf) => dmabuf.height,
            Self::Pixels { height, .. } => *height,
        }
    }

    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        matches!(self, Self::Dmabuf(_))
    }

    #[must_use]
    pub const fn as_dmabuf(&self) -> Option<&ExportedDmabuf> {
        match self {
            Self::Dmabuf(dmabuf) => Some(dmabuf),
            Self::Pixels { .. } => None,
        }
    }

    #[must_use]
    pub fn as_pixels(&self) -> Option<&[u8]> {
        match self {
            Self::Dmabuf(_) => None,
            Self::Pixels { rgba, .. } => Some(rgba.as_slice()),
        }
    }
}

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
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn dmabuf(&self) -> &ExportedDmabuf {
        &self.dmabuf
    }

    pub fn export_dmabuf(&self) -> Result<ExportedDmabuf, GpuError> {
        self.dmabuf.try_clone()
    }
}

pub enum PanelRenderTarget {
    Dmabuf(DmabufPanelTarget),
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

    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        match self {
            Self::Dmabuf(target) => target.view(),
            Self::Offscreen(target) => &target.view,
        }
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        match self {
            Self::Dmabuf(target) => target.width(),
            Self::Offscreen(target) => target.width,
        }
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        match self {
            Self::Dmabuf(target) => target.height(),
            Self::Offscreen(target) => target.height,
        }
    }

    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        matches!(self, Self::Dmabuf(_))
    }

    #[must_use]
    pub const fn dmabuf(&self) -> Option<&ExportedDmabuf> {
        match self {
            Self::Dmabuf(target) => Some(target.dmabuf()),
            Self::Offscreen(_) => None,
        }
    }

    pub fn encode_post_draw(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Self::Offscreen(target) = self {
            target.copy(encoder);
        }
    }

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

// Client Destination DMA-BUF Import & Foreign-Queue Barriers for Capture Blit

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureModifierCaps {
    pub supports_color_attachment: bool,
    pub supports_transfer_dst: bool,
}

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

pub(crate) struct ImportedCaptureTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    raw_image: vk::Image,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    supports_copy_dst: bool,
    supports_render_attachment: bool,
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
    pub(crate) const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub(crate) const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub(crate) const fn fourcc(&self) -> u32 {
        self.fourcc
    }

    #[must_use]
    pub(crate) const fn modifier(&self) -> u64 {
        self.modifier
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
    pub(crate) const fn matches_desc(&self, desc: &ScanoutDmabufDesc<'_>) -> bool {
        self.width == desc.width
            && self.height == desc.height
            && self.fourcc == desc.fourcc
            && self.modifier == desc.modifier
    }

    #[must_use]
    pub(crate) const fn supports_strategy(&self, for_copy_dst: bool) -> bool {
        if for_copy_dst {
            self.supports_copy_dst
        } else {
            self.supports_render_attachment
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn new_test(
        ctx: &VulkanHostContext,
        (width, height): (u32, u32),
        (fourcc, modifier): (u32, u64),
        format: wgpu::TextureFormat,
        (supports_copy_dst, supports_render_attachment): (bool, bool),
    ) -> Self {
        let mut usage = wgpu::TextureUsages::COPY_SRC;
        let mut vk_usage = vk::ImageUsageFlags::TRANSFER_SRC;
        if supports_copy_dst {
            usage |= wgpu::TextureUsages::COPY_DST;
            vk_usage |= vk::ImageUsageFlags::TRANSFER_DST;
        }
        if supports_render_attachment {
            usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
            vk_usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
        }
        let desc = wgpu::TextureDescriptor {
            label: Some("kylver-test-capture-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        };
        let (texture, raw_image) =
            crate::device::external_image::create_test_external_texture(ctx, &desc, vk_usage);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            texture,
            raw_image: raw_image.unwrap_or(vk::Image::null()),
            width,
            height,
            fourcc,
            modifier,
            supports_copy_dst,
            supports_render_attachment,
        }
    }
}
