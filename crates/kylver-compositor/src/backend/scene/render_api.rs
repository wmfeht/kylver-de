// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use kylver_gpu::{GpuError, MemfdPanelHost};

#[cfg(doc)]
use kylver_core::WindowPose;
#[cfg(doc)]
use kylver_gpu::{BackdropBlurPipeline, SceneCompositor};

use super::types::{
    OutputRenderTargetSpec, StageBFrameReport, StageBRenderOptions, StageBScanoutSubmission,
};
use super::{FrameRenderTarget, StageBSceneHost};
use crate::state::KylverState;

impl StageBSceneHost {
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the Stage B single-pass presentation contract threading state, panel host, target view/texture/format, size, and options"
    )]
    pub fn render_frame_into_view(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        options: StageBRenderOptions,
    ) -> Result<StageBFrameReport, GpuError> {
        self.render_frame_into_view_with_cmds(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            output_size,
            options,
            None,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches the Stage B single-submit presentation contract threading state, panel host, target, options, and optional pre/post barrier commands"
    )]
    pub fn render_frame_into_view_with_cmds(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        options: StageBRenderOptions,
        pre_submit_cmd: Option<wgpu::CommandBuffer>,
        post_submit_cmd: Option<wgpu::CommandBuffer>,
    ) -> Result<StageBFrameReport, GpuError> {
        let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), output_size);
        self.render_output_frame_into_view_with_cmds(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            spec,
            options,
            pre_submit_cmd,
            post_submit_cmd,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches the per-output Stage B presentation contract threading state, panel host, target view/texture/format, output target spec, and options"
    )]
    pub fn render_output_frame_into_view(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
    ) -> Result<StageBFrameReport, GpuError> {
        self.render_output_frame_into_view_with_scanout(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            spec,
            options,
            StageBScanoutSubmission::default(),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches the per-output Stage B single-submit presentation contract with optional pre/post barrier command buffers"
    )]
    pub fn render_output_frame_into_view_with_cmds(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        pre_submit_cmd: Option<wgpu::CommandBuffer>,
        post_submit_cmd: Option<wgpu::CommandBuffer>,
    ) -> Result<StageBFrameReport, GpuError> {
        let request = FrameRenderTarget::new(target_view, target_texture, target_format)
            .output(spec, options)
            .with_commands(pre_submit_cmd, post_submit_cmd);
        self.render_frame(state, panel_host, request)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches the per-output Stage B single-submit presentation contract with merged scanout barriers and explicit sync"
    )]
    pub fn render_output_frame_into_view_with_scanout(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        scanout: StageBScanoutSubmission<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        let request = FrameRenderTarget::new(target_view, target_texture, target_format)
            .output(spec, options)
            .with_scanout(scanout);
        self.render_frame(state, panel_host, request)
    }
}
