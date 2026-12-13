//! Sandboxed `.luau` external theme & settings sync plugin loader, pure reducer evaluator, and
//! layered multi-directory discovery.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use kylver_tokens::{AnsiPalette, BorderTokens, SurfaceTokens, TextTokens};
use mlua::{Lua, Table, Value};

use crate::{
    error::LuauError,
    ext_api::to_lua_value,
    ext_manifest::{ManifestSource, resolve_and_validate_settings},
    sandbox::{create_sandboxed_vm, run_with_budget},
    sync_helpers::register_sync_helpers,
    sync_manifest::{MAX_COMMAND_ARGS, SyncManifest, SyncSignalKind},
    sync_plan::{
        MAX_APPEND_ARRAYS, MAX_CONTENT_BYTES, MAX_INI_ENTRIES, MAX_JSON_NODES, MAX_RELOAD_ACTIONS,
        MAX_SYNC_OPS, MAX_TOTAL_PLAN_BYTES, ManagedBlockPlacement, ReloadAction, SyncContextInput,
        SyncOp, SyncPlan, SyncScalar,
    },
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

const MAX_JSON_DEPTH: usize = 32;
const MAX_FREEZE_DEPTH: usize = 32;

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
        let canon_dir = std::fs::canonicalize(dir).map_err(|io_err| LuauError::Io {
            path: dir.to_path_buf(),
            source: io_err,
        })?;
        let dir_label = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<plugin>");

        let manifest_path = dir.join("manifest.toml");
        let manifest_raw = read_bounded_regular_file(
            &canon_dir,
            &manifest_path,
            dir_label,
            "manifest.toml",
            MAX_MANIFEST_BYTES,
        )?;
        let manifest = SyncManifest::from_toml_str(&manifest_raw, &manifest_path)?;

        if manifest.templates.len() > MAX_TEMPLATES_PER_PLUGIN {
            return Err(LuauError::InvalidManifest {
                id: manifest.id,
                message: format!(
                    "manifest declares {} templates, exceeding maximum of {MAX_TEMPLATES_PER_PLUGIN}",
                    manifest.templates.len()
                ),
            });
        }

        let entry_path = manifest.entry_path(dir);
        let script_source = read_bounded_regular_file(
            &canon_dir,
            &entry_path,
            &manifest.id,
            &manifest.entry,
            MAX_SCRIPT_BYTES,
        )?;

        let mut templates = BTreeMap::new();
        for rel in &manifest.templates {
            let tmpl_path = dir.join(rel);
            let content = read_bounded_regular_file(
                &canon_dir,
                &tmpl_path,
                &manifest.id,
                rel,
                MAX_TEMPLATE_BYTES,
            )?;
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
            let module_val: Value = lua
                .load(&self.script_source)
                .set_name(&chunk_name)
                .eval()?;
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

            let lua_ctx =
                build_sync_context_table(&lua, ctx, &resolved_settings, &self.templates)?;
            let raw_plan: Value = reduce_fn.call(lua_ctx)?;
            lower_sync_plan(plugin_id, raw_plan)
        })?;

        let mut plan = lowered?;
        plan.validate_and_normalize_against(&self.manifest)?;
        Ok(plan)
    }
}

fn read_bounded_regular_file(
    canon_plugin_dir: &Path,
    path: &Path,
    plugin_id: &str,
    label: &str,
    max_bytes: usize,
) -> Result<String, LuauError> {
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
    if !canon_file.starts_with(canon_plugin_dir) {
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
        if dir.starts_with(&root) {
            return ManifestSource::User;
        }
        if let Some(ref canon) = canon_dir {
            if canon.starts_with(&root) {
                return ManifestSource::User;
            }
            if let Ok(canon_root) = std::fs::canonicalize(&root)
                && canon.starts_with(&canon_root)
            {
                return ManifestSource::User;
            }
        }
    }

    ManifestSource::Bundled
}

fn is_under_system_prefix(path: &Path) -> bool {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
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
        if !root.is_dir() {
            continue;
        }
        let entries = match std::fs::read_dir(root) {
            Ok(e) => e,
            Err(io_err) => {
                errors.push((
                    root.clone(),
                    LuauError::Io {
                        path: root.clone(),
                        source: io_err,
                    },
                ));
                continue;
            }
        };

        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        subdirs.sort();

        for plugin_dir in subdirs {
            let manifest_path = plugin_dir.join("manifest.toml");
            let Ok(meta) = std::fs::symlink_metadata(&manifest_path) else {
                continue;
            };
            if meta.file_type().is_dir() {
                continue;
            }
            let canon_dir = match std::fs::canonicalize(&plugin_dir) {
                Ok(c) => c,
                Err(io_err) => {
                    errors.push((
                        plugin_dir.clone(),
                        LuauError::Io {
                            path: plugin_dir,
                            source: io_err,
                        },
                    ));
                    continue;
                }
            };
            let dir_label = plugin_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("<plugin>");
            let manifest_raw = match read_bounded_regular_file(
                &canon_dir,
                &manifest_path,
                dir_label,
                "manifest.toml",
                MAX_MANIFEST_BYTES,
            ) {
                Ok(raw) => raw,
                Err(err) => {
                    errors.push((plugin_dir, err));
                    continue;
                }
            };
            match SyncManifest::from_toml_str(&manifest_raw, &manifest_path) {
                Ok(manifest) => {
                    candidates.insert(manifest.id, (plugin_dir, *source));
                }
                Err(err) => {
                    errors.push((plugin_dir, err));
                }
            }
        }
    }

    let mut results = Vec::with_capacity(candidates.len() + errors.len());
    for (_id, (plugin_dir, source)) in candidates {
        match SyncPlugin::load_from_dir(&plugin_dir, source) {
            Ok(plugin) => results.push(Ok(plugin)),
            Err(err) => results.push(Err((plugin_dir, err))),
        }
    }
    for err in errors {
        results.push(Err(err));
    }
    results
}

