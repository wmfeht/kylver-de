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
        if let Some((cached_fp, cached_rev, cached_spec)) = self.resolve_cache.get(&ctx.window_id)
            && *cached_fp == fingerprint
            && *cached_rev == theme_revision
        {
            return Ok(cached_spec.clone());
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
        for &canonical in &CANONICAL_DECORATION_ORDER {
            if self.loaded.contains_key(canonical) {
                out.push(canonical.to_owned());
            }
        }
        for id in self.loaded.keys() {
            if !CANONICAL_DECORATION_ORDER.contains(&id.as_str()) {
                out.push(id.clone());
            }
        }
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

    /// Rescans all search roots and reloads every discovered decoration pack.
    ///
    /// Preserves the last-known-good plugin for any pack whose edited `.luau` or `manifest.toml`
    /// fails to compile/validate during a live edit.
    pub fn rescan_and_reload(&mut self) {
        self.discovered.clear();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let manifest_path = path.join("manifest.toml");
                if !manifest_path.is_file() {
                    continue;
                }
                match PluginManifest::from_file(&manifest_path) {
                    Ok(manifest) if manifest.kind == PluginKind::Decoration => {
                        self.discovered.insert(manifest.id, path);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        warn!(
                            path = %manifest_path.display(),
                            error = %err,
                            "skipping invalid decoration manifest"
                        );
                    }
                }
            }
        }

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

fn parse_compiled_set(plugin_id: &str, module: &Table) -> mlua::Result<CompiledDecorationSet> {
    let mut base = DecorationSpec::default();

    if let Some(base_tbl) = module.get::<Option<Table>>("base")? {
        let patch = parse_decoration_patch(plugin_id, &base_tbl)?;
        base.apply_patch(&patch);
    } else {
        // Ergonomic shorthand: allow putting `border`/`shadows`/`glow`/`radius` directly on the
        // returned table when `base` is omitted.
        let root_patch = parse_decoration_patch(plugin_id, module)?;
        base.apply_patch(&root_patch);
    }

    let mut rules = Vec::new();
    if let Some(rules_tbl) = module.get::<Option<Table>>("rules")? {
        for pair in rules_tbl.sequence_values::<Table>() {
            if rules.len() >= MAX_DECORATION_RULES {
                break;
            }
            let rule_tbl = pair?;
            let when = match rule_tbl.get::<Option<Table>>("when")? {
                Some(when_tbl) => parse_predicate(plugin_id, &when_tbl)?,
                None => RulePredicate::default(),
            };
            let patch = parse_decoration_patch(plugin_id, &rule_tbl)?;
            rules.push(DecorationRule { when, patch });
        }
    }

    Ok(CompiledDecorationSet { base, rules }.sanitized())
}

fn parse_predicate(plugin_id: &str, tbl: &Table) -> mlua::Result<RulePredicate> {
    let decoration_styles = match tbl.get::<Value>("decoration_style")? {
        Value::Nil => None,
        Value::String(s) => Some(vec![parse_decoration_style(plugin_id, &s.to_str()?)?]),
        Value::Table(list) => {
            let mut styles = Vec::new();
            for item in list.sequence_values::<String>() {
                styles.push(parse_decoration_style(plugin_id, &item?)?);
            }
            Some(styles)
        }
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `when.decoration_style` expects string or list, got {}",
                other.type_name()
            )));
        }
    };

    let workspaces = match tbl.get::<Value>("workspace")? {
        Value::Nil => None,
        Value::Integer(i) if i >= 1 => Some(vec![u32::try_from(i).unwrap_or(1)]),
        Value::Number(n) if n.is_finite() && n >= 1.0 => Some(vec![n.round() as u32]),
        Value::Table(list) => {
            let mut ids = Vec::new();
            for v in list.sequence_values::<i64>() {
                let id = v?;
                if id >= 1 {
                    ids.push(u32::try_from(id).unwrap_or(1));
                }
            }
            Some(ids)
        }
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `when.workspace` expects integer or list, got {}",
                other.type_name()
            )));
        }
    };

    Ok(RulePredicate {
        focused: tbl.get("focused")?,
        grabbed: tbl.get("grabbed")?,
        drop_target: tbl.get("drop_target")?,
        floating: tbl.get("floating")?,
        tiled: tbl.get("tiled")?,
        fullscreen: tbl.get("fullscreen")?,
        urgent: tbl.get("urgent")?,
        solo: tbl.get("solo")?,
        xwayland: tbl.get("xwayland")?,
        is_light: tbl.get("is_light")?,
        decoration_styles,
        layout_ids: parse_string_matchers(plugin_id, tbl, "layout_id")?,
        app_ids: parse_string_matchers(plugin_id, tbl, "app_id")?,
        titles: parse_string_matchers(plugin_id, tbl, "title")?,
        workspaces,
    })
}

