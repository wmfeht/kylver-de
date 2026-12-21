// SPDX-License-Identifier: MIT

//! Sparse TOML theme overrides, layered system/user config loading, and atomic [`ThemeStore`]
//! reloads.

mod apply;
mod catalog;
mod layers;
mod persistence;
mod schema;

pub use catalog::{
    ThemeCatalogInfo, available_theme_catalog_in_dirs, available_theme_names_in_dirs,
    discover_themes_in_dirs, normalize_theme_slug, resolve_theme_default, resolve_theme_in_dirs,
};
use catalog::{discover_themes_map_in_dirs, resolve_theme_from_parsed, resolve_theme_recursive};

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::color::Rgba;
use crate::error::TokenError;
use crate::monitor::MonitorSelector;
use crate::paths::{XdgEnv, kylver_data_dirs, kylver_data_file_candidates};
use crate::presets::{BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, preset_by_name};
use crate::tokens::{MAX_WINDOW_GAP, SemanticTokens, clamp_roundness};
use crate::wallpaper::{
    ThemeWallpaperSelection, WallpaperFit, WallpaperMode, WallpaperState, default_wallpaper_dirs,
    default_wallpaper_dirs_with_env, user_wallpaper_state_path,
};

pub use layers::{
    SYSTEM_THEME_PATH, SYSTEM_THEMES_DIR, default_themes_dirs, default_themes_dirs_with_env,
    load_merged_from_layers_with_state, load_merged_from_paths, load_merged_from_paths_with_dirs,
    load_merged_from_paths_with_state, themes_dirs_for_layers, themes_dirs_for_paths,
    user_theme_path, user_themes_dir,
};
pub use schema::{
    AnsiOverride, BorderOverride, MotionOverride, SpaceOverride, SurfaceEffectsOverride,
    SurfaceOverride, TextOverride, ThemeOverride, TransparencyOverride, TypeOverride,
};

impl ThemeOverride {
    /// Applies this sparse override onto `tokens`, optionally resetting to a bundled preset first
    /// if [`Self::preset`] names a recognized built-in theme.
    ///
    /// Returns the canonical preset slug when [`Self::preset`] resolved to a known preset.
    pub fn apply_to(&self, tokens: &mut SemanticTokens) -> Option<String> {
        self.apply_to_with_dirs(tokens, &[])
    }

    /// Applies this sparse override onto `tokens`, resolving [`Self::preset`] against custom
    /// `.toml` themes in `themes_dirs` before falling back to built-in presets.
    ///
    /// Returns the canonical theme/preset slug when [`Self::preset`] resolved.
    pub fn apply_to_with_dirs(
        &self,
        tokens: &mut SemanticTokens,
        themes_dirs: &[PathBuf],
    ) -> Option<String> {
        let discovered = if self.preset.is_some() && !themes_dirs.is_empty() {
            discover_themes_map_in_dirs(themes_dirs)
        } else {
            BTreeMap::new()
        };
        let mut visited = HashSet::new();
        self.apply_to_with_discovered(tokens, &discovered, &mut visited)
    }

    fn apply_to_with_discovered(
        &self,
        tokens: &mut SemanticTokens,
        discovered: &BTreeMap<String, PathBuf>,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        let mut resolved_preset = None;
        if let Some(preset_name) = self.preset.as_deref()
            && let Some((slug, preset_tokens)) =
                resolve_theme_recursive(preset_name, discovered, visited)
        {
            resolved_preset = Some(slug);
            *tokens = preset_tokens;
        }
        self.apply_fields(tokens);
        resolved_preset
    }

