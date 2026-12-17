// SPDX-License-Identifier: MIT

//! Sandboxed `.luau` external theme & settings sync plugin loader, pure reducer evaluator, and
//! layered multi-directory discovery.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::Duration,
};

mod context;
mod lower;
use context::build_sync_context_table;
use mlua::Value;

use crate::{
    error::LuauError,
    ext_manifest::{ManifestSource, resolve_and_validate_settings},
    sandbox::{create_sandboxed_vm, run_with_budget},
    sync_helpers::register_sync_helpers,
    sync_manifest::SyncManifest,
    sync_plan::{SyncContextInput, SyncPlan},
};

/// Default per-reduction CPU/time interrupt budget for sandboxed sync reducers (15 ms).
pub const DEFAULT_SYNC_BUDGET: Duration = Duration::from_millis(15);

/// Maximum heap memory allocated by a sandboxed sync Luau VM (16 MiB).
pub const SYNC_VM_MEMORY_LIMIT_BYTES: usize = 16 * 1024 * 1024;

/// Maximum allowed UTF-8 byte size for a sync plugin's `manifest.toml` (256 KiB).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Maximum allowed UTF-8 byte size for a sync plugin's entry `.luau` reducer script (256 KiB).
pub const MAX_SCRIPT_BYTES: usize = 256 * 1024;

/// Maximum allowed UTF-8 byte size for a single preloaded template asset (256 KiB).
pub const MAX_TEMPLATE_BYTES: usize = 256 * 1024;

/// Maximum number of template assets a single sync plugin may declare in `manifest.toml`.
pub const MAX_TEMPLATES_PER_PLUGIN: usize = 16;

/// A loaded external theme & settings sync plugin (`manifest.toml` + `sync.luau` + preloaded
/// `templates/*`) ready for pure sandboxed reduction into a validated [`SyncPlan`].
#[derive(Debug, Clone)]
pub struct SyncPlugin {
    manifest: SyncManifest,
    source: ManifestSource,
    plugin_dir: PathBuf,
    script_source: String,
    templates: BTreeMap<String, String>,
    budget: Duration,
}

impl SyncPlugin {
    /// Loads a sync plugin from `dir` (`manifest.toml`, entry `.luau` reducer, and all declared
    /// `templates/*`) using [`DEFAULT_SYNC_BUDGET`].
    ///
    /// # Errors
    /// Returns [`LuauError`] if the manifest is invalid, any file is a symlink or escapes `dir`,
    /// the script/template count or size exceeds bounds, or reading any declared file fails.
    pub fn load_from_dir(dir: &Path, source: ManifestSource) -> Result<Self, LuauError> {
        Self::load_from_dir_with_budget(dir, source, DEFAULT_SYNC_BUDGET)
    }

    /// Loads a sync plugin from `dir` with a custom per-reduction execution `budget`.
    ///
    /// # Errors
    /// Returns [`LuauError`] if the manifest is invalid, any file is a symlink or escapes `dir`,
    /// the script/template count or size exceeds bounds, or reading any declared file fails.
    pub fn load_from_dir_with_budget(
        dir: &Path,
        source: ManifestSource,
        budget: Duration,
    ) -> Result<Self, LuauError> {
        let files = PluginDirectory::open(dir)?;
        let manifest = files.manifest()?;

        if manifest.templates.len() > MAX_TEMPLATES_PER_PLUGIN {
            return Err(LuauError::InvalidManifest {
                id: manifest.id,
                message: format!(
                    "manifest declares {} templates, exceeding maximum of {MAX_TEMPLATES_PER_PLUGIN}",
                    manifest.templates.len()
                ),
            });
        }

        let script_source =
            files.read_bounded_regular_file(&manifest.id, &manifest.entry, MAX_SCRIPT_BYTES)?;

        let mut templates = BTreeMap::new();
        for rel in &manifest.templates {
            let content = files.read_bounded_regular_file(&manifest.id, rel, MAX_TEMPLATE_BYTES)?;
            templates.insert(rel.clone(), content);
        }

        Ok(Self {
            manifest,
            source,
            plugin_dir: dir.to_path_buf(),
            script_source,
            templates,
            budget,
        })
    }

