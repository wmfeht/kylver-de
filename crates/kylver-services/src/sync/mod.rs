//! External theme & settings sync service (`kylver-sync`).
//!
//! Coordinates layered discovery of sandboxed `.luau` sync plugins (`manifest.toml`, `sync.luau`,
//! and `templates/*`), host target detection, Strata-style [`ThemeTone`] token transforms,
//! manifest- and execution-time filesystem sandboxing, non-destructive structured patchers
//! (`managed_block`, JSON/JSONC, `toml_edit`, INI), SHA-256 content-hashed ledger & backups,
//! zero-shell reload hooks, dry-run unified diff previews, and clean target revert.

pub mod config;
pub mod detect;
pub mod ledger;
pub mod patchers;
pub mod reload;
pub mod sandbox;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use kylver_luau::{
    ManifestSource, ReloadAction, SettingFieldKind, SettingFieldSchema, SyncCategory,
    SyncContextInput, SyncDefaultMode, SyncOp, SyncPathsInput, SyncPlan, SyncPlugin,
    classify_sync_dir_source, discover_sync_plugins_with_sources,
};
use kylver_protocol::ipc::{
    SyncCommand, SyncFileDiff, SyncPreviewReport, SyncRunReport, SyncStatusSnapshot,
    SyncTargetMode, SyncTargetPreview, SyncTargetRunOutcome, SyncTargetState, SyncTargetSummary,
    SyncToneOverride,
};
use kylver_tokens::{
    DEFAULT_PRESET_NAME, InputConfig, SemanticTokens, ThemeSnapshot, ThemeTone, XdgEnv,
};
use serde::{Deserialize, Serialize};

use crate::ServiceError;

pub use config::{
    DEFAULT_SYNC_DEBOUNCE_MS, MAX_SYNC_DEBOUNCE_MS, MIN_SYNC_DEBOUNCE_MS, SyncConfig,
    TargetUserConfig, default_sync_config_path, sync_config_path_with_env,
};
pub use detect::{DetectEnv, HostDetectEnv, MockDetectEnv, SYSTEM_FLATPAK_APP_DIR, detect_target};
pub use ledger::{
    OwnedFileRecord, SYNC_LEDGER_SCHEMA_VERSION, SyncLedger, TargetLedgerEntry,
    create_first_touch_backup, sanitize_target_dir_name, sha256_hex, sync_backups_dir_with_env,
    sync_ledger_path_with_env,
};
pub use patchers::{
    apply_ini_merge, apply_json_merge, apply_managed_block, apply_toml_merge,
    strip_jsonc_comments_and_trailing_commas, strip_managed_block, unified_diff,
};
pub use reload::{
    HostReloadRunner, MAX_RELOAD_PIPE_BYTES, MockReloadRunner, RELOAD_COMMAND_TIMEOUT,
    RecordedDbusCall, ReloadRunner, find_matching_pids_in, find_matching_pids_with_uids_in,
    format_gsettings_value, gsettings_values_equal, parse_proc_status_real_uid,
    parse_proc_status_uids,
};
pub use sandbox::{
    MAX_SYNC_READ_BYTES, MAX_SYNC_READ_FILES_PER_PATTERN, MAX_SYNC_TARGET_READ_BYTES,
    expand_sync_path, read_allowed_sync_files, read_regular_file_bounded,
    read_regular_file_bounded_optional, resolve_safe_symlink_destination, verify_safe_write_target,
};

const DEFAULT_SYNC_FILE_MODE: u32 = 0o644;

/// Canonical desktop state inputs used to construct per-target [`SyncContextInput`] instances.
#[derive(Clone, Debug)]
pub struct SyncRuntimeInputs {
    /// Unshifted base semantic tokens from the active committed theme.
    pub tokens: SemanticTokens,
    /// Active theme slug (e.g. `"kylver"`, `"tokyo-night"`).
    pub theme_slug: String,
    /// Active input & cursor configuration (`input.toml`).
    pub input: InputConfig,
    /// Optional freedesktop icon theme name (`ctx.appearance.icon_theme`).
    pub icon_theme: Option<String>,
    /// Logical font DPI (typically `96.0`).
    pub font_dpi: f64,
}

impl Default for SyncRuntimeInputs {
    fn default() -> Self {
        Self {
            tokens: SemanticTokens::default(),
            theme_slug: DEFAULT_PRESET_NAME.to_owned(),
            input: InputConfig::default(),
            icon_theme: None,
            font_dpi: 96.0,
        }
    }
}

impl SyncRuntimeInputs {
    /// Constructs [`SyncRuntimeInputs`] from a [`ThemeSnapshot`] and [`InputConfig`].
    #[must_use]
    pub fn from_theme_and_input(theme: &ThemeSnapshot, input: InputConfig) -> Self {
        Self {
            tokens: theme.tokens.clone(),
            theme_slug: theme.active_preset.clone(),
            input,
            icon_theme: None,
            font_dpi: 96.0,
        }
    }

    /// Builds a [`SyncContextInput`] applying `tone` to [`Self::tokens`], populating XDG paths,
    /// preloaded read files, and per-target user setting overrides.
    #[must_use]
    pub fn to_context_input(
        &self,
        tone: ThemeTone,
        xdg: &XdgEnv,
        files: BTreeMap<String, String>,
        settings: serde_json::Map<String, serde_json::Value>,
    ) -> SyncContextInput {
        let paths = sync_paths_from_xdg(xdg);
        let mut ctx = SyncContextInput::from_tokens(self.tokens.clone(), tone, &self.input, paths);
        if !self.theme_slug.trim().is_empty() {
            ctx.theme_slug = self.theme_slug.clone();
        }
        ctx.appearance.icon_theme = self.icon_theme.clone();
        ctx.appearance.font_dpi = self.font_dpi;
        ctx.files = files;
        ctx.settings = settings;
        ctx
    }

    /// Computes a deterministic SHA-256 content digest representing these inputs plus `global_tone`.
    #[must_use]
    pub fn context_hash(&self, global_tone: ThemeTone) -> String {
        let payload = serde_json::json!({
            "tokens": &self.tokens,
            "theme_slug": &self.theme_slug,
            "input": &self.input,
            "icon_theme": &self.icon_theme,
            "font_dpi": self.font_dpi,
            "global_tone": global_tone,
        });
        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
        format!("sha256:{}", sha256_hex(&bytes))
    }
}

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

#[derive(Debug, Default)]
struct SyncInnerState {
    config: SyncConfig,
    ledger: SyncLedger,
    plugins: BTreeMap<String, SyncPlugin>,
    load_errors: Vec<(PathBuf, String)>,
}

struct SyncServiceInner {
    xdg: XdgEnv,
    sync_dirs: Vec<(PathBuf, ManifestSource)>,
    config_path: Option<PathBuf>,
    ledger_path: Option<PathBuf>,
    backups_dir: Option<PathBuf>,
    detector: Arc<dyn DetectEnv>,
    reloader: Arc<dyn ReloadRunner>,
    exec_lock: Mutex<()>,
    config_lock: Mutex<()>,
    state: RwLock<SyncInnerState>,
    offline: bool,
}

/// Thread-safe external theme & settings sync service hosted by [`crate::ServiceHub`].
#[derive(Clone)]
pub struct SyncService {
    inner: Arc<SyncServiceInner>,
}

impl std::fmt::Debug for SyncService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncService")
            .field("offline", &self.inner.offline)
            .field("config_path", &self.inner.config_path)
            .field("ledger_path", &self.inner.ledger_path)
            .field("sync_dirs", &self.inner.sync_dirs)
            .finish()
    }
}

impl SyncService {
    /// Creates a live [`SyncService`] rooted in `xdg` and discovering sync plugins across
    /// ascending-precedence `sync_dirs` using [`HostDetectEnv`] and [`HostReloadRunner`].
    #[must_use]
    pub fn new(xdg: XdgEnv, sync_dirs: Vec<PathBuf>) -> Self {
        let tagged: Vec<(PathBuf, ManifestSource)> = sync_dirs
            .iter()
            .map(|dir| (dir.clone(), classify_sync_dir_source(dir, &xdg)))
            .collect();
        let config_path = sync_config_path_with_env(&xdg);
        let ledger_path = sync_ledger_path_with_env(&xdg);
        let backups_dir = sync_backups_dir_with_env(&xdg);
        let detector = Arc::new(HostDetectEnv::from_env(&xdg));
        let reloader = Arc::new(HostReloadRunner::new());
        Self::with_env_and_runners(
            xdg,
            tagged,
            config_path,
            ledger_path,
            backups_dir,
            detector,
            reloader,
        )
    }

