// SPDX-License-Identifier: MIT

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
        ExtensionBindings, IPC_HANDLERS_KEY, LocalTimerQueue, TOPIC_HANDLERS_KEY, merge_config,
        register_shell_module_with_runtime, to_lua_value,
    },
    ext_manifest::{ExtensionKind, ExtensionManifest, ManifestSource, ModalSpec},
    host_bridge::HostBridge,
    view_node::{ViewNode, register_ui_module},
};

const MODULE_KEY: &str = "__kylver_ext_module";
const STATE_KEY: &str = "__kylver_ext_state";

mod callbacks;
mod events;
mod init;
mod interrupt;
mod isolation;
mod modal;
mod render;
mod require;
#[cfg(test)]
mod tests;

pub(crate) use interrupt::*;
pub use isolation::{
    BarRenderOutcome, DEFAULT_BAR_RENDER_WAIT, DEFAULT_WIDGET_STALE_TIMEOUT, ExtensionHandle,
    InFlightGuard,
};

type CallResult<T> = Result<T, (bool, String, String)>;

/// Default per-callback Luau instruction interrupt budget (50 ms).
pub const DEFAULT_INTERRUPT_BUDGET: Duration = Duration::from_millis(50);

/// Default total per-turn wall-clock budget (6 s) capping repeated or stalled host calls even
/// though CPU accounting pauses during each `HostBridge` invocation.
pub const DEFAULT_WALL_BUDGET: Duration = Duration::from_secs(6);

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
    /// Main-axis space for a resizable widget, including its current allocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_bar_span: Option<f32>,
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
            available_bar_span: None,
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
        let monitor = MonitorCtx::default();
        Self {
            monitor_name: monitor.monitor_name,
            width: monitor.width,
            height: monitor.height,
            scale: monitor.scale,
            font_scale: monitor.font_scale,
            reduce_motion: monitor.reduce_motion,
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
    #[serde(default = "ModalCtx::default_emoji_font")]
    pub emoji_font: bool,
    /// Monotonic counter incremented each time this modal opens.
    pub open_generation: u64,
    /// Structured JSON arguments passed when opening the modal.
    #[serde(default)]
    pub args: serde_json::Value,
}

impl ModalCtx {
    const fn default_emoji_font() -> bool {
        true
    }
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
            emoji_font: Self::default_emoji_font(),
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
    /// `true` when the widget is currently displaying stale data after a timeout or stalled job.
    #[serde(default)]
    pub stale: bool,
    /// Cumulative count of worker/render/callback timeouts recorded for this extension.
    #[serde(default)]
    pub timeouts: u64,
    /// Most recent timeout or isolated runtime error message, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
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

impl ExtensionInstance {
    fn disabled(
        manifest: ExtensionManifest,
        source: ManifestSource,
        dir: PathBuf,
        diagnostics: ExtensionDiagnostics,
    ) -> Self {
        Self {
            manifest,
            source,
            dir,
            lua: None,
            bindings: Arc::new(Mutex::new(ExtensionBindings::default())),
            interrupt_budget: InterruptBudget::new(),
            status: ExtensionStatus::Disabled,
            diagnostics,
            bar_cache: HashMap::new(),
            last_panel_open: HashMap::new(),
            dirty: true,
        }
    }
}

struct ManagedExtension {
    handle: ExtensionHandle,
    status: ExtensionStatus,
    diagnostics: ExtensionDiagnostics,
}

impl ManagedExtension {
    fn new(handle: ExtensionHandle) -> Self {
        let status = handle.status();
        let diagnostics = handle.diagnostics();
        Self {
            handle,
            status,
            diagnostics,
        }
    }

