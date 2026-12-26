// SPDX-License-Identifier: MIT

//! Capture, restore, and recover failed program, terminal, and file launches.

use std::path::PathBuf;

use kylver_services::launcher::RecentFilesStatus;
use kylver_shell_core::ShellAction;
use rune::Tx;
use serde_json::Value;

use super::history::NavOrigin;
use super::{QUERY_FIELD_KEY, START_MENU_ID, StartMenuState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchTarget {
    App {
        program: String,
        args: Vec<String>,
        terminal: bool,
        desktop_id: Option<String>,
    },
    Command {
        command: String,
        terminal: bool,
    },
    File {
        path: String,
        is_recent: bool,
    },
}

impl LaunchTarget {
    pub(super) fn to_shell_action(&self) -> ShellAction {
        match self {
            Self::App {
                program,
                args,
                terminal,
                desktop_id,
            } => ShellAction::LaunchApp {
                program: program.clone(),
                args: args.clone(),
                terminal: *terminal,
                desktop_id: desktop_id.clone(),
            },
            Self::Command { command, terminal } => ShellAction::RunCommand {
                command: command.clone(),
                terminal: *terminal,
            },
            Self::File { path, .. } => ShellAction::OpenFile(path.clone()),
        }
    }

    pub(super) fn matches(&self, kind: &str, target: &str, terminal: bool) -> bool {
        match self {
            Self::App {
                program,
                terminal: expected_term,
                ..
            } => kind == "app" && program == target && *expected_term == terminal,
            Self::Command {
                command,
                terminal: expected_term,
            } => kind == "command" && command.trim() == target.trim() && *expected_term == terminal,
            Self::File { path, .. } => kind == "file" && path == target,
        }
    }

    fn failure_prefix(&self, label: &str) -> String {
        match self {
            Self::App { terminal: true, .. } => format!("Failed to launch {label} in terminal"),
            Self::App {
                terminal: false, ..
            } => format!("Failed to launch {label}"),
            Self::Command { terminal: true, .. } => format!("Failed to run `{label}` in terminal"),
            Self::Command {
                terminal: false, ..
            } => format!("Failed to run `{label}`"),
            Self::File { .. } => format!("Failed to open {label}"),
        }
    }

    fn removable_recent_path(&self) -> Option<&str> {
        match self {
            Self::File {
                path,
                is_recent: true,
            } => Some(path.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LaunchAttempt {
    pub target: LaunchTarget,
    pub label: String,
    origin: NavOrigin,
}

#[derive(Clone, Debug, Default)]
pub enum LaunchRecoveryState {
    #[default]
    Idle,
    Pending(Box<LaunchAttempt>),
    Failed {
        attempt: Box<LaunchAttempt>,
        error: String,
        missing_file: bool,
    },
    RemovingRecent {
        attempt: Box<LaunchAttempt>,
    },
}

pub(super) struct LaunchResultPayload {
    pub(super) kind: String,
    pub(super) target: String,
    pub(super) terminal: bool,
    pub(super) ok: bool,
    pub(super) error: Option<String>,
    pub(super) missing_file: bool,
}

impl LaunchResultPayload {
    pub(super) fn parse(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| format!("invalid launch-result payload: {err}"))?;
        let kind = value["kind"]
            .as_str()
            .ok_or("launch-result missing string `kind`")?
            .to_owned();
        let target = value["target"]
            .as_str()
            .ok_or("launch-result missing string `target`")?
            .to_owned();
        let terminal = value["terminal"].as_bool().unwrap_or(false);
        let ok = value["ok"]
            .as_bool()
            .ok_or("launch-result missing boolean `ok`")?;
        let error = value["error"].as_str().map(str::to_owned);
        let missing_file = value["missing_file"].as_bool().unwrap_or(false);
        Ok(Self {
            kind,
            target,
            terminal,
            ok,
            error,
            missing_file,
        })
    }
}

pub(super) struct RemoveRecentPayload {
    pub(super) path: String,
    pub(super) removed: bool,
    pub(super) ok: bool,
    pub(super) error: Option<String>,
}

impl RemoveRecentPayload {
    pub(super) fn parse(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| format!("invalid remove-recent-result payload: {err}"))?;
        let path = value["path"]
            .as_str()
            .ok_or("remove-recent-result missing string `path`")?
            .to_owned();
        let removed = value["removed"].as_bool().unwrap_or(false);
        let ok = value["ok"]
            .as_bool()
            .ok_or("remove-recent-result missing boolean `ok`")?;
        let error = value["error"].as_str().map(str::to_owned);
        Ok(Self {
            path,
            removed,
            ok,
            error,
        })
    }
}

pub(super) struct LaunchRequest<'a> {
    pub(super) target: LaunchTarget,
    pub(super) label: String,
    pub(super) origin_item_id: Option<&'a str>,
}

impl StartMenuState {
    #[must_use]
    pub fn can_remove_missing_recent(&self) -> bool {
        matches!(
            &self.launch_state,
            LaunchRecoveryState::Failed {
                attempt,
                missing_file: true,
                ..
            } if attempt.target.removable_recent_path().is_some()
        )
    }

    pub(super) fn begin_launch_attempt(&mut self, request: LaunchRequest<'_>, tx: Option<&mut Tx>) {
        let origin = self.capture_nav_origin(request.origin_item_id);
        let action = request.target.to_shell_action();
        self.launch_state = LaunchRecoveryState::Pending(Box::new(LaunchAttempt {
            target: request.target,
            label: request.label,
            origin,
        }));
        self.queue_action(action);
        self.dismiss(tx);
    }

    pub(super) fn apply_launch_result(&mut self, payload: &LaunchResultPayload) -> bool {
        let matches_pending = matches!(
            &self.launch_state,
            LaunchRecoveryState::Pending(attempt)
                if attempt
                    .target
                    .matches(&payload.kind, &payload.target, payload.terminal)
        );
        if !matches_pending {
            return false;
        }
        let LaunchRecoveryState::Pending(attempt) = std::mem::take(&mut self.launch_state) else {
            return false;
        };
        if payload.ok {
            return true;
        }
        let detail = payload.error.as_deref().unwrap_or("launch failed").trim();
        let hint = format_launch_failure(&attempt, detail, payload.missing_file);
        self.restore_nav_origin(attempt.origin.clone(), None);
        self.status_hint = Some(hint);
        self.launch_state = LaunchRecoveryState::Failed {
            attempt,
            error: detail.to_owned(),
            missing_file: payload.missing_file,
        };
        if !self.visible {
            self.visible = true;
            self.queue_action(ShellAction::ShowPanel(START_MENU_ID.to_owned()));
        }
        true
    }

    pub fn edit_failed_launch(&mut self, tx: Option<&mut Tx>) -> bool {
        if !matches!(
            self.launch_state,
            LaunchRecoveryState::Failed { .. } | LaunchRecoveryState::RemovingRecent { .. }
        ) {
            return false;
        }
        self.launch_state = LaunchRecoveryState::Idle;
        self.status_hint = None;
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    pub fn retry_failed_launch(&mut self, tx: Option<&mut Tx>) -> bool {
        if !matches!(self.launch_state, LaunchRecoveryState::Failed { .. }) {
            return false;
        }
        let LaunchRecoveryState::Failed { attempt, .. } = std::mem::take(&mut self.launch_state)
        else {
            return false;
        };
        let action = attempt.target.to_shell_action();
        self.launch_state = LaunchRecoveryState::Pending(attempt);
        self.queue_action(action);
        self.dismiss(tx);
        true
    }

    pub fn remove_missing_recent_entry(&mut self, tx: Option<&mut Tx>) -> bool {
        let path = match &self.launch_state {
            LaunchRecoveryState::Failed {
                attempt,
                missing_file: true,
                ..
            } => attempt.target.removable_recent_path().map(str::to_owned),
            _ => None,
        };
        let Some(path) = path else {
            return false;
        };
        let LaunchRecoveryState::Failed { attempt, .. } = std::mem::take(&mut self.launch_state)
        else {
            return false;
        };
        self.status_hint = Some("Removing missing recent entry…".to_owned());
        self.launch_state = LaunchRecoveryState::RemovingRecent { attempt };
        self.queue_action(ShellAction::RemoveRecentFile(path));
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    pub(super) fn apply_remove_recent_result(&mut self, payload: &RemoveRecentPayload) -> bool {
        let matches_pending = matches!(
            &self.launch_state,
            LaunchRecoveryState::RemovingRecent { attempt }
                if attempt.target.removable_recent_path() == Some(payload.path.as_str())
        );
        if !matches_pending {
            return false;
        }
        let LaunchRecoveryState::RemovingRecent { attempt } =
            std::mem::take(&mut self.launch_state)
        else {
            return false;
        };
        if payload.ok {
            let target = PathBuf::from(&payload.path);
            self.launcher
                .recent_files
                .retain(|entry| entry.path != target);
            if self.launcher.recent_files.is_empty()
                && self.launcher.recent_files_status == RecentFilesStatus::Loaded
            {
                self.launcher.recent_files_status = RecentFilesStatus::Empty;
            }
            self.rebuild_all();
            self.status_hint = Some(if payload.removed {
                "Removed missing recent entry".to_owned()
            } else {
                "Recent entry already removed".to_owned()
            });
            return true;
        }
        let detail = payload.error.as_deref().unwrap_or("remove failed").trim();
        self.status_hint = Some(format!("Failed to remove recent entry: {detail}"));
        self.launch_state = LaunchRecoveryState::Failed {
            attempt,
            error: detail.to_owned(),
            missing_file: true,
        };
        true
    }
}

fn format_launch_failure(attempt: &LaunchAttempt, detail: &str, missing_file: bool) -> String {
    let prefix = attempt.target.failure_prefix(&attempt.label);
    if missing_file {
        return format!("{prefix}: file no longer exists");
    }
    if detail.is_empty() {
        prefix
    } else {
        format!("{prefix}: {detail}")
    }
}
