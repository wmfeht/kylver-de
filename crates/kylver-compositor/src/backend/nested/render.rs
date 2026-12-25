// SPDX-License-Identifier: MIT

//! Acquire, composite, capture and present one nested frame.

use super::{
    NestedDpmsRenderAction, SurfaceAcquireAction, SurfaceAcquireIssue, bootstrap::NestedBackend,
    build_nested_output_render_spec,
};
use crate::{
    backend::scene::{
        FrameRenderTarget, OutputRenderTargetSpec, StageBRenderOptions, StageBScanoutSubmission,
    },
    logind::SleepInhibitState,
    presentation::{
        FrameContents, LastVBlankSample, PendingPresentationFeedbacks,
        compute_presentation_refresh, current_clock_duration, mode_frame_interval,
    },
    state::KylverState,
};
use kylver_gpu::GpuError;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameResult {
    /// Swapchain captures and visible callbacks were both serviced.
    PresentedScene(Duration),
    /// No scene reached the swapchain; captures still need an offscreen pass.
    Offscreen,
    GpuLost,
}

struct AcquiredFrame {
    frame: wgpu::SurfaceTexture,
    suboptimal: bool,
}

struct ScenePresentMeta {
    target_spec: OutputRenderTargetSpec,
    is_hdr: bool,
    rendered_locked_frame: bool,
    badge: Option<std::num::NonZeroU64>,
    suboptimal: bool,
    contents: FrameContents,
}

impl NestedBackend {
    pub(super) fn render(&mut self, action: NestedDpmsRenderAction) -> anyhow::Result<FrameResult> {
        let should_render = match action {
            NestedDpmsRenderAction::RenderScene => self.prepare_scene(),
            NestedDpmsRenderAction::RenderBlackClear => true,
            NestedDpmsRenderAction::PauseRedraw => false,
        };
        let result = if self.graphics.panel_host.gpu_lost() {
            self.ack_idle();
            FrameResult::GpuLost
        } else if !should_render {
            self.ack_idle();
            FrameResult::Offscreen
        } else {
            self.draw(action)
        };
        if should_render && !matches!(result, FrameResult::PresentedScene(_)) {
            self.state.invalidate_broker_badge();
        }
        if result == FrameResult::GpuLost || self.graphics.panel_host.gpu_lost() {
            self.recover_gpu()?;
        } else if result == FrameResult::Offscreen {
            self.capture_offscreen()?;
        }
        Ok(result)
    }

    /// A recording deadline may fall between two swapchain frames.
    pub(super) fn capture_offscreen(&mut self) -> anyhow::Result<()> {
        if !self.graphics.panel_host.gpu_lost() {
            self.state.process_wgpu_captures(
                &mut self.graphics.scene,
                &mut self.graphics.panel_host,
                None,
                false,
            );
        }
        if self.graphics.panel_host.gpu_lost() {
            self.recover_gpu()?;
        }
        Ok(())
    }

    fn recover_gpu(&mut self) -> anyhow::Result<()> {
        self.state.invalidate_broker_badge();
        self.graphics
            .recover(&mut self.state, &mut self.input_adapter, &self.window)?;
        self.needs_redraw = true;
        Ok(())
    }

    fn ack_idle(&mut self) {
        if !self.power.is_on() {
            self.state.ack_headless_shell_frames();
            if self.power.black_presented && self.state.is_session_lock_secure() {
                self.locked_frame_submitted = true;
            }
        }
        self.flush_frame_dones();
    }

    pub(super) fn flush_frame_dones(&mut self) {
        self.state.shell.flush_frame_dones();
        self.state.rune_surfaces.flush_frame_dones();
    }

    fn prepare_scene(&mut self) -> bool {
        if self.power.is_on() && self.state.flush_pending_atlas_resync() {
            self.needs_redraw = true;
        }
        let animating = self.state.tick_animations();
        if self.state.take_needs_redraw() {
            self.needs_redraw = true;
        }
        let deco_updated = self.graphics.scene.sync_window_decorations(
            self.graphics.panel_host.context(),
            self.graphics.panel_host.context_generation(),
            &mut self.state,
        );
        let wallpaper_updated = self.graphics.scene.sync_wallpaper(&self.state);

        let animating_or_dirty =
            self.needs_redraw || animating || self.state.night_light.is_toggle_ramping();
        animating_or_dirty || deco_updated || wallpaper_updated || self.scene_has_pending_work()
    }

