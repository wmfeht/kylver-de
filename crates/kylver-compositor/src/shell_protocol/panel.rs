// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::{
    shm_ring::{DesktopCommitMeta, FrameCommitMeta, PanelGlassSpec},
    wayland::server::{
        kylver_shell_manager_v1::{Edge, KeyboardInteractivity, PanelRole},
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};

use smithay::reexports::wayland_server::WEnum;

use super::{HDR_POPOVER_PANEL_KEY, PanelBlurRect, PanelGeometry, ShellPanelRecord, frames};
use crate::state::KylverState;

pub(super) fn request(
    state: &mut KylverState,
    resource: &KylverShellPanelV1,
    request: kylver_shell_panel_v1::Request,
    panel_id: PanelId,
) {
    use kylver_shell_panel_v1::Request::*;
    match request {
        AttachRing { memfd, byte_size } => {
            frames::attach(state, (panel_id, resource), memfd, byte_size)
        }
        SetGeometry {
            x,
            y,
            width,
            height,
        } => set_geometry(
            state,
            panel_id,
            PanelGeometry {
                x,
                y,
                width,
                height,
            },
        ),
        SetExclusiveZone { edge, size } => set_zone(state, panel_id, edge, size),
        SetKeyboardInteractivity { mode } => keyboard(state, panel_id, mode),
        SetProtected { protected } => set_protected(state, panel_id, protected != 0),
        SetVisible { visible } => set_visible(state, panel_id, visible != 0),
        CommitFrame { .. } => handle_commit_frame(state, resource, request, panel_id),
        SetBlurRect {
            x,
            y,
            width,
            height,
            corner_radius_px,
        } => set_blur_rect(
            state,
            panel_id,
            PanelBlurRect {
                x,
                y,
                width,
                height,
                corner_radius_px,
            },
        ),
        CommitDesktopScene { .. } | SetDesktopFrameSubscription { .. } => {
            handle_desktop_request(state, resource, request, panel_id);
        }
        Destroy => {
            state.remove_shell_panel(panel_id);
        }
        _ => {}
    }
}

fn handle_commit_frame(
    state: &mut KylverState,
    resource: &KylverShellPanelV1,
    request: kylver_shell_panel_v1::Request,
    panel_id: PanelId,
) {
    let kylver_shell_panel_v1::Request::CommitFrame {
        slot_idx,
        frame_seq,
        instance_count,
        atlas_dirty_y_start,
        atlas_dirty_y_end,
        atlas_width,
        atlas_height,
        glass_blur_px,
        glass_opacity_u8,
        wants_next_frame,
    } = request
    else {
        return;
    };
    let meta = FrameCommitMeta {
        slot_idx,
        frame_seq,
        instance_count,
        atlas_dirty_y_start,
        atlas_dirty_y_end,
        atlas_width,
        atlas_height,
        glass: PanelGlassSpec {
            blur_px: glass_blur_px,
            opacity_u8: u8::try_from(glass_opacity_u8).unwrap_or(u8::MAX),
        },
        wants_next_frame: wants_next_frame != 0,
    };
    frames::commit(state, panel_id, resource, meta);
}

fn handle_desktop_request(
    state: &mut KylverState,
    resource: &KylverShellPanelV1,
    request: kylver_shell_panel_v1::Request,
    panel_id: PanelId,
) {
    use kylver_shell_panel_v1::Request::*;
    match request {
        CommitDesktopScene {
            slot_idx,
            frame_seq,
            scene_seq,
            generation,
            resource_epoch,
            payload_offset,
            payload_bytes,
            instance_count,
            atlas_dirty_y_start,
            atlas_dirty_y_end,
            atlas_width,
            atlas_height,
        } => super::desktop::commit_scene(
            state,
            panel_id,
            resource,
            DesktopCommitMeta {
                slot_idx,
                frame_seq,
                scene_seq,
                generation,
                resource_epoch,
                payload_offset,
                payload_bytes,
                instance_count,
                atlas_dirty_y_start,
                atlas_dirty_y_end,
                atlas_width,
                atlas_height,
            },
        ),
        SetDesktopFrameSubscription { enabled, max_hz } => {
            super::desktop::set_frame_subscription(state, panel_id, enabled != 0, max_hz);
        }
        _ => {}
    }
}

