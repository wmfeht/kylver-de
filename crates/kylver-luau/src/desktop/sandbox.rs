// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use mlua::{ChunkMode, Compiler, Function, Lua, MultiValue, Table, Value, VmState};

use crate::error::LuauError;
use crate::ext_manifest::{read_bounded, relative_utf8_path, verify_contained_symlink};

use super::sandbox_api::build_desktop_api;
use super::value::{
    DesktopValue, MAX_MESSAGE_BYTES, MAX_MODEL_BYTES, decode_luau_value, encode_frozen_luau,
};

pub const DESKTOP_VM_MEMORY_LIMIT_BYTES: usize = 8 * 1024 * 1024;
pub const DESKTOP_INIT_BUDGET: Duration = Duration::from_millis(20);
pub const DESKTOP_TURN_BUDGET: Duration = Duration::from_millis(4);
pub const MAX_DESKTOP_SCRIPT_BYTES: usize = 256 * 1024;
pub const MAX_TOTAL_PACKAGE_SCRIPT_BYTES: usize = 1024 * 1024;

const ALLOWED_GLOBAL_FUNCS: &[&str] = &[
    "ipairs", "pairs", "next", "select", "tonumber", "tostring", "type", "typeof", "pcall",
    "xpcall", "assert", "error", "unpack",
];

const ALLOWED_STDLIB_TABLES: &[&str] = &["string", "table", "utf8", "bit32"];
const FORBIDDEN_MATH_KEYS: &[&str] = &["random", "randomseed"];

#[derive(Debug, Clone)]
pub struct DesktopModuleBundle {
    plugin_id: String,
    package_root: PathBuf,
    entry_key: String,
    bytecode: Arc<BTreeMap<String, Vec<u8>>>,
}