fn parse_string_matchers(
    plugin_id: &str,
    tbl: &Table,
    key: &str,
) -> mlua::Result<Option<Vec<StringMatcher>>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(vec![StringMatcher::new(s.to_str()?.to_owned())])),
        Value::Table(list) => {
            let mut out = Vec::new();
            for item in list.sequence_values::<String>() {
                out.push(StringMatcher::new(item?));
            }
            Ok(Some(out))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: `when.{key}` expects string or list, got {}",
            other.type_name()
        ))),
    }
}

fn parse_decoration_style(plugin_id: &str, raw: &str) -> mlua::Result<DecorationStyle> {
    match raw {
        "none" => Ok(DecorationStyle::None),
        "tiling_border" => Ok(DecorationStyle::TilingBorder),
        "tab_strip" => Ok(DecorationStyle::TabStrip),
        "floating_titlebar" => Ok(DecorationStyle::FloatingTitlebar),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown decoration_style `{other}`"
        ))),
    }
}

fn parse_decoration_patch(plugin_id: &str, tbl: &Table) -> mlua::Result<DecorationPatch> {
    let enabled: Option<bool> = tbl.get("enabled")?;
    let radius = match tbl.get::<Value>("radius")? {
        Value::Nil => None,
        v => Some(parse_radius(plugin_id, v)?),
    };

    let borders = if let Some(list) = tbl.get::<Option<Table>>("borders")? {
        Some(parse_border_list(plugin_id, &list)?)
    } else {
        match tbl.get::<Value>("border")? {
            Value::Nil => None,
            Value::Boolean(false) => Some(Vec::new()),
            Value::Boolean(true) => Some(vec![BorderLayerSpec::default()]),
            Value::Table(b_tbl) => {
                if is_sequence_of_tables(&b_tbl)? {
                    Some(parse_border_list(plugin_id, &b_tbl)?)
                } else {
                    Some(vec![parse_border_layer(plugin_id, &b_tbl)?])
                }
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: `border` expects table or bool, got {}",
                    other.type_name()
                )));
            }
        }
    };

    let shadows = if let Some(list) = tbl.get::<Option<Table>>("shadows")? {
        Some(parse_shadow_list(plugin_id, &list)?)
    } else {
        match tbl.get::<Value>("shadow")? {
            Value::Nil => None,
            Value::Boolean(false) => Some(Vec::new()),
            Value::Boolean(true) => Some(vec![ShadowLayerSpec::default()]),
            Value::Table(s_tbl) => {
                if is_sequence_of_tables(&s_tbl)? {
                    Some(parse_shadow_list(plugin_id, &s_tbl)?)
                } else {
                    Some(vec![parse_shadow_layer(plugin_id, &s_tbl)?])
                }
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: `shadow` expects table or bool, got {}",
                    other.type_name()
                )));
            }
        }
    };

    let glows = if let Some(list) = tbl.get::<Option<Table>>("glows")? {
        Some(parse_glow_list(plugin_id, &list)?)
    } else {
        match tbl.get::<Value>("glow")? {
            Value::Nil => None,
            Value::Boolean(false) => Some(Vec::new()),
            Value::Boolean(true) => Some(vec![GlowLayerSpec::default()]),
            Value::Table(g_tbl) => {
                if g_tbl.raw_len() == 0 && !table_has_any_key(&g_tbl)? {
                    Some(Vec::new())
                } else if is_sequence_of_tables(&g_tbl)? {
                    Some(parse_glow_list(plugin_id, &g_tbl)?)
                } else {
                    Some(vec![parse_glow_layer(plugin_id, &g_tbl)?])
                }
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: `glow` expects table or bool, got {}",
                    other.type_name()
                )));
            }
        }
    };

    let transition = match tbl.get::<Value>("transition")? {
        Value::Nil => None,
        Value::Boolean(enabled) => Some(DecorationTransitionSpec {
            enabled,
            stiffness: None,
            damping: None,
        }),
        Value::Table(t_tbl) => Some(DecorationTransitionSpec {
            enabled: t_tbl.get::<Option<bool>>("enabled")?.unwrap_or(true),
            stiffness: opt_f32(&t_tbl, "stiffness")?,
            damping: opt_f32(&t_tbl, "damping")?,
        }),
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `transition` expects table or bool, got {}",
                other.type_name()
            )));
        }
    };

    Ok(DecorationPatch {
        enabled,
        radius,
        borders,
        shadows,
        glows,
        transition,
    }
    .sanitized())
}

