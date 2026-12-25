// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_services::{
    AutostartSource, EditorTarget, LidCloseAction, NewAutostartSpec, PowerButtonAction,
};
use rune::TextEdit;

use super::SettingsState;
use crate::host::{ConfigFileKind, ResetGroup, ResetSelection};

impl SettingsState {
    // ── Page 7: System & Integrations ─────────────────────────────────────────

    /// Toggles stay-awake idle inhibition.
    pub fn set_stay_awake(&mut self, enabled: bool) {
        self.record_host_result(self.host.set_stay_awake(enabled), None);
        self.refresh_from_host();
    }

    /// Updates `[idle] screensaver_secs` (`0..=3600`, `0` disables).
    pub fn set_screensaver_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(3600);
        self.update_shell_config(|cfg| cfg.idle.screensaver_secs = clamped);
    }

    /// Updates `[idle] dim_percent` (`5..=80`%).
    pub fn set_dim_percent(&mut self, percent: u32) {
        let clamped = percent.clamp(5, 80);
        self.update_shell_config(|cfg| cfg.idle.dim_percent = clamped);
    }

    /// Updates `[idle] dpms_secs` (`0..=86400`, `0` disables).
    pub fn set_dpms_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(86_400);
        self.update_shell_config(|cfg| cfg.idle.dpms_secs = clamped);
    }

    /// Updates `[idle] lock_secs` (`0..=7200`, `0` disables).
    pub fn set_lock_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(7200);
        self.update_shell_config(|cfg| cfg.idle.lock_secs = clamped);
    }

    /// Updates `[idle] suspend_secs` (`0..=86400`, `0` disables).
    pub fn set_suspend_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(86_400);
        self.update_shell_config(|cfg| cfg.idle.suspend_secs = clamped);
    }

    /// Updates `[idle] suspend_on_battery_only`.
    pub fn set_suspend_on_battery_only(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.idle.suspend_on_battery_only = enabled);
    }

    /// Updates `[lock] lock_on_sleep`.
    pub fn set_lock_on_sleep(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.lock.lock_on_sleep = enabled);
    }

    /// Updates `[lock] lock_on_vt_return`.
    pub fn set_lock_on_vt_return(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.lock.lock_on_vt_return = enabled);
    }

    /// Updates `[lock] allow_media_keys`.
    pub fn set_allow_media_keys_on_lock(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.lock.allow_media_keys = enabled);
    }

    /// Updates `[lock] lid_close_action`.
    pub fn set_lid_close_action(&mut self, action: LidCloseAction) {
        self.update_shell_config(|cfg| cfg.lock.lid_close_action = action);
    }

    /// Updates `[lock] power_button_action`.
    pub fn set_power_button_action(&mut self, action: PowerButtonAction) {
        self.update_shell_config(|cfg| cfg.lock.power_button_action = action);
    }

    /// Updates `[general] editor` (blank collapses to `None` for automatic detection).
    pub fn set_preferred_editor(&mut self, editor: Option<String>) {
        let cleaned = editor
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let edit_text = cleaned.clone().unwrap_or_default();
        self.update_shell_config(|cfg| cfg.general.editor = cleaned);
        self.text_edits.insert(
            "system-preferred-editor".to_owned(),
            TextEdit::new(edit_text),
        );
    }

    // ── Page 8: About & Diagnostics ───────────────────────────────────────────

    /// Reloads compositor, shell, workflows, input, and theme across the desktop.
    pub fn reload_all(&mut self) {
        let report = self.host.reload_all_report();
        let summary = report.summary_message();
        if report.has_failures() {
            tracing::warn!(summary = %summary, "kylver-settings reload_all had failures");
            self.save_error = Some(summary);
            self.clear_status_banner();
        } else {
            self.save_error = None;
            self.set_status_banner(summary);
        }
        self.last_reload_report = Some(report);
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    /// Arms the selective `"Reset Defaults"` confirmation dialog on the About page.
    pub fn arm_reset_all(&mut self) {
        self.reset_selection = ResetSelection::default();
        self.confirm_reset_all = true;
    }

    /// Cancels the `"Reset Defaults"` confirmation dialog without resetting anything.
    pub fn cancel_reset_all(&mut self) {
        self.confirm_reset_all = false;
    }

    pub fn toggle_reset_group(&mut self, group: ResetGroup) {
        self.reset_selection.toggle(group);
    }

    pub fn set_reset_group(&mut self, group: ResetGroup, selected: bool) {
        self.reset_selection.set(group, selected);
    }

    /// Executes the selected reset only when [`Self::confirm_reset_all`] is armed and at least
    /// one group is checked.
    pub fn confirm_reset_all_defaults(&mut self) {
        if !self.confirm_reset_all {
            return;
        }
        let selection = self.reset_selection;
        if !selection.any_selected() {
            return;
        }
        self.confirm_reset_all = false;
        self.reset_selected_defaults(selection);
    }

    pub fn reset_selected_defaults(&mut self, selection: ResetSelection) {
        if !selection.any_selected() {
            return;
        }
        self.bar_widget_drag.cancel();
        self.confirm_reset_bar = false;
        if selection.shell && !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
        if selection.keybinds && !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        match self.host.reset_selected_defaults(selection) {
            Ok(backup_dir) => {
                let groups = selection.summary_labels().join(", ");
                let banner = match backup_dir {
                    Some(dir) => {
                        format!(
                            "Reset {groups} to defaults (backup saved to {})",
                            dir.display()
                        )
                    }
                    None => format!("Reset {groups} to defaults"),
                };
                self.save_error = None;
                self.set_status_banner(banner);
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings reset_selected_defaults failed");
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    /// Opens `target` in the resolved text editor and displays a status banner on success.
    pub fn open_in_editor(&mut self, target: &EditorTarget) {
        self.record_editor_result(self.host.open_in_editor(target));
    }

    /// Opens a theme `.toml` file in the resolved text editor, performing non-destructive
    /// copy-on-edit into the user's `themes/` directory whenever `source_path` resides outside it.
    pub fn open_theme_in_editor(&mut self, source_path: &Path) {
        let result = self.host.open_theme_in_editor(source_path);
        let opened = result.is_ok();
        self.record_editor_result(result);
        if opened {
            self.refresh_from_host();
        }
    }

    fn record_editor_result(&mut self, result: Result<String, String>) {
        match result {
            Ok(msg) => {
                self.save_error = None;
                self.set_status_banner(msg);
            }
            Err(err) => {
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    /// Resets defaults for `scope` (`Some("appearance" | "bar" | "bar_layout" | "launcher" |
    /// "notifications" | "keybinds")` or `None` for all).
    pub fn reset_defaults(&mut self, scope: Option<&str>) {
        self.bar_widget_drag.cancel();
        self.confirm_reset_bar = false;
        let guarded = match scope {
            Some("bar" | "bar_layout" | "launcher" | "notifications") => {
                self.guard_config_write(ConfigFileKind::Shell)
            }
            Some("keybinds") => self.guard_config_write(ConfigFileKind::Keybinds),
            None => {
                self.guard_config_write(ConfigFileKind::Shell)
                    && self.guard_config_write(ConfigFileKind::Keybinds)
            }
            _ => true,
        };
        if !guarded {
            return;
        }
        let banner = match scope {
            Some("bar_layout") => "Reset bar widget layout to defaults".to_owned(),
            other => format!("Reset {} settings to defaults", other.unwrap_or("all")),
        };
        self.record_host_result(self.host.reset_defaults(scope), Some(banner));
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    /// Refreshes [`Self::autostart_entries`] from [`Self::host`].
    pub fn refresh_autostart(&mut self) {
        self.autostart_entries = self.host.list_autostart();
        if let Some(id) = self.startup.remove_confirm_id.as_deref() {
            let still_user = self
                .autostart_entries
                .iter()
                .any(|e| e.id == id && e.source == AutostartSource::User);
            if !still_user {
                self.startup.remove_confirm_id = None;
            }
        }
    }

    pub fn refresh_startup_installed_apps(&mut self) {
        self.startup_app_picker
            .set_apps(self.host.list_installed_apps());
    }

    // ── Startup Apps & Launcher Command History Mutations ─────────────────────

    #[must_use]
    pub fn has_startup_draft(&self) -> bool {
        let non_empty = |key: &str, fallback: &str| {
            !self
                .draft_edits
                .get(key)
                .map_or(fallback, |ed| ed.text.as_str())
                .trim()
                .is_empty()
        };
        non_empty("startup-name", &self.startup.draft_name)
            || non_empty("startup-exec", &self.startup.draft_exec)
            || non_empty("startup-comment", &self.startup.draft_comment)
            || self.startup.draft_terminal
    }

    /// Expands the inline `"+ Add Startup App"` creation form, preserving any existing draft.
    pub fn open_startup_add_form(&mut self) {
        self.startup.add_open = true;
        if !self.has_startup_draft() {
            self.clear_startup_draft();
        }
        self.refresh_startup_installed_apps();
    }

    pub fn hide_startup_add_form(&mut self) {
        self.startup.add_open = false;
        self.startup_app_picker.close();
    }

    /// Closes the inline `"+ Add Startup App"` creation form and clears draft inputs.
    pub fn cancel_startup_add_form(&mut self) {
        self.startup.add_open = false;
        self.startup_app_picker.reset();
        self.clear_startup_draft();
    }

    pub fn arm_startup_remove(&mut self, id: &str) {
        let trimmed = id.trim();
        let is_user = self
            .autostart_entries
            .iter()
            .any(|e| e.id == trimmed && e.source == AutostartSource::User);
        self.startup.remove_confirm_id = is_user.then(|| trimmed.to_owned());
    }

    pub fn cancel_startup_remove(&mut self) {
        self.startup.remove_confirm_id = None;
    }

    pub fn confirm_startup_remove(&mut self, id: &str) {
        let trimmed = id.trim();
        let confirmed_user = self.startup.remove_confirm_id.as_deref() == Some(trimmed)
            && self
                .autostart_entries
                .iter()
                .any(|e| e.id == trimmed && e.source == AutostartSource::User);
        if !confirmed_user {
            return;
        }
        self.startup.remove_confirm_id = None;
        self.remove_autostart(trimmed);
    }

    pub(crate) fn clear_startup_draft_fallbacks(&mut self) {
        self.startup.draft_name.clear();
        self.startup.draft_exec.clear();
        self.startup.draft_comment.clear();
        self.startup.draft_terminal = false;
    }

    fn clear_startup_draft(&mut self) {
        self.clear_startup_draft_fallbacks();
        self.draft_edits.remove("startup-name");
        self.draft_edits.remove("startup-exec");
        self.draft_edits.remove("startup-comment");
    }

    /// Enables or disables XDG autostart application `id`.
    pub fn set_autostart_enabled(&mut self, id: &str, enabled: bool) {
        let res = self.host.set_autostart_enabled(id, enabled).map(|_| ());
        self.record_host_result(res, None);
        self.refresh_autostart();
    }

    /// Creates a new user-owned XDG autostart application from `spec`, closing the creation form
    /// and refreshing [`Self::autostart_entries`] on success. Returns `true` when created.
    pub fn create_autostart(&mut self, spec: &NewAutostartSpec) -> bool {
        match self.host.create_autostart(spec) {
            Ok(entry) => {
                self.save_error = None;
                self.set_status_banner(format!("Added startup app `{}`", entry.name));
                self.cancel_startup_add_form();
                self.refresh_autostart();
                true
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings create_autostart failed");
                self.save_error = Some(err);
                self.clear_status_banner();
                false
            }
        }
    }

    /// Deletes a user-owned XDG autostart application by `id`.
    pub fn remove_autostart(&mut self, id: &str) {
        let label = self
            .autostart_entries
            .iter()
            .find(|e| e.id == id)
            .map_or_else(|| id.to_owned(), |e| e.name.clone());
        if self.startup.remove_confirm_id.as_deref() == Some(id) {
            self.startup.remove_confirm_id = None;
        }
        self.record_host_result(
            self.host.remove_autostart(id),
            Some(format!("Removed startup app `{label}`")),
        );
        self.refresh_autostart();
    }

    /// Clears persisted `>` launcher command runner history.
    pub fn clear_command_history(&mut self) {
        self.record_host_result(
            self.host.clear_command_history(),
            Some("Cleared launcher command history".to_owned()),
        );
    }
}