impl DesktopModuleBundle {
    pub fn compile_from_dir(
        plugin_id: &str,
        package_root: &Path,
        entry: &str,
    ) -> Result<Self, LuauError> {
        let canonical_root = fs::canonicalize(package_root).map_err(|source| LuauError::Io {
            path: package_root.to_path_buf(),
            source,
        })?;
        let entry_key = normalize_module_rel_path(plugin_id, entry)?;
        let entry_path = resolve_contained_file(plugin_id, &canonical_root, &entry_key)?;
        if !entry_path.is_file() {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("desktop entry script is missing: '{entry}'"),
            });
        }
        let mut bytecode = BTreeMap::new();
        compile_dir_recursive(plugin_id, &canonical_root, &canonical_root, &mut bytecode)?;
        if !bytecode.contains_key(&entry_key) {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("desktop entry script was not compiled: '{entry}'"),
            });
        }
        Ok(Self {
            plugin_id: plugin_id.to_owned(),
            package_root: canonical_root,
            entry_key,
            bytecode: Arc::new(bytecode),
        })
    }

    pub fn compile_from_source(plugin_id: &str, source: &str) -> Result<Self, LuauError> {
        let mut bytecode = BTreeMap::new();
        let bytes = compile_luau_source(plugin_id, "init.luau", source)?;
        bytecode.insert("init.luau".to_owned(), bytes);
        Ok(Self {
            plugin_id: plugin_id.to_owned(),
            package_root: PathBuf::new(),
            entry_key: "init.luau".to_owned(),
            bytecode: Arc::new(bytecode),
        })
    }

    #[must_use]
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    #[must_use]
    pub fn package_root(&self) -> &Path {
        &self.package_root
    }

    pub fn eval_init(
        &self,
        ctx: &DesktopValue,
    ) -> Result<(DesktopValue, Vec<DesktopValue>), LuauError> {
        self.run_in_fresh_vm(DESKTOP_INIT_BUDGET, |lua, module| {
            let init_fn = required_fn(&self.plugin_id, module, "init")?;
            let ret: MultiValue = init_fn.call(encode_frozen_luau(lua, ctx)?)?;
            decode_model_and_effects(&self.plugin_id, ret)
        })
    }

    pub fn eval_update(
        &self,
        model: &DesktopValue,
        msg: &DesktopValue,
        ctx: &DesktopValue,
    ) -> Result<(DesktopValue, Vec<DesktopValue>), LuauError> {
        self.run_in_fresh_vm(DESKTOP_TURN_BUDGET, |lua, module| {
            let update_fn = required_fn(&self.plugin_id, module, "update")?;
            let args = (
                encode_frozen_luau(lua, model)?,
                encode_frozen_luau(lua, msg)?,
                encode_frozen_luau(lua, ctx)?,
            );
            let ret: MultiValue = update_fn.call(args)?;
            decode_model_and_effects(&self.plugin_id, ret)
        })
    }

    pub fn eval_subscriptions(
        &self,
        model: &DesktopValue,
        ctx: &DesktopValue,
    ) -> Result<DesktopValue, LuauError> {
        self.run_in_fresh_vm(DESKTOP_TURN_BUDGET, |lua, module| {
            let sub_fn = required_fn(&self.plugin_id, module, "subscriptions")?;
            let ret: Value = sub_fn.call((
                encode_frozen_luau(lua, model)?,
                encode_frozen_luau(lua, ctx)?,
            ))?;
            decode_luau_value(ret, MAX_MESSAGE_BYTES, "subscriptions")
                .map_err(|err| mlua::Error::RuntimeError(err.to_string()))
        })
    }

    pub fn eval_view(
        &self,
        model: &DesktopValue,
        ctx: &DesktopValue,
    ) -> Result<DesktopValue, LuauError> {
        self.run_in_fresh_vm(DESKTOP_TURN_BUDGET, |lua, module| {
            let view_fn = required_fn(&self.plugin_id, module, "view")?;
            let ret: Value = view_fn.call((
                encode_frozen_luau(lua, model)?,
                encode_frozen_luau(lua, ctx)?,
            ))?;
            decode_luau_value(ret, MAX_MODEL_BYTES, "view")
                .map_err(|err| mlua::Error::RuntimeError(err.to_string()))
        })
    }

    pub fn run_raw_with_ctx<F, T>(&self, budget: Duration, f: F) -> Result<T, LuauError>
    where
        F: FnOnce(&Lua, &Table) -> mlua::Result<T>,
    {
        self.run_in_fresh_vm(budget, f)
    }

    fn run_in_fresh_vm<T>(
        &self,
        budget: Duration,
        f: impl FnOnce(&Lua, &Table) -> mlua::Result<T>,
    ) -> Result<T, LuauError> {
        let lua = Lua::new();
        let _ = lua.set_memory_limit(DESKTOP_VM_MEMORY_LIMIT_BYTES);
        let timed_out = install_deadline_interrupt(&lua, budget);
        let result = self.eval_entry_and_run(&lua, f);
        lua.remove_interrupt();
        map_vm_result(
            &self.plugin_id,
            budget,
            timed_out.load(Ordering::Relaxed),
            result,
        )
    }

    fn eval_entry_and_run<T>(
        &self,
        lua: &Lua,
        f: impl FnOnce(&Lua, &Table) -> mlua::Result<T>,
    ) -> mlua::Result<T> {
        let env = build_sandbox_env(lua, &self.plugin_id, Arc::clone(&self.bytecode))?;
        let entry_bytes = self
            .bytecode
            .get(&self.entry_key)
            .ok_or_else(|| mlua::Error::RuntimeError("missing entry bytecode".to_owned()))?;
        let module: Table = lua
            .load(entry_bytes.as_slice())
            .set_mode(ChunkMode::Binary)
            .set_name(&self.entry_key)
            .set_environment(env)
            .eval()?;
        f(lua, &module)
    }
}

