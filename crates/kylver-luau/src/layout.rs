//! Sandboxed Luau compositor layout plugin runtime and multi-root registry.
//!
//! Supports both stateless `compute(ctx)` plugins and stateful per-workspace plugins exporting
//! optional `init_workspace(ctx)`, `migrate_workspace(saved, ctx)`, `on_event(state, event, ctx)`,
//! `on_command(state, command, args, ctx)`, `overview_order(state, ctx)`, and
//! `compute_overview(state, overview_ctx)` hooks with live hot-reload state preservation.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use kylver_core::{
    Anchor, DecorationStyle, Direction, DragKind, GesturePhase, LayoutEffects, LayoutEngine,
    LayoutEvent, LayoutInput, LayoutOutput, LayoutValue, MasterFallbackLayout, OverviewLayout,
    OverviewLayoutInput, Rect, TabEntrySpec, TabPosition, TabStripSpec, WindowId, WindowPose,
    WorkspaceMoveRequest, WorkspaceTarget,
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

/// Tighter per-invocation CPU budget (4 ms) for high-frequency pointer/gesture events.
const HIGH_FREQ_LAYOUT_BUDGET: Duration = Duration::from_millis(4);
/// Maximum serialized JSON snapshot size per workspace preserved across hot-reloads (256 KiB).
const MAX_WORKSPACE_SNAPSHOT_BYTES: usize = 256 * 1024;
const MAX_VALUE_DEPTH: usize = 32;

/// Pre-resolved Luau module hook functions stored in the Lua registry at plugin load time.
struct LayoutHooks {
    compute: RegistryKey,
    on_event: Option<RegistryKey>,
    on_command: Option<RegistryKey>,
    overview_order: Option<RegistryKey>,
    compute_overview: Option<RegistryKey>,
    init_workspace: Option<RegistryKey>,
    migrate_workspace: Option<RegistryKey>,
}

/// A loaded, sandboxed `.luau` compositor layout plugin with optional per-workspace state.
pub struct LuauLayoutPlugin {
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    lua: Lua,
    budget: Duration,
    hooks: LayoutHooks,
    defaults_key: RegistryKey,
    cached_ctx: Option<(LayoutInput, RegistryKey)>,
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
        let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
        let chunk_fn = lua
            .load(&source)
            .set_name(&chunk_name)
            .into_function()
            .map_err(|source| LuauError::Runtime {
                plugin_id: manifest.id.clone(),
                source,
            })?;
        let module: Table = run_with_budget(&lua, &manifest.id, budget, || {
            let value: Value = chunk_fn.call(())?;
            match value {
                Value::Table(tbl) => Ok(tbl),
                other => Err(mlua::Error::RuntimeError(format!(
                    "layout plugin must return a module table, got {}",
                    other.type_name()
                ))),
            }
        })?;

        // Verify `compute` function exists up front and pre-resolve all hooks into registry keys.
        let compute: Function = module
            .get("compute")
            .map_err(|_| LuauError::InvalidOutput {
                plugin_id: manifest.id.clone(),
                message: "layout module must export a `compute(ctx)` function".to_owned(),
            })?;
        let compute_key =
            lua.create_registry_value(compute)
                .map_err(|source| LuauError::Runtime {
                    plugin_id: manifest.id.clone(),
                    source,
                })?;
        let hooks = LayoutHooks {
            compute: compute_key,
            on_event: resolve_optional_hook(&lua, &module, &manifest.id, "on_event")?,
            on_command: resolve_optional_hook(&lua, &module, &manifest.id, "on_command")?,
            overview_order: resolve_optional_hook(&lua, &module, &manifest.id, "overview_order")?,
            compute_overview: resolve_optional_hook(
                &lua,
                &module,
                &manifest.id,
                "compute_overview",
            )?,
            init_workspace: resolve_optional_hook(&lua, &module, &manifest.id, "init_workspace")?,
            migrate_workspace: resolve_optional_hook(
                &lua,
                &module,
                &manifest.id,
                "migrate_workspace",
            )?,
        };

        let defaults_tbl = build_defaults_table(&lua, &manifest.defaults).map_err(|source| {
            LuauError::Runtime {
                plugin_id: manifest.id.clone(),
                source,
            }
        })?;
        let defaults_key =
            lua.create_registry_value(defaults_tbl)
                .map_err(|source| LuauError::Runtime {
                    plugin_id: manifest.id.clone(),
                    source,
                })?;

