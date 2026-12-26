// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mlua::{Function, Lua, LuaSerdeExt, Table, Value};

use crate::error::LuauError;
use crate::ext_manifest::{ManifestSource, resolve_and_validate_settings};
use crate::sandbox::{create_sandboxed_vm, run_with_budget};
use crate::search_manifest::{NormalizedPredicate, SearchCapability, SearchProviderManifest};
use crate::search_plan::{
    SearchHostData, SearchQueryInput, SearchResponseOutput, SearchResultRowOutput,
    validate_and_bound_rows,
};

pub const DEFAULT_SEARCH_BUDGET: Duration = Duration::from_millis(20);
pub const SEARCH_VM_MEMORY_LIMIT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SEARCH_MANIFEST_BYTES: usize = 128 * 1024;
pub const MAX_SEARCH_SCRIPT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct SearchProviderPlugin {
    manifest: SearchProviderManifest,
    predicates: Vec<NormalizedPredicate>,
    source: ManifestSource,
    plugin_dir: PathBuf,
    script_source: String,
    budget: Duration,
}

impl SearchProviderPlugin {
    pub fn load_from_dir(dir: &Path, source: ManifestSource) -> Result<Self, LuauError> {
        Self::load_from_dir_with_budget(dir, source, DEFAULT_SEARCH_BUDGET)
    }

    pub fn load_from_dir_with_budget(
        dir: &Path,
        source: ManifestSource,
        budget: Duration,
    ) -> Result<Self, LuauError> {
        let manifest_raw = read_bounded_regular_file(
            dir,
            "manifest.toml",
            MAX_SEARCH_MANIFEST_BYTES,
            dir.to_string_lossy().as_ref(),
        )?;
        let manifest_path = dir.join("manifest.toml");
        let manifest = SearchProviderManifest::from_toml_str(&manifest_raw, &manifest_path)?;
        let predicates = manifest.normalized_predicates()?;
        let script_source =
            read_bounded_regular_file(dir, &manifest.entry, MAX_SEARCH_SCRIPT_BYTES, &manifest.id)?;
        Ok(Self {
            manifest,
            predicates,
            source,
            plugin_dir: dir.to_path_buf(),
            script_source,
            budget,
        })
    }

    #[must_use]
    pub const fn manifest(&self) -> &SearchProviderManifest {
        &self.manifest
    }

    #[must_use]
    pub fn predicates(&self) -> &[NormalizedPredicate] {
        &self.predicates
    }

    #[must_use]
    pub const fn source(&self) -> ManifestSource {
        self.source
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.plugin_dir
    }

    #[must_use]
    pub const fn budget(&self) -> Duration {
        self.budget
    }

    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    pub fn query(
        &self,
        req: &SearchQueryInput,
        host: Arc<dyn SearchHostData>,
    ) -> Result<SearchResponseOutput, LuauError> {
        let id = &self.manifest.id;
        let lua = self.prepare_vm(host)?;
        let req_with_settings = self.with_validated_settings(req);
        let value = run_with_budget(&lua, id, self.budget, || {
            let module: Table = lua.load(&self.script_source).set_name(id).eval()?;
            let query_fn: Function = module.get("query")?;
            let req_val = lua.to_value(&req_with_settings)?;
            query_fn.call::<Value>(req_val)
        })?;
        self.decode_response(&lua, value, req.limit)
    }

    pub fn check_dynamic_match(
        &self,
        req: &SearchQueryInput,
        host: Arc<dyn SearchHostData>,
    ) -> Result<Option<String>, LuauError> {
        let id = &self.manifest.id;
        let lua = self.prepare_vm(host)?;
        let req_with_settings = self.with_validated_settings(req);
        run_with_budget(&lua, id, self.budget, || {
            let module: Table = lua.load(&self.script_source).set_name(id).eval()?;
            let Some(matches_fn) = module.get::<Option<Function>>("matches")? else {
                return Ok(None);
            };
            let req_val = lua.to_value(&req_with_settings)?;
            let val: Value = matches_fn.call(req_val)?;
            match val {
                Value::Nil | Value::Boolean(false) => Ok(None),
                Value::String(s) => Ok(Some(s.to_str()?.to_owned())),
                _ => Ok(None),
            }
        })
    }

    fn prepare_vm(&self, host: Arc<dyn SearchHostData>) -> Result<Lua, LuauError> {
        let id = &self.manifest.id;
        let lua = create_sandboxed_vm(id)?;
        let _ = lua.set_memory_limit(SEARCH_VM_MEMORY_LIMIT_BYTES);
        register_search_api(&lua, &self.manifest, host).map_err(|source| LuauError::Runtime {
            plugin_id: id.clone(),
            source,
        })?;
        Ok(lua)
    }

