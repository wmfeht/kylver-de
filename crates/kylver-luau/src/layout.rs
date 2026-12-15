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

mod context;
mod events;
mod hooks;
mod output;
mod registry;
mod values;

use context::{build_defaults_table, build_overview_ctx, get_or_build_layout_ctx};
use events::build_layout_event;
use hooks::store_workspace_state;
use output::{parse_layout_effects, parse_layout_output, parse_overview_result};
use values::{is_within_snapshot_limit, lua_value_to_json_lossy};
pub(crate) use values::{layout_value_to_lua, lua_to_layout_value};

const LOG_TARGET: &str = module_path!();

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

        let hooks = LayoutHooks::resolve(&lua, &module, &manifest)?;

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
            let state_val = hooks.workspace(lua, plugin_id, workspace).ensure(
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
        self.dispatch(workspace, HookCall::Event(event), input)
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
        self.dispatch(workspace, HookCall::Command(command, args), input)
    }

    fn dispatch(
        &mut self,
        workspace: u32,
        call: HookCall<'_>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, LuauError> {
        let key = match call {
            HookCall::Event(_) => self.hooks.on_event.as_ref(),
            HookCall::Command(..) => self.hooks.on_command.as_ref(),
        };
        let Some(key) = key else {
            return Ok(LayoutEffects::default());
        };
        let plugin_id = self.manifest.id.as_str();
        let workspace = workspace.max(1);
        let budget = match call {
            HookCall::Event(LayoutEvent::DragUpdate { .. } | LayoutEvent::GestureSwipe { .. }) => {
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
            let hook: Function = lua.registry_value(key)?;
            let ctx = get_or_build_layout_ctx(lua, input, defaults_key, cached_ctx)?;
            let state_val = hooks.workspace(lua, plugin_id, workspace).ensure(
                &ctx,
                workspace_states,
                pending_snapshots,
            )?;
            let ret: MultiValue = match call {
                HookCall::Event(event) => {
                    hook.call((state_val, build_layout_event(lua, event)?, ctx))?
                }
                HookCall::Command(command, args) => {
                    hook.call((state_val, command, values::layout_map(lua, args)?, ctx))?
                }
            };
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
            let state_val = hooks.workspace(lua, plugin_id, workspace).ensure(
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

#[derive(Clone, Copy)]
enum HookCall<'a> {
    Event(&'a LayoutEvent),
    Command(&'a str, &'a BTreeMap<String, LayoutValue>),
}

fn engine_result<T>(result: Result<T, LuauError>) -> Result<T, String> {
    result.map_err(|err| err.to_string())
}

impl LayoutEngine for LuauLayoutPlugin {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        engine_result(self.compute_poses(input))
    }

    fn on_event(
        &mut self,
        workspace: u32,
        event: &LayoutEvent,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        engine_result(self.handle_event(workspace, event, input))
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        engine_result(self.handle_command(workspace, command, args, input))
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
        engine_result(self.compute_overview_layout(workspace, input))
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
    fn dispatch(
        &mut self,
        workspace: u32,
        call: HookCall<'_>,
        input: &LayoutInput,
    ) -> LayoutEffects {
        self.sync_active_id(input);
        let Some(plugin) = self.loaded.get_mut(&self.active_id) else {
            return LayoutEffects::default();
        };
        match plugin.dispatch(workspace, call, input) {
            Ok(fx) => fx,
            Err(err) => {
                match call {
                    HookCall::Event(_) => {
                        warn!(
                            plugin_id = %self.active_id,
                            workspace,
                            error = %err,
                            "Luau layout plugin on_event runtime error"
                        )
                    }
                    HookCall::Command(command, _) => {
                        warn!(
                            plugin_id = %self.active_id,
                            workspace,
                            command,
                            error = %err,
                            "Luau layout plugin on_command runtime error"
                        )
                    }
                }
                LayoutEffects::default()
            }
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
        Ok(self.dispatch(workspace, HookCall::Event(event), input))
    }

    fn on_command(
        &mut self,
        workspace: u32,
        command: &str,
        args: &BTreeMap<String, LayoutValue>,
        input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        Ok(self.dispatch(workspace, HookCall::Command(command, args), input))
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

#[cfg(test)]
mod tests;
