// SPDX-License-Identifier: MIT

//! Cursor buffer packing, client cursor surface inspection, pointer obstruction hit-testing, and
//! multi-output hardware cursor synchronization.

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

use super::{
    cursor_hw::OutputCursorSyncSpec,
    cursor_plan::{
        OutputCursorMotionSnapshot, PointerMotionCommitPlan, is_io_error_busy,
        plan_output_cursor_motion_commit, select_cursor_owner_output_iter,
    },
    runtime::{DrmOutputSlot, DrmRuntime},
};
use crate::{state::KylverState, xwayland::ManagedWindow};

/// Source sprite dimensions and destination KMS dumb buffer geometry for cursor pixel packing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CursorPackSpec {
    pub(super) src_w: u32,
    pub(super) src_h: u32,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
    pub(super) dst_pitch: u32,
}

impl CursorPackSpec {
    const fn has_non_zero_dims(self) -> bool {
        self.src_w > 0 && self.src_h > 0 && self.dst_w > 0 && self.dst_h > 0
    }

    const fn sprite_fits_dst(self) -> bool {
        self.src_w <= self.dst_w && self.src_h <= self.dst_h
    }
}

fn validate_cursor_pack_dimensions(spec: CursorPackSpec) -> Result<(), String> {
    if !spec.has_non_zero_dims() {
        return Err("cursor dimensions must be non-zero".to_owned());
    }
    if !spec.sprite_fits_dst() {
        return Err(format!(
            "cursor sprite ({}x{}) exceeds cursor buffer ({}x{})",
            spec.src_w, spec.src_h, spec.dst_w, spec.dst_h
        ));
    }
    let min_pitch = spec
        .dst_w
        .checked_mul(4)
        .ok_or_else(|| "cursor row pitch overflow".to_owned())?;
    if spec.dst_pitch < min_pitch {
        return Err(format!(
            "cursor dumb buffer pitch ({}) is smaller than minimum ({min_pitch})",
            spec.dst_pitch
        ));
    }
    Ok(())
}

/// Validates source/destination dimensions and buffer lengths, returning `(src_stride, dst_stride, dst_len)`.
fn validate_cursor_pack_spec(
    src_len_actual: usize,
    dst_len_actual: usize,
    spec: CursorPackSpec,
    src_label: &str,
) -> Result<(usize, usize, usize), String> {
    validate_cursor_pack_dimensions(spec)?;
    let src_len = (spec.src_w as usize)
        .checked_mul(spec.src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "cursor source size overflow".to_owned())?;
    if src_len_actual < src_len {
        return Err(format!(
            "cursor source {src_label} buffer too short: {src_len_actual} < {src_len}"
        ));
    }
    let dst_len = (spec.dst_pitch as usize)
        .checked_mul(spec.dst_h as usize)
        .ok_or_else(|| "cursor destination size overflow".to_owned())?;
    if dst_len_actual < dst_len {
        return Err(format!(
            "cursor destination buffer too short: {dst_len_actual} < {dst_len}"
        ));
    }
    Ok(((spec.src_w as usize) * 4, spec.dst_pitch as usize, dst_len))
}

fn pack_cursor_rows<F>(
    src: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
    pack_row: F,
) -> Result<(), String>
where
    F: Fn(&[u8], &mut [u8]),
{
    let (src_stride, dst_stride, dst_len) =
        validate_cursor_pack_spec(src.len(), dst.len(), spec, "ARGB8888")?;

    dst[..dst_len].fill(0);

    for y in 0..(spec.src_h as usize) {
        let src_row = &src[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + src_stride];
        pack_row(src_row, dst_row);
    }
    Ok(())
}

/// Packs an already premultiplied little-endian `ARGB8888` (`[B, G, R, A]`) cursor sprite into a
/// zero-cleared KMS cursor dumb buffer.
///
/// Pixels outside the bounded sprite area `(0..src_w, 0..src_h)` are guaranteed transparent
/// (`[0, 0, 0, 0]`).
pub(super) fn pack_argb8888_premul_cursor(
    src_bgra: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
) -> Result<(), String> {
    pack_cursor_rows(src_bgra, dst, spec, |src_row, dst_row| {
        dst_row.copy_from_slice(src_row);
    })
}

/// Packs straight-alpha `RGBA8` pixels into a zero-cleared premultiplied `ARGB8888` cursor buffer
/// (retained for unit tests).
#[cfg(test)]
pub(super) fn pack_rgba_to_argb8888_cursor(
    src_rgba: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
) -> Result<(), String> {
    pack_cursor_rows(src_rgba, dst, spec, |src_row, dst_row| {
        premultiply_rgba_row_to_argb8888(src_row, dst_row, spec.src_w as usize);
    })
}

