// SPDX-License-Identifier: MIT

use std::{cell::Cell, time::Instant};

use kylver_core::{DecorationStyle, OutputId, Rect, WindowId, WindowPose};
use kylver_gpu::{
    DRM_FORMAT_MOD_INVALID, DirectScanoutFallbackReason, MemfdPanelHost, MemfdPanelSurface,
    MultiPlaneScanoutDecision, OutputScanoutCaps, OutputTransform, OverlayBlocker,
    OverlayBlockerKind, OverlayPlaneCaps, OverlayPromotionCandidate, ScanoutCandidateSurface,
    ScanoutFormatModifier, ScanoutPrimaries, ScanoutTransfer, evaluate_multi_plane_scanout,
    fourcc_to_client_format,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole};
use kylver_tokens::hdr::{SurfaceColorOverride, ToneMapOperator};
use smithay::{
    backend::{allocator::Buffer as AllocatorBuffer, renderer::utils::with_renderer_surface_state},
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    wayland::{
        compositor::{
            BufferAssignment, SurfaceAttributes, TraversalAction, with_states,
            with_surface_tree_downward,
        },
        dmabuf::get_dmabuf,
    },
};

use super::{
    frame_callbacks::override_redirect_belongs_to_output,
    transforms::{logical_to_physical_scanout_rect, map_smithay_transform},
};
use crate::{
    backend::scene::{
        CURSOR_HEIGHT, CURSOR_WIDTH, StageBSceneHost, non_scanout_occluder_blocker,
        resolve_scanout_window_opacity,
    },
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    color_management::{
        SurfaceColorDescription, SurfaceColorRange, SurfacePrimaries, SurfaceTransferFunction,
        edid_calibration_from_summary, surface_color_description, surface_color_representation,
    },
    presentation::surface_wants_async_flip,
    shell_protocol::ShellPanelRecord,
    ssd_input::build_ssd_window_spec_with_policy,
    state::{KylverState, resolve_committed_surface_size},
    syncobj::surface_sync_points,
    xwayland::ManagedWindow,
};

pub(super) struct SurfaceScanoutInfo {
    pub(super) wl_buffer: WlBuffer,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) buffer_transform: OutputTransform,
    pub(super) is_opaque: bool,
}

pub(super) struct MultiPlaneScanoutEvalInput<'a> {
    pub(super) state: &'a KylverState,
    pub(super) scene: &'a StageBSceneHost,
    pub(super) panel_host: &'a MemfdPanelHost,
    pub(super) output_id: OutputId,
    pub(super) logical_rect: Rect,
    pub(super) pointer_on_this_output: bool,
    pub(super) caps: &'a OutputScanoutCaps,
    pub(super) overlay_planes: &'a [OverlayPlaneCaps],
}

pub(super) fn has_potential_direct_scanout_candidate_for_output(
    state: &KylverState,
    output_id: OutputId,
    logical_rect: Rect,
) -> bool {
    if state.core.is_locked() || has_global_scanout_mode_blocker(state) {
        return false;
    }
    if state.core.has_fullscreen_on_output(output_id) {
        return true;
    }
    state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .any(|win| {
            let pose = state
                .visual_pose(win.id)
                .unwrap_or_else(|| win.desired_pose.clone());
            rect_matches_within_tolerance(pose.rect, logical_rect, 2.0)
        })
}

fn has_global_scanout_mode_blocker(state: &KylverState) -> bool {
    state.core.is_overview_active()
        || state.reconciler.is_workspace_sliding()
        || state.core.active_grab().is_some()
}

