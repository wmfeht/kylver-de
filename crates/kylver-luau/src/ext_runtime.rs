//! Sandboxed shell extension runtime ([`ExtensionManager`]), per-turn CPU interrupt budgets,
//! render caching, error isolation, and deterministic timer ticking.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use mlua::{Function, Lua, LuaSerdeExt, MultiValue, Table, Value, VmState};
use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    ext_api::{
        ExtensionBindings, IPC_HANDLERS_KEY, LocalTimerQueue, TOPIC_HANDLERS_KEY,
        check_topic_capability, merge_config, register_shell_module_with_runtime, to_lua_value,
    },
    ext_manifest::{ExtensionKind, ExtensionManifest, ManifestSource, ModalSpec},
    host_bridge::HostBridge,
    view_node::{ViewNode, register_ui_module},
};

const MODULE_KEY: &str = "__kylver_ext_module";
const STATE_KEY: &str = "__kylver_ext_state";
const LOADED_MODULES_KEY: &str = "__kylver_ext_loaded_modules";

/// Default per-callback Luau instruction interrupt budget (50 ms).
pub const DEFAULT_INTERRUPT_BUDGET: Duration = Duration::from_millis(50);

/// Per-monitor bar rendering context passed to `render_bar(state, monitor_ctx)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorCtx {
    /// Wayland output name (e.g. `"DP-1"`, `"eDP-1"`).
    pub monitor_name: String,
    /// Monitor width in logical pixels.
    pub width: u32,
    /// Monitor height in logical pixels.
    pub height: u32,
    /// Monitor scale factor.
    pub scale: f64,
    /// Bar edge placement (`"top"`, `"bottom"`, `"left"`, `"right"`).
    pub bar_position: String,
    /// Bar thickness along its exclusive axis in logical pixels.
    pub bar_thickness: f32,
    /// Active UI font scale multiplier.
    pub font_scale: f32,
    /// `true` when the bar is oriented vertically.
    pub vertical: bool,
    /// `true` when this extension's anchored panel is currently open on this monitor.
    pub panel_open: bool,
    /// `true` when a fullscreen client covers this monitor.
    pub fullscreen: bool,
    /// `true` when reduced-motion accessibility mode is enabled.
    pub reduce_motion: bool,
}

impl Default for MonitorCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            bar_position: "top".to_owned(),
            bar_thickness: 28.0,
            font_scale: 1.0,
            vertical: false,
            panel_open: false,
            fullscreen: false,
            reduce_motion: false,
        }
    }
}

/// Panel rendering context passed to `render_panel(state, panel_ctx)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelCtx {
    /// Monitor name hosting this anchored panel.
    pub monitor_name: String,
    /// Optional explicit sub-panel identifier.
    #[serde(default)]
    pub panel_id: Option<String>,
    /// Available panel width in logical pixels.
    pub width: f32,
    /// Maximum panel height in logical pixels.
    pub max_height: f32,
    /// Active UI font scale multiplier.
    pub font_scale: f32,
    /// `true` when reduced-motion accessibility mode is enabled.
    pub reduce_motion: bool,
}

impl Default for PanelCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            panel_id: None,
            width: 380.0,
            max_height: 680.0,
            font_scale: 1.0,
            reduce_motion: false,
        }
    }
}

/// Fullscreen HUD overlay context passed to `render_hud(state, overlay_ctx)` or
/// `render_overlay(state, overlay_ctx)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayCtx {
    /// Monitor name hosting this HUD overlay.
    pub monitor_name: String,
    /// Overlay width in logical pixels.
    pub width: u32,
    /// Overlay height in logical pixels.
    pub height: u32,
    /// Monitor scale factor.
    pub scale: f64,
    /// Active UI font scale multiplier.
    pub font_scale: f32,
    /// `true` when reduced-motion accessibility mode is enabled.
    pub reduce_motion: bool,
}

impl Default for OverlayCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            font_scale: 1.0,
            reduce_motion: false,
        }
    }
}

/// Standalone modal surface context passed to `on_open(state, args, modal_ctx)`
/// and `render_modal(state, modal_ctx)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModalCtx {
    /// Active monitor name hosting this modal.
    pub monitor_name: String,
    /// Monitor width in logical pixels.
    pub monitor_width: u32,
    /// Monitor height in logical pixels.
    pub monitor_height: u32,
    /// Monitor scale factor.
    pub scale: f64,
    /// Active UI font scale multiplier.
    pub font_scale: f32,
    /// Resolved theme corner radius in logical pixels.
    pub corner_radius: f32,
    /// `true` when reduced-motion accessibility mode is enabled.
    pub reduce_motion: bool,
    /// `true` when the active theme is a light theme.
    pub is_light: bool,
    /// Monotonic counter incremented each time this modal opens.
    pub open_generation: u64,
    /// Structured JSON arguments passed when opening the modal.
    #[serde(default)]
    pub args: serde_json::Value,
}

impl Default for ModalCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            monitor_width: 1920,
            monitor_height: 1080,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 12.0,
            reduce_motion: false,
            is_light: false,
            open_generation: 0,
            args: serde_json::Value::Null,
        }
    }
}

/// Outcome returned by a modal extension's optional `on_open(state, args, modal_ctx)` hook.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModalOpenOutcome {
    /// Cancels opening the modal when `true`.
    #[serde(default)]
    pub cancel: bool,
    /// Optional status/notification message displayed by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
}

/// Health status of a loaded `.luau` shell extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ExtensionStatus {
    /// Extension is loaded and running normally.
    Active,
    /// Extension is explicitly disabled.
    Disabled,
    /// Extension encountered a load or runtime error and is isolated into an error badge.
    Error {
        /// Human-readable error message.
        message: String,
        /// Optional Luau stack traceback.
        traceback: String,
    },
}

/// Per-extension performance and lifecycle telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDiagnostics {
    /// Total number of `render_bar` invocations evaluated in Luau.
    pub bar_renders: u64,
    /// Number of `render_bar` calls served from cache without entering Luau.
    pub bar_cache_hits: u64,
    /// Total number of `render_panel` evaluations.
    pub panel_renders: u64,
    /// Total number of `render_hud` / `render_overlay` evaluations.
    pub hud_renders: u64,
    /// Total number of `render_modal` evaluations.
    #[serde(default)]
    pub modal_renders: u64,
    /// Duration of the most recent render call in microseconds.
    pub last_render_us: u64,
    /// Number of times this extension has been hot-reloaded.
    pub reloads: u64,
    /// Cumulative count of isolated runtime or load errors.
    pub errors: u64,
}

/// Read-only snapshot of an extension for Settings UI and CLI/IPC introspection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSummary {
    /// Unique extension ID.
    pub id: String,
    /// Parsed `manifest.toml`.
    pub manifest: ExtensionManifest,
    /// Discovery origin (`Bundled` or `User`).
    pub source: ManifestSource,
    /// Directory containing this extension on disk.
    pub dir: PathBuf,
    /// Current runtime health status.
    pub status: ExtensionStatus,
    /// Lifecycle and render performance metrics.
    pub diagnostics: ExtensionDiagnostics,
}

struct CachedBarRender {
    ctx: MonitorCtx,
    node: Option<ViewNode>,
}

struct ExtensionInstance {
    manifest: ExtensionManifest,
    source: ManifestSource,
    dir: PathBuf,
    lua: Option<Lua>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    interrupt_budget: Arc<InterruptBudget>,
    status: ExtensionStatus,
    diagnostics: ExtensionDiagnostics,
    bar_cache: HashMap<String, CachedBarRender>,
    last_panel_open: HashMap<String, bool>,
    dirty: bool,
}

#[derive(Debug, Default)]
struct InterruptBudgetState {
    started_at: Option<Instant>,
    budget: Duration,
    paused_total: Duration,
    pause_depth: usize,
    paused_since: Option<Instant>,
}

/// Shared CPU-time interrupt budget for a single Luau VM instance.
///
/// Pausing the budget around synchronous `HostBridge` I/O calls (HTTP, subprocesses, sockets,
/// filesystem, D-Bus) excludes host I/O wait time from Luau's per-turn CPU budget while still
/// aborting pure-Luau infinite loops promptly once the budget elapses.
#[derive(Debug, Default)]
pub(crate) struct InterruptBudget {
    state: Mutex<InterruptBudgetState>,
}

impl InterruptBudget {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn begin_turn(&self, budget: Duration) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.started_at = Some(Instant::now());
        s.budget = budget;
        s.paused_total = Duration::ZERO;
        s.pause_depth = 0;
        s.paused_since = None;
    }

    fn end_turn(&self) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.started_at = None;
        s.paused_total = Duration::ZERO;
        s.pause_depth = 0;
        s.paused_since = None;
    }

    /// Pauses CPU budget accounting while a synchronous Rust `HostBridge` call runs.
    /// Supports nesting safely and always resumes via [`HostPauseGuard::drop`].
    pub(crate) fn pause(self: &Arc<Self>) -> HostPauseGuard {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.pause_depth == 0 {
            s.paused_since = Some(Instant::now());
        }
        s.pause_depth = s.pause_depth.saturating_add(1);
        HostPauseGuard {
            budget: Arc::clone(self),
        }
    }

    fn resume(&self) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.pause_depth > 0 {
            s.pause_depth -= 1;
            if s.pause_depth == 0
                && let Some(since) = s.paused_since.take()
            {
                s.paused_total = s.paused_total.saturating_add(since.elapsed());
            }
        }
    }

    fn is_exceeded(&self) -> bool {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(started) = s.started_at else {
            return false;
        };
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(started);
        let current_pause = s
            .paused_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        let paused = s.paused_total.saturating_add(current_pause);
        elapsed.saturating_sub(paused) >= s.budget
    }
}

