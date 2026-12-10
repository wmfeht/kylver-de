//! Sandboxed Luau compositor layout plugin runtime and multi-root registry.
//!
//! Supports both stateless `compute(ctx)` plugins and stateful per-workspace plugins exporting
//! optional `init_workspace(ctx)`, `migrate_workspace(saved, ctx)`, `on_event(state, event, ctx)`,
//! `on_command(state, command, args, ctx)`, and `overview_order(state, ctx)` hooks with live
//! hot-reload state preservation.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use kylver_core::{
    Anchor, DecorationStyle, Direction, DragKind, GesturePhase, LayoutEffects, LayoutEngine,
    LayoutEvent, LayoutInput, LayoutOutput, LayoutValue, MasterFallbackLayout, Rect, TabEntrySpec,
    TabPosition, TabStripSpec, WindowId, WindowPose, WorkspaceTarget,
};
use mlua::{Function, Lua, LuaSerdeExt, MultiValue, RegistryKey, Table, Value};
use tracing::{info, warn};

use crate::{
    error::LuauError,
    manifest::{DefaultValue, FocusPolicy, PluginKind, PluginManifest},
    sandbox::{DEFAULT_LAYOUT_BUDGET, create_sandboxed_vm, run_with_budget},
};

/// Default bundled master layout plugin identifier.
pub const DEFAULT_MASTER_LAYOUT_ID: &str = "kylver.master";
/// Default bundled dwindle (BSP) layout plugin identifier.
pub const DEFAULT_DWINDLE_LAYOUT_ID: &str = "kylver.dwindle";
/// Default bundled scrolling strip layout plugin identifier.
pub const DEFAULT_SCROLL_LAYOUT_ID: &str = "kylver.scroll";
/// Default bundled free-floating layout plugin identifier.
pub const DEFAULT_FLOATING_LAYOUT_ID: &str = "kylver.floating";

const CANONICAL_LAYOUT_ORDER: [&str; 4] = [
    DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_DWINDLE_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID,
    DEFAULT_FLOATING_LAYOUT_ID,
];

const MODULE_KEY: &str = "__kylver_layout_module";
/// Tighter per-invocation CPU budget (4 ms) for high-frequency pointer/gesture events.
const HIGH_FREQ_LAYOUT_BUDGET: Duration = Duration::from_millis(4);
/// Maximum serialized JSON snapshot size per workspace preserved across hot-reloads (256 KiB).
const MAX_WORKSPACE_SNAPSHOT_BYTES: usize = 256 * 1024;
const MAX_VALUE_DEPTH: usize = 32;

/// A loaded, sandboxed `.luau` compositor layout plugin with optional per-workspace state.
pub struct LuauLayoutPlugin {
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    lua: Lua,
    budget: Duration,
    workspace_states: BTreeMap<u32, RegistryKey>,
    pending_snapshots: BTreeMap<u32, serde_json::Value>,
}

impl LuauLayoutPlugin {
    /// Loads and compiles a layout plugin from a directory containing `manifest.toml` and its
    /// entry `.luau` module.
    ///
    /// # Errors
    /// Returns a [`LuauError`] if the manifest is invalid, the `.luau` script fails to compile or
    /// run within budget, or the module does not export a `compute(ctx)` function.
    pub fn load_dir(plugin_dir: &Path) -> Result<Self, LuauError> {
        Self::load_dir_with_budget(plugin_dir, DEFAULT_LAYOUT_BUDGET)
    }

    /// Loads a layout plugin with a custom per-invocation execution budget.
    ///
    /// # Errors
    /// Returns a [`LuauError`] on manifest, compilation, sandbox, or contract errors.
    pub fn load_dir_with_budget(plugin_dir: &Path, budget: Duration) -> Result<Self, LuauError> {
        let manifest_path = plugin_dir.join("manifest.toml");
        let manifest = PluginManifest::from_file(&manifest_path)?;
        if manifest.kind != PluginKind::Layout {
            return Err(LuauError::InvalidManifest {
                id: manifest.id,
                message: format!("expected kind = \"layout\", got {:?}", manifest.kind),
            });
        }

        let entry_path = manifest.entry_path(plugin_dir);
        let source = std::fs::read_to_string(&entry_path).map_err(|source| LuauError::Io {
            path: entry_path.clone(),
            source,
        })?;

        let lua = create_sandboxed_vm(&manifest.id)?;
        let module: Table = run_with_budget(&lua, &manifest.id, budget, || {
            let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
            let value: Value = lua.load(&source).set_name(&chunk_name).eval()?;
            match value {
                Value::Table(tbl) => Ok(tbl),
                other => Err(mlua::Error::RuntimeError(format!(
                    "layout plugin must return a module table, got {}",
                    other.type_name()
                ))),
            }
        })?;

        // Verify `compute` function exists up front.
        let _: Function = module
            .get("compute")
            .map_err(|_| LuauError::InvalidOutput {
                plugin_id: manifest.id.clone(),
                message: "layout module must export a `compute(ctx)` function".to_owned(),
            })?;

        lua.set_named_registry_value(MODULE_KEY, module)
            .map_err(|source| LuauError::Runtime {
                plugin_id: manifest.id.clone(),
                source,
            })?;

        Ok(Self {
            manifest,
            plugin_dir: plugin_dir.to_path_buf(),
            lua,
            budget,
            workspace_states: BTreeMap::new(),
            pending_snapshots: BTreeMap::new(),
        })
    }

    /// Returns the plugin's parsed manifest.
    #[must_use]
    pub const fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Returns the directory this plugin was loaded from.
    #[must_use]
    pub fn plugin_dir(&self) -> &Path {
        &self.plugin_dir
    }

