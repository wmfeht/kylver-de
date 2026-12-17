// SPDX-License-Identifier: MIT

//! Nested swapchain configuration, acquisition policy and surface lifetime.

use kylver_gpu::{GpuError, VulkanHostContext};
use std::sync::Arc;
use winit::window::Window;

/// Non-optimal surface acquisition outcomes returned by `wgpu::Surface::get_current_texture()`
/// (`wgpu` [`wgpu::CurrentSurfaceTexture`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAcquireIssue {
    /// A texture was acquired, but the swapchain is suboptimal and should be reconfigured after
    /// presenting.
    Suboptimal,
    /// Swapchain configuration is outdated (`CurrentSurfaceTexture::Outdated`).
    Outdated,
    /// Surface was lost (`CurrentSurfaceTexture::Lost`).
    Lost,
    /// Surface acquisition timed out (`CurrentSurfaceTexture::Timeout`).
    Timeout,
    /// Window is occluded or minimized (`CurrentSurfaceTexture::Occluded`).
    Occluded,
    /// Validation error occurred during surface acquisition (`CurrentSurfaceTexture::Validation`).
    Validation,
}

/// Recovery action selected when acquiring the next `wgpu::SurfaceTexture` reports a
/// [`SurfaceAcquireIssue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceAcquireAction {
    /// Reconfigure the existing `wgpu::Surface` (`Outdated` or `Suboptimal`).
    Reconfigure,
    /// Recreate and reconfigure the `wgpu::Surface` on the active device (`Lost` when the device
    /// is still healthy).
    RecreateSurface,
    /// Skip this frame without tearing down the surface or GPU context (`Timeout` or `Occluded`).
    SkipFrame,
    /// Trigger full Stage B `GPU_LOST` recovery (when the device is lost or `Validation` fails).
    TriggerGpuLost,
}

/// Stateful tracker for `wgpu::Surface` acquire failures and recovery transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SurfaceRecoveryState {
    consecutive_skips: u32,
    reconfigure_count: u64,
    surface_recreate_count: u64,
    gpu_reset_count: u64,
    pending_reconfigure: bool,
    pending_surface_recreate: bool,
    pending_gpu_lost: bool,
}

impl SurfaceRecoveryState {
    /// Creates a clean [`SurfaceRecoveryState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            consecutive_skips: 0,
            reconfigure_count: 0,
            surface_recreate_count: 0,
            gpu_reset_count: 0,
            pending_reconfigure: false,
            pending_surface_recreate: false,
            pending_gpu_lost: false,
        }
    }

    /// Records a clean `CurrentSurfaceTexture::Success` acquisition.
    pub const fn record_acquire_ok(&mut self) {
        self.consecutive_skips = 0;
        self.pending_reconfigure = false;
        self.pending_surface_recreate = false;
    }

    /// Classifies `issue` (given `device_lost`), updates recovery counters/flags, and returns the
    /// [`SurfaceAcquireAction`] the frame loop should execute.
    pub const fn record_acquire_issue(
        &mut self,
        issue: SurfaceAcquireIssue,
        device_lost: bool,
    ) -> SurfaceAcquireAction {
        let action = classify_surface_issue(issue, device_lost);
        match action {
            SurfaceAcquireAction::Reconfigure => {
                self.consecutive_skips = 0;
                self.pending_reconfigure = true;
            }
            SurfaceAcquireAction::RecreateSurface => {
                self.consecutive_skips = 0;
                self.pending_surface_recreate = true;
            }
            SurfaceAcquireAction::SkipFrame => {
                self.consecutive_skips = self.consecutive_skips.saturating_add(1);
            }
            SurfaceAcquireAction::TriggerGpuLost => {
                self.consecutive_skips = 0;
                self.pending_gpu_lost = true;
            }
        }
        action
    }

    /// Marks a surface reconfigure pass complete.
    pub const fn record_reconfigured(&mut self) {
        self.pending_reconfigure = false;
        self.reconfigure_count = self.reconfigure_count.saturating_add(1);
    }

    /// Marks a surface recreation pass complete.
    pub const fn record_surface_recreated(&mut self) {
        self.pending_surface_recreate = false;
        self.pending_reconfigure = false;
        self.surface_recreate_count = self.surface_recreate_count.saturating_add(1);
    }

    /// Marks a full `GPU_LOST` recovery pass complete.
    pub const fn record_gpu_reset(&mut self) {
        self.consecutive_skips = 0;
        self.pending_reconfigure = false;
        self.pending_surface_recreate = false;
        self.pending_gpu_lost = false;
        self.gpu_reset_count = self.gpu_reset_count.saturating_add(1);
    }

    /// Returns whether a surface reconfigure is currently pending.
    #[must_use]
    pub const fn pending_reconfigure(&self) -> bool {
        self.pending_reconfigure
    }

    /// Returns whether a surface recreation is currently pending.
    #[must_use]
    pub const fn pending_surface_recreate(&self) -> bool {
        self.pending_surface_recreate
    }

    /// Returns whether a `GPU_LOST` reset is currently pending.
    #[must_use]
    pub const fn pending_gpu_lost(&self) -> bool {
        self.pending_gpu_lost
    }

    /// Returns the number of consecutive skipped timeout/occluded frames since the last success.
    #[must_use]
    pub const fn consecutive_skips(&self) -> u32 {
        self.consecutive_skips
    }

    /// Returns the total number of surface reconfigurations performed.
    #[must_use]
    pub const fn reconfigure_count(&self) -> u64 {
        self.reconfigure_count
    }

    /// Returns the total number of surface recreations performed without full device reset.
    #[must_use]
    pub const fn surface_recreate_count(&self) -> u64 {
        self.surface_recreate_count
    }

    /// Returns the total number of completed `GPU_LOST` recoveries.
    #[must_use]
    pub const fn gpu_reset_count(&self) -> u64 {
        self.gpu_reset_count
    }
}

