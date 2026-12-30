// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_protocol::ipc::{ControlResponse, SyncCommand, is_long_running_bluetooth_dispatch};

use super::dispatch::DispatchOutcome;
use crate::{
    shell_protocol::ShellCommandReply, shell_supervisor::ShellOwnershipMode, state::KylverState,
};

pub(super) const SHELL_REPLY_TIMEOUT: Duration = Duration::from_millis(1500);

pub(super) const SYNC_SHELL_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) const BLUETOOTH_SHELL_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) const SHELL_RESTART_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) const SYNC_SHELL_COMMAND_TARGET: &str = "__kylver_sync__";

pub(super) const SYNC_SHELL_COMMAND_ACTION: &str = "sync";

pub(super) const DIAGNOSTICS_SHELL_COMMAND_TARGET: &str = "__kylver_diagnostics__";

pub(super) const DIAGNOSTICS_SHELL_COMMAND_ACTION: &str = "run";

pub(super) const DIAGNOSTICS_SHELL_REPLY_TIMEOUT: Duration = Duration::from_secs(12);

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
    if matches!(
        target.trim(),
        SYNC_SHELL_COMMAND_TARGET | DIAGNOSTICS_SHELL_COMMAND_TARGET
    ) {
        return DispatchOutcome::Immediate(ControlResponse::err("reserved internal shell target"));
    }
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err("kylver-shell is not connected"));
    }
    let args_json = serde_json::to_string(args).unwrap_or_else(|_| "[]".to_owned());
    let timeout = if is_long_running_bluetooth_dispatch(target, action) {
        BLUETOOTH_SHELL_REPLY_TIMEOUT
    } else {
        SHELL_REPLY_TIMEOUT
    };
    send_command(
        state,
        ShellCommand {
            target,
            action,
            args_json: &args_json,
            timeout,
        },
    )
}

struct ShellCommand<'a> {
    target: &'a str,
    action: &'a str,
    args_json: &'a str,
    timeout: Duration,
}

fn send_command(state: &mut KylverState, cmd: ShellCommand<'_>) -> DispatchOutcome {
    let seq = state.shell.next_command_seq();
    match state
        .shell
        .send_shell_command(seq, cmd.target, cmd.action, cmd.args_json)
    {
        Ok(()) => DispatchOutcome::Relayed {
            seq,
            timeout: cmd.timeout,
        },
        Err(error) => DispatchOutcome::Immediate(ControlResponse::err(error)),
    }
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
    send_command(
        state,
        ShellCommand {
            target: SYNC_SHELL_COMMAND_TARGET,
            action: SYNC_SHELL_COMMAND_ACTION,
            args_json: &args_json,
            timeout: SYNC_SHELL_REPLY_TIMEOUT,
        },
    )
}

pub(super) fn diagnostics(state: &mut KylverState) -> DispatchOutcome {
    if !state.shell.is_connected() {
        return DispatchOutcome::Immediate(ControlResponse::err(
            "kylver-shell is not connected; start kylver-shell to run live diagnostics",
        ));
    }
    send_command(
        state,
        ShellCommand {
            target: DIAGNOSTICS_SHELL_COMMAND_TARGET,
            action: DIAGNOSTICS_SHELL_COMMAND_ACTION,
            args_json: "{}",
            timeout: DIAGNOSTICS_SHELL_REPLY_TIMEOUT,
        },
    )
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

pub(super) fn status(state: &KylverState) -> ControlResponse {
    let disable_reason = state
        .shell_disable_reason
        .map(kylver_tokens::ShellDisableReason::as_str);
    let payload = serde_json::json!({
        "ownership_mode": state.shell_ownership_mode.as_str(),
        "disable_reason": disable_reason,
        "connected": state.shell.is_connected(),
        "supervisor_state": state.shell_supervisor_status.as_str(),
        "panel_count": state.shell.panel_summaries().len(),
        "layer_surface_count": state.layer_shell.all_surfaces().count(),
    });
    let message = match (state.shell_ownership_mode, disable_reason) {
        (ShellOwnershipMode::Disabled, Some(reason)) => {
            format!("kylver-shell is disabled ({reason})")
        }
        (ShellOwnershipMode::Disabled, None) => "kylver-shell is disabled".to_owned(),
        (mode, _) => format!(
            "kylver-shell mode={} connected={}",
            mode.as_str(),
            state.shell.is_connected()
        ),
    };
    ControlResponse::ok_data(message, payload)
}

pub(super) fn reload(state: &mut KylverState) -> DispatchOutcome {
    #[cfg(not(test))]
    state.reload_shell_toml_config();
    if state.shell_ownership_mode == ShellOwnershipMode::Disabled {
        return DispatchOutcome::Immediate(ControlResponse::ok(
            "reloaded compositor config; kylver-shell is disabled",
        ));
    }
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
        ShellOwnershipMode::Disabled => {
            let msg = match state.shell_disable_reason {
                Some(reason) => format!("kylver-shell is disabled ({})", reason.as_str()),
                None => "kylver-shell is disabled (--no-shell)".to_owned(),
            };
            DispatchOutcome::Immediate(ControlResponse::err(msg))
        }
    }
}