    fn with_validated_settings(&self, req: &SearchQueryInput) -> SearchQueryInput {
        let settings = resolve_and_validate_settings(
            &self.manifest.defaults,
            &self.manifest.settings_schema,
            &req.settings,
        );
        let mut next = req.clone();
        next.settings = settings;
        next
    }

    fn decode_response(
        &self,
        lua: &Lua,
        value: Value,
        limit: usize,
    ) -> Result<SearchResponseOutput, LuauError> {
        let id = &self.manifest.id;
        let Value::Table(table) = value else {
            return Err(LuauError::InvalidOutput {
                plugin_id: id.clone(),
                message: "query() must return a table or array of rows".to_owned(),
            });
        };
        let (raw_rows, dynamic_predicate) =
            if table
                .contains_key("rows")
                .map_err(|source| LuauError::Runtime {
                    plugin_id: id.clone(),
                    source,
                })?
            {
                let rows_val: Value = table.get("rows").map_err(|source| LuauError::Runtime {
                    plugin_id: id.clone(),
                    source,
                })?;
                let rows: Vec<SearchResultRowOutput> =
                    lua.from_value(rows_val)
                        .map_err(|source| LuauError::InvalidOutput {
                            plugin_id: id.clone(),
                            message: format!("invalid 'rows' field: {source}"),
                        })?;
                let dyn_pred: Option<String> =
                    table
                        .get("dynamic_predicate")
                        .map_err(|source| LuauError::InvalidOutput {
                            plugin_id: id.clone(),
                            message: format!("invalid 'dynamic_predicate' field: {source}"),
                        })?;
                (rows, dyn_pred)
            } else {
                let rows: Vec<SearchResultRowOutput> = lua
                    .from_value(Value::Table(table))
                    .map_err(|source| LuauError::InvalidOutput {
                        plugin_id: id.clone(),
                        message: format!("invalid row array: {source}"),
                    })?;
                (rows, None)
            };
        let rows = validate_and_bound_rows(id, raw_rows, limit).map_err(|message| {
            LuauError::InvalidOutput {
                plugin_id: id.clone(),
                message,
            }
        })?;
        Ok(SearchResponseOutput {
            rows,
            dynamic_predicate,
        })
    }
}

fn register_search_api(
    lua: &Lua,
    manifest: &SearchProviderManifest,
    host: Arc<dyn SearchHostData>,
) -> mlua::Result<()> {
    let search = lua.create_table()?;
    register_pure_helpers(lua, &search, &host)?;
    register_data_helpers(lua, &search, manifest, &host)?;
    let kylver = lua.create_table()?;
    kylver.set("search", search)?;
    lua.globals().set("kylver", kylver)?;
    Ok(())
}