fn rect_matches_within_tolerance(a: Rect, b: Rect, tol: f32) -> bool {
    let pos_ok = (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol;
    let size_ok = (a.width - b.width).abs() <= tol && (a.height - b.height).abs() <= tol;
    pos_ok && size_ok
}

pub(super) fn panel_belongs_to_output_drm(
    panel: &ShellPanelRecord,
    state: &KylverState,
    output_id: OutputId,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    if let Some(pinned_id) = panel.effective_output_id() {
        return pinned_id == output_id;
    }
    match panel.output_name.as_deref() {
        Some(pname) => state
            .core
            .output(output_id)
            .is_some_and(|out| out.name == pname),
        None => state.core.focused_output() == output_id,
    }
}

#[derive(Default)]
pub(super) struct CaptureTapEvalCaps<'a> {
    pub(super) rejected_capture_tap_formats:
        Option<&'a std::collections::HashSet<ScanoutFormatModifier>>,
    pub(super) secondary_reverse_copy_available: bool,
    pub(super) supports_rotated_tap: bool,
}

#[cfg(test)]
pub(super) fn evaluate_drm_multi_plane_scanout(
    input: MultiPlaneScanoutEvalInput<'_>,
) -> MultiPlaneScanoutDecision {
    evaluate_drm_multi_plane_scanout_with_tap(input, CaptureTapEvalCaps::default())
}

pub(super) fn evaluate_drm_multi_plane_scanout_with_tap(
    input: MultiPlaneScanoutEvalInput<'_>,
    tap_caps: CaptureTapEvalCaps<'_>,
) -> MultiPlaneScanoutDecision {
    if input.state.core.is_locked() {
        return MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::SessionLocked,
        };
    }

    let mut blockers = Vec::new();
    let mut promotable_overlays = Vec::new();
    push_global_scanout_blockers(&input, &mut blockers);
    collect_panel_blockers_and_promotions(&input, &mut blockers, &mut promotable_overlays);
    let has_fullscreen = input.state.core.has_fullscreen_on_output(input.output_id);
    crate::backend::scene::layer_surfaces::push_layer_surface_blockers(
        input.state,
        input.output_id,
        has_fullscreen,
        input.caps,
        &mut blockers,
    );
    push_override_redirect_blockers(&input, &mut blockers);
    push_ime_popup_blockers(&input, &mut blockers);
    push_cursor_and_bell_blockers(&input, &mut blockers);

    let candidates = collect_window_scanout_candidates(&input, &mut blockers);
    push_capture_scanout_blocker(&input, &tap_caps, candidates.last(), &mut blockers);

    evaluate_multi_plane_scanout(
        input.caps,
        input.overlay_planes,
        &candidates,
        &blockers,
        &promotable_overlays,
    )
}

fn push_global_scanout_blockers(
    input: &MultiPlaneScanoutEvalInput<'_>,
    blockers: &mut Vec<OverlayBlocker>,
) {
    if has_global_scanout_mode_blocker(input.state) || input.scene.has_active_crossfades() {
        blockers.push(opaque_blocker(
            OverlayBlockerKind::ActiveDragOrCrossfade,
            Rect::default(),
        ));
    }
}

