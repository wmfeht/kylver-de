// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use crate::{
    SYSTEM_THEME_PATH, default_shell_config_path, default_wallpaper_dirs, default_xdg_icon_dirs,
    fcitx5, kylver_cache_dir, kylver_state_dir, launcher, sync, user_theme_path,
};

/// Explicit filesystem paths used by [`crate::ServiceHub::with_paths`] for deterministic testing or
/// custom environments.
#[derive(Clone, Debug, Default)]
pub struct ServicePaths {
    /// Ascending-precedence system/data `shell.toml` layers loaded before [`Self::shell_config`]
    /// (e.g. `/usr/share/kylver/shell.toml`, `/usr/local/share/kylver/shell.toml`,
    /// `~/.local/share/kylver/shell.toml` in live mode).
    pub system_shell_configs: Vec<PathBuf>,
    /// Optional per-user `shell.toml` configuration path (`~/.config/kylver/shell.toml` in live
    /// mode). Writes always target only this path.
    pub shell_config: Option<PathBuf>,
    /// Optional immutable primary system `theme.toml` path.
    pub system_theme: Option<PathBuf>,
    /// Ascending-precedence system/data `theme.toml` layers loaded before [`Self::user_theme`].
    pub system_themes: Vec<PathBuf>,
    /// Ascending-precedence named `themes/` search directories.
    pub themes_dirs: Vec<PathBuf>,
    /// Optional per-user `theme.toml` path.
    pub user_theme: Option<PathBuf>,
    /// Optional per-user `pins.toml` path.
    pub pins: Option<PathBuf>,
    pub app_overrides: Option<PathBuf>,
    /// Optional XDG `recently-used.xbel` path.
    pub recent_xbel: Option<PathBuf>,
    /// Application `.desktop` search directories (highest priority first).
    pub app_dirs: Vec<PathBuf>,
    /// XDG icon theme search directories.
    pub icon_dirs: Vec<PathBuf>,
    /// Optional pinned icon theme names (`None` auto-detects from XDG config).
    pub icon_themes: Option<Vec<String>>,
    /// Optional Kylver state directory (`~/.local/state/kylver` in live mode).
    pub state_dir: Option<PathBuf>,
    /// Optional Kylver cache directory (`~/.cache/kylver` in live mode).
    pub cache_dir: Option<PathBuf>,
    /// Wallpaper search directories (Kylver-only: `~/.config/kylver/wallpapers`,
    /// `~/Pictures/Wallpapers`, `~/.local/share/kylver/wallpapers`, and `$XDG_DATA_DIRS`
    /// `kylver/wallpapers` in live mode).
    pub wallpaper_dirs: Vec<PathBuf>,
    /// Optional Fcitx5 profile path (`~/.config/fcitx5/profile` in live mode).
    pub fcitx5_profile: Option<PathBuf>,
    /// Optional command-runner history file (`~/.local/state/kylver/command-history.json` in live
    /// mode).
    pub command_history: Option<PathBuf>,
    pub launcher_history: Option<PathBuf>,
    /// Directories scanned for `$PATH` executable completions in the `>` command runner.
    pub path_dirs: Vec<PathBuf>,
    /// Optional per-user `sync.toml` configuration path (`~/.config/kylver/sync.toml` in live
    /// mode).
    pub sync_config: Option<PathBuf>,
    /// Ascending-precedence external sync plugin search directories (`sync/`).
    pub sync_dirs: Vec<PathBuf>,
    /// Ascending-precedence `.luau` window decoration pack search directories (`decorations/`).
    pub decoration_dirs: Vec<PathBuf>,
    /// Optional per-user `input.toml` configuration path (`~/.config/kylver/input.toml` in live
    /// mode).
    pub input_config: Option<PathBuf>,
    /// Optional XDG environment snapshot used by [`crate::SyncService`] to expand anchored paths
    /// hermetically without touching the host environment in tests.
    pub xdg_env: Option<kylver_tokens::XdgEnv>,
}

