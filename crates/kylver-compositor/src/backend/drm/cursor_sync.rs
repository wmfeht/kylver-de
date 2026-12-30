// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_core::{OutputId, WindowId};
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{PopupManager, WindowSurfaceType, utils::under_from_surface_tree},
    input::pointer::CursorImageSurfaceData,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point},
    wayland::compositor::with_states,
};
use tracing::debug;

#[cfg(test)]
pub(super) use super::cursor_pack::pack_rgba_to_argb8888_cursor;
pub(super) use super::cursor_pack::{
    CursorCalibrationLut, CursorHdrEncoding, CursorHdrUploadKey, CursorPackSpec,
    pack_argb8888_premul_cursor_hdr,
};
use super::{
    cursor_hw::OutputCursorSyncSpec,
    cursor_plan::{
        OutputCursorMotionSnapshot, PointerMotionCommitPlan, is_io_error_busy,
        plan_output_cursor_motion_commit, select_cursor_owner_output_iter,
    },
    runtime::{DrmOutputSlot, DrmRuntime},
};
use crate::{state::KylverState, xwayland::ManagedWindow};

pub(super) fn inspect_cursor_surface_spec(
    surface: &WlSurface,
) -> Option<(u32, u32, i32, i32, bool, bool)> {
    if !surface.alive() {
        return None;
    }
    let hotspot = with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
            .unwrap_or_default()
    });
    let size =
        with_renderer_surface_state(surface, |rs| rs.surface_size().or_else(|| rs.buffer_size()))
            .flatten()?;
    let width = u32::try_from(size.w.max(0)).unwrap_or(0);
    let height = u32::try_from(size.h.max(0)).unwrap_or(0);
    // Custom Wayland client cursor surfaces (which may use DMA-BUF, subsurfaces, or client SHM
    // mappings) transparently fall back to software compositing in `StageBSceneHost` so the DRM
    // backend stays 100% safe Rust without raw SHM pointer reads.
    Some((width, height, hotspot.x, hotspot.y, true, false))
}

fn has_global_pointer_obstruction(state: &KylverState) -> bool {
    state.core.is_overview_active()
        || state.has_active_pointer_constraint()
        || state.shell.exclusive_keyboard_surface().is_some()
}

pub(super) fn pointer_obstructed_above_windows(state: &KylverState) -> bool {
    if has_global_pointer_obstruction(state) {
        return true;
    }
    let px = state.pointer_location.x;
    let py = state.pointer_location.y;

    // 1. Above-window visible shell panels (excluding click-through HUDs), hit-tested in each
    //    panel's owning output-local coordinate space (mirroring `KylverState::panel_at_layer`).
    if crate::ssd_input::has_obstructing_panel_at(state, px, py) {
        return true;
    }

    // 2. X11 override-redirect windows (menus, tooltips, dropdowns).
    if crate::ssd_input::has_override_redirect_at(state, px, py) {
        return true;
    }

    // 3. Native Wayland `xdg_popup` trees (peek before computing insets so popup-free frames
    //    incur zero allocations).
    state
        .core
        .window_order()
        .iter()
        .any(|&win_id| window_popup_contains_pointer(state, win_id, (px, py)))
}

fn window_popup_contains_pointer(
    state: &KylverState,
    win_id: WindowId,
    pointer: (f64, f64),
) -> bool {
    let Some(win) = state.core.window(win_id) else {
        return false;
    };
    if !state.core.is_workspace_key_visible(win.workspace_key()) {
        return false;
    }
    let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
        return false;
    };
    let mut popups = PopupManager::popups_for_surface(toplevel.wl_surface()).peekable();
    if popups.peek().is_none() {
        return false;
    }
    let (win_origin_x, win_origin_y) = window_content_origin(state, win_id, win.desired_pose.rect);
    let (px, py) = pointer;
    popups.any(|(popup, popup_loc)| {
        let popup_geo_loc = popup.geometry().loc;
        let popup_origin_x = f64::from(win_origin_x + popup_loc.x - popup_geo_loc.x);
        let popup_origin_y = f64::from(win_origin_y + popup_loc.y - popup_geo_loc.y);
        let rel: Point<f64, Logical> = (px - popup_origin_x, py - popup_origin_y).into();
        under_from_surface_tree(popup.wl_surface(), rel, (0, 0), WindowSurfaceType::ALL).is_some()
    })
}