#[cfg(test)]
fn premultiply_rgba_row_to_argb8888(src_row: &[u8], dst_row: &mut [u8], width: usize) {
    for x in 0..width {
        let offset = x * 4;
        let r = src_row[offset];
        let g = src_row[offset + 1];
        let b = src_row[offset + 2];
        let a = src_row[offset + 3];
        let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u8;
        let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u8;
        let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u8;
        dst_row[offset] = pb;
        dst_row[offset + 1] = pg;
        dst_row[offset + 2] = pr;
        dst_row[offset + 3] = a;
    }
}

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

pub(super) fn pointer_obstructed_above_windows(state: &KylverState) -> bool {
    if state.core.is_overview_active() || state.has_active_pointer_constraint() {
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
    if !state.core.is_workspace_visible(win.workspace) {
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

/// Returns the enabled, powered-on independent [`OutputId`] currently containing
/// `rt.state.pointer_location`, without allocating.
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

/// Synchronizes hardware cursor planes across all DRM output slots so ONLY the single enabled,
/// powered-on independent output containing `rt.state.pointer_location` activates its hardware
/// cursor plane while every other output cleanly hides its cursor plane.
///
/// Returns the resolved cursor owner [`OutputId`] (if any).
pub(super) fn sync_all_hw_cursors(rt: &mut DrmRuntime) -> Option<OutputId> {
    let ssd_cursor = rt.scene.ssd_hover.cursor_icon();
    let owner_id = current_cursor_owner_output(rt);

    for slot in rt.outputs.values_mut() {
        if !slot.is_active() {
            slot.hw_cursor.hide();
            continue;
        }
        let spec = OutputCursorSyncSpec {
            ssd_cursor,
            pointer_on_this_output: owner_id == Some(slot.output_id),
            logical_rect: slot.logical_rect(&rt.state),
            physical_size: slot.physical_size_u32(),
            scale_120: slot.scale_120,
            output_transform: slot.output_transform(),
        };
        slot.hw_cursor.sync_for_output(&rt.state, spec);
    }
    owner_id
}

/// Cursor ownership snapshot across a pointer motion event for cursor-plane-only commit planning.
#[derive(Debug, Clone, Copy)]
pub(super) struct PointerMotionTransition {
    pub(super) owner_output: Option<OutputId>,
    pub(super) prev_owner_output: Option<OutputId>,
    pub(super) prev_owner_was_hw_active: bool,
    pub(super) prev_other_hw_cursor_active: bool,
}

/// Applies cursor-plane-only DRM updates across output slots for a pure pointer motion event,
/// falling back to `slot.needs_redraw = true` on any slot whose cursor plane cannot be updated
/// independently (sprite `FB_ID` swap, rotation change, software cursor, mirrored output, active
/// `vblank_pending`, or atomic commit `EBUSY`/error).
pub(super) fn apply_cursor_plane_only_pointer_motion(
    rt: &mut DrmRuntime,
    transition: PointerMotionTransition,
) {
    if transition.prev_other_hw_cursor_active {
        rt.mark_all_enabled_outputs_dirty();
        return;
    }

    for (&output_id, slot) in &mut rt.outputs {
        let snap = build_output_cursor_motion_snapshot(output_id, slot, transition);
        apply_slot_cursor_motion_plan(&rt.drm, output_id, slot, snap);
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
        is_legacy: slot.drm_surface.is_legacy(),
        pointer_on_this_output,
        was_hw_cursor_active,
        is_hw_cursor_active: slot.hw_cursor.is_active(),
        needs_modeset_or_first_frame: slot.first_frame || slot.drm_surface.commit_pending(),
        vblank_pending: slot.vblank_pending,
        already_needs_redraw: slot.needs_redraw,
        atomic_cursor_move_supported: slot.hw_cursor.cursor_plane().is_some()
            && slot.hw_cursor.atomic_move_props().is_supported(),
        tracker: slot.hw_cursor.tracker,
        current_atomic: slot.hw_cursor.current_atomic_state(),
        last_applied_atomic: slot.hw_cursor.last_applied_atomic,
    }
}

fn apply_slot_cursor_motion_plan(
    drm: &impl smithay::reexports::drm::control::Device,
    output_id: OutputId,
    slot: &mut DrmOutputSlot,
    snap: OutputCursorMotionSnapshot,
) {
    match plan_output_cursor_motion_commit(snap) {
        PointerMotionCommitPlan::NoOp => {}
        PointerMotionCommitPlan::AtomicCursorPlaneMove { origin } => {
            if let Err(err) = slot.hw_cursor.apply_atomic_cursor_plane_move(drm, origin) {
                debug!(
                    ?output_id,
                    connector = %slot.name,
                    ?origin,
                    ebusy = is_io_error_busy(&err),
                    error = %err,
                    "cursor-plane-only DRM atomic commit failed; falling back to output redraw"
                );
                slot.needs_redraw = true;
            }
        }
        PointerMotionCommitPlan::FallbackNeedsRedraw => {
            slot.needs_redraw = true;
        }
    }
}
