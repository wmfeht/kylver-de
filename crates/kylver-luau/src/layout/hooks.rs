// SPDX-License-Identifier: MIT

use super::*;

impl LayoutHooks {
    pub(super) fn workspace<'a>(
        &'a self,
        lua: &'a Lua,
        plugin_id: &'a str,
        workspace: u32,
    ) -> Workspace<'a> {
        Workspace {
            lua,
            plugin_id,
            hooks: self,
            workspace,
        }
    }

    pub(super) fn resolve(
        lua: &Lua,
        module: &Table,
        manifest: &PluginManifest,
    ) -> Result<Self, LuauError> {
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
            on_event: resolve_optional_hook(lua, module, &manifest.id, "on_event")?,
            on_command: resolve_optional_hook(lua, module, &manifest.id, "on_command")?,
            overview_order: resolve_optional_hook(lua, module, &manifest.id, "overview_order")?,
            compute_overview: resolve_optional_hook(lua, module, &manifest.id, "compute_overview")?,
            init_workspace: resolve_optional_hook(lua, module, &manifest.id, "init_workspace")?,
            migrate_workspace: resolve_optional_hook(
                lua,
                module,
                &manifest.id,
                "migrate_workspace",
            )?,
        };
        Ok(hooks)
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

pub(super) struct Workspace<'a> {
    lua: &'a Lua,
    plugin_id: &'a str,
    hooks: &'a LayoutHooks,
    workspace: u32,
}

impl Workspace<'_> {
    fn restore(&self, saved_json: &serde_json::Value, ctx: &Table) -> mlua::Result<Option<Value>> {
        let Self {
            lua,
            plugin_id,
            hooks,
            workspace,
        } = *self;
        let saved_val = lua.to_value(saved_json)?;
        let Some(migrate_key) = hooks.migrate_workspace.as_ref() else {
            return Ok(Some(saved_val));
        };
        let migrate: Function = lua.registry_value(migrate_key)?;
        Ok(match migrate.call::<Value>((saved_val, ctx.clone())) {
            Ok(v) if !matches!(v, Value::Nil) => Some(v),
            Ok(_) => None,
            Err(err) => {
                warn!(target: LOG_TARGET,
                    plugin_id,
                    workspace,
                    error = %err,
                    "migrate_workspace failed; falling back to init_workspace"
                );
                None
            }
        })
    }

    pub(super) fn ensure(
        &self,
        ctx: &Table,
        workspace_states: &mut BTreeMap<u32, RegistryKey>,
        pending_snapshots: &mut BTreeMap<u32, serde_json::Value>,
    ) -> mlua::Result<Value> {
        let Self {
            lua,
            hooks,
            workspace,
            ..
        } = *self;
        if let Some(reg_key) = workspace_states.get(&workspace) {
            return lua.registry_value::<Value>(reg_key);
        }

        if let Some(saved_json) = pending_snapshots.remove(&workspace)
            && let Some(val) = self.restore(&saved_json, ctx)?
        {
            store_workspace_state(lua, workspace, val.clone(), workspace_states)?;
            return Ok(val);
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
}

pub(super) fn store_workspace_state(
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
