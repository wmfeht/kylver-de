// SPDX-License-Identifier: MIT

//! Launcher commands, app and file actions, clipboard and command history.

use std::path::Path;

use kylver_protocol::ipc::CaptureEventPayload;
use kylver_services::launcher::actions::{open_recent_file_with_env, spawn_command_line_with_env};
use kylver_services::{annotated_output_path, build_annotate_command};

use crate::surface::PanelRole;

use super::launch::{spawn_annotator, spawn_detached_app};
use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{
    ClipboardCopyResult, CommandResult, HostRuntime, LaunchOutcome, LaunchResult,
    RemoveRecentResult,
};

pub(super) struct LaunchAppRequest {
    pub(super) program: String,
    pub(super) args: Vec<String>,
    pub(super) terminal: bool,
    pub(super) desktop_id: Option<String>,
}

pub(super) struct AppOverrideOutcome {
    pub(super) op: &'static str,
    pub(super) desktop_id: String,
    pub(super) generation: u64,
    pub(super) result: Result<bool, kylver_services::ServiceError>,
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_launcher_command(&mut self, action: &str, route: Option<&str>) {
        let id = self.launcher_panel_id.clone();

        let action = match action {
            "toggle" if self.panels.get(&id).is_some_and(|p| p.driver.is_visible()) => "close",
            "toggle" => "show",
            other => other,
        };
        match action {
            "show" => {
                self.dismiss_hdr_popover();
                let args: Vec<String> = route.into_iter().map(str::to_owned).collect();

                self.send_launcher_command(LauncherCommand::Show, &args);
                self.set_panel_visibility(&id, true);
            }
            "close" | "hide" => {
                self.set_panel_visibility(&id, false);

                self.send_launcher_command(LauncherCommand::Close, &[]);
            }
            "refresh" => {
                let _ = self.hub.refresh_launcher_with_report();

                self.send_launcher_command(LauncherCommand::Refresh, &[]);
            }
            "pin" => {
                if let Some(item_id) = route {
                    let result = self.hub.pin_item(item_id);
                    self.report_pin_result("pin", result);
                }
            }
            "unpin" => {
                if let Some(item_id) = route {
                    let result = self.hub.unpin_item(item_id);
                    self.report_pin_result("unpin", result);
                }
            }
            other => {
                let args: Vec<String> = route.into_iter().map(str::to_owned).collect();

                self.send_launcher_command(LauncherCommand::Other(other), &args);
            }
        }
    }

    fn send_launcher_command(&mut self, command: LauncherCommand<'_>, args: &[String]) {
        let (action, op) = command.labels();
        let id = &self.launcher_panel_id;
        if let Some(panel) = self.panels.get_mut(id) {
            let _ = guard_panel_call(id, op, || {
                let _ = panel.driver.on_command(action, args, &self.dispatcher);
            });
        }
    }

    pub(super) fn handle_bar_command(&mut self, action: &str) {
        let next_hidden = match action {
            "show" => false,
            "hide" => true,
            "toggle" => !self.bar_hidden,
            other => {
                tracing::warn!(target: super::LOG_TARGET, action = other, "ignoring unknown bar_command action");
                return;
            }
        };
        self.bar_hidden = next_hidden;
        let bar_ids: Vec<String> = self
            .panels
            .iter()
            .filter(|(_, p)| p.driver.spec().role == PanelRole::Bar)
            .map(|(id, _)| id.clone())
            .collect();
        for id in bar_ids {
            self.set_panel_visibility(&id, !next_hidden);
        }
    }

    pub(super) fn handle_launcher_refresh(&mut self) -> CommandResult {
        let report = self.hub.refresh_launcher_with_report();
        if !report.errors.is_empty() {
            return Err(format!(
                "Launcher rescan failed: {}",
                report.errors.join("; ")
            ));
        }
        self.send_launcher_command(LauncherCommand::Refresh, &[]);
        let visible = self
            .panels
            .get(&self.launcher_panel_id)
            .is_some_and(|p| p.driver.is_visible());
        Ok(serde_json::json!({
            "panel_id": self.launcher_panel_id,
            "visible": visible,
            "completed": report.completed,
            "apps": report.apps,
            "windows": report.windows,
            "recent": report.recent,
            "recent_status": report.recent_status.as_str(),
        }))
    }

