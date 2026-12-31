// SPDX-License-Identifier: MIT

use kylver_core::{Action, DpmsMode};
use kylver_protocol::ipc::{CaptureAction, ControlResponse, DpmsAction, LockAction};
use serde_json::json;

use super::query_commands::snapshot;
use crate::state::{KylverState, SettingsLaunchOutcome};

pub(super) fn settings(state: &mut KylverState, page: Option<String>) -> ControlResponse {
    let clean_page = page
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    match state.open_settings(clean_page.clone()) {
        SettingsLaunchOutcome::Focused { window_id } => ControlResponse::ok_data(
            "Focused Kylver Settings",
            json!({
                "focused": true,
                "window_id": window_id.0,
                "page": clean_page,
            }),
        ),
        SettingsLaunchOutcome::Spawned { program, args } => ControlResponse::ok_data(
            "Launched Kylver Settings",
            json!({
                "focused": false,
                "program": program,
                "args": args,
                "page": clean_page,
            }),
        ),
        SettingsLaunchOutcome::Failed { reason } => ControlResponse::err(reason),
    }
}

pub(super) fn reload_workflows(state: &mut KylverState) -> ControlResponse {
    state.reload_workflows();
    state.reconcile_hotkeys_with_compositor_binds();
    let workflows: Vec<String> = state
        .workflow_registry
        .loaded_ids()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let override_count = state.workflow_registry.overrides().bindings.len();
    ControlResponse::ok_data(
        "Workflows reloaded",
        json!({
            "workflows": workflows,
            "override_count": override_count,
        }),
    )
}

pub(super) fn capture(state: &mut KylverState, action: CaptureAction) -> ControlResponse {
    if matches!(action, CaptureAction::Status) {
        return snapshot(
            "capture-status",
            "capture status",
            &state.capture.status_snapshot(),
        );
    }
    match state.execute_capture_action(action) {
        Ok(msg) => {
            let status = state.capture.status_snapshot();
            let data = serde_json::to_value(&status).unwrap_or(serde_json::Value::Null);
            ControlResponse::ok_data(msg, data)
        }
        Err(err) => ControlResponse::err(err),
    }
}

pub(super) fn lock(state: &mut KylverState, action: LockAction) -> ControlResponse {
    let msg = match action {
        LockAction::Lock => {
            if !state.request_managed_session_lock() {
                return ControlResponse::err(
                    "session lock ignored: builtin_locker = false and no [lock] command configured",
                );
            }
            "session lock requested"
        }
        LockAction::Status => "lock-status",
        LockAction::Wake => {
            state.dispatch(Action::SetDpms(DpmsMode::On));
            "displays woken"
        }
    };
    ControlResponse::ok_data(
        msg,
        json!({
            "locked": state.core.is_locked(),
            "phase": state.core.session_lock_phase().as_str(),
            "secure": state.is_session_lock_secure(),
            "dpms_on": state.core.is_dpms_on(),
        }),
    )
}

pub(super) fn dpms(
    state: &mut KylverState,
    action: DpmsAction,
    output: Option<String>,
) -> ControlResponse {
    let msg = match action {
        DpmsAction::On => {
            state.request_dpms(DpmsMode::On, output.clone());
            "dpms on"
        }
        DpmsAction::Off => {
            state.request_dpms(DpmsMode::Off, output.clone());
            "dpms off"
        }
        DpmsAction::Toggle => {
            state.request_dpms(DpmsMode::Toggle, output.clone());
            "dpms toggled"
        }
        DpmsAction::Status => "dpms-status",
    };
    ControlResponse::ok_data(
        msg,
        json!({"dpms_on":state.core.is_dpms_on(),"output":output}),
    )
}