fn install_deadline_interrupt(lua: &Lua, budget: Duration) -> Arc<AtomicBool> {
    let timed_out = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&timed_out);
    let deadline = Instant::now() + budget;
    let budget_ms = budget.as_millis() as u64;
    lua.set_interrupt(move |_| {
        if Instant::now() >= deadline {
            flag.store(true, Ordering::Relaxed);
            return Err(mlua::Error::RuntimeError(format!(
                "desktop widget exceeded interrupt budget ({budget_ms}ms)"
            )));
        }
        Ok(VmState::Continue)
    });
    timed_out
}

fn map_vm_result<T>(
    plugin_id: &str,
    budget: Duration,
    timed_out: bool,
    result: mlua::Result<T>,
) -> Result<T, LuauError> {
    // Check timeout before Ok so pcall-caught interrupts cannot bypass the deadline.
    if timed_out {
        return Err(LuauError::InterruptTimeout {
            extension_id: plugin_id.to_owned(),
            budget_ms: budget.as_millis() as u64,
        });
    }
    result.map_err(|source| LuauError::Runtime {
        plugin_id: plugin_id.to_owned(),
        source,
    })
}

fn build_sandbox_env(
    lua: &Lua,
    plugin_id: &str,
    bytecode: Arc<BTreeMap<String, Vec<u8>>>,
) -> mlua::Result<Table> {
    let env = lua.create_table()?;
    install_stdlib(lua, &env)?;
    env.set("desktop", build_desktop_api(lua)?)?;
    env.set("require", build_require_fn(lua, plugin_id, &env, bytecode)?)?;
    Ok(env)
}

fn install_stdlib(lua: &Lua, env: &Table) -> mlua::Result<()> {
    let globals = lua.globals();
    for &name in ALLOWED_GLOBAL_FUNCS {
        let val: Value = globals.get(name)?;
        if !val.is_nil() {
            env.set(name, val)?;
        }
    }
    for &lib_name in ALLOWED_STDLIB_TABLES {
        install_frozen_lib(lua, (env, &globals), lib_name, &[])?;
    }
    install_frozen_lib(lua, (env, &globals), "math", FORBIDDEN_MATH_KEYS)
}

fn install_frozen_lib(
    lua: &Lua,
    tables: (&Table, &Table),
    lib_name: &str,
    excluded: &[&str],
) -> mlua::Result<()> {
    let (env, globals) = tables;
    if let Ok(lib) = globals.get::<Table>(lib_name) {
        env.set(lib_name, shallow_copy_frozen(lua, &lib, excluded)?)?;
    }
    Ok(())
}

struct RequireEnv {
    plugin_name: String,
    cache: Table,
    loading: Arc<Mutex<HashSet<String>>>,
    env: Table,
    bytecode: Arc<BTreeMap<String, Vec<u8>>>,
}

fn build_require_fn(
    lua: &Lua,
    plugin_id: &str,
    env: &Table,
    bytecode: Arc<BTreeMap<String, Vec<u8>>>,
) -> mlua::Result<Function> {
    let req_env = RequireEnv {
        plugin_name: plugin_id.to_owned(),
        cache: lua.create_table()?,
        loading: Arc::new(Mutex::new(HashSet::new())),
        env: env.clone(),
        bytecode,
    };
    lua.create_function(move |lua, raw_name: String| load_cached_module(lua, &req_env, &raw_name))
}

fn load_cached_module(lua: &Lua, req: &RequireEnv, raw_name: &str) -> mlua::Result<Value> {
    let key = resolve_require_key(raw_name, &req.bytecode).map_err(mlua::Error::RuntimeError)?;
    let cached: Value = req.cache.get(key.as_str())?;
    if !cached.is_nil() {
        return Ok(cached);
    }
    mark_loading(&req.loading, &req.plugin_name, raw_name, &key)?;
    let bytes = req
        .bytecode
        .get(&key)
        .ok_or_else(|| mlua::Error::RuntimeError(format!("module not found: '{raw_name}'")))?;
    let eval_res: mlua::Result<Value> = lua
        .load(bytes.as_slice())
        .set_mode(ChunkMode::Binary)
        .set_name(&key)
        .set_environment(req.env.clone())
        .eval();
    unmark_loading(&req.loading, &key);
    let value = eval_res?;
    let stored = if value.is_nil() {
        Value::Boolean(true)
    } else {
        value
    };
    req.cache.set(key.as_str(), stored.clone())?;
    Ok(stored)
}