fn register_pure_helpers(
    lua: &Lua,
    search: &Table,
    host: &Arc<dyn SearchHostData>,
) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "fzf_score",
        lua.create_function(move |lua, (query, text): (String, String)| {
            match h.fzf_score(&query, &text) {
                Some(hit) => lua.to_value(&hit),
                None => Ok(Value::Nil),
            }
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "normalize_phrase",
        lua.create_function(move |_, value: String| Ok(h.normalize_phrase(&value)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "searchable_token",
        lua.create_function(move |_, value: String| Ok(h.searchable_token(&value)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "relative_time",
        lua.create_function(move |_, (ts, now): (i64, u64)| Ok(h.relative_time(ts, now)))?,
    )?;
    Ok(())
}

fn register_data_helpers(
    lua: &Lua,
    search: &Table,
    manifest: &SearchProviderManifest,
    host: &Arc<dyn SearchHostData>,
) -> mlua::Result<()> {
    if manifest.has_capability(SearchCapability::Apps) {
        register_apps_api(lua, search, host)?;
    }
    if manifest.has_capability(SearchCapability::Menu) {
        let h = Arc::clone(host);
        search.set(
            "menu_items",
            lua.create_function(move |lua, scope: String| lua.to_value(&h.menu_items(&scope)))?,
        )?;
    }
    if manifest.has_capability(SearchCapability::Windows) {
        let h = Arc::clone(host);
        search.set(
            "windows",
            lua.create_function(move |lua, ()| lua.to_value(&h.windows()))?,
        )?;
    }
    if manifest.has_capability(SearchCapability::RecentFiles) {
        let h = Arc::clone(host);
        search.set(
            "recent_files",
            lua.create_function(move |lua, ()| lua.to_value(&h.recent_files()))?,
        )?;
    }
    if manifest.has_capability(SearchCapability::Files) {
        let h = Arc::clone(host);
        search.set(
            "search_files",
            lua.create_function(move |lua, (query, limit): (String, usize)| {
                lua.to_value(&h.search_files(&query, limit.min(64)))
            })?,
        )?;
    }
    if manifest.has_capability(SearchCapability::Calculator) {
        register_calc_api(lua, search, host)?;
    }
    if manifest.has_capability(SearchCapability::CommandRunner) {
        register_command_api(lua, search, host)?;
    }
    Ok(())
}

fn register_apps_api(
    lua: &Lua,
    search: &Table,
    host: &Arc<dyn SearchHostData>,
) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "apps",
        lua.create_function(move |lua, ()| lua.to_value(&h.apps()))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "frecency_boost",
        lua.create_function(move |_, (app_id, now): (String, u64)| {
            Ok(h.frecency_boost(&app_id, now))
        })?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "last_launched",
        lua.create_function(move |_, app_id: String| Ok(h.last_launched(&app_id)))?,
    )?;
    Ok(())
}

fn register_calc_api(
    lua: &Lua,
    search: &Table,
    host: &Arc<dyn SearchHostData>,
) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "is_calc_expression",
        lua.create_function(move |_, query: String| Ok(h.is_calc_expression(&query)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "eval_calc",
        lua.create_function(move |lua, query: String| match h.eval_calc(&query) {
            Some(out) => lua.to_value(&out),
            None => Ok(Value::Nil),
        })?,
    )?;
    Ok(())
}

fn register_command_api(
    lua: &Lua,
    search: &Table,
    host: &Arc<dyn SearchHostData>,
) -> mlua::Result<()> {
    let h = Arc::clone(host);
    search.set(
        "parse_command",
        lua.create_function(move |_, query: String| Ok(h.parse_command(&query)))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "command_history",
        lua.create_function(move |lua, ()| lua.to_value(&h.command_history()))?,
    )?;
    let h = Arc::clone(host);
    search.set(
        "path_executables",
        lua.create_function(move |lua, (prefix, limit): (String, usize)| {
            lua.to_value(&h.path_executables(&prefix, limit.min(64)))
        })?,
    )?;
    Ok(())
}

pub fn discover_search_plugins_with_sources(
    dirs: &[(PathBuf, ManifestSource)],
) -> (
    BTreeMap<String, SearchProviderPlugin>,
    Vec<(PathBuf, LuauError)>,
) {
    let mut loaded: BTreeMap<String, SearchProviderPlugin> = BTreeMap::new();
    let mut errors = Vec::new();
    for (dir, source) in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("manifest.toml").is_file())
            .collect();
        subdirs.sort();
        for plugin_dir in subdirs {
            match SearchProviderPlugin::load_from_dir(&plugin_dir, *source) {
                Ok(plugin) => {
                    loaded.insert(plugin.manifest().id.clone(), plugin);
                }
                Err(err) => {
                    errors.push((plugin_dir, err));
                }
            }
        }
    }
    (loaded, errors)
}

fn read_bounded_regular_file(
    root: &Path,
    rel_path: &str,
    max_bytes: usize,
    id: &str,
) -> Result<String, LuauError> {
    let rel = Path::new(rel_path);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(LuauError::InvalidManifest {
            id: id.to_owned(),
            message: format!("path '{rel_path}' escapes plugin directory"),
        });
    }
    let full = root.join(rel);
    let meta = std::fs::symlink_metadata(&full).map_err(|source| LuauError::Io {
        path: full.clone(),
        source,
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(LuauError::InvalidManifest {
            id: id.to_owned(),
            message: format!("'{rel_path}' must be a regular non-symlink file"),
        });
    }
    if meta.len() > max_bytes as u64 {
        return Err(LuauError::InvalidManifest {
            id: id.to_owned(),
            message: format!("'{rel_path}' exceeds maximum size of {max_bytes} bytes"),
        });
    }
    let mut file = File::open(&full).map_err(|source| LuauError::Io {
        path: full.clone(),
        source,
    })?;
    let mut buf = String::new();
    let take_limit = (max_bytes as u64).saturating_add(1);
    file.by_ref()
        .take(take_limit)
        .read_to_string(&mut buf)
        .map_err(|source| LuauError::Io {
            path: full.clone(),
            source,
        })?;
    if buf.len() > max_bytes {
        return Err(LuauError::InvalidManifest {
            id: id.to_owned(),
            message: format!("'{rel_path}' exceeds maximum size of {max_bytes} bytes"),
        });
    }
    Ok(buf)
}
