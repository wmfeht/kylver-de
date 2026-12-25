// SPDX-License-Identifier: MIT

//! Direct Scanout candidate and overlay blocker evaluation for per-output Stage B frames.

use std::time::Instant;

use kylver_core::{DecorationStyle, OutputCoreState, OutputId, Rect, WindowId, WindowPose};
use kylver_gpu::{
    DirectScanoutDecision, DirectScanoutFallbackReason, OutputScanoutCaps, OutputTransform,
    OverlayBlocker, OverlayBlockerKind, ScanoutCandidateSurface, evaluate_direct_scanout,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole};
use smithay::{
    backend::{allocator::Buffer as _, renderer::utils::with_renderer_surface_state},
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    wayland::{
        compositor::{BufferAssignment, SurfaceAttributes, with_states},
        dmabuf::get_dmabuf,
    },
};

use crate::{
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    ssd_input::build_ssd_window_spec_with_policy,
    state::{KylverState, resolve_committed_surface_size},
    xwayland::ManagedWindow,
};

use super::{
    StageBSceneHost,
    panels::{panel_belongs_to_output, panel_geometry_rect},
    quads::surface_has_subsurfaces,
    surface_extract::map_smithay_transform,
    types::{CURSOR_HEIGHT, CURSOR_WIDTH},
};

/// Output geometry and plane capabilities for one direct scanout decision.
#[derive(Clone, Copy)]
pub struct ScanoutRequest<'a> {
    /// Output whose workspace and fullscreen state should be evaluated.
    pub output_id: OutputId,
    /// Position and extent of the output in global logical coordinates.
    pub logical_rect: Rect,
    /// Hardware capabilities, scale, transform, and color overrides for this output.
    pub caps: &'a OutputScanoutCaps,
}

impl<'a> ScanoutRequest<'a> {
    /// Fall back to the physical mode and scale when the focused output is not registered.
    #[must_use]
    pub fn focused(state: &KylverState, caps: &'a OutputScanoutCaps) -> Self {
        let output_id = state.core.focused_output();
        let logical_rect = state
            .core
            .output(output_id)
            .map(|o| o.logical_rect)
            .unwrap_or_else(|| fallback_logical_rect_from_caps(caps));
        Self {
            output_id,
            logical_rect,
            caps,
        }
    }
}

/// Context shared across blocker and candidate collection passes during Direct Scanout evaluation.
struct ScanoutEvalContext<'a> {
    state: &'a KylverState,
    output_id: OutputId,
    core_output: Option<&'a OutputCoreState>,
    logical_rect: Rect,
    caps: &'a OutputScanoutCaps,
    multi_output: bool,
    has_fullscreen: bool,
}

fn opaque_blocker(kind: OverlayBlockerKind, rect: Rect) -> OverlayBlocker {
    OverlayBlocker {
        kind,
        rect,
        visible: true,
        blur_px: 0,
        opacity_u8: u8::MAX,
    }
}

fn has_active_capture_blocker(host: &StageBSceneHost, state: &KylverState) -> bool {
    let screenshot_busy =
        state.capture.has_work_due() || state.capture.is_frozen() || host.has_frozen_frames();
    let stream_busy = state.capture.is_recording()
        || state.has_active_image_copy_captures()
        || state.image_capture.has_in_flight_frames();
    screenshot_busy || stream_busy
}

fn has_interactive_motion_blocker(host: &StageBSceneHost, state: &KylverState) -> bool {
    let window_motion = state.core.active_grab().is_some() || host.has_active_crossfades();
    let global_motion = state.core.is_overview_active() || state.reconciler.is_workspace_sliding();
    window_motion || global_motion
}

fn classify_panel_blocker_kind(
    panel: &crate::shell_protocol::ShellPanelRecord,
) -> OverlayBlockerKind {
    match panel.panel_key.as_str() {
        CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY => OverlayBlockerKind::CaptureOverlay,
        _ => match panel.role {
            PanelRole::Notification => OverlayBlockerKind::NotificationToast,
            PanelRole::Hud => OverlayBlockerKind::HudOrOsd,
            PanelRole::Modal => OverlayBlockerKind::BackdropScrim,
            _ => OverlayBlockerKind::ShellPanel,
        },
    }
}

