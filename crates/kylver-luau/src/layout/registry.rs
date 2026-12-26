// SPDX-License-Identifier: MIT

use super::*;

impl LayoutPluginRegistry {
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

    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let env = kylver_tokens::XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_LAYOUTS_DIR")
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
        kylver_tokens::kylver_layered_asset_dirs(env, "layouts", env_dir, explicit_dir, true)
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
    pub fn is_plugin_loaded(&self) -> bool {
        self.loaded.contains_key(&self.active_id)
    }

    #[must_use]
    pub fn discovered_ids(&self) -> Vec<String> {
        self.discovered.keys().cloned().collect()
    }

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

    #[must_use]
    pub fn dir_for(&self, layout_id: &str) -> Option<&Path> {
        self.discovered.get(layout_id).map(PathBuf::as_path)
    }

    #[must_use]
    pub fn icon_for(&self, layout_id: &str) -> Option<&str> {
        self.loaded
            .get(layout_id)
            .and_then(|p| p.manifest().icon.as_deref())
    }

    #[must_use]
    pub fn manifest_for(&self, layout_id: &str) -> Option<&PluginManifest> {
        self.loaded.get(layout_id).map(LuauLayoutPlugin::manifest)
    }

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

    #[must_use]
    pub fn active_focus_policy(&self) -> FocusPolicy {
        self.focus_policy_for(&self.active_id)
    }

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