    fn apply_to_with_parsed(
        &self,
        tokens: &mut SemanticTokens,
        parsed: &BTreeMap<String, Self>,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        let mut resolved_preset = None;
        if let Some(preset_name) = self.preset.as_deref()
            && let Some((slug, preset_tokens)) =
                resolve_theme_from_parsed(preset_name, parsed, visited)
        {
            resolved_preset = Some(slug);
            *tokens = preset_tokens;
        }
        self.apply_fields(tokens);
        resolved_preset
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeSnapshot {
    pub tokens: SemanticTokens,
    pub revision: u64,
    pub active_preset: String,
    pub wallpaper_config: ThemeWallpaperSelection,
}

/// Thread-safe, atomic theme store supporting lock-light reads, named personal themes, live TOML
/// reloads, per-theme wallpapers, and atomic user override persistence.
#[derive(Debug, Clone)]
pub struct ThemeStore {
    snapshot: Arc<RwLock<Arc<ThemeSnapshot>>>,
    system_paths: Vec<PathBuf>,
    user_path: Option<PathBuf>,
    themes_dirs: Vec<PathBuf>,
    wallpaper_state_path: Option<PathBuf>,
    wallpaper_dirs: Vec<PathBuf>,
}

impl Default for ThemeStore {
    fn default() -> Self {
        Self::new(SemanticTokens::default())
    }
}

impl ThemeStore {
    /// Creates a store seeded with `tokens` at revision `1` using the default system/user paths.
    #[must_use]
    pub fn new(tokens: SemanticTokens) -> Self {
        let normalized = tokens.normalized();
        let active_preset = preset_by_name(&normalized.name)
            .map_or_else(|| DEFAULT_PRESET_NAME.to_owned(), |preset| preset.name);
        let initial = Arc::new(ThemeSnapshot {
            tokens: normalized,
            revision: 1,
            active_preset,
            wallpaper_config: ThemeWallpaperSelection::default(),
        });
        let env = XdgEnv::from_env();
        let system_paths = kylver_data_file_candidates(&env, "theme.toml");
        let user_path = env.kylver_config_dir().map(|dir| dir.join("theme.toml"));
        let themes_dirs = default_themes_dirs_with_env(&env);
        Self {
            snapshot: Arc::new(RwLock::new(initial)),
            system_paths,
            user_path,
            themes_dirs,
            wallpaper_state_path: user_wallpaper_state_path(),
            wallpaper_dirs: default_wallpaper_dirs(),
        }
    }

    /// Loads the layered theme from ascending `$XDG_DATA_DIRS` / `$XDG_DATA_HOME` `theme.toml`
    /// candidates, [`user_theme_path`], and [`user_wallpaper_state_path`].
    #[must_use]
    pub fn load_default() -> Self {
        let env = XdgEnv::from_env();
        let xdg_pictures = std::env::var_os("XDG_PICTURES_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::load_default_with_env_and_pictures(&env, xdg_pictures.as_deref())
    }

    /// Deterministic helper backing [`Self::load_default`] for isolated unit tests.
    #[must_use]
    pub fn load_default_with_env(env: &XdgEnv) -> Self {
        Self::load_default_with_env_and_pictures(env, None)
    }

    fn load_default_with_env_and_pictures(env: &XdgEnv, xdg_pictures: Option<&Path>) -> Self {
        let system_paths = kylver_data_file_candidates(env, "theme.toml");
        let user_path = env.kylver_config_dir().map(|dir| dir.join("theme.toml"));
        let themes_dirs = default_themes_dirs_with_env(env);
        let wallpaper_state_path = env
            .kylver_state_dir()
            .map(|dir| dir.join("wallpapers.toml"));
        let wallpaper_dirs = default_wallpaper_dirs_with_env(env, xdg_pictures);
        Self::load_from_layers_full(
            system_paths,
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        )
    }

    /// Loads the layered theme from explicit system and user override paths, automatically
    /// searching sibling `themes/` and `wallpapers/` directories and a sibling `wallpapers.toml`
    /// state file alongside `user_path` (hermetic for isolated tests).
    #[must_use]
    pub fn load_from_paths(system_path: Option<PathBuf>, user_path: Option<PathBuf>) -> Self {
        let themes_dirs = themes_dirs_for_paths(system_path.as_deref(), user_path.as_deref());
        let wallpaper_state_path = user_path
            .as_deref()
            .and_then(Path::parent)
            .map(|p| p.join("wallpapers.toml"));
        let mut wallpaper_dirs = Vec::new();
        for path in [user_path.as_deref(), system_path.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(parent) = path.parent() {
                let candidate = parent.join("wallpapers");
                if !wallpaper_dirs.contains(&candidate) {
                    wallpaper_dirs.push(candidate);
                }
            }
        }
        Self::load_from_paths_full(
            system_path,
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        )
    }

    /// Loads the layered theme from explicit system/user paths and named-theme directories.
    #[must_use]
    pub fn load_from_paths_with_dirs(
        system_path: Option<PathBuf>,
        user_path: Option<PathBuf>,
        themes_dirs: Vec<PathBuf>,
    ) -> Self {
        let wallpaper_state_path = user_path
            .as_deref()
            .and_then(Path::parent)
            .map(|p| p.join("wallpapers.toml"));
        Self::load_from_paths_full(
            system_path,
            user_path,
            themes_dirs,
            wallpaper_state_path,
            Vec::new(),
        )
    }

    /// Loads the layered theme with explicit theme, wallpaper-state, and wallpaper-search paths.
    #[must_use]
    pub fn load_from_paths_full(
        system_path: Option<PathBuf>,
        user_path: Option<PathBuf>,
        themes_dirs: Vec<PathBuf>,
        wallpaper_state_path: Option<PathBuf>,
        wallpaper_dirs: Vec<PathBuf>,
    ) -> Self {
        Self::load_from_layers_full(
            system_path.into_iter().collect(),
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        )
    }

    /// Loads the layered theme with ascending system/data `theme.toml` layers, optional user
    /// override path, named-theme directories, wallpaper state path, and wallpaper search dirs.
    #[must_use]
    pub fn load_from_layers_full(
        system_paths: Vec<PathBuf>,
        user_path: Option<PathBuf>,
        themes_dirs: Vec<PathBuf>,
        wallpaper_state_path: Option<PathBuf>,
        wallpaper_dirs: Vec<PathBuf>,
    ) -> Self {
        let initial = Arc::new(load_merged_from_layers_with_state(
            &system_paths,
            user_path.as_deref(),
            &themes_dirs,
            wallpaper_state_path.as_deref(),
        ));
        Self {
            snapshot: Arc::new(RwLock::new(initial)),
            system_paths,
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        }
    }

    /// Returns the primary configured system override path, if any.
    #[must_use]
    pub fn system_path(&self) -> Option<&Path> {
        self.system_paths.first().map(PathBuf::as_path)
    }

    /// Returns all configured ascending system/data `theme.toml` override paths.
    #[must_use]
    pub fn system_paths(&self) -> &[PathBuf] {
        &self.system_paths
    }

    /// Returns the configured per-user override path, if any.
    #[must_use]
    pub fn user_path(&self) -> Option<&Path> {
        self.user_path.as_deref()
    }

    /// Returns the configured named-theme directories in ascending precedence order.
    #[must_use]
    pub fn themes_dirs(&self) -> &[PathBuf] {
        &self.themes_dirs
    }

    /// Returns the configured per-theme wallpaper state path (`wallpapers.toml`), if any.
    #[must_use]
    pub fn wallpaper_state_path(&self) -> Option<&Path> {
        self.wallpaper_state_path.as_deref()
    }

    /// Returns the configured wallpaper discovery roots.
    #[must_use]
    pub fn wallpaper_dirs(&self) -> &[PathBuf] {
        &self.wallpaper_dirs
    }

    /// Returns all available theme slugs (built-in presets plus discovered `.toml` themes in
    /// [`Self::themes_dirs`]).
    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        available_theme_names_in_dirs(&self.themes_dirs)
    }

    /// Returns catalog metadata and resolved [`SemanticTokens`] for every available built-in
    /// preset and discovered custom `.toml` theme in [`Self::themes_dirs`].
    #[must_use]
    pub fn available_theme_catalog(&self) -> Vec<ThemeCatalogInfo> {
        available_theme_catalog_in_dirs(&self.themes_dirs)
    }

    /// Resolves a named theme (checking [`Self::themes_dirs`] before built-in presets).
    #[must_use]
    pub fn resolve_theme(&self, name: &str) -> Option<(String, SemanticTokens)> {
        resolve_theme_in_dirs(name, &self.themes_dirs)
    }

    /// Returns a cheap cloned handle to the current immutable [`ThemeSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> Arc<ThemeSnapshot> {
        let guard = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&guard)
    }

