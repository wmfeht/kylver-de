// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_protocol::ipc::{CompositorSnapshot, ControlRequest, ControlResponse, send_request};

use super::{CheckStatus, DoctorCheck, DoctorContext};

pub(super) fn check_compositor_ipc(ctx: &DoctorContext) -> (Vec<DoctorCheck>, bool) {
    let response = match send_request(&ctx.socket_path, &ControlRequest::Status) {
        Ok(resp) => resp,
        Err(err) => {
            let check = DoctorCheck {
                id: "compositor_ipc.status",
                category: "compositor_ipc",
                status: CheckStatus::Warn,
                summary: format!(
                    "Compositor IPC offline at {} (no running session)",
                    ctx.socket_path.display()
                ),
                detail: Some(err.to_string()),
                remediation: Some(
                    "Start a Kylver session (`kylver --session` or `systemctl --user start kylver-session.target`) or pass `--socket <PATH>`"
                        .to_owned(),
                ),
            };
            return (vec![check], false);
        }
    };

    // Any response means the session is live, even if the status query failed.
    let checks = match response {
        ControlResponse::Ok { data, .. } => check_snapshot(&ctx.socket_path, data),
        ControlResponse::Err { message } => vec![DoctorCheck {
            id: "compositor_ipc.status",
            category: "compositor_ipc",
            status: CheckStatus::Fail,
            summary: "Compositor IPC returned an error for status query".to_owned(),
            detail: Some(message),
            remediation: Some(
                "Inspect compositor logs (`journalctl --user -u kylver.service`)".to_owned(),
            ),
        }],
    };
    (checks, true)
}

fn check_snapshot(socket: &Path, data: Option<serde_json::Value>) -> Vec<DoctorCheck> {
    let Some(snapshot) =
        data.and_then(|val| serde_json::from_value::<CompositorSnapshot>(val).ok())
    else {
        return vec![DoctorCheck {
            id: "compositor_ipc.status",
            category: "compositor_ipc",
            status: CheckStatus::Warn,
            summary: format!(
                "Compositor reachable at {}, but status snapshot payload could not be decoded",
                socket.display()
            ),
            detail: None,
            remediation: Some(
                "Verify `kylver` and `kylverctl` are built from matching versions".to_owned(),
            ),
        }];
    };

    vec![
        compositor_status(socket, &snapshot),
        check_live_shell_health(&snapshot),
    ]
}

fn compositor_status(socket: &Path, snapshot: &CompositorSnapshot) -> DoctorCheck {
    let focused_output = snapshot
        .outputs
        .iter()
        .find(|o| o.focused)
        .or_else(|| snapshot.outputs.first());
    let active_ws = focused_output.map_or(0, |o| o.active_workspace);
    let active_layout = focused_output
        .map(|o| o.active_layout.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("unknown");

    let mut status_details = vec![
        format!(
            "wayland_display={}",
            if snapshot.wayland_display.is_empty() {
                "none"
            } else {
                snapshot.wayland_display.as_str()
            }
        ),
        format!("active_workspace={active_ws}"),
        format!("active_layout={active_layout}"),
        format!("outputs={}", snapshot.outputs.len()),
        format!("windows={}", snapshot.windows.len()),
    ];
    if let Some(ref xdisp) = snapshot.xwayland_display {
        status_details.push(format!("xwayland_display={xdisp}"));
    }
    if let Some(ref mode) = snapshot.shell_ownership_mode {
        status_details.push(format!("shell_ownership_mode={mode}"));
    }
    if let Some(ref reason) = snapshot.shell_disable_reason {
        status_details.push(format!("shell_disable_reason={reason}"));
    }
    if let Some(ref sup) = snapshot.shell_supervisor_state {
        status_details.push(format!("shell_supervisor_state={sup}"));
    }
    if let Some(restarts) = snapshot.shell_restart_count {
        status_details.push(format!("shell_restart_count={restarts}"));
    }
    if !snapshot.layer_surfaces.is_empty() {
        status_details.push(format!("layer_surfaces={}", snapshot.layer_surfaces.len()));
    }

    DoctorCheck {
        id: "compositor_ipc.status",
        category: "compositor_ipc",
        status: CheckStatus::Pass,
        summary: format!(
            "Compositor reachable at {} (layout: {active_layout}, {} output(s), {} workspace(s))",
            socket.display(),
            snapshot.outputs.len(),
            focused_output.map_or(0, |o| o.workspaces.len())
        ),
        detail: Some(status_details.join(", ")),
        remediation: None,
    }
}

fn check_live_shell_health(snapshot: &CompositorSnapshot) -> DoctorCheck {
    let ownership = snapshot
        .shell_ownership_mode
        .as_deref()
        .unwrap_or("unknown");
    let supervisor = snapshot
        .shell_supervisor_state
        .as_deref()
        .unwrap_or("unknown");
    let restarts = snapshot.shell_restart_count.unwrap_or(0);
    let detail = format!(
        "shell_connected={}, ownership={ownership}, supervisor_state={supervisor}, restarts={restarts}, panels={}",
        snapshot.shell_connected,
        snapshot.panels.len()
    );

    if supervisor == "circuit-open" {
        return DoctorCheck {
            id: "compositor_ipc.shell",
            category: "compositor_ipc",
            status: CheckStatus::Fail,
            summary: "kylver-shell supervisor circuit breaker is open".to_owned(),
            detail: Some(detail),
            remediation: Some(
                "Inspect kylver-shell crash logs and run `kylverctl shell restart` to reset the circuit breaker"
                    .to_owned(),
            ),
        };
    }

    if ownership == "disabled" || supervisor == "disabled" {
        let reason = snapshot
            .shell_disable_reason
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("unspecified");
        let active_layers = snapshot
            .layer_surfaces
            .iter()
            .filter(|layer| layer.mapped)
            .count();
        let layer_noun = if active_layers == 1 {
            "surface"
        } else {
            "surfaces"
        };
        let detail = format!(
            "{detail}, reason={reason}, active_layer_surfaces={active_layers}, window stash cgroup freezing is withheld while kylver-shell is disabled"
        );
        return DoctorCheck {
            id: "compositor_ipc.shell",
            category: "compositor_ipc",
            status: CheckStatus::Pass,
            summary: format!(
                "kylver-shell is disabled ({reason}); {active_layers} wlr-layer-shell {layer_noun} active"
            ),
            detail: Some(detail),
            remediation: None,
        };
    }

    if !snapshot.shell_connected {
        let remediation = if ownership == "external-systemd" {
            "Run `systemctl --user restart kylver-shell.service` and check `journalctl --user -u kylver-shell.service`"
        } else {
            "Run `kylverctl shell restart` and inspect kylver-shell logs"
        };
        return DoctorCheck {
            id: "compositor_ipc.shell",
            category: "compositor_ipc",
            status: CheckStatus::Fail,
            summary: "kylver-shell is disconnected from the compositor".to_owned(),
            detail: Some(detail),
            remediation: Some(remediation.to_owned()),
        };
    }

    DoctorCheck {
        id: "compositor_ipc.shell",
        category: "compositor_ipc",
        status: CheckStatus::Pass,
        summary: format!(
            "kylver-shell connected ({} panel(s), supervisor: {supervisor})",
            snapshot.panels.len()
        ),
        detail: Some(detail),
        remediation: None,
    }
}