/// RAII guard returned by [`InterruptBudget::pause`] that automatically resumes CPU accounting.
pub(crate) struct HostPauseGuard {
    budget: Arc<InterruptBudget>,
}

impl Drop for HostPauseGuard {
    fn drop(&mut self) {
        self.budget.resume();
    }
}

/// RAII guard that enforces an instruction-level CPU-time interrupt budget on a Luau VM.
struct InterruptGuard<'a> {
    lua: &'a Lua,
    tracker: Arc<InterruptBudget>,
    timed_out: Arc<AtomicBool>,
}

impl<'a> InterruptGuard<'a> {
    fn new(lua: &'a Lua, tracker: &Arc<InterruptBudget>, budget: Duration) -> Self {
        tracker.begin_turn(budget);
        let timed_out = Arc::new(AtomicBool::new(false));
        let flag = timed_out.clone();
        let tracker_for_cb = Arc::clone(tracker);
        let budget_ms = budget.as_millis();
        lua.set_interrupt(move |_| {
            if tracker_for_cb.is_exceeded() {
                flag.store(true, Ordering::Relaxed);
                Err(mlua::Error::RuntimeError(format!(
                    "Luau execution exceeded interrupt budget ({budget_ms}ms)"
                )))
            } else {
                Ok(VmState::Continue)
            }
        });
        Self {
            lua,
            tracker: Arc::clone(tracker),
            timed_out,
        }
    }

    fn was_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Relaxed)
    }

    fn check_timeout(&self, budget: Duration) -> Result<(), (bool, String, String)> {
        if self.was_timed_out() {
            Err((
                true,
                format!(
                    "Luau execution exceeded interrupt budget ({}ms)",
                    budget.as_millis()
                ),
                String::new(),
            ))
        } else {
            Ok(())
        }
    }
}

impl Drop for InterruptGuard<'_> {
    fn drop(&mut self) {
        self.lua.remove_interrupt();
        self.tracker.end_turn();
    }
}

/// Manages discovery, sandboxed execution, caching, error isolation, timers, and hot-reloading
/// of `.luau` shell extensions.
pub struct ExtensionManager {
    host: Arc<dyn HostBridge>,
    bundled_dir: Option<PathBuf>,
    user_dir: Option<PathBuf>,
    interrupt_budget: Duration,
    extensions: BTreeMap<String, ExtensionInstance>,
    local_timers: Arc<Mutex<LocalTimerQueue>>,
    state_revision: u64,
}

impl ExtensionManager {
    /// Creates an empty [`ExtensionManager`] with no discovery directories configured.
    #[must_use]
    pub fn new(host: Arc<dyn HostBridge>) -> Self {
        Self {
            host,
            bundled_dir: None,
            user_dir: None,
            interrupt_budget: DEFAULT_INTERRUPT_BUDGET,
            extensions: BTreeMap::new(),
            local_timers: Arc::new(Mutex::new(LocalTimerQueue::default())),
            state_revision: 1,
        }
    }