fn parse_radius(plugin_id: &str, value: Value) -> mlua::Result<CornerRadiusSpec> {
    match value {
        Value::Integer(i) => Ok(CornerRadiusSpec::uniform(i as f32)),
        Value::Number(n) => Ok(CornerRadiusSpec::uniform(n as f32)),
        Value::Table(tbl) => {
            let continuous = tbl.get::<Option<bool>>("continuous")?.unwrap_or(true);
            let scale_with_roundness = tbl
                .get::<Option<bool>>("scale_with_roundness")?
                .unwrap_or(true);

            if tbl.get::<Option<String>>("token")?.is_some() {
                let scale = opt_f32(&tbl, "scale")?.unwrap_or(2.0);
                return Ok(CornerRadiusSpec {
                    kind: RadiusKind::TokenScaled { scale },
                    continuous,
                    scale_with_roundness,
                });
            }

            if tbl.raw_len() >= 4 {
                let tl = read_seq_f32(&tbl, 1, 0.0)?;
                let tr = read_seq_f32(&tbl, 2, tl)?;
                let br = read_seq_f32(&tbl, 3, tl)?;
                let bl = read_seq_f32(&tbl, 4, tr)?;
                return Ok(CornerRadiusSpec {
                    kind: RadiusKind::Fixed([tl, tr, br, bl]),
                    continuous,
                    scale_with_roundness,
                });
            }

            if let Some(all) = opt_f32(&tbl, "all")? {
                return Ok(CornerRadiusSpec {
                    kind: RadiusKind::Fixed([all; 4]),
                    continuous,
                    scale_with_roundness,
                });
            }

            let tl = opt_f32(&tbl, "tl")?.unwrap_or(0.0);
            let tr = opt_f32(&tbl, "tr")?.unwrap_or(tl);
            let br = opt_f32(&tbl, "br")?.unwrap_or(tl);
            let bl = opt_f32(&tbl, "bl")?.unwrap_or(tr);
            Ok(CornerRadiusSpec {
                kind: RadiusKind::Fixed([tl, tr, br, bl]),
                continuous,
                scale_with_roundness,
            })
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: `radius` expects number or table, got {}",
            other.type_name()
        ))),
    }
}

fn parse_border_list(plugin_id: &str, tbl: &Table) -> mlua::Result<Vec<BorderLayerSpec>> {
    let mut out = Vec::new();
    for item in tbl.sequence_values::<Table>() {
        if out.len() >= MAX_DECORATION_BORDERS {
            break;
        }
        out.push(parse_border_layer(plugin_id, &item?)?);
    }
    Ok(out)
}