fn window_content_origin(
    state: &KylverState,
    win_id: WindowId,
    fallback_rect: kylver_core::Rect,
) -> (i32, i32) {
    let (mut pose_rect, offset_x, offset_y) = state
        .reconciler
        .visual_pose_ref(win_id)
        .map_or((fallback_rect, 0.0, 0.0), |(pose, ox, oy)| {
            (pose.rect, ox, oy)
        });
    pose_rect.x += offset_x;
    pose_rect.y += offset_y;
    let insets = crate::ssd_input::window_content_insets(
        state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let content_rect = insets.content_rect(pose_rect);
    (content_rect.x.round() as i32, content_rect.y.round() as i32)
}

pub(super) fn current_cursor_owner_output(rt: &DrmRuntime) -> Option<OutputId> {
    select_cursor_owner_output_iter(
        rt.outputs.values().map(|slot| {
            (
                slot.output_id,
                slot.logical_rect(&rt.state),
                slot.is_active(),
                slot.mirror_of.is_some(),
            )
        }),
        rt.state.pointer_location,
    )
}

pub(super) fn should_suppress_hw_cursor_for_calibration(
    state: &KylverState,
    output_id: OutputId,
    _hdr_enabled: bool,
) -> bool {
    state.hdr_store.calibration().has_active_patch(output_id)
}

pub(super) fn sync_all_hw_cursors(rt: &mut DrmRuntime) -> Option<OutputId> {
    let ssd_cursor = rt.scene.ssd_hover.cursor_icon();
    let owner_id = current_cursor_owner_output(rt);

    for slot in rt.outputs.values_mut() {
        let force_hide_hw_cursor = !slot.is_active()
            || should_suppress_hw_cursor_for_calibration(
                &rt.state,
                slot.output_id,
                slot.hdr_enabled,
            );
        if force_hide_hw_cursor {
            slot.hw_cursor.hide();
            continue;
        }
        let calibration_lut = rt
            .state
            .hdr_store
            .calibration()
            .active_lut(slot.output_id, slot.hdr_enabled)
            .map(|lut_state| CursorCalibrationLut {
                lut: Arc::clone(&lut_state.lut),
                generation: lut_state.generation,
                shaper_mode: lut_state.shaper_mode,
                tetrahedral: lut_state.tetrahedral,
                output_is_encoded: lut_state.output_is_encoded,
            });
        let hdr_encoding = if slot.hdr_enabled {
            let cal = slot.effective_hdr_calibration(&rt.state);
            CursorHdrEncoding {
                hdr_enabled: true,
                desktop_sdr_white_nits: cal.desktop_sdr_white_nits,
                global_hdr_luminance_scale: cal.global_hdr_luminance_scale,
                effective_peak_nits: cal.effective_peak_nits,
                night_light_kelvin: rt.state.night_light.effective_kelvin(),
                eotf: slot.output_default_sdr_eotf(&rt.state),
                calibration_lut,
            }
        } else if calibration_lut.is_some() {
            let cal = slot.effective_hdr_calibration(&rt.state);
            CursorHdrEncoding {
                global_hdr_luminance_scale: cal.global_hdr_luminance_scale,
                night_light_kelvin: rt.state.night_light.effective_kelvin(),
                eotf: slot.output_default_sdr_eotf(&rt.state),
                calibration_lut,
                ..CursorHdrEncoding::default()
            }
        } else {
            CursorHdrEncoding::default()
        };
        let spec = OutputCursorSyncSpec {
            ssd_cursor,
            pointer_on_this_output: owner_id == Some(slot.output_id),
            logical_rect: slot.logical_rect(&rt.state),
            physical_size: slot.physical_size_u32(),
            scale_120: slot.scale_120,
            output_transform: slot.output_transform(),
            hdr_encoding,
        };
        slot.hw_cursor.sync_for_output(&rt.state, spec);
    }
    owner_id
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PointerMotionTransition {
    pub(super) owner_output: Option<OutputId>,
    pub(super) prev_owner_output: Option<OutputId>,
    pub(super) prev_owner_was_hw_active: bool,
    pub(super) prev_other_hw_cursor_active: bool,
}

pub(super) fn apply_cursor_plane_only_pointer_motion(
    rt: &mut DrmRuntime,
    transition: PointerMotionTransition,
) {
    if transition.prev_other_hw_cursor_active {
        rt.mark_all_enabled_outputs_dirty();
        return;
    }

    for (&output_id, slot) in &mut rt.outputs {
        let Some(gpu) = rt
            .gpus
            .get(&slot.gpu_node)
            .and_then(super::gpu_state::DrmGpuSlot::active)
        else {
            continue;
        };
        let snap = build_output_cursor_motion_snapshot(output_id, slot, transition);
        apply_slot_cursor_motion_plan(&gpu.drm, output_id, slot, snap);
    }
}

fn build_output_cursor_motion_snapshot(
    output_id: OutputId,
    slot: &DrmOutputSlot,
    transition: PointerMotionTransition,
) -> OutputCursorMotionSnapshot {
    let is_mirror = slot.mirror_of.is_some();
    let pointer_on_this_output = if is_mirror {
        transition.owner_output.is_some() && slot.mirror_of == transition.owner_output
    } else {
        transition.owner_output == Some(output_id)
    };
    let was_hw_cursor_active = !is_mirror
        && transition.prev_owner_output == Some(output_id)
        && transition.prev_owner_was_hw_active;
    OutputCursorMotionSnapshot {
        is_active_output: slot.is_active(),
        is_mirror,
        is_legacy: slot.surface_is_legacy(),
        pointer_on_this_output,
        was_hw_cursor_active,
        is_hw_cursor_active: slot.hw_cursor.is_active(),
        needs_modeset_or_first_frame: slot.first_frame || slot.has_pending_modeset_commit(),
        vblank_pending: slot.vblank_pending,
        already_needs_redraw: slot.needs_redraw,
        atomic_cursor_move_supported: slot.hw_cursor.cursor_plane().is_some()
            && slot.hw_cursor.atomic_move_props().is_supported(),
        tracker: slot.hw_cursor.tracker,
        current_atomic: slot.hw_cursor.current_atomic_state(),
        last_applied_atomic: slot.hw_cursor.last_applied_atomic,
    }
}

pub(super) fn flush_pending_hw_cursor_moves(rt: &mut DrmRuntime) {
    let owner_output = current_cursor_owner_output(rt);
    for (&output_id, slot) in &mut rt.outputs {
        if !slot.hw_cursor.move_pending || slot.vblank_pending {
            continue;
        }
        if slot.needs_redraw || !slot.is_active() {
            slot.hw_cursor.move_pending = false;
            continue;
        }
        let Some(gpu) = rt
            .gpus
            .get(&slot.gpu_node)
            .and_then(super::gpu_state::DrmGpuSlot::active)
        else {
            slot.hw_cursor.move_pending = false;
            continue;
        };
        let transition = PointerMotionTransition {
            owner_output,
            prev_owner_output: owner_output,
            prev_owner_was_hw_active: slot.hw_cursor.is_active(),
            prev_other_hw_cursor_active: false,
        };
        let snap = build_output_cursor_motion_snapshot(output_id, slot, transition);
        apply_slot_cursor_motion_plan(&gpu.drm, output_id, slot, snap);
    }
}

fn apply_slot_cursor_motion_plan(
    drm: &impl smithay::reexports::drm::control::Device,
    output_id: OutputId,
    slot: &mut DrmOutputSlot,
    snap: OutputCursorMotionSnapshot,
) {
    match plan_output_cursor_motion_commit(snap) {
        PointerMotionCommitPlan::NoOp => {
            slot.hw_cursor.move_pending = false;
        }
        PointerMotionCommitPlan::DeferCursorPlaneMove => {
            slot.hw_cursor.move_pending = true;
        }
        PointerMotionCommitPlan::AtomicCursorPlaneMove { origin } => {
            match slot.hw_cursor.apply_atomic_cursor_plane_move(drm, origin) {
                Ok(()) => slot.hw_cursor.move_pending = false,
                Err(err) if is_io_error_busy(&err) => {
                    // On high-polling-rate mice (e.g. 8kHz), an earlier cursor commit may still be
                    // retiring; coalesce and retry cursor-only instead of forcing a GPU redraw.
                    slot.hw_cursor.move_pending = true;
                }
                Err(err) => {
                    debug!(
                        ?output_id,
                        connector = %slot.name,
                        ?origin,
                        error = %err,
                        "cursor-plane-only DRM atomic commit failed; falling back to output redraw"
                    );
                    slot.hw_cursor.move_pending = false;
                    slot.needs_redraw = true;
                }
            }
        }
        PointerMotionCommitPlan::FallbackNeedsRedraw => {
            slot.hw_cursor.move_pending = false;
            slot.needs_redraw = true;
        }
    }
}
