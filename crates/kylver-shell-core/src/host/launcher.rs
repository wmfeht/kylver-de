// SPDX-License-Identifier: MIT

//! Launcher commands, app and file actions, clipboard and command history.

use std::path::{Path, PathBuf};

use kylver_protocol::ipc::CaptureEventPayload;
use kylver_services::launcher::actions::{open_recent_file_with_env, spawn_command_line_with_env};
use kylver_services::{annotated_output_path, build_annotate_command};

use crate::surface::PanelRole;

use super::launch::{spawn_annotator, spawn_detached_app};
use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{ClipboardCopyResult, HostRuntime};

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
                self.hub.refresh_launcher();

                self.send_launcher_command(LauncherCommand::Refresh, &[]);
            }
            "pin" => {
                if let Some(item_id) = route
                    && let Err(err) = self.hub.pin_item(item_id)
                {
                    tracing::warn!(target: super::LOG_TARGET, item_id, error = %err, "failed to pin item from launcher_command");
                }
            }
            "unpin" => {
                if let Some(item_id) = route
                    && let Err(err) = self.hub.unpin_item(item_id)
                {
                    tracing::warn!(target: super::LOG_TARGET, item_id, error = %err, "failed to unpin item from launcher_command");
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

    pub(super) fn launch_app(&self, program: String, args: Vec<String>, terminal: bool) {
        let displays = self.displays();
        self.hub.spawn_blocking(move || {
            if let Err(err) = spawn_detached_app(&program, &args, terminal, &displays) {
                tracing::warn!(target: super::LOG_TARGET, program = %program, error = %err, "failed to launch app");
            }
        });
    }

    pub(super) fn open_file(&self, path: String) {
        let displays = self.displays();
        self.hub.spawn_blocking(move || {
            let path_buf = PathBuf::from(&path);
            if let Err(err) = open_recent_file_with_env(
                &path_buf,
                None,
                displays.wayland_display.as_deref(),
                displays.xwayland_display.as_deref(),
            ) {
                tracing::warn!(target: super::LOG_TARGET, path = %path, error = %err, "failed to open file");
            }
        });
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

    pub(super) fn run_command(&self, command: &str, terminal: bool) {
        let trimmed = command.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let hub = self.hub.clone();
        let displays = self.displays();
        drop(self.hub.spawn_blocking(move || {
            match spawn_command_line_with_env(
                &trimmed,
                terminal,
                None,
                displays.wayland_display.as_deref(),
                displays.xwayland_display.as_deref(),
            ) {
                Ok(()) => {
                    if let Err(err) = hub.record_command_history(&trimmed, terminal) {
                        tracing::warn!(
                            target: super::LOG_TARGET,
                            command = %trimmed,
                            error = %err,
                            "failed to persist command runner history"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        command = %trimmed,
                        error = %err,
                        "failed to run launcher command"
                    );
                }
            }
        }));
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
