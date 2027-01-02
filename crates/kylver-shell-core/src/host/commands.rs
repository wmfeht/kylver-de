// SPDX-License-Identifier: MIT

use std::panic::{AssertUnwindSafe, catch_unwind};

use kylver_protocol::ipc::SyncCommand;
use kylver_services::ServiceHub;

use crate::surface::{OSD_HUD_SURFACE_ID, ShellAction, ShellDispatcher};

use super::panels::{guard_panel_call, panic_payload_message};
use super::transport::HostTransport;
use super::{
    CommandResult, CommandRoute, DIAGNOSTICS_SHELL_COMMAND_ACTION,
    DIAGNOSTICS_SHELL_COMMAND_TARGET, DeferredShellReply, HostRuntime, POLKIT_MODAL_EXTENSION_ID,
    PORTAL_PICKER_MODAL_EXTENSION_ID, SYNC_SHELL_COMMAND_ACTION, SYNC_SHELL_COMMAND_TARGET,
};

fn is_desktop_widget_target(target: &str) -> bool {
    target == "desktop-widgets"
        || target.starts_with(crate::desktop_widgets::DESKTOP_INBOUND_TARGET_PREFIX)
}

pub(super) fn parse_command_args(args_json: &str) -> Vec<String> {
    let trimmed = args_json.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Array(items)) => items
            .into_iter()
            .map(|v| match v {
                serde_json::Value::String(s) => s,
                other => other.to_string(),
            })
            .collect(),
        Ok(serde_json::Value::String(s)) => vec![s],
        Ok(serde_json::Value::Null) => Vec::new(),
        Ok(other) => vec![other.to_string()],
        Err(_) => vec![trimmed.to_owned()],
    }
}

fn parse_sync_shell_command(
    route: CommandRoute<'_>,
    args_json: &str,
) -> Result<SyncCommand, String> {
    let action = route.action;
    if action != SYNC_SHELL_COMMAND_ACTION {
        return Err(format!("unknown sync command action `{action}`"));
    }
    let cmd: SyncCommand = serde_json::from_str(args_json.trim())
        .map_err(|err| format!("invalid sync command payload: {err}"))?;
    cmd.validate().map_err(str::to_owned)?;
    Ok(cmd)
}