    pub(super) fn report_pin_result(
        &mut self,
        op: &str,
        result: Result<bool, kylver_services::ServiceError>,
    ) {
        self.pin_result_seq = self.pin_result_seq.wrapping_add(1);
        let host_seq = self.pin_result_seq;
        let pins = self.hub.snapshot().launcher.pins.entries().to_vec();
        let payload = match result {
            Ok(changed) => serde_json::json!({
                "ok": true,
                "op": op,
                "changed": changed,
                "host_seq": host_seq,
                "pins": pins,
            }),
            Err(err) => {
                tracing::warn!(target: super::LOG_TARGET, op, error = %err, "failed to update launcher pins");
                serde_json::json!({
                    "ok": false,
                    "op": op,
                    "error": err.to_string(),
                    "shelf_full": matches!(err, kylver_services::ServiceError::Config(_)),
                    "host_seq": host_seq,
                    "pins": pins,
                })
            }
        }
        .to_string();
        self.send_launcher_command(LauncherCommand::Other("pin-result"), &[payload]);
    }

    pub(super) fn report_app_override_result(&mut self, outcome: AppOverrideOutcome) {
        let AppOverrideOutcome {
            op,
            desktop_id,
            generation,
            result,
        } = outcome;
        let overrides = self.hub.snapshot().launcher.app_overrides.entries().clone();
        let payload = match result {
            Ok(changed) => serde_json::json!({
                "ok": true,
                "op": op,
                "desktop_id": desktop_id,
                "generation": generation,
                "changed": changed,
                "overrides": overrides,
            }),
            Err(err) => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    op,
                    desktop_id = %desktop_id,
                    error = %err,
                    "failed to save app override"
                );
                serde_json::json!({
                    "ok": false,
                    "op": op,
                    "desktop_id": desktop_id,
                    "generation": generation,
                    "error": err.to_string(),
                    "overrides": overrides,
                })
            }
        }
        .to_string();
        self.send_launcher_command(LauncherCommand::Other("app-override-result"), &[payload]);
    }

    pub(super) fn launch_app(&mut self, req: LaunchAppRequest) {
        let LaunchAppRequest {
            program,
            args,
            terminal,
            desktop_id,
        } = req;
        self.launch_seq = self.launch_seq.wrapping_add(1);
        let seq = self.launch_seq;
        let reply_tx = self.launch_reply_tx.clone();
        let hub = self.hub.clone();
        #[cfg(test)]
        let launch_override = self.launch_override.clone();
        let displays = self.displays();
        drop(self.hub.spawn_blocking(move || {
            #[cfg(test)]
            let result = match launch_override {
                Some(ref f) => f("app", &program, terminal),
                None => spawn_detached_app(&program, &args, terminal, &displays),
            };
            #[cfg(not(test))]
            let result = spawn_detached_app(&program, &args, terminal, &displays);
            let error = match result {
                Ok(()) => {
                    if let Some(id) = desktop_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        let _ = hub.record_launcher_activation(id);
                    }
                    None
                }
                Err(err) => {
                    tracing::warn!(target: super::LOG_TARGET, program = %program, error = %err, "failed to launch app");
                    Some(err)
                }
            };
            if let Some(tx) = reply_tx {
                let _ = tx.send(LaunchOutcome::Launch(LaunchResult {
                    seq,
                    kind: "app",
                    target: program,
                    terminal,
                    error,
                    missing_file: false,
                }));
            }
        }));
    }

    pub(super) fn open_file(&mut self, path: String) {
        self.launch_seq = self.launch_seq.wrapping_add(1);
        let seq = self.launch_seq;
        let reply_tx = self.launch_reply_tx.clone();
        #[cfg(test)]
        let launch_override = self.launch_override.clone();
        let displays = self.displays();
        drop(self.hub.spawn_blocking(move || {
            let (error, missing_file) = open_file_outcome(
                &path,
                &displays,
                #[cfg(test)]
                launch_override.as_ref(),
            );
            if let Some(ref msg) = error {
                tracing::warn!(target: super::LOG_TARGET, path = %path, error = %msg, "failed to open file");
            }
            if let Some(tx) = reply_tx {
                let _ = tx.send(LaunchOutcome::Launch(LaunchResult {
                    seq,
                    kind: "file",
                    target: path,
                    terminal: false,
                    error,
                    missing_file,
                }));
            }
        }));
    }

    pub(super) fn remove_recent_file(&self, path: String) {
        let hub = self.hub.clone();
        let reply_tx = self.launch_reply_tx.clone();
        drop(self.hub.spawn_blocking(move || {
            let (removed, error) = match hub.remove_recent_file(Path::new(&path)) {
                Ok(removed) => (removed, None),
                Err(err) => {
                    let msg = err.to_string();
                    tracing::warn!(target: super::LOG_TARGET, path = %path, error = %msg, "failed to remove recent file");
                    (false, Some(msg))
                }
            };
            if let Some(tx) = reply_tx {
                let _ = tx.send(LaunchOutcome::RemoveRecent(RemoveRecentResult {
                    path,
                    removed,
                    error,
                }));
            }
        }));
    }

    pub(super) fn annotate_screenshot(&self, path: String) {
        let template = self.latest_snapshot.config.capture.annotate_command.clone();
        let input = Path::new(&path);
        let output = annotated_output_path(input);
        let (program, args) = match build_annotate_command(&template, input, &output) {
            Ok(cmd) => cmd,
            Err(err) => {
                tracing::warn!(target: super::LOG_TARGET, path = %path, error = %err, "invalid screenshot annotator command");
                self.hub
                    .record_capture_event(CaptureEventPayload::Error { message: err });
                return;
            }
        };
        let hub = self.hub.clone();
        let displays = self.displays();
        drop(self.hub.spawn_blocking(move || {
            let input = Path::new(&path);
            let result = if std::fs::metadata(input).is_ok_and(|m| m.is_file()) {
                spawn_annotator(&program, &args, &displays)
            } else {
                Err(format!("Screenshot file no longer exists: {path}"))
            };
            if let Err(err) = result {
                tracing::warn!(target: super::LOG_TARGET, program = %program, path = %path, error = %err, "failed to launch screenshot annotator");
                hub.record_capture_event(CaptureEventPayload::Error { message: err });
            }
        }));
    }

    pub(super) fn copy_text(&mut self, text: String, feedback: String) {
        self.clipboard_copy_seq = self.clipboard_copy_seq.wrapping_add(1);
        let seq = self.clipboard_copy_seq;
        let hub = self.hub.clone();
        #[cfg(test)]
        let clipboard_override = self.clipboard_override.clone();
        let reply_tx = self.clipboard_reply_tx.clone();
        let comp = self.latest_snapshot.compositor.raw();
        let wayland_display =
            (!comp.wayland_display.is_empty()).then(|| comp.wayland_display.clone());
        drop(self.hub.spawn_blocking(move || {
            #[cfg(test)]
            let result = match clipboard_override {
                Some(ref svc) => svc.copy_text(&text, wayland_display.as_deref()),
                None => hub.clipboard().copy_text(&text, wayland_display.as_deref()),
            };
            #[cfg(not(test))]
            let result = hub.clipboard().copy_text(&text, wayland_display.as_deref());
            let error = match result {
                Ok(()) => {
                    tracing::debug!(target: super::LOG_TARGET, feedback = %feedback, "copied text to clipboard");
                    None
                }
                Err(err) => {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        feedback = %feedback,
                        error = %err,
                        "failed to copy text to clipboard"
                    );
                    Some(err.to_string())
                }
            };
            if let Some(tx) = reply_tx {
                let _ = tx.send(ClipboardCopyResult {
                    seq,
                    text,
                    feedback,
                    error,
                });
            }
        }));
    }

    pub(super) fn handle_clipboard_copy_result(&mut self, result: ClipboardCopyResult) {
        if result.seq != self.clipboard_copy_seq {
            return;
        }
        let payload = serde_json::json!({
            "text": result.text,
            "feedback": result.feedback,
            "ok": result.error.is_none(),
            "error": result.error,
        })
        .to_string();
        self.send_launcher_command(LauncherCommand::Other("clipboard-result"), &[payload]);
    }

    pub(super) fn run_command(&mut self, command: &str, terminal: bool) {
        let trimmed = command.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.launch_seq = self.launch_seq.wrapping_add(1);
        let seq = self.launch_seq;
        let reply_tx = self.launch_reply_tx.clone();
        #[cfg(test)]
        let launch_override = self.launch_override.clone();
        let hub = self.hub.clone();
        let displays = self.displays();
        drop(self.hub.spawn_blocking(move || {
            #[cfg(test)]
            let result = match launch_override {
                Some(ref f) => f("command", &trimmed, terminal),
                None => spawn_command_line_with_env(
                    &trimmed,
                    terminal,
                    None,
                    displays.wayland_display.as_deref(),
                    displays.xwayland_display.as_deref(),
                )
                .map_err(|err| err.to_string()),
            };
            #[cfg(not(test))]
            let result = spawn_command_line_with_env(
                &trimmed,
                terminal,
                None,
                displays.wayland_display.as_deref(),
                displays.xwayland_display.as_deref(),
            )
            .map_err(|err| err.to_string());
            let error = match result {
                Ok(()) => {
                    if let Err(err) = hub.record_command_history(&trimmed, terminal) {
                        tracing::warn!(
                            target: super::LOG_TARGET,
                            command = %trimmed,
                            error = %err,
                            "failed to persist command runner history"
                        );
                    }
                    None
                }
                Err(msg) => {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        command = %trimmed,
                        error = %msg,
                        "failed to run launcher command"
                    );
                    Some(msg)
                }
            };
            if let Some(tx) = reply_tx {
                let _ = tx.send(LaunchOutcome::Launch(LaunchResult {
                    seq,
                    kind: "command",
                    target: trimmed,
                    terminal,
                    error,
                    missing_file: false,
                }));
            }
        }));
    }

    pub(super) fn handle_launch_outcome(&mut self, outcome: LaunchOutcome) {
        match outcome {
            LaunchOutcome::Launch(result) => self.handle_launch_result(result),
            LaunchOutcome::RemoveRecent(result) => self.handle_remove_recent_result(result),
            LaunchOutcome::DesktopApp(result) => {
                let error = result.error.as_deref().unwrap_or("");
                let _ = self.wayland.launch_desktop_app_result(
                    result.request_id,
                    result.error.is_none(),
                    error,
                );
            }
        }
    }

    fn handle_launch_result(&mut self, result: LaunchResult) {
        if result.seq != self.launch_seq {
            return;
        }
        let payload = serde_json::json!({
            "kind": result.kind,
            "target": result.target,
            "terminal": result.terminal,
            "ok": result.error.is_none(),
            "error": result.error,
            "missing_file": result.missing_file,
        })
        .to_string();
        self.send_launcher_command(LauncherCommand::Other("launch-result"), &[payload]);
    }

    fn handle_remove_recent_result(&mut self, result: RemoveRecentResult) {
        let payload = serde_json::json!({
            "path": result.path,
            "removed": result.removed,
            "ok": result.error.is_none(),
            "error": result.error,
        })
        .to_string();
        self.send_launcher_command(LauncherCommand::Other("remove-recent-result"), &[payload]);
    }
}