        Ok(Self {
            manifest,
            plugin_dir: plugin_dir.to_path_buf(),
            lua,
            budget,
            hooks,
            defaults_key,
            cached_ctx: None,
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
        let plugin_id = self.manifest.id.as_str();
        let default_hover_focusable = self.manifest.focus_policy == FocusPolicy::Hover;
        let workspace = input.workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let hooks = &self.hooks;
        let defaults_key = &self.defaults_key;
        let cached_ctx = &mut self.cached_ctx;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, plugin_id, budget, || {
            let compute: Function = lua.registry_value(&hooks.compute)?;
            let ctx = get_or_build_layout_ctx(lua, input, defaults_key, cached_ctx)?;
            let state_val = ensure_workspace_state(
                lua,
                plugin_id,
                hooks,
                workspace,
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let raw_poses: Table = compute.call((ctx, state_val))?;
            parse_layout_output(plugin_id, &raw_poses, input, default_hover_focusable)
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
        let Some(on_event_key) = self.hooks.on_event.as_ref() else {
            return Ok(LayoutEffects::default());
        };

        let plugin_id = self.manifest.id.as_str();
        let workspace = workspace.max(1);
        let budget = match event {
            LayoutEvent::DragUpdate { .. } | LayoutEvent::GestureSwipe { .. } => {
                self.budget.min(HIGH_FREQ_LAYOUT_BUDGET)
            }
            _ => self.budget,
        };

        let lua = &self.lua;
        let hooks = &self.hooks;
        let defaults_key = &self.defaults_key;
        let cached_ctx = &mut self.cached_ctx;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, plugin_id, budget, || {
            let on_event: Function = lua.registry_value(on_event_key)?;
            let ctx = get_or_build_layout_ctx(lua, input, defaults_key, cached_ctx)?;
            let state_val = ensure_workspace_state(
                lua,
                plugin_id,
                hooks,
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
            parse_layout_effects(plugin_id, effects_val)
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
        let Some(on_command_key) = self.hooks.on_command.as_ref() else {
            return Ok(LayoutEffects::default());
        };

        let plugin_id = self.manifest.id.as_str();
        let workspace = workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let hooks = &self.hooks;
        let defaults_key = &self.defaults_key;
        let cached_ctx = &mut self.cached_ctx;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, plugin_id, budget, || {
            let on_command: Function = lua.registry_value(on_command_key)?;
            let ctx = get_or_build_layout_ctx(lua, input, defaults_key, cached_ctx)?;
            let state_val = ensure_workspace_state(
                lua,
                plugin_id,
                hooks,
                workspace,
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let args_tbl = lua.create_table_with_capacity(0, args.len())?;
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
            parse_layout_effects(plugin_id, effects_val)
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
        let Some(overview_order_key) = self.hooks.overview_order.as_ref() else {
            return Ok(None);
        };

        let plugin_id = self.manifest.id.as_str();
        let workspace = workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let hooks = &self.hooks;
        let defaults_key = &self.defaults_key;
        let cached_ctx = &mut self.cached_ctx;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, plugin_id, budget, || {
            let hook: Function = lua.registry_value(overview_order_key)?;
            let ctx = get_or_build_layout_ctx(lua, input, defaults_key, cached_ctx)?;
            let state_val = ensure_workspace_state(
                lua,
                plugin_id,
                hooks,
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

    /// Evaluates optional `module.compute_overview(state, overview_ctx)` inside the sandbox budget
    /// and parses the returned `{ poses = { [id] = WindowPose }, camera_x = number? }` table or
    /// `nil`.
    ///
    /// # Errors
    /// Returns [`LuauError`] if execution fails, times out, or returns malformed overview poses.
    pub fn compute_overview_layout(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, LuauError> {
        let Some(compute_overview_key) = self.hooks.compute_overview.as_ref() else {
            return Ok(None);
        };

        let plugin_id = self.manifest.id.as_str();
        let workspace = workspace.max(1);
        let budget = self.budget;

        let lua = &self.lua;
        let hooks = &self.hooks;
        let defaults_key = &self.defaults_key;
        let workspace_states = &mut self.workspace_states;
        let pending_snapshots = &mut self.pending_snapshots;

        run_with_budget(lua, plugin_id, budget, || {
            let hook: Function = lua.registry_value(compute_overview_key)?;
            let defaults_tbl: Table = lua.registry_value(defaults_key)?;
            let ctx = build_overview_ctx(lua, input, defaults_tbl)?;
            let state_val = if let Some(reg_key) = workspace_states.get(&workspace) {
                lua.registry_value::<Value>(reg_key)?
            } else if hooks.migrate_workspace.is_none()
                && let Some(saved_json) = pending_snapshots.remove(&workspace)
            {
                let saved_val = lua.to_value(&saved_json)?;
                store_workspace_state(lua, workspace, saved_val.clone(), workspace_states)?;
                saved_val
            } else {
                Value::Nil
            };
            let ret: Value = hook.call((state_val, ctx))?;
            match ret {
                Value::Nil => Ok(None),
                Value::Table(tbl) => parse_overview_result(plugin_id, &tbl, input).map(Some),
                other => Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` compute_overview must return nil or overview result table, got {}",
                    other.type_name()
                ))),
            }
        })
    }

    /// Drops any live or pending state associated with `workspace`.
    pub fn drop_workspace(&mut self, workspace: u32) {
        let normalized = workspace.max(1);
        if let Some(key) = self.workspace_states.remove(&normalized) {
            let _ = self.lua.remove_registry_value(key);
        }
        self.pending_snapshots.remove(&normalized);
        if workspace == 0 {
            self.pending_snapshots.remove(&0);
        }
        if self
            .cached_ctx
            .as_ref()
            .is_some_and(|(cached_input, _)| cached_input.workspace.max(1) == normalized)
            && let Some((_, old_key)) = self.cached_ctx.take()
        {
            let _ = self.lua.remove_registry_value(old_key);
        }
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

    fn compute_overview(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        self.compute_overview_layout(workspace, input)
            .map_err(|err| err.to_string())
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

    /// Returns the standard layout discovery roots in ascending precedence order:
    /// 1. `$XDG_DATA_DIRS` entries (reversed, e.g. `/usr/share/kylver/layouts`,
    ///    `/usr/local/share/kylver/layouts`)
    /// 2. `<exe_dir>/../share/kylver/layouts` (relocatable prefix installs)
    /// 3. `$XDG_DATA_HOME/kylver/layouts` (fallback `~/.local/share/kylver/layouts`)
    /// 4. In-repo development tree (`<exe_dir>/../../layouts`, `./layouts`)
    /// 5. `$KYLVER_LAYOUTS_DIR` (if set and non-empty)
    /// 6. Explicit CLI/caller override (`explicit_dir`, if provided)
    /// 7. `$XDG_CONFIG_HOME/kylver/layouts` (fallback `~/.config/kylver/layouts`)
    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let env = kylver_tokens::XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_LAYOUTS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::default_roots_with(&env, env_dir.as_deref(), explicit_dir)
    }

    /// Deterministic helper backing [`Self::default_roots`] for isolated unit tests.
    #[must_use]
    pub fn default_roots_with(
        env: &kylver_tokens::XdgEnv,
        env_dir: Option<&Path>,
        explicit_dir: Option<&Path>,
    ) -> Vec<PathBuf> {
        kylver_tokens::kylver_layered_asset_dirs(env, "layouts", env_dir, explicit_dir, true)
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

    fn sync_active_id(&mut self, input: &LayoutInput) {
        if !input.layout_id.is_empty() && input.layout_id != self.active_id {
            self.active_id.clone_from(&input.layout_id);
        }
    }
}

impl LayoutEngine for LayoutPluginRegistry {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        self.sync_active_id(input);
        if let Some(plugin) = self.loaded.get_mut(&self.active_id) {
            match plugin.compute_poses(input) {
                Ok(poses) => return Ok(poses),
                Err(err) => {
                    warn!(
                        plugin_id = %self.active_id,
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
        self.sync_active_id(input);
        if let Some(plugin) = self.loaded.get_mut(&self.active_id) {
            match plugin.handle_event(workspace, event, input) {
                Ok(fx) => return Ok(fx),
                Err(err) => {
                    warn!(
                        plugin_id = %self.active_id,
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
        self.sync_active_id(input);
        if let Some(plugin) = self.loaded.get_mut(&self.active_id) {
            match plugin.handle_command(workspace, command, args, input) {
                Ok(fx) => return Ok(fx),
                Err(err) => {
                    warn!(
                        plugin_id = %self.active_id,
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
        self.sync_active_id(input);
        self.loaded
            .get_mut(&self.active_id)
            .and_then(|plugin| plugin.overview_order(workspace, input))
    }

    fn compute_overview(
        &mut self,
        workspace: u32,
        input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        if !input.layout_id.is_empty() && input.layout_id != self.active_id {
            self.active_id.clone_from(&input.layout_id);
        }
        if let Some(plugin) = self.loaded.get_mut(&self.active_id) {
            match plugin.compute_overview_layout(workspace, input) {
                Ok(ov) => return Ok(ov),
                Err(err) => {
                    warn!(
                        plugin_id = %self.active_id,
                        workspace,
                        error = %err,
                        "Luau layout plugin compute_overview runtime error; falling back to built-in overview strip"
                    );
                }
            }
        }
        Ok(None)
    }

    fn drop_workspace_state(&mut self, workspace: u32) {
        let normalized = workspace.max(1);
        for plugin in self.loaded.values_mut() {
            plugin.drop_workspace(workspace);
        }
        for snaps in self.saved_snapshots.values_mut() {
            snaps.remove(&normalized);
            if workspace == 0 {
                snaps.remove(&0);
            }
        }
    }
}

fn resolve_optional_hook(
    lua: &Lua,
    module: &Table,
    plugin_id: &str,
    hook_name: &str,
) -> Result<Option<RegistryKey>, LuauError> {
    let maybe_fn: Option<Function> =
        module.get(hook_name).map_err(|source| LuauError::Runtime {
            plugin_id: plugin_id.to_owned(),
            source,
        })?;
    match maybe_fn {
        Some(func) => {
            lua.create_registry_value(func)
                .map(Some)
                .map_err(|source| LuauError::Runtime {
                    plugin_id: plugin_id.to_owned(),
                    source,
                })
        }
        None => Ok(None),
    }
}

fn ensure_workspace_state(
    lua: &Lua,
    plugin_id: &str,
    hooks: &LayoutHooks,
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
        let restored = if let Some(migrate_key) = hooks.migrate_workspace.as_ref() {
            let migrate: Function = lua.registry_value(migrate_key)?;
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

    if let Some(init_key) = hooks.init_workspace.as_ref() {
        let init_ws: Function = lua.registry_value(init_key)?;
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

fn build_defaults_table(
    lua: &Lua,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let defaults_tbl = lua.create_table_with_capacity(0, defaults.len())?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => defaults_tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => defaults_tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => defaults_tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => defaults_tbl.set(k.as_str(), s.as_str())?,
        }
    }
    defaults_tbl.set_readonly(true);
    Ok(defaults_tbl)
}

fn get_or_build_layout_ctx(
    lua: &Lua,
    input: &LayoutInput,
    defaults_key: &RegistryKey,
    cached_ctx: &mut Option<(LayoutInput, RegistryKey)>,
) -> mlua::Result<Table> {
    if let Some((cached_input, key)) = cached_ctx.as_ref()
        && cached_input == input
    {
        return lua.registry_value::<Table>(key);
    }

    let defaults_tbl: Table = lua.registry_value(defaults_key)?;
    let ctx = build_layout_ctx(lua, input, defaults_tbl)?;
    let key = lua.create_registry_value(ctx.clone())?;
    if let Some((_, old_key)) = cached_ctx.replace((input.clone(), key)) {
        let _ = lua.remove_registry_value(old_key);
    }
    Ok(ctx)
}

fn build_layout_ctx(lua: &Lua, input: &LayoutInput, defaults_tbl: Table) -> mlua::Result<Table> {
    let ctx = lua.create_table_with_capacity(0, 7)?;
    ctx.set("workspace", input.workspace.max(1))?;

    let output = lua.create_table_with_capacity(0, 2)?;
    output.set("width", input.output_size.width)?;
    output.set("height", input.output_size.height)?;
    output.set_readonly(true);
    ctx.set("output", output)?;

    let gaps = lua.create_table_with_capacity(0, 3)?;
    gaps.set("outer", input.outer_gap)?;
    gaps.set("inner", input.inner_gap)?;
    gaps.set("top_inset", input.top_inset)?;
    gaps.set_readonly(true);
    ctx.set("gaps", gaps)?;

    ctx.set("master_ratio", f64::from(input.master_ratio))?;
    match input.focused {
        Some(id) => ctx.set("focused_id", id.0)?,
        None => ctx.set("focused_id", Value::Nil)?,
    }

    let windows = lua.create_table_with_capacity(input.windows.len(), 0)?;
    for (idx, win) in input.windows.iter().enumerate() {
        let entry = lua.create_table_with_capacity(0, 14)?;
        entry.set("id", win.id.0)?;
        entry.set("order", idx + 1)?; // 1-based for idiomatic Luau
        entry.set("focused", win.focused)?;
        entry.set("weight", f64::from(win.weight))?;
        entry.set("app_id", win.app_id.as_str())?;
        entry.set("title", win.title.as_str())?;
        entry.set("floating", win.floating)?;
        entry.set("fullscreen", win.fullscreen)?;
        entry.set("min_width", win.min_width)?;
        entry.set("min_height", win.min_height)?;
        entry.set("max_width", win.max_width)?;
        entry.set("max_height", win.max_height)?;

        let committed = lua.create_table_with_capacity(0, 2)?;
        committed.set("width", win.committed_size.width)?;
        committed.set("height", win.committed_size.height)?;
        committed.set_readonly(true);
        entry.set("committed", committed)?;

        if let Some(fr) = win.floating_rect {
            let rect_tbl = lua.create_table_with_capacity(0, 4)?;
            rect_tbl.set("x", f64::from(fr.x))?;
            rect_tbl.set("y", f64::from(fr.y))?;
            rect_tbl.set("width", f64::from(fr.width))?;
            rect_tbl.set("height", f64::from(fr.height))?;
            rect_tbl.set_readonly(true);
            entry.set("floating_rect", rect_tbl)?;
        } else {
            entry.set("floating_rect", Value::Nil)?;
        }

        entry.set_readonly(true);
        windows.set(idx + 1, entry)?;
    }
    windows.set_readonly(true);
    ctx.set("windows", windows)?;

    ctx.set("defaults", defaults_tbl)?;
    ctx.set_readonly(true);

    Ok(ctx)
}

fn build_overview_ctx(
    lua: &Lua,
    input: &OverviewLayoutInput,
    defaults_tbl: Table,
) -> mlua::Result<Table> {
    let ctx = lua.create_table_with_capacity(0, 12)?;
    ctx.set("workspace", input.workspace.max(1))?;

    let output = lua.create_table_with_capacity(0, 2)?;
    output.set("width", input.output_size.width)?;
    output.set("height", input.output_size.height)?;
    output.set_readonly(true);
    ctx.set("output", output)?;

    ctx.set("top_inset", input.top_inset)?;
    ctx.set("top_hud_inset", f64::from(input.top_hud_inset))?;
    ctx.set("camera_x", f64::from(input.camera_x))?;
    ctx.set("manual_pan", input.manual_pan)?;
    ctx.set("zoom", f64::from(input.zoom))?;
    ctx.set("card_gap", f64::from(input.card_gap))?;
    ctx.set("label_height", f64::from(input.label_height))?;
    ctx.set("label_gap", f64::from(input.label_gap))?;

    let items = lua.create_table_with_capacity(input.items.len(), 0)?;
    for (idx, win) in input.items.iter().enumerate() {
        let entry = lua.create_table_with_capacity(0, 8)?;
        entry.set("id", win.id.0)?;
        entry.set("width", f64::from(win.width))?;
        entry.set("height", f64::from(win.height))?;
        entry.set("selected", win.selected)?;
        entry.set("hovered", win.hovered)?;
        entry.set("floating", win.floating)?;
        entry.set("app_id", win.app_id.as_str())?;
        entry.set("title", win.title.as_str())?;
        entry.set_readonly(true);
        items.set(idx + 1, entry)?;
    }
    items.set_readonly(true);
    ctx.set("items", items)?;

    ctx.set("defaults", defaults_tbl)?;
    ctx.set_readonly(true);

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
        LayoutEvent::WindowsMovedIn { windows, metadata } => {
            tbl.set("type", "windows_moved_in")?;
            let wins_tbl = lua.create_table_with_capacity(windows.len(), 0)?;
            for (idx, win) in windows.iter().enumerate() {
                let entry = lua.create_table_with_capacity(0, 3)?;
                entry.set("id", win.id.0)?;
                entry.set("app_id", win.app_id.as_str())?;
                entry.set("title", win.title.as_str())?;
                wins_tbl.set(idx + 1, entry)?;
            }
            tbl.set("windows", wins_tbl)?;
            match metadata {
                Some(val) => tbl.set("metadata", layout_value_to_lua(lua, val)?)?,
                None => tbl.set("metadata", Value::Nil)?,
            }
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
        let metadata = match mv_tbl.get::<Value>("metadata")? {
            Value::Nil => None,
            val => Some(lua_to_layout_value(val, 0)?),
        };
        Some(WorkspaceMoveRequest {
            windows: wins,
            target,
            metadata,
        })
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
    default_hover_focusable: bool,
) -> mlua::Result<LayoutOutput> {
    let mut out = LayoutOutput::new();
    for win in &input.windows {
        let pose_val: Value = table.get(win.id.0)?;
        match pose_val {
            Value::Table(pose_tbl) => {
                out.insert(
                    win.id,
                    parse_window_pose(plugin_id, &pose_tbl, default_hover_focusable)?,
                );
            }
            Value::Nil if win.floating => {
                // Allow custom/legacy tiling plugins to omit poses for pinned floating windows;
                // `kylver-core` applies its floating fallback only for omitted floating windows.
            }
            _ => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` omitted pose table for window {}",
                    win.id.0
                )));
            }
        }
    }
    Ok(out)
}

fn parse_overview_result(
    plugin_id: &str,
    table: &Table,
    input: &OverviewLayoutInput,
) -> mlua::Result<OverviewLayout> {
    let poses_tbl: Table = table.get("poses")?;
    let camera_x = read_opt_f32(table, "camera_x", input.camera_x)?;
    let mut poses = BTreeMap::new();

    for pair in poses_tbl.pairs::<Value, Value>() {
        let (key, val) = pair?;
        let id = match key {
            Value::Integer(n) if n > 0 => WindowId(n as u64),
            Value::Number(n) if n.is_finite() && n >= 1.0 && n.fract() == 0.0 => WindowId(n as u64),
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` compute_overview returned invalid window ID key `{}`",
                    other.type_name()
                )));
            }
        };
        let Value::Table(pose_tbl) = val else {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` compute_overview pose for window {} must be a table",
                id.0
            )));
        };
        let rect_tbl: Table = pose_tbl.get("rect")?;
        let _ = read_strict_finite_f32(plugin_id, &rect_tbl, "x")?;
        let _ = read_strict_finite_f32(plugin_id, &rect_tbl, "y")?;
        if let Some(raw_scale) = pose_tbl.get::<Option<f64>>("scale")?
            && !(raw_scale as f32).is_finite()
        {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` compute_overview returned non-finite `scale` for window {}",
                id.0
            )));
        }
        poses.insert(id, parse_window_pose(plugin_id, &pose_tbl, false)?);
    }

    Ok(OverviewLayout {
        poses,
        cards: Vec::new(),
        camera_x,
    })
}

fn parse_window_pose(
    plugin_id: &str,
    pose_tbl: &Table,
    default_hover_focusable: bool,
) -> mlua::Result<WindowPose> {
    let rect_tbl: Table = pose_tbl.get("rect")?;
    let x = read_finite_f32(&rect_tbl, "x", 0.0)?;
    let y = read_finite_f32(&rect_tbl, "y", 0.0)?;
    let width = read_finite_f32(&rect_tbl, "width", 1.0)?.max(1.0);
    let height = read_finite_f32(&rect_tbl, "height", 1.0)?.max(1.0);

    let scale = read_opt_f32(pose_tbl, "scale", 1.0)?.clamp(0.05, 4.0);
    let rotation = read_opt_f32(pose_tbl, "rotation", 0.0)?;
    let z_index: i32 = pose_tbl.get::<Option<i32>>("z_index")?.unwrap_or(0);
    let opacity = read_opt_f32(pose_tbl, "opacity", 1.0)?.clamp(0.0, 1.0);
    let hidden = pose_tbl.get::<Option<bool>>("hidden")?.unwrap_or(false);
    let hover_focusable = pose_tbl
        .get::<Option<bool>>("hover_focusable")?
        .unwrap_or(default_hover_focusable);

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

    Ok(WindowPose {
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
    })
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

fn read_strict_finite_f32(plugin_id: &str, table: &Table, key: &str) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    let cast = val as f32;
    if !cast.is_finite() {
        return Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}` compute_overview returned non-finite `{key}`"
        )));
    }
    Ok(cast)
}

fn read_finite_f32(table: &Table, key: &str, fallback: f32) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    let cast = val as f32;
    if !cast.is_finite() {
        return Ok(fallback);
    }
    Ok(cast)
}

fn read_opt_f32(table: &Table, key: &str, default: f32) -> mlua::Result<f32> {
    let Some(val) = table.get::<Option<f64>>(key)? else {
        return Ok(default);
    };
    let cast = val as f32;
    if !cast.is_finite() {
        return Ok(default);
    }
    Ok(cast)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use kylver_core::{Direction, LayoutEvent, LayoutInput, LayoutWindow, Size};
    use tempfile::TempDir;

    use super::*;

    fn write_inline_plugin(
        dir: &Path,
        id: &str,
        defaults_toml: &str,
        script: &str,
    ) -> LuauLayoutPlugin {
        std::fs::create_dir_all(dir).expect("create plugin dir");
        let manifest = format!(
            "id = \"{id}\"\nname = \"Test\"\nkind = \"layout\"\nentry = \"layout.luau\"\n{defaults_toml}\n"
        );
        std::fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
        std::fs::write(dir.join("layout.luau"), script).expect("write layout.luau");
        LuauLayoutPlugin::load_dir(dir).expect("load inline layout plugin")
    }

    fn base_input() -> LayoutInput {
        LayoutInput {
            workspace: 1,
            layout_id: "test.cache".to_owned(),
            output_size: Size::new(1920, 1080),
            top_inset: 32,
            outer_gap: 12,
            inner_gap: 8,
            master_ratio: 0.55,
            focused: Some(WindowId(1)),
            windows: vec![
                LayoutWindow {
                    id: WindowId(1),
                    order: 0,
                    focused: true,
                    weight: 1.0,
                    committed_size: Size::new(800, 600),
                    app_id: "foot".to_owned(),
                    title: "terminal".to_owned(),
                    floating: false,
                    fullscreen: false,
                    floating_rect: None,
                    min_width: 0,
                    min_height: 0,
                    max_width: 0,
                    max_height: 0,
                },
                LayoutWindow {
                    id: WindowId(2),
                    order: 1,
                    focused: false,
                    weight: 1.5,
                    committed_size: Size::new(900, 700),
                    app_id: "firefox".to_owned(),
                    title: "browser".to_owned(),
                    floating: false,
                    fullscreen: false,
                    floating_rect: None,
                    min_width: 0,
                    min_height: 0,
                    max_width: 0,
                    max_height: 0,
                },
            ],
        }
    }

    #[test]
    fn ctx_and_defaults_are_cached_by_reference_across_hooks_and_evicted_on_drop_workspace() {
        let tmp = TempDir::new().expect("tempdir");
        let script = r#"
local prev_ctx = nil
local prev_defaults = nil
local M = {}

local function record(ctx)
    local same_ctx = (ctx == prev_ctx)
    local same_defaults = (ctx.defaults == prev_defaults)
    prev_ctx = ctx
    prev_defaults = ctx.defaults
    return same_ctx, same_defaults
end

function M.init_workspace(ctx)
    local same_ctx, same_defaults = record(ctx)
    return {
        init_same_ctx = same_ctx,
        init_same_defaults = same_defaults,
        last_same_ctx = false,
        last_same_defaults = false,
        event_hits = 0,
        command_hits = 0,
        overview_hits = 0,
        compute_hits = 0,
        defaults_hits = 0,
    }
end

function M.on_event(state, _event, ctx)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.event_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    return state, { handled = true }
end

function M.on_command(state, _command, _args, ctx)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.command_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    return state, { handled = true }
end

function M.overview_order(state, ctx)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.overview_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    local ids = {}
    for i = 1, #ctx.windows do
        ids[i] = ctx.windows[i].id
    end
    return ids
end

function M.compute(ctx, state)
    local same_ctx, same_defaults = record(ctx)
    state.last_same_ctx = same_ctx
    state.last_same_defaults = same_defaults
    if same_ctx then state.compute_hits += 1 end
    if same_defaults then state.defaults_hits += 1 end
    local out = {}
    for i, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = {
                x = if same_ctx then 1 else 0,
                y = if same_defaults then 1 else 0,
                width = 400 + i * 10,
                height = 300 + ctx.defaults.extra_height,
            },
            z_index = state.compute_hits * 100 + state.event_hits * 10 + state.command_hits + state.overview_hits,
        }
    end
    return out
end

return M
"#;
        let mut plugin = write_inline_plugin(
            &tmp.path().join("cache_ref"),
            "test.cache",
            "[defaults]\nextra_height = 42\nlabel = \"scroll\"",
            script,
        );
        let input = base_input();

        // 1. handle_event builds ctx once (init_workspace runs first on the same ctx, then on_event).
        let fx = plugin
            .handle_event(
                1,
                &LayoutEvent::FocusDirection {
                    dir: Direction::Right,
                },
                &input,
            )
            .expect("handle_event");
        assert!(fx.handled);

        // 2. Immediate compute_poses with identical LayoutInput must reuse the exact ctx reference.
        let poses_1 = plugin.compute_poses(&input).expect("compute 1");
        assert_eq!(
            poses_1[&WindowId(1)].rect.x,
            1.0,
            "compute 1 must hit ctx cache"
        );
        assert_eq!(poses_1[&WindowId(1)].rect.y, 1.0, "defaults must be reused");
        assert_eq!(poses_1[&WindowId(1)].rect.height, 342.0);

        // 3. Repeated compute_poses with identical input produces identical poses and hits cache.
        let poses_2 = plugin.compute_poses(&input).expect("compute 2");
        assert_eq!(poses_2[&WindowId(1)].rect, poses_1[&WindowId(1)].rect);
        assert_eq!(poses_2[&WindowId(2)].rect, poses_1[&WindowId(2)].rect);

        // 4. on_command and overview_order with identical input also reuse the exact cached ctx.
        let cmd_fx = plugin
            .handle_command(1, "noop", &BTreeMap::new(), &input)
            .expect("handle_command");
        assert!(cmd_fx.handled);
        let order = plugin
            .query_overview_order(1, &input)
            .expect("query_overview_order");
        assert_eq!(order, Some(vec![WindowId(1), WindowId(2)]));

        let poses_3 = plugin.compute_poses(&input).expect("compute 3");
        // compute_hits = 3, event_hits = 1 (same ctx as init_workspace), command_hits = 1, overview_hits = 1
        assert_eq!(poses_3[&WindowId(1)].z_index, 3 * 100 + 10 + 1 + 1);

        // 5. Dropping an unrelated workspace must NOT evict workspace 1's cached ctx.
        plugin.drop_workspace(2);
        let poses_after_other_drop = plugin
            .compute_poses(&input)
            .expect("compute after ws2 drop");
        assert_eq!(
            poses_after_other_drop[&WindowId(1)].rect.x,
            1.0,
            "dropping workspace 2 must keep workspace 1 cached ctx"
        );

        // 6. Dropping workspace 1 evicts its cached ctx, while defaults stays cached by reference.
        plugin.drop_workspace(1);
        assert!(plugin.cached_ctx.is_none());
        let poses_after_ws1_drop = plugin
            .compute_poses(&input)
            .expect("compute after ws1 drop");
        // Note: init_workspace runs on the newly built ctx (setting prev_ctx), then compute runs on
        // that same newly built ctx, so check init_same_ctx == false via workspace snapshot!
        let snaps = plugin.export_workspace_snapshots();
        let ws1_state = snaps.get(&1).expect("ws1 state snapshot");
        assert_eq!(
            ws1_state
                .get("init_same_ctx")
                .and_then(serde_json::Value::as_bool),
            Some(false),
            "dropping workspace 1 must rebuild a fresh ctx table"
        );
        assert_eq!(
            ws1_state
                .get("init_same_defaults")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "defaults table must remain the exact same cached reference across ctx rebuilds"
        );
        assert_eq!(poses_after_ws1_drop[&WindowId(1)].rect.height, 342.0);
    }

    #[test]
    fn ctx_cache_invalidates_on_any_layout_input_change() {
        let tmp = TempDir::new().expect("tempdir");
        let script = r#"
local prev_ctx = nil
local prev_defaults = nil
local M = {}

function M.compute(ctx)
    local same_ctx = (ctx == prev_ctx)
    local same_defaults = (ctx.defaults == prev_defaults)
    prev_ctx = ctx
    prev_defaults = ctx.defaults

    local w1 = ctx.windows[1]
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = {
                x = if same_ctx then 1 else 0,
                y = if same_defaults then 1 else 0,
                width = ctx.output.width,
                height = w1.committed.height,
            },
            z_index = #ctx.windows * 1000
                + ctx.workspace * 100
                + ctx.gaps.outer
                + ctx.gaps.inner
                + ctx.gaps.top_inset
                + #w1.title
                + #w1.app_id
                + (if w1.focused then 1 else 0)
                + (if w1.floating then 2 else 0)
                + (if w1.fullscreen then 4 else 0)
                + (ctx.focused_id or 0),
            scale = math.clamp(ctx.master_ratio + w1.weight * 0.1, 0.05, 4.0),
        }
    end
    return out
end

return M
"#;
        let mut plugin = write_inline_plugin(
            &tmp.path().join("cache_invalidation"),
            "test.invalidate",
            "[defaults]\nalpha = 1",
            script,
        );

        let mut input = base_input();
        let initial = plugin.compute_poses(&input).expect("initial compute");
        assert_eq!(initial[&WindowId(1)].rect.x, 0.0, "first call builds ctx");
        assert_eq!(
            initial[&WindowId(1)].rect.y,
            0.0,
            "first call records defaults"
        );

        // Immediate repeat hits cache.
        let hit = plugin.compute_poses(&input).expect("repeat compute");
        assert_eq!(hit[&WindowId(1)].rect.x, 1.0);
        assert_eq!(hit[&WindowId(1)].rect.y, 1.0);

        type InputMutation = (&'static str, fn(&mut LayoutInput));
        let mutations: [InputMutation; 18] = [
            ("workspace", |i| i.workspace = 2),
            ("output_size", |i| i.output_size = Size::new(2560, 1440)),
            ("top_inset", |i| i.top_inset = 40),
            ("outer_gap", |i| i.outer_gap = 24),
            ("inner_gap", |i| i.inner_gap = 16),
            ("master_ratio", |i| i.master_ratio = 0.65),
            ("focused", |i| i.focused = Some(WindowId(2))),
            ("committed_size", |i| {
                i.windows[0].committed_size = Size::new(1024, 768);
            }),
            ("weight", |i| i.windows[0].weight = 2.0),
            ("title", |i| {
                i.windows[0].title = "updated-title".to_owned();
            }),
            ("app_id", |i| i.windows[0].app_id = "alacritty".to_owned()),
            ("win_focused", |i| i.windows[0].focused = false),
            ("floating", |i| i.windows[0].floating = true),
            ("floating_rect", |i| {
                i.windows[0].floating_rect = Some(Rect::new(40.0, 50.0, 500.0, 400.0));
            }),
            ("fullscreen", |i| i.windows[0].fullscreen = true),
            ("min_size", |i| {
                i.windows[0].min_width = 500;
                i.windows[0].min_height = 400;
            }),
            ("max_size", |i| {
                i.windows[0].max_width = 900;
                i.windows[0].max_height = 700;
            }),
            ("windows_len", |i| {
                i.windows.push(LayoutWindow {
                    id: WindowId(3),
                    order: 2,
                    focused: false,
                    weight: 1.0,
                    committed_size: Size::new(640, 480),
                    app_id: "kitty".to_owned(),
                    title: "extra".to_owned(),
                    floating: false,
                    fullscreen: false,
                    floating_rect: None,
                    min_width: 0,
                    min_height: 0,
                    max_width: 0,
                    max_height: 0,
                });
            }),
        ];

        for (label, mutate) in mutations {
            mutate(&mut input);
            let fresh = plugin
                .compute_poses(&input)
                .expect("compute after mutation");
            assert_eq!(
                fresh[&WindowId(1)].rect.x,
                0.0,
                "mutating `{label}` must invalidate cached ctx"
            );
            assert_eq!(
                fresh[&WindowId(1)].rect.y,
                1.0,
                "mutating `{label}` must keep cached defaults reference"
            );

            // Next call with the same mutated input must hit the updated cache and match values.
            let cached = plugin.compute_poses(&input).expect("cached compute");
            assert_eq!(
                cached[&WindowId(1)].rect.x,
                1.0,
                "repeat after `{label}` must hit cached ctx"
            );
            assert_eq!(
                cached[&WindowId(1)].rect.width,
                fresh[&WindowId(1)].rect.width
            );
            assert_eq!(
                cached[&WindowId(1)].rect.height,
                fresh[&WindowId(1)].rect.height
            );
            assert_eq!(cached[&WindowId(1)].z_index, fresh[&WindowId(1)].z_index);
            assert_eq!(cached[&WindowId(1)].scale, fresh[&WindowId(1)].scale);
        }

        // Verify the plugin observed the final mutated values.
        let final_poses = plugin.compute_poses(&input).expect("final compute");
        assert_eq!(final_poses.len(), 3);
        assert_eq!(final_poses[&WindowId(1)].rect.width, 2560.0);
        assert_eq!(final_poses[&WindowId(1)].rect.height, 768.0);
    }

    #[test]
    fn cached_ctx_and_nested_tables_are_readonly() {
        let tmp = TempDir::new().expect("tempdir");
        let script = r#"
local M = {}

function M.on_command(_state, command, _args, ctx)
    if command == "ctx" then
        ctx.master_ratio = 0.99
    elseif command == "output" then
        ctx.output.width = 1
    elseif command == "gaps" then
        ctx.gaps.inner = 999
    elseif command == "windows" then
        ctx.windows[3] = {}
    elseif command == "window_entry" then
        ctx.windows[1].weight = 99
    elseif command == "committed" then
        ctx.windows[1].committed.width = 1
    elseif command == "defaults" then
        ctx.defaults.preset = "mutated"
    end
    return nil, { handled = true }
end

function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = {
                x = ctx.gaps.inner,
                y = ctx.defaults.value,
                width = ctx.output.width,
                height = w.committed.height,
            },
        }
    end
    return out
end

return M
"#;
        let mut plugin = write_inline_plugin(
            &tmp.path().join("readonly_ctx"),
            "test.readonly",
            "[defaults]\nvalue = 17\npreset = \"orig\"",
            script,
        );
        let input = base_input();

        // Populate cache first.
        let before = plugin.compute_poses(&input).expect("initial compute");
        assert_eq!(before[&WindowId(1)].rect.x, 8.0);
        assert_eq!(before[&WindowId(1)].rect.y, 17.0);

        for target in [
            "ctx",
            "output",
            "gaps",
            "windows",
            "window_entry",
            "committed",
            "defaults",
        ] {
            let err = plugin
                .handle_command(1, target, &BTreeMap::new(), &input)
                .expect_err("mutating readonly ctx table must fail");
            let msg = err.to_string();
            assert!(
                msg.contains("readonly"),
                "expected readonly error when mutating `{target}`, got: {msg}"
            );
        }

        // Cached ctx must remain completely uncorrupted.
        let after = plugin
            .compute_poses(&input)
            .expect("compute after failed mutations");
        assert_eq!(after, before);
    }

    #[test]
    fn stateless_plugin_fast_paths_missing_hooks_without_building_ctx() {
        let tmp = TempDir::new().expect("tempdir");
        let script = r#"
local M = {}

function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = { x = 0, y = 0, width = ctx.output.width, height = ctx.output.height },
        }
    end
    return out
end

return M
"#;
        let mut plugin = write_inline_plugin(
            &tmp.path().join("stateless_fast_path"),
            "test.stateless",
            "",
            script,
        );
        assert!(plugin.hooks.on_event.is_none());
        assert!(plugin.hooks.on_command.is_none());
        assert!(plugin.hooks.overview_order.is_none());
        assert!(plugin.hooks.init_workspace.is_none());
        assert!(plugin.hooks.migrate_workspace.is_none());

        let input = base_input();
        let ev_fx = plugin
            .handle_event(
                1,
                &LayoutEvent::FocusDirection {
                    dir: Direction::Left,
                },
                &input,
            )
            .expect("stateless handle_event");
        assert_eq!(ev_fx, LayoutEffects::default());

        let cmd_fx = plugin
            .handle_command(1, "anything", &BTreeMap::new(), &input)
            .expect("stateless handle_command");
        assert_eq!(cmd_fx, LayoutEffects::default());

        let order = plugin
            .query_overview_order(1, &input)
            .expect("stateless overview_order");
        assert_eq!(order, None);

        // None of the missing-hook calls should have built or cached a ctx table.
        assert!(
            plugin.cached_ctx.is_none(),
            "missing hooks must short-circuit before building ctx or entering VM"
        );

        // Bundled stateless layouts also return defaults/None cleanly.
        for name in ["master", "dwindle"] {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../layouts")
                .join(name);
            let mut bundled = LuauLayoutPlugin::load_dir(&dir).expect("load bundled layout");
            assert_eq!(
                bundled
                    .handle_event(1, &LayoutEvent::WorkspaceActivated, &input)
                    .expect("bundled handle_event"),
                LayoutEffects::default()
            );
            assert_eq!(
                bundled
                    .handle_command(1, "noop", &BTreeMap::new(), &input)
                    .expect("bundled handle_command"),
                LayoutEffects::default()
            );
            assert_eq!(
                bundled
                    .query_overview_order(1, &input)
                    .expect("bundled overview_order"),
                None
            );
            assert!(bundled.cached_ctx.is_none());
            let poses = bundled.compute_poses(&input).expect("bundled compute");
            assert_eq!(poses.len(), input.windows.len());
            assert!(bundled.cached_ctx.is_some());
        }
    }