fn build_sync_context_table(
    lua: &Lua,
    ctx: &SyncContextInput,
    resolved_settings: &serde_json::Map<String, serde_json::Value>,
    templates: &BTreeMap<String, String>,
) -> mlua::Result<Table> {
    let root = lua.create_table()?;

    // ctx.theme
    let theme_tbl = lua.create_table()?;
    theme_tbl.set("name", ctx.theme.name.as_str())?;
    theme_tbl.set("slug", ctx.theme_slug.as_str())?;
    theme_tbl.set("is_light", ctx.theme.is_light)?;
    theme_tbl.set("tone", ctx.tone.as_str())?;
    theme_tbl.set("roundness", f64::from(ctx.theme.roundness))?;
    theme_tbl.set("base_radius", f64::from(ctx.theme.base_radius))?;
    theme_tbl.set("surface", build_surface_table(lua, &ctx.theme.surface)?)?;
    theme_tbl.set("border", build_border_table(lua, &ctx.theme.border)?)?;
    theme_tbl.set("text", build_text_table(lua, &ctx.theme.text)?)?;

    let palette_tbl = lua.create_table()?;
    for (k, v) in &ctx.palette {
        palette_tbl.set(k.as_str(), v.as_str())?;
    }
    theme_tbl.set("palette", palette_tbl)?;

    let ansi = ctx.theme.resolved_ansi();
    theme_tbl.set("ansi", build_ansi_table(lua, &ansi)?)?;

    let typo_tbl = lua.create_table()?;
    typo_tbl.set("sans", ctx.theme.typography.sans.as_str())?;
    typo_tbl.set("mono", ctx.theme.typography.mono.as_str())?;
    typo_tbl.set("base_size", f64::from(ctx.theme.typography.base_size))?;
    theme_tbl.set("typography", typo_tbl)?;

    let space_tbl = lua.create_table()?;
    space_tbl.set("xs", f64::from(ctx.theme.space.xs))?;
    space_tbl.set("sm", f64::from(ctx.theme.space.sm))?;
    space_tbl.set("md", f64::from(ctx.theme.space.md))?;
    space_tbl.set("lg", f64::from(ctx.theme.space.lg))?;
    space_tbl.set("xl", f64::from(ctx.theme.space.xl))?;
    space_tbl.set("bar_height", f64::from(ctx.theme.space.bar_height))?;
    theme_tbl.set("space", space_tbl)?;

    let motion_tbl = lua.create_table()?;
    motion_tbl.set("animations_enabled", ctx.theme.motion.animations_enabled)?;
    motion_tbl.set(
        "spring_stiffness",
        f64::from(ctx.theme.motion.spring_stiffness),
    )?;
    motion_tbl.set(
        "spring_damping",
        f64::from(ctx.theme.motion.spring_damping),
    )?;
    theme_tbl.set("motion", motion_tbl)?;

    let transp_tbl = lua.create_table()?;
    transp_tbl.set(
        "surface_opacity",
        f64::from(ctx.theme.transparency.surface_opacity),
    )?;
    transp_tbl.set(
        "raised_opacity",
        f64::from(ctx.theme.transparency.raised_opacity),
    )?;
    transp_tbl.set("frosted_glass", ctx.theme.transparency.frosted_glass)?;
    transp_tbl.set(
        "backdrop_blur",
        f64::from(ctx.theme.transparency.backdrop_blur),
    )?;
    theme_tbl.set("transparency", transp_tbl)?;

    let external_tbl = lua.create_table()?;
    for (target, map) in &ctx.theme.external {
        let entry_tbl = lua.create_table()?;
        for (k, v) in map {
            entry_tbl.set(k.as_str(), v.as_str())?;
        }
        external_tbl.set(target.as_str(), entry_tbl)?;
    }
    theme_tbl.set("external", external_tbl)?;

    let raw_tbl = lua.create_table()?;
    raw_tbl.set("surface", build_surface_table(lua, &ctx.raw.surface)?)?;
    raw_tbl.set("border", build_border_table(lua, &ctx.raw.border)?)?;
    raw_tbl.set("text", build_text_table(lua, &ctx.raw.text)?)?;
    theme_tbl.set("raw", raw_tbl)?;

    root.set("theme", theme_tbl)?;

    // ctx.wallpaper
    let wallpaper_tbl = lua.create_table()?;
    if let Some(path) = &ctx.wallpaper.path {
        wallpaper_tbl.set("path", path.as_str())?;
    }
    wallpaper_tbl.set("fit", ctx.wallpaper.fit.as_str())?;
    root.set("wallpaper", wallpaper_tbl)?;

    // ctx.input
    let input_tbl = lua.create_table()?;
    input_tbl.set("cursor_theme", ctx.input.cursor_theme.as_str())?;
    input_tbl.set("cursor_size", i64::from(ctx.input.cursor_size))?;
    input_tbl.set("repeat_delay_ms", i64::from(ctx.input.repeat_delay_ms))?;
    input_tbl.set("repeat_rate", i64::from(ctx.input.repeat_rate))?;
    root.set("input", input_tbl)?;

    // ctx.appearance
    let appearance_tbl = lua.create_table()?;
    appearance_tbl.set("color_scheme", ctx.appearance.color_scheme.as_str())?;
    appearance_tbl.set("accent", ctx.appearance.accent.as_str())?;
    appearance_tbl.set("high_contrast", ctx.appearance.high_contrast)?;
    appearance_tbl.set("reduce_motion", ctx.appearance.reduce_motion)?;
    if let Some(icon_theme) = &ctx.appearance.icon_theme {
        appearance_tbl.set("icon_theme", icon_theme.as_str())?;
    }
    appearance_tbl.set("font_dpi", ctx.appearance.font_dpi)?;
    root.set("appearance", appearance_tbl)?;

    // ctx.paths
    let paths_tbl = lua.create_table()?;
    paths_tbl.set("home", ctx.paths.home.as_str())?;
    paths_tbl.set("config_home", ctx.paths.config_home.as_str())?;
    paths_tbl.set("data_home", ctx.paths.data_home.as_str())?;
    paths_tbl.set("cache_home", ctx.paths.cache_home.as_str())?;
    paths_tbl.set("state_home", ctx.paths.state_home.as_str())?;
    root.set("paths", paths_tbl)?;

    // ctx.files
    let files_tbl = lua.create_table()?;
    for (k, v) in &ctx.files {
        files_tbl.set(k.as_str(), v.as_str())?;
    }
    root.set("files", files_tbl)?;

    // ctx.settings
    let settings_val = to_lua_value(lua, resolved_settings)?;
    root.set("settings", settings_val)?;

    // ctx.templates
    let templates_tbl = lua.create_table()?;
    for (k, v) in templates {
        templates_tbl.set(k.as_str(), v.as_str())?;
    }
    root.set("templates", templates_tbl)?;

    freeze_table_recursive(&root, 0)?;
    Ok(root)
}

