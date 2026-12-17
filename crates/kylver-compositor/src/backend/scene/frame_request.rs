// SPDX-License-Identifier: MIT

//! Destination and submission options for a Stage B frame.

use super::{
    OutputRenderTargetSpec, StageBRenderOptions, StageBScanoutSubmission,
    lock_render::SpecialFrameTarget, targets::PooledRenderTarget, types::StageBSubmitHooks,
};

/// Destination view and optional backing texture for a Stage B frame.
#[derive(Clone, Copy)]
pub struct FrameRenderTarget<'a> {
    pub(super) view: &'a wgpu::TextureView,
    pub(super) texture: Option<&'a wgpu::Texture>,
    pub(super) format: wgpu::TextureFormat,
}

impl<'a> FrameRenderTarget<'a> {
    /// The texture, when available, allows sampling the destination for backdrop effects.
    #[must_use]
    pub fn new(
        view: &'a wgpu::TextureView,
        texture: Option<&'a wgpu::Texture>,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            view,
            texture,
            format,
        }
    }

    /// Render a frame using the output's geometry and color settings.
    #[must_use]
    pub fn output(
        self,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
    ) -> FrameRenderRequest<'a> {
        FrameRenderRequest {
            target: self,
            spec,
            options,
            hooks: StageBSubmitHooks::Scanout(StageBScanoutSubmission::default()),
        }
    }
}

impl<'a> From<&'a PooledRenderTarget> for FrameRenderTarget<'a> {
    fn from(target: &'a PooledRenderTarget) -> Self {
        Self::new(&target.view, Some(&target.texture), target.format)
    }
}

/// A frame built with [`FrameRenderTarget::output`] for [`super::StageBSceneHost::render_frame`].
pub struct FrameRenderRequest<'a> {
    pub(super) target: FrameRenderTarget<'a>,
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) options: StageBRenderOptions,
    pub(super) hooks: StageBSubmitHooks<'a>,
}

impl<'a> FrameRenderRequest<'a> {
    /// Replace submission hooks with command buffers bracketing the scene submission.
    #[must_use]
    pub fn with_commands(
        mut self,
        pre: Option<wgpu::CommandBuffer>,
        post: Option<wgpu::CommandBuffer>,
    ) -> Self {
        self.hooks = StageBSubmitHooks::CommandBuffers { pre, post };
        self
    }

    /// Replace submission hooks with merged scanout barriers and explicit sync.
    #[must_use]
    pub fn with_scanout(mut self, scanout: StageBScanoutSubmission<'a>) -> Self {
        self.hooks = StageBSubmitHooks::Scanout(scanout);
        self
    }

    pub(super) fn into_special_target(self) -> SpecialFrameTarget<'a> {
        SpecialFrameTarget {
            view: self.target.view,
            format: self.target.format,
            spec: self.spec,
            options: self.options,
            hooks: self.hooks,
        }
    }
}