    /// Returns the validated [`SyncManifest`] for this plugin.
    #[must_use]
    pub const fn manifest(&self) -> &SyncManifest {
        &self.manifest
    }

    /// Returns whether this plugin originated from a bundled or user search directory.
    #[must_use]
    pub const fn source(&self) -> ManifestSource {
        self.source
    }

    /// Returns the directory from which this plugin was loaded.
    #[must_use]
    pub fn plugin_dir(&self) -> &Path {
        &self.plugin_dir
    }

    /// Returns the immutable map of preloaded template assets keyed by manifest relative path.
    #[must_use]
    pub const fn templates(&self) -> &BTreeMap<String, String> {
        &self.templates
    }

    /// Returns the configured per-reduction CPU/time interrupt budget.
    #[must_use]
    pub const fn budget(&self) -> Duration {
        self.budget
    }

    /// Evaluates `Sync.reduce(ctx)` inside a fresh, memory-capped, sandboxed Luau VM with
    /// read-only `kylver.color` / `kylver.template` helpers and strict budget enforcement, lowers
    /// the returned table into a pure Rust [`SyncPlan`], and validates & normalizes every
    /// operation and reload action against `self.manifest.permissions`.
    ///
    /// # Errors
    /// Returns [`LuauError::BudgetExceeded`] if execution exceeds [`Self::budget`],
    /// [`LuauError::Runtime`] on Luau syntax/runtime/memory errors, or
    /// [`LuauError::InvalidOutput`] if the returned plan fails schema lowering or permission
    /// validation.
    pub fn reduce(&self, ctx: &SyncContextInput) -> Result<SyncPlan, LuauError> {
        let resolved_settings = resolve_and_validate_settings(
            &self.manifest.defaults,
            &self.manifest.settings_schema,
            &ctx.settings,
        );

        let lua = create_sandboxed_vm(&self.manifest.id)?;
        lua.set_memory_limit(SYNC_VM_MEMORY_LIMIT_BYTES)
            .map_err(|source| LuauError::Runtime {
                plugin_id: self.manifest.id.clone(),
                source,
            })?;
        register_sync_helpers(&lua).map_err(|source| LuauError::Runtime {
            plugin_id: self.manifest.id.clone(),
            source,
        })?;

        let plugin_id = &self.manifest.id;
        let chunk_name = format!("@{}/{}", self.manifest.id, self.manifest.entry);

        let lowered = run_with_budget(&lua, plugin_id, self.budget, || {
            let module_val: Value = lua.load(&self.script_source).set_name(&chunk_name).eval()?;
            let Value::Table(module_tbl) = module_val else {
                return Ok(Err(LuauError::InvalidOutput {
                    plugin_id: plugin_id.clone(),
                    message: format!(
                        "sync plugin `{plugin_id}` must return a module table, got {}",
                        module_val.type_name()
                    ),
                }));
            };

            let reduce_val: Value = module_tbl.get("reduce")?;
            let Value::Function(reduce_fn) = reduce_val else {
                return Ok(Err(LuauError::InvalidOutput {
                    plugin_id: plugin_id.clone(),
                    message: format!(
                        "sync plugin `{plugin_id}` module must export a `reduce(ctx)` function, got {}",
                        reduce_val.type_name()
                    ),
                }));
            };

            let lua_ctx = build_sync_context_table(&lua, ctx, &resolved_settings, &self.templates)?;
            let raw_plan: Value = reduce_fn.call(lua_ctx)?;
            lower::lower_sync_plan(plugin_id, raw_plan)
        })?;

        let mut plan = lowered?;
        plan.validate_and_normalize_against(&self.manifest)?;
        Ok(plan)
    }
}

struct PluginDirectory<'a> {
    dir: &'a Path,
    canonical: PathBuf,
}

