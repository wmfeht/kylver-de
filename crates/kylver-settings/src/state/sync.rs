// SPDX-License-Identifier: MIT

use std::path::Path;

mod pause;

use pause::format_sync_summary;
pub use pause::{SyncPauseScope, SyncWriteConfirm, target_has_conflict};

use kylver_luau::ManifestSource;
use kylver_protocol::ipc::{SyncRevertMode, SyncTargetMode, SyncTargetState, SyncToneOverride};
use kylver_services::EditorTarget;
use kylver_tokens::ThemeTone;
use serde_json::Value;

use super::SettingsState;
use super::extensions::{PluginSetting, StringListEdit};
use crate::host::ConfigFileKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncRevertConflict {
    pub target_id: String,
    pub paths: Vec<String>,
}

impl SettingsState {
    /// Refreshes external app sync configuration, tone, and discovered target descriptors from
    /// [`Self::host`].
    pub fn refresh_sync(&mut self) {
        let status = self.host.sync_status();
        self.sync_enabled = status.enabled;
        self.sync_auto = status.auto_sync_on_change;
        self.sync_global_tone = status.global_tone;
        self.sync_targets = self.host.sync_plugin_descriptors();
        self.config_health = self.host.config_health();
        if self
            .selected_sync_target
            .as_deref()
            .is_some_and(|id| !self.sync_targets.iter().any(|t| t.id == id))
        {
            self.selected_sync_target = None;
        }
        self.prune_stale_sync_write_confirm();
    }

    fn prune_stale_sync_write_confirm(&mut self) {
        let still_valid = self.sync_write_confirm.as_ref().is_some_and(|confirm| {
            self.sync_targets
                .iter()
                .find(|t| t.id == confirm.target_id)
                .is_some_and(|target| confirm.matches(self.sync_enabled, target))
        });
        if !still_valid {
            self.sync_write_confirm = None;
        }
    }

    /// Selects sync target `id` to inspect its mode, tone override, actions, and schema settings.
    pub fn select_sync_target(&mut self, id: &str) {
        self.collapsed_sync_search = None;
        if self.selected_sync_target.as_deref() != Some(id) {
            self.sync_write_confirm = None;
        }
        self.selected_sync_target = Some(id.to_owned());
    }

    fn record_sync_ok(&mut self, feedback: Option<String>) {
        self.save_error = None;
        self.clear_status_banner();
        if let Some(msg) = feedback {
            self.sync_feedback = Some(msg);
        }
    }

    fn record_sync_err(&mut self, err: String) {
        self.save_error = Some(err);
        self.clear_status_banner();
        self.sync_feedback = None;
    }

    fn finish_sync_change(
        &mut self,
        result: Result<(), String>,
        feedback: impl FnOnce() -> Option<String>,
    ) {
        match result {
            Ok(()) => self.record_sync_ok(feedback()),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Updates the master external app sync enabled toggle.
    pub fn set_sync_enabled(&mut self, enabled: bool) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        self.sync_write_confirm = None;
        self.finish_sync_change(self.host.sync_set_enabled(enabled), || {
            Some(if enabled {
                "External app sync enabled".to_owned()
            } else {
                "External app sync paused".to_owned()
            })
        });
    }

    /// Updates whether theme, wallpaper, input, and setting edits auto-sync external apps.
    pub fn set_sync_auto(&mut self, auto_sync: bool) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        self.finish_sync_change(self.host.sync_set_auto(auto_sync), || {
            Some(if auto_sync {
                "Auto-sync on theme and setting changes enabled".to_owned()
            } else {
                "Auto-sync disabled — use Sync Now to apply changes manually".to_owned()
            })
        });
    }

    fn is_manual_sync(&self) -> bool {
        self.sync_enabled && !self.sync_auto
    }