    /// Exports serializable JSON snapshots of every live (or pending) per-workspace Luau state
    /// table for hot-reload preservation, enforcing a 256 KiB per-workspace safety cap.
    #[must_use]
    pub fn export_workspace_snapshots(&self) -> BTreeMap<u32, serde_json::Value> {
        let mut out = BTreeMap::new();

        for (&ws, pending) in &self.pending_snapshots {
            if is_within_snapshot_limit(pending) {
                out.insert(ws, pending.clone());
            }
        }

        for (&ws, reg_key) in &self.workspace_states {
            let Ok(val) = self.lua.registry_value::<Value>(reg_key) else {
                continue;
            };
            if matches!(val, Value::Nil) {
                continue;
            }
            let json = match self.lua.from_value::<serde_json::Value>(val.clone()) {
                Ok(v) => v,
                Err(_) => lua_value_to_json_lossy(&val, 0),
            };
            if is_within_snapshot_limit(&json) {
                out.insert(ws, json);
            } else {
                warn!(
                    plugin_id = %self.manifest.id,
                    workspace = ws,
                    max_bytes = MAX_WORKSPACE_SNAPSHOT_BYTES,
                    "skipping oversized layout workspace snapshot during hot-reload"
                );
            }
        }

        out
    }

    /// Seeds pending workspace snapshots (typically captured before a live `.luau` hot-reload)
    /// that will be hydrated lazily via `migrate_workspace(saved, ctx)` or direct reuse.
    pub fn import_workspace_snapshots(&mut self, snapshots: BTreeMap<u32, serde_json::Value>) {
        for (ws, snap) in snapshots {
            if is_within_snapshot_limit(&snap) {
                self.pending_snapshots.insert(ws, snap);
            }
        }
    }

    /// Evaluates `module.compute(ctx, state)` inside the sandbox and converts the result into
    /// [`LayoutOutput`].
    ///
    /// # Errors
    /// Returns [`LuauError`] if execution fails, times out, or returns malformed pose data.
    pub fn compute_poses(&mut self, input: &LayoutInput) -> Result<LayoutOutput, LuauError> {
        let plugin_id = self.manifest.id.clone();
        let defaults = self.manifest.defaults.clone();
        let workspace = input.workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, &plugin_id, budget, || {
            let module: Table = lua.named_registry_value(MODULE_KEY)?;
            let compute: Function = module.get("compute")?;
            let ctx = build_layout_ctx(lua, input, &defaults)?;
            let state_val = ensure_workspace_state(
                lua,
                &plugin_id,
                &module,
                workspace,
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let raw_poses: Table = compute.call((ctx, state_val))?;
            parse_layout_output(&plugin_id, &raw_poses, input)
        })
    }

    /// Forwards a [`LayoutEvent`] to `module.on_event(state, event, ctx)` if exported.
    ///
    /// High-frequency events (`DragUpdate` and `GestureSwipe`) run under a tighter 4 ms budget.
    ///
    /// # Errors
    /// Returns [`LuauError`] if execution fails, times out, or returns malformed [`LayoutEffects`].
    pub fn handle_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, LuauError> {
        let plugin_id = self.manifest.id.clone();
        let defaults = self.manifest.defaults.clone();
        let workspace = workspace.max(1);
        let budget = match event {
            LayoutEvent::DragUpdate { .. } | LayoutEvent::GestureSwipe { .. } => {
                self.budget.min(HIGH_FREQ_LAYOUT_BUDGET)
            }
            _ => self.budget,
        };

        let lua = &self.lua;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, &plugin_id, budget, || {
            let module: Table = lua.named_registry_value(MODULE_KEY)?;
            let Some(on_event) = module.get::<Option<Function>>("on_event")? else {
                return Ok(LayoutEffects::default());
            };
            let ctx = build_layout_ctx(lua, input, &defaults)?;
            let state_val = ensure_workspace_state(
                lua,
                &plugin_id,
                &module,
                workspace,
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let event_tbl = build_layout_event(lua, event)?;
            let ret: MultiValue = on_event.call((state_val, event_tbl, ctx))?;
            let mut iter = ret.into_iter();
            let next_state = iter.next().unwrap_or(Value::Nil);
            let effects_val = iter.next().unwrap_or(Value::Nil);

            if !matches!(next_state, Value::Nil) {
                store_workspace_state(lua, workspace, next_state, workspace_states)?;
            }
            parse_layout_effects(&plugin_id, effects_val)
        })
    }

    /// Forwards a named command to `module.on_command(state, command, args, ctx)` if exported.
    ///
    /// # Errors
    /// Returns [`LuauError`] if execution fails, times out, or returns malformed [`LayoutEffects`].
    pub fn handle_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, LuauError> {
        let plugin_id = self.manifest.id.clone();
        let defaults = self.manifest.defaults.clone();
        let workspace = workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, &plugin_id, budget, || {
            let module: Table = lua.named_registry_value(MODULE_KEY)?;
            let Some(on_command) = module.get::<Option<Function>>("on_command")? else {
                return Ok(LayoutEffects::default());
            };
            let ctx = build_layout_ctx(lua, input, &defaults)?;
            let state_val = ensure_workspace_state(
                lua,
                &plugin_id,
                &module,
                workspace,
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let args_tbl = lua.create_table()?;
            for (k, v) in args {
                args_tbl.set(k.as_str(), layout_value_to_lua(lua, v)?)?;
            }
            let ret: MultiValue = on_command.call((state_val, command, args_tbl, ctx))?;
            let mut iter = ret.into_iter();
            let next_state = iter.next().unwrap_or(Value::Nil);
            let effects_val = iter.next().unwrap_or(Value::Nil);

            if !matches!(next_state, Value::Nil) {
                store_workspace_state(lua, workspace, next_state, workspace_states)?;
            }
            parse_layout_effects(&plugin_id, effects_val)
        })
    }

