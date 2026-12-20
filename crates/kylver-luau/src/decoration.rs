// SPDX-License-Identifier: MIT

//! Sandboxed `.luau` declarative window decoration plugin runtime and multi-root registry.
//!
//! Supports two authoring tiers under one `manifest.toml` (`kind = "decoration"`):
//! 1. **Pure declarative cascade (`base` + ordered `rules`)**: lowered once at load/hot-reload
//!    time into a pure-Rust [`CompiledDecorationSet`]. Pure declarative packs drop their Luau VM
//!    immediately after loading and evaluate with zero per-frame scripting overhead.
//! 2. **Optional `resolve(ctx)` escape hatch**: evaluated inside a sandboxed, time-budgeted Luau
//!    VM and memoized per `(window_id, state_fingerprint, theme_revision)`.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::Duration,
};

use kylver_core::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderPlacement,
    BorderWidths, ColorRef, CompiledDecorationSet, CornerRadiusSpec, DecorationPatch,
    DecorationProvider, DecorationRule, DecorationSpec, DecorationStyle, DecorationTransitionSpec,
    GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind, GradientStopSpec,
    MAX_DECORATION_BORDERS, MAX_DECORATION_GLOWS, MAX_DECORATION_GRADIENT_STOPS,
    MAX_DECORATION_RULES, MAX_DECORATION_SHADOWS, RadiusKind, RulePredicate, ShadowLayerSpec,
    StringMatcher, WindowDecorationContext, WindowId,
};
use kylver_tokens::{DEFAULT_DECORATION_ID, Rgba};
use mlua::{Function, Lua, Table, Value};
use tracing::{info, warn};

use crate::{
    error::LuauError,
    manifest::{DefaultValue, PluginKind, PluginManifest},
    sandbox::{DEFAULT_DECORATION_BUDGET, create_sandboxed_vm, run_with_budget},
};

mod parse;
use parse::{parse_compiled_set, parse_decoration_patch};

/// Default bundled neon gradient/glow decoration pack identifier.
pub const NEON_DECORATION_ID: &str = "kylver.neon";
/// Default bundled minimal 1px hairline decoration pack identifier.
pub const MINIMAL_DECORATION_ID: &str = "kylver.minimal";

const CANONICAL_DECORATION_ORDER: [&str; 3] = [
    DEFAULT_DECORATION_ID,
    NEON_DECORATION_ID,
    MINIMAL_DECORATION_ID,
];

const MODULE_KEY: &str = "__kylver_decoration_module";
const MAX_RESOLVE_CACHE_ENTRIES: usize = 256;

/// A loaded, sandboxed `.luau` window decoration pack.
pub struct LuauDecorationPlugin {
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    compiled: CompiledDecorationSet,
    dynamic_vm: Option<Lua>,
    budget: Duration,
    resolve_cache: HashMap<WindowId, (u64, u64, DecorationSpec)>,
}

impl LuauDecorationPlugin {
    /// Loads and lowers a decoration plugin from a directory containing `manifest.toml` and its
    /// entry `.luau` script.
    ///
    /// # Errors
    /// Returns [`LuauError`] if the manifest is invalid, the `.luau` script fails to compile or
    /// exceeds the execution budget, or any declarative field is malformed.
    pub fn load_dir(plugin_dir: &Path) -> Result<Self, LuauError> {
        Self::load_dir_with_budget(plugin_dir, DEFAULT_DECORATION_BUDGET)
    }

    /// Loads a decoration plugin with a custom per-invocation execution budget.
    ///
    /// # Errors
    /// Returns [`LuauError`] on manifest, compilation, sandbox, or schema errors.
    pub fn load_dir_with_budget(plugin_dir: &Path, budget: Duration) -> Result<Self, LuauError> {
        let manifest_path = plugin_dir.join("manifest.toml");
        let manifest = PluginManifest::from_file(&manifest_path)?;
        if manifest.kind != PluginKind::Decoration {
            return Err(LuauError::InvalidManifest {
                id: manifest.id,
                message: format!("expected kind = \"decoration\", got {:?}", manifest.kind),
            });
        }

        let entry_path = manifest.entry_path(plugin_dir);
        let source = std::fs::read_to_string(&entry_path).map_err(|source| LuauError::Io {
            path: entry_path.clone(),
            source,
        })?;

        let lua = create_sandboxed_vm(&manifest.id)?;
        let (compiled, has_resolve) = run_with_budget(&lua, &manifest.id, budget, || {
            let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
            let value: Value = lua.load(&source).set_name(&chunk_name).eval()?;
            let Value::Table(module) = value else {
                return Err(mlua::Error::RuntimeError(format!(
                    "decoration plugin must return a module table, got {}",
                    value.type_name()
                )));
            };

            let compiled = parse_compiled_set(&manifest.id, &module)?;
            let has_resolve = matches!(module.get::<Value>("resolve")?, Value::Function(_));
            if has_resolve {
                lua.set_named_registry_value(MODULE_KEY, module)?;
            }
            Ok((compiled, has_resolve))
        })?;

        Ok(Self {
            manifest,
            plugin_dir: plugin_dir.to_path_buf(),
            compiled,
            dynamic_vm: has_resolve.then_some(lua),
            budget,
            resolve_cache: HashMap::new(),
        })
    }