impl ServicePaths {
    /// Builds paths pointing at the live Linux desktop environment (`~/.config/kylver/*`,
    /// `~/.local/state/kylver`, `~/.cache/kylver`, `$XDG_DATA_DIRS` / `$XDG_DATA_HOME`
    /// `kylver/{shell.toml,theme.toml,themes,wallpapers,sync,decorations}`, and standard XDG
    /// application/icon/recent locations).
    #[must_use]
    pub fn live() -> Self {
        let env = kylver_tokens::XdgEnv::from_env();
        let system_shell_configs = kylver_tokens::kylver_data_file_candidates(&env, "shell.toml");
        let system_themes = kylver_tokens::kylver_data_file_candidates(&env, "theme.toml");
        let themes_dirs = kylver_tokens::loader::default_themes_dirs_with_env(&env);
        let sync_config = sync::sync_config_path_with_env(&env);
        let sync_dirs = kylver_tokens::default_sync_dirs();
        let decoration_dirs = kylver_luau::DecorationPluginRegistry::default_roots(None);
        let input_config = kylver_tokens::user_input_path_with_env(&env);
        let path_dirs = std::env::var_os("PATH")
            .map(|raw| {
                std::env::split_paths(&raw)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            system_shell_configs,
            shell_config: default_shell_config_path(),
            system_theme: Some(PathBuf::from(SYSTEM_THEME_PATH)),
            system_themes,
            themes_dirs,
            user_theme: user_theme_path(),
            pins: launcher::default_pins_path(),
            app_overrides: launcher::default_app_overrides_path(),
            recent_xbel: Some(launcher::default_recent_xbel_path()),
            app_dirs: launcher::xdg_application_dirs(),
            icon_dirs: default_xdg_icon_dirs(),
            icon_themes: None,
            state_dir: kylver_state_dir(),
            cache_dir: kylver_cache_dir(),
            wallpaper_dirs: default_wallpaper_dirs(),
            fcitx5_profile: Some(fcitx5::default_profile_path()),
            command_history: launcher::default_command_history_path(),
            launcher_history: launcher::default_launcher_history_path(),
            path_dirs,
            sync_config,
            sync_dirs,
            decoration_dirs,
            input_config,
            xdg_env: Some(env),
        }
    }

    /// Builds completely isolated paths rooted inside `root` (ideal for `TempDir` unit tests).
    #[must_use]
    pub fn in_dir(root: &Path) -> Self {
        let xdg = kylver_tokens::XdgEnv {
            home: Some(root.to_path_buf()),
            xdg_config_home: Some(root.join("config")),
            xdg_data_home: Some(root.join("data")),
            xdg_state_home: Some(root.join("state")),
            xdg_cache_home: Some(root.join("cache")),
            ..kylver_tokens::XdgEnv::default()
        };
        Self {
            system_shell_configs: vec![root.join("system/shell.toml")],
            shell_config: Some(root.join("config/shell.toml")),
            system_theme: Some(root.join("system/theme.toml")),
            system_themes: vec![root.join("system/theme.toml")],
            themes_dirs: vec![root.join("system/themes"), root.join("config/themes")],
            user_theme: Some(root.join("config/theme.toml")),
            pins: Some(root.join("config/pins.toml")),
            app_overrides: Some(root.join("config/app-overrides.toml")),
            recent_xbel: Some(root.join("data/recently-used.xbel")),
            app_dirs: vec![root.join("data/applications")],
            icon_dirs: vec![root.join("data/icons")],
            icon_themes: Some(Vec::new()),
            state_dir: Some(root.join("state")),
            cache_dir: Some(root.join("cache")),
            wallpaper_dirs: vec![root.join("config/wallpapers")],
            fcitx5_profile: Some(root.join("config/fcitx5/profile")),
            command_history: Some(root.join("state/command-history.json")),
            launcher_history: Some(root.join("state/launcher-history.json")),
            path_dirs: vec![root.join("bin")],
            sync_config: Some(root.join("config/kylver/sync.toml")),
            sync_dirs: vec![root.join("system/sync"), root.join("config/kylver/sync")],
            decoration_dirs: vec![
                root.join("system/decorations"),
                root.join("config/decorations"),
            ],
            input_config: Some(root.join("config/kylver/input.toml")),
            xdg_env: Some(xdg),
        }
    }

    /// Builds an empty offline path set that never touches the host filesystem.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            system_shell_configs: Vec::new(),
            shell_config: None,
            system_theme: None,
            system_themes: Vec::new(),
            themes_dirs: Vec::new(),
            user_theme: None,
            pins: None,
            app_overrides: None,
            recent_xbel: None,
            app_dirs: Vec::new(),
            icon_dirs: Vec::new(),
            icon_themes: Some(Vec::new()),
            state_dir: None,
            cache_dir: None,
            wallpaper_dirs: Vec::new(),
            fcitx5_profile: None,
            command_history: None,
            launcher_history: None,
            path_dirs: Vec::new(),
            sync_config: None,
            sync_dirs: Vec::new(),
            decoration_dirs: Vec::new(),
            input_config: None,
            xdg_env: None,
        }
    }

    /// Returns all `shell.toml` layer paths in ascending precedence order
    /// ([`Self::system_shell_configs`] followed by [`Self::shell_config`], deduplicated).
    #[must_use]
    pub fn shell_config_layers(&self) -> Vec<PathBuf> {
        let mut layers = self.system_shell_configs.clone();
        if let Some(user_path) = self.shell_config.as_ref() {
            if let Some(pos) = layers.iter().position(|existing| existing == user_path) {
                layers.remove(pos);
            }
            layers.push(user_path.clone());
        }
        layers
    }
}