    /// Queries `module.overview_order(state, ctx)` if exported, returning the plugin's canonical
    /// horizontal window ordering for `Mod+O` overview mode.
    ///
    /// # Errors
    /// Returns [`LuauError`] if execution fails, times out, or returns malformed IDs.
    pub fn query_overview_order(
        &mut self,
        workspace: u32,
        input: &LayoutInput,
    ) -> Result<Option<Vec<WindowId>>, LuauError> {
        let plugin_id = self.manifest.id.clone();
        let defaults = self.manifest.defaults.clone();
        let workspace = workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, &plugin_id, budget, || {
            let module: Table = lua.named_registry_value(MODULE_KEY)?;
            let Some(hook) = module.get::<Option<Function>>("overview_order")? else {
                return Ok(None);
            };
            let ctx = build_layout_ctx(lua, input, &defaults)?;
            let state_val = ensure_workspace_state(
                lua,
                &plugin_id,
                &module,
                workspace,
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let ret: Value = hook.call((state_val, ctx))?;
            match ret {
                Value::Nil => Ok(None),
                Value::Table(tbl) => {
                    let mut ids = Vec::new();
                    for item in tbl.sequence_values::<u64>() {
                        ids.push(WindowId(item?));
                    }
                    Ok(Some(ids))
                }
                other => Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` overview_order must return nil or window ID array, got {}",
                    other.type_name()
                ))),
            }
        })
    }

    /// Drops any live or pending state associated with `workspace`.
    pub fn drop_workspace(&mut self, workspace: u32) {
        if let Some(key) = self.workspace_states.remove(&workspace) {
            let _ = self.lua.remove_registry_value(key);
        }
        self.pending_snapshots.remove(&workspace);
    }
}

impl LayoutEngine for LuauLayoutPlugin {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        self.compute_poses(input).map_err(|err| err.to_string())
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.handle_event(workspace, event, input)
            .map_err(|err| err.to_string())
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        self.handle_command(workspace, command, args, input)
            .map_err(|err| err.to_string())
    }

    fn overview_order(&mut self, workspace: u32, input: &LayoutInput) -> Option<Vec<WindowId>> {
        match self.query_overview_order(workspace, input) {
            Ok(order) => order,
            Err(err) => {
                warn!(
                    plugin_id = %self.manifest.id,
                    workspace,
                    error = %err,
                    "Luau layout overview_order hook failed"
                );
                None
            }
        }
    }

    fn drop_workspace_state(&mut self, workspace: u32) {
        self.drop_workspace(workspace);
    }
}

/// Discovered layout plugin metadata and cached Luau runtimes with safe Rust fallback and
/// hot-reload workspace state preservation.
pub struct LayoutPluginRegistry {
    roots: Vec<PathBuf>,
    discovered: BTreeMap<String, PathBuf>,
    loaded: BTreeMap<String, LuauLayoutPlugin>,
    saved_snapshots: BTreeMap<String, BTreeMap<u32, serde_json::Value>>,
    active_id: String,
}

impl LayoutPluginRegistry {
    /// Discovers layout plugins across `roots` in increasing precedence order (later roots
    /// override earlier roots by `manifest.id`, e.g. `/usr/share/kylver/layouts` overridden by
    /// `~/.config/kylver/layouts`), preloads every valid layout VM, and sets `preferred_id`
    /// (defaulting to `"kylver.master"`).
    #[must_use]
    pub fn discover(roots: Vec<PathBuf>, preferred_id: Option<&str>) -> Self {
        let active_id = preferred_id.unwrap_or(DEFAULT_MASTER_LAYOUT_ID).to_owned();
        let mut registry = Self {
            roots,
            discovered: BTreeMap::new(),
            loaded: BTreeMap::new(),
            saved_snapshots: BTreeMap::new(),
            active_id,
        };
        registry.rescan_and_reload();
        registry
    }

    /// Returns the standard layout discovery roots in lowest-to-highest precedence order:
    /// 1. `/usr/share/kylver/layouts` (immutable distro defaults)
    /// 2. `./layouts` (in-repo dev tree)
    /// 3. `$KYLVER_LAYOUTS_DIR` or explicit override (if provided)
    /// 4. `~/.config/kylver/layouts` (user overrides)
    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let mut roots = vec![
            PathBuf::from("/usr/share/kylver/layouts"),
            PathBuf::from("layouts"),
        ];
        if let Ok(env_dir) = std::env::var("KYLVER_LAYOUTS_DIR")
            && !env_dir.is_empty()
        {
            roots.push(PathBuf::from(env_dir));
        }
        if let Some(dir) = explicit_dir {
            roots.push(dir.to_path_buf());
        }
        if let Some(config_dir) = user_layouts_dir() {
            roots.push(config_dir);
        }
        roots
    }

    /// Returns all configured search roots (for attaching a [`crate::PluginWatcher`]).
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Returns the currently requested layout plugin ID.
    #[must_use]
    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    /// Returns `true` if the active Luau plugin is loaded and healthy (not in Rust fallback mode).
    #[must_use]
    pub fn is_plugin_loaded(&self) -> bool {
        self.loaded.contains_key(&self.active_id)
    }

    /// Lists all discovered layout plugin IDs in alphabetical order.
    #[must_use]
    pub fn discovered_ids(&self) -> Vec<String> {
        self.discovered.keys().cloned().collect()
    }

    /// Lists all loaded layout plugin IDs in canonical cycle order (`kylver.master` ->
    /// `kylver.dwindle` -> `kylver.scroll`, followed by any additional user plugins sorted by ID).
    #[must_use]
    pub fn ordered_layout_ids(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.loaded.len());
        for &canonical in &CANONICAL_LAYOUT_ORDER {
            if self.loaded.contains_key(canonical) {
                out.push(canonical.to_owned());
            }
        }
        for id in self.loaded.keys() {
            if !CANONICAL_LAYOUT_ORDER.contains(&id.as_str()) {
                out.push(id.clone());
            }
        }
        if out.is_empty() {
            out.push(self.active_id.clone());
        }
        out
    }

    /// Returns the registered manifest icon for `layout_id`, if declared in its `manifest.toml`.
    #[must_use]
    pub fn icon_for(&self, layout_id: &str) -> Option<&str> {
        self.loaded
            .get(layout_id)
            .and_then(|p| p.manifest().icon.as_deref())
    }

    /// Returns the parsed manifest for `layout_id`, if loaded.
    #[must_use]
    pub fn manifest_for(&self, layout_id: &str) -> Option<&PluginManifest> {
        self.loaded.get(layout_id).map(LuauLayoutPlugin::manifest)
    }

    /// Returns the declared [`FocusPolicy`] for `layout_id` (defaults to [`FocusPolicy::Click`]
    /// for unloaded floating layout IDs and [`FocusPolicy::Hover`] for tiling layouts).
    #[must_use]
    pub fn focus_policy_for(&self, layout_id: &str) -> FocusPolicy {
        if let Some(manifest) = self.manifest_for(layout_id) {
            return manifest.focus_policy;
        }
        if layout_id.ends_with(".floating") || layout_id == "floating" {
            FocusPolicy::Click
        } else {
            FocusPolicy::Hover
        }
    }

    /// Returns the declared [`FocusPolicy`] for the currently active layout plugin.
    #[must_use]
    pub fn active_focus_policy(&self) -> FocusPolicy {
        self.focus_policy_for(&self.active_id)
    }

    /// Switches the active layout plugin by `manifest.id`.
    ///
    /// # Errors
    /// Returns [`LuauError`] if the plugin is unknown or fails to load (keeping fallback active).
    pub fn set_active(&mut self, id: &str) -> Result<(), LuauError> {
        self.active_id = id.to_owned();
        if self.loaded.contains_key(id) {
            return Ok(());
        }
        let Some(dir) = self.discovered.get(id).cloned() else {
            return Err(LuauError::InvalidManifest {
                id: id.to_owned(),
                message: "layout plugin not found in search roots".to_owned(),
            });
        };
        let mut plugin = LuauLayoutPlugin::load_dir(&dir)?;
        if let Some(snaps) = self.saved_snapshots.remove(id) {
            plugin.import_workspace_snapshots(snaps);
        }
        info!(
            plugin_id = %plugin.manifest().id,
            dir = %dir.display(),
            "activated Luau layout plugin"
        );
        self.loaded.insert(id.to_owned(), plugin);
        Ok(())
    }

    /// Rescans all search roots and reloads every discovered layout plugin from disk, preserving
    /// serialized per-workspace Luau state snapshots across the reload.
    pub fn rescan_and_reload(&mut self) {
        // 1. Capture serializable per-workspace state before dropping old VMs.
        for (id, plugin) in &self.loaded {
            let snaps = plugin.export_workspace_snapshots();
            if !snaps.is_empty() {
                self.saved_snapshots.insert(id.clone(), snaps);
            }
        }

        self.discovered.clear();
        self.loaded.clear();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let manifest_path = path.join("manifest.toml");
                if !manifest_path.is_file() {
                    continue;
                }
                match PluginManifest::from_file(&manifest_path) {
                    Ok(manifest) if manifest.kind == PluginKind::Layout => {
                        self.discovered.insert(manifest.id, path);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        warn!(path = %manifest_path.display(), error = %err, "skipping invalid layout manifest");
                    }
                }
            }
        }

        // 2. Reload plugins and re-attach any preserved per-workspace state snapshots.
        for (id, dir) in &self.discovered {
            match LuauLayoutPlugin::load_dir(dir) {
                Ok(mut plugin) => {
                    if let Some(snaps) = self.saved_snapshots.remove(id) {
                        plugin.import_workspace_snapshots(snaps);
                    }
                    info!(
                        plugin_id = %plugin.manifest().id,
                        icon = ?plugin.manifest().icon,
                        dir = %dir.display(),
                        "loaded Luau layout plugin"
                    );
                    self.loaded.insert(id.clone(), plugin);
                }
                Err(err) => {
                    warn!(
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau layout plugin"
                    );
                }
            }
        }

        if !self.loaded.contains_key(&self.active_id) {
            warn!(
                plugin_id = %self.active_id,
                roots = ?self.roots,
                "active Luau layout plugin not found; using built-in Rust fallback layout"
            );
        }
    }

    fn resolve_target_id<'a>(&'a mut self, input: &'a LayoutInput) -> &'a str {
        if !input.layout_id.is_empty() && input.layout_id != self.active_id {
            self.active_id = input.layout_id.clone();
        }
        &self.active_id
    }
}

impl LayoutEngine for LayoutPluginRegistry {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let target_id = self.resolve_target_id(input).to_owned();
        if let Some(plugin) = self.loaded.get_mut(&target_id) {
            match plugin.compute_poses(input) {
                Ok(poses) => return Ok(poses),
                Err(err) => {
                    warn!(
                        plugin_id = %target_id,
                        error = %err,
                        "Luau layout plugin runtime error; falling back to built-in master layout"
                    );
                }
            }
        }
        MasterFallbackLayout.compute(input)
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        let target_id = self.resolve_target_id(input).to_owned();
        if let Some(plugin) = self.loaded.get_mut(&target_id) {
            match plugin.handle_event(workspace, event, input) {
                Ok(fx) => return Ok(fx),
                Err(err) => {
                    warn!(
                        plugin_id = %target_id,
                        workspace,
                        error = %err,
                        "Luau layout plugin on_event runtime error"
                    );
                }
            }
        }
        Ok(LayoutEffects::default())
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        let target_id = self.resolve_target_id(input).to_owned();
        if let Some(plugin) = self.loaded.get_mut(&target_id) {
            match plugin.handle_command(workspace, command, args, input) {
                Ok(fx) => return Ok(fx),
                Err(err) => {
                    warn!(
                        plugin_id = %target_id,
                        workspace,
                        command,
                        error = %err,
                        "Luau layout plugin on_command runtime error"
                    );
                }
            }
        }
        Ok(LayoutEffects::default())
    }

    fn overview_order(&mut self, workspace: u32, input: &LayoutInput) -> Option<Vec<WindowId>> {
        let target_id = self.resolve_target_id(input).to_owned();
        self.loaded
            .get_mut(&target_id)
            .and_then(|plugin| plugin.overview_order(workspace, input))
    }

    fn drop_workspace_state(&mut self, workspace: u32) {
        for plugin in self.loaded.values_mut() {
            plugin.drop_workspace(workspace);
        }
        for snaps in self.saved_snapshots.values_mut() {
            snaps.remove(&workspace);
        }
    }
}

fn ensure_workspace_state(
    lua: &Lua,
    plugin_id: &str,
    module: &Table,
    workspace: u32,
    ctx: &Table,
    workspace_states: &mut BTreeMap<u32, RegistryKey>,
    pending_snapshots: &mut BTreeMap<u32, serde_json::Value>,
) -> mlua::Result<Value> {
    if let Some(reg_key) = workspace_states.get(&workspace) {
        return lua.registry_value::<Value>(reg_key);
    }

    if let Some(saved_json) = pending_snapshots.remove(&workspace) {
        let saved_val = lua.to_value(&saved_json)?;
        let restored = if let Some(migrate) = module.get::<Option<Function>>("migrate_workspace")? {
            match migrate.call::<Value>((saved_val, ctx.clone())) {
                Ok(v) if !matches!(v, Value::Nil) => Some(v),
                Ok(_) => None,
                Err(err) => {
                    warn!(
                        plugin_id,
                        workspace,
                        error = %err,
                        "migrate_workspace failed; falling back to init_workspace"
                    );
                    None
                }
            }
        } else {
            Some(saved_val)
        };

        if let Some(val) = restored {
            store_workspace_state(lua, workspace, val.clone(), workspace_states)?;
            return Ok(val);
        }
    }

    if let Some(init_ws) = module.get::<Option<Function>>("init_workspace")? {
        let initial: Value = init_ws.call(ctx.clone())?;
        if !matches!(initial, Value::Nil) {
            store_workspace_state(lua, workspace, initial.clone(), workspace_states)?;
        }
        return Ok(initial);
    }

    Ok(Value::Nil)
}

fn store_workspace_state(
    lua: &Lua,
    workspace: u32,
    state: Value,
    workspace_states: &mut BTreeMap<u32, RegistryKey>,
) -> mlua::Result<()> {
    let key = lua.create_registry_value(state)?;
    if let Some(old_key) = workspace_states.insert(workspace, key) {
        let _ = lua.remove_registry_value(old_key);
    }
    Ok(())
}

fn is_within_snapshot_limit(json: &serde_json::Value) -> bool {
    serde_json::to_vec(json).is_ok_and(|bytes| bytes.len() <= MAX_WORKSPACE_SNAPSHOT_BYTES)
}

fn lua_value_to_json_lossy(val: &Value, depth: usize) -> serde_json::Value {
    if depth >= MAX_VALUE_DEPTH {
        return serde_json::Value::Null;
    }
    match val {
        Value::Nil => serde_json::Value::Null,
        Value::Boolean(b) => serde_json::Value::Bool(*b),
        Value::Integer(i) => serde_json::Value::Number(serde_json::Number::from(*i)),
        Value::Number(n) => serde_json::Number::from_f64(*n)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::String(s) => s.to_str().map_or(serde_json::Value::Null, |txt| {
            serde_json::Value::String(txt.to_owned())
        }),
        Value::Table(tbl) => {
            if is_lua_array(tbl) {
                let mut arr = Vec::new();
                for item in tbl.sequence_values::<Value>().flatten() {
                    arr.push(lua_value_to_json_lossy(&item, depth + 1));
                }
                serde_json::Value::Array(arr)
            } else {
                let mut map = serde_json::Map::new();
                for pair in tbl.pairs::<Value, Value>().flatten() {
                    if let Value::String(k) = pair.0
                        && let Ok(key_str) = k.to_str()
                    {
                        let v = lua_value_to_json_lossy(&pair.1, depth + 1);
                        if !matches!(
                            pair.1,
                            Value::Function(_)
                                | Value::Thread(_)
                                | Value::UserData(_)
                                | Value::LightUserData(_)
                        ) {
                            map.insert(key_str.to_owned(), v);
                        }
                    }
                }
                serde_json::Value::Object(map)
            }
        }
        _ => serde_json::Value::Null,
    }
}

fn is_lua_array(tbl: &Table) -> bool {
    let len = tbl.raw_len();
    if len == 0 {
        return false;
    }
    let mut count = 0usize;
    for pair in tbl.pairs::<Value, Value>() {
        let Ok((k, _)) = pair else {
            return false;
        };
        let idx = match k {
            Value::Integer(i) if i >= 1 => i as usize,
            Value::Number(n) if n >= 1.0 && n.fract() == 0.0 => n as usize,
            _ => return false,
        };
        if idx > len {
            return false;
        }
        count += 1;
    }
    count == len
}

pub(crate) fn layout_value_to_lua(lua: &Lua, val: &LayoutValue) -> mlua::Result<Value> {
    match val {
        LayoutValue::Null => Ok(Value::Nil),
        LayoutValue::Bool(b) => Ok(Value::Boolean(*b)),
        LayoutValue::Int(i) => Ok(Value::Number(*i as f64)),
        LayoutValue::Float(f) => Ok(Value::Number(*f)),
        LayoutValue::String(s) => Ok(Value::String(lua.create_string(s)?)),
        LayoutValue::List(items) => {
            let tbl = lua.create_table_with_capacity(items.len(), 0)?;
            for (idx, item) in items.iter().enumerate() {
                tbl.set(idx + 1, layout_value_to_lua(lua, item)?)?;
            }
            Ok(Value::Table(tbl))
        }
        LayoutValue::Map(map) => {
            let tbl = lua.create_table_with_capacity(0, map.len())?;
            for (k, v) in map {
                tbl.set(k.as_str(), layout_value_to_lua(lua, v)?)?;
            }
            Ok(Value::Table(tbl))
        }
    }
}

pub(crate) fn lua_to_layout_value(val: Value, depth: usize) -> mlua::Result<LayoutValue> {
    if depth >= MAX_VALUE_DEPTH {
        return Ok(LayoutValue::Null);
    }
    match val {
        Value::Nil => Ok(LayoutValue::Null),
        Value::Boolean(b) => Ok(LayoutValue::Bool(b)),
        Value::Integer(i) => Ok(LayoutValue::Int(i)),
        Value::Number(n) => Ok(LayoutValue::Float(n)),
        Value::String(s) => Ok(LayoutValue::String(s.to_str()?.to_owned())),
        Value::Table(tbl) => {
            if is_lua_array(&tbl) {
                let mut list = Vec::new();
                for item in tbl.sequence_values::<Value>() {
                    list.push(lua_to_layout_value(item?, depth + 1)?);
                }
                Ok(LayoutValue::List(list))
            } else {
                let mut map = BTreeMap::new();
                for pair in tbl.pairs::<String, Value>() {
                    let (k, v) = pair?;
                    map.insert(k, lua_to_layout_value(v, depth + 1)?);
                }
                Ok(LayoutValue::Map(map))
            }
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "unsupported LayoutValue type `{}`",
            other.type_name()
        ))),
    }
}

fn user_layouts_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("kylver/layouts"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/kylver/layouts"))
}

fn build_layout_ctx(
    lua: &Lua,
    input: &LayoutInput,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;
    ctx.set("workspace", input.workspace.max(1))?;

    let output = lua.create_table()?;
    output.set("width", input.output_size.width)?;
    output.set("height", input.output_size.height)?;
    ctx.set("output", output)?;

    let gaps = lua.create_table()?;
    gaps.set("outer", input.outer_gap)?;
    gaps.set("inner", input.inner_gap)?;
    gaps.set("top_inset", input.top_inset)?;
    ctx.set("gaps", gaps)?;

    ctx.set("master_ratio", f64::from(input.master_ratio))?;
    match input.focused {
        Some(id) => ctx.set("focused_id", id.0)?,
        None => ctx.set("focused_id", Value::Nil)?,
    }

    let windows = lua.create_table_with_capacity(input.windows.len(), 0)?;
    for (idx, win) in input.windows.iter().enumerate() {
        let entry = lua.create_table()?;
        entry.set("id", win.id.0)?;
        entry.set("order", idx + 1)?; // 1-based for idiomatic Luau
        entry.set("focused", win.focused)?;
        entry.set("weight", f64::from(win.weight))?;
        entry.set("app_id", win.app_id.as_str())?;
        entry.set("title", win.title.as_str())?;
        entry.set("floating", win.floating)?;
        entry.set("fullscreen", win.fullscreen)?;

        let committed = lua.create_table()?;
        committed.set("width", win.committed_size.width)?;
        committed.set("height", win.committed_size.height)?;
        entry.set("committed", committed)?;

        windows.set(idx + 1, entry)?;
    }
    ctx.set("windows", windows)?;

    let defaults_tbl = lua.create_table()?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => defaults_tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => defaults_tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => defaults_tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => defaults_tbl.set(k.as_str(), s.as_str())?,
        }
    }
    ctx.set("defaults", defaults_tbl)?;

    Ok(ctx)
}

fn build_layout_event(lua: &Lua, event: &LayoutEvent) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    match event {
        LayoutEvent::WindowAdded { id, app_id, title } => {
            tbl.set("type", "window_added")?;
            tbl.set("id", id.0)?;
            tbl.set("app_id", app_id.as_str())?;
            tbl.set("title", title.as_str())?;
        }
        LayoutEvent::WindowRemoved { id } => {
            tbl.set("type", "window_removed")?;
            tbl.set("id", id.0)?;
        }
        LayoutEvent::WindowFocused { id, prev_id } => {
            tbl.set("type", "window_focused")?;
            match id {
                Some(w) => tbl.set("id", w.0)?,
                None => tbl.set("id", Value::Nil)?,
            }
            match prev_id {
                Some(w) => tbl.set("prev_id", w.0)?,
                None => tbl.set("prev_id", Value::Nil)?,
            }
        }
        LayoutEvent::WindowFloatingChanged { id, floating } => {
            tbl.set("type", "window_floating_changed")?;
            tbl.set("id", id.0)?;
            tbl.set("floating", *floating)?;
        }
        LayoutEvent::FocusDirection { dir } => {
            tbl.set("type", "focus_direction")?;
            tbl.set("dir", direction_str(*dir))?;
        }
        LayoutEvent::MoveDirection { dir } => {
            tbl.set("type", "move_direction")?;
            tbl.set("dir", direction_str(*dir))?;
        }
        LayoutEvent::ResizeFocused { dx, dy } => {
            tbl.set("type", "resize_focused")?;
            tbl.set("dx", f64::from(*dx))?;
            tbl.set("dy", f64::from(*dy))?;
        }
        LayoutEvent::DragBegin {
            kind,
            window,
            pointer,
            edges,
        } => {
            tbl.set("type", "drag_begin")?;
            tbl.set("kind", drag_kind_str(*kind))?;
            tbl.set("window", window.0)?;
            tbl.set("x", f64::from(pointer.0))?;
            tbl.set("y", f64::from(pointer.1))?;
            if let Some(e) = edges {
                let edges_tbl = lua.create_table()?;
                edges_tbl.set("left", e.left)?;
                edges_tbl.set("right", e.right)?;
                edges_tbl.set("top", e.top)?;
                edges_tbl.set("bottom", e.bottom)?;
                tbl.set("edges", edges_tbl)?;
            }
        }
        LayoutEvent::DragUpdate {
            kind,
            window,
            pointer,
        } => {
            tbl.set("type", "drag_update")?;
            tbl.set("kind", drag_kind_str(*kind))?;
            tbl.set("window", window.0)?;
            tbl.set("x", f64::from(pointer.0))?;
            tbl.set("y", f64::from(pointer.1))?;
        }
        LayoutEvent::DragEnd {
            kind,
            window,
            pointer,
            cancelled,
        } => {
            tbl.set("type", "drag_end")?;
            tbl.set("kind", drag_kind_str(*kind))?;
            tbl.set("window", window.0)?;
            tbl.set("x", f64::from(pointer.0))?;
            tbl.set("y", f64::from(pointer.1))?;
            tbl.set("cancelled", *cancelled)?;
        }
        LayoutEvent::GestureSwipe {
            phase,
            fingers,
            dx,
            dy,
            vx,
            vy,
        } => {
            tbl.set("type", "gesture_swipe")?;
            tbl.set("phase", gesture_phase_str(*phase))?;
            tbl.set("fingers", *fingers)?;
            tbl.set("dx", f64::from(*dx))?;
            tbl.set("dy", f64::from(*dy))?;
            tbl.set("vx", f64::from(*vx))?;
            tbl.set("vy", f64::from(*vy))?;
        }
        LayoutEvent::ScrollAxis { dx, dy, modifiers } => {
            tbl.set("type", "scroll_axis")?;
            tbl.set("dx", f64::from(*dx))?;
            tbl.set("dy", f64::from(*dy))?;
            tbl.set("mod_key", modifiers.mod_key)?;
            tbl.set("shift", modifiers.shift)?;
            tbl.set("ctrl", modifiers.ctrl)?;
        }
        LayoutEvent::WorkspaceActivated => {
            tbl.set("type", "workspace_activated")?;
        }
        LayoutEvent::WorkspaceDeactivated => {
            tbl.set("type", "workspace_deactivated")?;
        }
    }
    Ok(tbl)
}

const fn direction_str(dir: Direction) -> &'static str {
    match dir {
        Direction::Left => "left",
        Direction::Right => "right",
        Direction::Up => "up",
        Direction::Down => "down",
    }
}

const fn drag_kind_str(kind: DragKind) -> &'static str {
    match kind {
        DragKind::Move => "move",
        DragKind::Resize => "resize",
    }
}

const fn gesture_phase_str(phase: GesturePhase) -> &'static str {
    match phase {
        GesturePhase::Begin => "begin",
        GesturePhase::Update => "update",
        GesturePhase::End => "end",
        GesturePhase::Cancel => "cancel",
    }
}

fn parse_workspace_target(plugin_id: &str, value: Value) -> mlua::Result<WorkspaceTarget> {
    match value {
        Value::Integer(n) => Ok(WorkspaceTarget::Id(u32::try_from(n).unwrap_or(1).max(1))),
        Value::Number(n) if n.is_finite() && n >= 1.0 => Ok(WorkspaceTarget::Id(n.round() as u32)),
        Value::String(s) => match s.to_str()?.to_ascii_lowercase().as_str() {
            "up" => Ok(WorkspaceTarget::Up),
            "down" => Ok(WorkspaceTarget::Down),
            other => Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` returned invalid workspace target `{other}`"
            ))),
        },
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}` returned invalid workspace target type `{}`",
            other.type_name()
        ))),
    }
}

fn parse_layout_effects(plugin_id: &str, value: Value) -> mlua::Result<LayoutEffects> {
    let Value::Table(tbl) = value else {
        return Ok(LayoutEffects::default());
    };

    let handled = tbl.get::<Option<bool>>("handled")?.unwrap_or(false);
    let focus = tbl.get::<Option<u64>>("focus")?.map(WindowId);

    let mut close = Vec::new();
    if let Some(close_tbl) = tbl.get::<Option<Table>>("close")? {
        for item in close_tbl.sequence_values::<u64>() {
            close.push(WindowId(item?));
        }
    }

    let toggle_floating = tbl.get::<Option<u64>>("toggle_floating")?.map(WindowId);

    let set_fullscreen = if let Some(fs_tbl) = tbl.get::<Option<Table>>("set_fullscreen")? {
        let id: u64 = fs_tbl.get("id")?;
        let fullscreen: bool = fs_tbl.get("fullscreen")?;
        Some((WindowId(id), fullscreen))
    } else {
        None
    };

    let move_to_workspace = if let Some(mv_tbl) = tbl.get::<Option<Table>>("move_to_workspace")? {
        let wins_tbl: Table = mv_tbl.get("windows")?;
        let mut wins = Vec::new();
        for item in wins_tbl.sequence_values::<u64>() {
            wins.push(WindowId(item?));
        }
        let target_val: Value = mv_tbl.get("target")?;
        let target = parse_workspace_target(plugin_id, target_val)?;
        Some((wins, target))
    } else {
        None
    };

    let switch_workspace = match tbl.get::<Value>("switch_workspace")? {
        Value::Nil => None,
        val => Some(parse_workspace_target(plugin_id, val)?),
    };

    let snap_springs = tbl.get::<Option<bool>>("snap_springs")?.unwrap_or(false);

    let drop_preview = if let Some(rect_tbl) = tbl.get::<Option<Table>>("drop_preview")? {
        let x = read_finite_f32(&rect_tbl, "x", 0.0)?;
        let y = read_finite_f32(&rect_tbl, "y", 0.0)?;
        let width = read_finite_f32(&rect_tbl, "width", 1.0)?.max(1.0);
        let height = read_finite_f32(&rect_tbl, "height", 1.0)?.max(1.0);
        Some(Rect::new(x, y, width, height))
    } else {
        None
    };

    Ok(LayoutEffects {
        handled,
        focus,
        close,
        toggle_floating,
        set_fullscreen,
        move_to_workspace,
        switch_workspace,
        snap_springs,
        drop_preview,
    })
}

fn parse_layout_output(
    plugin_id: &str,
    table: &Table,
    input: &LayoutInput,
) -> mlua::Result<LayoutOutput> {
    let mut out = LayoutOutput::new();
    for win in &input.windows {
        let pose_val: Value = table.get(win.id.0)?;
        let Value::Table(pose_tbl) = pose_val else {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` omitted pose table for window {}",
                win.id.0
            )));
        };

        let rect_tbl: Table = pose_tbl.get("rect")?;
        let x = read_finite_f32(&rect_tbl, "x", 0.0)?;
        let y = read_finite_f32(&rect_tbl, "y", 0.0)?;
        let width = read_finite_f32(&rect_tbl, "width", 1.0)?.max(1.0);
        let height = read_finite_f32(&rect_tbl, "height", 1.0)?.max(1.0);

        let scale = read_opt_f32(&pose_tbl, "scale", 1.0)?.clamp(0.05, 4.0);
        let rotation = read_opt_f32(&pose_tbl, "rotation", 0.0)?;
        let z_index: i32 = pose_tbl.get::<Option<i32>>("z_index")?.unwrap_or(0);
        let opacity = read_opt_f32(&pose_tbl, "opacity", 1.0)?.clamp(0.0, 1.0);
        let hidden = pose_tbl.get::<Option<bool>>("hidden")?.unwrap_or(false);
        let hover_focusable = pose_tbl
            .get::<Option<bool>>("hover_focusable")?
            .unwrap_or(true);

        let anchor = match pose_tbl.get::<Option<Table>>("anchor")? {
            Some(anchor_tbl) => Anchor {
                x: read_opt_f32(&anchor_tbl, "x", 0.5)?.clamp(0.0, 1.0),
                y: read_opt_f32(&anchor_tbl, "y", 0.5)?.clamp(0.0, 1.0),
            },
            None => Anchor::default(),
        };

        let decorations = match pose_tbl.get::<Option<String>>("decorations")?.as_deref() {
            Some("none") => DecorationStyle::None,
            Some("tab_strip") => DecorationStyle::TabStrip,
            Some("floating_titlebar") => DecorationStyle::FloatingTitlebar,
            Some("tiling_border") | None => DecorationStyle::TilingBorder,
            Some(other) => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` returned unknown decoration style `{other}`"
                )));
            }
        };

        let tab_strip = match pose_tbl.get::<Option<Table>>("tab_strip")? {
            Some(strip_tbl) => Some(parse_tab_strip(plugin_id, &strip_tbl)?),
            None => None,
        };

        out.insert(
            win.id,
            WindowPose {
                rect: Rect::new(x, y, width, height),
                scale,
                anchor,
                rotation,
                z_index,
                opacity,
                decorations,
                hidden,
                hover_focusable,
                tab_strip,
            },
        );
    }
    Ok(out)
}

fn parse_tab_strip(plugin_id: &str, tbl: &Table) -> mlua::Result<TabStripSpec> {
    let position = match tbl.get::<Option<String>>("position")?.as_deref() {
        Some("left") | None => TabPosition::Left,
        Some("right") => TabPosition::Right,
        Some("top") => TabPosition::Top,
        Some("bottom") => TabPosition::Bottom,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` returned unknown tab_strip position `{other}`"
            )));
        }
    };
    let place_within_column = tbl
        .get::<Option<bool>>("place_within_column")?
        .unwrap_or(false);
    let mut tabs = Vec::new();
    if let Some(tabs_tbl) = tbl.get::<Option<Table>>("tabs")? {
        for item in tabs_tbl.sequence_values::<Table>() {
            let entry = item?;
            let id: u64 = entry.get("id")?;
            let active = entry.get::<Option<bool>>("active")?.unwrap_or(false);
            let urgent = entry.get::<Option<bool>>("urgent")?.unwrap_or(false);
            tabs.push(TabEntrySpec {
                id: WindowId(id),
                active,
                urgent,
            });
        }
    }
    Ok(TabStripSpec {
        position,
        place_within_column,
        tabs,
    })
}

fn read_finite_f32(table: &Table, key: &str, fallback: f32) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    if !val.is_finite() {
        return Ok(fallback);
    }
    Ok(val as f32)
}

fn read_opt_f32(table: &Table, key: &str, default: f32) -> mlua::Result<f32> {
    let Some(val) = table.get::<Option<f64>>(key)? else {
        return Ok(default);
    };
    if !val.is_finite() {
        return Ok(default);
    }
    Ok(val as f32)
}