/// Classifies a [`SurfaceAcquireIssue`] into its deterministic nested-backend recovery action.
///
/// A lost surface can be recreated unless the device itself was lost.
///
/// ```
/// use kylver_compositor::backend::nested::{
///     SurfaceAcquireAction, SurfaceAcquireIssue, classify_surface_issue,
/// };
///
/// const ACTION: SurfaceAcquireAction = classify_surface_issue(SurfaceAcquireIssue::Lost, false);
/// assert_eq!(ACTION, SurfaceAcquireAction::RecreateSurface);
/// assert_eq!(
///     classify_surface_issue(SurfaceAcquireIssue::Lost, true),
///     SurfaceAcquireAction::TriggerGpuLost,
/// );
/// ```
#[must_use]
pub const fn classify_surface_issue(
    issue: SurfaceAcquireIssue,
    device_lost: bool,
) -> SurfaceAcquireAction {
    if device_lost {
        return SurfaceAcquireAction::TriggerGpuLost;
    }
    match issue {
        SurfaceAcquireIssue::Suboptimal | SurfaceAcquireIssue::Outdated => {
            SurfaceAcquireAction::Reconfigure
        }
        SurfaceAcquireIssue::Lost => SurfaceAcquireAction::RecreateSurface,
        SurfaceAcquireIssue::Timeout | SurfaceAcquireIssue::Occluded => {
            SurfaceAcquireAction::SkipFrame
        }
        SurfaceAcquireIssue::Validation => SurfaceAcquireAction::TriggerGpuLost,
    }
}