    /// Creates a [`SyncService`] with injectable [`DetectEnv`], [`ReloadRunner`], explicit
    /// source-tagged plugin roots, and explicit config/ledger/backup paths (ideal for deterministic
    /// `TempDir` integration tests).
    #[must_use]
    pub fn with_env_and_runners(
        xdg: XdgEnv,
        sync_dirs: Vec<(PathBuf, ManifestSource)>,
        config_path: Option<PathBuf>,
        ledger_path: Option<PathBuf>,
        backups_dir: Option<PathBuf>,
        detector: Arc<dyn DetectEnv>,
        reloader: Arc<dyn ReloadRunner>,
    ) -> Self {
        let config = config_path
            .as_deref()
            .map(|path| match SyncConfig::load_from_path(path) {
                Ok(cfg) => cfg,
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to load sync.toml; using defaults"
                    );
                    SyncConfig::default()
                }
            })
            .unwrap_or_default();

        let ledger = ledger_path
            .as_deref()
            .map(|path| match SyncLedger::load_from_path(path) {
                Ok(led) => led,
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to load sync-state.json; starting with empty ledger"
                    );
                    SyncLedger::default()
                }
            })
            .unwrap_or_default();

        let (plugins, load_errors) = load_plugins_map(&sync_dirs);

        Self {
            inner: Arc::new(SyncServiceInner {
                xdg,
                sync_dirs,
                config_path,
                ledger_path,
                backups_dir,
                detector,
                reloader,
                exec_lock: Mutex::new(()),
                config_lock: Mutex::new(()),
                state: RwLock::new(SyncInnerState {
                    config,
                    ledger,
                    plugins,
                    load_errors,
                }),
                offline: false,
            }),
        }
    }

    /// Creates an isolated offline [`SyncService`] that never reads or writes the host filesystem
    /// or signals host processes.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(SyncServiceInner {
                xdg: XdgEnv::default(),
                sync_dirs: Vec::new(),
                config_path: None,
                ledger_path: None,
                backups_dir: None,
                detector: Arc::new(MockDetectEnv::default()),
                reloader: Arc::new(MockReloadRunner::new()),
                exec_lock: Mutex::new(()),
                config_lock: Mutex::new(()),
                state: RwLock::new(SyncInnerState::default()),
                offline: true,
            }),
        }
    }

    /// Returns `true` when constructed in isolated [`Self::offline`] mode.
    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.inner.offline
    }

    /// Returns a cloned snapshot of the active [`SyncConfig`].
    #[must_use]
    pub fn config(&self) -> SyncConfig {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    /// Returns the configured `sync.toml` path and watched sync plugin directories.
    #[must_use]
    pub fn watched_paths(&self) -> (Option<PathBuf>, Vec<PathBuf>) {
        (
            self.inner.config_path.clone(),
            self.inner
                .sync_dirs
                .iter()
                .map(|(dir, _)| dir.clone())
                .collect(),
        )
    }

    /// Returns plugin load errors captured during the most recent discovery pass.
    #[must_use]
    pub fn load_errors(&self) -> Vec<(PathBuf, String)> {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .load_errors
            .clone()
    }

    /// Re-discovers sync manifests, reducers, and templates from the configured layered
    /// directories.
    pub fn reload_plugins(&self) {
        if self.inner.offline {
            return;
        }
        let (plugins, load_errors) = load_plugins_map(&self.inner.sync_dirs);
        let mut state = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.plugins = plugins;
        state.load_errors = load_errors;
    }

    /// Reloads `sync-state.json` from disk into memory when a ledger path is configured and the
    /// ledger file exists on disk.
    ///
    /// Safe to call across processes (for example between `kylver-shell-core`, `kylver-settings`,
    /// and `kylverctl`): serialized under `exec_lock` and never holds the in-memory `RwLock`
    /// across disk I/O. No-op in offline mode or before `sync-state.json` has been created.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if an existing `sync-state.json` cannot be read or parsed.
    pub fn reload_ledger(&self) -> Result<(), ServiceError> {
        let _exec_guard = self
            .inner
            .exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.reload_ledger_from_disk()
    }

    fn reload_ledger_from_disk(&self) -> Result<(), ServiceError> {
        if self.inner.offline {
            return Ok(());
        }
        let Some(path) = self.inner.ledger_path.as_deref() else {
            return Ok(());
        };
        if !path.is_file() {
            return Ok(());
        }
        let loaded = SyncLedger::load_from_path(path)?;
        self.inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger = loaded;
        Ok(())
    }

    fn try_reload_ledger(&self) {
        let _exec_guard = match self.inner.exec_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if let Err(err) = self.reload_ledger_from_disk() {
            tracing::warn!(error = %err, "failed to refresh sync ledger from disk");
        }
    }

    /// Reloads `sync.toml` and `sync-state.json` from disk when configured.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if an existing `sync.toml` or `sync-state.json` cannot be read or
    /// parsed.
    pub fn reload_config(&self) -> Result<SyncConfig, ServiceError> {
        let loaded = {
            let _cfg_guard = self
                .inner
                .config_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(path) = self.inner.config_path.as_deref() {
                let loaded = SyncConfig::load_from_path(path)?;
                let mut state = self
                    .inner
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.config = loaded.clone();
                loaded
            } else {
                self.config()
            }
        };
        self.reload_ledger()?;
        Ok(loaded)
    }

    /// Returns a wire-ready [`SyncStatusSnapshot`] summarizing global sync settings, context hash,
    /// and every discovered sync target.
    #[must_use]
    pub fn status_snapshot(&self) -> SyncStatusSnapshot {
        self.try_reload_ledger();
        let (config, ledger, plugins) = {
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
        };

        let targets = plugins
            .iter()
            .map(|plugin| {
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
            })
            .collect();

        SyncStatusSnapshot {
            enabled: config.enabled,
            auto_sync_on_change: config.auto_sync_on_change,
            global_tone: config.tone,
            last_context_hash: ledger.last_context_hash,
            targets,
        }
    }

    /// Returns rich [`SyncPluginDescriptor`] entries for every discovered sync plugin, including
    /// `settings_schema`, `defaults`, resolved user settings, paths, tone, and ledger state.
    #[must_use]
    pub fn plugin_descriptors(&self) -> Vec<SyncPluginDescriptor> {
        self.try_reload_ledger();
        let (config, ledger, plugins) = {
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
        };

        plugins
            .iter()
            .map(|plugin| {
                let manifest = plugin.manifest();
                let id = &manifest.id;
                let user_cfg = config.targets.get(id);
                let detected = detect_target(
                    &manifest.detect,
                    self.inner.detector.as_ref(),
                    &self.inner.xdg,
                );
                let (mode, active) = resolve_mode_and_active(
                    manifest.default_mode,
                    user_cfg.and_then(|u| u.mode),
                    detected,
                );
                let tone_override = user_cfg.and_then(|u| u.tone);
                let effective_tone = tone_override.unwrap_or(config.tone);
                let ledger_entry = ledger.targets.get(id);
                let status = effective_target_status(mode, detected, ledger_entry);
                let user_settings = user_cfg.map(|u| u.settings.clone()).unwrap_or_default();
                let resolved_settings = manifest.resolve_settings(&user_settings);
                let uses_commands = !manifest.permissions.commands.is_empty()
                    || !manifest.permissions.dbus.is_empty();
                let trusted_for_commands =
                    plugin.source() == ManifestSource::Bundled || config.is_trusted_exec_target(id);

                SyncPluginDescriptor {
                    id: id.clone(),
                    name: manifest.name.clone(),
                    version: manifest.version.clone(),
                    category: manifest.category,
                    description: manifest.description.clone(),
                    default_mode: manifest.default_mode,
                    source: plugin.source(),
                    plugin_dir: plugin.plugin_dir().to_path_buf(),
                    entry_path: manifest.entry_path(plugin.plugin_dir()),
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

    /// Evaluates active sync targets (or a single explicit `target_filter`) in pure dry-run mode
    /// with **zero** filesystem writes, GSettings mutations, or reload hooks, returning unified
    /// diffs and conflict flags.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if an explicit `target_filter` does not match any
    /// discovered sync plugin.
    pub fn preview(
        &self,
        target_filter: Option<&str>,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncPreviewReport, ServiceError> {
        self.reload_ledger()?;
        let (config, ledger, selected_plugins) = self.select_plugins(target_filter)?;
        let mut previews = Vec::new();

        for plugin in selected_plugins {
            let id = &plugin.manifest().id;
            let user_cfg = config.targets.get(id);
            let detected = detect_target(
                &plugin.manifest().detect,
                self.inner.detector.as_ref(),
                &self.inner.xdg,
            );
            let (_mode, active) = resolve_mode_and_active(
                plugin.manifest().default_mode,
                user_cfg.and_then(|u| u.mode),
                detected,
            );
            if target_filter.is_none() && (!config.enabled || !active) {
                continue;
            }

            let effective_tone = user_cfg.and_then(|u| u.tone).unwrap_or(config.tone);
            let user_settings = user_cfg.map(|u| u.settings.clone()).unwrap_or_default();
            let files =
                read_allowed_sync_files(&plugin.manifest().permissions.reads, &self.inner.xdg);
            let ctx =
                inputs.to_context_input(effective_tone, &self.inner.xdg, files, user_settings);

            let plan = match plugin.reduce(&ctx) {
                Ok(plan) => plan,
                Err(err) => {
                    previews.push(SyncTargetPreview {
                        target_id: id.clone(),
                        detected,
                        active,
                        effective_tone,
                        files: Vec::new(),
                        gsettings: Vec::new(),
                        reloads: Vec::new(),
                        error: Some(err.to_string()),
                    });
                    continue;
                }
            };

            let owned_files = ledger.targets.get(id).map(|e| &e.owned_files);
            let preview =
                self.build_target_preview(id, detected, active, effective_tone, &plan, owned_files);
            previews.push(preview);
        }

        Ok(SyncPreviewReport {
            global_tone: config.tone,
            targets: previews,
        })
    }

    /// Executes sync for all active targets (or a single explicit `target_filter`), writing changed
    /// files atomically, guarding against conflicts on manually edited `write` targets (unless
    /// `force` is `true`), updating the ledger and pre-first-touch backups, and firing reload
    /// hooks only for targets whose files or GSettings actually changed.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if an explicit `target_filter` does not match any
    /// discovered sync plugin, or [`ServiceError`] if persisting the state ledger fails.
    pub fn run(
        &self,
        target_filter: Option<&str>,
        force: bool,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncRunReport, ServiceError> {
        let _exec_guard = self
            .inner
            .exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        self.reload_ledger_from_disk()?;
        let (config, mut ledger, selected_plugins) = self.select_plugins(target_filter)?;
        let context_hash = inputs.context_hash(config.tone);
        let now_unix = now_unix_secs();
        let mut outcomes = Vec::new();
        let mut ledger_dirty = false;

        for plugin in selected_plugins {
            let id = &plugin.manifest().id;
            let user_cfg = config.targets.get(id);
            let detected = detect_target(
                &plugin.manifest().detect,
                self.inner.detector.as_ref(),
                &self.inner.xdg,
            );
            let (_mode, active) = resolve_mode_and_active(
                plugin.manifest().default_mode,
                user_cfg.and_then(|u| u.mode),
                detected,
            );
            if target_filter.is_none() && (!config.enabled || !active) {
                continue;
            }

            let effective_tone = user_cfg.and_then(|u| u.tone).unwrap_or(config.tone);
            let user_settings = user_cfg.map(|u| u.settings.clone()).unwrap_or_default();
            let files =
                read_allowed_sync_files(&plugin.manifest().permissions.reads, &self.inner.xdg);
            let ctx =
                inputs.to_context_input(effective_tone, &self.inner.xdg, files, user_settings);

            let entry = ledger.targets.entry(id.clone()).or_default();
            let prev_entry = entry.clone();
            let outcome = match plugin.reduce(&ctx) {
                Ok(plan) => {
                    let plan_hash = compute_plan_hash(&plan);
                    let trusted_exec = plugin.source() == ManifestSource::Bundled
                        || config.is_trusted_exec_target(id);
                    let target_outcome =
                        self.execute_target_plan(id, &plan, force, trusted_exec, entry);
                    let next_status = match target_outcome.status {
                        SyncTargetState::Skipped
                            if entry.last_status == SyncTargetState::Ok
                                && !entry.owned_files.is_empty() =>
                        {
                            SyncTargetState::Ok
                        }
                        other => other,
                    };
                    let target_changed = prev_entry.last_run_unix.is_none()
                        || target_outcome.status != SyncTargetState::Skipped
                        || target_outcome.files_written > 0
                        || target_outcome.gsettings_changed > 0
                        || target_outcome.reloads_fired > 0
                        || prev_entry.last_plan_hash.as_deref() != Some(plan_hash.as_str())
                        || prev_entry.last_error != target_outcome.error
                        || prev_entry.conflict_paths != target_outcome.conflicts
                        || prev_entry.last_status != next_status
                        || prev_entry.owned_files != entry.owned_files;
                    if target_changed {
                        entry.last_run_unix = Some(now_unix);
                        entry.last_plan_hash = Some(plan_hash);
                        entry.last_error = target_outcome.error.clone();
                        entry.conflict_paths = target_outcome.conflicts.clone();
                        entry.last_status = next_status;
                        ledger_dirty = true;
                    }
                    target_outcome
                }
                Err(err) => {
                    let msg = err.to_string();
                    let target_changed = prev_entry.last_run_unix.is_none()
                        || prev_entry.last_status != SyncTargetState::Error
                        || prev_entry.last_error.as_deref() != Some(msg.as_str());
                    if target_changed {
                        entry.last_run_unix = Some(now_unix);
                        entry.last_status = SyncTargetState::Error;
                        entry.last_error = Some(msg.clone());
                        ledger_dirty = true;
                    }
                    SyncTargetRunOutcome {
                        target_id: id.clone(),
                        status: SyncTargetState::Error,
                        error: Some(msg),
                        ..SyncTargetRunOutcome::default()
                    }
                }
            };

            outcomes.push(outcome);
        }

        if ledger.last_context_hash.as_deref() != Some(context_hash.as_str()) {
            ledger.last_context_hash = Some(context_hash);
            ledger_dirty = true;
        }

        if ledger_dirty {
            if let Some(ledger_path) = self.inner.ledger_path.as_deref() {
                ledger.save_to_path(ledger_path)?;
            }
            let mut state = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.ledger = ledger;
        }

        Ok(SyncRunReport { targets: outcomes })
    }

    /// Cleanly reverts all Kylver-managed changes recorded in the ledger for `target_id`:
    ///
    /// - Removes files that did not exist before Kylver's first sync.
    /// - Strips `managed_block` delimiters from pre-existing files while preserving subsequent
    ///   user edits outside the block.
    /// - Restores pre-existing `write` / `merge_*` / `symlink` files from their first-touch
    ///   backups.
    /// - Removes `target_id` from `sync-state.json` and persists the updated ledger atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if any target path fails sandbox verification or a filesystem
    /// restoration/deletion fails.
    pub fn revert(&self, target_id: &str) -> Result<SyncTargetRunOutcome, ServiceError> {
        let _exec_guard = self
            .inner
            .exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        self.reload_ledger_from_disk()?;
        let mut ledger = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger
            .clone();

        let Some(entry) = ledger.targets.get(target_id).cloned() else {
            return Ok(SyncTargetRunOutcome {
                target_id: target_id.to_owned(),
                status: SyncTargetState::Skipped,
                ..SyncTargetRunOutcome::default()
            });
        };

        let mut files_written = 0usize;
        let mut files_unchanged = 0usize;

        for (real_path_str, record) in &entry.owned_files {
            let real_path = PathBuf::from(real_path_str);
            let is_symlink_op = record.op_kind == "symlink";
            verify_safe_write_target(&real_path, &self.inner.xdg, is_symlink_op)?;

            let verified_backup = match &record.backup_path {
                Some(backup_str) => verify_safe_backup_path(
                    Path::new(backup_str),
                    self.inner.backups_dir.as_deref(),
                )?,
                None => None,
            };

            if !record.existed_before {
                match fs::symlink_metadata(&real_path) {
                    Ok(_) => {
                        fs::remove_file(&real_path)?;
                        files_written += 1;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        files_unchanged += 1;
                    }
                    Err(err) => return Err(ServiceError::Io(err)),
                }
                if let Some(backup_path) = verified_backup {
                    let _ = fs::remove_file(backup_path);
                }
                continue;
            }

            if record.op_kind == "managed_block"
                && let (Some(marker), Some(comment)) = (&record.marker, &record.comment)
            {
                if let Some(current) = read_optional_utf8(&real_path)? {
                    let stripped = strip_managed_block(&current, marker, comment)?;
                    if stripped != current {
                        let file_mode =
                            existing_file_mode(&real_path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
                        write_file_atomic_with_mode(&real_path, stripped.as_bytes(), file_mode)?;
                        files_written += 1;
                    } else {
                        files_unchanged += 1;
                    }
                } else {
                    files_unchanged += 1;
                }
                if let Some(backup_path) = verified_backup {
                    let _ = fs::remove_file(backup_path);
                }
                continue;
            }

            if let Some(backup_path) = verified_backup {
                let orig_bytes =
                    read_regular_file_bounded(&backup_path, MAX_SYNC_TARGET_READ_BYTES)?;
                let file_mode = existing_file_mode(&real_path)
                    .or_else(|| existing_file_mode(&backup_path))
                    .unwrap_or(DEFAULT_SYNC_FILE_MODE);
                if is_symlink_op
                    && fs::symlink_metadata(&real_path).is_ok_and(|m| m.file_type().is_symlink())
                {
                    fs::remove_file(&real_path)?;
                }
                write_file_atomic_with_mode(&real_path, &orig_bytes, file_mode)?;
                let _ = fs::remove_file(&backup_path);
                files_written += 1;
            } else {
                files_unchanged += 1;
            }
        }

        ledger.targets.remove(target_id);
        if let Some(backups_root) = self.inner.backups_dir.as_deref() {
            let target_backup_dir = backups_root.join(sanitize_target_dir_name(target_id));
            let _ = fs::remove_dir(&target_backup_dir);
        }

        if let Some(ledger_path) = self.inner.ledger_path.as_deref() {
            ledger.save_to_path(ledger_path)?;
        }
        self.inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger = ledger;

        Ok(SyncTargetRunOutcome {
            target_id: target_id.to_owned(),
            status: SyncTargetState::Ok,
            files_written,
            files_unchanged,
            ..SyncTargetRunOutcome::default()
        })
    }

    /// Updates the master `enabled` toggle in `sync.toml` and persists atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `sync.toml` fails.
    pub fn set_enabled(&self, enabled: bool) -> Result<SyncConfig, ServiceError> {
        self.mutate_config(|cfg| {
            cfg.enabled = enabled;
            Ok(())
        })
    }

    /// Updates the `auto_sync_on_change` toggle in `sync.toml` and persists atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `sync.toml` fails.
    pub fn set_auto_sync(&self, auto_sync_on_change: bool) -> Result<SyncConfig, ServiceError> {
        self.mutate_config(|cfg| {
            cfg.auto_sync_on_change = auto_sync_on_change;
            Ok(())
        })
    }

    /// Updates the global Strata-style [`ThemeTone`] in `sync.toml` and persists atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `sync.toml` fails.
    pub fn set_global_tone(&self, tone: ThemeTone) -> Result<SyncConfig, ServiceError> {
        self.mutate_config(|cfg| {
            cfg.tone = tone;
            Ok(())
        })
    }

    /// Updates a target's activation mode (`auto`, `enabled`, or `disabled`) in `sync.toml` and
    /// persists atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `target` is empty or unknown, or [`ServiceError`] if
    /// persisting `sync.toml` fails.
    pub fn set_target_mode(
        &self,
        target: &str,
        mode: SyncTargetMode,
    ) -> Result<SyncConfig, ServiceError> {
        self.ensure_known_target(target)?;
        self.mutate_config(|cfg| {
            cfg.targets.entry(target.to_owned()).or_default().mode = Some(mode);
            Ok(())
        })
    }

    /// Updates or clears (`SyncToneOverride::Inherit`) a per-target [`ThemeTone`] override in
    /// `sync.toml` and persists atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `target` is unknown, or [`ServiceError`] if persisting
    /// `sync.toml` fails.
    pub fn set_target_tone(
        &self,
        target: &str,
        tone: SyncToneOverride,
    ) -> Result<SyncConfig, ServiceError> {
        self.ensure_known_target(target)?;
        self.mutate_config(|cfg| {
            cfg.targets.entry(target.to_owned()).or_default().tone = tone.as_tone();
            Ok(())
        })
    }

    /// Updates a single RuneShell-style setting key for `target` after validating against the
    /// target manifest's `[[settings_schema]]`, and persists `sync.toml` atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `target` is unknown, [`ServiceError::InvalidArgs`] if
    /// `key` or `value` violates the plugin's `settings_schema`, or [`ServiceError::Io`] if
    /// persisting `sync.toml` fails.
    pub fn set_target_setting(
        &self,
        target: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<SyncConfig, ServiceError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "setting key must not be empty".to_owned(),
            ));
        }

        let validated_value = {
            let state = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let plugin = state
                .plugins
                .get(target)
                .ok_or_else(|| ServiceError::Config(format!("unknown sync target `{target}`")))?;
            validate_setting_update(
                target,
                key,
                &value,
                &plugin.manifest().settings_schema,
                &plugin.manifest().defaults,
            )?
        };

        self.mutate_config(|cfg| {
            cfg.targets
                .entry(target.to_owned())
                .or_default()
                .settings
                .insert(key.to_owned(), validated_value);
            Ok(())
        })
    }

    /// Resets all per-target user setting overrides back to manifest `[defaults]` while preserving
    /// the target's `mode` and `tone` overrides, persisting `sync.toml` atomically.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `target` is unknown, or [`ServiceError`] if persisting
    /// `sync.toml` fails.
    pub fn reset_target_settings(&self, target: &str) -> Result<SyncConfig, ServiceError> {
        self.ensure_known_target(target)?;
        self.mutate_config(|cfg| {
            if let Some(entry) = cfg.targets.get_mut(target) {
                entry.settings.clear();
            }
            Ok(())
        })
    }

    /// Dispatches a protocol [`SyncCommand`] (from `ControlRequest::Sync`) and serializes the
    /// structured response DTO to [`serde_json::Value`].
    ///
    /// Validates semantic invariants via [`SyncCommand::validate`] first (for example rejecting
    /// global `SetTone { target: None, tone: SyncToneOverride::Inherit }`).
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] on invalid command arguments or semantic invariant
    /// violations, [`ServiceError::Config`] for unknown targets, or underlying execution errors.
    pub fn handle_ipc_command(
        &self,
        cmd: &SyncCommand,
        inputs: &SyncRuntimeInputs,
    ) -> Result<serde_json::Value, ServiceError> {
        cmd.validate()
            .map_err(|msg| ServiceError::InvalidArgs(msg.to_owned()))?;

        match cmd {
            SyncCommand::List | SyncCommand::Status => {
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
            SyncCommand::Preview { target } => {
                let report = self.preview(target.as_deref(), inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::Run { target, force } => {
                let report = self.run(target.as_deref(), *force, inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::SetMode { target, mode } => {
                self.set_target_mode(target, *mode)?;
                if self.is_target_active_and_enabled(target) {
                    let _ = self.run(Some(target), false, inputs)?;
                }
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
            SyncCommand::SetTone { target, tone } => match target.as_deref() {
                None => {
                    let Some(resolved) = tone.as_tone() else {
                        return Err(ServiceError::InvalidArgs(
                            "tone \"inherit\" is only valid for a specific target, not the global tone"
                                .to_owned(),
                        ));
                    };
                    self.set_global_tone(resolved)?;
                    let report = self.run(None, false, inputs)?;
                    Ok(serde_json::to_value(report)?)
                }
                Some(target_id) => {
                    self.set_target_tone(target_id, *tone)?;
                    let report = if self.is_target_active_and_enabled(target_id) {
                        self.run(Some(target_id), false, inputs)?
                    } else {
                        SyncRunReport::default()
                    };
                    Ok(serde_json::to_value(report)?)
                }
            },
            SyncCommand::SetSetting { target, key, value } => {
                self.set_target_setting(target, key, value.clone())?;
                let report = if self.is_target_active_and_enabled(target) {
                    self.run(Some(target), false, inputs)?
                } else {
                    SyncRunReport::default()
                };
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::ResetSettings { target } => {
                self.reset_target_settings(target)?;
                let report = if self.is_target_active_and_enabled(target) {
                    self.run(Some(target), false, inputs)?
                } else {
                    SyncRunReport::default()
                };
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::Revert { target } => {
                let outcome = self.revert(target)?;
                Ok(serde_json::to_value(outcome)?)
            }
            SyncCommand::Reload => {
                let _ = self.reload_config();
                self.reload_plugins();
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
        }
    }

    fn is_target_active_and_enabled(&self, target_id: &str) -> bool {
        let (enabled, user_mode, plugin) = {
            let state = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.config.enabled,
                state.config.targets.get(target_id).and_then(|u| u.mode),
                state.plugins.get(target_id).cloned(),
            )
        };
        if !enabled {
            return false;
        }
        let Some(plugin) = plugin else {
            return false;
        };
        let detected = detect_target(
            &plugin.manifest().detect,
            self.inner.detector.as_ref(),
            &self.inner.xdg,
        );
        let (_mode, active) =
            resolve_mode_and_active(plugin.manifest().default_mode, user_mode, detected);
        active
    }

    fn ensure_known_target(&self, target: &str) -> Result<(), ServiceError> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "sync target ID must not be empty".to_owned(),
            ));
        }
        let exists = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .plugins
            .contains_key(trimmed);
        if !exists {
            return Err(ServiceError::Config(format!(
                "unknown sync target `{target}`"
            )));
        }
        Ok(())
    }

    fn mutate_config(
        &self,
        mutate: impl FnOnce(&mut SyncConfig) -> Result<(), ServiceError>,
    ) -> Result<SyncConfig, ServiceError> {
        let _cfg_guard = self
            .inner
            .config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut next = self.config();
        mutate(&mut next)?;
        let next = next.normalized();
        if let Some(path) = self.inner.config_path.as_deref() {
            next.save_to_path(path)?;
        }
        self.inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config = next.clone();
        Ok(next)
    }

    fn select_plugins(
        &self,
        target_filter: Option<&str>,
    ) -> Result<(SyncConfig, SyncLedger, Vec<SyncPlugin>), ServiceError> {
        let state = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = state.config.clone();
        let ledger = state.ledger.clone();
        let plugins = if let Some(filter) = target_filter {
            let plugin = state
                .plugins
                .get(filter)
                .ok_or_else(|| ServiceError::Config(format!("unknown sync target `{filter}`")))?;
            vec![plugin.clone()]
        } else {
            state.plugins.values().cloned().collect()
        };
        Ok((config, ledger, plugins))
    }

    fn build_target_preview(
        &self,
        target_id: &str,
        detected: bool,
        active: bool,
        effective_tone: ThemeTone,
        plan: &SyncPlan,
        owned_files: Option<&BTreeMap<String, OwnedFileRecord>>,
    ) -> SyncTargetPreview {
        let mut files = Vec::new();
        let mut gsettings = Vec::new();
        let mut error = None;

        for op in &plan.ops {
            match self.preview_single_op(op, owned_files) {
                Ok(PreviewOpResult::File(diff)) => files.push(diff),
                Ok(PreviewOpResult::GSetting(desc)) => gsettings.push(desc),
                Ok(PreviewOpResult::Skipped) => {}
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        let reloads = plan.reload.iter().map(format_reload_action).collect();

        SyncTargetPreview {
            target_id: target_id.to_owned(),
            detected,
            active,
            effective_tone,
            files,
            gsettings,
            reloads,
            error,
        }
    }

    fn preview_single_op(
        &self,
        op: &SyncOp,
        owned_files: Option<&BTreeMap<String, OwnedFileRecord>>,
    ) -> Result<PreviewOpResult, ServiceError> {
        match op {
            SyncOp::Write {
                path,
                content,
                mode,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let _ = validate_sync_file_mode(*mode)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let existing = read_optional_utf8(&real_path)?;
                let old_str = existing.as_deref().unwrap_or("");
                let content_changed = old_str != content;
                let current_mode = existing_file_mode(&real_path);
                let mode_needs_tighten =
                    mode.is_some_and(|req| current_mode.is_some_and(|cur| (cur & !req) != 0));
                let changed = content_changed || mode_needs_tighten;
                let conflict = content_changed
                    && existing.as_deref().is_some_and(|disk| {
                        is_write_conflict(&real_str, disk.as_bytes(), owned_files)
                    });
                let diff = if content_changed {
                    unified_diff(&real_str, old_str, content)
                } else if mode_needs_tighten {
                    format!(
                        "--- {real_str}\n+++ {real_str}\n@@ mode @@\n-0o{:o}\n+0o{:o}\n",
                        current_mode.unwrap_or(DEFAULT_SYNC_FILE_MODE),
                        mode.unwrap_or(DEFAULT_SYNC_FILE_MODE),
                    )
                } else {
                    String::new()
                };
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "write".to_owned(),
                    changed,
                    conflict,
                    unified_diff: diff,
                }))
            }
            SyncOp::ManagedBlock {
                path,
                marker,
                comment,
                content,
                create_if_missing,
                placement,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(PreviewOpResult::Skipped);
                }
                let old_str = existing.as_deref().unwrap_or("");
                let next_str = apply_managed_block(old_str, marker, comment, content, *placement)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let changed = old_str != next_str;
                let diff = if changed {
                    unified_diff(&real_str, old_str, &next_str)
                } else {
                    String::new()
                };
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "managed_block".to_owned(),
                    changed,
                    conflict: false,
                    unified_diff: diff,
                }))
            }
            SyncOp::MergeJson {
                path,
                patch,
                create_if_missing,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(PreviewOpResult::Skipped);
                }
                let next_str = apply_json_merge(existing.as_deref(), patch)?;
                let old_str = existing.as_deref().unwrap_or("");
                let real_str = real_path.to_string_lossy().into_owned();
                let changed = old_str != next_str;
                let diff = if changed {
                    unified_diff(&real_str, old_str, &next_str)
                } else {
                    String::new()
                };
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "merge_json".to_owned(),
                    changed,
                    conflict: false,
                    unified_diff: diff,
                }))
            }
            SyncOp::MergeToml {
                path,
                patch,
                create_if_missing,
                append_arrays,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(PreviewOpResult::Skipped);
                }
                let next_str = apply_toml_merge(existing.as_deref(), patch, append_arrays)?;
                let old_str = existing.as_deref().unwrap_or("");
                let real_str = real_path.to_string_lossy().into_owned();
                let changed = old_str != next_str;
                let diff = if changed {
                    unified_diff(&real_str, old_str, &next_str)
                } else {
                    String::new()
                };
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "merge_toml".to_owned(),
                    changed,
                    conflict: false,
                    unified_diff: diff,
                }))
            }
            SyncOp::MergeIni {
                path,
                sections,
                create_if_missing,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(PreviewOpResult::Skipped);
                }
                let next_str = apply_ini_merge(existing.as_deref(), sections);
                let old_str = existing.as_deref().unwrap_or("");
                let real_str = real_path.to_string_lossy().into_owned();
                let changed = old_str != next_str;
                let diff = if changed {
                    unified_diff(&real_str, old_str, &next_str)
                } else {
                    String::new()
                };
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "merge_ini".to_owned(),
                    changed,
                    conflict: false,
                    unified_diff: diff,
                }))
            }
            SyncOp::Symlink { path, target } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let owned_record = owned_files.and_then(|m| m.get(&real_str));
                let is_owned_symlink = owned_record.is_some_and(|rec| rec.op_kind == "symlink");
                verify_safe_write_target(&real_path, &self.inner.xdg, is_owned_symlink)?;
                let dest = resolve_safe_symlink_destination(&real_path, target, &self.inner.xdg)?;
                let meta = match fs::symlink_metadata(&real_path) {
                    Ok(m) => Some(m),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(ServiceError::Io(err)),
                };
                let current_dest = meta
                    .as_ref()
                    .filter(|m| m.file_type().is_symlink())
                    .and_then(|_| fs::read_link(&real_path).ok());
                let changed = current_dest.as_deref() != Some(dest.as_path());
                let conflict = changed
                    && owned_record
                        .filter(|rec| rec.op_kind == "symlink")
                        .is_some_and(|rec| match meta.as_ref() {
                            Some(m) if !m.file_type().is_symlink() => true,
                            Some(_) => current_dest.as_deref().is_some_and(|cur| {
                                sha256_hex(cur.to_string_lossy().as_bytes())
                                    != rec.last_written_sha256
                            }),
                            None => false,
                        });
                let old_desc = if let Some(cur) = current_dest {
                    format!("symlink -> {}\n", cur.display())
                } else if meta.is_some() {
                    "(regular file)\n".to_owned()
                } else {
                    String::new()
                };
                let new_desc = format!("symlink -> {}\n", dest.display());
                let diff = if changed {
                    unified_diff(&real_str, &old_desc, &new_desc)
                } else {
                    String::new()
                };
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "symlink".to_owned(),
                    changed,
                    conflict,
                    unified_diff: diff,
                }))
            }
            SyncOp::Remove { path } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let Some(record) = owned_files.and_then(|m| m.get(&real_str)) else {
                    return Ok(PreviewOpResult::Skipped);
                };
                let is_symlink_op = record.op_kind == "symlink";
                verify_safe_write_target(&real_path, &self.inner.xdg, is_symlink_op)?;
                let meta = match fs::symlink_metadata(&real_path) {
                    Ok(m) => Some(m),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(ServiceError::Io(err)),
                };
                let Some(meta) = meta else {
                    return Ok(PreviewOpResult::File(SyncFileDiff {
                        path: real_str,
                        op_kind: "remove".to_owned(),
                        changed: false,
                        conflict: false,
                        unified_diff: String::new(),
                    }));
                };
                let (old_desc, conflict) = if is_symlink_op || meta.file_type().is_symlink() {
                    if meta.file_type().is_symlink() {
                        let cur_dest = fs::read_link(&real_path)?;
                        let cur_str = cur_dest.to_string_lossy();
                        let is_conflict = !is_symlink_op
                            || sha256_hex(cur_str.as_bytes()) != record.last_written_sha256;
                        (format!("symlink -> {cur_str}\n"), is_conflict)
                    } else {
                        let existing = read_optional_utf8(&real_path)?.unwrap_or_default();
                        (existing, true)
                    }
                } else {
                    let existing_bytes = read_optional_bytes(&real_path)?;
                    let is_conflict = existing_bytes
                        .as_deref()
                        .is_some_and(|b| sha256_hex(b) != record.last_written_sha256);
                    let text = existing_bytes
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default();
                    (text, is_conflict)
                };
                let diff = unified_diff(&real_str, &old_desc, "");
                Ok(PreviewOpResult::File(SyncFileDiff {
                    path: real_str,
                    op_kind: "remove".to_owned(),
                    changed: true,
                    conflict,
                    unified_diff: diff,
                }))
            }
            SyncOp::GSettings { schema, key, value } => Ok(PreviewOpResult::GSetting(format!(
                "{schema} {key} = {}",
                value.to_plain_string()
            ))),
        }
    }

    fn execute_target_plan(
        &self,
        target_id: &str,
        plan: &SyncPlan,
        force: bool,
        trusted_exec: bool,
        entry: &mut TargetLedgerEntry,
    ) -> SyncTargetRunOutcome {
        let mut files_written = 0usize;
        let mut files_unchanged = 0usize;
        let mut gsettings_changed = 0usize;
        let mut reloads_fired = 0usize;
        let mut conflicts = Vec::new();
        let mut error = None;

        for op in &plan.ops {
            match self.execute_single_op(target_id, op, force, entry) {
                Ok(ExecOpOutcome::Written) => files_written += 1,
                Ok(ExecOpOutcome::Unchanged) => files_unchanged += 1,
                Ok(ExecOpOutcome::GSettingChanged) => gsettings_changed += 1,
                Ok(ExecOpOutcome::GSettingUnchanged) => {}
                Ok(ExecOpOutcome::Conflict(path)) => conflicts.push(path),
                Err(err) => {
                    error = Some(err.to_string());
                    break;
                }
            }
        }

        if error.is_none() && (files_written > 0 || gsettings_changed > 0) {
            for action in &plan.reload {
                match action {
                    ReloadAction::Signal { process, signal } => {
                        match self.inner.reloader.send_signal(process, *signal) {
                            Ok(count) if count > 0 => reloads_fired += 1,
                            Ok(_) => {}
                            Err(err) => {
                                tracing::warn!(
                                    target_id,
                                    process,
                                    signal = %signal,
                                    error = %err,
                                    "sync reload signal failed"
                                );
                            }
                        }
                    }
                    ReloadAction::Command { program, args } => {
                        if !trusted_exec {
                            tracing::warn!(
                                target_id,
                                program,
                                "skipping command reload hook for untrusted user sync plugin"
                            );
                            continue;
                        }
                        match self.inner.reloader.run_command(program, args) {
                            Ok(()) => reloads_fired += 1,
                            Err(err) => {
                                tracing::warn!(
                                    target_id,
                                    program,
                                    error = %err,
                                    "sync reload command failed"
                                );
                            }
                        }
                    }
                    ReloadAction::Dbus {
                        destination,
                        path,
                        interface,
                        method,
                        args,
                    } => {
                        if !trusted_exec {
                            tracing::warn!(
                                target_id,
                                destination,
                                "skipping D-Bus reload hook for untrusted user sync plugin"
                            );
                            continue;
                        }
                        match self.inner.reloader.invoke_dbus(
                            destination,
                            path,
                            interface,
                            method,
                            args,
                        ) {
                            Ok(()) => reloads_fired += 1,
                            Err(err) => {
                                tracing::warn!(
                                    target_id,
                                    destination,
                                    error = %err,
                                    "sync D-Bus reload failed"
                                );
                            }
                        }
                    }
                }
            }
        }

        let status = if error.is_some() {
            SyncTargetState::Error
        } else if !conflicts.is_empty() {
            SyncTargetState::Conflict
        } else if files_written > 0 || gsettings_changed > 0 {
            SyncTargetState::Ok
        } else {
            SyncTargetState::Skipped
        };

        SyncTargetRunOutcome {
            target_id: target_id.to_owned(),
            status,
            files_written,
            files_unchanged,
            gsettings_changed,
            reloads_fired,
            conflicts,
            error,
        }
    }

    fn execute_single_op(
        &self,
        target_id: &str,
        op: &SyncOp,
        force: bool,
        entry: &mut TargetLedgerEntry,
    ) -> Result<ExecOpOutcome, ServiceError> {
        match op {
            SyncOp::Write {
                path,
                content,
                mode,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let file_mode = validate_sync_file_mode(*mode)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let new_bytes = content.as_bytes();
                let existing_bytes = read_optional_bytes(&real_path)?;

                if existing_bytes.as_deref() == Some(new_bytes) {
                    let mode_needs_tighten = mode.is_some_and(|req| {
                        existing_file_mode(&real_path).is_some_and(|cur| (cur & !req) != 0)
                    });
                    if !mode_needs_tighten {
                        return Ok(ExecOpOutcome::Unchanged);
                    }
                    let (existed_before, backup_path) = self.prepare_first_touch_backup(
                        target_id,
                        &real_path,
                        &real_str,
                        true,
                        entry.owned_files.get(&real_str),
                    )?;
                    write_file_atomic_with_mode(&real_path, new_bytes, file_mode)?;
                    entry.owned_files.insert(
                        real_str,
                        OwnedFileRecord {
                            op_kind: "write".to_owned(),
                            marker: None,
                            comment: None,
                            last_written_sha256: sha256_hex(new_bytes),
                            existed_before,
                            backup_path,
                        },
                    );
                    return Ok(ExecOpOutcome::Written);
                }

                if let Some(disk_bytes) = existing_bytes.as_deref()
                    && !force
                    && is_write_conflict(&real_str, disk_bytes, Some(&entry.owned_files))
                {
                    return Ok(ExecOpOutcome::Conflict(real_str));
                }

                let (existed_before, backup_path) = self.prepare_first_touch_backup(
                    target_id,
                    &real_path,
                    &real_str,
                    existing_bytes.is_some(),
                    entry.owned_files.get(&real_str),
                )?;

                write_file_atomic_with_mode(&real_path, new_bytes, file_mode)?;

                entry.owned_files.insert(
                    real_str,
                    OwnedFileRecord {
                        op_kind: "write".to_owned(),
                        marker: None,
                        comment: None,
                        last_written_sha256: sha256_hex(new_bytes),
                        existed_before,
                        backup_path,
                    },
                );
                Ok(ExecOpOutcome::Written)
            }
            SyncOp::ManagedBlock {
                path,
                marker,
                comment,
                content,
                create_if_missing,
                placement,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(ExecOpOutcome::Unchanged);
                }
                let old_str = existing.as_deref().unwrap_or("");
                let next_str = apply_managed_block(old_str, marker, comment, content, *placement)?;
                if old_str == next_str {
                    return Ok(ExecOpOutcome::Unchanged);
                }

                let real_str = real_path.to_string_lossy().into_owned();
                let (existed_before, backup_path) = self.prepare_first_touch_backup(
                    target_id,
                    &real_path,
                    &real_str,
                    existing.is_some(),
                    entry.owned_files.get(&real_str),
                )?;

                let file_mode = existing_file_mode(&real_path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
                write_file_atomic_with_mode(&real_path, next_str.as_bytes(), file_mode)?;

                entry.owned_files.insert(
                    real_str,
                    OwnedFileRecord {
                        op_kind: "managed_block".to_owned(),
                        marker: Some(marker.clone()),
                        comment: Some(comment.clone()),
                        last_written_sha256: sha256_hex(next_str.as_bytes()),
                        existed_before,
                        backup_path,
                    },
                );
                Ok(ExecOpOutcome::Written)
            }
            SyncOp::MergeJson {
                path,
                patch,
                create_if_missing,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(ExecOpOutcome::Unchanged);
                }
                let next_str = apply_json_merge(existing.as_deref(), patch)?;
                if existing.as_deref() == Some(next_str.as_str()) {
                    return Ok(ExecOpOutcome::Unchanged);
                }

                let real_str = real_path.to_string_lossy().into_owned();
                let (existed_before, backup_path) = self.prepare_first_touch_backup(
                    target_id,
                    &real_path,
                    &real_str,
                    existing.is_some(),
                    entry.owned_files.get(&real_str),
                )?;

                let file_mode = existing_file_mode(&real_path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
                write_file_atomic_with_mode(&real_path, next_str.as_bytes(), file_mode)?;

                entry.owned_files.insert(
                    real_str,
                    OwnedFileRecord {
                        op_kind: "merge_json".to_owned(),
                        marker: None,
                        comment: None,
                        last_written_sha256: sha256_hex(next_str.as_bytes()),
                        existed_before,
                        backup_path,
                    },
                );
                Ok(ExecOpOutcome::Written)
            }
            SyncOp::MergeToml {
                path,
                patch,
                create_if_missing,
                append_arrays,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(ExecOpOutcome::Unchanged);
                }
                let next_str = apply_toml_merge(existing.as_deref(), patch, append_arrays)?;
                if existing.as_deref() == Some(next_str.as_str()) {
                    return Ok(ExecOpOutcome::Unchanged);
                }

                let real_str = real_path.to_string_lossy().into_owned();
                let (existed_before, backup_path) = self.prepare_first_touch_backup(
                    target_id,
                    &real_path,
                    &real_str,
                    existing.is_some(),
                    entry.owned_files.get(&real_str),
                )?;

                let file_mode = existing_file_mode(&real_path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
                write_file_atomic_with_mode(&real_path, next_str.as_bytes(), file_mode)?;

                entry.owned_files.insert(
                    real_str,
                    OwnedFileRecord {
                        op_kind: "merge_toml".to_owned(),
                        marker: None,
                        comment: None,
                        last_written_sha256: sha256_hex(next_str.as_bytes()),
                        existed_before,
                        backup_path,
                    },
                );
                Ok(ExecOpOutcome::Written)
            }
            SyncOp::MergeIni {
                path,
                sections,
                create_if_missing,
            } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                verify_safe_write_target(&real_path, &self.inner.xdg, false)?;
                let existing = read_optional_utf8(&real_path)?;
                if existing.is_none() && !*create_if_missing {
                    return Ok(ExecOpOutcome::Unchanged);
                }
                let next_str = apply_ini_merge(existing.as_deref(), sections);
                if existing.as_deref() == Some(next_str.as_str()) {
                    return Ok(ExecOpOutcome::Unchanged);
                }

                let real_str = real_path.to_string_lossy().into_owned();
                let (existed_before, backup_path) = self.prepare_first_touch_backup(
                    target_id,
                    &real_path,
                    &real_str,
                    existing.is_some(),
                    entry.owned_files.get(&real_str),
                )?;

                let file_mode = existing_file_mode(&real_path).unwrap_or(DEFAULT_SYNC_FILE_MODE);
                write_file_atomic_with_mode(&real_path, next_str.as_bytes(), file_mode)?;

                entry.owned_files.insert(
                    real_str,
                    OwnedFileRecord {
                        op_kind: "merge_ini".to_owned(),
                        marker: None,
                        comment: None,
                        last_written_sha256: sha256_hex(next_str.as_bytes()),
                        existed_before,
                        backup_path,
                    },
                );
                Ok(ExecOpOutcome::Written)
            }
            SyncOp::Symlink { path, target } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let owned_record = entry.owned_files.get(&real_str).cloned();
                let is_owned_symlink = owned_record
                    .as_ref()
                    .is_some_and(|rec| rec.op_kind == "symlink");
                verify_safe_write_target(&real_path, &self.inner.xdg, is_owned_symlink)?;
                let dest = resolve_safe_symlink_destination(&real_path, target, &self.inner.xdg)?;

                let meta = match fs::symlink_metadata(&real_path) {
                    Ok(m) => Some(m),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(ServiceError::Io(err)),
                };

                if meta.as_ref().is_some_and(|m| m.file_type().is_symlink())
                    && fs::read_link(&real_path).ok().as_deref() == Some(dest.as_path())
                {
                    return Ok(ExecOpOutcome::Unchanged);
                }

                if !force
                    && let Some(rec) = owned_record.as_ref()
                    && rec.op_kind == "symlink"
                    && let Some(m) = meta.as_ref()
                {
                    let has_conflict = if !m.file_type().is_symlink() {
                        true
                    } else {
                        let cur_dest = fs::read_link(&real_path)?;
                        sha256_hex(cur_dest.to_string_lossy().as_bytes()) != rec.last_written_sha256
                    };
                    if has_conflict {
                        return Ok(ExecOpOutcome::Conflict(real_str));
                    }
                }

                let existed_regular = meta.as_ref().is_some_and(|m| m.file_type().is_file());
                let (existed_before, backup_path) = self.prepare_first_touch_backup(
                    target_id,
                    &real_path,
                    &real_str,
                    existed_regular,
                    entry.owned_files.get(&real_str),
                )?;

                replace_symlink_atomic(&real_path, &dest)?;

                entry.owned_files.insert(
                    real_str,
                    OwnedFileRecord {
                        op_kind: "symlink".to_owned(),
                        marker: None,
                        comment: None,
                        last_written_sha256: sha256_hex(dest.to_string_lossy().as_bytes()),
                        existed_before,
                        backup_path,
                    },
                );
                Ok(ExecOpOutcome::Written)
            }
            SyncOp::Remove { path } => {
                let real_path = expand_sync_path(path, &self.inner.xdg)?;
                let real_str = real_path.to_string_lossy().into_owned();
                let Some(record) = entry.owned_files.get(&real_str).cloned() else {
                    return Ok(ExecOpOutcome::Unchanged);
                };
                let is_symlink_op = record.op_kind == "symlink";
                verify_safe_write_target(&real_path, &self.inner.xdg, is_symlink_op)?;
                let meta = match fs::symlink_metadata(&real_path) {
                    Ok(m) => Some(m),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(ServiceError::Io(err)),
                };

                if let Some(meta) = meta {
                    if !force {
                        let has_conflict = if is_symlink_op {
                            if !meta.file_type().is_symlink() {
                                true
                            } else {
                                let cur_dest = fs::read_link(&real_path)?;
                                sha256_hex(cur_dest.to_string_lossy().as_bytes())
                                    != record.last_written_sha256
                            }
                        } else if meta.file_type().is_symlink() {
                            true
                        } else if let Some(disk_bytes) = read_optional_bytes(&real_path)? {
                            sha256_hex(&disk_bytes) != record.last_written_sha256
                        } else {
                            false
                        };
                        if has_conflict {
                            return Ok(ExecOpOutcome::Conflict(real_str));
                        }
                    }

                    let verified_backup = match &record.backup_path {
                        Some(b) => verify_safe_backup_path(
                            Path::new(b),
                            self.inner.backups_dir.as_deref(),
                        )?,
                        None => None,
                    };

                    if record.existed_before {
                        if let Some(backup_path) = verified_backup {
                            let orig_bytes = read_regular_file_bounded(
                                &backup_path,
                                MAX_SYNC_TARGET_READ_BYTES,
                            )?;
                            let file_mode = existing_file_mode(&real_path)
                                .or_else(|| existing_file_mode(&backup_path))
                                .unwrap_or(DEFAULT_SYNC_FILE_MODE);
                            if meta.file_type().is_symlink() {
                                fs::remove_file(&real_path)?;
                            }
                            write_file_atomic_with_mode(&real_path, &orig_bytes, file_mode)?;
                            let _ = fs::remove_file(&backup_path);
                            entry.owned_files.remove(&real_str);
                            return Ok(ExecOpOutcome::Written);
                        }
                        if !force {
                            return Ok(ExecOpOutcome::Conflict(real_str));
                        }
                    }

                    fs::remove_file(&real_path)?;
                    if let Some(backup_path) = verified_backup {
                        let _ = fs::remove_file(&backup_path);
                    }
                    entry.owned_files.remove(&real_str);
                    Ok(ExecOpOutcome::Written)
                } else {
                    if let Some(b) = &record.backup_path
                        && let Some(backup_path) = verify_safe_backup_path(
                            Path::new(b),
                            self.inner.backups_dir.as_deref(),
                        )?
                    {
                        let _ = fs::remove_file(&backup_path);
                    }
                    entry.owned_files.remove(&real_str);
                    Ok(ExecOpOutcome::Unchanged)
                }
            }
            SyncOp::GSettings { schema, key, value } => {
                let changed = self.inner.reloader.apply_gsettings(schema, key, value)?;
                if changed {
                    Ok(ExecOpOutcome::GSettingChanged)
                } else {
                    Ok(ExecOpOutcome::GSettingUnchanged)
                }
            }
        }
    }

    fn prepare_first_touch_backup(
        &self,
        target_id: &str,
        real_path: &Path,
        _real_str: &str,
        exists_now: bool,
        existing_record: Option<&OwnedFileRecord>,
    ) -> Result<(bool, Option<String>), ServiceError> {
        if let Some(rec) = existing_record {
            return Ok((rec.existed_before, rec.backup_path.clone()));
        }
        if !exists_now {
            return Ok((false, None));
        }
        let backup_path = if let Some(backups_root) = self.inner.backups_dir.as_deref() {
            let saved = create_first_touch_backup(backups_root, target_id, real_path)?;
            Some(saved.to_string_lossy().into_owned())
        } else {
            None
        };
        Ok((true, backup_path))
    }
}

