// SPDX-License-Identifier: MIT

//! HDR configuration state, sparse patch helpers, and per-window accordion mutations.

use kylver_protocol::ipc::{HdrPresetTarget, HdrSaveScope, WindowSummary};
use kylver_services::EditorTarget;
use kylver_tokens::hdr::{
    CaptureHdrPatch, HdrContentPatch, HdrPatchField, MatchPattern, OutputHdrConfig, OutputHdrPatch,
    SdrPatchField, SdrToHdrPatch, WindowHdrMatcher, WindowHdrRule,
};

use super::SettingsState;

#[path = "hdr_calibration.rs"]
mod calibration;

impl SettingsState {
    /// Refreshes [`Self::hdr`] from [`Self::host`] while preserving any open drawer selection.
    pub fn refresh_hdr(&mut self) {
        let wizard = self.hdr.calibration_wizard.clone();
        let mut calibration_status = std::mem::take(&mut self.hdr.calibration_status);
        self.hdr = self.host.load_hdr_settings();
        self.hdr.calibration_wizard = wizard;
        calibration_status.extend(std::mem::take(&mut self.hdr.calibration_status));
        self.hdr.calibration_status = calibration_status;
        if let Some(key) = self.selected_hdr_rule_id.as_deref()
            && let Some(win_id) = key.strip_prefix("win:").and_then(|s| s.parse::<u64>().ok())
            && let Ok(profile) = self.host.hdr_window_get(Some(win_id))
        {
            self.hdr.window_profiles.insert(win_id, profile);
        }
    }

    /// Returns the persisted [`OutputHdrConfig`] for `output`, falling back to defaults populated
    /// with `output` and its EDID serial string.
    #[must_use]
    pub fn hdr_output_config(&self, output: &str) -> OutputHdrConfig {
        if let Some(cfg) = self.hdr.outputs.get(output) {
            return cfg.clone();
        }
        let serial = self
            .displays
            .outputs
            .iter()
            .find(|o| o.name == output)
            .map(|o| o.serial.clone())
            .unwrap_or_default();
        OutputHdrConfig {
            name: output.to_owned(),
            serial,
            ..OutputHdrConfig::default()
        }
    }

    /// Applies a sparse [`OutputHdrPatch`] on `output` and refreshes HDR/display snapshots.
    pub fn update_hdr_output(&mut self, output: &str, patch: OutputHdrPatch) {
        if !self.guard_calibration_unlocked(Some(output)) {
            return;
        }
        let force_changed = patch.force_hdr_capable.is_some();
        let result = self.host.hdr_output_set(output, &patch);
        self.record_host_result(result, None);
        self.refresh_hdr();
        if force_changed {
            self.refresh_displays();
        }
    }

    /// Updates global `[defaults.sdr]` via compositor IPC.
    pub fn update_hdr_defaults_sdr(&mut self, patch: SdrToHdrPatch) {
        if !self.guard_calibration_unlocked(None) {
            return;
        }
        self.record_host_result(self.host.hdr_defaults_set(Some(&patch), None), None);
        self.refresh_hdr();
    }

    /// Updates global `[defaults.hdr]` via compositor IPC.
    pub fn update_hdr_defaults_hdr(&mut self, patch: HdrContentPatch) {
        if !self.guard_calibration_unlocked(None) {
            return;
        }
        self.record_host_result(self.host.hdr_defaults_set(None, Some(&patch)), None);
        self.refresh_hdr();
    }

    /// Updates `[capture]` HDR screenshot and recording/streaming configuration via IPC.
    pub fn update_hdr_capture(&mut self, patch: CaptureHdrPatch) {
        self.record_host_result(self.host.hdr_capture_set(&patch), None);
        self.refresh_hdr();
    }

    /// Applies built-in HDR preset `slug` onto `target`.
    pub fn apply_hdr_preset(&mut self, target: HdrPresetTarget, slug: &str) {
        let lock_output = match &target {
            HdrPresetTarget::Output { name } => Some(name.as_str()),
            HdrPresetTarget::Defaults | HdrPresetTarget::Window { .. } => None,
        };
        if !matches!(target, HdrPresetTarget::Window { .. })
            && !self.guard_calibration_unlocked(lock_output)
        {
            return;
        }
        self.record_host_result(self.host.hdr_preset_apply(&target, slug), None);
        self.refresh_hdr();
    }

    /// Inserts or updates a persisted [`WindowHdrRule`] via compositor IPC.
    pub fn upsert_hdr_rule(&mut self, rule: WindowHdrRule) {
        self.record_host_result(self.host.hdr_rule_upsert(&rule), None);
        self.refresh_hdr();
    }

    /// Enables or disables persisted window rule `id`.
    pub fn toggle_hdr_rule_enabled(&mut self, id: &str, enabled: bool) {
        let Some(mut rule) = self.hdr.window_rules.iter().find(|r| r.id == id).cloned() else {
            return;
        };
        rule.enabled = enabled;
        self.upsert_hdr_rule(rule);
    }

