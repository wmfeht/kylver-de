// SPDX-License-Identifier: MIT

//! Shell relay, timeouts and decoding of reply envelopes.

use std::time::Duration;

use kylver_protocol::ipc::{ControlResponse, SyncCommand, is_long_running_bluetooth_dispatch};

use super::dispatch::DispatchOutcome;
use crate::{
    shell_protocol::ShellCommandReply, shell_supervisor::ShellOwnershipMode, state::KylverState,
};

/// Bounded server-side timeout waiting for `kylver_shell_manager_v1.shell_reply` so `kylverctl`
/// receives a clean JSON error before its client socket read timeout expires.
pub(super) const SHELL_REPLY_TIMEOUT: Duration = Duration::from_millis(1500);

/// Extended server-side reply timeout for relayed `ControlRequest::Sync` passes, which may
/// evaluate multiple `.luau` reducers, write config files, and run `gsettings`/reload hooks.
pub(super) const SYNC_SHELL_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) const BLUETOOTH_SHELL_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) const SHELL_RESTART_TIMEOUT: Duration = Duration::from_secs(12);

/// Reserved internal `kylver_shell_v1.shell_command` target used to relay `ControlRequest::Sync`
/// commands to `kylver-shell`'s `SyncService`.
pub(super) const SYNC_SHELL_COMMAND_TARGET: &str = "__kylver_sync__";

/// Action string paired with [`SYNC_SHELL_COMMAND_TARGET`] on `kylver_shell_v1.shell_command`.
pub(super) const SYNC_SHELL_COMMAND_ACTION: &str = "sync";

/// Conservative byte cap for inline `shell_command` JSON payloads so Wayland's 4096-byte outgoing
/// message buffer is never exceeded.
const MAX_INLINE_SHELL_COMMAND_ARGS_BYTES: usize = 3072;

fn is_control_response_envelope(obj: &serde_json::Map<String, serde_json::Value>) -> bool {
    let Some(status) = obj.get("status").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if status != "ok" && status != "err" {
        return false;
    }
    obj.keys()
        .all(|key| matches!(key.as_str(), "status" | "message" | "data"))
}

fn envelope(value: &serde_json::Value) -> Option<ControlResponse> {
    if !is_control_response_envelope(value.as_object()?) {
        return None;
    }
    serde_json::from_value(value.clone()).ok()
}

pub(super) fn format_shell_reply(reply: &ShellCommandReply) -> ControlResponse {
    let trimmed = reply.json_payload.trim();
    if !reply.ok {
        return shell_error(trimmed);
    }
    if trimmed.is_empty() {
        return ControlResponse::ok("ok");
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return ControlResponse::ok(trimmed);
    };
    if let Some(parsed) = envelope(&val) {
        return parsed;
    }
    if let Some(s) = val.as_str() {
        return ControlResponse::ok(s);
    }
    ControlResponse::ok_data("ok", val)
}

fn shell_error(trimmed: &str) -> ControlResponse {
    if trimmed.is_empty() {
        return ControlResponse::err("shell command failed");
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return ControlResponse::err(trimmed);
    };
    if let Some(ControlResponse::Err { message }) = envelope(&val) {
        return ControlResponse::err(message);
    }
    ControlResponse::err(
        val.get("message")
            .or_else(|| val.get("error"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(trimmed),
    )
}

pub(super) fn relay(
    state: &mut KylverState,
    target: &str,
    action: &str,
    args: &[String],
) -> DispatchOutcome {
    if state.shell.panels().any(|panel| {
        panel.visible && panel.panel_key == target.trim() && panel.protection.blocked()
    }) {
        return DispatchOutcome::Immediate(ControlResponse::err("protected shell panel"));
    }
    if target.trim() == SYNC_SHELL_COMMAND_TARGET {
        return DispatchOutcome::Immediate(ControlResponse::err("reserved internal shell target"));
    }
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err("kylver-shell is not connected"));
    }
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "[]".to_owned());
    let seq = state.shell.next_command_seq();
    state
        .shell
        .send_shell_command(seq, target, action, &args_json);
    let timeout = if is_long_running_bluetooth_dispatch(target, action) {
        BLUETOOTH_SHELL_REPLY_TIMEOUT
    } else {
        SHELL_REPLY_TIMEOUT
    };
    DispatchOutcome::Relayed { seq, timeout }
}

pub(super) fn sync(state: &mut KylverState, command: SyncCommand) -> DispatchOutcome {
    if let Err(msg) = command.validate() {
        return DispatchOutcome::Immediate(ControlResponse::err(msg));
    }
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err(
            "kylver-shell is not connected; start kylver-shell to run external app sync",
        ));
    }
    let args_json = match serde_json::to_string(&command) {
        Ok(json) => json,
        Err(err) => {
            return DispatchOutcome::Immediate(ControlResponse::err(format!(
                "failed to serialize sync command: {err}"
            )));
        }
    };
    if args_json.len() > MAX_INLINE_SHELL_COMMAND_ARGS_BYTES {
        return DispatchOutcome::Immediate(ControlResponse::err(
            "sync command payload exceeds maximum inline Wayland command size",
        ));
    }
    let seq = state.shell.next_command_seq();
    state.shell.send_shell_command(
        seq,
        SYNC_SHELL_COMMAND_TARGET,
        SYNC_SHELL_COMMAND_ACTION,
        &args_json,
    );
    DispatchOutcome::Relayed {
        seq,
        timeout: SYNC_SHELL_REPLY_TIMEOUT,
    }
}

pub(super) fn dispatch_panel(
    state: &mut KylverState,
    message: String,
    send: impl FnOnce(&mut crate::shell_protocol::ShellProtocolState),
) -> ControlResponse {
    if !state.shell.is_connected() {
        return ControlResponse::err("kylver-shell is not connected");
    }
    send(&mut state.shell);
    ControlResponse::ok(message)
}

pub(super) fn reload(state: &mut KylverState) -> DispatchOutcome {
    #[cfg(not(test))]
    state.reload_shell_toml_config();
    relay(state, "shell", "reload", &[])
}

pub(super) fn restart(state: &mut KylverState, wait: bool) -> DispatchOutcome {
    match state.shell_ownership_mode {
        ShellOwnershipMode::CompositorOwned => {
            state.request_shell_restart();
            if wait {
                DispatchOutcome::ShellRestart {
                    timeout: SHELL_RESTART_TIMEOUT,
                }
            } else {
                DispatchOutcome::Immediate(ControlResponse::ok_data(
                    "kylver-shell restart requested",
                    serde_json::json!({ "status": "queued" }),
                ))
            }
        }
        ShellOwnershipMode::ExternalSystemd => DispatchOutcome::Immediate(ControlResponse::err(
            "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`",
        )),
        ShellOwnershipMode::Disabled => DispatchOutcome::Immediate(ControlResponse::err(
            "kylver-shell is disabled (--no-shell)",
        )),
    }
}