fn push_capture_scanout_blocker(
    input: &MultiPlaneScanoutEvalInput<'_>,
    tap_caps: &CaptureTapEvalCaps<'_>,
    top_candidate: Option<&ScanoutCandidateSurface>,
    blockers: &mut Vec<OverlayBlocker>,
) {
    use crate::backend::scene::{
        OutputCaptureScanoutInput, OutputCaptureScanoutMode, classify_output_capture_scanout_mode,
        output_has_non_tap_capture_blocker,
    };

    let has_non_tap_capture_blocker = output_has_non_tap_capture_blocker(
        input.state,
        input.output_id,
        input.scene.has_frozen_frames(),
    );
    let is_primary = input
        .state
        .primary_output()
        .is_some_and(|p| p.id == input.output_id);
    let has_recording = input
        .state
        .capture
        .is_recording_output(input.output_id, is_primary);
    let has_image_copy_active = input
        .state
        .has_active_output_image_copy_captures_for_output(input.output_id);
    let is_output_or_fullscreen_window_target = input
        .state
        .capture
        .active_recording_window()
        .is_none_or(|win_id| top_candidate.is_some_and(|c| c.window_id == win_id));
    let client_dmabuf_tappable = top_candidate.is_some_and(|c| {
        let fmt = ScanoutFormatModifier::new(c.fourcc, c.modifier);
        let rejected = tap_caps
            .rejected_capture_tap_formats
            .is_some_and(|set| set.contains(&fmt));
        !rejected
            && (crate::syncobj::dmabuf_format_allowed_for_import(
                c.fourcc,
                c.modifier,
                input.state.render_sampleable_formats(),
                &[],
            ) || tap_caps.secondary_reverse_copy_available)
    });
    let mode = classify_output_capture_scanout_mode(OutputCaptureScanoutInput {
        has_capture_or_recording: has_non_tap_capture_blocker
            || has_image_copy_active
            || has_recording,
        is_output_or_fullscreen_window_target,
        has_non_tap_capture_blocker,
        primary_transform_is_normal: input.caps.transform == OutputTransform::Normal
            && top_candidate.is_some_and(|c| c.buffer_transform == OutputTransform::Normal),
        supports_rotated_tap: tap_caps.supports_rotated_tap,
        output_is_sdr_uncalibrated_or_hdr_pq10: (input.caps.hdr_enabled
            || !input.caps.has_ctm_color_override)
            && !input.caps.has_output_hdr_shader_override,
        cursor_compatible_with_tap: input.caps.has_hardware_cursor
            || !input.pointer_on_this_output
            || is_software_cursor_hidden(input.state),
        client_dmabuf_tappable,
    });
    if matches!(mode, OutputCaptureScanoutMode::CompositeRequired) {
        blockers.push(opaque_blocker(
            OverlayBlockerKind::CaptureInProgress,
            input.caps.output_rect(),
        ));
    }
}

const fn opaque_blocker(kind: OverlayBlockerKind, rect: Rect) -> OverlayBlocker {
    OverlayBlocker {
        kind,
        rect,
        visible: true,
        blur_px: 0,
        opacity_u8: u8::MAX,
    }
}

fn collect_panel_blockers_and_promotions(
    input: &MultiPlaneScanoutEvalInput<'_>,
    blockers: &mut Vec<OverlayBlocker>,
    promotable_overlays: &mut Vec<OverlayPromotionCandidate>,
) {
    let has_fullscreen = input.state.core.has_fullscreen_on_output(input.output_id);
    for panel in input.state.shell.visible_panels_front_to_back() {
        if !panel_belongs_to_output_drm(panel, input.state, input.output_id) {
            continue;
        }
        if panel_is_hidden_or_behind_windows(panel.layer, has_fullscreen) {
            continue;
        }
        let kind = classify_shell_panel_blocker(panel);
        let phys_rect = logical_to_physical_scanout_rect(panel_geometry_rect(panel), input.caps);
        // Visible Rune shell panels composite at full quad alpha (1.0) so foreground
        // text/icons/scrim stay rendered even when glass metadata reports `opacity_u8 == 0`
        // and `blur_px == 0`. Clamp blocker opacity to at least 1 so direct scanout never
        // bypasses a visible panel.
        let blocker_opacity = if panel.visible {
            panel.last_glass.opacity_u8.max(1)
        } else {
            panel.last_glass.opacity_u8
        };
        blockers.push(OverlayBlocker {
            kind,
            rect: phys_rect,
            visible: panel.visible,
            blur_px: panel.last_glass.blur_px,
            opacity_u8: blocker_opacity,
        });

        if is_promotable_panel_overlay(panel.visible, kind) {
            promotable_overlays.push(build_panel_promotion_candidate(
                input.panel_host,
                panel,
                kind,
                (phys_rect, blocker_opacity),
            ));
        }
    }
}

