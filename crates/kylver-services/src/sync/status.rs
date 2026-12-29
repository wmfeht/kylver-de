// SPDX-License-Identifier: MIT

use kylver_luau::{ManifestSource, SettingFieldSchema, SyncCategory, SyncDefaultMode, SyncPlugin};
use kylver_protocol::ipc::{
    SyncStatusSnapshot, SyncTargetMode, SyncTargetState, SyncTargetSummary,
};
use kylver_tokens::ThemeTone;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::{
    SyncConfig, SyncLedger, SyncService, TargetLedgerEntry, detect_target, resolve_mode_and_active,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncPluginDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub category: SyncCategory,
    pub description: String,
    pub default_mode: SyncDefaultMode,
    pub source: ManifestSource,
    pub plugin_dir: PathBuf,
    pub entry_path: PathBuf,
    pub mode: SyncTargetMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_override: Option<ThemeTone>,
    pub effective_tone: ThemeTone,
    pub detected: bool,
    pub active: bool,
    pub status: SyncTargetState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub conflict_paths: Vec<String>,
    pub owned_file_count: usize,
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    #[serde(default)]
    pub user_settings: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub resolved_settings: serde_json::Map<String, serde_json::Value>,
    pub uses_commands: bool,
    pub trusted_for_commands: bool,
}

struct StatusInputs {
    config: SyncConfig,
    default_tone: ThemeTone,
    ledger: SyncLedger,
    plugins: Vec<SyncPlugin>,
}

impl SyncService {
    fn status_inputs(&self) -> StatusInputs {
        self.try_reload_ledger();
        let state = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        StatusInputs {
            config: state.config.clone(),
            default_tone: state.default_tone,
            ledger: state.ledger.clone(),
            plugins: state.plugins.values().cloned().collect(),
        }
    }

    #[must_use]
    pub fn status_snapshot(&self) -> SyncStatusSnapshot {
        let inputs = self.status_inputs();
        let targets = inputs
            .plugins
            .iter()
            .map(|plugin| self.target_summary(plugin, &inputs))
            .collect();
        SyncStatusSnapshot {
            enabled: inputs.config.enabled,
            auto_sync_on_change: inputs.config.auto_sync_on_change,
            global_tone: inputs.default_tone,
            last_context_hash: inputs.ledger.last_context_hash,
            targets,
        }
    }

    fn target_summary(&self, plugin: &SyncPlugin, inputs: &StatusInputs) -> SyncTargetSummary {
        let id = &plugin.manifest().id;
        let user_cfg = inputs.config.targets.get(id);
        let detected = detect_target(
            &plugin.manifest().detect,
            self.inner.detector.as_ref(),
            &self.inner.xdg,
        );
        let (mode, active) = resolve_mode_and_active(
            plugin.manifest().default_mode,
            user_cfg.and_then(|u| u.mode),
            detected,
        );
        let tone_override = user_cfg.and_then(|u| u.tone);
        let effective_tone = tone_override.unwrap_or(inputs.default_tone);
        let ledger_entry = inputs.ledger.targets.get(id);
        let status = effective_target_status(mode, detected, ledger_entry);

        SyncTargetSummary {
            id: id.clone(),
            name: plugin.manifest().name.clone(),
            category: plugin.manifest().category.as_str().to_owned(),
            source: manifest_source_str(plugin.source()).to_owned(),
            mode,
            tone_override,
            effective_tone,
            detected,
            active,
            status,
            last_run_unix: ledger_entry.and_then(|e| e.last_run_unix),
            last_error: ledger_entry.and_then(|e| e.last_error.clone()),
            conflict_paths: ledger_entry
                .map(|e| e.conflict_paths.clone())
                .unwrap_or_default(),
            owned_file_count: ledger_entry.map_or(0, |e| e.owned_files.len()),
        }
    }

    #[must_use]
    pub fn plugin_descriptors(&self) -> Vec<SyncPluginDescriptor> {
        let inputs = self.status_inputs();
        inputs
            .plugins
            .iter()
            .map(|plugin| {
                let summary = self.target_summary(plugin, &inputs);
                let manifest = plugin.manifest();
                let id = &manifest.id;
                let user_cfg = inputs.config.targets.get(id);
                let user_settings = user_cfg.map(|u| u.settings.clone()).unwrap_or_default();
                let resolved_settings = manifest.resolve_settings(&user_settings);
                let uses_commands = !manifest.permissions.commands.is_empty()
                    || !manifest.permissions.dbus.is_empty();
                let trusted_for_commands = plugin.source() == ManifestSource::Bundled
                    || inputs.config.is_trusted_exec_target(id);

                SyncPluginDescriptor {
                    id: summary.id,
                    name: summary.name,
                    version: manifest.version.clone(),
                    category: manifest.category,
                    description: manifest.description.clone(),
                    default_mode: manifest.default_mode,
                    source: plugin.source(),
                    plugin_dir: plugin.plugin_dir().to_path_buf(),
                    entry_path: manifest.entry_path(plugin.plugin_dir()),
                    mode: summary.mode,
                    tone_override: summary.tone_override,
                    effective_tone: summary.effective_tone,
                    detected: summary.detected,
                    active: summary.active,
                    status: summary.status,
                    last_run_unix: summary.last_run_unix,
                    last_error: summary.last_error,
                    conflict_paths: summary.conflict_paths,
                    owned_file_count: summary.owned_file_count,
                    defaults: manifest.defaults.clone(),
                    settings_schema: manifest.settings_schema.clone(),
                    user_settings,
                    resolved_settings,
                    uses_commands,
                    trusted_for_commands,
                }
            })
            .collect()
    }
}

fn effective_target_status(
    mode: SyncTargetMode,
    detected: bool,
    ledger: Option<&TargetLedgerEntry>,
) -> SyncTargetState {
    match mode {
        SyncTargetMode::Disabled => SyncTargetState::Disabled,
        SyncTargetMode::Auto if !detected => SyncTargetState::NotDetected,
        SyncTargetMode::Auto | SyncTargetMode::Enabled => {
            ledger.map_or(SyncTargetState::NeverRun, |e| e.last_status)
        }
    }
}

const fn manifest_source_str(source: ManifestSource) -> &'static str {
    match source {
        ManifestSource::Bundled => "bundled",
        ManifestSource::User => "user",
    }
}