    fn scene_has_pending_work(&self) -> bool {
        self.state.shell.has_pending_commits()
            || self.state.shell.any_wants_next_frame()
            || self.state.rune_surfaces.has_pending_commits()
            || self.state.rune_surfaces.any_wants_next_frame()
            || self.graphics.scene.has_active_crossfades()
            || self.state.session_lock.has_pending_locked_outputs()
    }

    fn draw(&mut self, action: NestedDpmsRenderAction) -> FrameResult {
        let acquired = match self.graphics.surface_host.acquire_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => {
                self.graphics.recovery.record_acquire_ok();
                AcquiredFrame {
                    frame,
                    suboptimal: false,
                }
            }
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                let _ = self.graphics.recovery.record_acquire_issue(
                    SurfaceAcquireIssue::Suboptimal,
                    self.graphics.panel_host.gpu_lost(),
                );
                AcquiredFrame {
                    frame,
                    suboptimal: true,
                }
            }
            other => return self.acquire_failed(surface_issue(other)),
        };
        let view = acquired
            .frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        if action == NestedDpmsRenderAction::RenderBlackClear {
            self.present_black(acquired, view)
        } else {
            self.render_scene(acquired, view)
        }
    }

    fn acquire_failed(&mut self, issue: SurfaceAcquireIssue) -> FrameResult {
        match self
            .graphics
            .recovery
            .record_acquire_issue(issue, self.graphics.panel_host.gpu_lost())
        {
            SurfaceAcquireAction::Reconfigure => {
                debug!(target: super::LOG_TARGET, ?issue, "nested wgpu::Surface outdated; reconfiguring");

                self.reconfigure();
            }
            SurfaceAcquireAction::RecreateSurface => {
                warn!(target: super::LOG_TARGET, ?issue, "nested wgpu::Surface lost; recreating surface");

                let size = self.sync_dimensions();
                if let Err(err) = self.graphics.surface_host.recreate(
                    self.graphics.panel_host.context(),
                    &self.window,
                    size,
                ) {
                    warn!(target: super::LOG_TARGET, error = %err,
                        "recreating nested wgpu::Surface failed; escalating to GPU_LOST recovery"
                    );

                    return FrameResult::GpuLost;
                }
                self.graphics.recovery.record_surface_recreated();
            }
            SurfaceAcquireAction::SkipFrame => {
                debug!(target: super::LOG_TARGET, ?issue, "nested wgpu::Surface skipped frame");
            }
            SurfaceAcquireAction::TriggerGpuLost => {
                warn!(target: super::LOG_TARGET, ?issue,
                    "nested wgpu::Surface failure; triggering GPU_LOST recovery"
                );

                return FrameResult::GpuLost;
            }
        }
        self.needs_redraw = true;
        FrameResult::Offscreen
    }

    fn reconfigure(&mut self) {
        let (w, h) = self.sync_dimensions();
        self.graphics
            .surface_host
            .reconfigure_with_size(self.graphics.panel_host.context(), w, h);
        self.graphics.recovery.record_reconfigured();
    }

    fn present_black(
        &mut self,
        acquired: AcquiredFrame,
        frame_view: wgpu::TextureView,
    ) -> FrameResult {
        let AcquiredFrame { frame, suboptimal } = acquired;
        let mut encoder = self
            .graphics
            .panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-nested-dpms-black-clear"),
            });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kylver-nested-dpms-black-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &frame_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        self.graphics
            .panel_host
            .context()
            .queue()
            .submit(std::iter::once(encoder.finish()));
        drop(frame_view);

        if self.graphics.panel_host.gpu_lost() {
            drop(frame);
            return FrameResult::GpuLost;
        }
        self.present(frame);
        self.power
            .presented_black(&mut self.state, &mut self.needs_redraw);
        self.state.ack_headless_shell_frames();
        self.flush_frame_dones();
        if suboptimal {
            self.reconfigure();
            self.power.repaint_black();
        }
        FrameResult::Offscreen
    }

    fn present(&self, frame: wgpu::SurfaceTexture) -> Duration {
        self.window.pre_present_notify();
        let before_swap = Instant::now();
        self.graphics.panel_host.context().queue().present(frame);
        before_swap.elapsed()
    }

    fn render_scene_frame(
        &mut self,
        target: FrameRenderTarget<'_>,
        meta: &mut ScenePresentMeta,
    ) -> Result<crate::backend::scene::StageBFrameReport, GpuError> {
        let mut request = target
            .output(
                meta.target_spec,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .with_scanout(StageBScanoutSubmission {
                contents: Some(&mut meta.contents),
                ..Default::default()
            });
        if meta.is_hdr {
            request = request.with_hdr_scene_target(&mut self.graphics.hdr_scene_target);
        } else {
            self.graphics.hdr_scene_target = None;
        }
        self.graphics
            .scene
            .render_frame(&mut self.state, &mut self.graphics.panel_host, request)
    }

    fn render_scene(
        &mut self,
        acquired: AcquiredFrame,
        frame_view: wgpu::TextureView,
    ) -> FrameResult {
        let AcquiredFrame { frame, suboptimal } = acquired;
        let target_spec =
            build_nested_output_render_spec(&self.state, self.graphics.surface_host.size());
        let is_hdr = crate::backend::scene::output_id_is_hdr(&self.state, target_spec.output_id);
        let mut meta = ScenePresentMeta {
            target_spec,
            is_hdr,
            rendered_locked_frame: self.state.core.is_locked(),
            badge: self.state.broker_badge_epoch(),
            suboptimal,
            contents: FrameContents::default(),
        };
        let presentation_feedbacks =
            PendingPresentationFeedbacks::collect_visible(&self.state, false, false);
        let target = FrameRenderTarget::new(
            &frame_view,
            Some(&frame.texture),
            self.graphics.surface_host.format(),
        );
        let render_res = self.render_scene_frame(target, &mut meta);
        drop(frame_view);

        finalize_nested_render_result(render_res, self.graphics.panel_host.gpu_lost(), |_report| {
            self.complete_scene_present(frame, presentation_feedbacks, meta)
        })
    }

    fn complete_scene_present(
        &mut self,
        frame: wgpu::SurfaceTexture,
        presentation_feedbacks: PendingPresentationFeedbacks,
        meta: ScenePresentMeta,
    ) -> FrameResult {
        // Reuse the linear BT.2020 `Rgba16Float` scene target in HDR mode (or the rendered
        // swapchain texture directly in SDR mode) before `present()` consumes `frame`.
        let capture_src = if meta.is_hdr {
            self.graphics
                .hdr_scene_target
                .as_ref()
                .map(|t| (&t.texture, t.format, (t.width, t.height)))
        } else {
            Some((
                &frame.texture,
                self.graphics.surface_host.format(),
                self.graphics.surface_host.size(),
            ))
        };
        self.state.process_wgpu_captures(
            &mut self.graphics.scene,
            &mut self.graphics.panel_host,
            capture_src,
            false,
        );

        if self.graphics.panel_host.gpu_lost() {
            drop(frame);
            drop(presentation_feedbacks);
            return FrameResult::GpuLost;
        }
        let swap = self.present(frame);
        if self.state.broker_activity {
            record_badge_on_present(
                &mut self.state,
                &meta.target_spec,
                meta.badge,
                !meta.suboptimal
                    && self.window.has_focus()
                    && self.window.is_minimized() != Some(true),
            );
        }
        let confirmed = self.deliver_feedback(
            presentation_feedbacks,
            meta.rendered_locked_frame,
            meta.contents,
        );
        self.finish_scene(confirmed, meta.suboptimal);
        FrameResult::PresentedScene(swap)
    }

    fn deliver_feedback(
        &mut self,
        presentation_feedbacks: PendingPresentationFeedbacks,
        rendered_locked_frame: bool,
        frame_contents: FrameContents,
    ) -> bool {
        let present_time = current_clock_duration(self.state.presentation_clock_id());
        let refresh_mhz =
            u32::try_from(self.state.last_output_refresh_mhz.max(1_000)).unwrap_or(60_000);
        let refresh = compute_presentation_refresh(mode_frame_interval(refresh_mhz), false);
        let mut confirmed_session_lock = false;
        if let Some(primary) = self.state.primary_output() {
            let output_id = primary.id;
            let wl_output = primary.wl_output.clone();
            presentation_feedbacks.deliver_with_flags(
                &wl_output,
                present_time,
                refresh,
                0,
                wp_presentation_feedback::Kind::empty(),
            );
            let _ = self.state.record_output_frame(
                output_id,
                LastVBlankSample {
                    timestamp: present_time,
                    sequence: 0,
                },
                frame_contents.clone(),
            );
            let _ = self
                .state
                .record_nested_presentation(output_id, frame_contents);
            if rendered_locked_frame {
                confirmed_session_lock = self.state.mark_output_locked_frame_presented(output_id);
            }
        } else {
            let _ = presentation_feedbacks.discard();
        }

        confirmed_session_lock
    }

    fn finish_scene(&mut self, confirmed_session_lock: bool, suboptimal: bool) {
        self.graphics.panel_host.advance_frame();
        let _ = self.graphics.panel_host.reclaim_idle_renderers(120);
        self.state.record_presented_frame();
        self.locked_frame_submitted = self.state.is_session_lock_secure();
        if self.locked_frame_submitted
            && matches!(
                self.session.logind.sleep_state(),
                SleepInhibitState::WaitingForLock { .. }
            )
        {
            let _ = self
                .session
                .logind
                .poll(&mut self.state, true, Instant::now());
        }
        self.state.send_visible_frame_callbacks();

        self.flush_frame_dones();
        if suboptimal {
            self.reconfigure();
            self.needs_redraw = true;
        } else {
            self.needs_redraw = confirmed_session_lock;
        }
    }
}