const fn panel_is_hidden_or_behind_windows(layer: PanelLayer, has_fullscreen: bool) -> bool {
    let hidden_by_fullscreen = has_fullscreen && matches!(layer, PanelLayer::Bar | PanelLayer::Top);
    let behind_windows = matches!(layer, PanelLayer::Background | PanelLayer::Bottom);
    hidden_by_fullscreen || behind_windows
}

const fn is_promotable_panel_overlay(visible: bool, kind: OverlayBlockerKind) -> bool {
    visible
        && matches!(
            kind,
            OverlayBlockerKind::HudOrOsd | OverlayBlockerKind::NotificationToast
        )
}

fn build_panel_promotion_candidate(
    panel_host: &MemfdPanelHost,
    panel: &ShellPanelRecord,
    kind: OverlayBlockerKind,
    geom: (Rect, u8),
) -> OverlayPromotionCandidate {
    let exported = panel_host
        .panel(panel.id)
        .and_then(MemfdPanelSurface::exported_dmabuf);
    let (has_dmabuf, format) = match exported {
        Some(dmabuf) => (
            true,
            ScanoutFormatModifier::new(dmabuf.fourcc, dmabuf.modifier),
        ),
        None => (false, ScanoutFormatModifier::new(0, DRM_FORMAT_MOD_INVALID)),
    };
    OverlayPromotionCandidate {
        panel_id: panel.id.0,
        kind,
        rect: geom.0,
        blur_px: panel.last_glass.blur_px,
        opacity_u8: geom.1,
        format,
        has_dmabuf,
    }
}

fn push_override_redirect_blockers(
    input: &MultiPlaneScanoutEvalInput<'_>,
    blockers: &mut Vec<OverlayBlocker>,
) {
    let origin_x = input.logical_rect.x;
    let origin_y = input.logical_rect.y;
    for or_win in &input.state.override_redirect_windows {
        if !or_win.alive()
            || !override_redirect_belongs_to_output(input.state, or_win, input.output_id)
        {
            continue;
        }
        let geo = input.state.x11_surface_logical_rect(or_win);
        if geo.width > 0.0 && geo.height > 0.0 {
            let local_rect = Rect::new(geo.x - origin_x, geo.y - origin_y, geo.width, geo.height);
            blockers.push(opaque_blocker(
                OverlayBlockerKind::ShellPanel,
                logical_to_physical_scanout_rect(local_rect, input.caps),
            ));
        }
    }
}

fn push_ime_popup_blockers(
    input: &MultiPlaneScanoutEvalInput<'_>,
    blockers: &mut Vec<OverlayBlocker>,
) {
    if input.state.core.is_locked() {
        return;
    }
    let ime_popups = if input.state.core.outputs().len() > 1 {
        input.state.ime.visible_popups_for_output(input.output_id)
    } else {
        input.state.ime.visible_popups()
    };
    for popup in ime_popups {
        let popup_size = resolve_committed_surface_size(
            popup.surface.wl_surface(),
            input.state.track_renderer_buffers,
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
            logical_to_physical_scanout_rect(local_rect, input.caps),
        ));
    }
}

fn should_push_software_cursor_blocker(input: &MultiPlaneScanoutEvalInput<'_>) -> bool {
    input.pointer_on_this_output
        && !is_software_cursor_hidden(input.state)
        && !input
            .state
            .hdr_store
            .calibration()
            .has_active_patch(input.output_id)
}

fn push_cursor_and_bell_blockers(
    input: &MultiPlaneScanoutEvalInput<'_>,
    blockers: &mut Vec<OverlayBlocker>,
) {
    if should_push_software_cursor_blocker(input) {
        let local_cursor = Rect::new(
            input.state.pointer_location.x as f32 - input.logical_rect.x,
            input.state.pointer_location.y as f32 - input.logical_rect.y,
            CURSOR_WIDTH as f32,
            CURSOR_HEIGHT as f32,
        );
        blockers.push(opaque_blocker(
            OverlayBlockerKind::SoftwareCursor,
            logical_to_physical_scanout_rect(local_cursor, input.caps),
        ));
    }

    if input.state.last_visual_bell().is_some()
        && input.state.visual_bell_alpha(Instant::now()) > 0.0
    {
        blockers.push(opaque_blocker(
            OverlayBlockerKind::BackdropScrim,
            input.caps.output_rect(),
        ));
    }
}