enum PreviewOpResult {
    File(SyncFileDiff),
    GSetting(String),
    Skipped,
}

enum ExecOpOutcome {
    Written,
    Unchanged,
    GSettingChanged,
    GSettingUnchanged,
    Conflict(String),
}

fn load_plugins_map(
    dirs: &[(PathBuf, ManifestSource)],
) -> (BTreeMap<String, SyncPlugin>, Vec<(PathBuf, String)>) {
    let mut plugins = BTreeMap::new();
    let mut load_errors = Vec::new();
    for res in discover_sync_plugins_with_sources(dirs) {
        match res {
            Ok(plugin) => {
                plugins.insert(plugin.manifest().id.clone(), plugin);
            }
            Err((path, err)) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "skipping invalid sync plugin"
                );
                load_errors.push((path, err.to_string()));
            }
        }
    }
    (plugins, load_errors)
}

fn sync_paths_from_xdg(xdg: &XdgEnv) -> SyncPathsInput {
    let fmt = |opt: Option<PathBuf>| {
        opt.map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    SyncPathsInput {
        home: fmt(xdg.home.clone()),
        config_home: fmt(xdg.config_home()),
        data_home: fmt(xdg.data_home()),
        cache_home: fmt(xdg.cache_home()),
        state_home: fmt(xdg.state_home()),
    }
}

fn resolve_mode_and_active(
    default_mode: SyncDefaultMode,
    user_mode: Option<SyncTargetMode>,
    detected: bool,
) -> (SyncTargetMode, bool) {
    let effective_mode = match user_mode {
        Some(mode) => mode,
        None => match default_mode {
            SyncDefaultMode::Auto => SyncTargetMode::Auto,
            SyncDefaultMode::OptIn => SyncTargetMode::Disabled,
            SyncDefaultMode::Always => SyncTargetMode::Enabled,
        },
    };
    let active = match effective_mode {
        SyncTargetMode::Auto => detected,
        SyncTargetMode::Enabled => true,
        SyncTargetMode::Disabled => false,
    };
    (effective_mode, active)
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

fn is_write_conflict(
    real_str: &str,
    disk_bytes: &[u8],
    owned_files: Option<&BTreeMap<String, OwnedFileRecord>>,
) -> bool {
    let Some(record) = owned_files.and_then(|m| m.get(real_str)) else {
        return false;
    };
    sha256_hex(disk_bytes) != record.last_written_sha256
}

fn compute_plan_hash(plan: &SyncPlan) -> String {
    let bytes = serde_json::to_vec(plan).unwrap_or_default();
    format!("sha256:{}", sha256_hex(&bytes))
}

fn format_reload_action(action: &ReloadAction) -> String {
    match action {
        ReloadAction::Signal { process, signal } => format!("signal {process} {signal}"),
        ReloadAction::Command { program, args } => {
            if args.is_empty() {
                format!("command {program}")
            } else {
                format!("command {program} {}", args.join(" "))
            }
        }
        ReloadAction::Dbus {
            destination,
            path,
            interface,
            method,
            ..
        } => format!("dbus {destination} {path} {interface}.{method}"),
    }
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, ServiceError> {
    read_regular_file_bounded_optional(path, MAX_SYNC_TARGET_READ_BYTES)
}

fn read_optional_utf8(path: &Path) -> Result<Option<String>, ServiceError> {
    let Some(bytes) = read_optional_bytes(path)? else {
        return Ok(None);
    };
    String::from_utf8(bytes).map(Some).map_err(|err| {
        ServiceError::InvalidArgs(format!(
            "file `{}` is not valid UTF-8: {err}",
            path.display()
        ))
    })
}

#[cfg(unix)]
fn existing_file_mode(path: &Path) -> Option<u32> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some(meta.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn existing_file_mode(_path: &Path) -> Option<u32> {
    None
}

fn verify_safe_backup_path(
    backup_path: &Path,
    backups_dir: Option<&Path>,
) -> Result<Option<PathBuf>, ServiceError> {
    let Some(backups_root) = backups_dir else {
        return Err(ServiceError::PermissionDenied(format!(
            "refusing backup access `{}` without configured backups directory",
            backup_path.display()
        )));
    };
    let canon_root = match fs::canonicalize(backups_root) {
        Ok(p) => p,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !backup_path.starts_with(backups_root) {
                return Err(ServiceError::PermissionDenied(format!(
                    "backup path `{}` escapes backups directory `{}`",
                    backup_path.display(),
                    backups_root.display()
                )));
            }
            return Ok(None);
        }
        Err(err) => return Err(ServiceError::Io(err)),
    };

    let meta = match fs::symlink_metadata(backup_path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !backup_path.starts_with(backups_root) && !backup_path.starts_with(&canon_root) {
                return Err(ServiceError::PermissionDenied(format!(
                    "backup path `{}` escapes backups directory `{}`",
                    backup_path.display(),
                    canon_root.display()
                )));
            }
            return Ok(None);
        }
        Err(err) => return Err(ServiceError::Io(err)),
    };

    if !meta.file_type().is_file() {
        return Err(ServiceError::PermissionDenied(format!(
            "backup path `{}` must be a regular non-symlink file",
            backup_path.display()
        )));
    }

    let canon_backup = fs::canonicalize(backup_path)?;
    if !canon_backup.starts_with(&canon_root) || canon_backup == canon_root {
        return Err(ServiceError::PermissionDenied(format!(
            "backup path `{}` escapes backups directory `{}`",
            backup_path.display(),
            canon_root.display()
        )));
    }
    Ok(Some(canon_backup))
}

fn validate_sync_file_mode(mode: Option<u32>) -> Result<u32, ServiceError> {
    let bits = mode.unwrap_or(DEFAULT_SYNC_FILE_MODE);
    if (bits & !0o644) != 0 || (bits & 0o600) != 0o600 {
        return Err(ServiceError::PermissionDenied(format!(
            "sync file mode `0o{bits:o}` is forbidden (must have owner rw and no execute or group/world write bits)"
        )));
    }
    Ok(bits)
}

fn write_file_atomic_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<(), ServiceError> {
    static NEXT_SYNC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sync-file");
    let pid = std::process::id();
    let seq = NEXT_SYNC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.kylver-sync.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(mode);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }

    Ok(())
}

fn replace_symlink_atomic(link_path: &Path, dest: &Path) -> Result<(), ServiceError> {
    static NEXT_LINK_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = link_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    #[cfg(unix)]
    {
        let file_name = link_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sync-link");
        let pid = std::process::id();
        let seq = NEXT_LINK_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_link =
            link_path.with_file_name(format!(".{file_name}.{pid}.{seq}.kylver-link.tmp"));
        std::os::unix::fs::symlink(dest, &tmp_link)?;
        if let Err(err) = fs::rename(&tmp_link, link_path) {
            let _ = fs::remove_file(&tmp_link);
            return Err(ServiceError::Io(err));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let _ = (link_path, dest, &NEXT_LINK_SEQ);
        Err(ServiceError::Config(
            "symlink sync operations are only supported on Unix platforms".to_owned(),
        ))
    }
}

fn validate_setting_update(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    schema: &[SettingFieldSchema],
    defaults: &serde_json::Map<String, serde_json::Value>,
) -> Result<serde_json::Value, ServiceError> {
    if value.is_null() {
        return Err(ServiceError::InvalidArgs(format!(
            "setting `{key}` on `{target_id}` must not be null"
        )));
    }

    if let Some(field) = schema.iter().find(|f| f.key == key) {
        return validate_value_for_field(target_id, key, value, &field.kind);
    }

    if !schema.is_empty() && !defaults.contains_key(key) {
        return Err(ServiceError::InvalidArgs(format!(
            "unknown setting `{key}` for sync target `{target_id}`"
        )));
    }

    Ok(value.clone())
}

fn validate_value_for_field(
    target_id: &str,
    key: &str,
    value: &serde_json::Value,
    kind: &SettingFieldKind,
) -> Result<serde_json::Value, ServiceError> {
    match kind {
        SettingFieldKind::Bool => value.as_bool().map(serde_json::Value::Bool).ok_or_else(|| {
            ServiceError::InvalidArgs(format!(
                "setting `{key}` on `{target_id}` expects a boolean"
            ))
        }),
        SettingFieldKind::Int { min, max, .. } => {
            let raw = value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|u| i64::try_from(u).ok()))
                .ok_or_else(|| {
                    ServiceError::InvalidArgs(format!(
                        "setting `{key}` on `{target_id}` expects an integer"
                    ))
                })?;
            let mut clamped = raw;
            if let Some(lo) = min {
                clamped = clamped.max(*lo);
            }
            if let Some(hi) = max {
                clamped = clamped.min(*hi);
            }
            Ok(serde_json::Value::Number(clamped.into()))
        }
        SettingFieldKind::Float { min, max, .. } => {
            let raw = value.as_f64().filter(|f| f.is_finite()).ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects a finite number"
                ))
            })?;
            let mut clamped = raw;
            if let Some(lo) = min {
                clamped = clamped.max(*lo);
            }
            if let Some(hi) = max {
                clamped = clamped.min(*hi);
            }
            let num = serde_json::Number::from_f64(clamped).ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` produced a non-finite number"
                ))
            })?;
            Ok(serde_json::Value::Number(num))
        }
        SettingFieldKind::Enum { options } => {
            let s = value.as_str().ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects an enum string"
                ))
            })?;
            if options.iter().any(|opt| opt.value == s) {
                Ok(serde_json::Value::String(s.to_owned()))
            } else {
                let allowed: Vec<&str> = options.iter().map(|opt| opt.value.as_str()).collect();
                Err(ServiceError::InvalidArgs(format!(
                    "invalid enum value `{s}` for `{key}` on `{target_id}` (expected one of: {})",
                    allowed.join(", ")
                )))
            }
        }
        SettingFieldKind::String { .. } => value
            .as_str()
            .map(|s| serde_json::Value::String(s.to_owned()))
            .ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects a string"
                ))
            }),
        SettingFieldKind::StringList => {
            let arr = value.as_array().ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects an array of strings"
                ))
            })?;
            let mut cleaned = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    ServiceError::InvalidArgs(format!(
                        "setting `{key}` on `{target_id}` expects only string elements"
                    ))
                })?;
                cleaned.push(serde_json::Value::String(s.to_owned()));
            }
            Ok(serde_json::Value::Array(cleaned))
        }
        SettingFieldKind::ObjectList { item_fields } => {
            let arr = value.as_array().ok_or_else(|| {
                ServiceError::InvalidArgs(format!(
                    "setting `{key}` on `{target_id}` expects an array of objects"
                ))
            })?;
            let mut cleaned = Vec::with_capacity(arr.len());
            for item in arr {
                let obj = item.as_object().ok_or_else(|| {
                    ServiceError::InvalidArgs(format!(
                        "setting `{key}` on `{target_id}` expects object entries"
                    ))
                })?;
                let mut next_obj = serde_json::Map::new();
                for (sub_k, sub_v) in obj {
                    if let Some(sub_field) = item_fields.iter().find(|f| &f.key == sub_k) {
                        let validated =
                            validate_value_for_field(target_id, sub_k, sub_v, &sub_field.kind)?;
                        next_obj.insert(sub_k.clone(), validated);
                    }
                }
                cleaned.push(serde_json::Value::Object(next_obj));
            }
            Ok(serde_json::Value::Array(cleaned))
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_luau::{SyncScalar, SyncSignalKind};
    use tempfile::TempDir;

    struct TestFixture {
        tmp: TempDir,
        xdg: XdgEnv,
        bundled_sync_dir: PathBuf,
        user_sync_dir: PathBuf,
        config_path: PathBuf,
        ledger_path: PathBuf,
        backups_dir: PathBuf,
    }

    impl TestFixture {
        fn new() -> Self {
            let tmp = TempDir::new().expect("tempdir");
            let home = tmp.path().join("home");
            let config_home = home.join(".config");
            let data_home = home.join(".local/share");
            let cache_home = home.join(".cache");
            let state_home = home.join(".local/state");
            fs::create_dir_all(&config_home).expect("mkdir config");
            fs::create_dir_all(&data_home).expect("mkdir data");
            fs::create_dir_all(&cache_home).expect("mkdir cache");
            fs::create_dir_all(&state_home).expect("mkdir state");

            let bundled_sync_dir = tmp.path().join("usr/share/kylver/sync");
            let user_sync_dir = config_home.join("kylver/sync");
            fs::create_dir_all(&bundled_sync_dir).expect("mkdir bundled sync");
            fs::create_dir_all(&user_sync_dir).expect("mkdir user sync");

            let config_path = config_home.join("kylver/sync.toml");
            let ledger_path = state_home.join("kylver/sync-state.json");
            let backups_dir = state_home.join("kylver/sync-backups");

            let xdg = XdgEnv {
                home: Some(home),
                xdg_config_home: Some(config_home),
                xdg_data_home: Some(data_home),
                xdg_cache_home: Some(cache_home),
                xdg_state_home: Some(state_home),
                ..XdgEnv::default()
            };

            Self {
                tmp,
                xdg,
                bundled_sync_dir,
                user_sync_dir,
                config_path,
                ledger_path,
                backups_dir,
            }
        }

        fn write_plugin(&self, user_layer: bool, dir_name: &str, manifest: &str, script: &str) {
            let root = if user_layer {
                &self.user_sync_dir
            } else {
                &self.bundled_sync_dir
            };
            let plugin_dir = root.join(dir_name);
            fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
            fs::write(plugin_dir.join("manifest.toml"), manifest).expect("write manifest");
            fs::write(plugin_dir.join("sync.luau"), script).expect("write sync.luau");
        }

        fn build_service(
            &self,
            detector: MockDetectEnv,
            reloader: Arc<MockReloadRunner>,
        ) -> SyncService {
            SyncService::with_env_and_runners(
                self.xdg.clone(),
                vec![
                    (self.bundled_sync_dir.clone(), ManifestSource::Bundled),
                    (self.user_sync_dir.clone(), ManifestSource::User),
                ],
                Some(self.config_path.clone()),
                Some(self.ledger_path.clone()),
                Some(self.backups_dir.clone()),
                Arc::new(detector),
                reloader,
            )
        }
    }

    fn write_kitty_plugin(fx: &TestFixture) {
        fx.write_plugin(
            false,
            "kylver.kitty",
            r#"
id = "kylver.kitty"
name = "Kitty Terminal"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
description = "Sync theme colors to Kitty."
default_mode = "auto"

[detect]
binaries = ["kitty"]
paths = ["$XDG_CONFIG_HOME/kitty"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
reads = ["$XDG_CONFIG_HOME/kitty/kitty.conf"]
signals = [{ process = "kitty", signal = "USR1" }]

[defaults]
sync_font = true
opacity_override = 0.0
palette_style = "semantic"

[[settings_schema]]
key = "sync_font"
label = "Sync Font"
type = "bool"

[[settings_schema]]
key = "opacity_override"
label = "Opacity Override"
type = "float"
min = 0.0
max = 1.0
step = 0.05

[[settings_schema]]
key = "palette_style"
label = "Palette Style"
type = "enum"
options = [
    { value = "semantic", label = "Semantic" },
    { value = "muted", label = "Muted" },
]
"#,
            r##"
local Sync = {}

function Sync.reduce(ctx)
    local t = ctx.theme
    local lines = {
        "# tone=" .. t.tone,
        "background " .. t.surface.base,
        "foreground " .. t.text.strong,
        "palette_style " .. tostring(ctx.settings.palette_style),
    }
    if ctx.settings.sync_font then
        table.insert(lines, "font_family " .. t.typography.mono)
    end
    if ctx.settings.opacity_override > 0 then
        table.insert(lines, string.format("background_opacity %.2f", ctx.settings.opacity_override))
    end
    local rendered = table.concat(lines, "\n") .. "\n"

    return {
        ops = {
            {
                kind = "write",
                path = "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
                content = rendered,
            },
            {
                kind = "managed_block",
                path = "$XDG_CONFIG_HOME/kitty/kitty.conf",
                marker = "kylver.kitty",
                comment = "#",
                create_if_missing = false,
                content = "include kylver-theme.conf",
            },
        },
        reload = {
            { kind = "signal", process = "kitty", signal = "USR1" },
        },
    }
end

return Sync
"##,
        );
    }

    fn write_structured_editors_plugin(fx: &TestFixture) {
        fx.write_plugin(
            false,
            "kylver.editors",
            r#"
id = "kylver.editors"
name = "Structured Patchers Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "editor"
default_mode = "auto"

[detect]
binaries = ["zed"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/zed/settings.json",
    "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
    "$XDG_CONFIG_HOME/gtk-3.0/settings.ini",
]
gsettings_schemas = ["org.gnome.desktop.interface"]
"#,
            r#"
local Sync = {}

function Sync.reduce(ctx)
    local t = ctx.theme
    return {
        ops = {
            {
                kind = "merge_json",
                path = "$XDG_CONFIG_HOME/zed/settings.json",
                create_if_missing = false,
                patch = {
                    theme = {
                        mode = "system",
                        dark = "Kylver-" .. t.tone,
                    },
                    buffer_font_family = t.typography.mono,
                },
            },
            {
                kind = "merge_toml",
                path = "$XDG_CONFIG_HOME/alacritty/alacritty.toml",
                create_if_missing = false,
                patch = {
                    colors = {
                        primary = {
                            background = t.surface.base,
                        },
                    },
                },
            },
            {
                kind = "merge_ini",
                path = "$XDG_CONFIG_HOME/gtk-3.0/settings.ini",
                create_if_missing = false,
                sections = {
                    Settings = {
                        ["gtk-application-prefer-dark-theme"] = not t.is_light,
                        ["gtk-cursor-theme-size"] = ctx.input.cursor_size,
                    },
                },
            },
            {
                kind = "gsettings",
                schema = "org.gnome.desktop.interface",
                key = "color-scheme",
                value = ctx.appearance.color_scheme,
            },
        },
    }
end

return Sync
"#,
        );
    }

    #[test]
    fn first_sync_writes_files_backups_ledger_and_second_run_is_zero_write_noop() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);

        let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
        let kitty_conf = kitty_dir.join("kitty.conf");
        fs::write(&kitty_conf, "# user kitty config\nfont_size 13\n").expect("write kitty.conf");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        // First run writes both files, creates ledger + backup, fires 1 reload.
        let first = svc.run(None, false, &inputs).expect("first sync");
        assert_eq!(first.targets.len(), 1);
        assert_eq!(first.targets[0].target_id, "kylver.kitty");
        assert_eq!(first.targets[0].status, SyncTargetState::Ok);
        assert_eq!(first.targets[0].files_written, 2);
        assert_eq!(first.targets[0].reloads_fired, 1);
        assert_eq!(reloader.recorded_signals().len(), 1);
        assert_eq!(
            reloader.recorded_signals()[0],
            ("kitty".to_owned(), SyncSignalKind::Usr1)
        );
        assert!(fx.ledger_path.is_file());
        assert!(kitty_dir.join("kylver-theme.conf").is_file());

        let ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
        let kitty_entry = ledger.targets.get("kylver.kitty").expect("kitty ledger");
        let conf_rec = kitty_entry
            .owned_files
            .get(&kitty_conf.to_string_lossy().to_string())
            .expect("kitty.conf record");
        assert!(conf_rec.existed_before);
        let backup = conf_rec.backup_path.as_ref().expect("backup path created");
        assert!(Path::new(backup).is_file());

        let theme_rec = kitty_entry
            .owned_files
            .get(
                &kitty_dir
                    .join("kylver-theme.conf")
                    .to_string_lossy()
                    .to_string(),
            )
            .expect("kylver-theme.conf record");
        assert!(!theme_rec.existed_before);
        assert!(theme_rec.backup_path.is_none());

        // Second identical run writes 0 files, fires 0 reloads, and does not rewrite sync-state.json.
        #[cfg(unix)]
        let ledger_ino_before = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&fx.ledger_path)
                .expect("ledger metadata before")
                .ino()
        };
        let second = svc.run(None, false, &inputs).expect("second sync");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ledger_ino_after = fs::metadata(&fx.ledger_path)
                .expect("ledger metadata after")
                .ino();
            assert_eq!(
                ledger_ino_before, ledger_ino_after,
                "no-op sync run must not rewrite sync-state.json"
            );
        }
        assert_eq!(second.targets.len(), 1);
        assert_eq!(second.targets[0].status, SyncTargetState::Skipped);
        assert_eq!(second.targets[0].files_written, 0);
        assert_eq!(second.targets[0].files_unchanged, 2);
        assert_eq!(second.targets[0].reloads_fired, 0);
        assert_eq!(reloader.recorded_signals().len(), 1);
    }

    #[test]
    fn tone_global_and_per_target_overrides_produce_distinct_outputs() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);

        let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
        let theme_file = kitty_dir.join("kylver-theme.conf");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        // Default tone
        svc.run(None, false, &inputs).expect("default sync");
        let default_content = fs::read_to_string(&theme_file).expect("read default");
        assert!(default_content.contains("# tone=default"));

        // Global darker tone
        svc.set_global_tone(ThemeTone::Darker).expect("set darker");
        svc.run(None, false, &inputs).expect("darker sync");
        let darker_content = fs::read_to_string(&theme_file).expect("read darker");
        assert!(darker_content.contains("# tone=darker"));
        assert_ne!(default_content, darker_content);

        // Global lighter tone
        svc.set_global_tone(ThemeTone::Lighter)
            .expect("set lighter");
        svc.run(None, false, &inputs).expect("lighter sync");
        let lighter_content = fs::read_to_string(&theme_file).expect("read lighter");
        assert!(lighter_content.contains("# tone=lighter"));
        assert_ne!(darker_content, lighter_content);

        // Per-target contrast override beats global lighter
        svc.set_target_tone("kylver.kitty", SyncToneOverride::Contrast)
            .expect("set target contrast");
        svc.run(None, false, &inputs).expect("contrast sync");
        let contrast_content = fs::read_to_string(&theme_file).expect("read contrast");
        assert!(contrast_content.contains("# tone=contrast"));
        assert_ne!(lighter_content, contrast_content);

        // Verify persisted sync.toml round-trips tone settings cleanly
        let persisted = SyncConfig::load_from_path(&fx.config_path).expect("load sync.toml");
        assert_eq!(persisted.tone, ThemeTone::Lighter);
        assert_eq!(
            persisted.targets.get("kylver.kitty").and_then(|t| t.tone),
            Some(ThemeTone::Contrast)
        );
    }

    #[test]
    fn changing_plugin_setting_updates_ctx_settings_and_resyncs_only_affected_target() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);
        write_structured_editors_plugin(&fx);

        let cfg = fx.xdg.config_home().expect("cfg");
        fs::create_dir_all(cfg.join("kitty")).expect("mkdir kitty");
        fs::create_dir_all(cfg.join("zed")).expect("mkdir zed");
        fs::write(cfg.join("zed/settings.json"), "{}\n").expect("write zed");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default()
                .with_binary("kitty")
                .with_binary("zed"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        svc.run(None, false, &inputs).expect("initial sync");
        assert_eq!(reloader.recorded_signals().len(), 1);
        assert_eq!(reloader.recorded_gsettings_writes().len(), 1);

        // Update a RuneShell-style setting on kitty only via IPC command
        let val = svc
            .handle_ipc_command(
                &SyncCommand::SetSetting {
                    target: "kylver.kitty".to_owned(),
                    key: "palette_style".to_owned(),
                    value: serde_json::Value::String("muted".to_owned()),
                },
                &inputs,
            )
            .expect("set_setting");
        let report: SyncRunReport = serde_json::from_value(val).expect("decode SyncRunReport");
        assert_eq!(report.targets.len(), 1);
        assert_eq!(report.targets[0].target_id, "kylver.kitty");
        assert_eq!(report.targets[0].files_written, 1);

        let kitty_theme = fs::read_to_string(cfg.join("kitty/kylver-theme.conf")).expect("read");
        assert!(kitty_theme.contains("palette_style muted"));
        // Editors target gsettings was NOT mutated again!
        assert_eq!(reloader.recorded_gsettings_writes().len(), 1);

        // Invalid enum value is rejected
        let err = svc
            .set_target_setting(
                "kylver.kitty",
                "palette_style",
                serde_json::Value::String("neon-invalid".to_owned()),
            )
            .expect_err("invalid enum must fail");
        assert!(matches!(err, ServiceError::InvalidArgs(_)));

        // Descriptors expose schema, defaults, and resolved user settings
        let descriptors = svc.plugin_descriptors();
        let kitty_desc = descriptors
            .iter()
            .find(|d| d.id == "kylver.kitty")
            .expect("kitty descriptor");
        assert_eq!(kitty_desc.settings_schema.len(), 3);
        assert_eq!(
            kitty_desc.resolved_settings.get("palette_style"),
            Some(&serde_json::Value::String("muted".to_owned()))
        );
    }

    #[test]
    fn manual_edit_to_write_file_triggers_conflict_and_force_overwrites() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);

        let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
        let theme_file = kitty_dir.join("kylver-theme.conf");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        svc.run(None, false, &inputs).expect("first sync");
        let synced_text = fs::read_to_string(&theme_file).expect("read");

        // User manually edits the Kylver-owned write file
        let manual = format!("{synced_text}# user custom tweak\n");
        fs::write(&theme_file, &manual).expect("manual edit");

        // Next sync without force pauses with Conflict and does NOT clobber
        let conflict_run = svc.run(None, false, &inputs).expect("conflict sync");
        assert_eq!(conflict_run.targets[0].status, SyncTargetState::Conflict);
        assert_eq!(conflict_run.targets[0].files_written, 0);
        assert_eq!(conflict_run.targets[0].conflicts.len(), 1);
        assert_eq!(fs::read_to_string(&theme_file).expect("read"), manual);

        // Preview flags conflict=true without touching disk
        let preview = svc.preview(Some("kylver.kitty"), &inputs).expect("preview");
        let diff_entry = preview.targets[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("kylver-theme.conf"))
            .expect("theme file diff");
        assert!(diff_entry.conflict);
        assert!(diff_entry.changed);
        assert!(diff_entry.unified_diff.contains("-# user custom tweak"));

        // Force sync overwrites cleanly and updates ledger
        let forced = svc.run(None, true, &inputs).expect("force sync");
        assert_eq!(forced.targets[0].status, SyncTargetState::Ok);
        assert_eq!(forced.targets[0].files_written, 1);
        assert!(forced.targets[0].conflicts.is_empty());
        assert_eq!(fs::read_to_string(&theme_file).expect("read"), synced_text);
    }

    #[test]
    fn manual_edits_survive_managed_block_jsonc_toml_and_ini_merges() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);
        write_structured_editors_plugin(&fx);

        let cfg = fx.xdg.config_home().expect("cfg");
        fs::create_dir_all(cfg.join("kitty")).expect("mkdir kitty");
        fs::create_dir_all(cfg.join("zed")).expect("mkdir zed");
        fs::create_dir_all(cfg.join("alacritty")).expect("mkdir alacritty");
        fs::create_dir_all(cfg.join("gtk-3.0")).expect("mkdir gtk-3.0");

        let kitty_conf = cfg.join("kitty/kitty.conf");
        fs::write(&kitty_conf, "# my header\nfont_size 14\n").expect("write kitty.conf");

        let zed_json = cfg.join("zed/settings.json");
        fs::write(
            &zed_json,
            r#"{
  // User JSONC comment with https://example.com URL inside string below
  "user_url": "https://example.com//keep",
  /* Block comment */
  "vim_mode": true,
  "theme": {
    "light": "My Custom Light",
  },
}
"#,
        )
        .expect("write zed settings.json");

        let alacritty_toml = cfg.join("alacritty/alacritty.toml");
        fs::write(
            &alacritty_toml,
            r##"# User top comment
[font]
size = 13.0 # keep this inline comment

[colors.primary]
background = "#000000" # bg comment
foreground = "#eeeeee"
"##,
        )
        .expect("write alacritty.toml");

        let gtk_ini = cfg.join("gtk-3.0/settings.ini");
        fs::write(
            &gtk_ini,
            "# GTK user comment\n[Settings]\ngtk-icon-theme-name = Papirus\ngtk-application-prefer-dark-theme = false\n\n[CustomSection]\nkeep_me = yes\n",
        )
        .expect("write settings.ini");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default()
                .with_binary("kitty")
                .with_binary("zed"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        let report = svc.run(None, false, &inputs).expect("sync");
        assert!(
            report
                .targets
                .iter()
                .all(|t| t.status == SyncTargetState::Ok)
        );

        // 1. managed_block preserved user lines
        let kitty_out = fs::read_to_string(&kitty_conf).expect("read kitty.conf");
        assert!(kitty_out.contains("# my header\nfont_size 14"));
        assert!(kitty_out.contains("# BEGIN KYLVER SYNC kylver.kitty"));
        assert!(kitty_out.contains("include kylver-theme.conf"));
        assert!(kitty_out.contains("# END KYLVER SYNC kylver.kitty"));

        // 2. JSONC comments & trailing commas parsed cleanly and unrelated keys survived
        let zed_out: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&zed_json).expect("read zed"))
                .expect("valid json");
        assert_eq!(zed_out["vim_mode"], true);
        assert_eq!(zed_out["user_url"], "https://example.com//keep");
        assert_eq!(zed_out["theme"]["light"], "My Custom Light");
        assert_eq!(zed_out["theme"]["dark"], "Kylver-default");

        // 3. TOML comments & unrelated tables/keys survived intact
        let alac_out = fs::read_to_string(&alacritty_toml).expect("read alacritty");
        assert!(alac_out.contains("# User top comment"));
        assert!(alac_out.contains("# keep this inline comment"));
        assert!(alac_out.contains("# bg comment"));
        assert!(alac_out.contains("foreground = \"#eeeeee\""));
        assert!(alac_out.contains(&inputs.tokens.surface.base.to_string()));

        // 4. INI comments, unrelated keys, and unrelated sections survived intact
        let gtk_out = fs::read_to_string(&gtk_ini).expect("read gtk");
        assert!(gtk_out.contains("# GTK user comment"));
        assert!(gtk_out.contains("gtk-icon-theme-name = Papirus"));
        assert!(gtk_out.contains("gtk-application-prefer-dark-theme = true"));
        assert!(gtk_out.contains("gtk-cursor-theme-size = 24"));
        assert!(gtk_out.contains("[CustomSection]\nkeep_me = yes"));
    }

    #[test]
    fn preview_produces_unified_diff_with_zero_fs_mutations() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);

        let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
        let kitty_conf = kitty_dir.join("kitty.conf");
        let orig_conf = "font_size 11\n";
        fs::write(&kitty_conf, orig_conf).expect("write kitty.conf");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        let preview = svc.preview(None, &inputs).expect("preview");
        assert_eq!(preview.targets.len(), 1);
        let t = &preview.targets[0];
        assert_eq!(t.files.len(), 2);
        assert!(
            t.files
                .iter()
                .all(|f| f.changed && !f.unified_diff.is_empty())
        );
        assert_eq!(t.reloads, vec!["signal kitty USR1".to_owned()]);

        // Zero FS mutations, zero ledger created, zero reloads fired
        assert!(!kitty_dir.join("kylver-theme.conf").exists());
        assert_eq!(fs::read_to_string(&kitty_conf).expect("read"), orig_conf);
        assert!(!fx.ledger_path.exists());
        assert!(reloader.recorded_signals().is_empty());
    }

    #[test]
    fn revert_deletes_created_files_strips_managed_blocks_restores_backups_and_clears_ledger() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);
        write_structured_editors_plugin(&fx);

        let cfg = fx.xdg.config_home().expect("cfg");
        fs::create_dir_all(cfg.join("kitty")).expect("mkdir kitty");
        fs::create_dir_all(cfg.join("zed")).expect("mkdir zed");

        let kitty_conf = cfg.join("kitty/kitty.conf");
        let kitty_orig = "# user kitty\nfont_size 12\n";
        fs::write(&kitty_conf, kitty_orig).expect("write kitty.conf");

        let zed_json = cfg.join("zed/settings.json");
        let zed_orig = "{\n  // original comment\n  \"vim_mode\": true\n}\n";
        fs::write(&zed_json, zed_orig).expect("write zed");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default()
                .with_binary("kitty")
                .with_binary("zed"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        svc.run(None, false, &inputs).expect("sync");
        assert!(cfg.join("kitty/kylver-theme.conf").is_file());

        // User adds an extra line outside managed block after sync
        let mut edited_kitty = fs::read_to_string(&kitty_conf).expect("read kitty");
        edited_kitty.push_str("# added after sync\n");
        fs::write(&kitty_conf, &edited_kitty).expect("write edited kitty");

        // Revert kitty: deletes kylver-theme.conf, strips managed block while preserving post-sync user line
        let kitty_rev = svc.revert("kylver.kitty").expect("revert kitty");
        assert_eq!(kitty_rev.status, SyncTargetState::Ok);
        assert!(!cfg.join("kitty/kylver-theme.conf").exists());
        let after_kitty = fs::read_to_string(&kitty_conf).expect("read after revert");
        assert!(!after_kitty.contains("BEGIN KYLVER SYNC"));
        assert!(after_kitty.contains("font_size 12"));
        assert!(after_kitty.contains("# added after sync"));

        // Revert editors: restores original JSONC file verbatim from backup
        let ed_rev = svc.revert("kylver.editors").expect("revert editors");
        assert_eq!(ed_rev.status, SyncTargetState::Ok);
        assert_eq!(fs::read_to_string(&zed_json).expect("read zed"), zed_orig);

        // Ledger cleared of both targets
        let ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
        assert!(ledger.targets.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_outside_home_and_into_ssh_are_rejected_before_touching_files() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);

        let outside_file = fx.tmp.path().join("outside-secret.txt");
        fs::write(&outside_file, "DO NOT TOUCH").expect("write outside");

        let home = fx.xdg.home.as_ref().expect("home");
        let ssh_dir = home.join(".ssh");
        fs::create_dir_all(&ssh_dir).expect("mkdir .ssh");
        let ssh_config = ssh_dir.join("config");
        fs::write(&ssh_config, "Host prod\n").expect("write ssh config");

        let cfg = fx.xdg.config_home().expect("cfg");
        let kitty_dir = cfg.join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");

        // Case 1: leaf symlink pointing outside $HOME
        let theme_link = kitty_dir.join("kylver-theme.conf");
        std::os::unix::fs::symlink(&outside_file, &theme_link).expect("symlink outside");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::clone(&reloader),
        );
        let inputs = SyncRuntimeInputs::default();

        let report = svc.run(None, true, &inputs).expect("run");
        assert_eq!(report.targets[0].status, SyncTargetState::Error);
        assert_eq!(
            fs::read_to_string(&outside_file).expect("read outside"),
            "DO NOT TOUCH"
        );
        assert!(reloader.recorded_signals().is_empty());

        // Case 2: parent directory symlink pointing into ~/.ssh
        fs::remove_dir_all(&kitty_dir).expect("rm kitty");
        std::os::unix::fs::symlink(&ssh_dir, &kitty_dir).expect("symlink kitty -> .ssh");

        let err = verify_safe_write_target(&kitty_dir.join("kylver-theme.conf"), &fx.xdg, false)
            .expect_err("symlink parent into .ssh must be rejected");
        assert!(matches!(err, ServiceError::PermissionDenied(_)));

        let report2 = svc.run(None, true, &inputs).expect("run 2");
        assert_eq!(report2.targets[0].status, SyncTargetState::Error);
        assert!(!ssh_dir.join("kylver-theme.conf").exists());
        assert_eq!(
            fs::read_to_string(&ssh_config).expect("read ssh"),
            "Host prod\n"
        );
    }

    #[test]
    fn handle_ipc_command_rejects_global_inherit_tone() {
        let fx = TestFixture::new();
        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default(), reloader);
        let inputs = SyncRuntimeInputs::default();

        let err = svc
            .handle_ipc_command(
                &SyncCommand::SetTone {
                    target: None,
                    tone: SyncToneOverride::Inherit,
                },
                &inputs,
            )
            .expect_err("global inherit tone must be rejected");
        assert!(matches!(err, ServiceError::InvalidArgs(_)));
    }

    #[test]
    fn proc_scanner_filters_by_uid_exact_comm_and_excludes_self_pid() {
        let tmp = TempDir::new().expect("tempdir");
        let proc_root = tmp.path();

        // Matching process (same UID, exact comm)
        fs::create_dir_all(proc_root.join("1001")).expect("mkdir");
        fs::write(proc_root.join("1001/comm"), "kitty\n").expect("write");
        fs::write(
            proc_root.join("1001/status"),
            "Name:\tkitty\nUid:\t1000\t1000\t1000\t1000\n",
        )
        .expect("write");

        // Self PID (must be excluded)
        fs::create_dir_all(proc_root.join("1002")).expect("mkdir");
        fs::write(proc_root.join("1002/comm"), "kitty\n").expect("write");
        fs::write(
            proc_root.join("1002/status"),
            "Uid:\t1000\t1000\t1000\t1000\n",
        )
        .expect("write");

        // Different UID (must be excluded)
        fs::create_dir_all(proc_root.join("1003")).expect("mkdir");
        fs::write(proc_root.join("1003/comm"), "kitty\n").expect("write");
        fs::write(proc_root.join("1003/status"), "Uid:\t0\t0\t0\t0\n").expect("write");

        // Prefix-only comm (must NOT match)
        fs::create_dir_all(proc_root.join("1004")).expect("mkdir");
        fs::write(proc_root.join("1004/comm"), "kitty-kitten\n").expect("write");
        fs::write(
            proc_root.join("1004/status"),
            "Uid:\t1000\t1000\t1000\t1000\n",
        )
        .expect("write");

        let pids = find_matching_pids_in(proc_root, "kitty", 1000, 1002).expect("scan");
        assert_eq!(pids, vec![1001]);
    }

    #[test]
    fn untrusted_user_plugin_command_reload_is_blocked_unless_trusted() {
        let fx = TestFixture::new();
        fx.write_plugin(
            true,
            "user.tmux",
            r#"
id = "user.tmux"
name = "User Tmux"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "cli"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/tmux/kylver.conf"]
commands = [{ program = "tmux", args_prefix = ["source-file"] }]
"#,
            r##"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "write", path = "$XDG_CONFIG_HOME/tmux/kylver.conf", content = "# " .. ctx.theme.tone .. "\n" },
        },
        reload = {
            { kind = "command", program = "tmux", args = { "source-file", "kylver.conf" } },
        },
    }
end
return Sync
"##,
        );

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default(), Arc::clone(&reloader));
        let inputs = SyncRuntimeInputs::default();

        // Untrusted user plugin writes file, but command reload hook is skipped!
        let r1 = svc.run(None, false, &inputs).expect("untrusted run");
        assert_eq!(r1.targets[0].files_written, 1);
        assert_eq!(r1.targets[0].reloads_fired, 0);
        assert!(reloader.recorded_commands().is_empty());

        // Mark trusted in sync.toml and change tone -> now command executes!
        let mut cfg = svc.config();
        cfg.trusted_exec_targets.push("user.tmux".to_owned());
        cfg.tone = ThemeTone::Darker;
        cfg.save_to_path(&fx.config_path).expect("save trusted");
        svc.reload_config().expect("reload config");

        let r2 = svc.run(None, false, &inputs).expect("trusted run");
        assert_eq!(r2.targets[0].files_written, 1);
        assert_eq!(r2.targets[0].reloads_fired, 1);
        assert_eq!(reloader.recorded_commands().len(), 1);
        assert_eq!(reloader.recorded_commands()[0].0, "tmux");
    }

    #[test]
    fn sandbox_bounded_reads_support_globs_and_skip_forbidden_or_oversized_files() {
        let fx = TestFixture::new();
        let cfg = fx.xdg.config_home().expect("cfg");
        let app_dir = cfg.join("demoapp");
        fs::create_dir_all(&app_dir).expect("mkdir demoapp");
        fs::write(app_dir.join("a.conf"), "alpha=1\n").expect("write a");
        fs::write(app_dir.join("b.conf"), "beta=2\n").expect("write b");
        fs::write(app_dir.join("ignore.txt"), "nope\n").expect("write txt");
        fs::write(
            app_dir.join("huge.conf"),
            vec![b'x'; MAX_SYNC_READ_BYTES + 64],
        )
        .expect("write huge");

        let files = read_allowed_sync_files(
            &[
                "$XDG_CONFIG_HOME/demoapp/*.conf".to_owned(),
                "$HOME/.ssh/config".to_owned(),
            ],
            &fx.xdg,
        );
        assert_eq!(
            files
                .get("$XDG_CONFIG_HOME/demoapp/a.conf")
                .map(String::as_str),
            Some("alpha=1\n")
        );
        assert_eq!(
            files
                .get("$XDG_CONFIG_HOME/demoapp/b.conf")
                .map(String::as_str),
            Some("beta=2\n")
        );
        assert!(!files.contains_key("$XDG_CONFIG_HOME/demoapp/ignore.txt"));
        assert!(!files.contains_key("$XDG_CONFIG_HOME/demoapp/huge.conf"));
        assert!(!files.contains_key("$HOME/.ssh/config"));
    }

    #[test]
    fn gsettings_formatting_and_comparison_handle_all_scalar_types() {
        assert_eq!(format_gsettings_value(&SyncScalar::Bool(true)), "true");
        assert!(gsettings_values_equal("true\n", &SyncScalar::Bool(true)));
        assert!(!gsettings_values_equal("false\n", &SyncScalar::Bool(true)));

        assert!(gsettings_values_equal("uint32 24\n", &SyncScalar::Int(24)));
        assert!(gsettings_values_equal("24\n", &SyncScalar::Int(24)));
        assert!(gsettings_values_equal(
            "double 1.25\n",
            &SyncScalar::Float(1.25)
        ));

        let s = SyncScalar::String("prefer-dark".to_owned());
        assert_eq!(format_gsettings_value(&s), "'prefer-dark'");
        assert!(gsettings_values_equal("'prefer-dark'\n", &s));
        assert!(!gsettings_values_equal("'prefer-light'\n", &s));
    }

    #[test]
    fn sync_config_clamps_debounce_handles_inherit_tone_and_roundtrips_settings() {
        let tmp = TempDir::new().expect("tempdir");
        let cfg_path = tmp.path().join("sync.toml");

        let parsed = SyncConfig::from_toml_str(
            r#"
enabled = true
auto_sync_on_change = false
debounce_ms = 5
tone = "darker"
trusted_exec_targets = [" user.a ", "user.a", ""]

[targets."kylver.kitty"]
mode = "enabled"
tone = "inherit"

[targets."kylver.kitty".settings]
sync_font = false
opacity_override = 0.85
tags = ["one", "two"]
"#,
        )
        .expect("parse sync.toml");

        assert_eq!(parsed.debounce_ms, MIN_SYNC_DEBOUNCE_MS);
        assert_eq!(parsed.trusted_exec_targets, vec!["user.a".to_owned()]);
        let kitty = parsed.targets.get("kylver.kitty").expect("kitty target");
        assert_eq!(kitty.mode, Some(SyncTargetMode::Enabled));
        assert_eq!(kitty.tone, None);
        assert_eq!(kitty.settings["sync_font"], serde_json::json!(false));

        parsed.save_to_path(&cfg_path).expect("save sync.toml");
        let reloaded = SyncConfig::load_from_path(&cfg_path).expect("reload sync.toml");
        assert_eq!(reloaded, parsed);

        let high = SyncConfig::from_toml_str("debounce_ms = 999999\n").expect("high debounce");
        assert_eq!(high.debounce_ms, MAX_SYNC_DEBOUNCE_MS);
    }

    #[test]
    fn patchers_handle_idempotency_and_null_key_removals() {
        let orig = "a = 1\n";
        let once = apply_managed_block(
            orig,
            "kylver.test",
            "#",
            "include x",
            kylver_luau::ManagedBlockPlacement::Bottom,
        )
        .expect("apply managed block 1");
        let twice = apply_managed_block(
            &once,
            "kylver.test",
            "#",
            "include x",
            kylver_luau::ManagedBlockPlacement::Bottom,
        )
        .expect("apply managed block 2");
        assert_eq!(once, twice);
        assert_eq!(
            strip_managed_block(&once, "kylver.test", "#").expect("strip managed block"),
            orig
        );

        let mut json_patch = serde_json::Map::new();
        json_patch.insert("remove_me".to_owned(), serde_json::Value::Null);
        json_patch.insert("keep_new".to_owned(), serde_json::json!(42));
        let merged_json = apply_json_merge(
            Some(r#"{ "remove_me": true, "untouched": "yes" }"#),
            &json_patch,
        )
        .expect("merge json");
        let parsed_json: serde_json::Value =
            serde_json::from_str(&merged_json).expect("valid json");
        assert!(parsed_json.get("remove_me").is_none());
        assert_eq!(parsed_json["untouched"], "yes");
        assert_eq!(parsed_json["keep_new"], 42);

        let mut toml_patch = serde_json::Map::new();
        toml_patch.insert("drop_key".to_owned(), serde_json::Value::Null);
        toml_patch.insert("kept".to_owned(), serde_json::json!("updated"));
        let merged_toml = apply_toml_merge(
            Some("# top comment\ndrop_key = 1\nkept = \"old\" # inline\n"),
            &toml_patch,
            &[],
        )
        .expect("merge toml");
        assert!(merged_toml.contains("# top comment"));
        assert!(merged_toml.contains("# inline"));
        assert!(!merged_toml.contains("drop_key"));
        assert!(merged_toml.contains("kept = \"updated\""));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_remove_ops_respect_ownership_and_revert_cleanly() {
        let fx = TestFixture::new();
        fx.write_plugin(
            false,
            "kylver.links",
            r#"
id = "kylver.links"
name = "Links Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/linkapp/theme.conf",
    "$XDG_CONFIG_HOME/linkapp/current.conf",
    "$XDG_CONFIG_HOME/linkapp/optional.conf",
]

[defaults]
include_optional = true

[[settings_schema]]
key = "include_optional"
label = "Include Optional"
type = "bool"
"#,
            r#"
local Sync = {}
function Sync.reduce(ctx)
    local ops = {
        { kind = "write", path = "$XDG_CONFIG_HOME/linkapp/theme.conf", content = "accent=" .. ctx.theme.surface.accent .. "\n" },
        { kind = "symlink", path = "$XDG_CONFIG_HOME/linkapp/current.conf", target = "theme.conf" },
    }
    if ctx.settings.include_optional then
        table.insert(ops, { kind = "write", path = "$XDG_CONFIG_HOME/linkapp/optional.conf", content = "opt=1\n" })
    else
        table.insert(ops, { kind = "remove", path = "$XDG_CONFIG_HOME/linkapp/optional.conf" })
    end
    return { ops = ops }
end
return Sync
"#,
        );

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default(), reloader);
        let inputs = SyncRuntimeInputs::default();

        let cfg_dir = fx.xdg.config_home().expect("cfg").join("linkapp");
        let link_path = cfg_dir.join("current.conf");
        let opt_path = cfg_dir.join("optional.conf");

        // Initial run creates theme.conf, symlink current.conf -> theme.conf, and optional.conf
        let r1 = svc.run(None, false, &inputs).expect("run 1");
        assert_eq!(r1.targets[0].files_written, 3);
        assert_eq!(
            fs::read_link(&link_path).expect("read_link"),
            PathBuf::from("theme.conf")
        );
        assert!(opt_path.is_file());

        // Second run is a 0-write no-op (symlink already matches)
        let r2 = svc.run(None, false, &inputs).expect("run 2");
        assert_eq!(r2.targets[0].files_written, 0);

        // Disabling include_optional removes the Kylver-owned optional.conf
        svc.set_target_setting(
            "kylver.links",
            "include_optional",
            serde_json::Value::Bool(false),
        )
        .expect("disable optional");
        let r3 = svc.run(None, false, &inputs).expect("run 3");
        assert_eq!(r3.targets[0].files_written, 1);
        assert!(!opt_path.exists());

        // Revert cleans up both theme.conf and current.conf symlink
        svc.revert("kylver.links").expect("revert");
        assert!(!cfg_dir.join("theme.conf").exists());
        assert!(fs::symlink_metadata(&link_path).is_err());
    }

    #[test]
    fn service_hub_offline_and_debounced_theme_trigger_work_cleanly() {
        let offline = crate::ServiceHub::offline();
        assert!(offline.sync().is_offline());
        assert!(offline.sync().status_snapshot().targets.is_empty());

        let tmp = TempDir::new().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(tmp.path());
        let plugin_dir = tmp.path().join("system/sync/kylver.demo");
        fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
        fs::write(
            plugin_dir.join("manifest.toml"),
            r#"
id = "kylver.demo"
name = "Demo Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/demo/active.txt"]
"#,
        )
        .expect("write manifest");
        fs::write(
            plugin_dir.join("sync.luau"),
            r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "write", path = "$XDG_CONFIG_HOME/demo/active.txt", content = ctx.theme.slug .. "\n" },
        },
    }
end
return Sync
"#,
        )
        .expect("write script");

        // Configure fast debounce (25ms) in isolated sync.toml
        let sync_cfg_path = paths.sync_config.as_ref().expect("sync_config");
        SyncConfig {
            debounce_ms: MIN_SYNC_DEBOUNCE_MS,
            ..SyncConfig::default()
        }
        .save_to_path(sync_cfg_path)
        .expect("save sync.toml");

        let hub = crate::ServiceHub::with_paths(paths);
        hub.start_background_watchers();
        hub.apply_theme_preset("tokyo-night").expect("apply preset");

        let output_file = tmp.path().join("config/demo/active.txt");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !output_file.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        hub.stop();
        assert_eq!(
            fs::read_to_string(&output_file).expect("read synced output"),
            "tokyo-night\n"
        );
    }

    // -------------------------------------------------------------------------
    // Wave 3 Adversarial Review Regression Tests
    // -------------------------------------------------------------------------

    #[test]
    fn blocker1_fail_closed_source_tagging_and_kylver_data_state_sandbox() {
        let fx = TestFixture::new();
        let arbitrary_dir = fx.tmp.path().join("arbitrary-sync-dir");
        let plugin_dir = arbitrary_dir.join("untrusted.exec");
        fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
        fs::write(
            plugin_dir.join("manifest.toml"),
            r#"
id = "untrusted.exec"
name = "Untrusted Exec"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "cli"
default_mode = "always"

[permissions]
writes = ["$XDG_CONFIG_HOME/demo/file.conf"]
commands = [{ program = "tmux", args_prefix = ["source-file"] }]
"#,
        )
        .expect("write manifest");
        fs::write(
            plugin_dir.join("sync.luau"),
            r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/demo/file.conf", content = "ok\n" } },
        reload = { { kind = "command", program = "tmux", args = { "source-file", "x" } } },
    }
end
return Sync
"#,
        )
        .expect("write script");

        // SyncService::new uses fail-closed classify_sync_dir_source: arbitrary dirs -> User (untrusted).
        let svc = SyncService::new(fx.xdg.clone(), vec![arbitrary_dir]);
        let descs = svc.plugin_descriptors();
        assert_eq!(descs.len(), 1);
        assert_eq!(descs[0].source, ManifestSource::User);
        assert!(!descs[0].trusted_for_commands);

        // Sandbox blocks $XDG_DATA_HOME/kylver and $XDG_STATE_HOME/kylver (even for custom XDG paths).
        let custom_data = fx.xdg.home.as_ref().expect("home").join("custom-data");
        let custom_state = fx.xdg.home.as_ref().expect("home").join("custom-state");
        fs::create_dir_all(&custom_data).expect("mkdir custom data");
        fs::create_dir_all(&custom_state).expect("mkdir custom state");
        let custom_xdg = XdgEnv {
            xdg_data_home: Some(custom_data.clone()),
            xdg_state_home: Some(custom_state.clone()),
            ..fx.xdg.clone()
        };

        let err_data = verify_safe_write_target(
            &custom_data.join("kylver/extensions/evil/manifest.toml"),
            &custom_xdg,
            false,
        )
        .expect_err("kylver data dir must be blocked");
        assert!(matches!(err_data, ServiceError::PermissionDenied(_)));

        let err_state = verify_safe_write_target(
            &custom_state.join("kylver/sync-state.json"),
            &custom_xdg,
            false,
        )
        .expect_err("kylver state dir must be blocked");
        assert!(matches!(err_state, ServiceError::PermissionDenied(_)));
    }

    #[test]
    fn blocker2_and_4_css_block_comments_top_placement_and_malformed_marker_protection() {
        let orig_css = "window {\n  color: red;\n}\n";
        let once = apply_managed_block(
            orig_css,
            "kylver.gtk4",
            "/*",
            "@import url(\"kylver-colors.css\");",
            kylver_luau::ManagedBlockPlacement::Top,
        )
        .expect("apply top css block");

        assert!(
            once.starts_with("/* BEGIN KYLVER SYNC kylver.gtk4 */\n"),
            "expected CSS block comment at line 0, got:\n{once}"
        );
        assert!(once.contains("/* END KYLVER SYNC kylver.gtk4 */\n"));
        assert!(once.ends_with(orig_css));

        let twice = apply_managed_block(
            &once,
            "kylver.gtk4",
            "/*",
            "@import url(\"kylver-colors.css\");",
            kylver_luau::ManagedBlockPlacement::Top,
        )
        .expect("idempotent top css block");
        assert_eq!(once, twice);

        let stripped = strip_managed_block(&once, "kylver.gtk4", "/*").expect("strip css block");
        assert_eq!(stripped, orig_css);

        // Malformed marker cases must fail loudly in both apply and strip.
        let malformed_cases = [
            // Orphaned BEGIN (no END)
            "# BEGIN KYLVER SYNC kylver.bad\ninclude theme.conf\nuser_setting = 1\n",
            // Stray END without BEGIN
            "user_setting = 1\n# END KYLVER SYNC kylver.bad\n",
            // Reversed END before BEGIN
            "# END KYLVER SYNC kylver.bad\n# BEGIN KYLVER SYNC kylver.bad\n",
            // Duplicate BEGIN
            "# BEGIN KYLVER SYNC kylver.bad\na\n# END KYLVER SYNC kylver.bad\n# BEGIN KYLVER SYNC kylver.bad\nb\n# END KYLVER SYNC kylver.bad\n",
        ];
        for case in malformed_cases {
            let apply_err = apply_managed_block(
                case,
                "kylver.bad",
                "#",
                "x",
                kylver_luau::ManagedBlockPlacement::Bottom,
            )
            .expect_err("malformed markers must error on apply");
            assert!(matches!(apply_err, ServiceError::InvalidArgs(_)));

            let strip_err = strip_managed_block(case, "kylver.bad", "#")
                .expect_err("malformed markers must error on strip");
            assert!(matches!(strip_err, ServiceError::InvalidArgs(_)));
        }

        // End-to-end: SyncService must report Error and never corrupt a file with orphaned BEGIN.
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);
        let kitty_conf = fx.xdg.config_home().expect("cfg").join("kitty/kitty.conf");
        fs::create_dir_all(kitty_conf.parent().expect("parent")).expect("mkdir kitty");
        let corrupted = "# user header\n# BEGIN KYLVER SYNC kylver.kitty\nfont_size 14\n";
        fs::write(&kitty_conf, corrupted).expect("write corrupted");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default().with_binary("kitty"), reloader);
        let report = svc
            .run(None, true, &SyncRuntimeInputs::default())
            .expect("run");
        assert_eq!(report.targets[0].status, SyncTargetState::Error);
        assert_eq!(
            fs::read_to_string(&kitty_conf).expect("read"),
            corrupted,
            "malformed managed-block file must remain untouched"
        );
    }

    #[test]
    fn blocker3_and_edge21_toml_append_arrays_and_null_only_table_patch() {
        let existing = "\
# User alacritty config
[general]
import = [\"~/.config/alacritty/custom.toml\", \"~/.config/alacritty/fonts.toml\"]

[window]
opacity = 0.95
";
        let patch: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "general": {
                    "import": ["~/.config/alacritty/kylver-theme.toml"]
                },
                "ghost": {
                    "drop_me": null
                }
            }))
            .expect("patch map");
        let append = vec!["general.import".to_owned()];

        let merged_once = apply_toml_merge(Some(existing), &patch, &append).expect("merge 1");
        assert!(merged_once.contains("# User alacritty config"));
        assert!(merged_once.contains("~/.config/alacritty/custom.toml"));
        assert!(merged_once.contains("~/.config/alacritty/fonts.toml"));
        assert!(merged_once.contains("~/.config/alacritty/kylver-theme.toml"));
        // EDGE-CASE-21: null-only patch on a non-existent table must NOT create an empty `[ghost]` section!
        assert!(
            !merged_once.contains("[ghost]"),
            "unexpected empty [ghost] section:\n{merged_once}"
        );

        // Idempotent second merge must not duplicate kylver-theme.toml.
        let merged_twice = apply_toml_merge(Some(&merged_once), &patch, &append).expect("merge 2");
        assert_eq!(merged_once, merged_twice);
        assert_eq!(merged_twice.matches("kylver-theme.toml").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn bug7_direct_command_handles_large_output_and_reaps_timeout_without_grandchild_hang() {
        use std::time::{Duration, Instant};

        // >64 KiB stdout (128 KiB) must drain without deadlocking and cap captured bytes at 64 KiB.
        let args_large = vec![
            "-c".to_owned(),
            "head -c 131072 /dev/zero | tr '\\0' 'A'".to_owned(),
        ];
        let start = Instant::now();
        let out = reload::run_direct_command("sh", &args_large, Duration::from_secs(5), true)
            .expect("large output should not deadlock");
        assert!(start.elapsed() < Duration::from_secs(4));
        assert_eq!(out.len(), MAX_RELOAD_PIPE_BYTES);
        assert!(out.bytes().all(|b| b == b'A'));

        // Timeout with a grandchild inheriting stderr must return promptly without waiting on grandchild!
        let args_grandchild = vec!["-c".to_owned(), "(sleep 10) & sleep 10".to_owned()];
        let start_to = Instant::now();
        let err =
            reload::run_direct_command("sh", &args_grandchild, Duration::from_millis(120), false)
                .expect_err("timed out command must error");
        assert!(
            start_to.elapsed() < Duration::from_secs(2),
            "timeout must not block on grandchild FD inheritance (took {:?})",
            start_to.elapsed()
        );
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn bug8_and_edge23_gsettings_negative_values_and_gvariant_escapes() {
        let neg_int = SyncScalar::Int(-42);
        assert_eq!(format_gsettings_value(&neg_int), "-42");
        assert!(gsettings_values_equal("int32 -42\n", &neg_int));
        assert!(gsettings_values_equal("-42\n", &neg_int));

        let neg_float = SyncScalar::Float(-1.5);
        assert_eq!(format_gsettings_value(&neg_float), "-1.5");
        assert!(gsettings_values_equal("double -1.5\n", &neg_float));

        let tricky = SyncScalar::String("line1\nline2\t'quoted'\\end\r".to_owned());
        let formatted = format_gsettings_value(&tricky);
        assert_eq!(formatted, r"'line1\nline2\t\'quoted\'\\end\r'");
        assert!(gsettings_values_equal(&format!("{formatted}\n"), &tricky));
    }

    #[cfg(unix)]
    #[test]
    fn bug10_fifo_at_target_path_is_rejected_without_blocking() {
        use std::time::{Duration, Instant};

        let fx = TestFixture::new();
        write_kitty_plugin(&fx);
        let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
        let fifo_path = kitty_dir.join("kylver-theme.conf");

        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo failed");

        let start = Instant::now();
        let read_err = read_regular_file_bounded_optional(&fifo_path, MAX_SYNC_TARGET_READ_BYTES)
            .expect_err("FIFO read must be rejected");
        assert!(matches!(read_err, ServiceError::PermissionDenied(_)));
        assert!(start.elapsed() < Duration::from_secs(1));

        let backup_err = create_first_touch_backup(&fx.backups_dir, "kylver.kitty", &fifo_path)
            .expect_err("FIFO backup must be rejected");
        assert!(matches!(backup_err, ServiceError::PermissionDenied(_)));

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default().with_binary("kitty"), reloader);
        let run_start = Instant::now();
        let report = svc
            .run(None, true, &SyncRuntimeInputs::default())
            .expect("run completes without blocking");
        assert!(run_start.elapsed() < Duration::from_secs(2));
        assert_eq!(report.targets[0].status, SyncTargetState::Error);
    }

    #[cfg(unix)]
    #[test]
    fn bug11_and_edge18_preserves_0600_mode_and_tightens_looser_write_mode() {
        let fx = TestFixture::new();
        fx.write_plugin(
            false,
            "kylver.modes",
            r#"
id = "kylver.modes"
name = "Modes Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/modes/block.conf",
    "$XDG_CONFIG_HOME/modes/settings.json",
    "$XDG_CONFIG_HOME/modes/config.toml",
    "$XDG_CONFIG_HOME/modes/prefs.ini",
    "$XDG_CONFIG_HOME/modes/secret.conf",
]
"#,
            r##"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = {
            { kind = "managed_block", path = "$XDG_CONFIG_HOME/modes/block.conf", marker = "kylver.modes", comment = "#", content = "k = 1" },
            { kind = "merge_json", path = "$XDG_CONFIG_HOME/modes/settings.json", patch = { theme = ctx.theme.slug } },
            { kind = "merge_toml", path = "$XDG_CONFIG_HOME/modes/config.toml", patch = { theme = ctx.theme.slug } },
            { kind = "merge_ini", path = "$XDG_CONFIG_HOME/modes/prefs.ini", sections = { Settings = { theme = ctx.theme.slug } } },
            { kind = "write", path = "$XDG_CONFIG_HOME/modes/secret.conf", content = "exact-same\n", mode = 384 },
        },
    }
end
return Sync
"##,
        );

        let dir = fx.xdg.config_home().expect("cfg").join("modes");
        fs::create_dir_all(&dir).expect("mkdir modes");
        let block = dir.join("block.conf");
        let json = dir.join("settings.json");
        let toml = dir.join("config.toml");
        let ini = dir.join("prefs.ini");
        let secret = dir.join("secret.conf");

        fs::write(&block, "user = 1\n").expect("write block");
        fs::write(&json, "{ \"keep\": true }\n").expect("write json");
        fs::write(&toml, "keep = true\n").expect("write toml");
        fs::write(&ini, "[Settings]\nkeep=1\n").expect("write ini");
        // Pre-create secret.conf with IDENTICAL bytes but looser 0o644 permissions!
        fs::write(&secret, "exact-same\n").expect("write secret");

        for p in [&block, &json, &toml, &ini] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        }
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("chmod 0644");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default(), reloader);
        let inputs = SyncRuntimeInputs::default();

        // Preview flags secret.conf as changed because its mode needs tightening from 0o644 -> 0o600.
        let prev = svc.preview(None, &inputs).expect("preview");
        let secret_diff = prev.targets[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("secret.conf"))
            .expect("secret diff");
        assert!(secret_diff.changed);
        assert!(secret_diff.unified_diff.contains("0o600"));

        // Run sync: all 5 ops execute; 0o600 files stay 0o600 and secret.conf tightens to 0o600!
        let r1 = svc.run(None, false, &inputs).expect("run 1");
        assert_eq!(r1.targets[0].files_written, 5);
        for p in [&block, &json, &toml, &ini, &secret] {
            let mode = fs::symlink_metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "expected 0o600 on {}", p.display());
        }

        // Second run is a 0-write no-op now that secret.conf is already 0o600.
        let r2 = svc.run(None, false, &inputs).expect("run 2");
        assert_eq!(r2.targets[0].files_written, 0);

        // Revert must also preserve 0o600 permissions!
        svc.revert("kylver.modes").expect("revert");
        for p in [&block, &json, &toml, &ini, &secret] {
            let mode = fs::symlink_metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "revert widened mode on {}", p.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn bug12_and_edge17_symlink_remove_conflicts_and_tampered_backup_rejection() {
        let fx = TestFixture::new();
        fx.write_plugin(
            false,
            "kylver.hardened",
            r#"
id = "kylver.hardened"
name = "Hardened Ops"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "always"

[permissions]
writes = [
    "$XDG_CONFIG_HOME/hard/theme-a.conf",
    "$XDG_CONFIG_HOME/hard/theme-b.conf",
    "$XDG_CONFIG_HOME/hard/current.conf",
    "$XDG_CONFIG_HOME/hard/preexisting.conf",
]

[defaults]
which = "a"
drop_preexisting = false
drop_link = false

[[settings_schema]]
key = "which"
label = "Which"
type = "enum"
options = [
    { value = "a", label = "A" },
    { value = "b", label = "B" },
]

[[settings_schema]]
key = "drop_preexisting"
label = "Drop Preexisting"
type = "bool"

[[settings_schema]]
key = "drop_link"
label = "Drop Link"
type = "bool"
"#,
            r#"
local Sync = {}
function Sync.reduce(ctx)
    local ops = {
        { kind = "write", path = "$XDG_CONFIG_HOME/hard/theme-a.conf", content = "A\n" },
        { kind = "write", path = "$XDG_CONFIG_HOME/hard/theme-b.conf", content = "B\n" },
    }
    if ctx.settings.drop_link then
        table.insert(ops, { kind = "remove", path = "$XDG_CONFIG_HOME/hard/current.conf" })
    elseif ctx.settings.which == "a" then
        table.insert(ops, { kind = "symlink", path = "$XDG_CONFIG_HOME/hard/current.conf", target = "theme-a.conf" })
    else
        table.insert(ops, { kind = "symlink", path = "$XDG_CONFIG_HOME/hard/current.conf", target = "theme-b.conf" })
    end
    if ctx.settings.drop_preexisting then
        table.insert(ops, { kind = "remove", path = "$XDG_CONFIG_HOME/hard/preexisting.conf" })
    else
        table.insert(ops, { kind = "write", path = "$XDG_CONFIG_HOME/hard/preexisting.conf", content = "managed\n" })
    end
    return { ops = ops }
end
return Sync
"#,
        );

        let dir = fx.xdg.config_home().expect("cfg").join("hard");
        fs::create_dir_all(&dir).expect("mkdir hard");
        let link = dir.join("current.conf");
        let preexisting = dir.join("preexisting.conf");
        fs::write(&preexisting, "original-user-content\n").expect("write preexisting");

        let reloader = Arc::new(MockReloadRunner::new());
        let svc = fx.build_service(MockDetectEnv::default(), reloader);
        let inputs = SyncRuntimeInputs::default();

        svc.run(None, false, &inputs).expect("initial sync");
        assert_eq!(fs::read_to_string(&preexisting).expect("read"), "managed\n");

        // 1. User replaces owned symlink with a regular file -> Symlink op must report Conflict!
        fs::remove_file(&link).expect("rm link");
        fs::write(&link, "user-custom-regular-file\n").expect("write regular");
        svc.set_target_setting("kylver.hardened", "which", serde_json::json!("b"))
            .expect("switch to b");

        let prev_conflict = svc.preview(None, &inputs).expect("preview conflict");
        let link_diff = prev_conflict.targets[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("current.conf"))
            .expect("link diff");
        assert!(link_diff.conflict);

        let r_conflict = svc.run(None, false, &inputs).expect("run conflict");
        assert_eq!(r_conflict.targets[0].status, SyncTargetState::Conflict);
        assert_eq!(
            fs::read_to_string(&link).expect("read user regular"),
            "user-custom-regular-file\n"
        );

        // Force resolves the symlink conflict.
        svc.run(None, true, &inputs).expect("force run");
        assert_eq!(
            fs::read_link(&link).expect("read_link"),
            PathBuf::from("theme-b.conf")
        );

        // 2. Previewing Remove on a symlink inspects read_link without following the link.
        svc.set_target_setting("kylver.hardened", "drop_link", serde_json::json!(true))
            .expect("drop_link");
        let prev_rm_link = svc.preview(None, &inputs).expect("preview rm link");
        let rm_link_diff = prev_rm_link.targets[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("current.conf"))
            .expect("rm link diff");
        assert!(
            rm_link_diff
                .unified_diff
                .contains("symlink -> theme-b.conf")
        );
        assert!(!rm_link_diff.conflict);
        svc.set_target_setting("kylver.hardened", "drop_link", serde_json::json!(false))
            .expect("keep link");

        // 3. Remove on a manually edited owned file triggers Conflict when !force.
        fs::write(&preexisting, "user-edited-after-sync\n").expect("edit preexisting");
        svc.set_target_setting(
            "kylver.hardened",
            "drop_preexisting",
            serde_json::json!(true),
        )
        .expect("drop_preexisting");
        let r_rm_conflict = svc.run(None, false, &inputs).expect("rm conflict");
        assert_eq!(r_rm_conflict.targets[0].status, SyncTargetState::Conflict);
        assert_eq!(
            fs::read_to_string(&preexisting).expect("preserved"),
            "user-edited-after-sync\n"
        );

        // 4. Remove on an unedited file that existed_before restores original backup instead of deleting!
        fs::write(&preexisting, "managed\n").expect("restore managed bytes");
        let r_rm_restore = svc.run(None, false, &inputs).expect("rm restore");
        assert_eq!(r_rm_restore.targets[0].status, SyncTargetState::Ok);
        assert_eq!(
            fs::read_to_string(&preexisting).expect("restored original"),
            "original-user-content\n"
        );

        // 5. Tampering ledger backup_path to point outside backups_dir is rejected on revert!
        let outside_victim = fx.tmp.path().join("outside-victim.txt");
        fs::write(&outside_victim, "DO NOT READ OR DELETE").expect("write victim");
        let mut ledger = SyncLedger::load_from_path(&fx.ledger_path).expect("load ledger");
        let entry = ledger
            .targets
            .get_mut("kylver.hardened")
            .expect("hardened entry");
        let theme_a_key = dir.join("theme-a.conf").to_string_lossy().into_owned();
        let rec = entry
            .owned_files
            .get_mut(&theme_a_key)
            .expect("theme-a rec");
        rec.existed_before = true;
        rec.backup_path = Some(outside_victim.to_string_lossy().into_owned());
        ledger.save_to_path(&fx.ledger_path).expect("save tampered");

        // Reload service to load tampered ledger from disk.
        let svc_tampered =
            fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));
        let revert_err = svc_tampered
            .revert("kylver.hardened")
            .expect_err("tampered outside backup_path must be rejected");
        assert!(matches!(revert_err, ServiceError::PermissionDenied(_)));
        assert_eq!(
            fs::read_to_string(&outside_victim).expect("victim intact"),
            "DO NOT READ OR DELETE"
        );
    }

    #[test]
    fn bug13_and_nit29_ipc_does_not_run_inactive_targets_and_uses_commands_includes_dbus() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);
        fx.write_plugin(
            true,
            "user.dbusonly",
            r#"
id = "user.dbusonly"
name = "D-Bus Only Target"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "desktop"
default_mode = "auto"

[detect]
binaries = ["dbus-app-missing"]

[permissions]
writes = ["$XDG_CONFIG_HOME/dbusonly/app.conf"]
dbus = [{ destination = "org.example.App", path = "/org/example/App", interface = "org.example.App", method = "Reload" }]
"#,
            r#"
local Sync = {}
function Sync.reduce(ctx)
    return {
        ops = { { kind = "write", path = "$XDG_CONFIG_HOME/dbusonly/app.conf", content = "written\n" } },
    }
end
return Sync
"#,
        );

        let reloader = Arc::new(MockReloadRunner::new());
        // Neither kitty nor dbus-app-missing is detected!
        let svc = fx.build_service(MockDetectEnv::default(), reloader);
        let inputs = SyncRuntimeInputs::default();

        // NIT-29: uses_commands must be true for a plugin declaring only permissions.dbus!
        let dbus_desc = svc
            .plugin_descriptors()
            .into_iter()
            .find(|d| d.id == "user.dbusonly")
            .expect("dbusonly descriptor");
        assert!(dbus_desc.uses_commands);

        let kitty_theme = fx
            .xdg
            .config_home()
            .expect("cfg")
            .join("kitty/kylver-theme.conf");

        // BUG-13: SetSetting / SetTone / ResetSettings on an undetected (inactive) auto target must NOT run or write files!
        let set_val = svc
            .handle_ipc_command(
                &SyncCommand::SetSetting {
                    target: "kylver.kitty".to_owned(),
                    key: "sync_font".to_owned(),
                    value: serde_json::json!(false),
                },
                &inputs,
            )
            .expect("set setting");
        let report: SyncRunReport = serde_json::from_value(set_val).expect("parse report");
        assert!(report.targets.is_empty());
        assert!(!kitty_theme.exists());

        let tone_val = svc
            .handle_ipc_command(
                &SyncCommand::SetTone {
                    target: Some("kylver.kitty".to_owned()),
                    tone: SyncToneOverride::Darker,
                },
                &inputs,
            )
            .expect("set tone");
        let tone_report: SyncRunReport = serde_json::from_value(tone_val).expect("parse report");
        assert!(tone_report.targets.is_empty());
        assert!(!kitty_theme.exists());

        let reset_val = svc
            .handle_ipc_command(
                &SyncCommand::ResetSettings {
                    target: "kylver.kitty".to_owned(),
                },
                &inputs,
            )
            .expect("reset settings");
        let reset_report: SyncRunReport = serde_json::from_value(reset_val).expect("parse report");
        assert!(reset_report.targets.is_empty());
        assert!(!kitty_theme.exists());

        // Even if the target is explicitly enabled, disabling global `enabled` prevents IPC mutations from running it.
        svc.set_enabled(false).expect("disable global");
        svc.handle_ipc_command(
            &SyncCommand::SetMode {
                target: "kylver.kitty".to_owned(),
                mode: SyncTargetMode::Enabled,
            },
            &inputs,
        )
        .expect("set mode while globally disabled");
        assert!(!kitty_theme.exists());
    }

    #[test]
    fn edge16_20_22_proc_euid_check_ini_inline_section_comments_and_unterminated_jsonc_block() {
        // EDGE-CASE-16: reject setuid process where real UID matches 1000 but effective UID is 0!
        let tmp = TempDir::new().expect("tempdir");
        let proc_root = tmp.path();
        fs::create_dir_all(proc_root.join("2001")).expect("mkdir 2001");
        fs::write(proc_root.join("2001/comm"), "kitty\n").expect("comm");
        fs::write(proc_root.join("2001/status"), "Uid:\t1000\t0\t0\t0\n").expect("status");

        fs::create_dir_all(proc_root.join("2002")).expect("mkdir 2002");
        fs::write(proc_root.join("2002/comm"), "kitty\n").expect("comm");
        fs::write(
            proc_root.join("2002/status"),
            "Uid:\t1000\t1000\t1000\t1000\n",
        )
        .expect("status");

        let pids =
            find_matching_pids_with_uids_in(proc_root, "kitty", 1000, 1000, 9999).expect("scan");
        assert_eq!(pids, vec![2002]);

        // EDGE-CASE-20: INI section header with trailing inline comment is updated in place!
        let ini_input = "[Settings] # gtk3 defaults\ngtk-theme-name=Old\n";
        let mut settings_map = BTreeMap::new();
        settings_map.insert(
            "gtk-theme-name".to_owned(),
            SyncScalar::String("Kylver".to_owned()),
        );
        let mut sections = BTreeMap::new();
        sections.insert("Settings".to_owned(), settings_map);
        let merged_ini = apply_ini_merge(Some(ini_input), &sections);
        assert_eq!(merged_ini.matches("[Settings]").count(), 1);
        assert!(merged_ini.contains("[Settings] # gtk3 defaults"));
        assert!(merged_ini.contains("gtk-theme-name=Kylver"));

        // EDGE-CASE-22: unterminated JSONC `/*` block comment returns Config error!
        let err = strip_jsonc_comments_and_trailing_commas("{\n  /* unterminated\n  \"a\": 1\n}")
            .expect_err("unterminated block comment must error");
        assert!(matches!(err, ServiceError::Config(_)));
    }

    // -------------------------------------------------------------------------
    // Wave 4 Review Regression Tests
    // -------------------------------------------------------------------------

    #[test]
    fn wave4_blocker1_cross_process_ledger_stays_in_sync_across_instances() {
        let fx = TestFixture::new();
        write_kitty_plugin(&fx);

        let kitty_dir = fx.xdg.config_home().expect("cfg").join("kitty");
        fs::create_dir_all(&kitty_dir).expect("mkdir kitty");
        let kitty_conf = kitty_dir.join("kitty.conf");
        let orig_conf = "font_size 11\n";
        fs::write(&kitty_conf, orig_conf).expect("write kitty.conf");

        // Two completely separate SyncService instances sharing the same XDG dirs & ledger path
        // (simulating kylver-shell-core + kylver-settings or kylverctl in separate processes).
        let svc_a = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::new(MockReloadRunner::new()),
        );
        let svc_b = fx.build_service(
            MockDetectEnv::default().with_binary("kitty"),
            Arc::new(MockReloadRunner::new()),
        );

        let inputs = SyncRuntimeInputs::default();

        // Initially both instances see NeverRun.
        assert_eq!(
            svc_a.status_snapshot().targets[0].status,
            SyncTargetState::NeverRun
        );
        assert_eq!(
            svc_b.status_snapshot().targets[0].status,
            SyncTargetState::NeverRun
        );

        // Instance A runs sync and writes sync-state.json.
        let r_a = svc_a.run(None, false, &inputs).expect("run A");
        assert_eq!(r_a.targets[0].status, SyncTargetState::Ok);
        assert_eq!(r_a.targets[0].files_written, 2);

        // Instance B immediately sees fresh ledger state in status_snapshot() & plugin_descriptors().
        let snap_b = svc_b.status_snapshot();
        assert_eq!(snap_b.targets[0].status, SyncTargetState::Ok);
        assert_eq!(snap_b.targets[0].owned_file_count, 2);
        let desc_b = svc_b.plugin_descriptors();
        assert_eq!(desc_b[0].status, SyncTargetState::Ok);
        assert_eq!(desc_b[0].owned_file_count, 2);

        // Instance B preview & run with updated tone succeed with ZERO false conflicts
        // because Instance B reloads Instance A's recorded file hashes before running!
        svc_b
            .set_global_tone(ThemeTone::Darker)
            .expect("set darker");
        let prev_b = svc_b.preview(None, &inputs).expect("preview B");
        assert!(prev_b.targets[0].files.iter().any(|f| f.changed));
        assert!(prev_b.targets[0].files.iter().all(|f| !f.conflict));

        let r_b = svc_b.run(None, false, &inputs).expect("run B");
        assert_eq!(r_b.targets[0].status, SyncTargetState::Ok);
        assert_eq!(r_b.targets[0].files_written, 1);
        assert!(r_b.targets[0].conflicts.is_empty());

        // Instance B reverts cleanly using Instance A's first-touch ownership records.
        let rev_b = svc_b.revert("kylver.kitty").expect("revert B");
        assert_eq!(rev_b.status, SyncTargetState::Ok);
        assert!(!kitty_dir.join("kylver-theme.conf").exists());
        assert_eq!(
            fs::read_to_string(&kitty_conf).expect("read conf"),
            orig_conf
        );

        // Instance A immediately observes the cleared ledger via status_snapshot() & reload_config().
        let snap_a_after = svc_a.status_snapshot();
        assert_eq!(snap_a_after.targets[0].status, SyncTargetState::NeverRun);
        assert_eq!(snap_a_after.targets[0].owned_file_count, 0);
        svc_a
            .reload_config()
            .expect("reload_config reloads ledger too");
        assert_eq!(svc_a.status_snapshot().targets[0].owned_file_count, 0);
    }

    #[test]
    fn wave4_bug5_set_auto_sync_persists_atomically_and_updates_snapshot() {
        let fx = TestFixture::new();
        let svc = fx.build_service(MockDetectEnv::default(), Arc::new(MockReloadRunner::new()));

        assert!(svc.status_snapshot().auto_sync_on_change);

        let disabled = svc.set_auto_sync(false).expect("set_auto_sync(false)");
        assert!(!disabled.auto_sync_on_change);
        assert!(!svc.status_snapshot().auto_sync_on_change);
        assert!(
            !SyncConfig::load_from_path(&fx.config_path)
                .expect("reload sync.toml")
                .auto_sync_on_change
        );

        let enabled = svc.set_auto_sync(true).expect("set_auto_sync(true)");
        assert!(enabled.auto_sync_on_change);
        assert!(svc.status_snapshot().auto_sync_on_change);
        assert!(
            SyncConfig::load_from_path(&fx.config_path)
                .expect("reload sync.toml")
                .auto_sync_on_change
        );
    }
}