fn mark_loading(
    loading: &Mutex<HashSet<String>>,
    plugin_name: &str,
    raw_name: &str,
    key: &str,
) -> mlua::Result<()> {
    let mut active = loading
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !active.insert(key.to_owned()) {
        return Err(mlua::Error::RuntimeError(format!(
            "cyclic require detected in '{plugin_name}': '{raw_name}'"
        )));
    }
    Ok(())
}

fn unmark_loading(loading: &Mutex<HashSet<String>>, key: &str) {
    let mut active = loading
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    active.remove(key);
}

fn is_excluded_key(key: &Value, excluded: &[&str]) -> bool {
    let Value::String(s) = key else {
        return false;
    };
    s.to_str()
        .is_ok_and(|name| excluded.contains(&name.as_ref()))
}

fn shallow_copy_frozen(lua: &Lua, src: &Table, excluded: &[&str]) -> mlua::Result<Table> {
    let dst = lua.create_table()?;
    for pair in src.pairs::<Value, Value>() {
        let (k, v) = pair?;
        if !is_excluded_key(&k, excluded) {
            dst.set(k, v)?;
        }
    }
    dst.set_readonly(true);
    Ok(dst)
}

fn required_fn(plugin_id: &str, module: &Table, name: &str) -> mlua::Result<Function> {
    module.get::<Function>(name).map_err(|_| {
        mlua::Error::RuntimeError(format!(
            "desktop widget '{plugin_id}' must export function '{name}'"
        ))
    })
}

fn decode_model_and_effects(
    plugin_id: &str,
    mut ret: MultiValue,
) -> mlua::Result<(DesktopValue, Vec<DesktopValue>)> {
    let model_val = ret.pop_front().ok_or_else(|| {
        mlua::Error::RuntimeError(format!(
            "desktop widget '{plugin_id}' did not return a model"
        ))
    })?;
    let model = decode_luau_value(model_val, MAX_MODEL_BYTES, "model")
        .map_err(|err| mlua::Error::RuntimeError(err.to_string()))?;
    let effects = decode_effects_value(ret.pop_front().unwrap_or(Value::Nil))?;
    Ok((model, effects))
}

fn decode_effects_value(value: Value) -> mlua::Result<Vec<DesktopValue>> {
    if value.is_nil() {
        return Ok(Vec::new());
    }
    let decoded = decode_luau_value(value, MAX_MESSAGE_BYTES, "effects")
        .map_err(|err| mlua::Error::RuntimeError(err.to_string()))?;
    match decoded {
        DesktopValue::Array(items) => Ok(items),
        DesktopValue::Record(map) if map.is_empty() => Ok(Vec::new()),
        _ => Err(mlua::Error::RuntimeError(
            "effects return value must be an array".to_owned(),
        )),
    }
}

fn is_invalid_require_raw(raw: &str) -> bool {
    raw.is_empty() || raw.contains('\0') || raw.starts_with('/') || raw.contains('\\')
}

