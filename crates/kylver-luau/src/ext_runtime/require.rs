// SPDX-License-Identifier: MIT

use super::*;

const LOADED_MODULES_KEY: &str = "__kylver_ext_loaded_modules";
/// Registers a sandboxed `require(module_name)` that strictly resolves `.luau` files inside
/// `ext_root`.
pub(super) fn register_sandboxed_require(lua: &Lua, ext_root: &Path) -> mlua::Result<Function> {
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

fn is_traversal(normalized: &str) -> bool {
    normalized.starts_with('/')
        || normalized.starts_with('\\')
        || normalized.contains("..")
        || normalized.contains('\\')
}

fn relative_module_path(module_name: &str) -> mlua::Result<String> {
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
    if is_traversal(normalized) {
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

    validate_components(&rel_str, module_name)?;
    Ok(rel_str)
}

fn validate_components(rel_str: &str, module_name: &str) -> mlua::Result<()> {
    let rel_path = Path::new(rel_str);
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

    Ok(())
}

fn resolve_sandboxed_module_path(
    canonical_root: &Path,
    module_name: &str,
) -> mlua::Result<PathBuf> {
    let rel_str = relative_module_path(module_name)?;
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