/// Builds a [`wgpu::SurfaceConfiguration`] for the nested `winit` presentation surface from its
/// [`wgpu::SurfaceCapabilities`] and physical pixel dimensions `(width, height)`.
///
/// Selection rules:
/// - **Format:** prefers linear `Bgra8Unorm`, then `Rgba8Unorm`, then the first advertised format.
/// - **Present mode:** prefers `Fifo`, then `Mailbox`, then the first advertised mode (falling
///   back to `Fifo` if empty).
/// - **Usage:** always includes `RENDER_ATTACHMENT`, and adds `COPY_SRC` when advertised by
///   `surface_caps.usages`.
/// - **Alpha mode:** prefers `Opaque`, then `Auto`, then the first advertised alpha mode (falling
///   back to `Auto` if empty).
/// - **Dimensions:** clamped to at least `1×1` so minimized/zero-size events never panic
///   `wgpu::Surface::configure`.
///
/// # Errors
/// Returns [`GpuError::SurfacePresent`] if `surface_caps.formats` is empty.
pub fn build_nested_surface_config(
    surface_caps: &wgpu::SurfaceCapabilities,
    width: u32,
    height: u32,
) -> Result<wgpu::SurfaceConfiguration, GpuError> {
    if surface_caps.formats.is_empty() {
        return Err(GpuError::SurfacePresent(
            "wgpu surface reported no supported texture formats".to_owned(),
        ));
    }

    let format = [
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
    ]
    .into_iter()
    .find(|candidate| surface_caps.formats.contains(candidate))
    .unwrap_or(surface_caps.formats[0]);

    let present_mode = [wgpu::PresentMode::Fifo, wgpu::PresentMode::Mailbox]
        .into_iter()
        .find(|candidate| surface_caps.present_modes.contains(candidate))
        .or_else(|| surface_caps.present_modes.first().copied())
        .unwrap_or(wgpu::PresentMode::Fifo);

    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if surface_caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
        usage |= wgpu::TextureUsages::COPY_SRC;
    }

    let alpha_mode = [
        wgpu::CompositeAlphaMode::Opaque,
        wgpu::CompositeAlphaMode::Auto,
    ]
    .into_iter()
    .find(|candidate| surface_caps.alpha_modes.contains(candidate))
    .or_else(|| surface_caps.alpha_modes.first().copied())
    .unwrap_or(wgpu::CompositeAlphaMode::Auto);

    Ok(wgpu::SurfaceConfiguration {
        usage,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: width.max(1),
        height: height.max(1),
        present_mode,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: Vec::new(),
    })
}

/// Owned `wgpu::Surface<'static>` wrapper keeping configuration and clean teardown order explicit
/// during resize, surface invalidation, and `GPU_LOST` recovery.
pub(super) struct NestedSurfaceHost {
    surface: Option<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
}

impl NestedSurfaceHost {
    pub(super) fn new(
        ctx: &VulkanHostContext,
        window: &Arc<Window>,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        let surface = ctx
            .wgpu_instance()
            .create_surface(Arc::clone(window))
            .map_err(|err| GpuError::SurfacePresent(format!("create_surface failed: {err}")))?;
        let caps = surface.get_capabilities(ctx.adapter());
        let config = build_nested_surface_config(&caps, width, height)?;
        surface.configure(ctx.device(), &config);
        Ok(Self {
            surface: Some(surface),
            config,
        })
    }

    pub(super) const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    pub(super) const fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    pub(super) fn resize(&mut self, ctx: &VulkanHostContext, width: u32, height: u32) {
        let clamped_w = width.max(1);
        let clamped_h = height.max(1);
        if self.config.width == clamped_w && self.config.height == clamped_h {
            return;
        }
        self.config.width = clamped_w;
        self.config.height = clamped_h;
        if let Some(ref surface) = self.surface {
            surface.configure(ctx.device(), &self.config);
        }
    }

    pub(super) fn reconfigure_with_size(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
    ) {
        let clamped_w = width.max(1);
        let clamped_h = height.max(1);
        self.config.width = clamped_w;
        self.config.height = clamped_h;
        if let Some(ref surface) = self.surface {
            let caps = surface.get_capabilities(ctx.adapter());
            if let Ok(updated) = build_nested_surface_config(&caps, clamped_w, clamped_h) {
                self.config = updated;
            }
            surface.configure(ctx.device(), &self.config);
        }
    }

    pub(super) fn acquire_current_texture(&self) -> wgpu::CurrentSurfaceTexture {
        match &self.surface {
            Some(surface) => surface.get_current_texture(),
            None => wgpu::CurrentSurfaceTexture::Lost,
        }
    }

    pub(super) fn drop_surface(&mut self) {
        self.surface = None;
    }

    pub(super) fn recreate(
        &mut self,
        ctx: &VulkanHostContext,
        window: &Arc<Window>,
        (width, height): (u32, u32),
    ) -> Result<(), GpuError> {
        self.surface = None;
        let replacement = Self::new(ctx, window, width, height)?;
        *self = replacement;
        Ok(())
    }
}
