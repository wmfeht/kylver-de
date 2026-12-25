// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{SyncPreviewReport, SyncRunReport, SyncTargetMode, SyncTargetState};
use kylver_services::SyncPluginDescriptor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPauseScope {
    Global,
    TargetDisabled,
    TargetNotDetected,
    GlobalAndTargetDisabled,
    GlobalAndTargetNotDetected,
}

impl SyncPauseScope {
    #[must_use]
    pub fn classify(sync_enabled: bool, target: &SyncPluginDescriptor) -> Option<Self> {
        let target_pause = if target.active {
            None
        } else if target.mode == SyncTargetMode::Disabled {
            Some(Self::TargetDisabled)
        } else {
            Some(Self::TargetNotDetected)
        };
        match (sync_enabled, target_pause) {
            (true, None) => None,
            (false, None) => Some(Self::Global),
            (true, Some(pause)) => Some(pause),
            (false, Some(Self::TargetDisabled)) => Some(Self::GlobalAndTargetDisabled),
            (false, Some(Self::TargetNotDetected)) => Some(Self::GlobalAndTargetNotDetected),
            (false, Some(other)) => Some(other),
        }
    }

    #[must_use]
    pub const fn remains_note(self) -> &'static str {
        match self {
            Self::Global => "global sync remains paused",
            Self::TargetDisabled => "this target remains disabled",
            Self::TargetNotDetected => "automatic activation remains unchanged",
            Self::GlobalAndTargetDisabled => "global sync remains paused and this target disabled",
            Self::GlobalAndTargetNotDetected => {
                "global sync remains paused and automatic activation unchanged"
            }
        }
    }

    #[must_use]
    pub const fn badges(self) -> &'static [&'static str] {
        match self {
            Self::Global => &["Global sync paused"],
            Self::TargetDisabled => &["Target disabled"],
            Self::TargetNotDetected => &["Not detected"],
            Self::GlobalAndTargetDisabled => &["Global sync paused", "Target disabled"],
            Self::GlobalAndTargetNotDetected => &["Global sync paused", "Not detected"],
        }
    }

    #[must_use]
    pub const fn notice(self) -> &'static str {
        match self {
            Self::Global => {
                "Global sync is paused. Preview Diff is read-only. One-time writes leave background sync paused."
            }
            Self::TargetDisabled => {
                "This target is disabled. Preview Diff is read-only. One-time writes leave this target disabled."
            }
            Self::TargetNotDetected => {
                "This target is not detected. Preview Diff is read-only. One-time writes leave automatic activation unchanged."
            }
            Self::GlobalAndTargetDisabled => {
                "Global sync is paused and this target is disabled. Preview Diff is read-only. One-time writes leave background sync paused and this target disabled."
            }
            Self::GlobalAndTargetNotDetected => {
                "Global sync is paused and this target is not detected. Preview Diff is read-only. One-time writes leave background sync paused and automatic activation unchanged."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncWriteConfirm {
    pub target_id: String,
    pub target_name: String,
    pub force: bool,
    pub has_conflict: bool,
    pub pause_scope: Option<SyncPauseScope>,
    pub affected_paths: Vec<String>,
    pub owned_file_count: usize,
}

impl SyncWriteConfirm {
    #[must_use]
    pub fn for_target(
        sync_enabled: bool,
        target: &SyncPluginDescriptor,
        preview: Option<&SyncPreviewReport>,
        force: bool,
    ) -> Self {
        Self {
            target_id: target.id.clone(),
            target_name: target.name.clone(),
            force,
            has_conflict: target_has_conflict(target),
            pause_scope: SyncPauseScope::classify(sync_enabled, target),
            affected_paths: affected_paths_for_write(target, preview, force),
            owned_file_count: target.owned_file_count,
        }
    }

    #[must_use]
    pub fn matches(&self, sync_enabled: bool, target: &SyncPluginDescriptor) -> bool {
        SyncPauseScope::classify(sync_enabled, target) == self.pause_scope
            && target_has_conflict(target) == self.has_conflict
    }
}

#[must_use]
pub fn target_has_conflict(target: &SyncPluginDescriptor) -> bool {
    target.status == SyncTargetState::Conflict || !target.conflict_paths.is_empty()
}

fn affected_paths_for_write(
    target: &SyncPluginDescriptor,
    preview: Option<&SyncPreviewReport>,
    force: bool,
) -> Vec<String> {
    if force && !target.conflict_paths.is_empty() {
        return target.conflict_paths.clone();
    }
    if let Some(files) = preview
        .and_then(|rep| rep.targets.iter().find(|t| t.target_id == target.id))
        .map(|t| &t.files)
        .filter(|files| !files.is_empty())
    {
        return files.iter().map(|f| f.path.clone()).collect();
    }
    target.conflict_paths.clone()
}

struct SyncCounts {
    total: usize,
    written: usize,
    reloads: usize,
}

pub(super) fn format_sync_summary(
    report: &SyncRunReport,
    force: bool,
    pause_scope: Option<SyncPauseScope>,
    target_name: Option<&str>,
) -> String {
    let counts = SyncCounts {
        total: report.targets.len(),
        written: report.targets.iter().map(|t| t.files_written).sum(),
        reloads: report.targets.iter().map(|t| t.reloads_fired).sum(),
    };
    let conflicts = report
        .targets
        .iter()
        .filter(|t| t.status == SyncTargetState::Conflict)
        .count();
    let errors = report
        .targets
        .iter()
        .filter(|t| t.status == SyncTargetState::Error)
        .count();

    if errors > 0 {
        return format!(
            "Sync completed with {errors} error(s) across {} target(s) ({} file(s) written)",
            counts.total, counts.written
        );
    }
    if conflicts > 0 {
        return format_conflict_summary(conflicts, pause_scope.is_some());
    }
    if counts.total == 0 {
        return "No active sync targets to update".to_owned();
    }
    format_success_summary(counts, force, pause_scope, target_name)
}

fn format_conflict_summary(conflicts: usize, paused: bool) -> String {
    let label = if paused {
        "Overwrite Once"
    } else {
        "Force Overwrite"
    };
    format!("Sync paused on {conflicts} conflict(s) — review Preview Diff or use {label}")
}

fn format_success_summary(
    counts: SyncCounts,
    force: bool,
    pause_scope: Option<SyncPauseScope>,
    target_name: Option<&str>,
) -> String {
    if let Some(scope) = pause_scope {
        let name = target_name.unwrap_or("target");
        let verb = if force { "Overwrote" } else { "Synced" };
        let remains = scope.remains_note();
        return format!(
            "{verb} {name} once ({} file(s) written, {} reload(s)) — {remains}",
            counts.written, counts.reloads
        );
    }
    let verb = if force { "Force-synced" } else { "Synced" };
    format!(
        "{verb} {} target(s) ({} file(s) written, {} reload(s))",
        counts.total, counts.written, counts.reloads
    )
}
