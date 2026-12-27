// SPDX-License-Identifier: MIT

use super::*;

pub(super) enum Update<'a> {
    Action(&'a str, serde_json::Value),
    Config(serde_json::Value),
}

impl ExtensionManager {
    pub fn dispatch_action(
        &mut self,
        ext_id: &str,
        action_id: &str,
        payload: serde_json::Value,
    ) -> Result<(), LuauError> {
        let ext = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
        let res = ext.handle.dispatch_action(action_id, payload);
        ext.sync_from_handle();
        self.bump_state_revision();
        res
    }

    pub fn on_action(
        &mut self,
        ext_id: &str,
        action_id: &str,
        payload: serde_json::Value,
    ) -> Result<(), LuauError> {
        self.dispatch_action(ext_id, action_id, payload)
    }

    pub fn on_config_changed(
        &mut self,
        ext_id: &str,
        new_config: serde_json::Value,
    ) -> Result<(), LuauError> {
        let ext = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
        let res = ext.handle.on_config_changed(new_config);
        ext.sync_from_handle();
        self.bump_state_revision();
        res
    }

    pub fn on_ipc(
        &mut self,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, LuauError> {
        let owner_id = self
            .extensions
            .iter()
            .find_map(|(id, ext)| ext.handle.owns_ipc_target(target).then(|| id.clone()))
            .ok_or_else(|| LuauError::IpcTargetNotFound(target.to_owned()))?;

        let ext = self
            .extensions
            .get_mut(&owner_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(owner_id.clone()))?;
        let res = ext.handle.on_ipc(target, action, args);
        ext.sync_from_handle();
        self.bump_state_revision();
        res
    }
}

pub(super) fn apply_update_to_instance(
    ext: &mut ExtensionInstance,
    ext_id: &str,
    update: Update<'_>,
    budget: Duration,
    wall_budget: Duration,
) -> Result<bool, LuauError> {
    if !matches!(ext.status, ExtensionStatus::Active) {
        return Ok(false);
    }
    let (hook, action, payload) = match update {
        Update::Action(id, payload) => ("on_action", Some(id), payload),
        Update::Config(config) => (
            "on_config_changed",
            None,
            merge_config(&ext.manifest.defaults, config),
        ),
    };
    let Some(lua) = ext.lua.as_ref() else {
        return Ok(false);
    };
    let call_res = (|| {
        let module: Table = lua
            .named_registry_value(MODULE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let state: Value = lua
            .named_registry_value(STATE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let Some(function) = module
            .get::<Option<Function>>(hook)
            .map_err(|e| split_lua_error(&e, false))?
        else {
            return Ok(false);
        };
        let value = to_lua_value(lua, &payload).map_err(|e| split_lua_error(&e, false))?;
        let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget, wall_budget);
        let ret = match action {
            Some(id) => function.call::<Value>((state, id, value)),
            None => function.call::<Value>((state, value)),
        }
        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
        guard.check_timeout()?;
        Ok(matches!(ret, Value::Boolean(true)))
    })();
    finish_callback(ext, ext_id, budget, wall_budget, call_res)
}

pub(super) fn apply_key_action_to_instance(
    ext: &mut ExtensionInstance,
    ext_id: &str,
    payload: serde_json::Value,
    (budget, wall_budget): (Duration, Duration),
) -> Result<(bool, Option<String>), LuauError> {
    if !matches!(ext.status, ExtensionStatus::Active) {
        return Ok((false, None));
    }
    let Some(lua) = ext.lua.as_ref() else {
        return Ok((false, None));
    };
    let call_res = (|| {
        let module: Table = lua
            .named_registry_value(MODULE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let state: Value = lua
            .named_registry_value(STATE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let Some(function) = module
            .get::<Option<Function>>("on_action")
            .map_err(|e| split_lua_error(&e, false))?
        else {
            return Ok((false, None));
        };
        let value = to_lua_value(lua, &payload).map_err(|e| split_lua_error(&e, false))?;
        let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget, wall_budget);
        let (ret, target) = function
            .call::<(Value, Value)>((state, "key", value))
            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
        guard.check_timeout()?;
        let reveal = match target {
            Value::String(key) => key.to_str().ok().map(|s| s.to_owned()),
            _ => None,
        };
        Ok((matches!(ret, Value::Boolean(true)), reveal))
    })();
    finish_callback(ext, ext_id, budget, wall_budget, call_res)
}

pub(super) struct IpcRequest<'a> {
    pub(super) target: &'a str,
    pub(super) action: &'a str,
    pub(super) args: Vec<serde_json::Value>,
}

impl IpcRequest<'_> {
    pub(super) fn invoke(
        self,
        lua: &Lua,
        tracker: &Arc<InterruptBudget>,
        budget: Duration,
        wall_budget: Duration,
    ) -> CallResult<serde_json::Value> {
        let Self {
            target,
            action,
            args,
        } = self;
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

        let guard = InterruptGuard::new(lua, tracker, budget, wall_budget);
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
        guard.check_timeout()?;

        if matches!(ret, Value::Nil) {
            Ok(serde_json::Value::Null)
        } else {
            let converted = lua
                .from_value(ret)
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout()?;
            Ok(converted)
        }
    }
}

pub(super) fn finish_callback<T>(
    ext: &mut ExtensionInstance,
    ext_id: &str,
    budget: Duration,
    wall_budget: Duration,
    call_res: CallResult<T>,
) -> Result<T, LuauError> {
    ext.dirty = true;
    ext.bar_cache.clear();
    match call_res {
        Ok(val) => Ok(val),
        Err((timed_out, message, traceback)) => {
            record_extension_error(ext, &message, &traceback);
            if timed_out {
                let effective = if message.contains("wall-clock") {
                    wall_budget
                } else {
                    budget
                };
                Err(LuauError::InterruptTimeout {
                    extension_id: ext_id.to_owned(),
                    budget_ms: effective.as_millis() as u64,
                })
            } else {
                Err(LuauError::ExtensionRuntime {
                    extension_id: ext_id.to_owned(),
                    message,
                    traceback,
                })
            }
        }
    }
}