    /// Deletes persisted window rule `id`.
    pub fn delete_hdr_rule(&mut self, id: &str) {
        if self.selected_hdr_rule_id.as_deref() == Some(&format!("rule:{id}")) {
            self.selected_hdr_rule_id = None;
        }
        self.record_host_result(
            self.host.hdr_rule_delete(id),
            Some("Deleted HDR window profile".to_owned()),
        );
        self.refresh_hdr();
    }

    /// Clears a single SDR field from persisted window rule `rule_id`.
    pub fn clear_hdr_rule_sdr_field(&mut self, rule_id: &str, field: SdrPatchField) {
        let Some(mut rule) = self
            .hdr
            .window_rules
            .iter()
            .find(|r| r.id == rule_id)
            .cloned()
        else {
            return;
        };
        rule.sdr.unset_field(field);
        self.upsert_hdr_rule(rule);
    }

    /// Clears a single native HDR field from persisted window rule `rule_id`.
    pub fn clear_hdr_rule_hdr_field(&mut self, rule_id: &str, field: HdrPatchField) {
        let Some(mut rule) = self
            .hdr
            .window_rules
            .iter()
            .find(|r| r.id == rule_id)
            .cloned()
        else {
            return;
        };
        rule.hdr.unset_field(field);
        self.upsert_hdr_rule(rule);
    }

    /// Applies a sparse live session override onto `window_id`.
    pub fn update_hdr_window_override(
        &mut self,
        window_id: u64,
        sdr: Option<SdrToHdrPatch>,
        hdr: Option<HdrContentPatch>,
    ) {
        let result = self
            .host
            .hdr_window_set(Some(window_id), sdr.as_ref(), hdr.as_ref());
        self.record_host_result(result, None);
        self.refresh_hdr();
        if self.selected_hdr_rule_id.as_deref() != Some(&format!("win:{window_id}"))
            && let Ok(profile) = self.host.hdr_window_get(Some(window_id))
        {
            self.hdr.window_profiles.insert(window_id, profile);
        }
    }

    /// Clears a single SDR field on live session window `window_id` using `clear_fields`.
    pub fn clear_hdr_window_sdr_field(&mut self, window_id: u64, field: SdrPatchField) {
        self.update_hdr_window_override(
            window_id,
            Some(SdrToHdrPatch {
                clear_fields: vec![field],
                ..SdrToHdrPatch::default()
            }),
            None,
        );
    }

    /// Clears a single native HDR field on live session window `window_id` using `clear_fields`.
    pub fn clear_hdr_window_hdr_field(&mut self, window_id: u64, field: HdrPatchField) {
        self.update_hdr_window_override(
            window_id,
            None,
            Some(HdrContentPatch {
                clear_fields: vec![field],
                ..HdrContentPatch::default()
            }),
        );
    }

    /// Persists a live session window's HDR overrides as an `app` or `window` rule in `hdr.toml`.
    pub fn save_hdr_window(
        &mut self,
        window_id: u64,
        scope: HdrSaveScope,
        label: Option<String>,
        output_scoped: bool,
    ) {
        let result =
            self.host
                .hdr_window_save(Some(window_id), scope, label.as_deref(), output_scoped);
        self.record_host_result(result, Some("Saved HDR window profile".to_owned()));
        self.refresh_hdr();
    }

    /// Resets a live window's session override (and optionally deletes its saved rule).
    pub fn reset_hdr_window(&mut self, window_id: u64, delete_saved: bool) {
        self.record_host_result(
            self.host.hdr_window_reset(Some(window_id), delete_saved),
            Some("Reset HDR window override".to_owned()),
        );
        self.refresh_hdr();
    }

    /// Expands or collapses a row in the per-window HDR accordion (`rule:<id>` or `win:<id>`).
    pub fn toggle_hdr_accordion_row(&mut self, row_key: &str) {
        if self.selected_hdr_rule_id.as_deref() == Some(row_key) {
            self.selected_hdr_rule_id = None;
            return;
        }
        self.selected_hdr_rule_id = Some(row_key.to_owned());
        if let Some(win_id) = row_key
            .strip_prefix("win:")
            .and_then(|s| s.parse::<u64>().ok())
            && let Ok(profile) = self.host.hdr_window_get(Some(win_id))
        {
            self.hdr.window_profiles.insert(win_id, profile);
        }
    }

    /// Creates a new persisted HDR profile targeting open window `win`.
    pub fn add_hdr_profile_from_window(&mut self, win: &WindowSummary, output_scoped: bool) {
        let base_app = if win.app_id.trim().is_empty() {
            "*"
        } else {
            win.app_id.trim()
        };
        let app_id = if base_app == "*" {
            MatchPattern::Glob("*".to_owned())
        } else {
            MatchPattern::Exact(base_app.to_owned())
        };
        let slug = sanitize_rule_slug(base_app);
        let id = unique_rule_id(&self.hdr.window_rules, &slug);
        let (output_name, output_serial) = if output_scoped && !win.output_name.trim().is_empty() {
            let serial = self
                .displays
                .outputs
                .iter()
                .find(|o| o.name == win.output_name)
                .map(|o| o.serial.clone())
                .filter(|s| !s.trim().is_empty());
            (Some(win.output_name.clone()), serial)
        } else {
            (None, None)
        };
        let label = if win.title.trim().is_empty() {
            base_app.to_owned()
        } else {
            win.title.trim().to_owned()
        };
        let rule = WindowHdrRule {
            id: id.clone(),
            label,
            enabled: true,
            matcher: WindowHdrMatcher {
                app_id,
                title: None,
                output_name,
                output_serial,
            },
            sdr: SdrToHdrPatch::default(),
            hdr: HdrContentPatch::default(),
            session_gen: 0,
        };
        self.hdr_add_profile_open = false;
        self.selected_hdr_rule_id = Some(format!("rule:{id}"));
        self.upsert_hdr_rule(rule);
    }