    #[test]
    fn drop_workspace_normalizes_zero_and_one_consistently() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join("layouts");
        let script = r#"
local M = {}

function M.init_workspace(ctx)
    return { workspace = ctx.workspace, count = 0 }
end

function M.on_event(state, _event, _ctx)
    state.count += 1
    return state, { handled = true }
end

function M.compute(ctx, state)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = {
            rect = { x = state.count, y = 0, width = 400, height = 300 },
        }
    end
    return out
end

return M
"#;
        let mut plugin = write_inline_plugin(&root.join("norm"), "test.norm", "", script);

        // 1. Live state + cached ctx for workspace 1, plus pending snapshots at keys 0 and 1.
        let mut input_ws1 = base_input();
        input_ws1.layout_id = "test.norm".to_owned();
        input_ws1.workspace = 1;
        plugin
            .handle_event(1, &LayoutEvent::WorkspaceActivated, &input_ws1)
            .expect("handle_event ws1");
        let mut snapshots = BTreeMap::new();
        snapshots.insert(0, serde_json::json!({ "workspace": 0, "count": 9 }));
        snapshots.insert(1, serde_json::json!({ "workspace": 1, "count": 8 }));
        snapshots.insert(2, serde_json::json!({ "workspace": 2, "count": 7 }));
        plugin.import_workspace_snapshots(snapshots);
        assert!(plugin.workspace_states.contains_key(&1));
        assert!(plugin.cached_ctx.is_some());