fn clamp_panel_blur_rect(geom: PanelGeometry, raw: PanelBlurRect) -> Option<PanelBlurRect> {
    if raw.width == 0 || raw.height == 0 {
        return None;
    }
    if geom.width == 0 || geom.height == 0 {
        let x0 = i64::from(raw.x).max(0);
        let y0 = i64::from(raw.y).max(0);
        let x1 = i64::from(raw.x).saturating_add(i64::from(raw.width));
        let y1 = i64::from(raw.y).saturating_add(i64::from(raw.height));
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        return Some(PanelBlurRect {
            x: x0 as i32,
            y: y0 as i32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
            corner_radius_px: raw.corner_radius_px,
        });
    }
    let max_w = i64::from(geom.width);
    let max_h = i64::from(geom.height);
    let x0 = i64::from(raw.x).clamp(0, max_w);
    let y0 = i64::from(raw.y).clamp(0, max_h);
    let x1 = i64::from(raw.x)
        .saturating_add(i64::from(raw.width))
        .clamp(x0, max_w);
    let y1 = i64::from(raw.y)
        .saturating_add(i64::from(raw.height))
        .clamp(y0, max_h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(PanelBlurRect {
        x: x0 as i32,
        y: y0 as i32,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
        corner_radius_px: raw.corner_radius_px,
    })
}

fn set_blur_rect(state: &mut KylverState, id: PanelId, raw: PanelBlurRect) {
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    let next = clamp_panel_blur_rect(panel.geometry, raw);
    if panel.custom_blur_rect == next {
        return;
    }
    panel.custom_blur_rect = next;
    let target = DamageTarget::for_panel(panel);
    state.needs_redraw = true;
    mark_dirty(state, target);
}

fn set_geometry(state: &mut KylverState, id: PanelId, next: PanelGeometry) {
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    if panel.geometry == next {
        return;
    }
    #[cfg(debug_assertions)]
    panel.invalidate_inspection();
    panel.geometry = next;
    let blur_damage = if let Some(prev_blur) = panel.custom_blur_rect {
        let clamped = clamp_panel_blur_rect(next, prev_blur);
        if clamped != panel.custom_blur_rect {
            panel.custom_blur_rect = clamped;
            Some(DamageTarget::for_panel(panel))
        } else {
            None
        }
    } else {
        None
    };
    state.bump_structure();
    state.sync_shell_exclusive_zone();
    state.sync_pointer_focus_if_changed(state.elapsed_ms());
    state.refresh_overview_hover_from_pointer();
    state.push_shell_state_snapshot();
    if let Some(target) = blur_damage {
        mark_dirty(state, target);
    }
    state.needs_redraw = true;
}

fn set_zone(state: &mut KylverState, id: PanelId, edge: WEnum<Edge>, size: i32) {
    let edge = edge.into_result().unwrap_or(Edge::None);
    if let Some(panel) = state.shell.panel_mut(id) {
        if panel.role == PanelRole::Desktop {
            panel.exclusive_edge = Edge::None;
            panel.exclusive_size = 0;
            return;
        }
        panel.exclusive_edge = edge;
        panel.exclusive_size = size.max(0);
    }
    state.sync_shell_exclusive_zone();
    state.needs_redraw = true;
}

fn effective_keyboard_mode(
    panel: &ShellPanelRecord,
    mode: KeyboardInteractivity,
) -> KeyboardInteractivity {
    if panel.role == PanelRole::Desktop {
        KeyboardInteractivity::None
    } else {
        mode
    }
}

fn keyboard(state: &mut KylverState, id: PanelId, mode: WEnum<KeyboardInteractivity>) {
    let mode = mode.into_result().unwrap_or(KeyboardInteractivity::None);
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    let effective_mode = effective_keyboard_mode(panel, mode);
    let was_exclusive_visible =
        panel.visible && panel.keyboard_interactivity == KeyboardInteractivity::Exclusive;
    let owner_changed = panel.visible && panel.keyboard_interactivity != effective_mode;
    panel.keyboard_interactivity = effective_mode;
    let became_exclusive_visible = panel.visible
        && effective_mode == KeyboardInteractivity::Exclusive
        && !was_exclusive_visible;
    let hdr_lost_exclusive = panel.panel_key == HDR_POPOVER_PANEL_KEY
        && effective_mode != KeyboardInteractivity::Exclusive;
    if owner_changed {
        state.bump_structure();
    }
    if became_exclusive_visible {
        state.prepare_seat_for_exclusive_overlay(state.elapsed_ms());
    }
    if hdr_lost_exclusive {
        state.clear_hdr_ab_compare_and_notify();
    }
    state.sync_shell_keyboard_focus();
}

fn set_protected(state: &mut KylverState, id: PanelId, protected: bool) {
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    let was_protected = panel.protection.blocked();
    panel.protection.request(protected);
    if protected && !was_protected && panel.visible {
        #[cfg(debug_assertions)]
        panel.invalidate_inspection();
        state.bump_structure();
        state.abort_protected_captures();
        state.needs_redraw = true;
    }
}

fn set_visible(state: &mut KylverState, id: PanelId, visible: bool) {
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    let was_visible = panel.visible;
    let is_capture_overlay = panel.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY;
    let is_hdr_popover = panel.panel_key == HDR_POPOVER_PANEL_KEY;
    let is_exclusive = panel.keyboard_interactivity == KeyboardInteractivity::Exclusive;
    let had_pin = panel.pinned_output_override.is_some() || panel.pinned_open_deadline.is_some();

    if visible {
        panel.pinned_open_deadline = None;
        if was_visible {
            return;
        }
        panel.visible = true;
    } else {
        panel.mark_hidden();
    }

    let target = DamageTarget::for_panel(panel);
    if visible && panel.protection.blocked() {
        state.abort_protected_captures();
    }
    if !visible {
        if is_hdr_popover {
            state.clear_hdr_ab_compare_and_notify();
            state.clear_active_hdr_popover_target();
        }
        if had_pin {
            state.reanchor_unpinned_panels_to(state.core.focused_output());
        }
        if !was_visible {
            return;
        }
    }

    state.bump_structure();
    let time_ms = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    if visible && is_exclusive {
        state.prepare_seat_for_exclusive_overlay(time_ms);
    }
    if is_capture_overlay {
        if visible {
            state.capture.on_capture_overlay_shown();
        } else {
            state.capture.request_unfreeze();
        }
    }
    if visible && is_hdr_popover {
        state.hdr_popover_close_emitted = false;
        state.hdr_state_dirty_for_popover = true;
    }
    state.sync_shell_exclusive_zone();
    state.sync_shell_keyboard_focus();
    state.refresh_pointer_focus(time_ms);
    state.refresh_overview_hover_from_pointer();
    state.recompute_idle_inhibition(Instant::now());

    mark_dirty(state, target);
    state.push_shell_state_snapshot();
    state.needs_redraw = true;
}

pub(super) struct DamageTarget {
    id: Option<OutputId>,
    name: Option<String>,
}

impl DamageTarget {
    pub(super) fn for_panel(panel: &ShellPanelRecord) -> Option<Self> {
        match panel.panel_key.as_str() {
            crate::capture::CAPTURE_OVERLAY_PANEL_KEY | crate::capture::CAPTURE_HUD_PANEL_KEY => {
                None
            }
            _ => Some(Self {
                id: panel.effective_output_id(),
                name: panel.output_name.clone(),
            }),
        }
    }
}

pub(super) fn mark_dirty(state: &mut KylverState, target: Option<DamageTarget>) {
    if state.core.is_locked()
        || (!state.image_capture.has_damage_tracking_sessions() && !state.capture.is_recording())
    {
        return;
    }
    let Some(DamageTarget {
        id: out_id,
        name: out_name,
    }) = target
    else {
        return;
    };
    let resolved_id = out_id.or_else(|| {
        out_name.as_deref().and_then(|name| {
            state
                .outputs
                .iter()
                .find(|o| o.info.name == name)
                .map(|o| o.id)
        })
    });
    if let Some(oid) = resolved_id {
        state.capture.mark_recording_output_dirty(oid);
    } else {
        state.capture.mark_recording_all_dirty();
    }
    if let Some(name) = out_id
        .and_then(|oid| state.outputs.get(oid))
        .map(|o| o.info.name.clone())
        .or(out_name)
    {
        state.image_capture.mark_output_dirty(&name);
    } else {
        state.image_capture.mark_all_outputs_dirty();
    }
}
