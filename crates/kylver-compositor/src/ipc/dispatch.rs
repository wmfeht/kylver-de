// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_core::Action;
use kylver_protocol::ipc::{ControlRequest, ControlResponse, InputCommand};

use super::{
    appearance, input_commands, layout, monitors, overview, query_commands as query, rules,
    session, shell, window_commands as window,
};
use crate::state::KylverState;

pub(crate) enum DispatchOutcome {
    Immediate(ControlResponse),
    Relayed { seq: u32, timeout: Duration },
    ShellRestart { timeout: Duration },
}

fn allowed_while_locked(request: &ControlRequest) -> bool {
    matches!(
        request,
        ControlRequest::Ping
            | ControlRequest::Status
            | ControlRequest::Lock { .. }
            | ControlRequest::Dpms { .. }
            | ControlRequest::Input {
                command: InputCommand::LayoutGet
                    | InputCommand::LayoutNext
                    | InputCommand::LayoutPrev
                    | InputCommand::LayoutSet { .. }
            }
    )
}

pub(crate) fn handle_request(state: &mut KylverState, request: ControlRequest) -> DispatchOutcome {
    if state.core.is_locked() && !allowed_while_locked(&request) {
        return DispatchOutcome::Immediate(ControlResponse::err("session is locked"));
    }
    dispatch_unlocked(state, request)
}

fn dispatch_unlocked(state: &mut KylverState, request: ControlRequest) -> DispatchOutcome {
    use ControlRequest::*;
    let response = match request {
        Ping => ControlResponse::ok("pong"),
        Status => {
            let _ = state.perf.poll();
            query::status(state)
        }
        SwitchWorkspace { id, output } => layout::switch_workspace(state, id, output.as_deref()),
        LayoutList => layout::list(state),
        LayoutReload => layout::reload(state),
        LayoutGet { output } => layout::active(state, output.as_deref()),
        LayoutSet { id, output } => layout::set(state, &id, output.as_deref()),
        LayoutCycle { output } => layout::cycle(state, output.as_deref()),
        LayoutCommand {
            command,
            args,
            output,
        } => layout::command(state, &command, args, output.as_deref()),
        Overview { action } => overview::handle(state, action),
        WindowList => query::windows(state),
        WindowFocus { id } => window::focus(state, id),
        WindowClose { id } => window::close(state, id),
        WindowToggleFloat { id } => window::toggle_float(state, id),
        StashWindow { id } => window::stash(state, id),
        UnstashWindow { id } => window::unstash(state, id),
        Theme { command } => appearance::theme(state, command),
        Decoration { command } => appearance::decoration(state, command),
        Wallpaper { command } => return appearance::wallpaper(state, command),
        Monitor { command } => monitors::handle(state, command),
        Launcher {
            action,
            route,
            item_id,
        } => dispatch_launcher(state, action.as_str(), route.as_deref(), item_id.as_deref()),
        Bar { action } => dispatch_bar(state, action.as_str()),
        ShellList => query::panels(state),
        ShellStatus => shell::status(state),
        Layers => query::snapshot(
            "layers",
            "layer surfaces",
            &state.layer_shell.summaries(|oid| {
                state
                    .outputs
                    .get(oid)
                    .map(|out| out.info.name.clone())
                    .unwrap_or_default()
            }),
        ),
        ShellShow { id } => return shell::relay(state, &id, "show", &[]),
        ShellHide { id } => return shell::relay(state, &id, "hide", &[]),
        ShellToggle { id } => return shell::relay(state, &id, "toggle", &[]),
        ShellDispatch {
            target,
            action,
            args,
        } => return shell::relay(state, &target, &action, &args),
        ShellReload => return shell::reload(state),
        ShellRestart { wait } => return shell::restart(state, wait),
        Settings { page } => session::settings(state, page),
        WorkflowReload => session::reload_workflows(state),
        Capture { action } => session::capture(state, action),
        NightLight { command } => monitors::night_light(state, command),
        Lock { action } => session::lock(state, action),
        Dpms { action, output } => session::dpms(state, action, output),
        Input { command } => input_commands::handle(state, command),
        Sync { command } => return shell::sync(state, command),
        Diagnostics => return shell::diagnostics(state),
        Hdr { command } => monitors::hdr(state, command),
        Rules { command } => rules::handle(state, command),
        SetGpuConfig(config) => monitors::set_gpu_config(state, config),
        Quit => {
            state.dispatch(Action::Quit);
            ControlResponse::ok("Compositor shutdown requested")
        }
    };
    DispatchOutcome::Immediate(response)
}

fn dispatch_launcher(
    state: &mut KylverState,
    action: &str,
    route: Option<&str>,
    item_id: Option<&str>,
) -> ControlResponse {
    let msg = if action == "refresh" {
        "Reload requested".to_owned()
    } else {
        format!("Dispatched launcher {action}")
    };
    shell::dispatch_panel(state, msg, |s| {
        s.send_launcher_command(action, route.or(item_id).unwrap_or(""));
    })
}

fn dispatch_bar(state: &mut KylverState, action: &str) -> ControlResponse {
    let msg = format!("Dispatched bar {action}");
    shell::dispatch_panel(state, msg, |s| s.send_bar_command(action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_core::Size;
    use kylver_protocol::ipc::{ControlResponse, LayerSurfaceSummary};
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn layers_control_request_returns_empty_summary_list() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-layers-ipc-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        match handle_request(&mut state, ControlRequest::Layers) {
            DispatchOutcome::Immediate(ControlResponse::Ok {
                data: Some(val), ..
            }) => {
                let summaries: Vec<LayerSurfaceSummary> =
                    serde_json::from_value(val).expect("deserialize layers");
                assert!(summaries.is_empty());
            }
            _ => panic!("expected Ok with JSON array for ControlRequest::Layers"),
        }
    }

    #[test]
    fn shell_status_reload_restart_and_snapshot_report_disable_reason() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shell-ipc-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.shell_ownership_mode = crate::ShellOwnershipMode::Disabled;
        state.shell_disable_reason = Some(kylver_tokens::ShellDisableReason::Config);

        match handle_request(&mut state, ControlRequest::ShellStatus) {
            DispatchOutcome::Immediate(ControlResponse::Ok {
                data: Some(val), ..
            }) => {
                assert_eq!(val["ownership_mode"], "disabled");
                assert_eq!(val["disable_reason"], "config");
                assert_eq!(val["connected"], false);
                assert_eq!(val["supervisor_state"], "disabled");
                assert_eq!(val["panel_count"], 0);
                assert_eq!(val["layer_surface_count"], 0);
            }
            _ => panic!("expected Ok JSON payload for ControlRequest::ShellStatus"),
        }

        match handle_request(&mut state, ControlRequest::ShellReload) {
            DispatchOutcome::Immediate(ControlResponse::Ok { message, .. }) => {
                assert_eq!(
                    message.as_deref(),
                    Some("reloaded compositor config; kylver-shell is disabled")
                );
            }
            _ => panic!("expected Ok for ShellReload when disabled"),
        }

        match handle_request(&mut state, ControlRequest::ShellRestart { wait: false }) {
            DispatchOutcome::Immediate(ControlResponse::Err { message }) => {
                assert_eq!(message, "kylver-shell is disabled (config)");
            }
            _ => panic!("expected Err with config reason for ShellRestart when disabled"),
        }

        assert_eq!(
            state.compositor_snapshot().shell_disable_reason.as_deref(),
            Some("config")
        );
    }
}