fn is_software_cursor_hidden(state: &KylverState) -> bool {
    if state.shell.has_visible_overlay_or_launcher() {
        return false;
    }
    state.is_pointer_locked() || matches!(state.cursor_status, CursorImageStatus::Hidden)
}

fn collect_window_scanout_candidates(
    input: &MultiPlaneScanoutEvalInput<'_>,
    blockers: &mut Vec<OverlayBlocker>,
) -> Vec<ScanoutCandidateSurface> {
    let mut ordered: Vec<(WindowId, WindowPose)> = input
        .state
        .core
        .windows_back_to_front_on_output(input.output_id)
        .into_iter()
        .map(|win| {
            let pose = input
                .state
                .visual_pose(win.id)
                .unwrap_or_else(|| win.desired_pose.clone());
            (win.id, pose)
        })
        .collect();
    ordered.sort_by_key(|(id, pose)| (input.state.effective_modal_z_index(*id, pose.z_index), *id));

    let mut candidates = Vec::new();
    let mut pushed_modal_blocker = false;
    for (win_id, pose) in ordered {
        let has_modal = input.state.has_active_modal_child(win_id)
            || input.state.modal_windows.contains(&win_id);
        if !pushed_modal_blocker && has_modal {
            blockers.push(opaque_blocker(
                OverlayBlockerKind::BackdropScrim,
                input.caps.output_rect(),
            ));
            pushed_modal_blocker = true;
        }
        if let Some(candidate) = build_window_scanout_candidate(input, win_id, &pose) {
            candidates.push(candidate);
        } else if !candidates.is_empty()
            && let Some(blocker) =
                non_scanout_occluder_blocker(&pose, input.logical_rect, input.caps)
        {
            blockers.push(blocker);
        }
    }
    candidates
}

fn build_window_scanout_candidate(
    input: &MultiPlaneScanoutEvalInput<'_>,
    win_id: WindowId,
    pose: &WindowPose,
) -> Option<ScanoutCandidateSurface> {
    let managed = input.state.windows.get(&win_id)?;
    let wl_surface = managed.wl_surface()?;
    let info = inspect_surface_scanout_info(&wl_surface)?;
    let buffer_id = input.state.lookup_client_buffer_id(&info.wl_buffer)?;
    let ssd_spec =
        build_ssd_window_spec_with_policy(input.state, win_id, None, input.scene.ssd_negotiation());
    let has_ssd = ssd_spec.is_some_and(|spec| spec.style != DecorationStyle::None);
    let has_popups = managed_window_has_popups(managed);
    let has_subsurfaces = surface_has_subsurfaces(&wl_surface);
    let has_animation = window_has_active_animation(input, win_id, pose);
    let requires_explicit_sync = surface_sync_points(&wl_surface).acquire_point.is_some();
    let local_rect = Rect::new(
        pose.rect.x - input.logical_rect.x,
        pose.rect.y - input.logical_rect.y,
        pose.rect.width,
        pose.rect.height,
    );

    let (surface_transfer, surface_primaries, surface_range_limited, has_window_hdr_override) =
        classify_surface_scanout_color(input, win_id, &wl_surface);
    let (opacity, is_opaque) =
        resolve_scanout_window_opacity(input.state, win_id, pose.opacity, info.is_opaque);

    Some(ScanoutCandidateSurface {
        window_id: win_id,
        buffer_id: buffer_id.0,
        rect: logical_to_physical_scanout_rect(local_rect, input.caps),
        scale: pose.scale,
        rotation: pose.rotation,
        has_non_uniform_or_3d_transform: pose.has_non_uniform_or_3d_transform(),
        opacity,
        is_opaque,
        fourcc: info.fourcc,
        modifier: info.modifier,
        buffer_transform: info.buffer_transform,
        has_ssd,
        has_subsurfaces_or_popups: has_popups || has_subsurfaces,
        has_active_animation_or_crossfade: has_animation,
        requires_explicit_sync,
        wants_async_flip: surface_wants_async_flip(&wl_surface),
        surface_transfer,
        surface_primaries,
        surface_range_limited,
        has_window_hdr_override,
    })
}