fn panel_awaits_idle_commit(panel: &crate::shell_protocol::ShellPanelRecord) -> bool {
    panel.awaiting_commit && panel.pending_commit.is_none()
}

fn panel_blocks_scanout(
    panel: &crate::shell_protocol::ShellPanelRecord,
    ctx: &ScanoutEvalContext<'_>,
) -> bool {
    if panel_awaits_idle_commit(panel)
        || !panel_belongs_to_output(panel, ctx.state, ctx.output_id, ctx.core_output)
    {
        return false;
    }
    let hidden_by_fullscreen =
        ctx.has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
    let behind_windows = matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom);
    !hidden_by_fullscreen && !behind_windows
}

fn push_panel_blockers(ctx: &ScanoutEvalContext<'_>, blockers: &mut Vec<OverlayBlocker>) {
    for panel in ctx.state.shell.visible_panels_front_to_back() {
        if !panel_blocks_scanout(panel, ctx) {
            continue;
        }
        // Visible Rune shell panels composite at full quad alpha (1.0) so foreground
        // text/icons/scrim stay rendered even when glass metadata reports `opacity_u8 == 0`
        // and `blur_px == 0`. Clamp blocker opacity to at least 1 so direct scanout never
        // bypasses a visible panel (e.g. an exclusive-keyboard Start Menu at 0% panel fill).
        let blocker_opacity = if panel.visible {
            panel.last_glass.opacity_u8.max(1)
        } else {
            panel.last_glass.opacity_u8
        };
        blockers.push(OverlayBlocker {
            kind: classify_panel_blocker_kind(panel),
            rect: logical_to_physical_scanout_rect(panel_geometry_rect(panel), ctx.caps),
            visible: panel.visible,
            blur_px: panel.last_glass.blur_px,
            opacity_u8: blocker_opacity,
        });
    }
}

fn push_x11_and_ime_blockers(ctx: &ScanoutEvalContext<'_>, blockers: &mut Vec<OverlayBlocker>) {
    let (origin_x, origin_y) = (ctx.logical_rect.x, ctx.logical_rect.y);
    for or_win in &ctx.state.override_redirect_windows {
        if !or_win.alive() {
            continue;
        }
        let geo = ctx.state.x11_surface_logical_rect(or_win);
        if geo.width > 0.0 && geo.height > 0.0 {
            let local_rect = Rect::new(geo.x - origin_x, geo.y - origin_y, geo.width, geo.height);
            blockers.push(opaque_blocker(
                OverlayBlockerKind::ShellPanel,
                logical_to_physical_scanout_rect(local_rect, ctx.caps),
            ));
        }
    }

    if ctx.state.core.is_locked() {
        return;
    }
    let ime_popups = if ctx.multi_output {
        ctx.state.ime.visible_popups_for_output(ctx.output_id)
    } else {
        ctx.state.ime.visible_popups()
    };
    for popup in ime_popups {
        let popup_size = resolve_committed_surface_size(
            popup.surface.wl_surface(),
            ctx.state.track_renderer_buffers,
            None,
        );
        let (w, h) = popup_size.map_or((1, 1), |sz| (sz.width.max(1), sz.height.max(1)));
        let local_rect = Rect::new(
            popup.origin.x as f32,
            popup.origin.y as f32,
            w as f32,
            h as f32,
        );
        blockers.push(opaque_blocker(
            OverlayBlockerKind::ShellPanel,
            logical_to_physical_scanout_rect(local_rect, ctx.caps),
        ));
    }
}