fn freeze_table_recursive(table: &Table, depth: usize) -> mlua::Result<()> {
    if depth >= MAX_FREEZE_DEPTH || table.is_readonly() {
        return Ok(());
    }
    for pair in table.pairs::<Value, Value>() {
        let (_k, v) = pair?;
        if let Value::Table(child) = v {
            freeze_table_recursive(&child, depth + 1)?;
        }
    }
    table.set_readonly(true);
    Ok(())
}

fn build_surface_table(lua: &Lua, s: &SurfaceTokens) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("base", s.base.to_string())?;
    tbl.set("raised", s.raised.to_string())?;
    tbl.set("bar", s.bar.to_string())?;
    tbl.set("elevated", s.elevated.to_string())?;
    tbl.set("overlay", s.overlay.to_string())?;
    tbl.set("accent", s.accent.to_string())?;
    tbl.set("scrim", s.scrim.to_string())?;
    Ok(tbl)
}

fn build_border_table(lua: &Lua, b: &BorderTokens) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("subtle", b.subtle.to_string())?;
    tbl.set("base", b.base.to_string())?;
    tbl.set("accent", b.accent.to_string())?;
    tbl.set("danger", b.danger.to_string())?;
    Ok(tbl)
}

fn build_text_table(lua: &Lua, t: &TextTokens) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("strong", t.strong.to_string())?;
    tbl.set("base", t.base.to_string())?;
    tbl.set("muted", t.muted.to_string())?;
    tbl.set("accent", t.accent.to_string())?;
    tbl.set("danger", t.danger.to_string())?;
    tbl.set("warning", t.warning.to_string())?;
    tbl.set("success", t.success.to_string())?;
    Ok(tbl)
}

fn build_ansi_table(lua: &Lua, ansi: &AnsiPalette) -> mlua::Result<Table> {
    const NAMES: [&str; 16] = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "bright_black",
        "bright_red",
        "bright_green",
        "bright_yellow",
        "bright_blue",
        "bright_magenta",
        "bright_cyan",
        "bright_white",
    ];

    let tbl = lua.create_table()?;
    for (idx, color) in ansi.as_array().iter().enumerate() {
        let hex = color.to_hex_rgb();
        tbl.set(idx as i64, hex.as_str())?;
        tbl.set(NAMES[idx], hex.as_str())?;
    }
    Ok(tbl)
}

fn invalid_output(plugin_id: &str, message: impl Into<String>) -> LuauError {
    LuauError::InvalidOutput {
        plugin_id: plugin_id.to_owned(),
        message: message.into(),
    }
}

