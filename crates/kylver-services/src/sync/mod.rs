// SPDX-License-Identifier: MIT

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

mod backups;
mod execute;
mod files;
mod hooks;
mod ipc;
mod operations;
mod plan;
mod preview;
mod revert;
mod run;
mod settings;
mod status;
#[cfg(test)]
mod tests;
mod validation;

use crate::ServiceError;
use kylver_luau::{
    ManifestSource, SyncContextInput, SyncPathsInput, SyncPlugin, classify_sync_dir_source,
    discover_sync_plugins_with_sources,
};
use kylver_tokens::{
    DEFAULT_PRESET_NAME, InputConfig, SemanticTokens, ThemeSnapshot, ThemeTone, XdgEnv,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

pub use config::{
    DEFAULT_SYNC_DEBOUNCE_MS, MAX_SYNC_DEBOUNCE_MS, MIN_SYNC_DEBOUNCE_MS, SyncConfig,
    TargetUserConfig, default_sync_config_path, sync_config_path_with_env,
};
pub use detect::{DetectEnv, HostDetectEnv, MockDetectEnv, SYSTEM_FLATPAK_APP_DIR, detect_target};
pub use ledger::{
    OwnedFileRecord, OwnedKeyRecord, SYNC_LEDGER_SCHEMA_VERSION, SyncLedger, TargetLedgerEntry,
    create_first_touch_backup, sanitize_target_dir_name, sha256_hex, sync_backups_dir_with_env,
    sync_ledger_path_with_env,
};
pub use patchers::{
    KeyRevertOutcome, apply_ini_merge, apply_json_merge, apply_managed_block, apply_toml_merge,
    collect_ini_owned_keys, collect_json_owned_keys, collect_toml_owned_keys, merge_owned_keys,
    revert_ini_keys, revert_json_keys, revert_toml_keys, strip_jsonc_comments_and_trailing_commas,
    strip_managed_block, unified_diff,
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

use plan::resolve_mode_and_active;
pub use status::SyncPluginDescriptor;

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

#[derive(Debug, Default)]
struct SyncInnerState {
    config: SyncConfig,
    config_error: Option<(PathBuf, String)>,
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
        let (config, config_error) = load_initial_config(config_path.as_deref());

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
                    config_error,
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

    #[must_use]
    pub fn config_error(&self) -> Option<(PathBuf, String)> {
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config_error
            .clone()
    }

    fn record_config_error(&self, path: &Path, err: &ServiceError) {
        self.inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config_error = Some((path.to_path_buf(), err.to_string()));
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
                match SyncConfig::load_from_path(path) {
                    Ok(loaded) => {
                        let mut state = self
                            .inner
                            .state
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.config = loaded.clone();
                        state.config_error = None;
                        loaded
                    }
                    Err(err) => {
                        self.record_config_error(path, &err);
                        return Err(err);
                    }
                }
            } else {
                self.config()
            }
        };
        self.reload_ledger()?;
        Ok(loaded)
    }

    fn save_ledger(&self, ledger: SyncLedger) -> Result<(), ServiceError> {
        if let Some(ledger_path) = self.inner.ledger_path.as_deref() {
            ledger.save_to_path(ledger_path)?;
        }
        self.inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger = ledger;
        Ok(())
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
}

fn load_initial_config(config_path: Option<&Path>) -> (SyncConfig, Option<(PathBuf, String)>) {
    let Some(path) = config_path else {
        return (SyncConfig::default(), None);
    };
    match SyncConfig::load_from_path(path) {
        Ok(cfg) => (cfg, None),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to load sync.toml; pausing automatic sync writes"
            );
            (
                SyncConfig::paused(),
                Some((path.to_path_buf(), err.to_string())),
            )
        }
    }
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
