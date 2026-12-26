// SPDX-License-Identifier: MIT

//! Focus, floating state and stash operations.

use kylver_core::{Action, WindowId};
use kylver_protocol::ipc::ControlResponse;

use crate::state::KylverState;

pub(super) fn focus(state: &mut KylverState, id: u64) -> ControlResponse {
    if state.core.is_locked() {
        return ControlResponse::err("session is locked");
    }
    let win_id = WindowId(id);
    if state.core.is_window_stashed(win_id) {
        return ControlResponse::err(format!(
            "window {id} is stashed; run `kylverctl window unstash {id}` to restore it"
        ));
    }
    if state.focus_window(win_id) {
        ControlResponse::ok(format!("Focused window {id}"))
    } else {
        ControlResponse::err(format!("window {id} not found"))
    }
}

pub(super) fn close(state: &mut KylverState, id: Option<u64>) -> ControlResponse {
    let target = id.map(WindowId).or_else(|| state.core.focused_window());
    match target {
        Some(win_id) if state.close_window(win_id) => {
            ControlResponse::ok(format!("Closed window {}", win_id.0))
        }
        Some(win_id) => ControlResponse::err(format!("window {} not found", win_id.0)),
        None => ControlResponse::err("no focused window"),
    }
}

pub(super) fn toggle_float(state: &mut KylverState, id: Option<u64>) -> ControlResponse {
    let target = id.map(WindowId).or_else(|| state.core.focused_window());
    match target {
        Some(win_id) if state.core.window(win_id).is_some() => {
            state.dispatch(Action::ToggleFloating { id: win_id });
            ControlResponse::ok(format!("Toggled floating state for window {}", win_id.0))
        }
        Some(win_id) => ControlResponse::err(format!("window {} not found", win_id.0)),
        None => ControlResponse::err("no focused window"),
    }
}

pub(super) fn stash(state: &mut KylverState, id: Option<u64>) -> ControlResponse {
    let Some(win_id) = id.map(WindowId).or_else(|| state.core.focused_window()) else {
        return ControlResponse::err("no focused window");
    };
    if id.is_none() {
        state.dispatch(Action::StashFocused);
    } else if state.core.window(win_id).is_none() {
        return ControlResponse::err(format!("window {} not found", win_id.0));
    } else {
        state.dispatch(Action::StashWindow(win_id));
    }
    ControlResponse::ok(format!("Stashed window {}", win_id.0))
}

pub(super) fn unstash(state: &mut KylverState, id: Option<u64>) -> ControlResponse {
    if state.core.is_locked() {
        return ControlResponse::err("session is locked");
    }
    let target = match id {
        Some(raw_id) => {
            let win_id = WindowId(raw_id);
            if state.core.window(win_id).is_none() {
                return ControlResponse::err(format!("window {raw_id} not found"));
            }
            if !state.core.is_window_stashed(win_id) {
                return ControlResponse::err(format!("window {raw_id} is not stashed"));
            }
            win_id
        }
        None => match state.core.stashed_window_order().last().copied() {
            Some(win_id) => win_id,
            None => {
                return ControlResponse::err("no stashed windows");
            }
        },
    };
    let target_workspace = state.core.active_workspace();
    state.dispatch(Action::UnstashWindow {
        id: target,
        target_workspace,
    });
    if state.core.is_window_stashed(target) {
        return ControlResponse::err(format!("window {} remained stashed", target.0));
    }
    ControlResponse::ok(format!(
        "Unstashed window {} to workspace {target_workspace}",
        target.0
    ))
}