    /// Returns the plugin's parsed manifest.
    #[must_use]
    pub const fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Returns the directory this plugin was loaded from.
    #[must_use]
    pub fn plugin_dir(&self) -> &Path {
        &self.plugin_dir
    }

    /// Returns `true` if this pack exports a dynamic `resolve(ctx)` Luau function in addition to
    /// its compiled static `base` + `rules` cascade.
    #[must_use]
    pub const fn has_dynamic_resolver(&self) -> bool {
        self.dynamic_vm.is_some()
    }

    /// Returns the pure-Rust compiled `base` + `rules` cascade.
    #[must_use]
    pub const fn compiled_set(&self) -> &CompiledDecorationSet {
        &self.compiled
    }

    /// Clears the per-window dynamic `resolve(ctx)` memoization cache.
    pub fn clear_cache(&mut self) {
        self.resolve_cache.clear();
    }

    /// Resolves the [`DecorationSpec`] for `ctx` at `theme_revision`, running the pure-Rust
    /// cascade and (when present) the memoized, sandboxed `resolve(ctx)` override.
    ///
    /// # Errors
    /// Returns [`LuauError`] if an exported `resolve(ctx)` hook fails or exceeds the budget.
    pub fn resolve_spec(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        theme_revision: u64,
    ) -> Result<DecorationSpec, LuauError> {
        let Some(lua) = self.dynamic_vm.as_ref() else {
            return Ok(self.compiled.evaluate(ctx));
        };

        let fingerprint = ctx.state_fingerprint();
        if let Some((_, _, spec)) = self
            .resolve_cache
            .get(&ctx.window_id)
            .filter(|(fp, rev, _)| *fp == fingerprint && *rev == theme_revision)
        {
            return Ok(spec.clone());
        }

        let mut spec = self.compiled.evaluate(ctx);
        let plugin_id = self.manifest.id.clone();
        let defaults = &self.manifest.defaults;

        let patch_opt = run_with_budget(lua, &plugin_id, self.budget, || {
            let module: Table = lua.named_registry_value(MODULE_KEY)?;
            let resolve_fn: Function = module.get("resolve")?;
            let lua_ctx = build_decoration_ctx(lua, ctx, defaults)?;
            let raw: Value = resolve_fn.call(lua_ctx)?;
            match raw {
                Value::Nil => Ok(None),
                Value::Table(tbl) => Ok(Some(parse_decoration_patch(&plugin_id, &tbl)?)),
                other => Err(mlua::Error::RuntimeError(format!(
                    "decoration plugin `{plugin_id}` resolve(ctx) must return a table or nil, got {}",
                    other.type_name()
                ))),
            }
        })?;

        if let Some(patch) = patch_opt {
            spec.apply_patch(&patch);
            spec = spec.sanitized();
        }

        if self.resolve_cache.len() >= MAX_RESOLVE_CACHE_ENTRIES {
            self.resolve_cache.clear();
        }
        self.resolve_cache
            .insert(ctx.window_id, (fingerprint, theme_revision, spec.clone()));
        Ok(spec)
    }
}

impl DecorationProvider for LuauDecorationPlugin {
    fn resolve(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        theme_revision: u64,
    ) -> DecorationSpec {
        match self.resolve_spec(ctx, theme_revision) {
            Ok(spec) => spec,
            Err(err) => {
                warn!(
                    plugin_id = %self.manifest.id,
                    error = %err,
                    "Luau decoration resolve(ctx) error; falling back to compiled static cascade"
                );
                self.compiled.evaluate(ctx)
            }
        }
    }
}

/// Multi-root discovery registry for `.luau` window decoration packs with last-known-good
/// hot-reload preservation and safe built-in Rust fallback.
pub struct DecorationPluginRegistry {
    roots: Vec<PathBuf>,
    discovered: BTreeMap<String, PathBuf>,
    loaded: BTreeMap<String, LuauDecorationPlugin>,
    active_id: String,
    fallback: CompiledDecorationSet,
    revision: u64,
}

