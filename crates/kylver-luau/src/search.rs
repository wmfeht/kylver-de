// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use mlua::{Function, Lua, LuaSerdeExt, RegistryKey, Table, Value};

use crate::error::LuauError;
use crate::ext_manifest::{ManifestSource, resolve_and_validate_settings};
use crate::sandbox::{create_sandboxed_vm, run_with_budget};
use crate::search_host_api::{HostSlot, HostSlotGuard, register_search_api};
use crate::search_manifest::{NormalizedPredicate, SearchProviderManifest};
use crate::search_plan::{
    SearchHostData, SearchQueryInput, SearchResponseOutput, SearchResultRowOutput,
    validate_and_bound_rows,
};

pub const DEFAULT_SEARCH_BUDGET: Duration = Duration::from_millis(20);
pub const SEARCH_VM_MEMORY_LIMIT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SEARCH_MANIFEST_BYTES: usize = 128 * 1024;
pub const MAX_SEARCH_SCRIPT_BYTES: usize = 256 * 1024;

const MATCHES_NO: u8 = 0;
const MATCHES_YES: u8 = 1;
const MATCHES_UNKNOWN: u8 = 2;

struct CachedSearchVm {
    lua: Lua,
    host_slot: HostSlot,
    query_key: RegistryKey,
    matches_key: Option<RegistryKey>,
}

#[derive(Clone)]
pub struct SearchProviderPlugin {
    manifest: SearchProviderManifest,
    predicates: Vec<NormalizedPredicate>,
    source: ManifestSource,
    plugin_dir: PathBuf,
    script_source: String,
    budget: Duration,
    has_matches_fn: Arc<AtomicU8>,
    cached_vm: Arc<Mutex<Option<CachedSearchVm>>>,
}

