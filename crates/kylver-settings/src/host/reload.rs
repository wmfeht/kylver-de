// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReloadSubsystem {
    Compositor,
    Shell,
    Workflows,
    Input,
    Theme,
}

impl ReloadSubsystem {
    pub const ALL: [Self; 5] = [
        Self::Compositor,
        Self::Shell,
        Self::Workflows,
        Self::Input,
        Self::Theme,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compositor => "compositor",
            Self::Shell => "shell",
            Self::Workflows => "workflows",
            Self::Input => "input",
            Self::Theme => "theme",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Compositor => "Compositor",
            Self::Shell => "Shell",
            Self::Workflows => "Workflows",
            Self::Input => "Input",
            Self::Theme => "Theme",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "reason", rename_all = "kebab-case")]
pub enum ReloadStatus {
    Ok,
    Unreachable(String),
    Failed(String),
}

impl ReloadStatus {
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }

    #[must_use]
    pub const fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable(_))
    }

    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Ok => None,
            Self::Unreachable(msg) | Self::Failed(msg) => Some(msg.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsystemReloadOutcome {
    pub subsystem: ReloadSubsystem,
    pub status: ReloadStatus,
}

impl SubsystemReloadOutcome {
    #[must_use]
    pub const fn new(subsystem: ReloadSubsystem, status: ReloadStatus) -> Self {
        Self { subsystem, status }
    }

    #[must_use]
    pub const fn ok(subsystem: ReloadSubsystem) -> Self {
        Self::new(subsystem, ReloadStatus::Ok)
    }

    #[must_use]
    pub fn unreachable(subsystem: ReloadSubsystem, reason: impl Into<String>) -> Self {
        Self::new(subsystem, ReloadStatus::Unreachable(reason.into()))
    }

    #[must_use]
    pub fn failed(subsystem: ReloadSubsystem, reason: impl Into<String>) -> Self {
        Self::new(subsystem, ReloadStatus::Failed(reason.into()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadAllReport {
    pub outcomes: Vec<SubsystemReloadOutcome>,
}

impl ReloadAllReport {
    #[must_use]
    pub fn all_ok(subsystems: &[ReloadSubsystem]) -> Self {
        Self {
            outcomes: subsystems
                .iter()
                .copied()
                .map(SubsystemReloadOutcome::ok)
                .collect(),
        }
    }

    #[must_use]
    pub fn succeeded_count(&self) -> usize {
        self.outcomes.iter().filter(|o| o.status.is_ok()).count()
    }

    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.outcomes.iter().any(|o| !o.status.is_ok())
    }

    #[must_use]
    pub fn failed_outcomes(&self) -> Vec<&SubsystemReloadOutcome> {
        self.outcomes.iter().filter(|o| !o.status.is_ok()).collect()
    }

    #[must_use]
    pub fn summary_message(&self) -> String {
        let failures = self.failed_outcomes();
        if failures.is_empty() {
            return "Reloaded compositor, shell, workflows, input, and theme".to_owned();
        }
        let succeeded = self.succeeded_count();
        let details: Vec<String> = failures
            .iter()
            .map(|item| match &item.status {
                ReloadStatus::Ok => item.subsystem.label().to_owned(),
                ReloadStatus::Unreachable(msg) => {
                    format!("{} (unreachable: {msg})", item.subsystem.label())
                }
                ReloadStatus::Failed(msg) => {
                    format!("{} (failed: {msg})", item.subsystem.label())
                }
            })
            .collect();
        if succeeded == 0 {
            format!("Reload failed: {}", details.join("; "))
        } else {
            format!(
                "Reload partially completed ({succeeded}/{} succeeded). Failed: {}",
                self.outcomes.len(),
                details.join("; ")
            )
        }
    }

    pub fn into_result(self) -> Result<(), String> {
        if self.has_failures() {
            Err(self.summary_message())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum LauncherReloadStatus {
    Requested,
    Completed {
        apps: usize,
        windows: usize,
        recent: usize,
        recent_empty: bool,
        #[serde(default)]
        recent_disabled: bool,
    },
}

impl LauncherReloadStatus {
    #[must_use]
    pub fn banner_message(&self) -> String {
        match *self {
            Self::Requested => "Reload requested".to_owned(),
            Self::Completed {
                apps: 0,
                windows: 0,
                recent: 0,
                recent_disabled: true,
                ..
            } => "Reloaded launcher providers (empty; recent files disabled)".to_owned(),
            Self::Completed {
                apps: 0,
                windows: 0,
                recent: 0,
                ..
            } => "Reloaded launcher providers (empty)".to_owned(),
            Self::Completed {
                apps,
                windows,
                recent_disabled: true,
                ..
            } => format!(
                "Reloaded launcher providers ({apps} apps, {windows} windows, recent files disabled)"
            ),
            Self::Completed {
                apps,
                windows,
                recent_empty: true,
                ..
            } => format!(
                "Reloaded launcher providers ({apps} apps, {windows} windows, no recent files)"
            ),
            Self::Completed {
                apps,
                windows,
                recent,
                recent_empty: false,
                recent_disabled: false,
            } => format!(
                "Reloaded launcher providers ({apps} apps, {windows} windows, {recent} recent)"
            ),
        }
    }
}
