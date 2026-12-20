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

/// Rich descriptor for a discovered external sync plugin combining manifest metadata, RuneShell
/// `settings_schema`, resolved settings, detection status, and ledger state (used by
/// `kylver-settings`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncPluginDescriptor {
    /// Unique reverse-DNS target plugin identifier (e.g. `"kylver.kitty"`).
    pub id: String,
    /// Human-readable display name (e.g. `"Kitty Terminal"`).
    pub name: String,
    /// Plugin semantic version string.
    pub version: String,
    /// Logical category grouping (`toolkit`, `terminal`, `editor`, `cli`, `browser`, `desktop`).
    pub category: SyncCategory,
    /// Short summary of what this sync target updates.
    pub description: String,
    /// Manifest default activation mode (`auto`, `opt-in`, `always`).
    pub default_mode: SyncDefaultMode,
    /// Origin layer (`bundled` or `user`).
    pub source: ManifestSource,
    /// Directory containing this plugin's `manifest.toml` and reducer.
    pub plugin_dir: PathBuf,
    /// Full path to this plugin's entry `.luau` reducer script.
    pub entry_path: PathBuf,
    /// Effective configured activation mode (`auto`, `enabled`, `disabled`).
    pub mode: SyncTargetMode,
    /// Optional per-target [`ThemeTone`] override (`None` inherits global tone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone_override: Option<ThemeTone>,
    /// Resolved [`ThemeTone`] applied when evaluating this target.
    pub effective_tone: ThemeTone,
    /// Whether host application detection rules matched.
    pub detected: bool,
    /// Whether this target is effectively active.
    pub active: bool,
    /// Current status pill state (`ok`, `skipped`, `conflict`, `error`, `not-detected`,
    /// `disabled`, `never-run`).
    pub status: SyncTargetState,
    /// Unix epoch timestamp in seconds of the most recent sync run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    /// Most recent error message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Filesystem paths currently paused due to manual user edits.
    #[serde(default)]
    pub conflict_paths: Vec<String>,
    /// Number of Kylver-owned files currently tracked in the state ledger.
    pub owned_file_count: usize,
    /// Manifest default setting values (`[defaults]`).
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    /// Manifest declarative settings schema (`[[settings_schema]]`).
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    /// Raw user setting overrides stored in `sync.toml`.
    #[serde(default)]
    pub user_settings: serde_json::Map<String, serde_json::Value>,
    /// Validated & clamped effective settings (`defaults` + `user_settings` via `settings_schema`).
    #[serde(default)]
    pub resolved_settings: serde_json::Map<String, serde_json::Value>,
    /// Whether this plugin declares any `permissions.commands` reload rules.
    pub uses_commands: bool,
    /// Whether this plugin is trusted to execute its declared `permissions.commands`.
    pub trusted_for_commands: bool,
}

impl SyncService {
    fn status_inputs(&self) -> (SyncConfig, SyncLedger, Vec<SyncPlugin>) {
        self.try_reload_ledger();
        let state = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            state.config.clone(),
            state.ledger.clone(),
            state.plugins.values().cloned().collect::<Vec<_>>(),
        )
    }

    /// Returns a wire-ready [`SyncStatusSnapshot`] summarizing global sync settings, context hash,
    /// and every discovered sync target.
    #[must_use]
    pub fn status_snapshot(&self) -> SyncStatusSnapshot {
        let (config, ledger, plugins) = self.status_inputs();
        let targets = plugins
            .iter()
            .map(|plugin| self.target_summary(plugin, &config, &ledger))
            .collect();
        SyncStatusSnapshot {
            enabled: config.enabled,
            auto_sync_on_change: config.auto_sync_on_change,
            global_tone: config.tone,
            last_context_hash: ledger.last_context_hash,
            targets,
        }
    }

    fn target_summary(
        &self,
        plugin: &SyncPlugin,
        config: &SyncConfig,
        ledger: &SyncLedger,
    ) -> SyncTargetSummary {
        let id = &plugin.manifest().id;
        let user_cfg = config.targets.get(id);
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
        let effective_tone = tone_override.unwrap_or(config.tone);
        let ledger_entry = ledger.targets.get(id);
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

    /// Returns rich [`SyncPluginDescriptor`] entries for every discovered sync plugin, including
    /// `settings_schema`, `defaults`, resolved user settings, paths, tone, and ledger state.
    #[must_use]
    pub fn plugin_descriptors(&self) -> Vec<SyncPluginDescriptor> {
        let (config, ledger, plugins) = self.status_inputs();
        plugins
            .iter()
            .map(|plugin| {
                let summary = self.target_summary(plugin, &config, &ledger);
                let manifest = plugin.manifest();
                let id = &manifest.id;
                let user_cfg = config.targets.get(id);
                let user_settings = user_cfg.map(|u| u.settings.clone()).unwrap_or_default();
                let resolved_settings = manifest.resolve_settings(&user_settings);
                let uses_commands = !manifest.permissions.commands.is_empty()
                    || !manifest.permissions.dbus.is_empty();
                let trusted_for_commands =
                    plugin.source() == ManifestSource::Bundled || config.is_trusted_exec_target(id);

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
