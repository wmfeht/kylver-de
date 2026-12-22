// SPDX-License-Identifier: MIT

use super::*;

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
            saved_snapshots: BTreeMap::new(),
            active_id,
        };
        registry.rescan_and_reload();
        registry
    }

    /// Returns the standard layout discovery roots in ascending precedence order:
    /// 1. `$XDG_DATA_DIRS` entries (reversed, e.g. `/usr/share/kylver/layouts`,
    ///    `/usr/local/share/kylver/layouts`)
    /// 2. `<exe_dir>/../share/kylver/layouts` (relocatable prefix installs)
    /// 3. `$XDG_DATA_HOME/kylver/layouts` (fallback `~/.local/share/kylver/layouts`)
    /// 4. In-repo development tree (`<exe_dir>/../../layouts`, `./layouts`)
    /// 5. `$KYLVER_LAYOUTS_DIR` (if set and non-empty)
    /// 6. Explicit CLI/caller override (`explicit_dir`, if provided)
    /// 7. `$XDG_CONFIG_HOME/kylver/layouts` (fallback `~/.config/kylver/layouts`)
    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let env = kylver_tokens::XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_LAYOUTS_DIR")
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
        kylver_tokens::kylver_layered_asset_dirs(env, "layouts", env_dir, explicit_dir, true)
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
        out.extend(
            CANONICAL_LAYOUT_ORDER
                .into_iter()
                .filter(|id| self.loaded.contains_key(*id))
                .map(str::to_owned),
        );
        out.extend(
            self.loaded
                .keys()
                .filter(|id| !CANONICAL_LAYOUT_ORDER.contains(&id.as_str()))
                .cloned(),
        );
        if out.is_empty() {
            out.push(self.active_id.clone());
        }
        out
    }

    /// Returns the discovered plugin directory for `layout_id`, if present.
    #[must_use]
    pub fn dir_for(&self, layout_id: &str) -> Option<&Path> {
        self.discovered.get(layout_id).map(PathBuf::as_path)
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
        let mut plugin = LuauLayoutPlugin::load_dir(&dir)?;
        if let Some(snaps) = self.saved_snapshots.remove(id) {
            plugin.import_workspace_snapshots(snaps);
        }
        info!(target: LOG_TARGET,
            plugin_id = %plugin.manifest().id,
            dir = %dir.display(),
            "activated Luau layout plugin"
        );
        self.loaded.insert(id.to_owned(), plugin);
        Ok(())
    }

    /// Rescans all search roots and reloads every discovered layout plugin from disk, preserving
    /// serialized per-workspace Luau state snapshots across the reload.
    pub fn rescan_and_reload(&mut self) {
        self.capture_snapshots();
        self.discover_layouts();
        self.reload_layouts();

        if !self.loaded.contains_key(&self.active_id) {
            warn!(target: LOG_TARGET,
                plugin_id = %self.active_id,
                roots = ?self.roots,
                "active Luau layout plugin not found; using built-in Rust fallback layout"
            );
        }
    }

    fn capture_snapshots(&mut self) {
        for (id, plugin) in &self.loaded {
            let snaps = plugin.export_workspace_snapshots();
            if !snaps.is_empty() {
                self.saved_snapshots.insert(id.clone(), snaps);
            }
        }
    }

    fn discover_layouts(&mut self) {
        self.discovered.clear();
        self.loaded.clear();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(id) = layout_id(&path) {
                    self.discovered.insert(id, path);
                }
            }
        }
    }

    fn reload_layouts(&mut self) {
        for (id, dir) in &self.discovered {
            match LuauLayoutPlugin::load_dir(dir) {
                Ok(mut plugin) => {
                    if let Some(snaps) = self.saved_snapshots.remove(id) {
                        plugin.import_workspace_snapshots(snaps);
                    }
                    info!(target: LOG_TARGET,
                        plugin_id = %plugin.manifest().id,
                        icon = ?plugin.manifest().icon,
                        dir = %dir.display(),
                        "loaded Luau layout plugin"
                    );
                    self.loaded.insert(id.clone(), plugin);
                }
                Err(err) => {
                    warn!(target: LOG_TARGET,
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau layout plugin"
                    );
                }
            }
        }
    }
}

fn layout_id(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    let manifest_path = path.join("manifest.toml");
    if !manifest_path.is_file() {
        return None;
    }
    match PluginManifest::from_file(&manifest_path) {
        Ok(manifest) if manifest.kind == PluginKind::Layout => Some(manifest.id),
        Ok(_) => None,
        Err(err) => {
            warn!(target: LOG_TARGET, path = %manifest_path.display(), error = %err, "skipping invalid layout manifest");
            None
        }
    }
}
