// SPDX-License-Identifier: MIT

use super::require::register_sandboxed_require;
use super::*;
use crate::ext_api::{ShellMetadata, ShellRuntimeHandles};

impl ExtensionManager {
    pub(super) fn instantiate_extension(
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
        let init_res = self.initialize_vm(&lua, &instance);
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

    fn initialize_vm(&self, lua: &Lua, ext: &ExtensionInstance) -> CallResult<()> {
        let manifest = &ext.manifest;
        let dir = &ext.dir;
        let interrupt_budget = &ext.interrupt_budget;
        let _globals = self.install_sandbox(lua, ext)?;
        let script = read_entry(dir, manifest)?;
        let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
        let guard = InterruptGuard::new(
            lua,
            interrupt_budget,
            self.interrupt_budget,
            self.wall_budget,
        );
        let eval_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lua.load(&script).set_name(&chunk_name).eval::<Value>()
        }));
        let module_val: Value = match eval_res {
            Ok(Ok(val)) => val,
            Ok(Err(e)) => return Err(split_lua_error(&e, guard.was_timed_out())),
            Err(payload) => {
                return Err((
                    false,
                    format!(
                        "extension panicked during load: {}",
                        panic_message(payload.as_ref())
                    ),
                    String::new(),
                ));
            }
        };
        guard.check_timeout()?;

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

        self.initialize_state(ext, &module, &guard)
    }

    fn install_sandbox(&self, lua: &Lua, ext: &ExtensionInstance) -> CallResult<Table> {
        let manifest = &ext.manifest;
        let ui_table = register_ui_module(lua).map_err(|e| split_lua_error(&e, false))?;
        let shell_table = register_shell_module_with_runtime(
            lua,
            ShellMetadata {
                ext_id: &manifest.id,
                capabilities: &manifest.capabilities,
                defaults: &manifest.defaults,
            },
            ShellRuntimeHandles {
                host: self.host.clone(),
                bindings: ext.bindings.clone(),
                interrupt_budget: Arc::clone(&ext.interrupt_budget),
                local_timers: Arc::clone(&self.local_timers),
            },
        )
        .map_err(|e| split_lua_error(&e, false))?;
        let require_fn =
            register_sandboxed_require(lua, &ext.dir).map_err(|e| split_lua_error(&e, false))?;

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
        Ok(globals)
    }

    fn initialize_state(
        &self,
        ext: &ExtensionInstance,
        module: &Table,
        guard: &InterruptGuard<'_>,
    ) -> CallResult<()> {
        let lua = guard.lua;
        let manifest = &ext.manifest;
        let dir = &ext.dir;
        let interrupt_budget = &ext.interrupt_budget;
        // Merge manifest defaults with host config overrides.
        let host_cfg = {
            let _pause = interrupt_budget.pause();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.host.config_get(&manifest.id)
            }))
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()))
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
                to_lua_value(lua, &merged_cfg)
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?,
            )
            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;

        let state = if let Some(init_fn) = module
            .get::<Option<Function>>("init")
            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
        {
            let call_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                init_fn.call::<Value>(init_ctx)
            }));
            let res = match call_res {
                Ok(Ok(val)) => val,
                Ok(Err(e)) => return Err(split_lua_error(&e, guard.was_timed_out())),
                Err(payload) => {
                    return Err((
                        false,
                        format!(
                            "extension panicked during init(): {}",
                            panic_message(payload.as_ref())
                        ),
                        String::new(),
                    ));
                }
            };
            guard.check_timeout()?;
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

        // Reclaim temporary tables and strings created during module load and init().
        let _ = lua.gc_collect();

        Ok(())
    }
}

fn read_entry(dir: &Path, manifest: &ExtensionManifest) -> CallResult<String> {
    let canonical_root = std::fs::canonicalize(dir).map_err(|io_err| {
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
    Ok(script)
}