    fn sync_from_handle(&mut self) {
        self.status = self.handle.status();
        self.diagnostics = self.handle.diagnostics();
    }
}

/// Manages discovery, sandboxed execution, caching, error isolation, timers, and hot-reloading
/// of `.luau` shell extensions.
pub struct ExtensionManager {
    host: Arc<dyn HostBridge>,
    bundled_dir: Option<PathBuf>,
    user_dir: Option<PathBuf>,
    interrupt_budget: Duration,
    wall_budget: Duration,
    extensions: BTreeMap<String, ManagedExtension>,
    disabled: BTreeSet<String>,
    local_timers: Arc<Mutex<LocalTimerQueue>>,
    state_revision: u64,
}

impl ExtensionManager {
    /// Creates an empty [`ExtensionManager`] with no discovery directories configured.
    #[must_use]
    pub fn new(host: Arc<dyn HostBridge>) -> Self {
        Self::with_dirs(host, None, None)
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
            wall_budget: DEFAULT_WALL_BUDGET,
            extensions: BTreeMap::new(),
            disabled: BTreeSet::new(),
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
            .filter(|ext| ext.handle.has_kind(ExtensionKind::Panel))
            .map(|ext| ext.handle.id().to_owned())
            .collect()
    }

    /// Returns a cloneable per-extension [`ExtensionHandle`] so callers can run callbacks and
    /// renders outside the global [`ExtensionManager`] mutex.
    #[must_use]
    pub fn extension_handle(&self, ext_id: &str) -> Option<ExtensionHandle> {
        self.extensions.get(ext_id).map(|ext| ext.handle.clone())
    }

    /// Returns cloneable [`ExtensionHandle`]s for every loaded extension.
    #[must_use]
    pub fn extension_handles(&self) -> Vec<ExtensionHandle> {
        self.extensions
            .values()
            .map(|ext| ext.handle.clone())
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

    /// Configures the per-turn total wall-clock budget (default: 6 s) across both Luau and
    /// paused `HostBridge` calls.
    #[must_use]
    pub fn with_wall_budget(mut self, budget: Duration) -> Self {
        self.wall_budget = budget;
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

    /// Replaces the configured disabled extension ID set reused by subsequent
    /// [`Self::discover_and_load`] calls.
    pub fn set_disabled_ids(&mut self, disabled: &BTreeSet<String>) {
        self.disabled = disabled
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    }

    /// Discovers extensions in `bundled_dir` and `user_dir`, loading user overrides by
    /// `manifest.id` while honoring the configured disabled extension IDs.
    ///
    /// Faulty extensions are isolated into [`ExtensionStatus::Error`] and reported in the returned
    /// list of non-fatal load errors while valid extensions continue loading normally.
    pub fn discover_and_load(&mut self) -> Vec<LuauError> {
        self.discover_candidates_and_load()
    }

    /// Discovers extensions in `bundled_dir` and `user_dir`, recording `disabled` as the
    /// configured disabled set and registering any ID present in it as
    /// [`ExtensionStatus::Disabled`] without allocating a Luau VM or running `init()`.
    pub fn discover_and_load_with_disabled(
        &mut self,
        disabled: &BTreeSet<String>,
    ) -> Vec<LuauError> {
        self.set_disabled_ids(disabled);
        self.discover_candidates_and_load()
    }

    fn discover_candidates_and_load(&mut self) -> Vec<LuauError> {
        let mut candidates: BTreeMap<String, (PathBuf, ManifestSource)> = BTreeMap::new();
        let mut errors = Vec::new();

        for (dir_opt, source) in [
            (self.bundled_dir.clone(), ManifestSource::Bundled),
            (self.user_dir.clone(), ManifestSource::User),
        ] {
            let Some(root) = dir_opt else {
                continue;
            };
            collect_candidates(root, source, &mut candidates, &mut errors);
        }

        for (id, (ext_dir, source)) in candidates {
            if self.disabled.contains(&id) {
                if let Err(err) = self.register_disabled_extension_dir(&ext_dir, source) {
                    errors.push(err);
                }
                continue;
            }
            if let Err(err) = self.load_extension_dir(&ext_dir, source) {
                errors.push(err);
            }
        }

        errors
    }

    fn update_disabled_flag(&mut self, ext_id: &str, enabled: bool) {
        let normalized_id = ext_id.trim();
        if enabled {
            self.disabled.remove(normalized_id);
        } else if !normalized_id.is_empty() {
            self.disabled.insert(normalized_id.to_owned());
        }
    }

    fn register_disabled_extension_dir(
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

        let instance = ExtensionInstance::disabled(
            manifest,
            source,
            dir.to_path_buf(),
            ExtensionDiagnostics {
                reloads: previous_reloads,
                ..ExtensionDiagnostics::default()
            },
        );
        let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
        self.extensions
            .insert(ext_id.clone(), ManagedExtension::new(handle));
        self.bump_state_revision();
        Ok(ext_id)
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

        let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
        self.extensions
            .insert(ext_id.clone(), ManagedExtension::new(handle));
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
                self.record_reload_failure(ext_id, was_disabled, &err);
                return Err(err);
            }
        };

        let prev_reloads = self
            .extensions
            .get(ext_id)
            .map_or(0, |old| old.diagnostics.reloads);

        if was_disabled {
            let instance = ExtensionInstance::disabled(
                manifest,
                target_source,
                target_dir,
                ExtensionDiagnostics {
                    reloads: prev_reloads + 1,
                    ..ExtensionDiagnostics::default()
                },
            );
            let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
            self.extensions
                .insert(ext_id.to_owned(), ManagedExtension::new(handle));
            self.bump_state_revision();
            return Ok(());
        }

        let (mut instance, reload_err) =
            self.instantiate_extension(manifest, target_source, target_dir);
        instance.diagnostics.reloads = prev_reloads + 1;

        let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
        self.extensions
            .insert(ext_id.to_owned(), ManagedExtension::new(handle));
        self.bump_state_revision();

        if let Some(err) = reload_err {
            self.cancel_all_timers_for(ext_id);
            Err(err)
        } else {
            Ok(())
        }
    }