fn parse_border_layer(plugin_id: &str, tbl: &Table) -> mlua::Result<BorderLayerSpec> {
    let enabled = tbl.get::<Option<bool>>("enabled")?.unwrap_or(true);
    let widths = match tbl.get::<Value>("width")? {
        Value::Nil => BorderWidths::Uniform(2.0),
        Value::Integer(i) => BorderWidths::Uniform(i as f32),
        Value::Number(n) => BorderWidths::Uniform(n as f32),
        Value::Table(w_tbl) => BorderWidths::Sides {
            top: opt_f32(&w_tbl, "top")?.unwrap_or(0.0),
            right: opt_f32(&w_tbl, "right")?.unwrap_or(0.0),
            bottom: opt_f32(&w_tbl, "bottom")?.unwrap_or(0.0),
            left: opt_f32(&w_tbl, "left")?.unwrap_or(0.0),
        },
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `border.width` expects number or table, got {}",
                other.type_name()
            )));
        }
    };

    let placement = match tbl.get::<Option<String>>("placement")?.as_deref() {
        None | Some("outside") => BorderPlacement::Outside,
        Some("center") => BorderPlacement::Center,
        Some("inside") => BorderPlacement::Inside,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown border.placement `{other}`"
            )));
        }
    };

    let inset = opt_f32(tbl, "inset")?.unwrap_or(0.0);
    let opacity = opt_f32(tbl, "opacity")?.unwrap_or(1.0);

    let paint = if let Some(grad_tbl) = tbl.get::<Option<Table>>("gradient")? {
        BorderPaint::Gradient(parse_gradient(plugin_id, &grad_tbl)?)
    } else {
        match tbl.get::<Value>("color")? {
            Value::Nil => BorderPaint::Solid(ColorRef::token("border.subtle")),
            v => BorderPaint::Solid(parse_color_ref(plugin_id, v)?),
        }
    };

    let style_str = tbl.get::<Option<String>>("style")?;
    let dash = if style_str.as_deref() == Some("dashed")
        || tbl.get::<Value>("dash")?.is_number()
        || tbl.get::<Value>("dash")?.is_integer()
    {
        Some(BorderDashSpec {
            dash: opt_f32(tbl, "dash")?.unwrap_or(8.0),
            gap: opt_f32(tbl, "gap")?.unwrap_or(6.0),
            phase: opt_f32(tbl, "phase")?.unwrap_or(0.0),
            speed: opt_f32(tbl, "speed")?.unwrap_or(0.0),
        })
    } else {
        None
    };

    Ok(BorderLayerSpec {
        enabled,
        widths,
        placement,
        inset,
        paint,
        dash,
        opacity,
    }
    .sanitized())
}

fn parse_gradient(plugin_id: &str, tbl: &Table) -> mlua::Result<BorderGradientSpec> {
    let kind = match tbl.get::<Option<String>>("kind")?.as_deref() {
        None | Some("linear") => GradientKind::Linear,
        Some("conic") => GradientKind::Conic,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown gradient.kind `{other}`"
            )));
        }
    };

    let angle_deg = opt_f32(tbl, "angle_deg")?
        .or(opt_f32(tbl, "angle")?)
        .unwrap_or(90.0);
    let speed_deg_per_sec = opt_f32(tbl, "speed_deg_per_sec")?
        .or(opt_f32(tbl, "speed")?)
        .unwrap_or(0.0);

    let stops_tbl: Table = tbl.get("stops")?;
    let mut stops = Vec::new();
    let count = stops_tbl.raw_len();
    for (idx, item) in stops_tbl.sequence_values::<Value>().enumerate() {
        if stops.len() >= MAX_DECORATION_GRADIENT_STOPS {
            break;
        }
        let val = item?;
        let default_pos = if count > 1 {
            (idx as f32) / ((count - 1) as f32)
        } else {
            0.0
        };
        match val {
            Value::Table(stop_tbl) => {
                if stop_tbl.get::<Option<Value>>("color")?.is_some() {
                    let pos = opt_f32(&stop_tbl, "pos")?.unwrap_or(default_pos);
                    let color = parse_color_ref(plugin_id, stop_tbl.get("color")?)?;
                    stops.push(GradientStopSpec { pos, color });
                } else {
                    // Treat as a ColorRef table directly (`{ token = "...", alpha = ... }`)
                    let color = parse_color_ref(plugin_id, Value::Table(stop_tbl))?;
                    stops.push(GradientStopSpec {
                        pos: default_pos,
                        color,
                    });
                }
            }
            other => {
                let color = parse_color_ref(plugin_id, other)?;
                stops.push(GradientStopSpec {
                    pos: default_pos,
                    color,
                });
            }
        }
    }

    Ok(BorderGradientSpec {
        kind,
        angle_deg,
        speed_deg_per_sec,
        stops,
    }
    .sanitized())
}

fn parse_shadow_list(plugin_id: &str, tbl: &Table) -> mlua::Result<Vec<ShadowLayerSpec>> {
    let mut out = Vec::new();
    for item in tbl.sequence_values::<Table>() {
        if out.len() >= MAX_DECORATION_SHADOWS {
            break;
        }
        out.push(parse_shadow_layer(plugin_id, &item?)?);
    }
    Ok(out)
}