fn classify_surface_scanout_color(
    input: &MultiPlaneScanoutEvalInput<'_>,
    win_id: WindowId,
    wl_surface: &WlSurface,
) -> (ScanoutTransfer, ScanoutPrimaries, bool, bool) {
    let color_desc = surface_color_description(wl_surface);
    let color_repr = surface_color_representation(wl_surface);
    let (transfer, primaries) = match color_desc {
        Some(desc) => (
            map_scanout_transfer(desc.transfer),
            map_scanout_primaries(desc.primaries),
        ),
        None => (ScanoutTransfer::Sdr, ScanoutPrimaries::Rec709),
    };
    let range_limited = matches!(color_repr.range, SurfaceColorRange::Limited);
    let has_override = window_has_hdr_scanout_override(input, win_id, color_desc.as_ref());
    (transfer, primaries, range_limited, has_override)
}

pub(super) fn surface_tap_color_metadata(
    wl_surface: &WlSurface,
) -> (ScanoutTransfer, ScanoutPrimaries, bool, Option<f32>) {
    let color_desc = surface_color_description(wl_surface);
    let color_repr = surface_color_representation(wl_surface);
    let (transfer, primaries, max_nits) = match color_desc {
        Some(desc) => (
            map_scanout_transfer(desc.transfer),
            map_scanout_primaries(desc.primaries),
            desc.declared_max_nits().map(|n| n as f32),
        ),
        None => (ScanoutTransfer::Sdr, ScanoutPrimaries::Rec709, None),
    };
    let range_limited = matches!(color_repr.range, SurfaceColorRange::Limited);
    (transfer, primaries, range_limited, max_nits)
}

const fn map_scanout_transfer(tf: SurfaceTransferFunction) -> ScanoutTransfer {
    match tf {
        SurfaceTransferFunction::SrgbPiecewise | SurfaceTransferFunction::CompoundPower24 => {
            ScanoutTransfer::Sdr
        }
        SurfaceTransferFunction::St2084Pq => ScanoutTransfer::St2084Pq,
        SurfaceTransferFunction::Gamma22
        | SurfaceTransferFunction::Bt1886
        | SurfaceTransferFunction::Power(_)
        | SurfaceTransferFunction::ExtLinear
        | SurfaceTransferFunction::Hlg => ScanoutTransfer::Other,
    }
}

const fn map_scanout_primaries(primaries: SurfacePrimaries) -> ScanoutPrimaries {
    match primaries {
        SurfacePrimaries::Rec709 => ScanoutPrimaries::Rec709,
        SurfacePrimaries::Bt2020 => ScanoutPrimaries::Bt2020,
        SurfacePrimaries::DisplayP3 | SurfacePrimaries::Custom(_) => ScanoutPrimaries::Other,
    }
}

