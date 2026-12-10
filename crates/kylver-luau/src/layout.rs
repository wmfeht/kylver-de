//! Sandboxed Luau compositor layout plugin runtime and multi-root registry.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use kylver_core::{
    Anchor, DecorationStyle, LayoutEngine, LayoutInput, LayoutOutput, MasterFallbackLayout, Rect,
    WindowPose,
};
use mlua::{Function, Lua, Table, Value};
use tracing::{info, warn};

use crate::{
    error::LuauError,
    manifest::{DefaultValue, FocusPolicy, PluginKind, PluginManifest},
    sandbox::{DEFAULT_LAYOUT_BUDGET, create_sandboxed_vm, run_with_budget},
};

/// Default bundled master layout plugin identifier.
pub const DEFAULT_MASTER_LAYOUT_ID: &str = "kylver.master";
/// Default bundled dwindle (BSP) layout plugin identifier.
pub const DEFAULT_DWINDLE_LAYOUT_ID: &str = "kylver.dwindle";
/// Default bundled scrolling strip layout plugin identifier.
pub const DEFAULT_SCROLL_LAYOUT_ID: &str = "kylver.scroll";
/// Default bundled free-floating layout plugin identifier.
pub const DEFAULT_FLOATING_LAYOUT_ID: &str = "kylver.floating";

const CANONICAL_LAYOUT_ORDER: [&str; 4] = [
    DEFAULT_MASTER_LAYOUT_ID,
    DEFAULT_DWINDLE_LAYOUT_ID,
    DEFAULT_SCROLL_LAYOUT_ID,
    DEFAULT_FLOATING_LAYOUT_ID,
];

const MODULE_KEY: &str = "__kylver_layout_module";

/// A loaded, sandboxed `.luau` compositor layout plugin.
pub struct LuauLayoutPlugin {
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    lua: Lua,
    budget: Duration,
}

impl LuauLayoutPlugin {
    /// Loads and compiles a layout plugin from a directory containing `manifest.toml` and its
    /// entry `.luau` module.
    ///
    /// # Errors
    /// Returns a [`LuauError`] if the manifest is invalid, the `.luau` script fails to compile or
    /// run within budget, or the module does not export a `compute(ctx)` function.
    pub fn load_dir(plugin_dir: &Path) -> Result<Self, LuauError> {
        Self::load_dir_with_budget(plugin_dir, DEFAULT_LAYOUT_BUDGET)
    }