impl<'a> PluginDirectory<'a> {
    fn open(dir: &'a Path) -> Result<Self, LuauError> {
        let canon_dir = std::fs::canonicalize(dir).map_err(|io_err| LuauError::Io {
            path: dir.to_path_buf(),
            source: io_err,
        })?;
        Ok(Self {
            dir,
            canonical: canon_dir,
        })
    }

    fn manifest(&self) -> Result<SyncManifest, LuauError> {
        let dir = self.dir;
        let dir_label = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<plugin>");

        let manifest_path = dir.join("manifest.toml");
        let raw = self.read_bounded_regular_file(dir_label, "manifest.toml", MAX_MANIFEST_BYTES)?;
        SyncManifest::from_toml_str(&raw, &manifest_path)
    }

    fn read_bounded_regular_file(
        &self,
        plugin_id: &str,
        label: &str,
        max_bytes: usize,
    ) -> Result<String, LuauError> {
        let path = &self.dir.join(label);
        let sym_meta = std::fs::symlink_metadata(path).map_err(|io_err| LuauError::Io {
            path: path.to_path_buf(),
            source: io_err,
        })?;
        if sym_meta.file_type().is_symlink() {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("plugin file `{label}` must not be a symlink"),
            });
        }
        if !sym_meta.file_type().is_file() {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("plugin file `{label}` must be a regular file"),
            });
        }

        let canon_file = std::fs::canonicalize(path).map_err(|io_err| LuauError::Io {
            path: path.to_path_buf(),
            source: io_err,
        })?;
        if !canon_file.starts_with(&self.canonical) {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("plugin file `{label}` escapes plugin directory via symlink"),
            });
        }

        let file = File::open(&canon_file).map_err(|io_err| LuauError::Io {
            path: path.to_path_buf(),
            source: io_err,
        })?;
        let fd_meta = file.metadata().map_err(|io_err| LuauError::Io {
            path: path.to_path_buf(),
            source: io_err,
        })?;
        if !fd_meta.file_type().is_file() {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("plugin file `{label}` is not a regular file"),
            });
        }

        let mut buf = Vec::new();
        file.take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|io_err| LuauError::Io {
                path: path.to_path_buf(),
                source: io_err,
            })?;
        if buf.len() > max_bytes {
            return Err(LuauError::InvalidManifest {
                id: plugin_id.to_owned(),
                message: format!("plugin file `{label}` exceeds maximum size of {max_bytes} bytes"),
            });
        }

        String::from_utf8(buf).map_err(|utf8_err| LuauError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidData, utf8_err),
        })
    }
}

const SYSTEM_BUNDLED_PREFIXES: &[&str] = &["/usr/share", "/usr/local/share", "/opt"];

/// Fail-closed classification of a sync plugin search directory into [`ManifestSource::Bundled`]
/// or [`ManifestSource::User`].
///
/// Returns [`ManifestSource::Bundled`] **only** when `dir` (and its canonicalized target, if it
/// exists on disk):
/// 1. is strictly outside `xdg.home` and all user XDG roots (`config_home`, `data_home`,
///    `cache_home`, `state_home`), checked both lexically and after canonicalization, AND
/// 2. resides under a read-only system installation prefix (`/usr/share/`, `/usr/local/share/`, or
///    `/opt/`) with no `..` traversal components.
///
/// All other directories—including `$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`, `$KYLVER_SYNC_DIR`,
/// working-tree paths, temporary directories, or symlinks escaping into `$HOME`—default
/// fail-closed to [`ManifestSource::User`].
#[must_use]
pub fn classify_sync_dir_source(dir: &Path, xdg: &kylver_tokens::XdgEnv) -> ManifestSource {
    if !is_under_system_prefix(dir) {
        return ManifestSource::User;
    }

    let canon_dir = std::fs::canonicalize(dir).ok();
    if let Some(ref canon) = canon_dir
        && !is_under_system_prefix(canon)
    {
        return ManifestSource::User;
    }

    let user_roots = [
        xdg.home.clone(),
        xdg.config_home(),
        xdg.data_home(),
        xdg.cache_home(),
        xdg.state_home(),
    ];

    for root in user_roots.into_iter().flatten() {
        if under_user_root(dir, canon_dir.as_deref(), &root) {
            return ManifestSource::User;
        }
    }

    ManifestSource::Bundled
}

