// SPDX-License-Identifier: MIT

//! Responses that expose serialized compositor state.

use kylver_protocol::ipc::ControlResponse;
use serde::Serialize;

use crate::state::KylverState;

pub(super) fn snapshot(
    message: impl Into<String>,
    description: &str,
    value: &impl Serialize,
) -> ControlResponse {
    match serde_json::to_value(value) {
        Ok(data) => ControlResponse::ok_data(message, data),
        Err(err) => ControlResponse::err(format!("failed to serialize {description}: {err}")),
    }
}

pub(super) fn status(state: &KylverState) -> ControlResponse {
    snapshot(
        "status",
        "status snapshot",
        &state.public_compositor_snapshot(),
    )
}

pub(super) fn windows(state: &KylverState) -> ControlResponse {
    snapshot("windows", "windows", &state.window_summaries())
}

pub(super) fn panels(state: &KylverState) -> ControlResponse {
    snapshot("panels", "shell panels", &state.shell.panel_summaries())
}
