// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use kylver_core::{
    ButtonSide, ButtonStyle, ChromeBackground, ChromeDivider, ChromeMode, ChromePatch,
    ChromeProvider, ChromeRule, ChromeSpec, ColorRef, CompiledChromeSet, MAX_CHROME_RULES,
    MAX_TITLEBAR_BUTTONS, RulePredicate, StringMatcher, TabCloseVisibility, TabStripPatch,
    TabStyle, TabTruncation, TitlebarAlign, TitlebarButton, TitlebarPatch, WindowDecorationContext,
};
use kylver_tokens::{DEFAULT_DECORATION_ID, Rgba};
use mlua::{Table, Value};
use tracing::{info, warn};

use crate::{
    error::LuauError,
    manifest::{PluginKind, PluginManifest},
    sandbox::{DEFAULT_DECORATION_BUDGET, create_sandboxed_vm, run_with_budget},
};

mod parse;
use parse::parse_compiled_set;

pub const COMPACT_DECORATION_ID: &str = "kylver.compact";
pub const LEFT_DECORATION_ID: &str = "kylver.left";

const CANONICAL_DECORATION_ORDER: [&str; 3] = [
    DEFAULT_DECORATION_ID,
    COMPACT_DECORATION_ID,
    LEFT_DECORATION_ID,
];

pub struct LuauDecorationPlugin {
    manifest: PluginManifest,
    plugin_dir: PathBuf,
    compiled: CompiledChromeSet,
}

impl LuauDecorationPlugin {
    pub fn load_dir(plugin_dir: &Path) -> Result<Self, LuauError> {
        Self::load_dir_with_budget(plugin_dir, DEFAULT_DECORATION_BUDGET)
    }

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
        let compiled = run_with_budget(&lua, &manifest.id, budget, || {
            let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
            let value: Value = lua.load(&source).set_name(&chunk_name).eval()?;
            let Value::Table(module) = value else {
                return Err(mlua::Error::RuntimeError(format!(
                    "decoration plugin must return a module table, got {}",
                    value.type_name()
                )));
            };
            parse_compiled_set(&manifest.id, &module)
        })?;

        Ok(Self {
            manifest,
            plugin_dir: plugin_dir.to_path_buf(),
            compiled,
        })
    }

    #[must_use]
    pub const fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    #[must_use]
    pub fn plugin_dir(&self) -> &Path {
        &self.plugin_dir
    }

    #[must_use]
    pub const fn compiled_set(&self) -> &CompiledChromeSet {
        &self.compiled
    }

    #[must_use]
    pub fn resolve_spec(&self, ctx: &WindowDecorationContext<'_>) -> ChromeSpec {
        self.compiled.evaluate(ctx)
    }
}

impl ChromeProvider for LuauDecorationPlugin {
    fn resolve(&self, ctx: &WindowDecorationContext<'_>) -> ChromeSpec {
        self.resolve_spec(ctx)
    }
}

pub struct DecorationPluginRegistry {
    roots: Vec<PathBuf>,
    discovered: BTreeMap<String, PathBuf>,
    loaded: BTreeMap<String, LuauDecorationPlugin>,
    active_id: String,
    fallback: CompiledChromeSet,
    revision: u64,
}

impl DecorationPluginRegistry {
    #[must_use]
    pub fn discover(roots: Vec<PathBuf>, preferred_id: Option<&str>) -> Self {
        let active_id = preferred_id.unwrap_or(DEFAULT_DECORATION_ID).to_owned();
        let mut registry = Self {
            roots,
            discovered: BTreeMap::new(),
            loaded: BTreeMap::new(),
            active_id,
            fallback: CompiledChromeSet::builtin_default(),
            revision: 1,
        };
        registry.rescan_and_reload();
        registry
    }

    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let env = kylver_tokens::XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_DECORATIONS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::default_roots_with(&env, env_dir.as_deref(), explicit_dir)
    }

    #[must_use]
    pub fn default_roots_with(
        env: &kylver_tokens::XdgEnv,
        env_dir: Option<&Path>,
        explicit_dir: Option<&Path>,
    ) -> Vec<PathBuf> {
        kylver_tokens::kylver_layered_asset_dirs(env, "decorations", env_dir, explicit_dir, true)
    }

    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    #[must_use]
    pub fn active_id(&self) -> &str {
        &self.active_id
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn is_plugin_loaded(&self) -> bool {
        self.loaded.contains_key(&self.active_id)
    }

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
        info!(decoration_id = %self.active_id, "activated Luau chrome decoration pack");
        Ok(canonical)
    }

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

    pub fn rescan_and_reload(&mut self) {
        self.discover_packs();
        let mut next_loaded = BTreeMap::new();
        for (id, dir) in &self.discovered {
            match LuauDecorationPlugin::load_dir(dir) {
                Ok(plugin) => {
                    info!(
                        plugin_id = %plugin.manifest().id,
                        dir = %dir.display(),
                        "loaded Luau chrome decoration pack"
                    );
                    next_loaded.insert(id.clone(), plugin);
                }
                Err(err) => {
                    warn!(
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau chrome decoration pack; preserving last-known-good if available"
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
                "active Luau chrome decoration pack not found; using built-in Rust fallback"
            );
        }
    }
}

impl ChromeProvider for DecorationPluginRegistry {
    fn resolve(&self, ctx: &WindowDecorationContext<'_>) -> ChromeSpec {
        if let Some(plugin) = self.loaded.get(&self.active_id) {
            return plugin.resolve(ctx);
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

#[cfg(test)]
mod tests;