fn push_cursor_and_bell_blockers(ctx: &ScanoutEvalContext<'_>, blockers: &mut Vec<OverlayBlocker>) {
    let force_default_cursor = ctx.state.shell.has_visible_overlay_or_launcher();
    let pointer_hidden = ctx.state.is_pointer_locked()
        || matches!(ctx.state.cursor_status, CursorImageStatus::Hidden);
    let cursor_hidden = !force_default_cursor && pointer_hidden;
    if !cursor_hidden {
        let local_cursor = Rect::new(
            ctx.state.pointer_location.x as f32 - ctx.logical_rect.x,
            ctx.state.pointer_location.y as f32 - ctx.logical_rect.y,
            CURSOR_WIDTH as f32,
            CURSOR_HEIGHT as f32,
        );
        blockers.push(opaque_blocker(
            OverlayBlockerKind::SoftwareCursor,
            logical_to_physical_scanout_rect(local_cursor, ctx.caps),
        ));
    }

    if ctx.state.last_visual_bell().is_some() && ctx.state.visual_bell_alpha(Instant::now()) > 0.0 {
        blockers.push(opaque_blocker(
            OverlayBlockerKind::BackdropScrim,
            ctx.caps.output_rect(),
        ));
    }
}

fn window_pose_differs_from_desired(
    state: &KylverState,
    win_id: WindowId,
    pose: &WindowPose,
) -> bool {
    state.core.window(win_id).is_some_and(|w| {
        let dp = &w.desired_pose;
        (dp.rect.x - pose.rect.x).abs() > 0.5
            || (dp.rect.y - pose.rect.y).abs() > 0.5
            || (dp.rect.width - pose.rect.width).abs() > 0.5
            || (dp.rect.height - pose.rect.height).abs() > 0.5
    })
}

fn build_scanout_candidate(
    host: &StageBSceneHost,
    ctx: &ScanoutEvalContext<'_>,
    win_id: WindowId,
    pose: &WindowPose,
) -> Option<ScanoutCandidateSurface> {
    let managed = ctx.state.windows.get(&win_id)?;
    let wl_surface = managed.wl_surface()?;
    let info = inspect_surface_scanout_info(&wl_surface)?;

    let buffer_id = ctx
        .state
        .lookup_client_buffer_id(&info.wl_buffer)
        .or_else(|| {
            host.retired_surface_buffers
                .get(&wl_surface.id())
                .and_then(|(buf_obj, cid)| (*buf_obj == info.wl_buffer.id()).then_some(*cid))
        })?;

    let ssd_spec = build_ssd_window_spec_with_policy(ctx.state, win_id, None, host.ssd_negotiation);
    let has_ssd = ssd_spec.is_some_and(|spec| spec.style != DecorationStyle::None);
    let has_popups = match managed {
        ManagedWindow::Wayland(toplevel) => PopupManager::popups_for_surface(toplevel.wl_surface())
            .next()
            .is_some(),
        ManagedWindow::X11(_) => false,
    };
    let has_subsurfaces = surface_has_subsurfaces(&wl_surface);
    let has_animation = host.crossfades.contains_key(&win_id)
        || ctx.state.core.grabbed_window() == Some(win_id)
        || window_pose_differs_from_desired(ctx.state, win_id, pose);

    let local_rect = Rect::new(
        pose.rect.x - ctx.logical_rect.x,
        pose.rect.y - ctx.logical_rect.y,
        pose.rect.width,
        pose.rect.height,
    );
    let phys_rect = logical_to_physical_scanout_rect(local_rect, ctx.caps);
    let requires_explicit_sync = crate::syncobj::surface_sync_points(&wl_surface)
        .acquire_point
        .is_some();
    let (effective_opacity, is_opaque) =
        resolve_scanout_window_opacity(ctx.state, win_id, pose.opacity, info.is_opaque);

    Some(ScanoutCandidateSurface {
        window_id: win_id,
        buffer_id: buffer_id.0,
        rect: phys_rect,
        scale: pose.scale,
        rotation: pose.rotation,
        has_non_uniform_or_3d_transform: pose.has_non_uniform_or_3d_transform(),
        opacity: effective_opacity,
        is_opaque,
        fourcc: info.fourcc,
        modifier: info.modifier,
        buffer_transform: info.buffer_transform,
        has_ssd,
        has_subsurfaces_or_popups: has_popups || has_subsurfaces,
        has_active_animation_or_crossfade: has_animation,
        requires_explicit_sync,
        wants_async_flip: crate::presentation::surface_wants_async_flip(&wl_surface),
        surface_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        surface_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        surface_range_limited: false,
        has_window_hdr_override: false,
    })
}

