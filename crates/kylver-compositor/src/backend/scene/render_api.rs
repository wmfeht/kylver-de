//! Public Stage B frame-rendering entry points on [`StageBSceneHost`].
//!
//! These thin public wrappers preserve the exact Stage B single-pass and per-output
//! presentation contracts and forward into [`StageBSceneHost::render_output_frame_into_view_inner`].

use kylver_gpu::{GpuError, MemfdPanelHost};

#[cfg(doc)]
use kylver_core::WindowPose;
#[cfg(doc)]
use kylver_gpu::{BackdropBlurPipeline, SceneCompositor};

use super::StageBSceneHost;
use super::render_frame::FrameRenderRequest;
use super::types::{
    OutputRenderTargetSpec, StageBFrameReport, StageBRenderOptions, StageBScanoutSubmission,
    StageBSubmitHooks,
};
use crate::state::KylverState;

impl StageBSceneHost {
    /// Encodes and submits a complete Stage B compositor frame into `target_view` in **one**
    /// `wgpu::Queue::submit` batch (`[acquire_cmd?, scene_and_blur_cmd, release_cmd?]`).
    ///
    /// Includes:
    /// 1. Synchronizing queued `kylver-shell` panel commits and encoding dirty Rune panel passes
    ///    into the shared `CommandEncoder`.
    /// 2. Base scene composite (theme `surface.base` clear, back-to-front windows with full 2D
    ///    [`WindowPose`], concentric SDF corner clipping, grow-pad strips, zero-copy resize
    ///    crossfades, in-compositor `kylver-ssd` chrome, popups, and X11 override-redirect
    ///    windows).
    /// 3. Scissor-clipped frosted-glass backdrop blur and drop shadows for visible shell panels
    ///    (automatically routing through a pooled intermediate texture when `target_texture` lacks
    ///    [`wgpu::TextureUsages::TEXTURE_BINDING`], such as a `wgpu::SurfaceTexture`).
    /// 4. Software/client pointer cursor and foreign-queue DMA-BUF acquire/release barriers.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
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

    /// Encodes and submits a complete Stage B compositor frame into `target_view` along with
    /// optional caller-provided `pre_submit_cmd` / `post_submit_cmd` command buffers (e.g. DRM
    /// scanout foreign-queue acquire and release barriers) in **one** `wgpu::Queue::submit` call:
    /// `[pre_submit_cmd?, dmabuf_acquire?, scene_and_blur, dmabuf_release?, post_submit_cmd?]`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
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

    /// Encodes and submits a complete per-output Stage B compositor frame into `target_view` in
    /// **one** `wgpu::Queue::submit` batch according to `spec` (output workspace filtering,
    /// global-to-local logical origin subtraction, fractional scaling, all 8 `OutputTransform`
    /// orientations, aspect-preserving `mirror_source` letterboxing/pillarboxing, HiDPI SSD
    /// rasterization, rotated/scaled backdrop blur, and optional post-composite CTM color
    /// correction).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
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

    /// Encodes and submits a complete per-output Stage B compositor frame into `target_view` along
    /// with optional caller-provided `pre_submit_cmd` / `post_submit_cmd` command buffers in
    /// **one** `wgpu::Queue::submit` call.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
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
        self.render_output_frame_into_view_inner(
            state,
            panel_host,
            FrameRenderRequest {
                target_view,
                target_texture,
                target_format,
                spec,
                options,
                hooks: StageBSubmitHooks::CommandBuffers {
                    pre: pre_submit_cmd,
                    post: post_submit_cmd,
                },
            },
        )
    }

    /// Encodes and submits a complete per-output Stage B compositor frame into `target_view` with
    /// merged pre-scene/post-scene scanout + client DMA-BUF barrier encoders (`5 -> 3`
    /// `CommandEncoder`s) and optional staged explicit-sync wait/signal semaphores (`3 -> 1`
    /// `vkQueueSubmit`).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], [`GpuError::SyncObj`],
    /// or any encoding/renderer initialization error from [`MemfdPanelHost`], [`SceneCompositor`],
    /// or [`BackdropBlurPipeline`].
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
        self.render_output_frame_into_view_inner(
            state,
            panel_host,
            FrameRenderRequest {
                target_view,
                target_texture,
                target_format,
                spec,
                options,
                hooks: StageBSubmitHooks::Scanout(scanout),
            },
        )
    }
}