    /// Returns the current monotonic theme revision counter.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.snapshot().revision
    }

    /// Reloads the configured system and user TOML paths (and per-theme wallpaper state),
    /// atomically swaps the active snapshot, and bumps [`ThemeSnapshot::revision`].
    #[must_use]
    pub fn reload(&self) -> Arc<ThemeSnapshot> {
        let loaded = load_merged_from_layers_with_state(
            &self.system_paths,
            self.user_path.as_deref(),
            &self.themes_dirs,
            self.wallpaper_state_path.as_deref(),
        );
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Arc::new(ThemeSnapshot {
            tokens: loaded.tokens,
            revision: guard.revision.saturating_add(1),
            active_preset: loaded.active_preset,
            wallpaper_config: loaded.wallpaper_config,
        });
        *guard = Arc::clone(&next);
        next
    }

    /// Applies an in-memory [`ThemeOverride`] onto the current snapshot, atomically swapping and
    /// bumping [`ThemeSnapshot::revision`].
    #[must_use]
    pub fn apply_override(&self, ov: &ThemeOverride) -> Arc<ThemeSnapshot> {
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tokens = guard.tokens.clone();
        let active_preset = ov
            .apply_to_with_dirs(&mut tokens, &self.themes_dirs)
            .unwrap_or_else(|| guard.active_preset.clone());
        let mut wallpaper_config = guard.wallpaper_config.clone();
        if let Some(ref wp) = ov.wallpaper {
            wallpaper_config.path = wp.trim().to_owned();
        }
        if let Some(fit) = ov.wallpaper_fit {
            wallpaper_config.fit = fit;
        }
        let next = Arc::new(ThemeSnapshot {
            tokens,
            revision: guard.revision.saturating_add(1),
            active_preset,
            wallpaper_config,
        });
        *guard = Arc::clone(&next);
        next
    }

    /// Resolves and activates a named theme (custom `.toml` in [`Self::themes_dirs`] or built-in
    /// preset) in memory without writing to disk, applying any remembered per-theme wallpaper.
    ///
    /// # Errors
    /// Returns [`TokenError::UnknownPreset`] if `name` does not match any custom or built-in theme.
    pub fn set_theme(&self, name: &str) -> Result<Arc<ThemeSnapshot>, TokenError> {
        let Some((slug, mut tokens)) = self.resolve_theme(name) else {
            return Err(TokenError::UnknownPreset(name.to_owned()));
        };
        let mut wallpaper_config = ThemeWallpaperSelection::default();
        if let Some(state_path) = self.wallpaper_state_path.as_deref() {
            let state = WallpaperState::load_from_file(state_path);
            if let Some(entry) = state.get(&slug) {
                wallpaper_config = entry.clone();
                if let Some((path, fit)) = entry.default_image() {
                    tokens.wallpaper = Some(path.to_owned());
                    tokens.wallpaper_fit = fit;
                }
            }
        }
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Arc::new(ThemeSnapshot {
            tokens: tokens.normalized(),
            revision: guard.revision.saturating_add(1),
            active_preset: slug,
            wallpaper_config,
        });
        *guard = Arc::clone(&next);
        Ok(next)
    }

    /// Replaces the stored tokens directly, atomically swapping and bumping
    /// [`ThemeSnapshot::revision`].
    #[must_use]
    pub fn replace(&self, tokens: SemanticTokens) -> Arc<ThemeSnapshot> {
        let normalized = tokens.normalized();
        let active_preset = self
            .resolve_theme(&normalized.name)
            .map_or_else(|| DEFAULT_PRESET_NAME.to_owned(), |(slug, _)| slug);
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = Arc::new(ThemeSnapshot {
            tokens: normalized,
            revision: guard.revision.saturating_add(1),
            active_preset,
            wallpaper_config: guard.wallpaper_config.clone(),
        });
        *guard = Arc::clone(&next);
        next
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn default_themes_dirs_and_layered_theme_store_respect_xdg_precedence() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_share = tmp.path().join("usr/share");
        let local_share = tmp.path().join("usr/local/share");
        let home = tmp.path().join("home/alice");
        let data_home = home.join(".local/share");
        let config_home = home.join(".config");

        let sys_kylver = sys_share.join("kylver");
        let local_kylver = local_share.join("kylver");
        let data_home_kylver = data_home.join("kylver");
        let config_kylver = config_home.join("kylver");

        fs::create_dir_all(sys_kylver.join("themes")).expect("mkdir sys themes");
        fs::create_dir_all(local_kylver.join("themes")).expect("mkdir local themes");
        fs::create_dir_all(data_home_kylver.join("themes")).expect("mkdir data_home themes");
        fs::create_dir_all(config_kylver.join("themes")).expect("mkdir config themes");

        write_layers(
            &sys_kylver,
            &local_kylver,
            &data_home_kylver,
            &config_kylver,
        );

        let env = XdgEnv {
            home: Some(home),
            xdg_data_dirs: Some(format!("{}:{}", local_share.display(), sys_share.display())),
            ..XdgEnv::default()
        };

        assert_eq!(
            default_themes_dirs_with_env(&env),
            vec![
                sys_kylver.join("themes"),
                local_kylver.join("themes"),
                data_home_kylver.join("themes"),
                config_kylver.join("themes"),
            ]
        );

        let store = ThemeStore::load_default_with_env(&env);
        let snap = store.snapshot();
        assert_eq!(snap.active_preset, "aurora");
        // Resolved from data_home/themes/aurora.toml (shadows sys_share/themes/aurora.toml):
        assert_eq!(snap.tokens.surface.accent.to_hex_rgb(), "#44aa88");
        // Layered values from all 4 theme.toml files survive:
        assert_eq!(snap.tokens.space.bar_height, 36.0);
        assert!((snap.tokens.roundness - 1.4).abs() < 1e-6);
        assert_eq!(snap.tokens.typography.sans, "Inter");
        assert!(!snap.tokens.motion.animations_enabled);

        // User named theme in ~/.config/kylver/themes overrides ~/.local/share/kylver/themes.
        fs::write(
            config_kylver.join("themes/aurora.toml"),
            "name = \"aurora\"\n[surface]\naccent = \"#ff9900\"\n",
        )
        .expect("write config aurora");
        let reloaded = store.reload();
        assert_eq!(reloaded.tokens.surface.accent.to_hex_rgb(), "#ff9900");
    }

    fn write_layers(
        sys_kylver: &Path,
        local_kylver: &Path,
        data_home_kylver: &Path,
        config_kylver: &Path,
    ) {
        // Named theme "aurora" exists in both sys_share and data_home; data_home wins.
        fs::write(
            sys_kylver.join("themes/aurora.toml"),
            "name = \"aurora\"\n[surface]\naccent = \"#112233\"\n",
        )
        .expect("write sys aurora");
        fs::write(
            data_home_kylver.join("themes/aurora.toml"),
            "name = \"aurora\"\n[surface]\naccent = \"#44aa88\"\n",
        )
        .expect("write data_home aurora");

        // Layered theme.toml files: sys_share sets preset & bar_height, local_share sets roundness,
        // data_home sets typography.sans, config_home overrides only motion.animations_enabled.
        fs::write(
            sys_kylver.join("theme.toml"),
            "preset = \"aurora\"\n[space]\nbar_height = 36.0\n",
        )
        .expect("write sys theme.toml");
        fs::write(local_kylver.join("theme.toml"), "roundness = 140\n")
            .expect("write local theme.toml");
        fs::write(
            data_home_kylver.join("theme.toml"),
            "[typography]\nsans = \"Inter\"\n",
        )
        .expect("write data_home theme.toml");
        fs::write(
            config_kylver.join("theme.toml"),
            "[motion]\nanimations_enabled = false\n",
        )
        .expect("write config theme.toml");
    }
}