pub(crate) fn resolve_scanout_window_opacity(
    state: &KylverState,
    win_id: WindowId,
    pose_opacity: f32,
    surface_is_opaque: bool,
) -> (f32, bool) {
    let is_focused = state.core.focused_window() == Some(win_id);
    let is_fullscreen = state.core.window(win_id).is_some_and(|w| w.fullscreen);
    let transparency = state.resolve_window_transparency(win_id, is_focused, is_fullscreen);
    (
        transparency.combined_opacity(pose_opacity),
        surface_is_opaque && !transparency.forces_compositing(),
    )
}

pub(crate) fn non_scanout_occluder_blocker(
    pose: &WindowPose,
    logical_rect: Rect,
    caps: &OutputScanoutCaps,
) -> Option<OverlayBlocker> {
    let visible =
        !pose.hidden && pose.opacity > 0.01 && pose.rect.width > 0.0 && pose.rect.height > 0.0;
    if !visible {
        return None;
    }
    let local_rect = Rect::new(
        pose.rect.x - logical_rect.x,
        pose.rect.y - logical_rect.y,
        pose.rect.width,
        pose.rect.height,
    );
    Some(opaque_blocker(
        OverlayBlockerKind::ShellPanel,
        logical_to_physical_scanout_rect(local_rect, caps),
    ))
}

fn collect_ordered_scanout_windows(
    ctx: &ScanoutEvalContext<'_>,
    ordered: &mut Vec<(WindowId, WindowPose)>,
) {
    let output_windows = if ctx.core_output.is_some() {
        ctx.state
            .core
            .windows_back_to_front_on_output(ctx.output_id)
    } else {
        ctx.state.core.windows_back_to_front()
    };
    ordered.extend(output_windows.into_iter().map(|win| {
        let pose = ctx
            .state
            .visual_pose(win.id)
            .unwrap_or_else(|| win.desired_pose.clone());
        (win.id, pose)
    }));
    ordered.sort_by_key(|(id, pose)| (ctx.state.effective_modal_z_index(*id, pose.z_index), *id));
}

impl StageBSceneHost {
    /// Evaluates whether the active output can engage zero-copy Direct Scanout on this frame,
    /// updating [`Self::scanout_stats`] with the resulting [`DirectScanoutDecision`].
    pub fn evaluate_output_scanout(
        &mut self,
        state: &KylverState,
        caps: &OutputScanoutCaps,
    ) -> DirectScanoutDecision {
        self.evaluate_scanout(state, ScanoutRequest::focused(state, caps))
    }

