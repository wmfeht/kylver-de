// SPDX-License-Identifier: MIT

use super::*;

impl ExtensionManager {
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
        self.modal_hook(ext_id, "on_open", |hook| {
            let lua = hook.lua;
            let lua_args = to_lua_value(lua, &args).map_err(|e| split_lua_error(&e, false))?;
            let lua_ctx = to_lua_value(lua, ctx).map_err(|e| split_lua_error(&e, false))?;

            let guard = hook.guard();
            let ret = hook
                .function
                .call::<Value>((hook.state, lua_args, lua_ctx))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout()?;
            open_outcome(ret, &guard)
        })
    }

    /// Invokes a modal extension's optional `on_close(state, reason)` hook.
    pub fn on_modal_close(&mut self, ext_id: &str, reason: &str) {
        self.modal_hook(ext_id, "on_close", |hook| {
            let guard = hook.guard();
            hook.function
                .call::<()>((hook.state, reason))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout()
        });
    }

    /// Dispatches a keyboard event to a modal extension's optional
    /// `on_key(state, key_event) -> boolean?`.
    ///
    /// Returns `true` if the extension consumed the key event, `false` otherwise.
    pub fn on_modal_key(&mut self, ext_id: &str, key_event: serde_json::Value) -> bool {
        self.on_modal_key_with_reveal(ext_id, key_event).0
    }

    /// Dispatches `on_key` and returns the handled flag and optional element key to scroll
    /// into view. Returning `true, key` requests a reveal only for this keyboard event.
    pub fn on_modal_key_with_reveal(
        &mut self,
        ext_id: &str,
        key_event: serde_json::Value,
    ) -> (bool, Option<String>) {
        self.modal_hook(ext_id, "on_key", |hook| {
            let lua_event =
                to_lua_value(hook.lua, &key_event).map_err(|e| split_lua_error(&e, false))?;
            let guard = hook.guard();
            let (ret, target) = hook
                .function
                .call::<(Value, Value)>((hook.state, lua_event))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout()?;
            let reveal = match target {
                Value::String(key) => key.to_str().ok().map(|s| s.to_owned()),
                _ => None,
            };
            Ok((matches!(ret, Value::Boolean(true)), reveal))
        })
        .unwrap_or_default()
    }

    fn modal_hook<T: Default>(
        &mut self,
        ext_id: &str,
        name: &str,
        invoke: impl FnOnce(ModalHook<'_>) -> CallResult<T>,
    ) -> Option<T> {
        let budget = self.interrupt_budget;
        let ext = self.extensions.get_mut(ext_id)?;
        if !ext.manifest.has_kind(ExtensionKind::Modal) {
            return None;
        }

        if !matches!(ext.status, ExtensionStatus::Active) {
            return None;
        }
        let lua = ext.lua.as_ref()?;

        let call_res = (|| {
            let module: Table = lua
                .named_registry_value(MODULE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let state: Value = lua
                .named_registry_value(STATE_KEY)
                .map_err(|e| split_lua_error(&e, false))?;
            let Some(function) = module
                .get::<Option<Function>>(name)
                .map_err(|e| split_lua_error(&e, false))?
            else {
                return Ok(T::default());
            };
            invoke(ModalHook {
                lua,
                tracker: &ext.interrupt_budget,
                budget,
                function,
                state,
            })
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

    pub(super) fn validate_modal_command_uniqueness(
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
            check_collisions(manifest, &spec, other_id, &other_spec)?;
        }
        Ok(())
    }
}

struct ModalHook<'a> {
    lua: &'a Lua,
    tracker: &'a Arc<InterruptBudget>,
    budget: Duration,
    function: Function,
    state: Value,
}
impl<'a> ModalHook<'a> {
    fn guard(&self) -> InterruptGuard<'a> {
        InterruptGuard::new(self.lua, self.tracker, self.budget)
    }
}

fn open_outcome(ret: Value, guard: &InterruptGuard<'_>) -> CallResult<ModalOpenOutcome> {
    match ret {
        Value::Nil => Ok(ModalOpenOutcome::default()),
        Value::Boolean(allowed) => Ok(ModalOpenOutcome {
            cancel: !allowed,
            notify: None,
        }),
        Value::Table(t) => open_options(t, guard),
        other => Err((
            false,
            format!(
                "on_open() must return nil, boolean, or {{ cancel?, notify? }} table, got {}",
                other.type_name()
            ),
            String::new(),
        )),
    }
}

fn open_options(t: Table, guard: &InterruptGuard<'_>) -> CallResult<ModalOpenOutcome> {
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

fn check_collisions(
    manifest: &ExtensionManifest,
    spec: &ModalSpec,
    other_id: &str,
    other_spec: &ModalSpec,
) -> Result<(), LuauError> {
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
    Ok(())
}
