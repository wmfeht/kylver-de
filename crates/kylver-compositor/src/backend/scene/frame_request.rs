// SPDX-License-Identifier: MIT

use super::{
    OutputRenderTargetSpec, StageBRenderOptions, StageBScanoutSubmission,
    lock_render::SpecialFrameTarget, targets::PooledRenderTarget, types::StageBSubmitHooks,
};
use kylver_gpu::wgpu;

#[derive(Clone, Copy)]
pub struct FrameRenderTarget<'a> {
    pub(super) view: &'a wgpu::TextureView,
    pub(super) texture: Option<&'a wgpu::Texture>,
    pub(super) format: wgpu::TextureFormat,
}

impl<'a> FrameRenderTarget<'a> {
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
            is_offscreen_capture: false,
        }
    }
}

impl<'a> From<&'a PooledRenderTarget> for FrameRenderTarget<'a> {
    fn from(target: &'a PooledRenderTarget) -> Self {
        Self::new(&target.view, Some(&target.texture), target.format)
    }
}

pub struct FrameRenderRequest<'a> {
    pub(super) target: FrameRenderTarget<'a>,
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) options: StageBRenderOptions,
    pub(super) hooks: StageBSubmitHooks<'a>,
    pub(super) hdr_scene_target: Option<&'a mut Option<PooledRenderTarget>>,
    pub(super) is_offscreen_capture: bool,
}

impl<'a> FrameRenderRequest<'a> {
    #[must_use]
    pub fn with_commands(
        mut self,
        pre: Option<wgpu::CommandBuffer>,
        post: Option<wgpu::CommandBuffer>,
    ) -> Self {
        self.hooks = StageBSubmitHooks::CommandBuffers {
            pre: pre.map(Box::new),
            post: post.map(Box::new),
        };
        self
    }

    #[must_use]
    pub fn with_scanout(mut self, scanout: StageBScanoutSubmission<'a>) -> Self {
        self.hooks = StageBSubmitHooks::Scanout(scanout);
        self
    }

    #[must_use]
    pub(crate) fn with_hdr_scene_target(
        mut self,
        target: &'a mut Option<PooledRenderTarget>,
    ) -> Self {
        self.hdr_scene_target = Some(target);
        self
    }

    #[must_use]
    pub(super) fn with_offscreen_capture(mut self, offscreen: bool) -> Self {
        self.is_offscreen_capture = offscreen;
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
            is_offscreen_capture: self.is_offscreen_capture,
        }
    }
}