        // Dropping workspace 0 must normalize to 1 and evict live ws1 state, cached ws1 ctx,
        // and both pending snapshots 0 and 1 while preserving workspace 2.
        plugin.drop_workspace(0);
        assert!(!plugin.workspace_states.contains_key(&1));
        assert!(!plugin.pending_snapshots.contains_key(&0));
        assert!(!plugin.pending_snapshots.contains_key(&1));
        assert!(plugin.pending_snapshots.contains_key(&2));
        assert!(plugin.cached_ctx.is_none());

        // 2. Cached ctx built with unnormalized input.workspace == 0 is evicted by drop_workspace(1).
        let mut input_ws0 = input_ws1.clone();
        input_ws0.workspace = 0;
        let poses = plugin.compute_poses(&input_ws0).expect("compute ws0");
        assert_eq!(poses[&WindowId(1)].rect.x, 0.0);
        assert!(plugin.workspace_states.contains_key(&1));
        assert!(plugin.cached_ctx.is_some());

        plugin.drop_workspace(1);
        assert!(!plugin.workspace_states.contains_key(&1));
        assert!(plugin.cached_ctx.is_none());

        // 3. LayoutPluginRegistry::drop_workspace_state(0) also normalizes saved_snapshots.
        let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.norm"));
        let mut saved = BTreeMap::new();
        saved.insert(0, serde_json::json!({ "count": 5 }));
        saved.insert(1, serde_json::json!({ "count": 6 }));
        saved.insert(2, serde_json::json!({ "count": 7 }));
        reg.saved_snapshots.insert("test.norm".to_owned(), saved);