    /// Creates an [`ExtensionManager`] configured with optional bundled and user extension
    /// directories.
    ///
    /// Extensions in `user_dir` override bundled extensions with the same `manifest.id`.
    #[must_use]
    pub fn with_dirs(
        host: Arc<dyn HostBridge>,
        bundled_dir: Option<PathBuf>,
        user_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            host,
            bundled_dir,
            user_dir,
            interrupt_budget: DEFAULT_INTERRUPT_BUDGET,
            extensions: BTreeMap::new(),
            local_timers: Arc::new(Mutex::new(LocalTimerQueue::default())),
            state_revision: 1,
        }
    }

    /// Returns a monotonic revision bumped whenever extension state, config, enablement, or
    /// bar render caches change.
    #[must_use]
    pub const fn state_revision(&self) -> u64 {
        self.state_revision
    }

    /// Returns the IDs of all loaded extensions declaring [`ExtensionKind::Panel`] without cloning
    /// full manifests or diagnostics.
    #[must_use]
    pub fn panel_owner_ids(&self) -> BTreeSet<String> {
        self.extensions
            .values()
            .filter(|ext| ext.manifest.kinds.contains(&ExtensionKind::Panel))
            .map(|ext| ext.manifest.id.clone())
            .collect()
    }

    fn bump_state_revision(&mut self) {
        self.state_revision = self.state_revision.wrapping_add(1);
    }

    /// Configures the per-turn Luau instruction interrupt budget (default: 50 ms).
    #[must_use]
    pub fn with_interrupt_budget(mut self, budget: Duration) -> Self {
        self.interrupt_budget = budget;
        self
    }

    /// Returns the configured bundled extensions directory, if any.
    #[must_use]
    pub fn bundled_dir(&self) -> Option<&Path> {
        self.bundled_dir.as_deref()
    }

    /// Returns the configured user extensions directory, if any.
    #[must_use]
    pub fn user_dir(&self) -> Option<&Path> {
        self.user_dir.as_deref()
    }

    /// Discovers extensions in `bundled_dir` and `user_dir`, loading user overrides by
    /// `manifest.id`.
    ///
    /// Faulty extensions are isolated into [`ExtensionStatus::Error`] and reported in the returned
    /// list of non-fatal load errors while valid extensions continue loading normally.
    pub fn discover_and_load(&mut self) -> Vec<LuauError> {
        let mut candidates: BTreeMap<String, (PathBuf, ManifestSource)> = BTreeMap::new();
        let mut errors = Vec::new();

        for (dir_opt, source) in [
            (self.bundled_dir.clone(), ManifestSource::Bundled),
            (self.user_dir.clone(), ManifestSource::User),
        ] {
            let Some(root) = dir_opt else {
                continue;
            };
            if !root.is_dir() {
                continue;
            }
            let entries = match std::fs::read_dir(&root) {
                Ok(e) => e,
                Err(io_err) => {
                    errors.push(LuauError::Io {
                        path: root,
                        source: io_err,
                    });
                    continue;
                }
            };

            let mut subdirs: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            subdirs.sort();

            for ext_dir in subdirs {
                let manifest_path = ext_dir.join("manifest.toml");
                if !manifest_path.is_file() {
                    continue;
                }
                match ExtensionManifest::from_file(&manifest_path) {
                    Ok(manifest) => {
                        candidates.insert(manifest.id, (ext_dir, source));
                    }
                    Err(err) => {
                        tracing::error!(
                            path = %manifest_path.display(),
                            "failed to parse extension manifest: {err}"
                        );
                        errors.push(err);
                    }
                }
            }
        }

        for (_id, (ext_dir, source)) in candidates {
            if let Err(err) = self.load_extension_dir(&ext_dir, source) {
                errors.push(err);
            }
        }

        errors
    }

    /// Loads (or replaces) a single extension from `dir` containing `manifest.toml`.
    ///
    /// # Errors
    /// Returns [`LuauError`] if the manifest is invalid, collides with an existing modal command,
    /// or the extension script fails during initialization.
    pub fn load_extension_dir(
        &mut self,
        dir: &Path,
        source: ManifestSource,
    ) -> Result<String, LuauError> {
        let manifest_path = dir.join("manifest.toml");
        let manifest = ExtensionManifest::from_file(&manifest_path)?;
        self.validate_modal_command_uniqueness(&manifest)?;
        let ext_id = manifest.id.clone();

        let previous_reloads = self
            .extensions
            .get(&ext_id)
            .map_or(0, |old| old.diagnostics.reloads);

        if self.extensions.contains_key(&ext_id) {
            self.destroy_extension(&ext_id);
        }

        let (mut instance, load_err) =
            self.instantiate_extension(manifest, source, dir.to_path_buf());
        instance.diagnostics.reloads = previous_reloads;

        self.extensions.insert(ext_id.clone(), instance);
        self.bump_state_revision();

        if let Some(err) = load_err {
            self.cancel_all_timers_for(&ext_id);
            Err(err)
        } else {
            Ok(ext_id)
        }
    }

    /// Reloads an already-known extension from disk (re-evaluating user-over-bundled precedence).
    ///
    /// Extensions currently in [`ExtensionStatus::Disabled`] refresh their manifest, directory,
    /// and source metadata without instantiating a Luau VM or flipping back to
    /// [`ExtensionStatus::Active`].
    ///
    /// # Errors
    /// Returns [`LuauError`] if the extension is unknown or fails to reload cleanly.
    pub fn reload_extension(&mut self, ext_id: &str) -> Result<(), LuauError> {
        let was_disabled = matches!(
            self.extensions.get(ext_id).map(|e| &e.status),
            Some(ExtensionStatus::Disabled)
        );
        let (target_dir, target_source) = self.resolve_extension_location(ext_id)?;

        self.destroy_extension(ext_id);

        let manifest_path = target_dir.join("manifest.toml");
        let manifest = match ExtensionManifest::from_file(&manifest_path)
            .and_then(|m| self.validate_modal_command_uniqueness(&m).map(|()| m))
        {
            Ok(m) => m,
            Err(err) => {
                if let Some(existing) = self.extensions.get_mut(ext_id) {
                    existing.lua = None;
                    if !was_disabled {
                        existing.status = ExtensionStatus::Error {
                            message: err.to_string(),
                            traceback: String::new(),
                        };
                    }
                    existing.diagnostics.errors += 1;
                    existing.dirty = true;
                    existing.bar_cache.clear();
                    existing.last_panel_open.clear();
                }
                self.bump_state_revision();
                return Err(err);
            }
        };

        let prev_reloads = self
            .extensions
            .get(ext_id)
            .map_or(0, |old| old.diagnostics.reloads);

        if was_disabled {
            if let Some(existing) = self.extensions.get_mut(ext_id) {
                existing.manifest = manifest;
                existing.source = target_source;
                existing.dir = target_dir;
                existing.lua = None;
                existing.bindings = Arc::new(Mutex::new(ExtensionBindings::default()));
                existing.status = ExtensionStatus::Disabled;
                existing.diagnostics.reloads = prev_reloads + 1;
                existing.bar_cache.clear();
                existing.last_panel_open.clear();
                existing.dirty = true;
            }
            self.bump_state_revision();
            return Ok(());
        }

        let (mut instance, reload_err) =
            self.instantiate_extension(manifest, target_source, target_dir);
        instance.diagnostics.reloads = prev_reloads + 1;

        self.extensions.insert(ext_id.to_owned(), instance);
        self.bump_state_revision();

        if let Some(err) = reload_err {
            self.cancel_all_timers_for(ext_id);
            Err(err)
        } else {
            Ok(())
        }
    }

    /// Reloads all loaded extensions. Returns any per-extension errors without aborting others.
    pub fn reload_all(&mut self) -> Vec<LuauError> {
        let ids: Vec<String> = self.extensions.keys().cloned().collect();
        let mut errors = Vec::new();
        for id in ids {
            if let Err(err) = self.reload_extension(&id) {
                errors.push(err);
            }
        }
        errors
    }

    /// Enables or disables an extension by ID.
    ///
    /// Disabling tears down the extension (invoking `M.destroy` and cancelling all timers owned
    /// by `ext_id`). Re-enabling cleanly re-instantiates the extension so `M.init` re-registers
    /// recurring timers, IPC handlers, and subscriptions.
    ///
    /// # Errors
    /// Returns [`LuauError::ExtensionNotFound`] if `ext_id` is unknown, or any initialization
    /// error when re-enabling.
    pub fn set_enabled(&mut self, ext_id: &str, enabled: bool) -> Result<(), LuauError> {
        let current_disabled = {
            let ext = self
                .extensions
                .get(ext_id)
                .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
            matches!(ext.status, ExtensionStatus::Disabled)
        };

        if enabled {
            if current_disabled {
                let (manifest, source, dir, prev_reloads) = {
                    let ext = self
                        .extensions
                        .get(ext_id)
                        .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
                    (
                        ext.manifest.clone(),
                        ext.source,
                        ext.dir.clone(),
                        ext.diagnostics.reloads,
                    )
                };
                let (mut instance, init_err) = self.instantiate_extension(manifest, source, dir);
                instance.diagnostics.reloads = prev_reloads;
                self.extensions.insert(ext_id.to_owned(), instance);
                self.bump_state_revision();
                if let Some(err) = init_err {
                    self.cancel_all_timers_for(ext_id);
                    return Err(err);
                }
            }
        } else {
            if !current_disabled {
                self.destroy_extension(ext_id);
            } else {
                self.cancel_all_timers_for(ext_id);
            }
            if let Some(ext) = self.extensions.get_mut(ext_id) {
                ext.status = ExtensionStatus::Disabled;
                ext.lua = None;
                ext.bar_cache.clear();
                ext.last_panel_open.clear();
            }
            self.bump_state_revision();
        }
        Ok(())
    }

    /// Marks an extension's bar render cache dirty so the next [`Self::render_bar`] re-evaluates
    /// Luau.
    pub fn invalidate_render_cache(&mut self, ext_id: &str) {
        self.invalidate_bar_cache(ext_id);
    }

    /// Invalidates the cached bar [`ViewNode`]s for a single extension.
    pub fn invalidate_bar_cache(&mut self, ext_id: &str) {
        if let Some(ext) = self.extensions.get_mut(ext_id) {
            ext.dirty = true;
            ext.bar_cache.clear();
            ext.last_panel_open.clear();
            self.bump_state_revision();
        }
    }

    /// Invalidates cached bar [`ViewNode`]s across all loaded extensions.
    pub fn invalidate_all_bar_caches(&mut self) {
        for ext in self.extensions.values_mut() {
            ext.dirty = true;
            ext.bar_cache.clear();
            ext.last_panel_open.clear();
        }
        self.bump_state_revision();
    }

    /// Returns a summary of all loaded extensions for Settings and IPC introspection.
    #[must_use]
    pub fn list_extensions(&self) -> Vec<ExtensionSummary> {
        self.extensions
            .values()
            .map(|ext| ExtensionSummary {
                id: ext.manifest.id.clone(),
                manifest: ext.manifest.clone(),
                source: ext.source,
                dir: ext.dir.clone(),
                status: ext.status.clone(),
                diagnostics: ext.diagnostics.clone(),
            })
            .collect()
    }

    /// Returns the status of a loaded extension.
    #[must_use]
    pub fn extension_status(&self, ext_id: &str) -> Option<&ExtensionStatus> {
        self.extensions.get(ext_id).map(|e| &e.status)
    }

    /// Returns the parsed manifest of a loaded extension.
    #[must_use]
    pub fn extension_manifest(&self, ext_id: &str) -> Option<&ExtensionManifest> {
        self.extensions.get(ext_id).map(|e| &e.manifest)
    }

    /// Returns diagnostics for a loaded extension.
    #[must_use]
    pub fn diagnostics(&self, ext_id: &str) -> Option<&ExtensionDiagnostics> {
        self.extensions.get(ext_id).map(|e| &e.diagnostics)
    }

    /// Alias for [`Self::diagnostics`].
    #[must_use]
    pub fn extension_diagnostics(&self, ext_id: &str) -> Option<&ExtensionDiagnostics> {
        self.diagnostics(ext_id)
    }

    /// Returns the source (`Bundled` or `User`) of a loaded extension.
    #[must_use]
    pub fn extension_source(&self, ext_id: &str) -> Option<ManifestSource> {
        self.extensions.get(ext_id).map(|e| e.source)
    }

    /// Renders an extension's bar [`ViewNode`] for `monitor_ctx`, using its cached node when clean.
    pub fn render_bar(&mut self, ext_id: &str, monitor_ctx: &MonitorCtx) -> Option<ViewNode> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;

        match &ext.status {
            ExtensionStatus::Disabled => return None,
            ExtensionStatus::Error { message, .. } => {
                return Some(ViewNode::error_badge(ext_id, message));
            }
            ExtensionStatus::Active => {}
        }

        let panel_open_changed = ext.last_panel_open.get(&monitor_ctx.monitor_name).copied()
            != Some(monitor_ctx.panel_open);
        if panel_open_changed {
            ext.bar_cache.remove(&monitor_ctx.monitor_name);
        }

        if !ext.dirty
            && !panel_open_changed
            && let Some(cached) = ext.bar_cache.get(&monitor_ctx.monitor_name)
            && &cached.ctx == monitor_ctx
        {
            ext.diagnostics.bar_cache_hits += 1;
            return cached.node.clone();
        }

        let started = Instant::now();
        let result = invoke_render(ext, &["render_bar"], monitor_ctx, budget);
        let elapsed_us = started.elapsed().as_micros() as u64;

        match result {
            Ok(node) => {
                ext.diagnostics.bar_renders += 1;
                ext.diagnostics.last_render_us = elapsed_us;
                ext.last_panel_open
                    .insert(monitor_ctx.monitor_name.clone(), monitor_ctx.panel_open);
                ext.bar_cache.insert(
                    monitor_ctx.monitor_name.clone(),
                    CachedBarRender {
                        ctx: monitor_ctx.clone(),
                        node: node.clone(),
                    },
                );
                ext.dirty = false;
                node
            }
            Err((message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                Some(ViewNode::error_badge(ext_id, &message))
            }
        }
    }

    /// Lazily renders an extension's panel body (`PopupCard` or `KeyboardPanel`).
    pub fn render_panel(&mut self, ext_id: &str, panel_ctx: &PanelCtx) -> Option<ViewNode> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;

        match &ext.status {
            ExtensionStatus::Disabled => return None,
            ExtensionStatus::Error { message, .. } => {
                return Some(ViewNode::error_badge(ext_id, message));
            }
            ExtensionStatus::Active => {}
        }

        let started = Instant::now();
        let result = invoke_render(ext, &["render_panel"], panel_ctx, budget);
        let elapsed_us = started.elapsed().as_micros() as u64;

        match result {
            Ok(node) => {
                ext.diagnostics.panel_renders += 1;
                ext.diagnostics.last_render_us = elapsed_us;
                node
            }
            Err((message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                Some(ViewNode::error_badge(ext_id, &message))
            }
        }
    }

    /// Renders an extension's fullscreen HUD overlay (`render_hud` or legacy `render_overlay`).
    pub fn render_hud(&mut self, ext_id: &str, overlay_ctx: &OverlayCtx) -> Option<ViewNode> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;

        match &ext.status {
            ExtensionStatus::Disabled => return None,
            ExtensionStatus::Error { message, .. } => {
                return Some(ViewNode::error_badge(ext_id, message));
            }
            ExtensionStatus::Active => {}
        }

        let started = Instant::now();
        let result = invoke_render(ext, &["render_hud", "render_overlay"], overlay_ctx, budget);
        let elapsed_us = started.elapsed().as_micros() as u64;

        match result {
            Ok(node) => {
                ext.diagnostics.hud_renders += 1;
                ext.diagnostics.last_render_us = elapsed_us;
                node
            }
            Err((message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                Some(ViewNode::error_badge(ext_id, &message))
            }
        }
    }

    /// Alias for [`Self::render_hud`].
    pub fn render_overlay(&mut self, ext_id: &str, overlay_ctx: &OverlayCtx) -> Option<ViewNode> {
        self.render_hud(ext_id, overlay_ctx)
    }

    /// Resolves a modal extension ID or `[modal].commands` alias to its canonical extension ID.
    #[must_use]
    pub fn resolve_modal_id(&self, id_or_command: &str) -> Option<String> {
        let needle = id_or_command.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(ext) = self.extensions.get(needle)
            && ext.manifest.has_kind(ExtensionKind::Modal)
        {
            return Some(ext.manifest.id.clone());
        }
        for (id, ext) in &self.extensions {
            if let Some(spec) = ext.manifest.effective_modal_spec()
                && spec.commands.iter().any(|cmd| cmd == needle)
            {
                return Some(id.clone());
            }
        }
        None
    }

    /// Returns the effective [`ModalSpec`] for a loaded modal extension, if any.
    #[must_use]
    pub fn modal_spec(&self, ext_id: &str) -> Option<ModalSpec> {
        self.extensions
            .get(ext_id)
            .and_then(|ext| ext.manifest.effective_modal_spec())
    }

    /// Invokes a modal extension's optional `on_open(state, args, modal_ctx)` hook.
    ///
    /// Returns `None` if the extension does not exist, is not active, or threw an error;
    /// returns `Some(ModalOpenOutcome)` on normal completion (with `cancel = false` if `on_open`
    /// is omitted or returns `nil`).
    pub fn on_modal_open(
        &mut self,
        ext_id: &str,
        args: serde_json::Value,
        ctx: &ModalCtx,
    ) -> Option<ModalOpenOutcome> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;
        if !ext.manifest.has_kind(ExtensionKind::Modal) {
            return None;
        }

        if !matches!(ext.status, ExtensionStatus::Active) {
            return None;
        }
        let lua = ext.lua.as_ref()?;

        let call_res = (|| -> Result<ModalOpenOutcome, (bool, String, String)> {
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let Some(on_open_fn) = module
                .get::<Option<Function>>("on_open")
                .map_err(|e| split_lua_error(&e, false))?
            else {
                return Ok(ModalOpenOutcome::default());
            };
            let lua_args = to_lua_value(lua, &args).map_err(|e| split_lua_error(&e, false))?;
            let lua_ctx = to_lua_value(lua, ctx).map_err(|e| split_lua_error(&e, false))?;

            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            let ret: Value = on_open_fn
                .call::<Value>((state, lua_args, lua_ctx))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(budget)?;

            match ret {
                Value::Nil => Ok(ModalOpenOutcome::default()),
                Value::Boolean(allowed) => Ok(ModalOpenOutcome {
                    cancel: !allowed,
                    notify: None,
                }),
                Value::Table(t) => {
                    let cancel = match t
                        .raw_get::<Value>("cancel")
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
                    {
                        Value::Nil => false,
                        Value::Boolean(b) => b,
                        other => {
                            return Err((
                                false,
                                format!(
                                    "on_open().cancel must be a boolean, got {}",
                                    other.type_name()
                                ),
                                String::new(),
                            ));
                        }
                    };
                    let notify = match t
                        .raw_get::<Value>("notify")
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
                    {
                        Value::Nil => None,
                        Value::String(s) => Some(
                            s.to_str()
                                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
                                .to_owned(),
                        ),
                        other => {
                            return Err((
                                false,
                                format!(
                                    "on_open().notify must be a string, got {}",
                                    other.type_name()
                                ),
                                String::new(),
                            ));
                        }
                    };
                    Ok(ModalOpenOutcome { cancel, notify })
                }
                other => Err((
                    false,
                    format!(
                        "on_open() must return nil, boolean, or {{ cancel?, notify? }} table, got {}",
                        other.type_name()
                    ),
                    String::new(),
                )),
            }
        })();

        ext.dirty = true;
        ext.bar_cache.clear();

        match call_res {
            Ok(outcome) => Some(outcome),
            Err((_, message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                None
            }
        }
    }

    /// Invokes a modal extension's optional `on_close(state, reason)` hook.
    pub fn on_modal_close(&mut self, ext_id: &str, reason: &str) {
        let budget = self.interrupt_budget;
        let Some(ext) = self.extensions.get_mut(ext_id) else {
            return;
        };
        if !ext.manifest.has_kind(ExtensionKind::Modal) {
            return;
        }
        if !matches!(ext.status, ExtensionStatus::Active) {
            return;
        }
        let Some(lua) = ext.lua.as_ref() else {
            return;
        };

        let call_res = (|| -> Result<(), (bool, String, String)> {
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let Some(on_close_fn) = module
                .get::<Option<Function>>("on_close")
                .map_err(|e| split_lua_error(&e, false))?
            else {
                return Ok(());
            };
            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            on_close_fn
                .call::<()>((state, reason))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(budget)?;
            Ok(())
        })();

        ext.dirty = true;
        ext.bar_cache.clear();

        if let Err((_, message, traceback)) = call_res {
            record_extension_error(ext, &message, &traceback);
        }
    }

    /// Renders a standalone modal extension's declarative [`ViewNode`] tree via `render_modal`.
    pub fn render_modal(&mut self, ext_id: &str, ctx: &ModalCtx) -> Option<ViewNode> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;
        if !ext.manifest.has_kind(ExtensionKind::Modal) {
            return None;
        }

        match &ext.status {
            ExtensionStatus::Disabled => return None,
            ExtensionStatus::Error { message, .. } => {
                return Some(ViewNode::error_badge(ext_id, message));
            }
            ExtensionStatus::Active => {}
        }

        let started = Instant::now();
        let result = invoke_render(ext, &["render_modal"], ctx, budget);
        let elapsed_us = started.elapsed().as_micros() as u64;

        match result {
            Ok(node) => {
                ext.diagnostics.modal_renders += 1;
                ext.diagnostics.last_render_us = elapsed_us;
                node
            }
            Err((message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                Some(ViewNode::error_badge(ext_id, &message))
            }
        }
    }

    /// Dispatches a keyboard event to a modal extension's optional
    /// `on_key(state, key_event) -> boolean?`.
    ///
    /// Returns `true` if the extension consumed the key event, `false` otherwise.
    pub fn on_modal_key(&mut self, ext_id: &str, key_event: serde_json::Value) -> bool {
        let budget = self.interrupt_budget;
        let Some(ext) = self.extensions.get_mut(ext_id) else {
            return false;
        };
        if !ext.manifest.has_kind(ExtensionKind::Modal) {
            return false;
        }
        if !matches!(ext.status, ExtensionStatus::Active) {
            return false;
        }
        let Some(lua) = ext.lua.as_ref() else {
            return false;
        };

        let call_res = (|| -> Result<bool, (bool, String, String)> {
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let Some(on_key_fn) = module
                .get::<Option<Function>>("on_key")
                .map_err(|e| split_lua_error(&e, false))?
            else {
                return Ok(false);
            };
            let lua_event =
                to_lua_value(lua, &key_event).map_err(|e| split_lua_error(&e, false))?;
            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            let ret: Value = on_key_fn
                .call::<Value>((state, lua_event))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(budget)?;
            Ok(matches!(ret, Value::Boolean(true)))
        })();

        ext.dirty = true;
        ext.bar_cache.clear();

        match call_res {
            Ok(consumed) => consumed,
            Err((_, message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                false
            }
        }
    }

    /// Dispatches a UI interaction (`on_action`) to an extension and invalidates its render cache.
    ///
    /// # Errors
    /// Returns [`LuauError::ExtensionNotFound`], [`LuauError::InterruptTimeout`], or
    /// [`LuauError::ExtensionRuntime`].
    pub fn dispatch_action(
        &mut self,
        ext_id: &str,
        action_id: &str,
        payload: serde_json::Value,
    ) -> Result<(), LuauError> {
        let budget = self.interrupt_budget;
        let ext = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;

        if !matches!(ext.status, ExtensionStatus::Active) {
            return Ok(());
        }

        let Some(lua) = ext.lua.as_ref() else {
            return Ok(());
        };

        let call_res = (|| -> Result<(), (bool, String, String)> {
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let func: Option<Function> = module
                .get("on_action")
                .map_err(|e| split_lua_error(&e, false))?;
            let Some(on_action_fn) = func else {
                return Ok(());
            };
            let lua_payload =
                to_lua_value(lua, &payload).map_err(|e| split_lua_error(&e, false))?;
            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            on_action_fn
                .call::<()>((state, action_id, lua_payload))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(budget)?;
            Ok(())
        })();

        ext.dirty = true;
        ext.bar_cache.clear();
        let res = match call_res {
            Ok(()) => Ok(()),
            Err((timed_out, message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                if timed_out {
                    Err(LuauError::InterruptTimeout {
                        extension_id: ext_id.to_owned(),
                        budget_ms: budget.as_millis() as u64,
                    })
                } else {
                    Err(LuauError::ExtensionRuntime {
                        extension_id: ext_id.to_owned(),
                        message,
                        traceback,
                    })
                }
            }
        };
        self.bump_state_revision();
        res
    }

    /// Alias for [`Self::dispatch_action`].
    ///
    /// # Errors
    /// Returns [`LuauError::ExtensionNotFound`], [`LuauError::InterruptTimeout`], or
    /// [`LuauError::ExtensionRuntime`].
    pub fn on_action(
        &mut self,
        ext_id: &str,
        action_id: &str,
        payload: serde_json::Value,
    ) -> Result<(), LuauError> {
        self.dispatch_action(ext_id, action_id, payload)
    }

    /// Fans out a topic event only to extensions subscribed to `topic`, returning notified
    /// extension IDs.
    ///
    /// A module-level `on_event(state, topic, payload)` hook may explicitly return `false` when
    /// the event produced no visual/state change, suppressing redundant bar cache invalidation.
    pub fn deliver_event(&mut self, topic: &str, payload: serde_json::Value) -> Vec<String> {
        let budget = self.interrupt_budget;
        let mut notified = Vec::new();

        for (ext_id, ext) in &mut self.extensions {
            if !matches!(ext.status, ExtensionStatus::Active) {
                continue;
            }
            if check_topic_capability(topic, |cap| ext.manifest.has_capability(cap)).is_err() {
                continue;
            }
            if deliver_event_to_instance(ext, topic, &payload, budget) {
                notified.push(ext_id.clone());
            }
        }

        if !notified.is_empty() {
            self.bump_state_revision();
        }

        notified
    }

    /// Alias for [`Self::deliver_event`].
    pub fn on_event(&mut self, topic: &str, payload: serde_json::Value) -> Vec<String> {
        self.deliver_event(topic, payload)
    }

    /// Fires any due local timers scheduled through `shell.timer.*` (when the active
    /// [`HostBridge`] delegates timer scheduling to [`ExtensionManager`]) whose deadline is at or
    /// before `now`.
    ///
    /// Returns the deduplicated list of extension IDs whose handlers ran.
    pub fn tick_timers(&mut self, now: Instant) -> Vec<String> {
        let due = {
            let mut queue = self
                .local_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.pop_due(now)
        };

        if due.is_empty() {
            return Vec::new();
        }

        let budget = self.interrupt_budget;
        let mut notified = Vec::new();
        let mut seen = BTreeSet::new();

        for (ext_id, timer_id, topic) in due {
            let Some(ext) = self.extensions.get_mut(&ext_id) else {
                continue;
            };
            if !matches!(ext.status, ExtensionStatus::Active) {
                continue;
            }
            let payload = serde_json::json!({
                "timer_id": timer_id,
                "topic": topic,
            });
            if deliver_event_to_instance(ext, &topic, &payload, budget)
                && seen.insert(ext_id.clone())
            {
                notified.push(ext_id);
            }
        }

        if !notified.is_empty() {
            self.bump_state_revision();
        }

        notified
    }

    /// Dispatches an IPC command to the extension that registered `target` (or whose ID matches
    /// `target`).
    ///
    /// # Errors
    /// Returns [`LuauError::IpcTargetNotFound`], [`LuauError::InterruptTimeout`], or
    /// [`LuauError::ExtensionRuntime`].
    pub fn on_ipc(
        &mut self,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, LuauError> {
        let budget = self.interrupt_budget;
        let owner_id = self
            .extensions
            .iter()
            .find_map(|(id, ext)| {
                let owns_target = ext
                    .bindings
                    .lock()
                    .map(|b| b.ipc_targets.contains(target))
                    .unwrap_or(false);
                if owns_target || id == target {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .ok_or_else(|| LuauError::IpcTargetNotFound(target.to_owned()))?;

        let ext = self
            .extensions
            .get_mut(&owner_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(owner_id.clone()))?;

        match &ext.status {
            ExtensionStatus::Disabled => {
                return Err(LuauError::IpcTargetNotFound(target.to_owned()));
            }
            ExtensionStatus::Error { message, traceback } => {
                return Err(LuauError::ExtensionRuntime {
                    extension_id: owner_id,
                    message: message.clone(),
                    traceback: traceback.clone(),
                });
            }
            ExtensionStatus::Active => {}
        }

        let Some(lua) = ext.lua.as_ref() else {
            return Ok(serde_json::Value::Null);
        };

        let call_res = (|| -> Result<serde_json::Value, (bool, String, String)> {
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let handlers: Table = lua
                .named_registry_value(IPC_HANDLERS_KEY)
                .map_err(|e| split_lua_error(&e, false))?;

            let lua_args = to_lua_value(lua, &serde_json::Value::Array(args))
                .map_err(|e| split_lua_error(&e, false))?;

            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            let ret: Value = if let Value::Function(cb) = handlers
                .get::<Value>(target)
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            {
                cb.call::<Value>((action, lua_args, state))
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            } else if let Some(on_ipc_fn) = module
                .get::<Option<Function>>("on_ipc")
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            {
                on_ipc_fn
                    .call::<Value>((state, action, lua_args))
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            } else {
                Value::Nil
            };
            guard.check_timeout(budget)?;

            if matches!(ret, Value::Nil) {
                Ok(serde_json::Value::Null)
            } else {
                let converted = lua
                    .from_value(ret)
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                guard.check_timeout(budget)?;
                Ok(converted)
            }
        })();

        ext.dirty = true;
        ext.bar_cache.clear();

        let res = match call_res {
            Ok(val) => Ok(val),
            Err((timed_out, message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                if timed_out {
                    Err(LuauError::InterruptTimeout {
                        extension_id: owner_id,
                        budget_ms: budget.as_millis() as u64,
                    })
                } else {
                    Err(LuauError::ExtensionRuntime {
                        extension_id: owner_id,
                        message,
                        traceback,
                    })
                }
            }
        };
        self.bump_state_revision();
        res
    }

    /// Notifies an extension that its inline configuration changed (`on_config_changed`).
    ///
    /// # Errors
    /// Returns [`LuauError::ExtensionNotFound`], [`LuauError::InterruptTimeout`], or
    /// [`LuauError::ExtensionRuntime`].
    pub fn on_config_changed(
        &mut self,
        ext_id: &str,
        new_config: serde_json::Value,
    ) -> Result<(), LuauError> {
        let budget = self.interrupt_budget;
        let ext = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;

        if !matches!(ext.status, ExtensionStatus::Active) {
            return Ok(());
        }

        let merged = merge_config(&ext.manifest.defaults, new_config);
        let Some(lua) = ext.lua.as_ref() else {
            return Ok(());
        };

        let call_res = (|| -> Result<(), (bool, String, String)> {
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let Some(on_cfg_fn) = module
                .get::<Option<Function>>("on_config_changed")
                .map_err(|e| split_lua_error(&e, false))?
            else {
                return Ok(());
            };
            let lua_cfg = to_lua_value(lua, &merged).map_err(|e| split_lua_error(&e, false))?;
            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            on_cfg_fn
                .call::<()>((state, lua_cfg))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(budget)?;
            Ok(())
        })();

        ext.dirty = true;
        ext.bar_cache.clear();

        let res = match call_res {
            Ok(()) => Ok(()),
            Err((timed_out, message, traceback)) => {
                record_extension_error(ext, &message, &traceback);
                if timed_out {
                    Err(LuauError::InterruptTimeout {
                        extension_id: ext_id.to_owned(),
                        budget_ms: budget.as_millis() as u64,
                    })
                } else {
                    Err(LuauError::ExtensionRuntime {
                        extension_id: ext_id.to_owned(),
                        message,
                        traceback,
                    })
                }
            }
        };
        self.bump_state_revision();
        res
    }

    /// Finds the extension ID owning a filesystem path (for hot-reload mapping).
    #[must_use]
    pub fn extension_id_for_path(&self, path: &Path) -> Option<String> {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        for (id, ext) in &self.extensions {
            let ext_root = std::fs::canonicalize(&ext.dir).unwrap_or_else(|_| ext.dir.clone());
            if canonical.starts_with(&ext_root) {
                return Some(id.clone());
            }
        }
        None
    }

    fn cancel_all_timers_for(&self, ext_id: &str) {
        let _ = self.host.timer_cancel_all(ext_id);
        let mut queue = self
            .local_timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.cancel_all(ext_id);
    }

    fn validate_modal_command_uniqueness(
        &self,
        manifest: &ExtensionManifest,
    ) -> Result<(), LuauError> {
        let Some(spec) = manifest.effective_modal_spec() else {
            return Ok(());
        };
        for (other_id, other_ext) in &self.extensions {
            if other_id == &manifest.id {
                continue;
            }
            let Some(other_spec) = other_ext.manifest.effective_modal_spec() else {
                continue;
            };
            if other_spec.commands.iter().any(|cmd| cmd == &manifest.id) {
                return Err(LuauError::ManifestValidation {
                    extension_id: manifest.id.clone(),
                    message: format!(
                        "modal extension id '{}' collides with a modal command registered by '{}'",
                        manifest.id, other_id
                    ),
                });
            }
            for cmd in &spec.commands {
                if cmd == other_id || other_spec.commands.iter().any(|existing| existing == cmd) {
                    return Err(LuauError::ManifestValidation {
                        extension_id: manifest.id.clone(),
                        message: format!(
                            "modal command '{cmd}' is already registered by extension '{other_id}'"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    fn destroy_extension(&mut self, ext_id: &str) {
        let budget = self.interrupt_budget;
        if let Some(ext) = self.extensions.get_mut(ext_id)
            && let Some(lua) = ext.lua.as_ref()
        {
            let res: mlua::Result<()> = (|| {
                let module: Table = lua.named_registry_value(MODULE_KEY)?;
                let state: Value = lua.named_registry_value(STATE_KEY)?;
                if let Some(destroy_fn) = module.get::<Option<Function>>("destroy")? {
                    let _guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
                    destroy_fn.call::<()>(state)?;
                }
                Ok(())
            })();
            if let Err(err) = res {
                tracing::warn!(extension = %ext_id, "error during destroy(): {err}");
            }
        }
        self.cancel_all_timers_for(ext_id);
    }

    fn resolve_extension_location(
        &self,
        ext_id: &str,
    ) -> Result<(PathBuf, ManifestSource), LuauError> {
        // Check user_dir first so newly added user overrides take precedence on reload.
        if let Some(user_root) = &self.user_dir
            && let Some(dir) = find_extension_dir_by_id(user_root, ext_id)
        {
            return Ok((dir, ManifestSource::User));
        }
        if let Some(bundled_root) = &self.bundled_dir
            && let Some(dir) = find_extension_dir_by_id(bundled_root, ext_id)
        {
            return Ok((dir, ManifestSource::Bundled));
        }
        if let Some(existing) = self.extensions.get(ext_id) {
            return Ok((existing.dir.clone(), existing.source));
        }
        Err(LuauError::ExtensionNotFound(ext_id.to_owned()))
    }

    fn instantiate_extension(
        &self,
        manifest: ExtensionManifest,
        source: ManifestSource,
        dir: PathBuf,
    ) -> (ExtensionInstance, Option<LuauError>) {
        let bindings = Arc::new(Mutex::new(ExtensionBindings::default()));
        let interrupt_budget = InterruptBudget::new();
        let mut instance = ExtensionInstance {
            manifest: manifest.clone(),
            source,
            dir: dir.clone(),
            lua: None,
            bindings: bindings.clone(),
            interrupt_budget: Arc::clone(&interrupt_budget),
            status: ExtensionStatus::Active,
            diagnostics: ExtensionDiagnostics::default(),
            bar_cache: HashMap::new(),
            last_panel_open: HashMap::new(),
            dirty: true,
        };

        let lua = Lua::new();
        let init_res = (|| -> Result<(), (bool, String, String)> {
            let ui_table = register_ui_module(&lua).map_err(|e| split_lua_error(&e, false))?;
            let shell_table = register_shell_module_with_runtime(
                &lua,
                &manifest.id,
                &manifest.capabilities,
                &manifest.defaults,
                self.host.clone(),
                bindings.clone(),
                Arc::clone(&interrupt_budget),
                Arc::clone(&self.local_timers),
            )
            .map_err(|e| split_lua_error(&e, false))?;
            let require_fn =
                register_sandboxed_require(&lua, &dir).map_err(|e| split_lua_error(&e, false))?;

            let globals = lua.globals();
            globals
                .set("ui", ui_table)
                .map_err(|e| split_lua_error(&e, false))?;
            globals
                .set("shell", shell_table)
                .map_err(|e| split_lua_error(&e, false))?;
            globals
                .set("require", require_fn)
                .map_err(|e| split_lua_error(&e, false))?;

            // Freeze stdlib and host tables before executing untrusted Luau code.
            lua.sandbox(true).map_err(|e| split_lua_error(&e, false))?;

            let canonical_root = std::fs::canonicalize(&dir).map_err(|io_err| {
                (
                    false,
                    format!(
                        "failed to canonicalize extension dir {}: {io_err}",
                        dir.display()
                    ),
                    String::new(),
                )
            })?;
            let entry_path = dir.join(&manifest.entry);
            let canonical_entry = std::fs::canonicalize(&entry_path).map_err(|io_err| {
                (
                    false,
                    format!("failed to resolve {}: {io_err}", entry_path.display()),
                    String::new(),
                )
            })?;
            if !canonical_entry.starts_with(&canonical_root) {
                return Err((
                    false,
                    format!(
                        "manifest entry '{}' escapes extension directory",
                        manifest.entry
                    ),
                    String::new(),
                ));
            }
            let script = std::fs::read_to_string(&canonical_entry).map_err(|io_err| {
                (
                    false,
                    format!("failed to read {}: {io_err}", canonical_entry.display()),
                    String::new(),
                )
            })?;

            let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
            let guard = InterruptGuard::new(&lua, &interrupt_budget, self.interrupt_budget);
            let module_val: Value = lua
                .load(&script)
                .set_name(&chunk_name)
                .eval()
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(self.interrupt_budget)?;

            let module = match module_val {
                Value::Table(t) => t,
                other => {
                    return Err((
                        false,
                        format!(
                            "extension entry '{}' must return a module table, got {}",
                            manifest.entry,
                            other.type_name()
                        ),
                        String::new(),
                    ));
                }
            };

            lua.set_named_registry_value(MODULE_KEY, module.clone())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;

            // Merge manifest defaults with host config overrides.
            let host_cfg = {
                let _pause = interrupt_budget.pause();
                self.host
                    .config_get(&manifest.id)
                    .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()))
            };
            let merged_cfg = merge_config(&manifest.defaults, host_cfg);

            let init_ctx = lua
                .create_table()
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            init_ctx
                .set("id", manifest.id.as_str())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            init_ctx
                .set("name", manifest.name.as_str())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            init_ctx
                .set("version", manifest.version.as_str())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            init_ctx
                .set("dir", dir.to_string_lossy().as_ref())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            init_ctx
                .set(
                    "config",
                    to_lua_value(&lua, &merged_cfg)
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?,
                )
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;

            let state = if let Some(init_fn) = module
                .get::<Option<Function>>("init")
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            {
                let res = init_fn
                    .call::<Value>(init_ctx)
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                guard.check_timeout(self.interrupt_budget)?;
                if matches!(res, Value::Nil) {
                    Value::Table(
                        lua.create_table()
                            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?,
                    )
                } else {
                    res
                }
            } else {
                Value::Table(
                    lua.create_table()
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?,
                )
            };

            lua.set_named_registry_value(STATE_KEY, state)
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;

            Ok(())
        })();

        let load_err = match init_res {
            Ok(()) => {
                instance.lua = Some(lua);
                None
            }
            Err((timed_out, message, traceback)) => {
                record_extension_error(&mut instance, &message, &traceback);
                if timed_out {
                    Some(LuauError::InterruptTimeout {
                        extension_id: instance.manifest.id.clone(),
                        budget_ms: self.interrupt_budget.as_millis() as u64,
                    })
                } else {
                    Some(LuauError::ExtensionRuntime {
                        extension_id: instance.manifest.id.clone(),
                        message,
                        traceback,
                    })
                }
            }
        };

        (instance, load_err)
    }
}

fn deliver_event_to_instance(
    ext: &mut ExtensionInstance,
    topic: &str,
    payload: &serde_json::Value,
    budget: Duration,
) -> bool {
    let subscribed_patterns: Vec<String> = ext
        .bindings
        .lock()
        .map(|b| {
            b.subscribed_topics
                .iter()
                .filter(|pat| topic_matches(pat, topic))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    if subscribed_patterns.is_empty() {
        return false;
    }

    let Some(lua) = ext.lua.as_ref() else {
        return false;
    };

    let call_res = (|| -> Result<bool, (bool, String, String)> {
        let state: Value = lua
            .named_registry_value(STATE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let module: Table = lua
            .named_registry_value(MODULE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let handlers: Table = lua
            .named_registry_value(TOPIC_HANDLERS_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let lua_payload = to_lua_value(lua, payload).map_err(|e| split_lua_error(&e, false))?;

        let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
        let mut ran_callback = false;

        for pattern in &subscribed_patterns {
            if let Value::Table(list) = handlers
                .get::<Value>(pattern.as_str())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            {
                for i in 1..=list.raw_len() {
                    if let Value::Function(cb) = list
                        .raw_get::<Value>(i)
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
                    {
                        ran_callback = true;
                        cb.call::<()>((lua_payload.clone(), topic, state.clone()))
                            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                        guard.check_timeout(budget)?;
                    }
                }
            }
        }

        let mut module_changed = true;
        if let Some(on_event_fn) = module
            .get::<Option<Function>>("on_event")
            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
        {
            let ret = on_event_fn
                .call::<Value>((state, topic, lua_payload))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout(budget)?;
            module_changed = !matches!(ret, Value::Boolean(false));
        }

        Ok(ran_callback || module_changed)
    })();

    match call_res {
        Ok(true) => {
            ext.dirty = true;
            ext.bar_cache.clear();
            true
        }
        Ok(false) => false,
        Err((_, message, traceback)) => {
            ext.dirty = true;
            ext.bar_cache.clear();
            record_extension_error(ext, &message, &traceback);
            true
        }
    }
}

fn invoke_render<C: Serialize>(
    ext: &ExtensionInstance,
    hooks: &[&str],
    ctx: &C,
    budget: Duration,
) -> Result<Option<ViewNode>, (String, String)> {
    let Some(lua) = ext.lua.as_ref() else {
        return Ok(None);
    };

    let module: Table = lua
        .named_registry_value(MODULE_KEY)
        .map_err(|e| drop_timeout(split_lua_error(&e, false)))?;
    let state: Value = lua
        .named_registry_value(STATE_KEY)
        .map_err(|e| drop_timeout(split_lua_error(&e, false)))?;

    let mut render_fn: Option<Function> = None;
    for hook in hooks {
        if let Some(func) = module
            .get::<Option<Function>>(*hook)
            .map_err(|e| drop_timeout(split_lua_error(&e, false)))?
        {
            render_fn = Some(func);
            break;
        }
    }
    let Some(render_fn) = render_fn else {
        return Ok(None);
    };

    let lua_ctx = to_lua_value(lua, ctx).map_err(|e| drop_timeout(split_lua_error(&e, false)))?;

    let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
    let ret: Value = render_fn
        .call::<Value>((state, lua_ctx))
        .map_err(|e| drop_timeout(split_lua_error(&e, guard.was_timed_out())))?;
    guard.check_timeout(budget).map_err(drop_timeout)?;

    let lowered =
        ViewNode::from_lua_optional(lua, ret).map_err(|err| (err.to_string(), String::new()))?;
    guard.check_timeout(budget).map_err(drop_timeout)?;
    Ok(lowered)
}

fn record_extension_error(ext: &mut ExtensionInstance, message: &str, traceback: &str) {
    tracing::error!(
        extension = %ext.manifest.id,
        error = %message,
        traceback = %traceback,
        "Luau extension runtime error"
    );
    ext.status = ExtensionStatus::Error {
        message: message.to_owned(),
        traceback: traceback.to_owned(),
    };
    ext.diagnostics.errors += 1;
    ext.bar_cache.clear();
    ext.last_panel_open.clear();
    ext.dirty = true;
}

fn split_lua_error(err: &mlua::Error, timed_out: bool) -> (bool, String, String) {
    match err {
        mlua::Error::CallbackError { traceback, cause } => {
            (timed_out, cause.to_string(), traceback.clone())
        }
        other => (timed_out, other.to_string(), String::new()),
    }
}

fn drop_timeout((_, message, traceback): (bool, String, String)) -> (String, String) {
    (message, traceback)
}

fn topic_matches(pattern: &str, topic: &str) -> bool {
    if pattern == "*" || pattern == topic {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return topic == prefix
            || topic
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'));
    }
    false
}

fn find_extension_dir_by_id(root: &Path, ext_id: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.toml");
        if let Ok(manifest) = ExtensionManifest::from_file(&manifest_path)
            && manifest.id == ext_id
        {
            return Some(dir);
        }
    }
    None
}

/// Registers a sandboxed `require(module_name)` that strictly resolves `.luau` files inside
/// `ext_root`.
fn register_sandboxed_require(lua: &Lua, ext_root: &Path) -> mlua::Result<Function> {
    lua.set_named_registry_value(LOADED_MODULES_KEY, lua.create_table()?)?;
    let canonical_root = std::fs::canonicalize(ext_root).map_err(|e| {
        mlua::Error::RuntimeError(format!(
            "failed to canonicalize extension root {}: {e}",
            ext_root.display()
        ))
    })?;

    lua.create_function(move |lua, module_name: String| {
        let resolved = resolve_sandboxed_module_path(&canonical_root, &module_name)?;
        let cache_key = resolved.to_string_lossy().into_owned();

        let loaded: Table = lua.named_registry_value(LOADED_MODULES_KEY)?;
        if let Ok(cached) = loaded.get::<Value>(cache_key.as_str())
            && !matches!(cached, Value::Nil)
        {
            return Ok(cached);
        }

        let source = std::fs::read_to_string(&resolved).map_err(|e| {
            mlua::Error::RuntimeError(format!("require('{module_name}') failed to read file: {e}"))
        })?;

        // Mark sentinel to break infinite recursion on circular require.
        loaded.set(cache_key.as_str(), Value::Boolean(true))?;

        let chunk_name = format!("@{module_name}.luau");
        let eval_res: mlua::Result<MultiValue> = lua.load(&source).set_name(&chunk_name).eval();
        match eval_res {
            Ok(results) => {
                let export = results.into_iter().next().unwrap_or(Value::Boolean(true));
                loaded.set(cache_key.as_str(), export.clone())?;
                Ok(export)
            }
            Err(err) => {
                let _ = loaded.set(cache_key.as_str(), Value::Nil);
                Err(err)
            }
        }
    })
}

fn resolve_sandboxed_module_path(
    canonical_root: &Path,
    module_name: &str,
) -> mlua::Result<PathBuf> {
    let trimmed = module_name.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(mlua::Error::RuntimeError(
            "require() module name must be a non-empty valid path".to_owned(),
        ));
    }

    // Strip optional leading `./` and optional `.luau` extension.
    let without_prefix = trimmed.strip_prefix("./").unwrap_or(trimmed);
    let normalized = without_prefix
        .strip_suffix(".luau")
        .unwrap_or(without_prefix);
    if normalized.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "require('{module_name}') denied: empty module path"
        )));
    }

    // Reject path traversal attempts up front (both slash-based and dot-based).
    if normalized.starts_with('/')
        || normalized.starts_with('\\')
        || normalized.contains("..")
        || normalized.contains('\\')
    {
        return Err(mlua::Error::RuntimeError(format!(
            "require('{module_name}') denied: path traversal outside extension directory is forbidden"
        )));
    }

    // Convert dot notation (`sub.mod`) to path separators if no `/` is present.
    let rel_str = if normalized.contains('/') {
        normalized.to_owned()
    } else {
        normalized.replace('.', "/")
    };

    let rel_path = Path::new(&rel_str);
    let mut has_component = false;
    for component in rel_path.components() {
        has_component = true;
        if !matches!(component, Component::Normal(_)) {
            return Err(mlua::Error::RuntimeError(format!(
                "require('{module_name}') denied: invalid path component"
            )));
        }
    }
    if !has_component {
        return Err(mlua::Error::RuntimeError(format!(
            "require('{module_name}') denied: empty module path"
        )));
    }

    let candidates = [
        canonical_root.join(format!("{rel_str}.luau")),
        canonical_root.join(&rel_str).join("init.luau"),
    ];

    for candidate in candidates {
        if candidate.is_file() {
            let canonical_file = std::fs::canonicalize(&candidate).map_err(|e| {
                mlua::Error::RuntimeError(format!(
                    "require('{module_name}') canonicalize error: {e}"
                ))
            })?;
            if !canonical_file.starts_with(canonical_root) {
                return Err(mlua::Error::RuntimeError(format!(
                    "require('{module_name}') denied: resolved symlink escapes extension directory"
                )));
            }
            return Ok(canonical_file);
        }
    }

    Err(mlua::Error::RuntimeError(format!(
        "require('{module_name}') not found inside extension directory"
    )))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tempfile::TempDir;

    use super::*;
    use crate::host_bridge::{HostResult, NoopHostBridge};

    fn write_ext(dir: &Path, manifest: &str, init_luau: &str) {
        std::fs::create_dir_all(dir).expect("create extension directory");
        std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest.toml");
        std::fs::write(dir.join("init.luau"), init_luau).expect("write init.luau");
    }

    #[derive(Default)]
    struct InitCountingHostBridge {
        init_calls: AtomicUsize,
    }

    impl InitCountingHostBridge {
        fn init_calls(&self) -> usize {
            self.init_calls.load(Ordering::SeqCst)
        }
    }

    impl HostBridge for InitCountingHostBridge {
        fn compositor_call(
            &self,
            _ext_id: &str,
            method: &str,
            _params: serde_json::Value,
        ) -> HostResult<serde_json::Value> {
            if method == "workspaces" {
                self.init_calls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(serde_json::json!([]))
        }
    }

    #[test]
    fn reload_extension_preserves_disabled_status_and_updates_metadata_until_reenabled() {
        let tmp = TempDir::new().expect("tempdir");
        let bundled_dir = tmp.path().join("bundled");
        let user_dir = tmp.path().join("user");
        let bundled_ext_dir = bundled_dir.join("perf");

        write_ext(
            &bundled_ext_dir,
            r#"
id = "kylver.perf"
name = "Perf Bundled"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor", "timer", "ipc"]
"#,
            r#"
local M = {}
function M.init(ctx)
    shell.compositor.workspaces()
    shell.timer.every_ms(10, "perf.tick")
    shell.ipc.register("perf-ctl", function(_action, _args, _state)
        return "v1"
    end)
    return { label = "v1:" .. ctx.version, ticks = 0 }
end
function M.on_event(state, topic)
    if topic == "perf.tick" then
        state.ticks += 1
        return true
    end
    return false
end
function M.render_bar(state)
    return ui.text(state.label)
end
return M
"#,
        );

        let host = Arc::new(InitCountingHostBridge::default());
        let mut mgr =
            ExtensionManager::with_dirs(host.clone(), Some(bundled_dir), Some(user_dir.clone()));
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "unexpected load errors: {errs:?}");
        assert_eq!(host.init_calls(), 1);
        assert_eq!(
            mgr.extension_status("kylver.perf"),
            Some(&ExtensionStatus::Active)
        );
        assert_eq!(
            mgr.on_ipc("perf-ctl", "ping", Vec::new())
                .expect("ipc active"),
            serde_json::json!("v1")
        );

        mgr.set_enabled("kylver.perf", false)
            .expect("disable extension");
        assert_eq!(
            mgr.extension_status("kylver.perf"),
            Some(&ExtensionStatus::Disabled)
        );
        assert!(
            mgr.extensions
                .get("kylver.perf")
                .expect("ext")
                .lua
                .is_none()
        );

        // Add a user override with a newer manifest and script while disabled.
        let user_ext_dir = user_dir.join("perf");
        write_ext(
            &user_ext_dir,
            r#"
id = "kylver.perf"
name = "Perf Override"
version = "0.2.0"
kinds = ["bar"]
capabilities = ["compositor", "timer", "ipc"]
"#,
            r#"
local M = {}
function M.init(ctx)
    shell.compositor.workspaces()
    shell.timer.every_ms(10, "perf.tick")
    shell.ipc.register("perf-ctl", function(_action, _args, _state)
        return "v2"
    end)
    return { label = "v2:" .. ctx.version, ticks = 0 }
end
function M.on_event(state, topic)
    if topic == "perf.tick" then
        state.ticks += 1
        return true
    end
    return false
end
function M.render_bar(state)
    return ui.text(state.label)
end
return M
"#,
        );

        let rev_before = mgr.state_revision();
        mgr.reload_extension("kylver.perf")
            .expect("reload disabled extension");

        assert_eq!(
            mgr.extension_status("kylver.perf"),
            Some(&ExtensionStatus::Disabled)
        );
        assert!(
            mgr.extensions
                .get("kylver.perf")
                .expect("ext")
                .lua
                .is_none(),
            "disabled reload must not instantiate a Luau VM"
        );
        assert_eq!(host.init_calls(), 1, "disabled reload must not run M.init");
        assert_eq!(
            mgr.extension_source("kylver.perf"),
            Some(ManifestSource::User)
        );
        assert_eq!(
            mgr.extensions.get("kylver.perf").expect("ext").dir,
            user_ext_dir
        );
        let manifest = mgr
            .extension_manifest("kylver.perf")
            .expect("reloaded manifest");
        assert_eq!(manifest.name, "Perf Override");
        assert_eq!(manifest.version, "0.2.0");
        assert_eq!(mgr.diagnostics("kylver.perf").expect("diag").reloads, 1);
        assert!(mgr.state_revision() > rev_before);
        assert!(
            mgr.render_bar("kylver.perf", &MonitorCtx::default())
                .is_none()
        );
        assert!(
            mgr.tick_timers(Instant::now() + Duration::from_secs(60))
                .is_empty()
        );
        assert!(matches!(
            mgr.on_ipc("perf-ctl", "ping", Vec::new()),
            Err(LuauError::IpcTargetNotFound(_))
        ));

        // Re-enabling activates the reloaded user override manifest and script.
        mgr.set_enabled("kylver.perf", true)
            .expect("re-enable reloaded extension");
        assert_eq!(
            mgr.extension_status("kylver.perf"),
            Some(&ExtensionStatus::Active)
        );
        assert_eq!(host.init_calls(), 2);
        assert_eq!(mgr.diagnostics("kylver.perf").expect("diag").reloads, 1);
        let node = mgr
            .render_bar("kylver.perf", &MonitorCtx::default())
            .expect("render after re-enable");
        assert!(matches!(node, ViewNode::Text { text, .. } if text == "v2:0.2.0"));
        assert_eq!(
            mgr.on_ipc("perf-ctl", "ping", Vec::new())
                .expect("ipc after re-enable"),
            serde_json::json!("v2")
        );
        let ticked = mgr.tick_timers(Instant::now() + Duration::from_secs(60));
        assert_eq!(ticked, vec!["kylver.perf".to_owned()]);
    }

    #[test]
    fn reload_all_preserves_disabled_extensions_while_reloading_active_ones() {
        let tmp = TempDir::new().expect("tempdir");
        let active_dir = tmp.path().join("active_ext");
        let disabled_dir = tmp.path().join("disabled_ext");

        write_ext(
            &active_dir,
            r#"
id = "kylver.active"
name = "Active"
version = "1.0.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.render_bar()
    return ui.text("active-v1")
end
return M
"#,
        );
        write_ext(
            &disabled_dir,
            r#"
id = "kylver.disabled"
name = "Disabled"
version = "1.0.0"
kinds = ["bar"]
capabilities = ["compositor", "timer"]
"#,
            r#"
local M = {}
function M.init()
    shell.compositor.workspaces()
    shell.timer.every_ms(10, "disabled.tick")
    return {}
end
function M.render_bar()
    return ui.text("disabled-v1")
end
return M
"#,
        );

        let host = Arc::new(InitCountingHostBridge::default());
        let mut mgr = ExtensionManager::new(host.clone());
        mgr.load_extension_dir(&active_dir, ManifestSource::User)
            .expect("load active");
        mgr.load_extension_dir(&disabled_dir, ManifestSource::User)
            .expect("load disabled");
        assert_eq!(host.init_calls(), 1);

        mgr.set_enabled("kylver.disabled", false)
            .expect("disable kylver.disabled");

        // Update both extensions on disk.
        write_ext(
            &active_dir,
            r#"
id = "kylver.active"
name = "Active"
version = "2.0.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.render_bar()
    return ui.text("active-v2")
end
return M
"#,
        );
        write_ext(
            &disabled_dir,
            r#"
id = "kylver.disabled"
name = "Disabled Updated"
version = "2.0.0"
kinds = ["bar"]
capabilities = ["compositor", "timer"]
"#,
            r#"
local M = {}
function M.init()
    shell.compositor.workspaces()
    shell.timer.every_ms(10, "disabled.tick")
    return {}
end
function M.render_bar()
    return ui.text("disabled-v2")
end
return M
"#,
        );

        let errs = mgr.reload_all();
        assert!(errs.is_empty(), "unexpected reload_all errors: {errs:?}");

        // Active extension reloaded and renders new output.
        assert_eq!(
            mgr.extension_status("kylver.active"),
            Some(&ExtensionStatus::Active)
        );
        assert_eq!(mgr.diagnostics("kylver.active").expect("diag").reloads, 1);
        let active_node = mgr
            .render_bar("kylver.active", &MonitorCtx::default())
            .expect("active render");
        assert!(matches!(active_node, ViewNode::Text { text, .. } if text == "active-v2"));

        // Disabled extension stayed Disabled, did not run M.init or timers, and refreshed manifest.
        assert_eq!(
            mgr.extension_status("kylver.disabled"),
            Some(&ExtensionStatus::Disabled)
        );
        assert!(
            mgr.extensions
                .get("kylver.disabled")
                .expect("ext")
                .lua
                .is_none()
        );
        assert_eq!(host.init_calls(), 1);
        assert_eq!(
            mgr.extension_manifest("kylver.disabled")
                .expect("manifest")
                .version,
            "2.0.0"
        );
        assert_eq!(mgr.diagnostics("kylver.disabled").expect("diag").reloads, 1);
        assert!(
            mgr.render_bar("kylver.disabled", &MonitorCtx::default())
                .is_none()
        );
        assert!(
            mgr.tick_timers(Instant::now() + Duration::from_secs(60))
                .is_empty()
        );

        // Re-enabling loads the updated v2 script.
        mgr.set_enabled("kylver.disabled", true)
            .expect("re-enable disabled");
        assert_eq!(
            mgr.extension_status("kylver.disabled"),
            Some(&ExtensionStatus::Active)
        );
        assert_eq!(host.init_calls(), 2);
        let disabled_node = mgr
            .render_bar("kylver.disabled", &MonitorCtx::default())
            .expect("disabled render after re-enable");
        assert!(matches!(disabled_node, ViewNode::Text { text, .. } if text == "disabled-v2"));
    }

    #[test]
    fn reload_extension_keeps_disabled_status_on_invalid_manifest() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("broken_manifest_ext");

        write_ext(
            &ext_dir,
            r#"
id = "kylver.broken"
name = "Broken"
version = "0.1.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.render_bar()
    return ui.text("ok")
end
return M
"#,
        );

        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&ext_dir, ManifestSource::User)
            .expect("load");
        mgr.set_enabled("kylver.broken", false).expect("disable");

        // Break manifest.toml while disabled.
        std::fs::write(ext_dir.join("manifest.toml"), "not = [valid toml")
            .expect("write invalid manifest");

        let rev_before = mgr.state_revision();
        assert!(mgr.reload_extension("kylver.broken").is_err());
        assert_eq!(
            mgr.extension_status("kylver.broken"),
            Some(&ExtensionStatus::Disabled),
            "invalid manifest reload while disabled must keep Disabled status"
        );
        assert!(
            mgr.extensions
                .get("kylver.broken")
                .expect("ext")
                .lua
                .is_none()
        );
        assert!(
            mgr.render_bar("kylver.broken", &MonitorCtx::default())
                .is_none(),
            "disabled extension must not render an error badge"
        );
        assert_eq!(mgr.diagnostics("kylver.broken").expect("diag").errors, 1);
        assert!(mgr.state_revision() > rev_before);

        // Fix manifest.toml, reload, then re-enable.
        write_ext(
            &ext_dir,
            r#"
id = "kylver.broken"
name = "Fixed"
version = "0.2.0"
kinds = ["bar"]
"#,
            r#"
local M = {}
function M.render_bar()
    return ui.text("fixed")
end
return M
"#,
        );
        mgr.reload_extension("kylver.broken")
            .expect("reload fixed manifest");
        assert_eq!(
            mgr.extension_status("kylver.broken"),
            Some(&ExtensionStatus::Disabled)
        );
        assert_eq!(
            mgr.extension_manifest("kylver.broken")
                .expect("manifest")
                .version,
            "0.2.0"
        );

        mgr.set_enabled("kylver.broken", true)
            .expect("re-enable fixed extension");
        assert_eq!(
            mgr.extension_status("kylver.broken"),
            Some(&ExtensionStatus::Active)
        );
        let node = mgr
            .render_bar("kylver.broken", &MonitorCtx::default())
            .expect("render fixed");
        assert!(matches!(node, ViewNode::Text { text, .. } if text == "fixed"));
    }
}