    fn record_reload_failure(&mut self, ext_id: &str, was_disabled: bool, err: &LuauError) {
        if let Some(existing) = self.extensions.get_mut(ext_id) {
            if let Ok(mut inst) = existing.handle.instance_arc().try_lock() {
                inst.lua = None;
                if !was_disabled {
                    inst.status = ExtensionStatus::Error {
                        message: err.to_string(),
                        traceback: String::new(),
                    };
                }
                inst.diagnostics.errors += 1;
                inst.diagnostics.last_error = Some(err.to_string());
                inst.dirty = true;
                inst.bar_cache.clear();
                inst.last_panel_open.clear();
                existing.handle.lock_health().sync_from(&inst);
            } else {
                let mut health = existing.handle.lock_health();
                if !was_disabled {
                    health.status = ExtensionStatus::Error {
                        message: err.to_string(),
                        traceback: String::new(),
                    };
                }
                health.diagnostics.errors = health.diagnostics.errors.saturating_add(1);
                health.diagnostics.last_error = Some(err.to_string());
            }
            existing.sync_from_handle();
        }
        self.bump_state_revision();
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
        self.update_disabled_flag(ext_id, enabled);

        if enabled {
            if current_disabled {
                let (manifest, source, dir, prev_reloads) = {
                    let ext = self
                        .extensions
                        .get(ext_id)
                        .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
                    (
                        ext.handle.manifest().clone(),
                        ext.handle.source(),
                        ext.handle.dir().to_path_buf(),
                        ext.handle.diagnostics().reloads,
                    )
                };
                let (mut instance, init_err) = self.instantiate_extension(manifest, source, dir);
                instance.diagnostics.reloads = prev_reloads;
                let handle =
                    ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
                self.extensions
                    .insert(ext_id.to_owned(), ManagedExtension::new(handle));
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
            if let Some(ext) = self.extensions.get(ext_id) {
                let instance = ExtensionInstance::disabled(
                    ext.handle.manifest().clone(),
                    ext.handle.source(),
                    ext.handle.dir().to_path_buf(),
                    ext.handle.diagnostics(),
                );
                let handle =
                    ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
                self.extensions
                    .insert(ext_id.to_owned(), ManagedExtension::new(handle));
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

    /// Invalidates the cached bar [`ViewNode`]s for a single extension without blocking if its VM
    /// is currently executing a slow call.
    pub fn invalidate_bar_cache(&mut self, ext_id: &str) {
        if let Some(ext) = self.extensions.get_mut(ext_id) {
            ext.handle.mark_dirty_nonblocking();
            ext.sync_from_handle();
            self.bump_state_revision();
        }
    }

    /// Invalidates cached bar [`ViewNode`]s across all loaded extensions without blocking on any
    /// stalled widget VM.
    pub fn invalidate_all_bar_caches(&mut self) {
        for ext in self.extensions.values_mut() {
            ext.handle.mark_dirty_nonblocking();
            ext.sync_from_handle();
        }
        self.bump_state_revision();
    }

    /// Returns a live summary of all loaded extensions for Settings and IPC introspection without
    /// blocking on any stalled extension VM.
    #[must_use]
    pub fn list_extensions(&self) -> Vec<ExtensionSummary> {
        self.extensions
            .values()
            .map(|ext| ext.handle.summary())
            .collect()
    }

    /// Returns the status of a loaded extension (cached from the last manager-driven operation;
    /// use [`Self::extension_status_live`] or [`ExtensionHandle::status`] for out-of-band updates).
    #[must_use]
    pub fn extension_status(&self, ext_id: &str) -> Option<&ExtensionStatus> {
        self.extensions.get(ext_id).map(|e| &e.status)
    }

    /// Returns the live status of a loaded extension without blocking on its VM mutex.
    #[must_use]
    pub fn extension_status_live(&self, ext_id: &str) -> Option<ExtensionStatus> {
        self.extensions.get(ext_id).map(|e| e.handle.status())
    }

    /// Returns the parsed manifest of a loaded extension.
    #[must_use]
    pub fn extension_manifest(&self, ext_id: &str) -> Option<&ExtensionManifest> {
        self.extensions.get(ext_id).map(|e| e.handle.manifest())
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

    /// Returns live diagnostics for a loaded extension without blocking on its VM mutex.
    #[must_use]
    pub fn diagnostics_live(&self, ext_id: &str) -> Option<ExtensionDiagnostics> {
        self.extensions.get(ext_id).map(|e| e.handle.diagnostics())
    }

    /// Returns the source (`Bundled` or `User`) of a loaded extension.
    #[must_use]
    pub fn extension_source(&self, ext_id: &str) -> Option<ManifestSource> {
        self.extensions.get(ext_id).map(|e| e.handle.source())
    }

    /// Finds the extension ID owning a filesystem path (for hot-reload mapping).
    #[must_use]
    pub fn extension_id_for_path(&self, path: &Path) -> Option<String> {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        for (id, ext) in &self.extensions {
            let ext_dir = ext.handle.dir();
            let ext_root = std::fs::canonicalize(ext_dir).unwrap_or_else(|_| ext_dir.to_path_buf());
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

    fn destroy_extension(&mut self, ext_id: &str) {
        let budget = self.interrupt_budget;
        let wall_budget = self.wall_budget;
        if let Some(ext) = self.extensions.get(ext_id) {
            // Never block teardown/reload on an extension VM currently stalled in a worker.
            if let Ok(mut inst) = ext.handle.instance_arc().try_lock()
                && let Some(lua) = inst.lua.as_ref()
            {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let module: Table = lua.named_registry_value(MODULE_KEY)?;
                    let state: Value = lua.named_registry_value(STATE_KEY)?;
                    if let Some(destroy_fn) = module.get::<Option<Function>>("destroy")? {
                        let _guard =
                            InterruptGuard::new(lua, &inst.interrupt_budget, budget, wall_budget);
                        destroy_fn.call::<()>(state)?;
                    }
                    Ok::<(), mlua::Error>(())
                }));
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(extension = %ext_id, "error during destroy(): {err}");
                    }
                    Err(payload) => {
                        tracing::error!(
                            extension = %ext_id,
                            panic = %panic_message(payload.as_ref()),
                            "isolated panic during extension destroy()"
                        );
                    }
                }
                inst.lua = None;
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
            return Ok((
                existing.handle.dir().to_path_buf(),
                existing.handle.source(),
            ));
        }
        Err(LuauError::ExtensionNotFound(ext_id.to_owned()))
    }
}

pub(super) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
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
    ext.diagnostics.last_error = Some(message.to_owned());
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

fn collect_candidates(
    root: PathBuf,
    source: ManifestSource,
    candidates: &mut BTreeMap<String, (PathBuf, ManifestSource)>,
    errors: &mut Vec<LuauError>,
) {
    if !root.is_dir() {
        return;
    }
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(io_err) => {
            errors.push(LuauError::Io {
                path: root,
                source: io_err,
            });
            return;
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