fn escapes_root(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn resolve_require_key(raw: &str, bytecode: &BTreeMap<String, Vec<u8>>) -> Result<String, String> {
    if is_invalid_require_raw(raw) {
        return Err(format!("invalid require path: '{raw}'"));
    }
    let normalized = raw.strip_prefix("./").unwrap_or(raw);
    if escapes_root(Path::new(normalized)) {
        return Err(format!("require path escapes package root: '{raw}'"));
    }
    let candidates = if normalized.ends_with(".luau") {
        vec![normalized.to_owned()]
    } else {
        vec![
            format!("{normalized}.luau"),
            format!("{normalized}/init.luau"),
        ]
    };
    candidates
        .into_iter()
        .find(|cand| bytecode.contains_key(cand))
        .ok_or_else(|| format!("local module not found under package root: '{raw}'"))
}

fn compile_dir_recursive(
    plugin_id: &str,
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), LuauError> {
    let entries = fs::read_dir(dir).map_err(|source| LuauError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let path = entry
            .map_err(|source| LuauError::Io {
                path: dir.to_path_buf(),
                source,
            })?
            .path();
        compile_dir_entry(plugin_id, root, &path, out)?;
    }
    Ok(())
}

fn compile_dir_entry(
    plugin_id: &str,
    root: &Path,
    path: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), LuauError> {
    let meta = fs::symlink_metadata(path).map_err(|source| LuauError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta.file_type().is_symlink() {
        let resolved = verify_contained_symlink(root, path)?;
        if !resolved.is_file() {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("symlinks must target regular files: {}", path.display()),
            });
        }
        return maybe_compile_file(plugin_id, root, path, out);
    }
    if meta.is_dir() {
        return compile_dir_recursive(plugin_id, root, path, out);
    }
    if meta.is_file() {
        return maybe_compile_file(plugin_id, root, path, out);
    }
    Ok(())
}

fn maybe_compile_file(
    plugin_id: &str,
    root: &Path,
    path: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), LuauError> {
    let is_luau = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("luau"));
    if !is_luau {
        return Ok(());
    }
    let key = relative_utf8_path(root, path)?;
    let raw = read_bounded(root, path, MAX_DESKTOP_SCRIPT_BYTES as u64)?;
    let source = std::str::from_utf8(&raw).map_err(|_| LuauError::InvalidManifest {
        id: plugin_id.to_owned(),
        message: format!("script '{key}' must be valid UTF-8"),
    })?;
    let compiled = compile_luau_source(plugin_id, &key, source)?;
    let used_bytes: usize = out.values().map(Vec::len).sum();
    if used_bytes.saturating_add(compiled.len()) > MAX_TOTAL_PACKAGE_SCRIPT_BYTES {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!(
                "package bytecode exceeds maximum size ({MAX_TOTAL_PACKAGE_SCRIPT_BYTES} bytes)"
            ),
        });
    }
    out.insert(key, compiled);
    Ok(())
}

fn compile_luau_source(plugin_id: &str, name: &str, source: &str) -> Result<Vec<u8>, LuauError> {
    if source.len() > MAX_DESKTOP_SCRIPT_BYTES {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!(
                "script '{name}' exceeds maximum size ({MAX_DESKTOP_SCRIPT_BYTES} bytes)"
            ),
        });
    }
    Compiler::default()
        .compile(source)
        .map_err(|source| LuauError::Runtime {
            plugin_id: plugin_id.to_owned(),
            source,
        })
}

fn normalize_module_rel_path(plugin_id: &str, rel: &str) -> Result<String, LuauError> {
    if rel.trim().is_empty() || rel.contains('\0') {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!("invalid module path: '{rel}'"),
        });
    }
    let path = Path::new(rel);
    if path.is_absolute() || escapes_root(path) {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!("module path escapes package root: '{rel}'"),
        });
    }
    let mut parts = Vec::new();
    for c in path.components() {
        let s = c
            .as_os_str()
            .to_str()
            .ok_or_else(|| LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("non-UTF-8 module path: '{rel}'"),
            })?;
        parts.push(s);
    }
    Ok(parts.join("/"))
}

fn resolve_contained_file(
    plugin_id: &str,
    canonical_root: &Path,
    rel: &str,
) -> Result<PathBuf, LuauError> {
    let resolved =
        fs::canonicalize(canonical_root.join(rel)).map_err(|_| LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!("entry script not found or unreadable: '{rel}'"),
        })?;
    if !resolved.starts_with(canonical_root) {
        return Err(LuauError::InvalidManifest {
            id: plugin_id.to_owned(),
            message: format!("entry script escapes package root: '{rel}'"),
        });
    }
    Ok(resolved)
}
