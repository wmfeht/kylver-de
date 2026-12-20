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
            hdr_scene_target: None,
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
    pub(super) hdr_scene_target: Option<&'a mut Option<PooledRenderTarget>>,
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

    /// Attach a caller-owned linear optical BT.2020 `Rgba16Float` scene target slot so HDR
    /// compositing can reuse it across frames without borrowing `StageBSceneHost`.
    #[must_use]
    pub(crate) fn with_hdr_scene_target(
        mut self,
        target: &'a mut Option<PooledRenderTarget>,
    ) -> Self {
        self.hdr_scene_target = Some(target);
        self
    }

    pub(super) fn into_special_target(self) -> SpecialFrameTarget<'a> {
        SpecialFrameTarget {
            view: self.target.view,
            format: self.target.format,
            spec: self.spec,
            options: self.options,
            hooks: self.hooks,
            hdr_scene_target: self.hdr_scene_target,
        }
    }
}