impl DecorationPluginRegistry {
    /// Discovers decoration packs across `roots` in increasing precedence order (later roots
    /// shadow earlier roots by `manifest.id`), preloads every valid pack, and activates
    /// `preferred_id` (defaulting to `"kylver.default"`).
    #[must_use]
    pub fn discover(roots: Vec<PathBuf>, preferred_id: Option<&str>) -> Self {
        let active_id = preferred_id.unwrap_or(DEFAULT_DECORATION_ID).to_owned();
        let mut registry = Self {
            roots,
            discovered: BTreeMap::new(),
            loaded: BTreeMap::new(),
            active_id,
            fallback: CompiledDecorationSet::builtin_default(),
            revision: 1,
        };
        registry.rescan_and_reload();
        registry
    }

    /// Returns the standard decoration search roots in ascending precedence order:
    /// 1. `$XDG_DATA_DIRS` entries (reversed, e.g. `/usr/share/kylver/decorations`,
    ///    `/usr/local/share/kylver/decorations`)
    /// 2. `<exe_dir>/../share/kylver/decorations` (relocatable prefix installs)
    /// 3. `$XDG_DATA_HOME/kylver/decorations` (fallback `~/.local/share/kylver/decorations`)
    /// 4. In-repo development tree (`<exe_dir>/../../decorations`, `./decorations`)
    /// 5. `$KYLVER_DECORATIONS_DIR` (if set and non-empty)
    /// 6. Explicit CLI/caller override (`explicit_dir`, if provided)
    /// 7. `$XDG_CONFIG_HOME/kylver/decorations` (fallback `~/.config/kylver/decorations`)
    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let env = kylver_tokens::XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_DECORATIONS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::default_roots_with(&env, env_dir.as_deref(), explicit_dir)
    }

    /// Deterministic helper backing [`Self::default_roots`] for isolated unit tests.
    #[must_use]
    pub fn default_roots_with(
        env: &kylver_tokens::XdgEnv,
        env_dir: Option<&Path>,
        explicit_dir: Option<&Path>,
    ) -> Vec<PathBuf> {
        kylver_tokens::kylver_layered_asset_dirs(env, "decorations", env_dir, explicit_dir, true)
    }

    /// Returns all configured search roots (for attaching a [`crate::PluginWatcher`]).
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Returns the currently active decoration pack ID.
    #[must_use]
    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    /// Returns the monotonic registry revision (bumped on reload or active pack change).
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns `true` if the active decoration pack is backed by a loaded `.luau` plugin rather
    /// than the built-in Rust fallback.
    #[must_use]
    pub fn is_plugin_loaded(&self) -> bool {
        self.loaded.contains_key(&self.active_id)
    }

    /// Lists all loaded decoration pack IDs in canonical order (`kylver.default`, `kylver.neon`,
    /// `kylver.minimal`, followed by user packs sorted alphabetically).
    #[must_use]
    pub fn ordered_decoration_ids(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.loaded.len());
        out.extend(
            CANONICAL_DECORATION_ORDER
                .into_iter()
                .filter(|id| self.loaded.contains_key(*id))
                .map(str::to_owned),
        );
        out.extend(
            self.loaded
                .keys()
                .filter(|id| !CANONICAL_DECORATION_ORDER.contains(&id.as_str()))
                .cloned(),
        );
        if out.is_empty() {
            out.push(self.active_id.clone());
        }
        out
    }

    /// Resolves a short alias (such as `"neon"` -> `"kylver.neon"`) or exact pack ID against
    /// discovered/loaded packs.
    #[must_use]
    pub fn resolve_id(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if self.loaded.contains_key(trimmed) || self.discovered.contains_key(trimmed) {
            return Some(trimmed.to_owned());
        }
        let prefixed = format!("kylver.{trimmed}");
        if self.loaded.contains_key(&prefixed) || self.discovered.contains_key(&prefixed) {
            return Some(prefixed);
        }
        None
    }

    /// Switches the active decoration pack by exact ID or short alias.
    ///
    /// # Errors
    /// Returns [`LuauError`] if no matching pack exists or loading fails.
    pub fn set_active(&mut self, raw_id: &str) -> Result<String, LuauError> {
        let canonical = self
            .resolve_id(raw_id)
            .ok_or_else(|| LuauError::InvalidManifest {
                id: raw_id.to_owned(),
                message: "decoration pack not found in search roots".to_owned(),
            })?;

        if !self.loaded.contains_key(&canonical)
            && let Some(dir) = self.discovered.get(&canonical).cloned()
        {
            let plugin = LuauDecorationPlugin::load_dir(&dir)?;
            self.loaded.insert(canonical.clone(), plugin);
        }

        if self.active_id != canonical {
            self.active_id = canonical.clone();
            self.revision = self.revision.saturating_add(1);
        }
        info!(decoration_id = %self.active_id, "activated Luau decoration pack");
        Ok(canonical)
    }

    /// Synchronizes the active pack to a theme-requested `decoration_id` without failing if the
    /// requested pack is not installed (logs a warning and keeps the current/fallback pack).
    pub fn sync_from_theme(&mut self, decoration_id: &str) -> bool {
        let Some(canonical) = self.resolve_id(decoration_id) else {
            if decoration_id != self.active_id {
                warn!(
                    requested = %decoration_id,
                    active = %self.active_id,
                    "theme requested unknown decoration pack; keeping active pack"
                );
            }
            return false;
        };
        if canonical == self.active_id {
            return false;
        }
        self.set_active(&canonical).is_ok()
    }

    fn discover_packs(&mut self) {
        self.discovered.clear();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(id) = decoration_id(&path) {
                    self.discovered.insert(id, path);
                }
            }
        }
    }

    /// Rescans all search roots and reloads every discovered decoration pack.
    ///
    /// Preserves the last-known-good plugin for any pack whose edited `.luau` or `manifest.toml`
    /// fails to compile/validate during a live edit.
    pub fn rescan_and_reload(&mut self) {
        self.discover_packs();
        let mut next_loaded = BTreeMap::new();
        for (id, dir) in &self.discovered {
            match LuauDecorationPlugin::load_dir(dir) {
                Ok(plugin) => {
                    info!(
                        plugin_id = %plugin.manifest().id,
                        dynamic = plugin.has_dynamic_resolver(),
                        dir = %dir.display(),
                        "loaded Luau decoration pack"
                    );
                    next_loaded.insert(id.clone(), plugin);
                }
                Err(err) => {
                    warn!(
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau decoration pack; preserving last-known-good if available"
                    );
                    if let Some(previous) = self.loaded.remove(id) {
                        next_loaded.insert(id.clone(), previous);
                    }
                }
            }
        }

        self.loaded = next_loaded;
        self.revision = self.revision.saturating_add(1);

        if !self.loaded.contains_key(&self.active_id) {
            warn!(
                plugin_id = %self.active_id,
                roots = ?self.roots,
                "active Luau decoration pack not found; using built-in Rust fallback"
            );
        }
    }
}