fn under_user_root(dir: &Path, canonical: Option<&Path>, root: &Path) -> bool {
    if dir.starts_with(root) {
        return true;
    }
    let Some(canon) = canonical else {
        return false;
    };
    canon.starts_with(root)
        || std::fs::canonicalize(root).is_ok_and(|resolved| canon.starts_with(resolved))
}

fn is_under_system_prefix(path: &Path) -> bool {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    SYSTEM_BUNDLED_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(Path::new(prefix)))
}

/// Discovers and loads sync plugins across layered `dirs` in ascending priority order (later
/// directories shadow earlier directories with the same `manifest.id`).
///
/// Each root is classified fail-closed via [`classify_sync_dir_source`] against the process
/// [`kylver_tokens::XdgEnv`]. For explicit source tagging per root, use
/// [`discover_sync_plugins_with_sources`].
#[must_use]
pub fn discover_sync_plugins(dirs: &[PathBuf]) -> Vec<Result<SyncPlugin, (PathBuf, LuauError)>> {
    let env = kylver_tokens::XdgEnv::from_env();
    let tagged: Vec<(PathBuf, ManifestSource)> = dirs
        .iter()
        .map(|dir| (dir.clone(), classify_sync_dir_source(dir, &env)))
        .collect();

    discover_sync_plugins_with_sources(&tagged)
}

/// Discovers and loads sync plugins across explicitly source-tagged directories in ascending
/// priority order (later directories shadow earlier directories by matching `manifest.id`).
#[must_use]
pub fn discover_sync_plugins_with_sources(
    dirs: &[(PathBuf, ManifestSource)],
) -> Vec<Result<SyncPlugin, (PathBuf, LuauError)>> {
    let mut candidates: BTreeMap<String, (PathBuf, ManifestSource)> = BTreeMap::new();
    let mut errors: Vec<(PathBuf, LuauError)> = Vec::new();

    for (root, source) in dirs {
        collect_candidates(root, *source, &mut candidates, &mut errors);
    }

    let mut results = Vec::with_capacity(candidates.len() + errors.len());
    for (_id, (plugin_dir, source)) in candidates {
        results
            .push(SyncPlugin::load_from_dir(&plugin_dir, source).map_err(|err| (plugin_dir, err)));
    }
    results.extend(errors.into_iter().map(Err));
    results
}

fn collect_candidates(
    root: &Path,
    source: ManifestSource,
    candidates: &mut BTreeMap<String, (PathBuf, ManifestSource)>,
    errors: &mut Vec<(PathBuf, LuauError)>,
) {
    let subdirs = match plugin_subdirs(root) {
        Ok(paths) => paths,
        Err(err) => {
            errors.push((root.to_path_buf(), err));
            return;
        }
    };
    for plugin_dir in subdirs {
        match candidate_manifest(&plugin_dir) {
            Ok(Some(manifest)) => {
                candidates.insert(manifest.id, (plugin_dir, source));
            }
            Ok(None) => {}
            Err(err) => errors.push((plugin_dir, err)),
        }
    }
}

fn plugin_subdirs(root: &Path) -> Result<Vec<PathBuf>, LuauError> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(root).map_err(|source| LuauError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    subdirs.sort();
    Ok(subdirs)
}

fn candidate_manifest(plugin_dir: &Path) -> Result<Option<SyncManifest>, LuauError> {
    let manifest_path = plugin_dir.join("manifest.toml");
    let Ok(meta) = std::fs::symlink_metadata(&manifest_path) else {
        return Ok(None);
    };
    if meta.file_type().is_dir() {
        return Ok(None);
    }
    PluginDirectory::open(plugin_dir)?.manifest().map(Some)
}