fn parse_shadow_layer(plugin_id: &str, tbl: &Table) -> mlua::Result<ShadowLayerSpec> {
    let enabled = tbl.get::<Option<bool>>("enabled")?.unwrap_or(true);
    let x = opt_f32(tbl, "x")?.unwrap_or(0.0);
    let y = opt_f32(tbl, "y")?.unwrap_or(8.0);
    let blur = opt_f32(tbl, "blur")?.unwrap_or(20.0);
    let spread = opt_f32(tbl, "spread")?.unwrap_or(0.0);
    let opacity = opt_f32(tbl, "opacity")?.unwrap_or(0.38);
    let punch_out = tbl.get::<Option<bool>>("punch_out")?.unwrap_or(true);
    let color = match tbl.get::<Value>("color")? {
        Value::Nil => ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
        v => parse_color_ref(plugin_id, v)?,
    };

    Ok(ShadowLayerSpec {
        enabled,
        x,
        y,
        blur,
        spread,
        color,
        opacity,
        punch_out,
    }
    .sanitized())
}

fn parse_glow_list(plugin_id: &str, tbl: &Table) -> mlua::Result<Vec<GlowLayerSpec>> {
    let mut out = Vec::new();
    for item in tbl.sequence_values::<Table>() {
        if out.len() >= MAX_DECORATION_GLOWS {
            break;
        }
        out.push(parse_glow_layer(plugin_id, &item?)?);
    }
    Ok(out)
}

fn parse_glow_layer(plugin_id: &str, tbl: &Table) -> mlua::Result<GlowLayerSpec> {
    let enabled = tbl.get::<Option<bool>>("enabled")?.unwrap_or(true);
    let placement = match tbl.get::<Option<String>>("placement")?.as_deref() {
        None | Some("outer") => GlowPlacement::Outer,
        Some("inner") => GlowPlacement::Inner,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown glow.placement `{other}`"
            )));
        }
    };
    let x = opt_f32(tbl, "x")?.unwrap_or(0.0);
    let y = opt_f32(tbl, "y")?.unwrap_or(0.0);
    let blur = opt_f32(tbl, "blur")?.unwrap_or(18.0);
    let spread = opt_f32(tbl, "spread")?.unwrap_or(0.0);
    let opacity = opt_f32(tbl, "opacity")?.unwrap_or(0.26);
    let color = match tbl.get::<Value>("color")? {
        Value::Nil => ColorRef::token("surface.accent"),
        v => parse_color_ref(plugin_id, v)?,
    };
    let pulse = match tbl.get::<Option<Table>>("pulse")? {
        Some(p_tbl) => Some(GlowPulseSpec {
            period_secs: opt_f32(&p_tbl, "period")?
                .or(opt_f32(&p_tbl, "period_secs")?)
                .unwrap_or(3.0),
            min_opacity: opt_f32(&p_tbl, "min_opacity")?.unwrap_or(opacity * 0.5),
            max_opacity: opt_f32(&p_tbl, "max_opacity")?.unwrap_or(opacity),
        }),
        None => None,
    };

    Ok(GlowLayerSpec {
        enabled,
        placement,
        x,
        y,
        blur,
        spread,
        color,
        opacity,
        pulse,
    }
    .sanitized())
}

fn parse_color_ref(plugin_id: &str, value: Value) -> mlua::Result<ColorRef> {
    match value {
        Value::String(s) => {
            let text = s.to_str()?;
            let trimmed = text.trim();
            if trimmed.starts_with('#') {
                let rgba = Rgba::from_hex(trimmed).map_err(|err| {
                    mlua::Error::RuntimeError(format!(
                        "plugin `{plugin_id}`: invalid hex color `{trimmed}`: {err}"
                    ))
                })?;
                Ok(ColorRef::Rgba(rgba))
            } else {
                Ok(ColorRef::token(trimmed))
            }
        }
        Value::Table(tbl) => {
            let name: String = tbl.get("token")?;
            let alpha = opt_f32(&tbl, "alpha")?;
            let lighten = opt_f32(&tbl, "lighten")?.unwrap_or(0.0);
            Ok(ColorRef::Token {
                name,
                alpha,
                lighten,
            }
            .sanitized())
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: expected color string or token table, got {}",
            other.type_name()
        ))),
    }
}