impl DecorationProvider for DecorationPluginRegistry {
    fn resolve(
        &mut self,
        ctx: &WindowDecorationContext<'_>,
        theme_revision: u64,
    ) -> DecorationSpec {
        if let Some(plugin) = self.loaded.get_mut(&self.active_id) {
            return plugin.resolve(ctx, theme_revision);
        }
        self.fallback.evaluate(ctx)
    }
}

fn decoration_id(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    let manifest_path = path.join("manifest.toml");
    if !manifest_path.is_file() {
        return None;
    }
    match PluginManifest::from_file(&manifest_path) {
        Ok(manifest) if manifest.kind == PluginKind::Decoration => Some(manifest.id),
        Ok(_) => None,
        Err(err) => {
            warn!(
                path = %manifest_path.display(),
                error = %err,
                "skipping invalid decoration manifest"
            );
            None
        }
    }
}

fn build_decoration_ctx(
    lua: &Lua,
    ctx: &WindowDecorationContext<'_>,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("id", ctx.window_id.0)?;
    tbl.set("focused", ctx.focused)?;
    tbl.set("grabbed", ctx.grabbed)?;
    tbl.set("drop_target", ctx.drop_target)?;
    tbl.set("floating", ctx.floating)?;
    tbl.set("tiled", !ctx.floating && !ctx.fullscreen)?;
    tbl.set("fullscreen", ctx.fullscreen)?;
    tbl.set("urgent", ctx.urgent)?;
    tbl.set("solo", ctx.window_count == 1)?;
    tbl.set("xwayland", ctx.xwayland)?;
    tbl.set("is_light", ctx.is_light)?;
    tbl.set(
        "decoration_style",
        decoration_style_str(ctx.decoration_style),
    )?;
    tbl.set("layout_id", ctx.layout_id)?;
    tbl.set("workspace", ctx.workspace)?;
    tbl.set("window_count", ctx.window_count)?;
    tbl.set("app_id", ctx.app_id)?;
    tbl.set("title", ctx.title)?;
    tbl.set("in_overview", ctx.in_overview)?;
    tbl.set("overview_selected", ctx.overview_selected)?;
    tbl.set("overview_hovered", ctx.overview_hovered)?;
    tbl.set("scale", f64::from(ctx.scale))?;

    let defaults_tbl = lua.create_table()?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => defaults_tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => defaults_tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => defaults_tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => defaults_tbl.set(k.as_str(), s.as_str())?,
        }
    }
    tbl.set("defaults", defaults_tbl)?;
    Ok(tbl)
}

const fn decoration_style_str(style: DecorationStyle) -> &'static str {
    match style {
        DecorationStyle::None => "none",
        DecorationStyle::TilingBorder => "tiling_border",
        DecorationStyle::TabStrip => "tab_strip",
        DecorationStyle::FloatingTitlebar => "floating_titlebar",
    }
}

#[cfg(test)]
mod tests;