fn window_has_hdr_scanout_override(
    input: &MultiPlaneScanoutEvalInput<'_>,
    win_id: WindowId,
    color_desc: Option<&SurfaceColorDescription>,
) -> bool {
    let (hdr_cfg, effective_target_peak_nits) =
        resolve_effective_hdr_cfg_for_scanout(input.state, win_id, input.output_id);
    if !input.caps.hdr_enabled {
        return color_desc.is_some_and(SurfaceColorDescription::is_hdr)
            || hdr_cfg.color_override != SurfaceColorOverride::Auto;
    }

    let has_trim = hdr_cfg.exposure_ev != 0.0
        || hdr_cfg.midtone_gamma != 1.0
        || hdr_cfg.black_level_offset != 0.0
        || hdr_cfg.saturation != 1.0
        || hdr_cfg.color_override != SurfaceColorOverride::Auto;
    if has_trim {
        return true;
    }

    let source_max = hdr_cfg
        .source_max_nits_override
        .as_option()
        .or_else(|| color_desc.and_then(|d| d.declared_max_nits().map(|n| n as f32)))
        .unwrap_or(1_000.0);
    let source_max_eff = source_max * 2.0_f32.powf(hdr_cfg.exposure_ev);
    match hdr_cfg.tone_map {
        ToneMapOperator::Passthrough => false,
        ToneMapOperator::SplineRolloff => true,
        ToneMapOperator::Bt2390Eetf | ToneMapOperator::HardClip => {
            source_max_eff > effective_target_peak_nits
        }
    }
}

fn resolve_effective_hdr_cfg_for_scanout(
    state: &KylverState,
    win_id: WindowId,
    output_id: OutputId,
) -> (kylver_tokens::hdr::HdrContentConfig, f32) {
    let (name, serial, edid_cal) = state
        .outputs
        .get(output_id)
        .map(|m| {
            let s = (!m.info.serial.trim().is_empty()).then(|| m.info.serial.clone());
            (
                m.info.name.clone(),
                s,
                edid_calibration_from_summary(&m.info),
            )
        })
        .unwrap_or_default();
    let cal = state
        .hdr_store
        .effective_calibration(&name, serial.as_deref(), edid_cal);
    let (_, default_hdr) = kylver_core::hdr::resolve_output_defaults(
        state.hdr_store.defaults(),
        state.hdr_store.output_config_for(&name, serial.as_deref()),
    );
    let default_target_peak = default_hdr
        .target_peak_nits
        .as_option()
        .unwrap_or(cal.effective_peak_nits)
        .max(cal.min_luminance_nits + 10.0);
    let Some(resolved) = state.resolve_window_hdr_on_output(win_id, output_id) else {
        return (default_hdr, default_target_peak);
    };
    if resolved.effective_ab_bypass {
        (default_hdr, default_target_peak)
    } else {
        (resolved.resolved.hdr, resolved.resolved.effective_peak_nits)
    }
}

fn managed_window_has_popups(managed: &ManagedWindow) -> bool {
    match managed {
        ManagedWindow::Wayland(toplevel) => PopupManager::popups_for_surface(toplevel.wl_surface())
            .next()
            .is_some(),
        ManagedWindow::X11(_) => false,
    }
}

fn window_has_active_animation(
    input: &MultiPlaneScanoutEvalInput<'_>,
    win_id: WindowId,
    pose: &WindowPose,
) -> bool {
    if input.scene.has_active_crossfades() || input.state.core.grabbed_window() == Some(win_id) {
        return true;
    }
    input
        .state
        .core
        .window(win_id)
        .is_some_and(|w| !rect_matches_within_tolerance(w.desired_pose.rect, pose.rect, 0.5))
}