pub(super) fn finalize_nested_render_result<T>(
    render_res: Result<T, GpuError>,
    gpu_lost: bool,
    on_success: impl FnOnce(T) -> FrameResult,
) -> FrameResult {
    match render_res {
        Ok(report) => on_success(report),
        Err(err) => classify_nested_render_error(&err, gpu_lost),
    }
}

fn classify_nested_render_error(err: &GpuError, gpu_lost: bool) -> FrameResult {
    if matches!(err, GpuError::DeviceLost) {
        warn!(target: super::LOG_TARGET, "Stage B nested render returned GpuError::DeviceLost");
        return FrameResult::GpuLost;
    }
    warn!(target: super::LOG_TARGET, error = %err, "Stage B nested frame render failed");
    if gpu_lost {
        FrameResult::GpuLost
    } else {
        FrameResult::Offscreen
    }
}

pub(super) fn record_badge_on_present(
    state: &mut KylverState,
    target: &OutputRenderTargetSpec,
    badge: Option<std::num::NonZeroU64>,
    visible: bool,
) {
    let matches_output = state
        .primary_output_info()
        .is_some_and(|out| (out.width, out.height) == target.physical_size);
    state.record_broker_badge_frames(|id| {
        badge.filter(|_| visible && matches_output && id == target.output_id)
    });
}

fn surface_issue(other: wgpu::CurrentSurfaceTexture) -> SurfaceAcquireIssue {
    match other {
        wgpu::CurrentSurfaceTexture::Outdated => SurfaceAcquireIssue::Outdated,
        wgpu::CurrentSurfaceTexture::Lost => SurfaceAcquireIssue::Lost,
        wgpu::CurrentSurfaceTexture::Timeout => SurfaceAcquireIssue::Timeout,
        wgpu::CurrentSurfaceTexture::Occluded => SurfaceAcquireIssue::Occluded,
        wgpu::CurrentSurfaceTexture::Validation => SurfaceAcquireIssue::Validation,
        wgpu::CurrentSurfaceTexture::Success(_) | wgpu::CurrentSurfaceTexture::Suboptimal(_) => {
            unreachable!()
        }
    }
}
