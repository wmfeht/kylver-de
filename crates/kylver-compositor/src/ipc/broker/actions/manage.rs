// SPDX-License-Identifier: MIT

use kylver_core::{Action, CloseOverviewMode, OutputId, OverviewDirection, WindowId, WorkspaceKey};
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::ipc::Direction;

use super::{
    ActionError, ActionReply, ActionResult, DesktopManageGrant, WindowManageGrant,
    check_modal_unblocked, check_revision_and_epoch, check_session_accessible,
    has_visible_shell_modal, validate_live_output, verify_window_identity,
};
use crate::state::KylverState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ipc::broker) enum WindowManageRequest {
    Focus {
        window: Option<WindowId>,
    },
    Close {
        window: Option<WindowId>,
    },
    MoveWorkspace {
        window: Option<WindowId>,
        workspace: Option<u32>,
    },
    MoveOutput {
        window: Option<WindowId>,
        output: Option<OutputId>,
    },
    ToggleFloat {
        window: Option<WindowId>,
    },
    Stash {
        window: Option<WindowId>,
    },
    Unstash {
        window: Option<WindowId>,
        workspace: Option<u32>,
    },
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ipc::broker) enum SessionPowerAction {
    QuitSession,
    Suspend,
    Poweroff,
    Lock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ipc::broker) enum DesktopManageRequest {
    SwitchWorkspace {
        output: Option<OutputId>,
        workspace: Option<u32>,
    },
    SetLayout {
        output: Option<OutputId>,
        layout: Option<String>,
    },
    CycleLayout {
        output: Option<OutputId>,
    },
    OverviewOpen,
    OverviewClose {
        confirm: bool,
    },
    OverviewToggle,
    OverviewSetFilter {
        filter: String,
    },
    OverviewMoveSelection {
        direction: Direction,
    },
    #[cfg(test)]
    OverviewConfirmPull,
    LauncherOpen,
    LauncherClose,
    LauncherToggle,
    #[cfg(test)]
    SessionPower(SessionPowerAction),
}

#[cfg(test)]
pub(in crate::ipc::broker) fn is_session_power_action(raw: &str) -> bool {
    let normalized = raw
        .trim()
        .to_ascii_lowercase()
        .replace(['-', '_', '.', ' '], "");
    let bare = normalized
        .strip_prefix("session")
        .or_else(|| normalized.strip_suffix("session"))
        .unwrap_or(&normalized);
    matches!(
        bare,
        "quit" | "suspend" | "poweroff" | "shutdown" | "reboot" | "hibernate" | "lock" | "logout"
    )
}

fn require_window(
    window: Option<WindowId>,
    grant: &WindowManageGrant,
) -> Result<WindowId, ActionError> {
    let id = window
        .ok_or_else(|| ActionError::new(ErrorCode::InvalidArgument, "window id is required"))?;
    if id != grant.window {
        return Err(ActionError::new(
            ErrorCode::Denied,
            format!("window {} is not covered by grant", id.0),
        ));
    }
    Ok(id)
}

fn require_workspace(workspace: Option<u32>) -> Result<u32, ActionError> {
    let ws = workspace
        .ok_or_else(|| ActionError::new(ErrorCode::InvalidArgument, "workspace is required"))?;
    if ws == 0 || ws > WorkspaceKey::MAX_INDEX {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            format!(
                "workspace {ws} out of range 1..={}",
                WorkspaceKey::MAX_INDEX
            ),
        ));
    }
    Ok(ws)
}

fn require_output(output: Option<OutputId>) -> Result<OutputId, ActionError> {
    output.ok_or_else(|| ActionError::new(ErrorCode::InvalidArgument, "output id is required"))
}

fn validate_window_grant(
    state: &KylverState,
    grant: &WindowManageGrant,
    window: Option<WindowId>,
) -> Result<WindowId, ActionError> {
    check_session_accessible(state)?;
    let win_id = require_window(window, grant)?;
    check_revision_and_epoch(state, grant.structural_revision, grant.output_epoch)?;
    validate_live_output(state, grant.output_id)?;
    if state.core.focused_window() != grant.expected_focus {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "focused window changed since grant",
        ));
    }
    if state.core.window(win_id).is_none() {
        return Err(ActionError::new(ErrorCode::NotFound, "window not found"));
    }
    if state.core.output_for_window(win_id) != Some(grant.output_id) {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "window moved to a different output",
        ));
    }
    verify_window_identity(state, win_id, &grant.surface_id, grant.kind)?;
    check_modal_unblocked(state, win_id)?;
    Ok(win_id)
}