fn classify_shell_panel_blocker(panel: &ShellPanelRecord) -> OverlayBlockerKind {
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

fn panel_geometry_rect(panel: &ShellPanelRecord) -> Rect {
    Rect::new(
        panel.geometry.x as f32,
        panel.geometry.y as f32,
        panel.geometry.width as f32,
        panel.geometry.height as f32,
    )
}

pub(super) fn inspect_surface_scanout_info(surface: &WlSurface) -> Option<SurfaceScanoutInfo> {
    let (wl_buffer, buffer_transform, is_opaque) = extract_surface_buffer_meta(surface)?;
    let dmabuf = get_dmabuf(&wl_buffer).ok()?;
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let format_opaque = fourcc_to_client_format(fourcc).is_some_and(|f| f.is_opaque);
    Some(SurfaceScanoutInfo {
        wl_buffer,
        fourcc,
        modifier,
        buffer_transform,
        is_opaque: is_opaque || format_opaque,
    })
}

fn extract_surface_buffer_meta(surface: &WlSurface) -> Option<(WlBuffer, OutputTransform, bool)> {
    if let Some(Some(info)) = with_renderer_surface_state(surface, |rs| {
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
    }) {
        return Some(info);
    }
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

fn surface_has_subsurfaces(root: &WlSurface) -> bool {
    let root_id = root.id();
    let found = Cell::new(false);
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |surf, _, ()| {
            if surf.id() != root_id {
                found.set(true);
            }
        },
        |_, _, ()| !found.get(),
    );
    found.get()
}

#[cfg(test)]
mod layer_shell_tests {
    use crate::backend::scene::layer_surfaces::{
        push_layer_surface_blockers,
        test_helpers::{TestLayerClient, make_state},
    };
    use kylver_core::{Action, Rect, Size};
    use kylver_gpu::{OutputScanoutCaps, OutputTransform};

    fn test_caps(w: u32, h: u32) -> OutputScanoutCaps {
        OutputScanoutCaps {
            output_size: Size::new(w as i32, h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
            hdr_enabled: false,
            output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
            output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
            has_output_hdr_shader_override: false,
            disallow_overlays_for_capture_tap: false,
        }
    }

    #[test]
    fn push_layer_surface_blockers_respects_layer_fullscreen_subsurfaces_and_popups() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let out_id = state.core.focused_output();
        let caps = test_caps(1280, 720);
        let mut client = TestLayerClient::connect(&mut display, &mut state);

        let (_, _, bg_id) =
            client.create_mapped_layer(&mut display, &mut state, 0, "bg", (1280, 720), 0);
        let (_, _, bot_id) =
            client.create_mapped_layer(&mut display, &mut state, 1, "bot", (300, 200), 0);
        let mut blockers = Vec::new();
        push_layer_surface_blockers(&state, out_id, false, &caps, &mut blockers);
        assert!(blockers.is_empty());
        let _ = (bg_id, bot_id);

        let (top_wl, top_ls_id, top_rec_id) =
            client.create_mapped_layer(&mut display, &mut state, 2, "top", (200, 40), 0);
        let _ = client.add_subsurface(&mut display, &mut state, &top_wl, (220, 0), (60, 50));
        let top_geo = state.layer_shell.record(top_rec_id).expect("top").geometry;

        blockers.clear();
        push_layer_surface_blockers(&state, out_id, false, &caps, &mut blockers);
        assert_eq!(blockers.len(), 1);
        assert_eq!(
            blockers[0].rect,
            Rect::new(top_geo.x as f32, top_geo.y as f32, 280.0, 50.0)
        );

        let _ = client.add_layer_popup(
            &mut display,
            &mut state,
            &top_ls_id,
            (0, 0, 100, 40),
            (120, 80),
            (10, 5),
        );
        blockers.clear();
        push_layer_surface_blockers(&state, out_id, false, &caps, &mut blockers);
        assert_eq!(blockers.len(), 2);

        blockers.clear();
        push_layer_surface_blockers(&state, out_id, true, &caps, &mut blockers);
        assert!(blockers.is_empty());

        let (_, ov_ls_id, _) =
            client.create_mapped_layer(&mut display, &mut state, 3, "ov", (100, 30), 0);
        let _ = client.add_layer_popup(
            &mut display,
            &mut state,
            &ov_ls_id,
            (0, 0, 50, 30),
            (90, 60),
            (0, 0),
        );
        blockers.clear();
        push_layer_surface_blockers(&state, out_id, true, &caps, &mut blockers);
        assert_eq!(blockers.len(), 2);

        state.dispatch(Action::LockSession);
        blockers.clear();
        push_layer_surface_blockers(&state, out_id, true, &caps, &mut blockers);
        assert!(blockers.is_empty());
    }
}