fn lower_sync_plan(plugin_id: &str, value: Value) -> mlua::Result<Result<SyncPlan, LuauError>> {
    let Value::Table(tbl) = value else {
        return Ok(Err(invalid_output(
            plugin_id,
            format!(
                "reduce(ctx) must return a SyncPlan table, got {}",
                value.type_name()
            ),
        )));
    };

    let ops_val: Value = tbl.get("ops")?;
    let Value::Table(ops_tbl) = ops_val else {
        return Ok(Err(invalid_output(
            plugin_id,
            format!(
                "SyncPlan.ops must be a table array, got {}",
                ops_val.type_name()
            ),
        )));
    };

    let op_values = match extract_strict_sequence(&ops_tbl, "SyncPlan.ops", MAX_SYNC_OPS)? {
        Ok(vals) => vals,
        Err(msg) => return Ok(Err(invalid_output(plugin_id, msg))),
    };

    let mut total_bytes: usize = 0;
    let mut ops = Vec::with_capacity(op_values.len());
    for (idx, item) in op_values.into_iter().enumerate() {
        let Value::Table(op_tbl) = item else {
            return Ok(Err(invalid_output(
                plugin_id,
                format!(
                    "ops[{idx}] must be a table, got {}",
                    item.type_name()
                ),
            )));
        };
        match lower_sync_op(idx, &op_tbl, &mut total_bytes)? {
            Ok(op) => ops.push(op),
            Err(msg) => return Ok(Err(invalid_output(plugin_id, msg))),
        }
    }

    let mut reload = Vec::new();
    match tbl.get::<Value>("reload")? {
        Value::Nil => {}
        Value::Table(reload_tbl) => {
            let reload_values =
                match extract_strict_sequence(&reload_tbl, "SyncPlan.reload", MAX_RELOAD_ACTIONS)?
                {
                    Ok(vals) => vals,
                    Err(msg) => return Ok(Err(invalid_output(plugin_id, msg))),
                };
            for (idx, item) in reload_values.into_iter().enumerate() {
                let Value::Table(action_tbl) = item else {
                    return Ok(Err(invalid_output(
                        plugin_id,
                        format!(
                            "reload[{idx}] must be a table, got {}",
                            item.type_name()
                        ),
                    )));
                };
                match lower_reload_action(idx, &action_tbl, &mut total_bytes)? {
                    Ok(action) => reload.push(action),
                    Err(msg) => return Ok(Err(invalid_output(plugin_id, msg))),
                }
            }
        }
        other => {
            return Ok(Err(invalid_output(
                plugin_id,
                format!(
                    "SyncPlan.reload must be a table array or nil, got {}",
                    other.type_name()
                ),
            )));
        }
    }

    Ok(Ok(SyncPlan { ops, reload }))
}

fn add_plan_bytes(total_bytes: &mut usize, delta: usize, loc: &str) -> Result<(), String> {
    *total_bytes = total_bytes.saturating_add(delta);
    if *total_bytes > MAX_TOTAL_PLAN_BYTES {
        return Err(format!(
            "{loc} caused cumulative plan payload to exceed maximum of {MAX_TOTAL_PLAN_BYTES} bytes"
        ));
    }
    Ok(())
}

