// SPDX-License-Identifier: MIT

//! Allocation and sampling of panel backing targets.

use std::fmt;

use rune::render::OFFSCREEN_FORMAT;

use super::PanelTargetMode;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{ExportedDmabuf, PanelRenderTarget};
use crate::error::GpuError;

/// Direct `wgpu::Texture` backing a panel in [`PanelTargetMode::InternalTexture`] mode.
pub(super) struct InternalPanelTexture {
    // Field order is load-bearing: `view` MUST drop before `texture` so the `wgpu::TextureView`
    // is always released before its parent `wgpu::Texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl fmt::Debug for InternalPanelTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InternalPanelTexture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl InternalPanelTexture {
    fn new(ctx: &VulkanHostContext, width: u32, height: u32) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let format = OFFSCREEN_FORMAT;
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-panel-internal-tex"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Self {
            view,
            texture,
            width,
            height,
            format,
        })
    }
}

/// Internal panel backing target supporting both Stage A (`PanelRenderTarget`) and Stage B
/// (`InternalTexture`) allocation modes without altering `dmabuf_bridge`.
#[derive(Debug)]
pub(super) enum PanelBackingTarget {
    Legacy(PanelRenderTarget),
    InternalTexture(InternalPanelTexture),
}

impl PanelBackingTarget {
    pub(super) fn new(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        mode: PanelTargetMode,
    ) -> Result<Self, GpuError> {
        match mode {
            PanelTargetMode::DmabufOrPixels => Ok(Self::Legacy(PanelRenderTarget::new(
                ctx, width, height, true,
            )?)),
            PanelTargetMode::OffscreenPixels => Ok(Self::Legacy(PanelRenderTarget::new(
                ctx, width, height, false,
            )?)),
            PanelTargetMode::InternalTexture => Ok(Self::InternalTexture(
                InternalPanelTexture::new(ctx, width, height)?,
            )),
        }
    }

    pub(super) const fn render_view(&self) -> &wgpu::TextureView {
        match self {
            Self::Legacy(target) => target.view(),
            Self::InternalTexture(target) => &target.view,
        }
    }

    pub(super) const fn sampleable_view(&self) -> Option<&wgpu::TextureView> {
        match self {
            Self::InternalTexture(target) => Some(&target.view),
            Self::Legacy(PanelRenderTarget::Dmabuf(target)) => Some(target.view()),
            Self::Legacy(PanelRenderTarget::Offscreen(_)) => None,
        }
    }

    pub(super) const fn internal_texture(&self) -> Option<&wgpu::Texture> {
        match self {
            Self::InternalTexture(target) => Some(&target.texture),
            Self::Legacy(_) => None,
        }
    }

    pub(super) const fn format(&self) -> wgpu::TextureFormat {
        match self {
            Self::InternalTexture(target) => target.format,
            Self::Legacy(_) => OFFSCREEN_FORMAT,
        }
    }

    pub(super) const fn is_dmabuf(&self) -> bool {
        match self {
            Self::Legacy(target) => target.is_dmabuf(),
            Self::InternalTexture(_) => false,
        }
    }

    pub(super) const fn exported_dmabuf(&self) -> Option<&ExportedDmabuf> {
        match self {
            Self::Legacy(PanelRenderTarget::Dmabuf(target)) => Some(target.dmabuf()),
            Self::Legacy(PanelRenderTarget::Offscreen(_)) | Self::InternalTexture(_) => None,
        }
    }

    pub(super) const fn is_internal_texture(&self) -> bool {
        matches!(self, Self::InternalTexture(_))
    }
}