pub(super) fn encode_shell_command_reply(
    result: Result<serde_json::Value, String>,
) -> (bool, String) {
    match result {
        Ok(val) => {
            let payload = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned());
            (true, payload)
        }
        Err(err_msg) => {
            let payload = serde_json::json!({ "error": err_msg }).to_string();
            (false, payload)
        }
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_shell_command(&mut self, route: CommandRoute<'_>, args_json: &str) {
        if self.try_dispatch_prelude_command(route, args_json) {
            return;
        }
        let CommandRoute { target, action, .. } = route;
        let args = parse_command_args(args_json);
        let result: Result<serde_json::Value, String> = match target {
            "shell" => self.handle_builtin_shell_command(action, &args),
            "settings" => self.handle_settings_command(action, &args),
            "idle" => self.idle_command(action, args),
            "bar" => {
                self.handle_bar_command(action);
                Ok(serde_json::json!({ "bar_hidden": self.bar_hidden }))
            }
            "osd" => self.panel_command_for(OSD_HUD_SURFACE_ID, action, &args),
            "polkit" | POLKIT_MODAL_EXTENSION_ID => self.handle_polkit_command(action, &args),
            "portal-picker" | PORTAL_PICKER_MODAL_EXTENSION_ID => {
                self.handle_portal_picker_command(action, &args)
            }
            t if crate::hardware_dispatch::is_hardware_command_target(t) => {
                self.hardware_command(route, &args)
            }
            t if t == self.launcher_panel_id => self.dispatch_launcher_command(action, &args),

            _ => self.panel_command(route, &args),
        };
        self.finish_shell_command_reply(route, result);
    }

    fn try_dispatch_prelude_command(&mut self, route: CommandRoute<'_>, args_json: &str) -> bool {
        if route.target == SYNC_SHELL_COMMAND_TARGET {
            self.dispatch_sync_shell_command(route, args_json);
            return true;
        }
        if route.target == DIAGNOSTICS_SHELL_COMMAND_TARGET {
            self.dispatch_diagnostics_shell_command(route);
            return true;
        }
        let args = parse_command_args(args_json);
        if route.target == "settings" && self.try_dispatch_deferred_settings(route, &args) {
            return true;
        }
        if is_desktop_widget_target(route.target) {
            let result = self.handle_desktop_widget_command(route, &args);
            self.finish_shell_command_reply(route, result);
            return true;
        }
        false
    }

    fn handle_desktop_widget_command(
        &mut self,
        route: CommandRoute<'_>,
        args: &[String],
    ) -> CommandResult {
        let Some(coord_arc) = &self.desktop_widgets else {
            return Err("desktop widgets disabled".to_owned());
        };
        let mut coord = coord_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        coord.handle_control_command(crate::desktop_widgets::ControlCommand {
            target: route.target,
            action: route.action,
            args,
            now_ms,
            peer_authenticated: true,
        })
    }

    fn dispatch_launcher_command(&mut self, action: &str, args: &[String]) -> CommandResult {
        match action {
            "refresh" => self.handle_launcher_refresh(),
            "diagnostics" => serde_json::to_value(&self.launcher_provider_diagnostics)
                .map_err(|err| format!("failed to serialize launcher diagnostics: {err}")),
            _ => {
                self.handle_launcher_command(action, args.first().map(String::as_str));
                let visible = self
                    .panels
                    .get(&self.launcher_panel_id)
                    .is_some_and(|p| p.driver.is_visible());
                Ok(serde_json::json!({ "panel_id": self.launcher_panel_id, "visible": visible }))
            }
        }
    }

    fn try_dispatch_deferred_settings(&self, route: CommandRoute<'_>, args: &[String]) -> bool {
        if self.sync_reply_tx.is_none() {
            return false;
        }
        if route.action.starts_with("bluetooth-") && route.action != "bluetooth-status" {
            self.dispatch_deferred_bluetooth_settings_command(route, args);
            return true;
        }
        if route.action == "audio-test-sound" {
            self.dispatch_deferred_audio_test_sound(route, args);
            return true;
        }
        if route.action == "audio-move-stream" {
            self.dispatch_deferred_audio_move(route, args);
            return true;
        }
        false
    }

    // The idle IPC target belongs to an extension even when its bar button isn't placed.
    fn idle_command(&self, action: &str, args: Vec<String>) -> CommandResult {
        let extensions = self
            .extensions
            .as_ref()
            .ok_or("idle extension unavailable")?;
        let handle = {
            let mgr = extensions
                .try_lock()
                .map_err(|_| "extension manager busy".to_owned())?;
            mgr.extension_handles()
                .into_iter()
                .find(|h| h.owns_ipc_target("idle"))
                .ok_or_else(|| "idle extension unavailable".to_owned())?
        };
        let args = args.into_iter().map(serde_json::Value::String).collect();
        let reply = handle
            .try_on_ipc("idle", action, args)
            .map_err(|err| err.to_string())?;
        if reply["ok"] == false {
            return Err(reply["error"]
                .as_str()
                .unwrap_or("idle command failed")
                .to_owned());
        }
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(reply)
    }

    fn hardware_command(&mut self, route: CommandRoute<'_>, args: &[String]) -> CommandResult {
        let CommandRoute {
            target: t, action, ..
        } = route;
        let (queued_tx, queued_rx) = std::sync::mpsc::channel();
        let local_dispatcher = ShellDispatcher::from_mpsc(queued_tx);
        let res = crate::hardware_dispatch::dispatch_hardware_command(
            &self.hub,
            &local_dispatcher,
            t,
            action,
            args,
        );
        drop(local_dispatcher);
        while let Ok(queued_action) = queued_rx.try_recv() {
            self.handle_action(queued_action);
        }
        res
    }

    fn panel_command(&mut self, route: CommandRoute<'_>, args: &[String]) -> CommandResult {
        self.panel_command_for(route.target, route.action, args)
    }

    fn panel_command_for(
        &mut self,
        panel_id: &str,
        action: &str,
        args: &[String],
    ) -> CommandResult {
        let Some(panel) = self.panels.get_mut(panel_id) else {
            return Err(format!("unknown shell panel `{panel_id}`"));
        };
        let mut desired_visible = None;
        let mut desired_output = None;
        let called = guard_panel_call(panel_id, "on_command", || {
            let res = panel.driver.on_command(action, args, &self.dispatcher);
            desired_visible = panel.driver.preferred_visibility();
            desired_output = panel.driver.preferred_output_name();
            res
        });
        let Some(res) = called else {
            self.recover_from_panel_panic(panel_id);
            return Err(format!(
                "panel `{panel_id}` panicked while handling command `{action}`"
            ));
        };
        if res.is_ok()
            && let Err(err) =
                self.apply_panel_output_and_visibility(panel_id, desired_visible, desired_output)
        {
            return Err(err);
        }
        res
    }

    pub(super) fn finish_shell_command_reply(
        &self,
        route: CommandRoute<'_>,
        result: CommandResult,
    ) {
        let CommandRoute {
            seq,
            target,
            action,
        } = route;
        if seq == 0 {
            if let Err(err_msg) = result {
                tracing::debug!(
                    target: super::LOG_TARGET,
                    target,
                    action,
                    error = %err_msg,
                    "fire-and-forget shell_command failed"
                );
            }
            return;
        }

        let (ok, payload) = encode_shell_command_reply(result);
        self.wayland.shell_reply(seq, ok, &payload);
    }

    fn dispatch_sync_shell_command(&self, route: CommandRoute<'_>, args_json: &str) {
        let CommandRoute { seq, action, .. } = route;
        let cmd = match parse_sync_shell_command(route, args_json) {
            Ok(cmd) => cmd,
            Err(err) => {
                self.finish_shell_command_reply(route, Err(err));
                return;
            }
        };

        // Live `calloop` hosts offload disk I/O, Luau reducer evaluation, and `gsettings`/reload
        // hooks onto `ServiceHub`'s blocking worker pool so UI frames never stall, delivering the
        // completed reply back onto the `calloop` thread via `sync_reply_tx`.
        if let Some(reply_tx) = self.sync_reply_tx.clone() {
            let hub = self.hub.clone();
            let action_owned = action.to_owned();
            drop(self.hub.spawn_blocking(move || {
                let result = run_sync(&hub, &cmd);
                if seq == 0 {
                    if let Err(err_msg) = result {
                        tracing::debug!(
                            target: super::LOG_TARGET,
                            target = SYNC_SHELL_COMMAND_TARGET,
                            action = %action_owned,
                            error = %err_msg,
                            "fire-and-forget sync shell_command failed"
                        );
                    }
                    return;
                }

                let (ok, payload) = encode_shell_command_reply(result);
                if reply_tx
                    .send(DeferredShellReply { seq, ok, payload })
                    .is_err()
                {
                    tracing::debug!(
                        target: super::LOG_TARGET,
                        seq,
                        "dropping deferred sync shell_reply because shell event loop shut down"
                    );
                }
            }));
            return;
        }

        // Offline/headless unit tests without a `calloop` reply channel execute synchronously for
        // deterministic, zero-flake assertions.
        let inputs = self.hub.sync_runtime_inputs();
        let result = self
            .hub
            .sync()
            .handle_ipc_command(&cmd, &inputs)
            .map_err(|err| err.to_string());
        self.finish_shell_command_reply(route, result);
    }

    fn dispatch_diagnostics_shell_command(&self, route: CommandRoute<'_>) {
        let CommandRoute { seq, action, .. } = route;
        if action != DIAGNOSTICS_SHELL_COMMAND_ACTION {
            self.finish_shell_command_reply(
                route,
                Err(format!("unknown diagnostics command action `{action}`")),
            );
            return;
        }
        let mut opts = kylver_services::diagnostics::DiagnosticsOptions::from_env()
            .with_polkit_registered(self.hub.polkit().snapshot().registered)
            .with_shell_state(true, Some("connected".to_owned()));
        opts.xwayland_display = self.displays().xwayland_display;

        if let Some(reply_tx) = self.sync_reply_tx.clone() {
            let handle = self.hub.runtime_handle();
            drop(handle.spawn(async move {
                let report = kylver_services::diagnostics::run_diagnostics_async(opts).await;
                if seq == 0 {
                    return;
                }
                let result = serde_json::to_value(&report)
                    .map_err(|err| format!("failed to serialize diagnostics report: {err}"));
                let (ok, payload) = encode_shell_command_reply(result);
                if reply_tx
                    .send(DeferredShellReply { seq, ok, payload })
                    .is_err()
                {
                    tracing::debug!(
                        target: super::LOG_TARGET,
                        seq,
                        "dropping deferred diagnostics shell_reply because shell event loop shut down"
                    );
                }
            }));
            return;
        }

        let report = kylver_services::diagnostics::run_diagnostics(opts);
        let result = serde_json::to_value(&report)
            .map_err(|err| format!("failed to serialize diagnostics report: {err}"));
        self.finish_shell_command_reply(route, result);
    }
}

fn run_sync(hub: &ServiceHub, cmd: &SyncCommand) -> CommandResult {
    match catch_unwind(AssertUnwindSafe(|| {
        let inputs = hub.sync_runtime_inputs();
        hub.sync()
            .handle_ipc_command(cmd, &inputs)
            .map_err(|err| err.to_string())
    })) {
        Ok(res) => res,
        Err(payload) => {
            let msg = panic_payload_message(payload.as_ref());
            tracing::error!(
                target: super::LOG_TARGET,
                panic = %msg,
                "isolated panic while executing background sync IPC command"
            );
            Err(format!("sync command panicked: {msg}"))
        }
    }
}