fn verified_window_reply(state: &KylverState, win_id: WindowId) -> ActionResult {
    let win = state
        .core
        .window(win_id)
        .ok_or_else(|| ActionError::new(ErrorCode::Interrupted, "window disappeared"))?;
    let mut reply = ActionReply::from_state(state);
    reply.window_id = Some(win_id.0);
    reply.workspace = Some(win.workspace);
    reply.output_id = Some(u64::from(win.output.0));
    reply.floating = Some(win.floating);
    reply.stashed = Some(win.stashed);
    Ok(reply)
}

fn require_stash_state(
    state: &KylverState,
    win_id: WindowId,
    expected: bool,
) -> Result<(), ActionError> {
    if state.core.is_window_stashed(win_id) != expected {
        let msg = if expected {
            "window is not stashed"
        } else {
            "window is stashed"
        };
        return Err(ActionError::new(ErrorCode::Blocked, msg));
    }
    Ok(())
}

fn ensure_condition(ok: bool, msg: &str) -> Result<(), ActionError> {
    if !ok {
        return Err(ActionError::new(ErrorCode::Interrupted, msg));
    }
    Ok(())
}

fn wm_focus(state: &mut KylverState, win_id: WindowId) -> ActionResult {
    require_stash_state(state, win_id, false)?;
    let ok = state.focus_window(win_id) && state.core.focused_window() == Some(win_id);
    ensure_condition(ok, "window focus verification failed")?;
    verified_window_reply(state, win_id)
}

fn wm_close(state: &mut KylverState, win_id: WindowId) -> ActionResult {
    ensure_condition(state.close_window(win_id), "window close delivery failed")?;
    let mut reply = ActionReply::from_state(state);
    reply.window_id = Some(win_id.0);
    reply.close_requested = true;
    Ok(reply)
}

fn wm_move_workspace(
    state: &mut KylverState,
    win_id: WindowId,
    workspace: Option<u32>,
) -> ActionResult {
    let target = require_workspace(workspace)?;
    require_stash_state(state, win_id, false)?;
    state.dispatch(Action::MoveWindowsToWorkspace {
        windows: vec![win_id],
        workspace: target,
    });
    ensure_condition(
        state.core.window(win_id).map(|w| w.workspace) == Some(target),
        "window workspace move verification failed",
    )?;
    verified_window_reply(state, win_id)
}

fn wm_move_output(
    state: &mut KylverState,
    win_id: WindowId,
    output: Option<OutputId>,
) -> ActionResult {
    let dest = require_output(output)?;
    validate_live_output(state, dest)?;
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: dest,
    });
    ensure_condition(
        state.core.output_for_window(win_id) == Some(dest),
        "window output move verification failed",
    )?;
    verified_window_reply(state, win_id)
}

fn wm_toggle_float(state: &mut KylverState, win_id: WindowId) -> ActionResult {
    let was_floating = state
        .core
        .window(win_id)
        .ok_or_else(|| ActionError::new(ErrorCode::NotFound, "window not found"))?
        .floating;
    state.dispatch(Action::ToggleFloating { id: win_id });
    ensure_condition(
        state.core.window(win_id).map(|w| w.floating) == Some(!was_floating),
        "toggle_float verification failed",
    )?;
    verified_window_reply(state, win_id)
}

fn wm_stash(state: &mut KylverState, win_id: WindowId) -> ActionResult {
    require_stash_state(state, win_id, false)?;
    state.dispatch(Action::StashWindow(win_id));
    ensure_condition(
        state.core.is_window_stashed(win_id),
        "stash verification failed",
    )?;
    verified_window_reply(state, win_id)
}

fn wm_unstash(state: &mut KylverState, win_id: WindowId, workspace: Option<u32>) -> ActionResult {
    let target = require_workspace(workspace)?;
    require_stash_state(state, win_id, true)?;
    state.dispatch(Action::UnstashWindow {
        id: win_id,
        target_workspace: target,
    });
    ensure_condition(
        state.core.window(win_id).map(|w| (w.stashed, w.workspace)) == Some((false, target)),
        "unstash verification failed",
    )?;
    verified_window_reply(state, win_id)
}