    fn collect_scanout_blockers_and_candidates(&mut self, ctx: &ScanoutEvalContext<'_>) {
        if ctx.state.broker_activity {
            self.scanout_blockers_scratch.push(opaque_blocker(
                OverlayBlockerKind::HudOrOsd,
                ctx.caps.output_rect(),
            ));
        }
        if has_active_capture_blocker(self, ctx.state) {
            self.scanout_blockers_scratch.push(opaque_blocker(
                OverlayBlockerKind::CaptureInProgress,
                ctx.caps.output_rect(),
            ));
        }
        if has_interactive_motion_blocker(self, ctx.state) {
            self.scanout_blockers_scratch.push(opaque_blocker(
                OverlayBlockerKind::ActiveDragOrCrossfade,
                Rect::default(),
            ));
        }

        push_panel_blockers(ctx, &mut self.scanout_blockers_scratch);
        push_x11_and_ime_blockers(ctx, &mut self.scanout_blockers_scratch);
        push_cursor_and_bell_blockers(ctx, &mut self.scanout_blockers_scratch);

        let mut ordered = std::mem::take(&mut self.scanout_ordered_scratch);
        collect_ordered_scanout_windows(ctx, &mut ordered);

        let mut pushed_modal_blocker = false;
        for &(win_id, ref pose) in &ordered {
            let is_modal_related = ctx.state.has_active_modal_child(win_id)
                || ctx.state.modal_windows.contains(&win_id);
            if !pushed_modal_blocker && is_modal_related {
                self.scanout_blockers_scratch.push(opaque_blocker(
                    OverlayBlockerKind::BackdropScrim,
                    ctx.caps.output_rect(),
                ));
                pushed_modal_blocker = true;
            }
            if let Some(candidate) = build_scanout_candidate(self, ctx, win_id, pose) {
                self.scanout_candidates_scratch.push(candidate);
            } else if !self.scanout_candidates_scratch.is_empty()
                && let Some(blocker) =
                    non_scanout_occluder_blocker(pose, ctx.logical_rect, ctx.caps)
            {
                self.scanout_blockers_scratch.push(blocker);
            }
        }
        self.scanout_ordered_scratch = ordered;
    }

    /// Evaluates whether output `output_id` (occupying global logical rectangle `logical_rect`)
    /// can engage zero-copy Direct Scanout on this frame, mapping output-local candidates and
    /// overlay blockers through `caps.scale` and `caps.transform` and honoring
    /// `caps.has_ctm_color_override`.
    pub fn evaluate_output_scanout_for_output(
        &mut self,
        state: &KylverState,
        output_id: OutputId,
        logical_rect: Rect,
        caps: &OutputScanoutCaps,
    ) -> DirectScanoutDecision {
        self.evaluate_scanout(
            state,
            ScanoutRequest {
                output_id,
                logical_rect,
                caps,
            },
        )
    }

    /// Evaluate direct scanout and record exactly one decision for the requested output.
    pub fn evaluate_scanout(
        &mut self,
        state: &KylverState,
        request: ScanoutRequest<'_>,
    ) -> DirectScanoutDecision {
        if state.core.is_locked() {
            let decision = DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::SessionLocked,
            };
            self.scanout_stats.record(decision);
            return decision;
        }

        self.scanout_candidates_scratch.clear();
        self.scanout_blockers_scratch.clear();
        self.scanout_ordered_scratch.clear();

        let ScanoutRequest {
            output_id,
            logical_rect,
            caps,
        } = request;
        let core_output = state.core.output(output_id);
        let has_fullscreen = if core_output.is_some() {
            state.core.has_fullscreen_on_output(output_id)
        } else {
            state.core.has_active_fullscreen()
        };
        let ctx = ScanoutEvalContext {
            state,
            output_id,
            core_output,
            logical_rect,
            caps,
            multi_output: state.core.outputs().len() > 1,
            has_fullscreen,
        };
        self.collect_scanout_blockers_and_candidates(&ctx);

        let decision = evaluate_direct_scanout(
            caps,
            &self.scanout_candidates_scratch,
            &self.scanout_blockers_scratch,
        );
        self.scanout_stats.record(decision);
        decision
    }
}

fn fallback_logical_rect_from_caps(caps: &OutputScanoutCaps) -> Rect {
    let scale = if caps.scale.is_finite() && caps.scale > 0.0 {
        caps.scale
    } else {
        1.0
    };
    let w = (caps.output_size.width.max(1) as f32) / scale;
    let h = (caps.output_size.height.max(1) as f32) / scale;
    if caps.transform.swaps_axes() {
        Rect::new(0.0, 0.0, h, w)
    } else {
        Rect::new(0.0, 0.0, w, h)
    }
}

pub(super) const fn scale_rect(rect: Rect, scale: f32) -> Rect {
    Rect::new(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    )
}