    /// Loads a layout plugin with a custom per-invocation execution budget.
    ///
    /// # Errors
    /// Returns a [`LuauError`] on manifest, compilation, sandbox, or contract errors.
    pub fn load_dir_with_budget(plugin_dir: &Path, budget: Duration) -> Result<Self, LuauError> {
        let manifest_path = plugin_dir.join("manifest.toml");
        let manifest = PluginManifest::from_file(&manifest_path)?;
        if manifest.kind != PluginKind::Layout {
            return Err(LuauError::InvalidManifest {
                id: manifest.id,
                message: format!("expected kind = \"layout\", got {:?}", manifest.kind),
            });
        }

        let entry_path = manifest.entry_path(plugin_dir);
        let source = std::fs::read_to_string(&entry_path).map_err(|source| LuauError::Io {
            path: entry_path.clone(),
            source,
        })?;

        let lua = create_sandboxed_vm(&manifest.id)?;
        let module: Table = run_with_budget(&lua, &manifest.id, budget, || {
            let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
            let value: Value = lua.load(&source).set_name(&chunk_name).eval()?;
            match value {
                Value::Table(tbl) => Ok(tbl),
                other => Err(mlua::Error::RuntimeError(format!(
                    "layout plugin must return a module table, got {}",
                    other.type_name()
                ))),
            }
        })?;

        // Verify `compute` function exists up front.
        let _: Function = module
            .get("compute")
            .map_err(|_| LuauError::InvalidOutput {
                plugin_id: manifest.id.clone(),
                message: "layout module must export a `compute(ctx)` function".to_owned(),
            })?;

        lua.set_named_registry_value(MODULE_KEY, module)
            .map_err(|source| LuauError::Runtime {
                plugin_id: manifest.id.clone(),
                source,
            })?;

        Ok(Self {
            manifest,
            plugin_dir: plugin_dir.to_path_buf(),
            lua,
            budget,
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

    /// Evaluates `module.compute(ctx)` inside the sandbox and converts the result into
    /// [`LayoutOutput`].
    ///
    /// # Errors
    /// Returns [`LuauError`] if execution fails, times out, or returns malformed pose data.
    pub fn compute_poses(&mut self, input: &LayoutInput) -> Result<LayoutOutput, LuauError> {
        let plugin_id = self.manifest.id.clone();
        let defaults = &self.manifest.defaults;

        run_with_budget(&self.lua, &plugin_id, self.budget, || {
            let module: Table = self.lua.named_registry_value(MODULE_KEY)?;
            let compute: Function = module.get("compute")?;
            let ctx = build_layout_ctx(&self.lua, input, defaults)?;
            let raw_poses: Table = compute.call(ctx)?;
            parse_layout_output(&plugin_id, &raw_poses, input)
        })
    }
}

impl LayoutEngine for LuauLayoutPlugin {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        self.compute_poses(input).map_err(|err| err.to_string())
    }
}

/// Discovered layout plugin metadata and cached Luau runtimes with safe Rust fallback.
pub struct LayoutPluginRegistry {
    roots: Vec<PathBuf>,
    discovered: BTreeMap<String, PathBuf>,
    loaded: BTreeMap<String, LuauLayoutPlugin>,
    active_id: String,
}

impl LayoutPluginRegistry {
    /// Discovers layout plugins across `roots` in increasing precedence order (later roots
    /// override earlier roots by `manifest.id`, e.g. `/usr/share/kylver/layouts` overridden by
    /// `~/.config/kylver/layouts`), preloads every valid layout VM, and sets `preferred_id`
    /// (defaulting to `"kylver.master"`).
    #[must_use]
    pub fn discover(roots: Vec<PathBuf>, preferred_id: Option<&str>) -> Self {
        let active_id = preferred_id.unwrap_or(DEFAULT_MASTER_LAYOUT_ID).to_owned();
        let mut registry = Self {
            roots,
            discovered: BTreeMap::new(),
            loaded: BTreeMap::new(),
            active_id,
        };
        registry.rescan_and_reload();
        registry
    }

    /// Returns the standard layout discovery roots in lowest-to-highest precedence order:
    /// 1. `/usr/share/kylver/layouts` (immutable distro defaults)
    /// 2. `./layouts` (in-repo dev tree)
    /// 3. `$KYLVER_LAYOUTS_DIR` or explicit override (if provided)
    /// 4. `~/.config/kylver/layouts` (user overrides)
    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let mut roots = vec![
            PathBuf::from("/usr/share/kylver/layouts"),
            PathBuf::from("layouts"),
        ];
        if let Ok(env_dir) = std::env::var("KYLVER_LAYOUTS_DIR")
            && !env_dir.is_empty()
        {
            roots.push(PathBuf::from(env_dir));
        }
        if let Some(dir) = explicit_dir {
            roots.push(dir.to_path_buf());
        }
        if let Some(config_dir) = user_layouts_dir() {
            roots.push(config_dir);
        }
        roots
    }

    /// Returns all configured search roots (for attaching a [`crate::PluginWatcher`]).
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Returns the currently requested layout plugin ID.
    #[must_use]
    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    /// Returns `true` if the active Luau plugin is loaded and healthy (not in Rust fallback mode).
    #[must_use]
    pub fn is_plugin_loaded(&self) -> bool {
        self.loaded.contains_key(&self.active_id)
    }

    /// Lists all discovered layout plugin IDs in alphabetical order.
    #[must_use]
    pub fn discovered_ids(&self) -> Vec<String> {
        self.discovered.keys().cloned().collect()
    }

    /// Lists all loaded layout plugin IDs in canonical cycle order (`kylver.master` ->
    /// `kylver.dwindle` -> `kylver.scroll`, followed by any additional user plugins sorted by ID).
    #[must_use]
    pub fn ordered_layout_ids(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.loaded.len());
        for &canonical in &CANONICAL_LAYOUT_ORDER {
            if self.loaded.contains_key(canonical) {
                out.push(canonical.to_owned());
            }
        }
        for id in self.loaded.keys() {
            if !CANONICAL_LAYOUT_ORDER.contains(&id.as_str()) {
                out.push(id.clone());
            }
        }
        if out.is_empty() {
            out.push(self.active_id.clone());
        }
        out
    }