pub(in crate::ipc::broker) fn execute_window_manage(
    state: &mut KylverState,
    grant: &WindowManageGrant,
    request: WindowManageRequest,
) -> ActionResult {
    match request {
        WindowManageRequest::Focus { window } => {
            wm_focus(state, validate_window_grant(state, grant, window)?)
        }
        WindowManageRequest::Close { window } => {
            wm_close(state, validate_window_grant(state, grant, window)?)
        }
        WindowManageRequest::MoveWorkspace { window, workspace } => wm_move_workspace(
            state,
            validate_window_grant(state, grant, window)?,
            workspace,
        ),
        WindowManageRequest::MoveOutput { window, output } => {
            wm_move_output(state, validate_window_grant(state, grant, window)?, output)
        }
        WindowManageRequest::ToggleFloat { window } => {
            wm_toggle_float(state, validate_window_grant(state, grant, window)?)
        }
        WindowManageRequest::Stash { window } => {
            wm_stash(state, validate_window_grant(state, grant, window)?)
        }
        WindowManageRequest::Unstash { window, workspace } => wm_unstash(
            state,
            validate_window_grant(state, grant, window)?,
            workspace,
        ),
    }
}

fn validate_desktop_output(
    state: &KylverState,
    grant: &DesktopManageGrant,
    output: Option<OutputId>,
) -> Result<OutputId, ActionError> {
    let out = require_output(output)?;
    validate_live_output(state, out)?;
    if !grant.allowed_outputs.contains(&out) {
        return Err(ActionError::new(
            ErrorCode::Denied,
            format!("output {} is not covered by desktop.manage grant", out.0),
        ));
    }
    Ok(out)
}

fn overview_reply(state: &KylverState) -> ActionReply {
    let ov = state.core.overview();
    let mut reply = ActionReply::from_state(state);
    reply.overview_active = Some(ov.active);
    reply.overview_filter = Some(ov.filter_query.clone());
    reply.overview_selected = ov.selected.map(|id| id.0);
    reply
}

fn require_overview_active(state: &KylverState) -> Result<(), ActionError> {
    if !state.core.is_overview_active() {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "overview is not active",
        ));
    }
    Ok(())
}

fn ensure_overview_state(state: &KylverState, expected: bool, msg: &str) -> ActionResult {
    if state.core.is_overview_active() != expected {
        return Err(ActionError::new(ErrorCode::Interrupted, msg));
    }
    Ok(overview_reply(state))
}

fn overview_direction(direction: Direction) -> OverviewDirection {
    match direction {
        Direction::Left => OverviewDirection::Left,
        Direction::Right => OverviewDirection::Right,
        Direction::Up => OverviewDirection::Up,
        Direction::Down => OverviewDirection::Down,
    }
}

fn execute_overview(state: &mut KylverState, request: DesktopManageRequest) -> ActionResult {
    match request {
        DesktopManageRequest::OverviewOpen => {
            state.dispatch(Action::OpenOverview);
            ensure_overview_state(state, true, "overview failed to open")
        }
        DesktopManageRequest::OverviewClose { confirm } => {
            let mode = if confirm {
                CloseOverviewMode::Confirm
            } else {
                CloseOverviewMode::Cancel
            };
            state.dispatch(Action::CloseOverview { mode });
            ensure_overview_state(state, false, "overview failed to close")
        }
        DesktopManageRequest::OverviewToggle => {
            let was = state.core.is_overview_active();
            state.dispatch(Action::ToggleOverview);
            ensure_overview_state(state, !was, "overview toggle did not change state")
        }
        DesktopManageRequest::OverviewSetFilter { filter } => {
            require_overview_active(state)?;
            state.dispatch(Action::OverviewSetFilter(filter.clone()));
            if state.core.overview().filter_query != filter {
                return Err(ActionError::new(
                    ErrorCode::Interrupted,
                    "overview filter verification failed",
                ));
            }
            Ok(overview_reply(state))
        }
        DesktopManageRequest::OverviewMoveSelection { direction } => {
            require_overview_active(state)?;
            state.dispatch(Action::OverviewMoveSelection(overview_direction(direction)));
            Ok(overview_reply(state))
        }
        #[cfg(test)]
        DesktopManageRequest::OverviewConfirmPull => {
            require_overview_active(state)?;
            state.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            });
            ensure_overview_state(state, false, "overview confirm_pull failed to close")
        }
        _ => Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "unexpected action",
        )),
    }
}

