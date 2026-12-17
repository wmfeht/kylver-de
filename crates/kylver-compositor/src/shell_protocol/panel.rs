// SPDX-License-Identifier: MIT

//! Panel requests and visibility side effects.

use std::time::Instant;

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, PanelGlassSpec},
    wayland::server::{
        kylver_shell_manager_v1::{Edge, KeyboardInteractivity},
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};

use smithay::reexports::wayland_server::WEnum;

use super::{PanelGeometry, ShellPanelRecord, frames};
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
        SetVisible { visible } => set_visible(state, panel_id, visible != 0),
        CommitFrame {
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
        } => {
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
        Destroy => {
            state.remove_shell_panel(panel_id);
        }
        _ => {}
    }
}

fn set_geometry(state: &mut KylverState, id: PanelId, next: PanelGeometry) {
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    if panel.geometry == next {
        return;
    }
    panel.geometry = next;
    state.sync_shell_exclusive_zone();
    state.sync_pointer_focus_if_changed(state.elapsed_ms());
    state.push_shell_state_snapshot();
    state.needs_redraw = true;
}

fn set_zone(state: &mut KylverState, id: PanelId, edge: WEnum<Edge>, size: i32) {
    let edge = edge.into_result().unwrap_or(Edge::None);
    if let Some(panel) = state.shell.panel_mut(id) {
        panel.exclusive_edge = edge;
        panel.exclusive_size = size.max(0);
    }
    state.sync_shell_exclusive_zone();
    state.needs_redraw = true;
}

fn keyboard(state: &mut KylverState, id: PanelId, mode: WEnum<KeyboardInteractivity>) {
    let mode = mode.into_result().unwrap_or(KeyboardInteractivity::None);
    if let Some(panel) = state.shell.panel_mut(id) {
        panel.keyboard_interactivity = mode;
    }
    state.sync_shell_keyboard_focus();
}

fn set_visible(state: &mut KylverState, id: PanelId, visible: bool) {
    let Some(panel) = state.shell.panel_mut(id) else {
        return;
    };
    if panel.visible == visible {
        return;
    }
    panel.visible = visible;
    let is_capture_overlay = panel.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY;
    let target = DamageTarget::for_panel(panel);
    let time_ms = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    if is_capture_overlay {
        if visible {
            state.prepare_seat_for_capture_overlay(time_ms);
            state.capture.on_capture_overlay_shown();
        } else {
            state.capture.request_unfreeze();
        }
    }
    state.sync_shell_exclusive_zone();
    state.sync_shell_keyboard_focus();
    state.refresh_pointer_focus(time_ms);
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
                id: panel.output_id,
                name: panel.output_name.clone(),
            }),
        }
    }
}

pub(super) fn mark_dirty(state: &mut KylverState, target: Option<DamageTarget>) {
    if state.core.is_locked() || !state.image_capture.has_damage_tracking_sessions() {
        return;
    }
    let Some(DamageTarget {
        id: out_id,
        name: out_name,
    }) = target
    else {
        return;
    };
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