    /// Returns the registered manifest icon for `layout_id`, if declared in its `manifest.toml`.
    #[must_use]
    pub fn icon_for(&self, layout_id: &str) -> Option<&str> {
        self.loaded
            .get(layout_id)
            .and_then(|p| p.manifest().icon.as_deref())
    }

    /// Returns the parsed manifest for `layout_id`, if loaded.
    #[must_use]
    pub fn manifest_for(&self, layout_id: &str) -> Option<&PluginManifest> {
        self.loaded.get(layout_id).map(LuauLayoutPlugin::manifest)
    }

    /// Returns the declared [`FocusPolicy`] for `layout_id` (defaults to [`FocusPolicy::Click`]
    /// for unloaded floating layout IDs and [`FocusPolicy::Hover`] for tiling layouts).
    #[must_use]
    pub fn focus_policy_for(&self, layout_id: &str) -> FocusPolicy {
        if let Some(manifest) = self.manifest_for(layout_id) {
            return manifest.focus_policy;
        }
        if layout_id.ends_with(".floating") || layout_id == "floating" {
            FocusPolicy::Click
        } else {
            FocusPolicy::Hover
        }
    }

    /// Returns the declared [`FocusPolicy`] for the currently active layout plugin.
    #[must_use]
    pub fn active_focus_policy(&self) -> FocusPolicy {
        self.focus_policy_for(&self.active_id)
    }

    /// Switches the active layout plugin by `manifest.id`.
    ///
    /// # Errors
    /// Returns [`LuauError`] if the plugin is unknown or fails to load (keeping fallback active).
    pub fn set_active(&mut self, id: &str) -> Result<(), LuauError> {
        self.active_id = id.to_owned();
        if self.loaded.contains_key(id) {
            return Ok(());
        }
        let Some(dir) = self.discovered.get(id).cloned() else {
            return Err(LuauError::InvalidManifest {
                id: id.to_owned(),
                message: "layout plugin not found in search roots".to_owned(),
            });
        };
        let plugin = LuauLayoutPlugin::load_dir(&dir)?;
        info!(
            plugin_id = %plugin.manifest().id,
            dir = %dir.display(),
            "activated Luau layout plugin"
        );
        self.loaded.insert(id.to_owned(), plugin);
        Ok(())
    }

    /// Rescans all search roots and reloads every discovered layout plugin from disk.
    pub fn rescan_and_reload(&mut self) {
        self.discovered.clear();
        self.loaded.clear();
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
                    Ok(manifest) if manifest.kind == PluginKind::Layout => {
                        self.discovered.insert(manifest.id, path);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        warn!(path = %manifest_path.display(), error = %err, "skipping invalid layout manifest");
                    }
                }
            }
        }

        for (id, dir) in &self.discovered {
            match LuauLayoutPlugin::load_dir(dir) {
                Ok(plugin) => {
                    info!(
                        plugin_id = %plugin.manifest().id,
                        icon = ?plugin.manifest().icon,
                        dir = %dir.display(),
                        "loaded Luau layout plugin"
                    );
                    self.loaded.insert(id.clone(), plugin);
                }
                Err(err) => {
                    warn!(
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau layout plugin"
                    );
                }
            }
        }

        if !self.loaded.contains_key(&self.active_id) {
            warn!(
                plugin_id = %self.active_id,
                roots = ?self.roots,
                "active Luau layout plugin not found; using built-in Rust fallback layout"
            );
        }
    }
}

impl LayoutEngine for LayoutPluginRegistry {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        if !input.layout_id.is_empty() && input.layout_id != self.active_id {
            self.active_id = input.layout_id.clone();
        }
        if let Some(plugin) = self.loaded.get_mut(&self.active_id) {
            match plugin.compute_poses(input) {
                Ok(poses) => return Ok(poses),
                Err(err) => {
                    warn!(
                        plugin_id = %self.active_id,
                        error = %err,
                        "Luau layout plugin runtime error; falling back to built-in master layout"
                    );
                }
            }
        }
        MasterFallbackLayout.compute(input)
    }
}

fn user_layouts_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("kylver/layouts"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/kylver/layouts"))
}