fn lower_sync_op(
    idx: usize,
    tbl: &Table,
    total_bytes: &mut usize,
) -> mlua::Result<Result<SyncOp, String>> {
    let loc = format!("ops[{idx}]");
    let kind = match required_string(tbl, "kind", &loc)? {
        Ok(s) => s,
        Err(msg) => return Ok(Err(msg)),
    };

    match kind.as_str() {
        "write" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let content = match required_string(tbl, "content", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            if content.len() > MAX_CONTENT_BYTES {
                return Ok(Err(format!(
                    "{loc}.content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                    content.len()
                )));
            }
            if let Err(msg) = add_plan_bytes(total_bytes, content.len(), &loc) {
                return Ok(Err(msg));
            }
            let mode = match optional_u32(tbl, "mode", &loc)? {
                Ok(m) => m,
                Err(msg) => return Ok(Err(msg)),
            };
            Ok(Ok(SyncOp::Write {
                path,
                content,
                mode,
            }))
        }
        "managed_block" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let marker = match required_string(tbl, "marker", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let comment = match required_string(tbl, "comment", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let content = match required_string(tbl, "content", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            if content.len() > MAX_CONTENT_BYTES {
                return Ok(Err(format!(
                    "{loc}.content is {} bytes, exceeding maximum of {MAX_CONTENT_BYTES}",
                    content.len()
                )));
            }
            if let Err(msg) = add_plan_bytes(
                total_bytes,
                marker.len() + comment.len() + content.len(),
                &loc,
            ) {
                return Ok(Err(msg));
            }
            let create_if_missing = match optional_bool(tbl, "create_if_missing", &loc)? {
                Ok(b) => b.unwrap_or(false),
                Err(msg) => return Ok(Err(msg)),
            };
            let placement = match tbl.get::<Value>("placement")? {
                Value::Nil => ManagedBlockPlacement::Bottom,
                Value::String(s) => match &*s.to_str()? {
                    "bottom" => ManagedBlockPlacement::Bottom,
                    "top" => ManagedBlockPlacement::Top,
                    other => {
                        return Ok(Err(format!(
                            "{loc}.placement must be `top` or `bottom`, got `{other}`"
                        )));
                    }
                },
                other => {
                    return Ok(Err(format!(
                        "{loc}.placement must be a string or nil, got {}",
                        other.type_name()
                    )));
                }
            };
            Ok(Ok(SyncOp::ManagedBlock {
                path,
                marker,
                comment,
                content,
                create_if_missing,
                placement,
            }))
        }
        "merge_json" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let patch_tbl = match required_table(tbl, "patch", &loc)? {
                Ok(t) => t,
                Err(msg) => return Ok(Err(msg)),
            };
            let mut node_budget = 0usize;
            let mut op_bytes = 0usize;
            let patch = match lua_table_to_json_map(
                &patch_tbl,
                &format!("{loc}.patch"),
                0,
                &mut node_budget,
                &mut op_bytes,
            )? {
                Ok(m) => m,
                Err(msg) => return Ok(Err(msg)),
            };
            if let Err(msg) = add_plan_bytes(total_bytes, op_bytes, &loc) {
                return Ok(Err(msg));
            }
            let create_if_missing = match optional_bool(tbl, "create_if_missing", &loc)? {
                Ok(b) => b.unwrap_or(false),
                Err(msg) => return Ok(Err(msg)),
            };
            Ok(Ok(SyncOp::MergeJson {
                path,
                patch,
                create_if_missing,
            }))
        }
        "merge_toml" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let patch_tbl = match required_table(tbl, "patch", &loc)? {
                Ok(t) => t,
                Err(msg) => return Ok(Err(msg)),
            };
            let mut node_budget = 0usize;
            let mut op_bytes = 0usize;
            let patch = match lua_table_to_json_map(
                &patch_tbl,
                &format!("{loc}.patch"),
                0,
                &mut node_budget,
                &mut op_bytes,
            )? {
                Ok(m) => m,
                Err(msg) => return Ok(Err(msg)),
            };
            let mut append_arrays = Vec::new();
            match tbl.get::<Value>("append_arrays")? {
                Value::Nil => {}
                Value::Table(arr_tbl) => {
                    let raw_entries = match extract_strict_sequence(
                        &arr_tbl,
                        &format!("{loc}.append_arrays"),
                        MAX_APPEND_ARRAYS,
                    )? {
                        Ok(v) => v,
                        Err(msg) => return Ok(Err(msg)),
                    };
                    for (arr_idx, item) in raw_entries.into_iter().enumerate() {
                        match item {
                            Value::String(s) => {
                                let owned = s.to_str()?.to_owned();
                                op_bytes = op_bytes.saturating_add(owned.len());
                                append_arrays.push(owned);
                            }
                            other => {
                                return Ok(Err(format!(
                                    "{loc}.append_arrays[{}] must be a string, got {}",
                                    arr_idx + 1,
                                    other.type_name()
                                )));
                            }
                        }
                    }
                }
                other => {
                    return Ok(Err(format!(
                        "{loc}.append_arrays must be a table of strings or nil, got {}",
                        other.type_name()
                    )));
                }
            }
            if let Err(msg) = add_plan_bytes(total_bytes, op_bytes, &loc) {
                return Ok(Err(msg));
            }
            let create_if_missing = match optional_bool(tbl, "create_if_missing", &loc)? {
                Ok(b) => b.unwrap_or(false),
                Err(msg) => return Ok(Err(msg)),
            };
            Ok(Ok(SyncOp::MergeToml {
                path,
                patch,
                create_if_missing,
                append_arrays,
            }))
        }
        "merge_ini" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let sections_tbl = match required_table(tbl, "sections", &loc)? {
                Ok(t) => t,
                Err(msg) => return Ok(Err(msg)),
            };
            let mut sections = BTreeMap::new();
            let mut entry_count = 0usize;
            let mut op_bytes = 0usize;
            for pair in sections_tbl.pairs::<Value, Value>() {
                let (sec_key, sec_val) = pair?;
                let Value::String(sec_name) = sec_key else {
                    return Ok(Err(format!(
                        "{loc}.sections keys must be strings, got {}",
                        sec_key.type_name()
                    )));
                };
                let sec_name_str = sec_name.to_str()?.to_owned();
                let Value::Table(entries_tbl) = sec_val else {
                    return Ok(Err(format!(
                        "{loc}.sections.{sec_name_str} must be a table, got {}",
                        sec_val.type_name()
                    )));
                };
                op_bytes = op_bytes.saturating_add(sec_name_str.len());
                let mut entries = BTreeMap::new();
                for entry_pair in entries_tbl.pairs::<Value, Value>() {
                    let (ek, ev) = entry_pair?;
                    entry_count = entry_count.saturating_add(1);
                    if entry_count > MAX_INI_ENTRIES {
                        return Ok(Err(format!(
                            "{loc}.sections exceeded maximum of {MAX_INI_ENTRIES} entries"
                        )));
                    }
                    let Value::String(entry_key) = ek else {
                        return Ok(Err(format!(
                            "{loc}.sections.{sec_name_str} keys must be strings, got {}",
                            ek.type_name()
                        )));
                    };
                    let key_str = entry_key.to_str()?.to_owned();
                    let scalar = match lua_value_to_scalar(
                        ev,
                        &format!("{loc}.sections.{sec_name_str}.{key_str}"),
                    )? {
                        Ok(s) => s,
                        Err(msg) => return Ok(Err(msg)),
                    };
                    let val_len = match &scalar {
                        SyncScalar::String(s) => s.len(),
                        _ => 24,
                    };
                    op_bytes = op_bytes.saturating_add(key_str.len() + val_len);
                    if op_bytes > MAX_CONTENT_BYTES {
                        return Ok(Err(format!(
                            "{loc}.sections exceeded maximum of {MAX_CONTENT_BYTES} bytes"
                        )));
                    }
                    entries.insert(key_str, scalar);
                }
                sections.insert(sec_name_str, entries);
            }
            if let Err(msg) = add_plan_bytes(total_bytes, op_bytes, &loc) {
                return Ok(Err(msg));
            }
            let create_if_missing = match optional_bool(tbl, "create_if_missing", &loc)? {
                Ok(b) => b.unwrap_or(false),
                Err(msg) => return Ok(Err(msg)),
            };
            Ok(Ok(SyncOp::MergeIni {
                path,
                sections,
                create_if_missing,
            }))
        }
        "symlink" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let target = match required_string(tbl, "target", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            if let Err(msg) = add_plan_bytes(total_bytes, target.len(), &loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(SyncOp::Symlink { path, target }))
        }
        "remove" => {
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            if let Err(msg) = add_plan_bytes(total_bytes, path.len(), &loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(SyncOp::Remove { path }))
        }
        "gsettings" => {
            let schema = match required_string(tbl, "schema", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let key = match required_string(tbl, "key", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let raw_val: Value = tbl.get("value")?;
            let value = match lua_value_to_scalar(raw_val, &format!("{loc}.value"))? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let val_len = match &value {
                SyncScalar::String(s) => s.len(),
                _ => 24,
            };
            if let Err(msg) = add_plan_bytes(total_bytes, schema.len() + key.len() + val_len, &loc)
            {
                return Ok(Err(msg));
            }
            Ok(Ok(SyncOp::GSettings { schema, key, value }))
        }
        other => Ok(Err(format!("{loc} has unknown op kind `{other}`"))),
    }
}

fn lower_reload_action(
    idx: usize,
    tbl: &Table,
    total_bytes: &mut usize,
) -> mlua::Result<Result<ReloadAction, String>> {
    let loc = format!("reload[{idx}]");
    let kind = match required_string(tbl, "kind", &loc)? {
        Ok(s) => s,
        Err(msg) => return Ok(Err(msg)),
    };

    match kind.as_str() {
        "signal" => {
            let process = match required_string(tbl, "process", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let signal_raw = match required_string(tbl, "signal", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let Some(signal) = SyncSignalKind::parse_str(&signal_raw) else {
                return Ok(Err(format!(
                    "{loc} has unsupported signal `{signal_raw}` (expected USR1, USR2, or HUP)"
                )));
            };
            if let Err(msg) = add_plan_bytes(total_bytes, process.len(), &loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(ReloadAction::Signal { process, signal }))
        }
        "command" => {
            let program = match required_string(tbl, "program", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let mut args = Vec::new();
            let mut bytes = program.len();
            match tbl.get::<Value>("args")? {
                Value::Nil => {}
                Value::Table(args_tbl) => {
                    let raw_args = match extract_strict_sequence(
                        &args_tbl,
                        &format!("{loc}.args"),
                        MAX_COMMAND_ARGS,
                    )? {
                        Ok(v) => v,
                        Err(msg) => return Ok(Err(msg)),
                    };
                    for (arg_idx, item) in raw_args.into_iter().enumerate() {
                        match item {
                            Value::String(s) => {
                                let owned = s.to_str()?.to_owned();
                                bytes = bytes.saturating_add(owned.len());
                                args.push(owned);
                            }
                            other => {
                                return Ok(Err(format!(
                                    "{loc}.args[{}] must be a string, got {}",
                                    arg_idx + 1,
                                    other.type_name()
                                )));
                            }
                        }
                    }
                }
                other => {
                    return Ok(Err(format!(
                        "{loc}.args must be a table of strings or nil, got {}",
                        other.type_name()
                    )));
                }
            }
            if let Err(msg) = add_plan_bytes(total_bytes, bytes, &loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(ReloadAction::Command { program, args }))
        }
        "dbus" => {
            let destination = match required_string(tbl, "destination", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let path = match required_string(tbl, "path", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let interface = match required_string(tbl, "interface", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let method = match required_string(tbl, "method", &loc)? {
                Ok(s) => s,
                Err(msg) => return Ok(Err(msg)),
            };
            let mut args = Vec::new();
            let mut node_budget = 0usize;
            let mut args_bytes = 0usize;
            match tbl.get::<Value>("args")? {
                Value::Nil => {}
                Value::Table(args_tbl) => {
                    let raw_args = match extract_strict_sequence(
                        &args_tbl,
                        &format!("{loc}.args"),
                        MAX_COMMAND_ARGS,
                    )? {
                        Ok(v) => v,
                        Err(msg) => return Ok(Err(msg)),
                    };
                    for (arg_idx, item) in raw_args.into_iter().enumerate() {
                        let json_arg = match lua_value_to_json(
                            item,
                            &format!("{loc}.args[{}]", arg_idx + 1),
                            0,
                            &mut node_budget,
                            &mut args_bytes,
                        )? {
                            Ok(v) => v,
                            Err(msg) => return Ok(Err(msg)),
                        };
                        args.push(json_arg);
                    }
                }
                other => {
                    return Ok(Err(format!(
                        "{loc}.args must be a table array or nil, got {}",
                        other.type_name()
                    )));
                }
            }
            if let Err(msg) = add_plan_bytes(
                total_bytes,
                destination.len() + path.len() + interface.len() + method.len() + args_bytes,
                &loc,
            ) {
                return Ok(Err(msg));
            }
            Ok(Ok(ReloadAction::Dbus {
                destination,
                path,
                interface,
                method,
                args,
            }))
        }
        other => Ok(Err(format!("{loc} has unknown reload kind `{other}`"))),
    }
}

/// Extracts elements from a Lua sequence table, strictly requiring contiguous `1..=N` integer
/// keys (rejecting holes, key `0`, negative keys, non-integer keys, and sequences longer than
/// `max_len`).
fn extract_strict_sequence(
    tbl: &Table,
    loc: &str,
    max_len: usize,
) -> mlua::Result<Result<Vec<Value>, String>> {
    let mut entries: Vec<(i64, Value)> = Vec::new();
    for pair in tbl.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let idx = match k {
            Value::Integer(i) if i >= 1 => i,
            Value::Number(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && n >= 1.0
                    && n < (i64::MAX as f64) =>
            {
                n as i64
            }
            other => {
                return Ok(Err(format!(
                    "{loc} must be a contiguous 1-based array (found invalid key of type {})",
                    other.type_name()
                )));
            }
        };
        entries.push((idx, v));
        if entries.len() > max_len {
            return Ok(Err(format!(
                "{loc} exceeded maximum array length ({max_len})"
            )));
        }
    }

    entries.sort_by_key(|(idx, _)| *idx);
    for (pos, (idx, _)) in entries.iter().enumerate() {
        let expected = (pos as i64) + 1;
        if *idx != expected {
            return Ok(Err(format!(
                "{loc} must have contiguous 1..={} integer keys (missing index {expected}, found {idx})",
                entries.len()
            )));
        }
    }

    Ok(Ok(entries.into_iter().map(|(_, v)| v).collect()))
}

fn required_string(tbl: &Table, key: &str, loc: &str) -> mlua::Result<Result<String, String>> {
    match tbl.get::<Value>(key)? {
        Value::String(s) => Ok(Ok(s.to_str()?.to_owned())),
        Value::Nil => Ok(Err(format!("{loc} is missing required string field `{key}`"))),
        other => Ok(Err(format!(
            "{loc}.{key} must be a string, got {}",
            other.type_name()
        ))),
    }
}

fn required_table(tbl: &Table, key: &str, loc: &str) -> mlua::Result<Result<Table, String>> {
    match tbl.get::<Value>(key)? {
        Value::Table(t) => Ok(Ok(t)),
        Value::Nil => Ok(Err(format!("{loc} is missing required table field `{key}`"))),
        other => Ok(Err(format!(
            "{loc}.{key} must be a table, got {}",
            other.type_name()
        ))),
    }
}

fn optional_bool(tbl: &Table, key: &str, loc: &str) -> mlua::Result<Result<Option<bool>, String>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(Ok(None)),
        Value::Boolean(b) => Ok(Ok(Some(b))),
        other => Ok(Err(format!(
            "{loc}.{key} must be a boolean or nil, got {}",
            other.type_name()
        ))),
    }
}

fn optional_u32(tbl: &Table, key: &str, loc: &str) -> mlua::Result<Result<Option<u32>, String>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(Ok(None)),
        Value::Integer(i) => Ok(u32::try_from(i)
            .map(Some)
            .map_err(|_| format!("{loc}.{key} out of u32 range: {i}"))),
        Value::Number(n) => {
            if !n.is_finite() || n.fract() != 0.0 || n < 0.0 || n > f64::from(u32::MAX) {
                return Ok(Err(format!(
                    "{loc}.{key} must be a non-negative integer, got {n}"
                )));
            }
            Ok(Ok(Some(n as u32)))
        }
        other => Ok(Err(format!(
            "{loc}.{key} must be a number or nil, got {}",
            other.type_name()
        ))),
    }
}

fn lua_value_to_scalar(val: Value, loc: &str) -> mlua::Result<Result<SyncScalar, String>> {
    match val {
        Value::Boolean(b) => Ok(Ok(SyncScalar::Bool(b))),
        Value::Integer(i) => Ok(Ok(SyncScalar::Int(i))),
        Value::Number(n) => {
            if !n.is_finite() {
                return Ok(Err(format!("{loc} must be a finite number, got {n}")));
            }
            if n.fract() == 0.0 && n >= (i64::MIN as f64) && n < (i64::MAX as f64) {
                Ok(Ok(SyncScalar::Int(n as i64)))
            } else {
                Ok(Ok(SyncScalar::Float(n)))
            }
        }
        Value::String(s) => Ok(Ok(SyncScalar::String(s.to_str()?.to_owned()))),
        other => Ok(Err(format!(
            "{loc} must be a string, number, or boolean, got {}",
            other.type_name()
        ))),
    }
}

fn charge_json_node(node_budget: &mut usize, loc: &str) -> Result<(), String> {
    *node_budget = node_budget.saturating_add(1);
    if *node_budget > MAX_JSON_NODES {
        return Err(format!(
            "{loc} exceeded maximum of {MAX_JSON_NODES} JSON nodes"
        ));
    }
    Ok(())
}

fn charge_json_bytes(byte_budget: &mut usize, delta: usize, loc: &str) -> Result<(), String> {
    *byte_budget = byte_budget.saturating_add(delta);
    if *byte_budget > MAX_CONTENT_BYTES {
        return Err(format!(
            "{loc} exceeded maximum of {MAX_CONTENT_BYTES} bytes"
        ));
    }
    Ok(())
}

fn lua_table_to_json_map(
    tbl: &Table,
    loc: &str,
    depth: usize,
    node_budget: &mut usize,
    byte_budget: &mut usize,
) -> mlua::Result<Result<serde_json::Map<String, serde_json::Value>, String>> {
    if depth >= MAX_JSON_DEPTH {
        return Ok(Err(format!(
            "{loc} exceeded maximum nesting depth ({MAX_JSON_DEPTH})"
        )));
    }
    if let Err(msg) = charge_json_node(node_budget, loc) {
        return Ok(Err(msg));
    }
    let mut map = serde_json::Map::new();
    for pair in tbl.pairs::<Value, Value>() {
        let (k, v) = pair?;
        let Value::String(key_str) = k else {
            return Ok(Err(format!(
                "{loc} object keys must be strings, got {}",
                k.type_name()
            )));
        };
        let key = key_str.to_str()?.to_owned();
        if let Err(msg) = charge_json_bytes(byte_budget, key.len(), loc) {
            return Ok(Err(msg));
        }
        let val = match lua_value_to_json(
            v,
            &format!("{loc}.{key}"),
            depth + 1,
            node_budget,
            byte_budget,
        )? {
            Ok(val) => val,
            Err(msg) => return Ok(Err(msg)),
        };
        map.insert(key, val);
    }
    Ok(Ok(map))
}

fn lua_value_to_json(
    val: Value,
    loc: &str,
    depth: usize,
    node_budget: &mut usize,
    byte_budget: &mut usize,
) -> mlua::Result<Result<serde_json::Value, String>> {
    if depth >= MAX_JSON_DEPTH {
        return Ok(Err(format!(
            "{loc} exceeded maximum nesting depth ({MAX_JSON_DEPTH})"
        )));
    }
    if let Err(msg) = charge_json_node(node_budget, loc) {
        return Ok(Err(msg));
    }
    match val {
        Value::Nil => {
            if let Err(msg) = charge_json_bytes(byte_budget, 4, loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(serde_json::Value::Null))
        }
        Value::Boolean(b) => {
            if let Err(msg) = charge_json_bytes(byte_budget, 5, loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(serde_json::Value::Bool(b)))
        }
        Value::Integer(i) => {
            if let Err(msg) = charge_json_bytes(byte_budget, 20, loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(serde_json::Value::Number(serde_json::Number::from(i))))
        }
        Value::Number(n) => {
            if !n.is_finite() {
                return Ok(Err(format!("{loc} must be a finite number, got {n}")));
            }
            if let Err(msg) = charge_json_bytes(byte_budget, 24, loc) {
                return Ok(Err(msg));
            }
            if n.fract() == 0.0 && n >= (i64::MIN as f64) && n < (i64::MAX as f64) {
                Ok(Ok(serde_json::Value::Number(serde_json::Number::from(
                    n as i64,
                ))))
            } else {
                Ok(serde_json::Number::from_f64(n)
                    .map(serde_json::Value::Number)
                    .ok_or_else(|| format!("{loc} cannot be represented as JSON number: {n}")))
            }
        }
        Value::String(s) => {
            let owned = s.to_str()?.to_owned();
            if let Err(msg) = charge_json_bytes(byte_budget, owned.len(), loc) {
                return Ok(Err(msg));
            }
            Ok(Ok(serde_json::Value::String(owned)))
        }
        Value::Table(tbl) => lua_table_to_json_value(&tbl, loc, depth, node_budget, byte_budget),
        other => Ok(Err(format!(
            "{loc} contains unsupported Lua value of type {}",
            other.type_name()
        ))),
    }
}

fn lua_table_to_json_value(
    tbl: &Table,
    loc: &str,
    depth: usize,
    node_budget: &mut usize,
    byte_budget: &mut usize,
) -> mlua::Result<Result<serde_json::Value, String>> {
    let mut int_entries: Vec<(i64, Value)> = Vec::new();
    let mut str_entries: Vec<(String, Value)> = Vec::new();

    for pair in tbl.pairs::<Value, Value>() {
        let (k, v) = pair?;
        if int_entries.len() + str_entries.len() >= MAX_JSON_NODES {
            return Ok(Err(format!(
                "{loc} exceeded maximum of {MAX_JSON_NODES} JSON nodes"
            )));
        }
        match k {
            Value::Integer(i) => int_entries.push((i, v)),
            Value::Number(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && n >= (i64::MIN as f64)
                    && n < (i64::MAX as f64) =>
            {
                int_entries.push((n as i64, v));
            }
            Value::String(s) => str_entries.push((s.to_str()?.to_owned(), v)),
            other => {
                return Ok(Err(format!(
                    "{loc} has unsupported table key type {}",
                    other.type_name()
                )));
            }
        }
    }

    if int_entries.is_empty() && str_entries.is_empty() {
        return Ok(Ok(serde_json::Value::Object(serde_json::Map::new())));
    }

    if !int_entries.is_empty() && !str_entries.is_empty() {
        return Ok(Err(format!(
            "{loc} mixes array and object keys in the same table"
        )));
    }

    if !int_entries.is_empty() {
        int_entries.sort_by_key(|(idx, _)| *idx);
        let expected_len = int_entries.len();
        let is_contiguous = int_entries
            .iter()
            .enumerate()
            .all(|(pos, (idx, _))| *idx == (pos as i64) + 1);
        if !is_contiguous {
            return Ok(Err(format!(
                "{loc} has non-contiguous integer array keys (expected 1..={expected_len})"
            )));
        }
        let mut arr = Vec::with_capacity(expected_len);
        for (idx, v) in int_entries {
            let child = match lua_value_to_json(
                v,
                &format!("{loc}[{idx}]"),
                depth + 1,
                node_budget,
                byte_budget,
            )? {
                Ok(c) => c,
                Err(msg) => return Ok(Err(msg)),
            };
            arr.push(child);
        }
        return Ok(Ok(serde_json::Value::Array(arr)));
    }

    let mut obj = serde_json::Map::with_capacity(str_entries.len());
    for (k, v) in str_entries {
        if let Err(msg) = charge_json_bytes(byte_budget, k.len(), loc) {
            return Ok(Err(msg));
        }
        let child = match lua_value_to_json(
            v,
            &format!("{loc}.{k}"),
            depth + 1,
            node_budget,
            byte_budget,
        )? {
            Ok(c) => c,
            Err(msg) => return Ok(Err(msg)),
        };
        obj.insert(k, child);
    }
    Ok(Ok(serde_json::Value::Object(obj)))
}
