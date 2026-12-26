// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    SyncFileDiff, SyncPreviewReport, SyncRunReport, SyncTargetMode, SyncTargetState,
};
use kylver_services::SyncPluginDescriptor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPauseScope {
    Global,
    TargetDisabled,
    TargetNotDetected,
    GlobalAndTargetDisabled,
    GlobalAndTargetNotDetected,
}

enum TargetPause {
    Disabled,
    NotDetected,
}

impl SyncPauseScope {
    #[must_use]
    pub fn classify(sync_enabled: bool, target: &SyncPluginDescriptor) -> Option<Self> {
        let target_pause = if target.active {
            None
        } else if target.mode == SyncTargetMode::Disabled {
            Some(TargetPause::Disabled)
        } else {
            Some(TargetPause::NotDetected)
        };
        match (sync_enabled, target_pause) {
            (true, None) => None,
            (false, None) => Some(Self::Global),
            (true, Some(TargetPause::Disabled)) => Some(Self::TargetDisabled),
            (true, Some(TargetPause::NotDetected)) => Some(Self::TargetNotDetected),
            (false, Some(TargetPause::Disabled)) => Some(Self::GlobalAndTargetDisabled),
            (false, Some(TargetPause::NotDetected)) => Some(Self::GlobalAndTargetNotDetected),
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
    pub has_preview: bool,
    pub pause_scope: Option<SyncPauseScope>,
    pub write_paths: Vec<String>,
    pub skipped_paths: Vec<String>,
    pub conflict_paths: Vec<String>,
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
        let matching_preview =
            preview.and_then(|rep| rep.targets.iter().find(|t| t.target_id == target.id));
        let has_preview = matching_preview.is_some_and(|t| t.error.is_none());
        let preview_files = matching_preview.map(|t| t.files.as_slice()).unwrap_or(&[]);
        let (write_paths, skipped_paths) = classify_write_paths(target, preview_files, force);
        Self {
            target_id: target.id.clone(),
            target_name: target.name.clone(),
            force,
            has_conflict: target_has_conflict(target),
            has_preview,
            pause_scope: SyncPauseScope::classify(sync_enabled, target),
            write_paths,
            skipped_paths,
            conflict_paths: target.conflict_paths.clone(),
            owned_file_count: target.owned_file_count,
        }
    }

    #[must_use]
    pub fn matches(&self, sync_enabled: bool, target: &SyncPluginDescriptor) -> bool {
        SyncPauseScope::classify(sync_enabled, target) == self.pause_scope
            && target_has_conflict(target) == self.has_conflict
            && target.conflict_paths == self.conflict_paths
            && target.owned_file_count == self.owned_file_count
    }
}

#[must_use]
pub fn target_has_conflict(target: &SyncPluginDescriptor) -> bool {
    target.status == SyncTargetState::Conflict || !target.conflict_paths.is_empty()
}

fn push_unique(out: &mut Vec<String>, path: &str) {
    if !out.iter().any(|existing| existing == path) {
        out.push(path.to_owned());
    }
}

fn classify_write_paths(
    target: &SyncPluginDescriptor,
    preview_files: &[SyncFileDiff],
    force: bool,
) -> (Vec<String>, Vec<String>) {
    if force {
        return (
            force_write_paths(preview_files, &target.conflict_paths),
            Vec::new(),
        );
    }

    let skipped_paths = skipped_conflict_paths(preview_files, &target.conflict_paths);
    let write_paths = non_conflicting_preview_paths(preview_files, &skipped_paths);
    (write_paths, skipped_paths)
}

fn force_write_paths(preview_files: &[SyncFileDiff], conflict_paths: &[String]) -> Vec<String> {
    let mut write_paths = Vec::new();
    for file in preview_files.iter().filter(|f| f.changed) {
        push_unique(&mut write_paths, &file.path);
    }
    for path in conflict_paths {
        push_unique(&mut write_paths, path);
    }
    write_paths
}

fn skipped_conflict_paths(
    preview_files: &[SyncFileDiff],
    conflict_paths: &[String],
) -> Vec<String> {
    let mut skipped_paths = Vec::new();
    for path in conflict_paths {
        push_unique(&mut skipped_paths, path);
    }
    for file in preview_files.iter().filter(|f| f.conflict) {
        push_unique(&mut skipped_paths, &file.path);
    }
    skipped_paths
}

fn non_conflicting_preview_paths(
    preview_files: &[SyncFileDiff],
    skipped_paths: &[String],
) -> Vec<String> {
    let mut write_paths = Vec::new();
    for file in preview_files.iter().filter(|f| f.changed && !f.conflict) {
        if !skipped_paths.iter().any(|s| s == &file.path) {
            push_unique(&mut write_paths, &file.path);
        }
    }
    write_paths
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

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_luau::{ManifestSource, SyncCategory, SyncDefaultMode};
    use kylver_protocol::ipc::SyncTargetPreview;
    use kylver_tokens::ThemeTone;
    use std::path::PathBuf;

    fn sample_target(
        active: bool,
        mode: SyncTargetMode,
        conflict_paths: Vec<&str>,
    ) -> SyncPluginDescriptor {
        let status = if !conflict_paths.is_empty() {
            SyncTargetState::Conflict
        } else if !active && mode == SyncTargetMode::Disabled {
            SyncTargetState::Disabled
        } else if !active {
            SyncTargetState::NotDetected
        } else {
            SyncTargetState::Ok
        };
        SyncPluginDescriptor {
            id: "kylver.ghostty".to_owned(),
            name: "Ghostty Terminal".to_owned(),
            version: "1.0.0".to_owned(),
            category: SyncCategory::Terminal,
            description: "Ghostty theme sync".to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::Bundled,
            plugin_dir: PathBuf::from("/bundled/ghostty"),
            entry_path: PathBuf::from("/bundled/ghostty/sync.luau"),
            mode,
            tone_override: None,
            effective_tone: ThemeTone::Default,
            detected: active || mode == SyncTargetMode::Disabled,
            active,
            status,
            last_run_unix: None,
            last_error: None,
            conflict_paths: conflict_paths.into_iter().map(str::to_owned).collect(),
            owned_file_count: 2,
            defaults: serde_json::Map::new(),
            settings_schema: Vec::new(),
            user_settings: serde_json::Map::new(),
            resolved_settings: serde_json::Map::new(),
            uses_commands: false,
            trusted_for_commands: false,
        }
    }

    fn sample_preview(files: &[(&str, bool, bool)]) -> SyncPreviewReport {
        SyncPreviewReport {
            global_tone: ThemeTone::Default,
            targets: vec![SyncTargetPreview {
                target_id: "kylver.ghostty".to_owned(),
                detected: true,
                active: false,
                effective_tone: ThemeTone::Default,
                files: files
                    .iter()
                    .map(|(path, changed, conflict)| SyncFileDiff {
                        path: (*path).to_owned(),
                        op_kind: "write".to_owned(),
                        changed: *changed,
                        conflict: *conflict,
                        unified_diff: String::new(),
                    })
                    .collect(),
                gsettings: Vec::new(),
                reloads: Vec::new(),
                error: None,
            }],
        }
    }

    #[test]
    fn classify_covers_all_global_and_target_combinations() {
        let active = sample_target(true, SyncTargetMode::Auto, vec![]);
        let disabled = sample_target(false, SyncTargetMode::Disabled, vec![]);
        let undetected = sample_target(false, SyncTargetMode::Auto, vec![]);

        assert_eq!(SyncPauseScope::classify(true, &active), None);
        assert_eq!(
            SyncPauseScope::classify(false, &active),
            Some(SyncPauseScope::Global)
        );
        assert_eq!(
            SyncPauseScope::classify(true, &disabled),
            Some(SyncPauseScope::TargetDisabled)
        );
        assert_eq!(
            SyncPauseScope::classify(true, &undetected),
            Some(SyncPauseScope::TargetNotDetected)
        );
        assert_eq!(
            SyncPauseScope::classify(false, &disabled),
            Some(SyncPauseScope::GlobalAndTargetDisabled)
        );
        assert_eq!(
            SyncPauseScope::classify(false, &undetected),
            Some(SyncPauseScope::GlobalAndTargetNotDetected)
        );
    }

    #[test]
    fn non_force_separates_write_paths_from_skipped_conflicts() {
        let target = sample_target(false, SyncTargetMode::Disabled, vec!["/a/conflict"]);

        let without_preview = SyncWriteConfirm::for_target(false, &target, None, false);
        assert!(!without_preview.has_preview);
        assert!(without_preview.write_paths.is_empty());
        assert_eq!(without_preview.skipped_paths, vec!["/a/conflict"]);

        let preview = sample_preview(&[
            ("/a/ok", true, false),
            ("/a/conflict", true, true),
            ("/a/other-conflict", true, true),
        ]);
        let with_preview = SyncWriteConfirm::for_target(false, &target, Some(&preview), false);
        assert!(with_preview.has_preview);
        assert_eq!(with_preview.write_paths, vec!["/a/ok"]);
        assert_eq!(
            with_preview.skipped_paths,
            vec!["/a/conflict", "/a/other-conflict"]
        );
    }

    #[test]
    fn unchanged_preview_files_are_excluded_from_write_paths() {
        let target = sample_target(false, SyncTargetMode::Disabled, vec!["/a/conflict"]);
        let preview = sample_preview(&[("/a/unchanged", false, false), ("/a/ok", true, false)]);

        let non_force = SyncWriteConfirm::for_target(false, &target, Some(&preview), false);
        assert!(non_force.has_preview);
        assert_eq!(non_force.write_paths, vec!["/a/ok"]);
        assert_eq!(non_force.skipped_paths, vec!["/a/conflict"]);

        let force = SyncWriteConfirm::for_target(false, &target, Some(&preview), true);
        assert!(force.has_preview);
        assert_eq!(force.write_paths, vec!["/a/ok", "/a/conflict"]);
        assert!(force.skipped_paths.is_empty());
    }

    #[test]
    fn errored_preview_does_not_mark_has_preview() {
        let target = sample_target(false, SyncTargetMode::Disabled, vec![]);
        let mut preview = sample_preview(&[]);
        preview.targets[0].error = Some("reduce failed".to_owned());

        let confirm = SyncWriteConfirm::for_target(false, &target, Some(&preview), false);
        assert!(!confirm.has_preview);
        assert!(confirm.write_paths.is_empty());
    }

    #[test]
    fn force_unions_preview_and_conflict_paths_without_duplicates() {
        let target = sample_target(
            false,
            SyncTargetMode::Disabled,
            vec!["/a/conflict", "/a/extra"],
        );
        let preview = sample_preview(&[("/a/ok", true, false), ("/a/conflict", true, true)]);

        let confirm = SyncWriteConfirm::for_target(false, &target, Some(&preview), true);
        assert_eq!(
            confirm.write_paths,
            vec!["/a/ok", "/a/conflict", "/a/extra"]
        );
        assert!(confirm.skipped_paths.is_empty());
    }

    #[test]
    fn matches_invalidates_when_conflict_paths_or_owned_count_change() {
        let initial = sample_target(false, SyncTargetMode::Disabled, vec!["/a/c1"]);
        let confirm = SyncWriteConfirm::for_target(false, &initial, None, true);
        assert!(confirm.matches(false, &initial));

        let extra_conflict = sample_target(false, SyncTargetMode::Disabled, vec!["/a/c1", "/a/c2"]);
        assert!(target_has_conflict(&extra_conflict));
        assert!(!confirm.matches(false, &extra_conflict));

        let mut count_changed = initial.clone();
        count_changed.owned_file_count += 1;
        assert!(!confirm.matches(false, &count_changed));
    }
}