impl std::fmt::Debug for SearchProviderPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchProviderPlugin")
            .field("id", &self.manifest.id)
            .field("source", &self.source)
            .field("plugin_dir", &self.plugin_dir)
            .field("budget", &self.budget)
            .finish()
    }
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
            has_matches_fn: Arc::new(AtomicU8::new(MATCHES_UNKNOWN)),
            cached_vm: Arc::new(Mutex::new(None)),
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

    #[must_use]
    pub fn has_matches_fn(&self) -> Option<bool> {
        match self.has_matches_fn.load(Ordering::Acquire) {
            MATCHES_NO => Some(false),
            MATCHES_YES => Some(true),
            _ => None,
        }
    }

    pub fn query(
        &self,
        req: &SearchQueryInput,
        host: Arc<dyn SearchHostData>,
    ) -> Result<SearchResponseOutput, LuauError> {
        let req_with_settings = self.with_validated_settings(req);
        let mut guard = self
            .cached_vm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.with_cached_vm(&mut guard, host, |vm| {
            let value = run_with_budget(&vm.lua, &self.manifest.id, self.budget, || {
                let query_fn: Function = vm.lua.registry_value(&vm.query_key)?;
                let req_val = vm.lua.to_value(&req_with_settings)?;
                query_fn.call::<Value>(req_val)
            })?;
            self.decode_response(&vm.lua, value, req.limit)
        });
        if result.is_err() {
            *guard = None;
        }
        result
    }

    pub fn check_dynamic_match(
        &self,
        req: &SearchQueryInput,
        host: Arc<dyn SearchHostData>,
    ) -> Result<Option<String>, LuauError> {
        if self.has_matches_fn.load(Ordering::Acquire) == MATCHES_NO {
            return Ok(None);
        }
        let req_with_settings = self.with_validated_settings(req);
        let mut guard = self
            .cached_vm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.with_cached_vm(&mut guard, host, |vm| {
            let Some(matches_key) = vm.matches_key.as_ref() else {
                return Ok(None);
            };
            run_with_budget(&vm.lua, &self.manifest.id, self.budget, || {
                let matches_fn: Function = vm.lua.registry_value(matches_key)?;
                let req_val = vm.lua.to_value(&req_with_settings)?;
                let val: Value = matches_fn.call(req_val)?;
                match val {
                    Value::Nil | Value::Boolean(false) => Ok(None),
                    Value::String(s) => Ok(Some(s.to_str()?.to_owned())),
                    _ => Ok(None),
                }
            })
        });
        if result.is_err() {
            *guard = None;
        }
        result
    }

    fn with_cached_vm<R>(
        &self,
        slot: &mut Option<CachedSearchVm>,
        host: Arc<dyn SearchHostData>,
        f: impl FnOnce(&CachedSearchVm) -> Result<R, LuauError>,
    ) -> Result<R, LuauError> {
        if slot.is_none() {
            *slot = Some(self.build_cached_vm(Arc::clone(&host))?);
        }
        let vm = slot.as_ref().expect("cached VM initialized");
        if let Ok(mut host_guard) = vm.host_slot.write() {
            *host_guard = Some(host);
        }
        let _reset = HostSlotGuard {
            slot: Arc::clone(&vm.host_slot),
        };
        f(vm)
    }

    fn build_cached_vm(
        &self,
        initial_host: Arc<dyn SearchHostData>,
    ) -> Result<CachedSearchVm, LuauError> {
        let id = &self.manifest.id;
        let host_slot: HostSlot = Arc::new(RwLock::new(Some(initial_host)));
        let _reset = HostSlotGuard {
            slot: Arc::clone(&host_slot),
        };
        let lua = self.prepare_vm(Arc::clone(&host_slot))?;
        let (query_key, matches_key) = run_with_budget(&lua, id, self.budget, || {
            let module: Table = lua.load(&self.script_source).set_name(id).eval()?;
            let query_fn: Function = module.get("query")?;
            let query_key = lua.create_registry_value(query_fn)?;
            let matches_key = match module.get::<Option<Function>>("matches")? {
                Some(matches_fn) => Some(lua.create_registry_value(matches_fn)?),
                None => None,
            };
            Ok((query_key, matches_key))
        })?;
        self.has_matches_fn.store(
            if matches_key.is_some() {
                MATCHES_YES
            } else {
                MATCHES_NO
            },
            Ordering::Release,
        );
        Ok(CachedSearchVm {
            lua,
            host_slot,
            query_key,
            matches_key,
        })
    }

    fn prepare_vm(&self, host_slot: HostSlot) -> Result<Lua, LuauError> {
        let id = &self.manifest.id;
        let lua = create_sandboxed_vm(id)?;
        let _ = lua.set_memory_limit(SEARCH_VM_MEMORY_LIMIT_BYTES);
        register_search_api(&lua, &self.manifest, host_slot).map_err(|source| {
            LuauError::Runtime {
                plugin_id: id.clone(),
                source,
            }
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

pub fn discover_search_plugins_with_sources(
    dirs: &[(PathBuf, ManifestSource)],
) -> (
    BTreeMap<String, SearchProviderPlugin>,
    Vec<(PathBuf, LuauError)>,
) {
    let mut loaded: BTreeMap<String, SearchProviderPlugin> = BTreeMap::new();
    let mut seen_bundled = std::collections::BTreeSet::new();
    let mut seen_user = std::collections::BTreeSet::new();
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
        let seen_in_layer = match source {
            ManifestSource::Bundled => &mut seen_bundled,
            ManifestSource::User => &mut seen_user,
        };
        for plugin_dir in subdirs {
            match SearchProviderPlugin::load_from_dir(&plugin_dir, *source) {
                Ok(plugin) => {
                    let id = plugin.manifest().id.clone();
                    if !seen_in_layer.insert(id.clone()) {
                        errors.push((
                            plugin_dir,
                            LuauError::InvalidManifest {
                                id,
                                message: format!(
                                    "duplicate search provider id in {source:?} layer; ignoring duplicate"
                                ),
                            },
                        ));
                        continue;
                    }
                    loaded.insert(id, plugin);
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