fn build_layout_ctx(
    lua: &Lua,
    input: &LayoutInput,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;

    let output = lua.create_table()?;
    output.set("width", input.output_size.width)?;
    output.set("height", input.output_size.height)?;
    ctx.set("output", output)?;

    let gaps = lua.create_table()?;
    gaps.set("outer", input.outer_gap)?;
    gaps.set("inner", input.inner_gap)?;
    gaps.set("top_inset", input.top_inset)?;
    ctx.set("gaps", gaps)?;

    ctx.set("master_ratio", f64::from(input.master_ratio))?;
    match input.focused {
        Some(id) => ctx.set("focused_id", id.0)?,
        None => ctx.set("focused_id", Value::Nil)?,
    }

    let windows = lua.create_table_with_capacity(input.windows.len(), 0)?;
    for (idx, win) in input.windows.iter().enumerate() {
        let entry = lua.create_table()?;
        entry.set("id", win.id.0)?;
        entry.set("order", idx + 1)?; // 1-based for idiomatic Luau
        entry.set("focused", win.focused)?;
        entry.set("weight", f64::from(win.weight))?;

        let committed = lua.create_table()?;
        committed.set("width", win.committed_size.width)?;
        committed.set("height", win.committed_size.height)?;
        entry.set("committed", committed)?;

        windows.set(idx + 1, entry)?;
    }
    ctx.set("windows", windows)?;

    let defaults_tbl = lua.create_table()?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => defaults_tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => defaults_tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => defaults_tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => defaults_tbl.set(k.as_str(), s.as_str())?,
        }
    }
    ctx.set("defaults", defaults_tbl)?;

    Ok(ctx)
}

fn parse_layout_output(
    plugin_id: &str,
    table: &Table,
    input: &LayoutInput,
) -> mlua::Result<LayoutOutput> {
    let mut out = LayoutOutput::new();
    for win in &input.windows {
        let pose_val: Value = table.get(win.id.0)?;
        let Value::Table(pose_tbl) = pose_val else {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` omitted pose table for window {}",
                win.id.0
            )));
        };

        let rect_tbl: Table = pose_tbl.get("rect")?;
        let x = read_finite_f32(&rect_tbl, "x", 0.0)?;
        let y = read_finite_f32(&rect_tbl, "y", 0.0)?;
        let width = read_finite_f32(&rect_tbl, "width", 1.0)?.max(1.0);
        let height = read_finite_f32(&rect_tbl, "height", 1.0)?.max(1.0);

        let scale = read_opt_f32(&pose_tbl, "scale", 1.0)?.clamp(0.05, 4.0);
        let rotation = read_opt_f32(&pose_tbl, "rotation", 0.0)?;
        let z_index: i32 = pose_tbl.get::<Option<i32>>("z_index")?.unwrap_or(0);
        let opacity = read_opt_f32(&pose_tbl, "opacity", 1.0)?.clamp(0.0, 1.0);

        let anchor = match pose_tbl.get::<Option<Table>>("anchor")? {
            Some(anchor_tbl) => Anchor {
                x: read_opt_f32(&anchor_tbl, "x", 0.5)?.clamp(0.0, 1.0),
                y: read_opt_f32(&anchor_tbl, "y", 0.5)?.clamp(0.0, 1.0),
            },
            None => Anchor::default(),
        };

        let decorations = match pose_tbl.get::<Option<String>>("decorations")?.as_deref() {
            Some("none") => DecorationStyle::None,
            Some("tab_strip") => DecorationStyle::TabStrip,
            Some("floating_titlebar") => DecorationStyle::FloatingTitlebar,
            Some("tiling_border") | None => DecorationStyle::TilingBorder,
            Some(other) => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` returned unknown decoration style `{other}`"
                )));
            }
        };

        out.insert(
            win.id,
            WindowPose {
                rect: Rect::new(x, y, width, height),
                scale,
                anchor,
                rotation,
                z_index,
                opacity,
                decorations,
            },
        );
    }
    Ok(out)
}

fn read_finite_f32(table: &Table, key: &str, fallback: f32) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    if !val.is_finite() {
        return Ok(fallback);
    }
    Ok(val as f32)
}

fn read_opt_f32(table: &Table, key: &str, default: f32) -> mlua::Result<f32> {
    let Some(val) = table.get::<Option<f64>>(key)? else {
        return Ok(default);
    };
    if !val.is_finite() {
        return Ok(default);
    }
    Ok(val as f32)
}