    fn sync_pending_suffix(&self, pending: bool) -> &'static str {
        if pending && self.is_manual_sync() {
            " — pending Sync Now"
        } else {
            ""
        }
    }

    fn is_sync_target_active(&self, id: &str) -> bool {
        self.sync_targets.iter().any(|t| t.id == id && t.active)
    }

    fn sync_target_will_be_active(&self, id: &str, mode: SyncTargetMode) -> bool {
        match mode {
            SyncTargetMode::Enabled => true,
            SyncTargetMode::Disabled => false,
            SyncTargetMode::Auto => self
                .sync_targets
                .iter()
                .find(|t| t.id == id)
                .is_some_and(|t| t.detected),
        }
    }

    /// Updates the global Strata-style [`ThemeTone`] applied to synced app palettes.
    pub fn set_sync_global_tone(&mut self, tone: ThemeTone) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        let suffix = self.sync_pending_suffix(true);
        self.finish_sync_change(self.host.sync_set_global_tone(tone), || {
            Some(format!(
                "Global theme tone set to {}{suffix}",
                tone.as_str()
            ))
        });
    }

    /// Updates the activation mode (`auto`, `enabled`, or `disabled`) for sync target `id`.
    pub fn set_sync_target_mode(&mut self, id: &str, mode: SyncTargetMode) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        if self
            .sync_write_confirm
            .as_ref()
            .is_some_and(|c| c.target_id == id)
        {
            self.sync_write_confirm = None;
        }
        let suffix = self.sync_pending_suffix(self.sync_target_will_be_active(id, mode));
        self.finish_sync_change(self.host.sync_set_target_mode(id, mode), || {
            Some(format!("Set `{id}` mode to {}{suffix}", mode.as_str()))
        });
    }

    /// Updates or clears (`SyncToneOverride::Inherit`) the tone override for sync target `id`.
    pub fn set_sync_target_tone(&mut self, id: &str, tone: SyncToneOverride) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        let suffix = self.sync_pending_suffix(self.is_sync_target_active(id));
        self.finish_sync_change(self.host.sync_set_target_tone(id, tone), || {
            Some(format!("Set `{id}` tone to {}{suffix}", tone.as_str()))
        });
    }

    /// Updates a single RuneShell-style setting value for sync target `id`.
    pub fn update_sync_target_setting(&mut self, id: &str, key: &str, value: Value) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        let pending = self.is_manual_sync() && self.is_sync_target_active(id);
        self.finish_sync_change(self.host.sync_set_target_setting(id, key, value), || {
            pending.then(|| "Setting saved — pending Sync Now".to_owned())
        });
    }

    /// Appends a non-empty string item to a `StringList` setting on sync target `id`.
    pub fn add_sync_target_string_list_item(&mut self, id: &str, key: &str, raw_item: &str) {
        let Some(edit) = StringListEdit::append(raw_item) else {
            return;
        };
        self.edit_plugin_strings(PluginSetting::SyncTarget { id, key }, edit);
    }

    /// Removes the element at `index` from a `StringList` setting on sync target `id`.
    pub fn remove_sync_target_string_list_item(&mut self, id: &str, key: &str, index: usize) {
        self.edit_plugin_strings(
            PluginSetting::SyncTarget { id, key },
            StringListEdit::Remove(index),
        );
    }

    /// Resets all user setting overrides for sync target `id` back to manifest `[defaults]`.
    pub fn reset_sync_target_settings(&mut self, id: &str) {
        if !self.guard_config_write(ConfigFileKind::Sync) {
            return;
        }
        let suffix = self.sync_pending_suffix(self.is_sync_target_active(id));
        match self.host.sync_reset_target_settings(id) {
            Ok(()) => {
                self.clear_cached_editors();
                self.record_sync_ok(Some(format!(
                    "Reset settings for `{id}` to defaults{suffix}"
                )));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    pub fn request_sync_write(&mut self, id: &str, force: bool) {
        let Some(target) = self.sync_targets.iter().find(|t| t.id == id) else {
            self.record_sync_err(format!("Unknown sync target `{id}`"));
            return;
        };
        self.sync_write_confirm = Some(SyncWriteConfirm::for_target(
            self.sync_enabled,
            target,
            self.sync_preview.as_ref(),
            force,
        ));
    }

    pub fn cancel_sync_write(&mut self) {
        self.sync_write_confirm = None;
    }

    pub fn confirm_sync_write(&mut self) {
        let Some(confirm) = self.sync_write_confirm.take() else {
            return;
        };
        self.execute_sync_run(Some(confirm.target_id), confirm.force, confirm.pause_scope);
    }

    /// Executes external app sync immediately for all active targets (`target = None`) or a single
    /// target (`target = Some(id)`), optionally force-overwriting conflicting files.
    pub fn run_sync_now(&mut self, target: Option<String>, force: bool) {
        let pause_scope = target.as_deref().and_then(|id| {
            self.sync_targets
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| SyncPauseScope::classify(self.sync_enabled, t))
        });
        self.execute_sync_run(target, force, pause_scope);
    }

    fn execute_sync_run(
        &mut self,
        target: Option<String>,
        force: bool,
        pause_scope: Option<SyncPauseScope>,
    ) {
        self.sync_write_confirm = None;
        let target_name = target
            .as_deref()
            .and_then(|id| self.sync_targets.iter().find(|t| t.id == id))
            .map(|t| t.name.clone());
        match self.host.sync_run(target.as_deref(), force) {
            Ok(report) => {
                let summary =
                    format_sync_summary(&report, force, pause_scope, target_name.as_deref());
                self.record_sync_ok(Some(summary));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Evaluates dry-run unified diffs, planned GSettings mutations, and reload hooks without
    /// modifying disk, opening the diff preview panel.
    pub fn preview_sync_target(&mut self, target: Option<String>) {
        match self.host.sync_preview(target.as_deref()) {
            Ok(report) => {
                self.record_sync_ok(None);
                self.sync_preview = Some(report);
                self.sync_preview_modal_open = true;
                self.expanded_sync_diffs.clear();
                self.sync_preview_bar.release();
                self.refresh_sync_write_confirm(target.as_deref());
            }
            Err(err) => self.record_sync_err(err),
        }
    }

    fn refresh_sync_write_confirm(&mut self, previewed_target: Option<&str>) {
        let Some(confirm) = &self.sync_write_confirm else {
            return;
        };
        if previewed_target.is_some_and(|id| id != confirm.target_id) {
            return;
        }
        self.sync_write_confirm = self
            .sync_targets
            .iter()
            .find(|t| t.id == confirm.target_id)
            .map(|target| {
                SyncWriteConfirm::for_target(
                    self.sync_enabled,
                    target,
                    self.sync_preview.as_ref(),
                    confirm.force,
                )
            });
    }

    /// Closes the dry-run diff preview panel.
    pub fn close_sync_preview(&mut self) {
        self.sync_preview_modal_open = false;
        self.expanded_sync_diffs.clear();
        self.sync_preview_bar.release();
    }

    pub fn is_sync_diff_expanded(&self, target_id: &str, file_idx: usize) -> bool {
        self.expanded_sync_diffs
            .iter()
            .any(|(id, idx)| id == target_id && *idx == file_idx)
    }

    pub fn toggle_sync_diff_expanded(&mut self, target_id: &str, file_idx: usize) {
        let key = (target_id.to_owned(), file_idx);
        if !self.expanded_sync_diffs.remove(&key) {
            self.expanded_sync_diffs.insert(key);
        }
    }

    pub fn revert_sync_target(&mut self, id: &str) {
        self.run_revert_sync_target(id, SyncRevertMode::Safe);
    }

    pub fn force_revert_sync_target(&mut self, id: &str) {
        self.run_revert_sync_target(id, SyncRevertMode::Force);
    }

    pub fn keep_and_untrack_sync_target(&mut self, id: &str) {
        self.run_revert_sync_target(id, SyncRevertMode::Keep);
    }

    pub fn cancel_revert_conflict(&mut self) {
        self.sync_revert_conflict = None;
    }

    fn run_revert_sync_target(&mut self, id: &str, mode: SyncRevertMode) {
        match self.host.sync_revert(id, mode) {
            Ok(outcome) if outcome.status == SyncTargetState::Conflict => {
                self.save_error = None;
                self.clear_status_banner();
                self.sync_feedback = None;
                self.sync_revert_conflict = Some(SyncRevertConflict {
                    target_id: outcome.target_id,
                    paths: outcome.conflicts,
                });
            }
            Ok(outcome) => {
                self.sync_revert_conflict = None;
                let msg = match mode {
                    SyncRevertMode::Keep => {
                        format!(
                            "Stopped tracking `{}` and kept existing files",
                            outcome.target_id
                        )
                    }
                    SyncRevertMode::Force => format!(
                        "Force-reverted `{}` ({} file(s) restored or removed)",
                        outcome.target_id, outcome.files_written
                    ),
                    SyncRevertMode::Safe => format!(
                        "Reverted `{}` ({} file(s) restored or removed)",
                        outcome.target_id, outcome.files_written
                    ),
                };
                self.record_sync_ok(Some(msg));
            }
            Err(err) => {
                self.sync_revert_conflict = None;
                self.record_sync_err(err);
            }
        }
        self.refresh_sync();
    }

    /// Opens sync target `id`'s `sync.luau` reducer in the native text editor, safely copying a
    /// bundled plugin directory into `~/.config/kylver/sync/<id>/` on first edit.
    pub fn customize_sync_reducer(&mut self, id: &str) {
        if !is_safe_sync_target_id(id) {
            self.record_sync_err(format!("Invalid sync target ID `{id}`"));
            return;
        }
        let Some(desc) = self.sync_targets.iter().find(|t| t.id == id).cloned() else {
            self.record_sync_err(format!("Unknown sync target `{id}`"));
            return;
        };
        if !is_safe_sync_target_id(&desc.id) {
            self.record_sync_err(format!("Invalid sync target ID `{}`", desc.id));
            return;
        }

        let entry_file = desc
            .entry_path
            .strip_prefix(&desc.plugin_dir)
            .ok()
            .and_then(|rel| rel.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("sync.luau")
            .to_owned();

        let target = if desc.source == ManifestSource::Bundled {
            EditorTarget::BundledPlugin {
                bundled_dir: desc.plugin_dir,
                user_dir: self.diagnostics.sync_dir.join(&desc.id),
                entry_file,
            }
        } else {
            EditorTarget::File(desc.entry_path)
        };

        match self.host.open_in_editor(&target) {
            Ok(msg) => {
                self.record_sync_ok(Some(msg));
                let _ = self.host.sync_reload_plugins();
                self.refresh_sync();
            }
            Err(err) => self.record_sync_err(err),
        }
    }

    /// Re-discovers sync plugins from disk and refreshes the App Sync page state.
    pub fn reload_sync_plugins(&mut self) {
        match self.host.sync_reload_plugins() {
            Ok(()) => self.record_sync_ok(Some("Reloaded external sync plugins".to_owned())),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Dismisses any visible App Sync status feedback banner.
    pub fn dismiss_sync_feedback(&mut self) {
        self.sync_feedback = None;
    }
}

/// Validates that a sync target plugin `id` is a single normal path segment safe to join onto
/// `~/.config/kylver/sync/` (rejecting empty strings, `.`, `..`, path separators, NUL bytes, or
/// any `..` substring).
#[must_use]
pub fn is_safe_sync_target_id(id: &str) -> bool {
    if id.is_empty() || ["/", "\\", "..", "\0"].iter().any(|part| id.contains(part)) {
        return false;
    }
    let mut components = Path::new(id).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}
