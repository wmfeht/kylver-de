// SPDX-License-Identifier: MIT

use super::*;

enum Update<'a> {
    Action(&'a str, serde_json::Value),
    Config(serde_json::Value),
}

impl ExtensionManager {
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
        self.apply_update(ext_id, Update::Action(action_id, payload))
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
        self.apply_update(ext_id, Update::Config(new_config))
    }

    fn apply_update(&mut self, ext_id: &str, update: Update<'_>) -> Result<(), LuauError> {
        let budget = self.interrupt_budget;
        let ext = self
            .extensions
            .get_mut(ext_id)
            .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;

        if !matches!(ext.status, ExtensionStatus::Active) {
            return Ok(());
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
            return Ok(());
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
                return Ok(());
            };
            let value = to_lua_value(lua, &payload).map_err(|e| split_lua_error(&e, false))?;
            let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
            match action {
                Some(id) => function.call::<()>((state, id, value)),
                None => function.call::<()>((state, value)),
            }
            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout()
        })();
        let res = finish_callback(ext, ext_id, budget, call_res);
        self.bump_state_revision();
        res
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

        let call_res = IpcRequest {
            target,
            action,
            args,
        }
        .invoke(lua, &ext.interrupt_budget, budget);
        let res = finish_callback(ext, &owner_id, budget, call_res);
        self.bump_state_revision();
        res
    }
}

struct IpcRequest<'a> {
    target: &'a str,
    action: &'a str,
    args: Vec<serde_json::Value>,
}

impl IpcRequest<'_> {
    fn invoke(
        self,
        lua: &Lua,
        tracker: &Arc<InterruptBudget>,
        budget: Duration,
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

        let guard = InterruptGuard::new(lua, tracker, budget);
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

fn finish_callback<T>(
    ext: &mut ExtensionInstance,
    ext_id: &str,
    budget: Duration,
    call_res: CallResult<T>,
) -> Result<T, LuauError> {
    ext.dirty = true;
    ext.bar_cache.clear();
    match call_res {
        Ok(val) => Ok(val),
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
    }
}
