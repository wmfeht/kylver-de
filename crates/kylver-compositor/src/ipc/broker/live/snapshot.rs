// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, WindowId};
use kylver_protocol::ipc::SceneTarget;
use kylver_protocol::ipc::broker::live::{
    LiveDesktopSnapshot, LiveOutputInfo, LiveOverviewInfo, LiveWindowInfo,
};
use smithay::reexports::wayland_server::Resource;

use crate::output_registry::ManagedOutput;
use crate::state::{KylverState, logical_bounds, managed_window_metadata};
use crate::xwayland::ManagedWindow;

fn scene_target_window_id(target: Option<SceneTarget>) -> Option<u64> {
    match target {
        Some(SceneTarget::Window { window_id }) => Some(window_id),
        _ => None,
    }
}

fn rect_to_bounds(rect: kylver_core::Rect) -> [i32; 4] {
    [
        rect.x.round() as i32,
        rect.y.round() as i32,
        rect.width.max(0.0).round() as i32,
        rect.height.max(0.0).round() as i32,
    ]
}

fn output_info(state: &KylverState, managed: &ManagedOutput) -> LiveOutputInfo {
    let bounds_logical = rect_to_bounds(managed.logical_rect);
    let usable_bounds_logical = state
        .core
        .output(managed.id)
        .map_or(bounds_logical, |core_out| {
            rect_to_bounds(core_out.usable_global_rect())
        });
    LiveOutputInfo {
        id: u64::from(managed.id.0),
        name: managed.info.name.clone(),
        bounds_logical,
        usable_bounds_logical,
        scale_120: managed.info.scale_120,
        transform: managed.info.transform,
        active_workspace: state.core.active_workspace_on(managed.id),
        layout: state.core.active_layout_id_on(managed.id).to_owned(),
    }
}

fn window_pid_and_kind(state: &KylverState, id: WindowId) -> (u32, bool) {
    match state.windows.get(&id) {
        Some(ManagedWindow::X11(xw)) => (xw.pid().unwrap_or(0), true),
        Some(ManagedWindow::Wayland(tl)) => {
            let pid = tl
                .wl_surface()
                .client()
                .and_then(|client| client.get_credentials(&state.display_handle).ok())
                .and_then(|creds| u32::try_from(creds.pid).ok())
                .unwrap_or(0);
            (pid, false)
        }
        None => (0, false),
    }
}

fn window_info(
    state: &KylverState,
    id: WindowId,
    focused: Option<WindowId>,
) -> Option<LiveWindowInfo> {
    let win_state = state.core.window(id)?;
    let (app_id, title) = state
        .windows
        .get(&id)
        .map(managed_window_metadata)
        .unwrap_or_default();
    let (pid, xwayland) = window_pid_and_kind(state, id);
    let visual = state
        .visual_pose(id)
        .unwrap_or_else(|| win_state.desired_pose.clone());
    let modal_parent = state
        .modal_windows
        .contains(&id)
        .then(|| state.modal_parent_window(id))
        .flatten()
        .map(|parent| parent.0);
    Some(LiveWindowInfo {
        id: id.0,
        pid,
        app_id,
        title,
        workspace: win_state.workspace,
        output_id: u64::from(win_state.output.0),
        bounds_logical: logical_bounds(&win_state.desired_pose),
        visual_bounds_logical: logical_bounds(&visual),
        floating: win_state.floating,
        stashed: win_state.stashed,
        focused: focused == Some(id),
        modal_parent,
        xwayland,
    })
}

fn overview_info(state: &KylverState) -> Option<LiveOverviewInfo> {
    if !state.core.is_overview_active() {
        return None;
    }
    let ov = state.core.overview();
    Some(LiveOverviewInfo {
        filter: ov.filter_query.clone(),
        visible_windows: ov
            .filtered_items
            .iter()
            .filter_map(|item| item.window_id().map(|id| id.0))
            .collect(),
        selected_window: ov.selected.map(|id| id.0),
    })
}

pub(super) fn enabled_independent_output_ids(state: &KylverState) -> Vec<OutputId> {
    state
        .outputs
        .iter()
        .filter(|out| out.enabled && out.is_independent() && out.pending_change.is_none())
        .map(|out| out.id)
        .collect()
}

pub(super) fn build_desktop_snapshot(state: &KylverState) -> LiveDesktopSnapshot {
    let focused = state.core.focused_window();
    let outputs = state
        .outputs
        .iter()
        .filter(|out| out.enabled)
        .map(|out| output_info(state, out))
        .collect();
    let windows = state
        .core
        .window_order()
        .iter()
        .copied()
        .chain(state.core.stashed_window_order())
        .filter_map(|id| window_info(state, id, focused))
        .collect();
    LiveDesktopSnapshot {
        structural_revision: state.structural_revision,
        output_epoch: u64::from(state.output_management.serial()),
        outputs,
        windows,
        focused_window: focused.map(|id| id.0),
        keyboard_owner: scene_target_window_id(state.keyboard_owner()),
        pointer_target: scene_target_window_id(state.pointer_target()),
        blocking_modal: scene_target_window_id(state.blocking_modal()),
        overview_state: overview_info(state),
    }
}