    pub fn toggle_hdr_add_profile(&mut self) {
        self.hdr_add_profile_open = !self.hdr_add_profile_open;
        if self.hdr_add_profile_open {
            self.hdr_installed_apps = self.host.list_installed_apps();
        }
    }

    /// Creates a new persisted HDR profile from the inline custom-matcher draft fields.
    pub fn add_custom_hdr_profile(&mut self) {
        let raw_app = self
            .draft_edits
            .get("hdr-draft-app-id")
            .map_or("", |e| e.text.as_str())
            .trim()
            .to_owned();
        if raw_app.is_empty() {
            self.save_error =
                Some("Enter an app ID or glob pattern for the HDR profile".to_owned());
            return;
        }
        let app_id = if raw_app.contains('*') || raw_app.contains('?') {
            MatchPattern::Glob(raw_app.clone())
        } else {
            MatchPattern::Exact(raw_app.clone())
        };
        let raw_title = self
            .draft_edits
            .get("hdr-draft-title")
            .map_or("", |e| e.text.as_str())
            .trim()
            .to_owned();
        let raw_label = self
            .draft_edits
            .get("hdr-draft-label")
            .map_or("", |e| e.text.as_str())
            .trim()
            .to_owned();
        let title = (!raw_title.is_empty()).then(|| {
            if raw_title.contains('*') || raw_title.contains('?') {
                MatchPattern::Glob(raw_title.clone())
            } else {
                MatchPattern::Exact(raw_title.clone())
            }
        });
        let label = if raw_label.is_empty() {
            raw_app.clone()
        } else {
            raw_label
        };
        let (output_name, output_serial) = if self.hdr_draft_output_scoped {
            let conn = self.selected_display_connector.clone();
            let serial = conn.as_deref().and_then(|name| {
                self.displays
                    .outputs
                    .iter()
                    .find(|o| o.name == name)
                    .map(|o| o.serial.clone())
                    .filter(|s| !s.trim().is_empty())
            });
            (conn, serial)
        } else {
            (None, None)
        };
        let id = unique_rule_id(&self.hdr.window_rules, &sanitize_rule_slug(&raw_app));
        let rule = WindowHdrRule {
            id: id.clone(),
            label,
            enabled: true,
            matcher: WindowHdrMatcher {
                app_id,
                title,
                output_name,
                output_serial,
            },
            sdr: SdrToHdrPatch::default(),
            hdr: HdrContentPatch::default(),
            session_gen: 0,
        };
        self.draft_edits.remove("hdr-draft-app-id");
        self.draft_edits.remove("hdr-draft-title");
        self.draft_edits.remove("hdr-draft-label");
        self.hdr_draft_output_scoped = false;
        self.hdr_add_profile_open = false;
        self.selected_hdr_rule_id = Some(format!("rule:{id}"));
        self.upsert_hdr_rule(rule);
    }

    /// Prefills the custom HDR window profile draft inputs from an installed desktop application.
    pub fn prefill_hdr_draft(&mut self, app_id: &str, label: &str) {
        self.draft_edits
            .entry("hdr-draft-app-id".to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text(app_id.trim());
        self.draft_edits
            .entry("hdr-draft-label".to_owned())
            .or_insert_with(|| rune::TextEdit::new(""))
            .replace_text(label.trim());
    }

    /// Opens `~/.config/kylver/hdr.toml` in the resolved native text editor.
    pub fn open_hdr_config_in_editor(&mut self) {
        let path = self.diagnostics.hdr_config_path.clone();
        self.open_in_editor(&EditorTarget::File(path));
    }

    /// Reloads `hdr.toml` on the compositor and refreshes local HDR state.
    pub fn reload_hdr_config(&mut self) {
        if !self.guard_calibration_unlocked(None) {
            return;
        }
        self.record_host_result(
            self.host.hdr_reload(),
            Some("Reloaded HDR configuration".to_owned()),
        );
        self.refresh_hdr();
    }
}

fn sanitize_rule_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "rule".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn unique_rule_id(existing: &[WindowHdrRule], base: &str) -> String {
    if !existing.iter().any(|r| r.id == base) {
        return base.to_owned();
    }
    for idx in 2_u32.. {
        let candidate = format!("{base}-{idx}");
        if !existing.iter().any(|r| r.id == candidate) {
            return candidate;
        }
    }
    format!("{base}-new")
}