pub(super) fn classify_file_metadata_error(path: &str, err: &std::io::Error) -> (String, bool) {
    if err.kind() == std::io::ErrorKind::NotFound {
        (format!("recent file does not exist: {path}"), true)
    } else {
        (format!("cannot access recent file: {path}: {err}"), false)
    }
}

fn classify_open_file_error(path: &str, err: &kylver_services::ServiceError) -> (String, bool) {
    match err {
        kylver_services::ServiceError::Io(io_err) => classify_file_metadata_error(path, io_err),
        other => (other.to_string(), false),
    }
}

fn open_file_outcome(
    path: &str,
    displays: &super::Displays,
    #[cfg(test)] launch_override: Option<&super::LaunchOverrideFn>,
) -> (Option<String>, bool) {
    let path_buf = Path::new(path);
    #[cfg(test)]
    if let Some(override_fn) = launch_override {
        if let Err(err) = std::fs::metadata(path_buf) {
            let (msg, missing) = classify_file_metadata_error(path, &err);
            return (Some(msg), missing);
        }
        return match override_fn("file", path, false) {
            Ok(()) => (None, false),
            Err(msg) => (Some(msg), false),
        };
    }
    match open_recent_file_with_env(
        path_buf,
        None,
        displays.wayland_display.as_deref(),
        displays.xwayland_display.as_deref(),
    ) {
        Ok(()) => (None, false),
        Err(err) => {
            let (msg, missing) = classify_open_file_error(path, &err);
            (Some(msg), missing)
        }
    }
}

enum LauncherCommand<'a> {
    Show,
    Close,
    Refresh,
    Other(&'a str),
}

impl<'a> LauncherCommand<'a> {
    fn labels(self) -> (&'a str, &'static str) {
        match self {
            Self::Show => ("show", "on_command(show)"),
            Self::Close => ("close", "on_command(close)"),
            Self::Refresh => ("refresh", "on_command(refresh)"),
            Self::Other(other) => (other, "on_command"),
        }
    }
}