fn is_sequence_of_tables(tbl: &Table) -> mlua::Result<bool> {
    if tbl.raw_len() == 0 {
        return Ok(false);
    }
    Ok(matches!(tbl.raw_get::<Value>(1)?, Value::Table(_)))
}

fn table_has_any_key(tbl: &Table) -> mlua::Result<bool> {
    Ok(tbl.pairs::<Value, Value>().next().is_some())
}

fn opt_f32(tbl: &Table, key: &str) -> mlua::Result<Option<f32>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Integer(i) => Ok(Some(i as f32)),
        Value::Number(n) => Ok(Some(n as f32)),
        other => Err(mlua::Error::RuntimeError(format!(
            "expected numeric field `{key}`, got {}",
            other.type_name()
        ))),
    }
}

fn read_seq_f32(tbl: &Table, index: usize, fallback: f32) -> mlua::Result<f32> {
    match tbl.raw_get::<Value>(index)? {
        Value::Integer(i) => Ok(i as f32),
        Value::Number(n) => {
            let cast = n as f32;
            if cast.is_finite() {
                Ok(cast)
            } else {
                Ok(fallback)
            }
        }
        _ => Ok(fallback),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn write_pack(dir: &Path, id: &str, script: &str) {
        std::fs::create_dir_all(dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
kind = "decoration"
entry = "decoration.luau"
"#
            ),
        )
        .expect("write manifest");
        std::fs::write(dir.join("decoration.luau"), script).expect("write script");
    }

    #[test]
    fn declarative_pack_parses_base_and_rules_and_drops_vm() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("custom");
        write_pack(
            &dir,
            "test.custom",
            r##"
return {
    base = {
        radius = { token = "base_radius", scale = 2.0, continuous = true },
        border = { width = 2, placement = "outside", color = "border.subtle" },
        shadows = {
            { x = 0, y = 8, blur = 20, color = "#000000", opacity = 0.40, punch_out = true },
        },
        glow = {},
    },
    rules = {
        {
            when = { focused = true },
            border = {
                width = 2,
                gradient = {
                    kind = "conic",
                    angle_deg = 45,
                    speed_deg_per_sec = 30,
                    stops = {
                        { pos = 0.0, color = "border.accent" },
                        { pos = 0.5, color = "#cba6f7" },
                        { pos = 1.0, color = "border.accent" },
                    },
                },
            },
            glow = {
                { placement = "outer", blur = 20, spread = 2, color = { token = "surface.accent", alpha = 0.30 } },
                { placement = "inner", blur = 4, color = "border.accent", opacity = 0.15 },
            },
        },
        {
            when = { app_id = { "foot", "*ghostty*" } },
            radius = 12,
        },
        {
            when = { fullscreen = true },
            enabled = false,
        },
    },
}
"##,
        );

        let mut plugin = LuauDecorationPlugin::load_dir(&dir).expect("load declarative pack");
        assert!(
            !plugin.has_dynamic_resolver(),
            "pure declarative pack should drop its Luau VM"
        );

        let ctx = WindowDecorationContext {
            window_id: WindowId(1),
            focused: true,
            app_id: "com.mitchellh.ghostty",
            ..WindowDecorationContext::default()
        };
        let spec = plugin.resolve(&ctx, 1);
        assert!(spec.enabled);
        assert_eq!(spec.radius.kind, RadiusKind::Fixed([12.0; 4]));
        assert_eq!(spec.glows.len(), 2);
        assert!(matches!(
            spec.borders[0].paint,
            BorderPaint::Gradient(BorderGradientSpec {
                kind: GradientKind::Conic,
                ..
            })
        ));
    }

    #[test]
    fn dynamic_resolver_memoizes_and_enforces_budget() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("dyn");
        write_pack(
            &dir,
            "test.dyn",
            r##"
local calls = 0
return {
    base = {
        border = { width = 1, color = "border.subtle" },
    },
    resolve = function(ctx)
        calls = calls + 1
        return {
            border = { width = calls, color = "border.accent" },
        }
    end,
}
"##,
        );

        let mut plugin = LuauDecorationPlugin::load_dir(&dir).expect("load dynamic pack");
        assert!(plugin.has_dynamic_resolver());

        let ctx = WindowDecorationContext {
            window_id: WindowId(7),
            focused: true,
            ..WindowDecorationContext::default()
        };
        let s1 = plugin.resolve(&ctx, 1);
        let s2 = plugin.resolve(&ctx, 1);
        assert_eq!(s1.borders[0].widths, BorderWidths::Uniform(1.0));
        assert_eq!(
            s2.borders[0].widths,
            BorderWidths::Uniform(1.0),
            "identical (context, theme_rev) must hit memo cache"
        );

        let s3 = plugin.resolve(&ctx, 2);
        assert_eq!(
            s3.borders[0].widths,
            BorderWidths::Uniform(2.0),
            "bumped theme_rev must invalidate memo cache"
        );

        // Infinite loop in resolve must abort via budget
        let hang_dir = tmp.path().join("hang");
        write_pack(
            &hang_dir,
            "test.hang",
            r#"
return {
    resolve = function(_ctx)
        while true do end
    end,
}
"#,
        );
        let mut hang =
            LuauDecorationPlugin::load_dir_with_budget(&hang_dir, Duration::from_millis(8))
                .expect("module loads");
        let err = hang
            .resolve_spec(&ctx, 1)
            .expect_err("infinite loop must abort");
        assert!(matches!(err, LuauError::BudgetExceeded { .. }));
    }

    #[test]
    fn registry_shadows_user_packs_and_preserves_last_known_good_on_reload_error() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_root = tmp.path().join("sys");
        let user_root = tmp.path().join("user");
        write_pack(
            &sys_root.join("default"),
            DEFAULT_DECORATION_ID,
            r#"return { base = { border = { width = 1, color = "border.subtle" } } }"#,
        );
        write_pack(
            &user_root.join("default"),
            DEFAULT_DECORATION_ID,
            r#"return { base = { border = { width = 4, color = "border.accent" } } }"#,
        );

        let mut reg = DecorationPluginRegistry::discover(vec![sys_root, user_root.clone()], None);
        assert!(reg.is_plugin_loaded());
        let ctx = WindowDecorationContext::default();
        assert_eq!(
            reg.resolve(&ctx, 1).borders[0].widths,
            BorderWidths::Uniform(4.0)
        );

        // Corrupt the user script and reload -> must keep last-known-good width = 4
        std::fs::write(
            user_root.join("default/decoration.luau"),
            "return {{{ broken",
        )
        .expect("write broken");
        reg.rescan_and_reload();
        assert_eq!(
            reg.resolve(&ctx, 1).borders[0].widths,
            BorderWidths::Uniform(4.0)
        );
    }

    #[test]
    fn bundled_decoration_packs_discover_and_resolve_cleanly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
        let mut reg = DecorationPluginRegistry::discover(vec![root], None);
        assert!(reg.is_plugin_loaded());
        assert_eq!(
            reg.ordered_decoration_ids(),
            vec![
                DEFAULT_DECORATION_ID.to_owned(),
                NEON_DECORATION_ID.to_owned(),
                MINIMAL_DECORATION_ID.to_owned(),
            ]
        );

        let focused = WindowDecorationContext {
            window_id: WindowId(1),
            focused: true,
            ..WindowDecorationContext::default()
        };
        let default_spec = reg.resolve(&focused, 1);
        assert!(default_spec.enabled);
        assert_eq!(default_spec.borders.len(), 1);
        assert_eq!(default_spec.glows.len(), 2);

        // Switch via short alias "neon"
        assert_eq!(
            reg.set_active("neon").expect("set neon"),
            NEON_DECORATION_ID
        );
        let neon_spec = reg.resolve(&focused, 1);
        assert!(matches!(
            neon_spec.borders[0].paint,
            BorderPaint::Gradient(BorderGradientSpec {
                kind: GradientKind::Conic,
                ..
            })
        ));
        assert!(neon_spec.glows[0].pulse.is_some());

        // Switch via short alias "minimal"
        assert_eq!(
            reg.set_active("minimal").expect("set minimal"),
            MINIMAL_DECORATION_ID
        );
        let min_spec = reg.resolve(&focused, 1);
        assert_eq!(min_spec.borders[0].widths, BorderWidths::Uniform(1.0));
        assert!(min_spec.shadows.is_empty());
        assert!(min_spec.glows.is_empty());

        // Every bundled pack's drop_target rule must omit marching-ants dashed borders and use
        // solid 9-slice-eligible borders with pack-appropriate theme-aware glow highlights.
        let drop_ctx = WindowDecorationContext {
            window_id: WindowId(2),
            drop_target: true,
            ..WindowDecorationContext::default()
        };

        reg.set_active("default").expect("set default");
        let default_drop = reg.resolve(&drop_ctx, 1);
        assert_eq!(default_drop.borders.len(), 1);
        assert!(default_drop.borders[0].dash.is_none());
        assert!(matches!(
            default_drop.borders[0].paint,
            BorderPaint::Solid(_)
        ));
        assert_eq!(default_drop.glows.len(), 2);
        assert!(default_drop.glows[0].pulse.is_some());

        reg.set_active("neon").expect("set neon");
        let neon_drop = reg.resolve(&drop_ctx, 1);
        assert_eq!(neon_drop.borders.len(), 2);
        assert!(
            neon_drop
                .borders
                .iter()
                .all(|b| b.dash.is_none() && matches!(b.paint, BorderPaint::Solid(_)))
        );
        assert_eq!(neon_drop.glows.len(), 2);
        assert!(neon_drop.glows[0].pulse.is_some());

        reg.set_active("minimal").expect("set minimal");
        let minimal_drop = reg.resolve(&drop_ctx, 1);
        assert_eq!(minimal_drop.borders.len(), 1);
        assert!(minimal_drop.borders[0].dash.is_none());
        assert!(matches!(
            minimal_drop.borders[0].paint,
            BorderPaint::Solid(_)
        ));
        assert_eq!(minimal_drop.borders[0].widths, BorderWidths::Uniform(2.0));
        assert!(minimal_drop.glows.is_empty());
    }

    #[test]
    fn read_seq_f32_rejects_non_finite_and_f32_overflow_values() {
        let lua = Lua::new();
        let tbl = lua.create_table().expect("create table");
        tbl.raw_set(1, 1e300_f64).expect("set");
        tbl.raw_set(2, -1e300_f64).expect("set");
        tbl.raw_set(3, f64::NAN).expect("set");
        tbl.raw_set(4, f64::INFINITY).expect("set");
        tbl.raw_set(5, f64::from(f32::MAX)).expect("set");
        tbl.raw_set(6, f64::from(-f32::MAX)).expect("set");
        tbl.raw_set(7, 12.5_f64).expect("set");

        assert_eq!(read_seq_f32(&tbl, 1, 8.0).expect("read"), 8.0);
        assert_eq!(read_seq_f32(&tbl, 2, 8.0).expect("read"), 8.0);
        assert_eq!(read_seq_f32(&tbl, 3, 8.0).expect("read"), 8.0);
        assert_eq!(read_seq_f32(&tbl, 4, 8.0).expect("read"), 8.0);
        assert_eq!(read_seq_f32(&tbl, 5, 8.0).expect("read"), f32::MAX);
        assert_eq!(read_seq_f32(&tbl, 6, 8.0).expect("read"), -f32::MAX);
        assert_eq!(read_seq_f32(&tbl, 7, 8.0).expect("read"), 12.5);
    }

    #[test]
    fn default_roots_with_follows_xdg_data_dirs_and_override_precedence() {
        let env = kylver_tokens::XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some("/opt/distro/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            cwd: Some(PathBuf::from("/work/kylver-de")),
            ..kylver_tokens::XdgEnv::default()
        };

        let roots = DecorationPluginRegistry::default_roots_with(
            &env,
            Some(Path::new("/env/decorations")),
            Some(Path::new("/cli/decorations")),
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from("/usr/share/kylver/decorations"),
                PathBuf::from("/opt/distro/share/kylver/decorations"),
                PathBuf::from("/opt/kylver/share/kylver/decorations"),
                PathBuf::from("/home/alice/.local/share/kylver/decorations"),
                PathBuf::from("/opt/decorations"),
                PathBuf::from("/work/kylver-de/decorations"),
                PathBuf::from("/env/decorations"),
                PathBuf::from("/cli/decorations"),
                PathBuf::from("/home/alice/.config/kylver/decorations"),
            ]
        );
    }
}