fn dm_switch_workspace(
    state: &mut KylverState,
    grant: &DesktopManageGrant,
    output: Option<OutputId>,
    workspace: Option<u32>,
) -> ActionResult {
    let out = validate_desktop_output(state, grant, output)?;
    let target = require_workspace(workspace)?;
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out,
        workspace: target,
    });
    if state.core.active_workspace_on(out) != target {
        return Err(ActionError::new(
            ErrorCode::Interrupted,
            "workspace switch verification failed",
        ));
    }
    let mut reply = ActionReply::from_state(state);
    reply.output_id = Some(u64::from(out.0));
    reply.workspace = Some(target);
    Ok(reply)
}

fn dm_set_layout(
    state: &mut KylverState,
    grant: &DesktopManageGrant,
    output: Option<OutputId>,
    layout: Option<String>,
) -> ActionResult {
    let out = validate_desktop_output(state, grant, output)?;
    let name = layout
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ActionError::new(ErrorCode::InvalidArgument, "layout id is required"))?;
    let resolved = state
        .set_layout_on_output(out, &name)
        .map_err(|msg| ActionError::new(ErrorCode::InvalidArgument, msg))?;
    if state.core.active_layout_id_on(out) != resolved {
        return Err(ActionError::new(
            ErrorCode::Interrupted,
            "layout change verification failed",
        ));
    }
    let mut reply = ActionReply::from_state(state);
    reply.output_id = Some(u64::from(out.0));
    reply.layout = Some(resolved);
    Ok(reply)
}

fn dm_cycle_layout(
    state: &mut KylverState,
    grant: &DesktopManageGrant,
    output: Option<OutputId>,
) -> ActionResult {
    let out = validate_desktop_output(state, grant, output)?;
    state.dispatch(Action::CycleWorkspaceLayoutOnOutput { output: out });
    let mut reply = ActionReply::from_state(state);
    reply.output_id = Some(u64::from(out.0));
    reply.layout = Some(state.core.active_layout_id_on(out).to_owned());
    Ok(reply)
}

fn execute_launcher(state: &mut KylverState, action: &'static str) -> ActionResult {
    if !state.shell.is_connected() {
        return Err(ActionError::new(
            ErrorCode::Unavailable,
            "kylver-shell is not connected",
        ));
    }
    state.shell.send_launcher_command(action, "");
    let mut reply = ActionReply::from_state(state);
    reply.launcher_action = Some(action);
    Ok(reply)
}

pub(in crate::ipc::broker) fn execute_desktop_manage(
    state: &mut KylverState,
    grant: &DesktopManageGrant,
    request: DesktopManageRequest,
) -> ActionResult {
    #[cfg(test)]
    if let DesktopManageRequest::SessionPower(action) = request {
        return Err(ActionError::new(
            ErrorCode::Denied,
            format!("session power action {action:?} is forbidden"),
        ));
    }
    check_session_accessible(state)?;
    if has_visible_shell_modal(state) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "shell modal panel is active",
        ));
    }
    check_revision_and_epoch(state, grant.structural_revision, grant.output_epoch)?;

    match request {
        DesktopManageRequest::SwitchWorkspace { output, workspace } => {
            dm_switch_workspace(state, grant, output, workspace)
        }
        DesktopManageRequest::SetLayout { output, layout } => {
            dm_set_layout(state, grant, output, layout)
        }
        DesktopManageRequest::CycleLayout { output } => dm_cycle_layout(state, grant, output),
        DesktopManageRequest::LauncherOpen => execute_launcher(state, "show"),
        DesktopManageRequest::LauncherClose => execute_launcher(state, "close"),
        DesktopManageRequest::LauncherToggle => execute_launcher(state, "toggle"),
        #[cfg(test)]
        DesktopManageRequest::SessionPower(action) => Err(ActionError::new(
            ErrorCode::Denied,
            format!("session power action {action:?} is forbidden"),
        )),
        overview => execute_overview(state, overview),
    }
}