/// Maps an output-local logical rectangle into physical output pixels according to `caps.scale`
/// and `caps.transform` while preserving exact `logical * scale` extents for fractional-scale
/// Direct Scanout tolerance verification.
pub(super) fn logical_to_physical_scanout_rect(local_rect: Rect, caps: &OutputScanoutCaps) -> Rect {
    let scale = if caps.scale.is_finite() && caps.scale > 0.0 {
        caps.scale
    } else {
        1.0
    };
    let scaled = scale_rect(local_rect, scale);
    let pw = caps.output_size.width.max(0) as f32;
    let ph = caps.output_size.height.max(0) as f32;

    match caps.transform {
        OutputTransform::Normal => scaled,
        OutputTransform::Rotate90 => Rect::new(
            scaled.y,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Rotate180 => Rect::new(
            pw - scaled.x - scaled.width,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Rotate270 => Rect::new(
            pw - scaled.y - scaled.height,
            scaled.x,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Flipped => Rect::new(
            pw - scaled.x - scaled.width,
            scaled.y,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped90 => Rect::new(scaled.y, scaled.x, scaled.height, scaled.width),
        OutputTransform::Flipped180 => Rect::new(
            scaled.x,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped270 => Rect::new(
            pw - scaled.y - scaled.height,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
    }
}

pub(super) struct SurfaceScanoutInfo {
    pub(super) wl_buffer: WlBuffer,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) buffer_transform: OutputTransform,
    pub(super) is_opaque: bool,
}

fn inspect_renderer_scanout_buffer(
    surface: &WlSurface,
) -> Option<(WlBuffer, OutputTransform, bool)> {
    with_renderer_surface_state(surface, |rs| {
        let buffer = rs.buffer()?;
        let wl_buffer: WlBuffer = (**buffer).clone();
        let dst = rs.surface_size().or_else(|| rs.buffer_size())?;
        let is_opaque = rs.opaque_regions().is_some_and(|regions| {
            regions
                .iter()
                .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
        });
        Some((
            wl_buffer,
            map_smithay_transform(rs.buffer_transform()),
            is_opaque,
        ))
    })
    .flatten()
}

fn inspect_fallback_scanout_buffer(
    surface: &WlSurface,
) -> Option<(WlBuffer, OutputTransform, bool)> {
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let BufferAssignment::NewBuffer(ref wl_buffer) = *attrs.buffer.as_ref()? else {
            return None;
        };
        Some((
            wl_buffer.clone(),
            map_smithay_transform(attrs.buffer_transform.into()),
            false,
        ))
    })
}

pub(super) fn inspect_surface_scanout_info(surface: &WlSurface) -> Option<SurfaceScanoutInfo> {
    // Non-destructively inspect the committed buffer without mutating `SurfaceAttributes`.
    let (wl_buffer, buffer_transform, is_opaque) = inspect_renderer_scanout_buffer(surface)
        .or_else(|| inspect_fallback_scanout_buffer(surface))?;

    let dmabuf = get_dmabuf(&wl_buffer).ok()?;
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let format_opaque = kylver_gpu::fourcc_to_client_format(fourcc).is_some_and(|f| f.is_opaque);
    Some(SurfaceScanoutInfo {
        wl_buffer,
        fourcc,
        modifier,
        buffer_transform,
        is_opaque: is_opaque || format_opaque,
    })
}

#[cfg(test)]
pub(super) fn collect_panel_blockers_for_focused(
    state: &KylverState,
    caps: &OutputScanoutCaps,
) -> Vec<OverlayBlocker> {
    let req = ScanoutRequest::focused(state, caps);
    let ctx = ScanoutEvalContext {
        state,
        output_id: req.output_id,
        core_output: state.core.output(req.output_id),
        logical_rect: req.logical_rect,
        caps: req.caps,
        multi_output: state.core.outputs().len() > 1,
        has_fullscreen: false,
    };
    let mut blockers = Vec::new();
    push_panel_blockers(&ctx, &mut blockers);
    blockers
}