        reg.on_event(1, &LayoutEvent::WorkspaceActivated, &input_ws1)
            .expect("reg on_event");
        reg.drop_workspace_state(0);

        let reg_snaps = reg
            .saved_snapshots
            .get("test.norm")
            .expect("saved_snapshots entry");
        assert!(!reg_snaps.contains_key(&0));
        assert!(!reg_snaps.contains_key(&1));
        assert!(reg_snaps.contains_key(&2));
        let reset_poses = reg.compute(&input_ws1).expect("reg compute after drop(0)");
        assert_eq!(reset_poses[&WindowId(1)].rect.x, 0.0);
    }

    #[test]
    fn compute_overview_hook_runs_in_sandbox_and_registry_falls_back_on_error() {
        use kylver_core::{OverviewLayoutInput, OverviewWindow};

        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().to_path_buf();

        let grid_script = r#"
local M = {}

function M.init_workspace(_ctx)
    return { tag = 42 }
end

function M.compute(ctx, _state)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end

function M.compute_overview(state, ctx)
    if #ctx.items == 0 then
        return nil
    end
    assert(ctx.workspace == 1, "expected workspace 1")
    assert(ctx.output.width == 1600 and ctx.output.height == 900, "output size mismatch")
    assert(ctx.top_inset == 32, "top_inset mismatch")
    assert(ctx.top_hud_inset == 56, "top_hud_inset mismatch")
    assert(ctx.defaults.cols == 2, "defaults mismatch")
    assert(state ~= nil and state.tag == 42, "workspace state missing")

    local poses = {}
    for idx, item in ipairs(ctx.items) do
        poses[item.id] = {
            rect = {
                x = (idx - 1) * 500 + 40,
                y = ctx.top_inset + ctx.top_hud_inset + 20,
                width = item.width,
                height = item.height,
            },
            scale = if item.selected then 0.55 else 0.45,
            opacity = if item.selected then 1.0 else 0.85,
            z_index = if item.selected then 50 else 10 + idx,
        }
    end
    return {
        poses = poses,
        camera_x = 12.5,
    }
end

return M
"#;
        let _grid = write_inline_plugin(
            &root.join("grid"),
            "test.grid",
            "[defaults]\ncols = 2\n",
            grid_script,
        );

        let broken_script = r#"
local M = {}
function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end
function M.compute_overview(_state, _ctx)
    error("boom in compute_overview")
end
return M
"#;
        let _broken = write_inline_plugin(&root.join("broken"), "test.broken", "", broken_script);

        let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.grid"));

        // Hydrate workspace 1 state first via compute.
        let mut layout_in = base_input();
        layout_in.layout_id = "test.grid".to_owned();
        let _ = reg.compute(&layout_in).expect("compute");

        let ov_input = OverviewLayoutInput {
            workspace: 1,
            layout_id: "test.grid".to_owned(),
            output_size: Size::new(1600, 900),
            top_inset: 32,
            top_hud_inset: 56.0,
            items: vec![
                OverviewWindow {
                    id: WindowId(1),
                    width: 800.0,
                    height: 600.0,
                    selected: true,
                    hovered: false,
                    floating: false,
                    app_id: "foot".to_owned(),
                    title: "terminal".to_owned(),
                },
                OverviewWindow {
                    id: WindowId(2),
                    width: 900.0,
                    height: 700.0,
                    selected: false,
                    hovered: true,
                    floating: false,
                    app_id: "firefox".to_owned(),
                    title: "browser".to_owned(),
                },
            ],
            camera_x: 0.0,
            manual_pan: false,
            zoom: 0.52,
            card_gap: 28.0,
            label_height: 56.0,
            label_gap: 12.0,
        };

        let ov = reg
            .compute_overview(1, &ov_input)
            .expect("compute_overview ok")
            .expect("custom overview layout");
        assert_eq!(ov.camera_x, 12.5);
        assert_eq!(ov.poses.len(), 2);
        assert_eq!(ov.poses[&WindowId(1)].rect.x, 40.0);
        assert_eq!(ov.poses[&WindowId(1)].rect.y, 108.0);
        assert_eq!(ov.poses[&WindowId(1)].scale, 0.55);
        assert_eq!(ov.poses[&WindowId(2)].rect.x, 540.0);
        assert_eq!(ov.poses[&WindowId(2)].scale, 0.45);

        // Returning `nil` from Luau yields `Ok(None)`.
        let mut empty_ov = ov_input.clone();
        empty_ov.items.clear();
        assert!(
            reg.compute_overview(1, &empty_ov)
                .expect("nil compute_overview")
                .is_none()
        );

        // Runtime error in `compute_overview` logs warning and falls back to `Ok(None)` in registry.
        let mut broken_ov = ov_input.clone();
        broken_ov.layout_id = "test.broken".to_owned();
        assert!(
            reg.compute_overview(1, &broken_ov)
                .expect("registry fallback on compute_overview error")
                .is_none()
        );

        // Hot-reload while in overview hydrates pending workspace snapshots directly when
        // `migrate_workspace` is absent so preserved state reaches `compute_overview`.
        reg.rescan_and_reload();
        let ov_after_reload = reg
            .compute_overview(1, &ov_input)
            .expect("compute_overview after hot-reload")
            .expect("hydrated custom overview after hot-reload");
        assert_eq!(ov_after_reload.camera_x, 12.5);
        assert_eq!(ov_after_reload.poses[&WindowId(1)].rect.x, 40.0);
    }

    #[test]
    fn compute_overview_rejects_nan_inf_and_f32_overflow_coordinates() {
        use kylver_core::{OverviewLayoutInput, OverviewWindow};

        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().to_path_buf();

        let nan_script = r#"
local M = {}
function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end
function M.compute_overview(_state, ctx)
    local poses = {}
    for _, item in ipairs(ctx.items) do
        poses[item.id] = {
            rect = { x = 0 / 0, y = 100, width = item.width, height = item.height },
            scale = 0.5,
        }
    end
    return { poses = poses }
end
return M
"#;
        let overflow_script = r#"
local M = {}
function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end
function M.compute_overview(_state, ctx)
    local poses = {}
    for _, item in ipairs(ctx.items) do
        poses[item.id] = {
            rect = { x = 1e300, y = 100, width = item.width, height = item.height },
            scale = 0.5,
        }
    end
    return { poses = poses }
end
return M
"#;
        let inf_scale_script = r#"
local M = {}
function M.compute(ctx)
    local out = {}
    for _, w in ipairs(ctx.windows) do
        out[w.id] = { rect = { x = 0, y = 0, width = 800, height = 600 } }
    end
    return out
end
function M.compute_overview(_state, ctx)
    local poses = {}
    for _, item in ipairs(ctx.items) do
        poses[item.id] = {
            rect = { x = 100, y = 100, width = item.width, height = item.height },
            scale = 1e300,
        }
    end
    return { poses = poses }
end
return M
"#;
        let mut nan_plugin = write_inline_plugin(&root.join("nan"), "test.nan", "", nan_script);
        let mut overflow_plugin =
            write_inline_plugin(&root.join("overflow"), "test.overflow", "", overflow_script);
        let mut inf_scale_plugin = write_inline_plugin(
            &root.join("infscale"),
            "test.infscale",
            "",
            inf_scale_script,
        );

        let base_ov = OverviewLayoutInput {
            workspace: 1,
            layout_id: "test.nan".to_owned(),
            output_size: Size::new(1600, 900),
            top_inset: 0,
            top_hud_inset: 0.0,
            items: vec![OverviewWindow {
                id: WindowId(1),
                width: 800.0,
                height: 600.0,
                selected: true,
                hovered: false,
                floating: false,
                app_id: "foot".to_owned(),
                title: "term".to_owned(),
            }],
            camera_x: 0.0,
            manual_pan: false,
            zoom: 0.52,
            card_gap: 28.0,
            label_height: 56.0,
            label_gap: 12.0,
        };

        assert!(nan_plugin.compute_overview_layout(1, &base_ov).is_err());
        assert!(
            overflow_plugin
                .compute_overview_layout(1, &base_ov)
                .is_err()
        );
        assert!(
            inf_scale_plugin
                .compute_overview_layout(1, &base_ov)
                .is_err()
        );

        // Registry catches errors and falls back cleanly to Ok(None).
        let mut reg = LayoutPluginRegistry::discover(vec![root], Some("test.nan"));
        for id in ["test.nan", "test.overflow", "test.infscale"] {
            let mut ov = base_ov.clone();
            ov.layout_id = id.to_owned();
            assert!(
                reg.compute_overview(1, &ov)
                    .expect("registry fallback")
                    .is_none(),
                "plugin `{id}` should fall back to Ok(None)"
            );
        }
    }

    #[test]
    fn default_roots_with_follows_xdg_data_dirs_and_override_precedence() {
        let env = kylver_tokens::XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some("/opt/distro/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            cwd: Some(PathBuf::from("/work/kylver-de")),
            ..kylver_tokens::XdgEnv::default()
        };

        let roots = LayoutPluginRegistry::default_roots_with(
            &env,
            Some(Path::new("/env/layouts")),
            Some(Path::new("/cli/layouts")),
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from("/usr/share/kylver/layouts"),
                PathBuf::from("/opt/distro/share/kylver/layouts"),
                PathBuf::from("/opt/kylver/share/kylver/layouts"),
                PathBuf::from("/home/alice/.local/share/kylver/layouts"),
                PathBuf::from("/opt/layouts"),
                PathBuf::from("/work/kylver-de/layouts"),
                PathBuf::from("/env/layouts"),
                PathBuf::from("/cli/layouts"),
                PathBuf::from("/home/alice/.config/kylver/layouts"),
            ]
        );
    }
}
