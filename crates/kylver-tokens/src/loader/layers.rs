// SPDX-License-Identifier: MIT

//! Search path precedence and layered theme loading.
use super::*;

/// Immutable distribution-level theme override file path.
pub const SYSTEM_THEME_PATH: &str = "/usr/share/kylver/theme.toml";

/// Immutable distribution-level directory containing named `.toml` themes.
pub const SYSTEM_THEMES_DIR: &str = "/usr/share/kylver/themes";

/// Resolves the per-user theme override path: `$XDG_CONFIG_HOME/kylver/theme.toml` or
/// `~/.config/kylver/theme.toml`.
#[must_use]
pub fn user_theme_path() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("theme.toml"))
}

/// Resolves the per-user named themes directory: `$XDG_CONFIG_HOME/kylver/themes` or
/// `~/.config/kylver/themes`.
#[must_use]
pub fn user_themes_dir() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("themes"))
}

/// Deterministic helper backing [`default_themes_dirs`] for isolated unit tests.
///
/// Returns named theme search directories in ascending precedence order:
/// `$XDG_DATA_DIRS` (reversed) -> `<exe_dir>/../share/kylver/themes` ->
/// `$XDG_DATA_HOME/kylver/themes` -> `$XDG_CONFIG_HOME/kylver/themes`.
#[must_use]
pub fn default_themes_dirs_with_env(env: &XdgEnv) -> Vec<PathBuf> {
    let mut dirs = kylver_data_dirs(env, "themes");
    if let Some(user_dir) = env.kylver_config_dir().map(|dir| dir.join("themes")) {
        prioritize_user_dir(&mut dirs, user_dir);
    }
    dirs
}

/// Returns the default named theme search directories in ascending precedence order
/// (`$XDG_DATA_DIRS` `kylver/themes`, `<exe_dir>/../share/kylver/themes`,
/// `~/.local/share/kylver/themes`, then `~/.config/kylver/themes`).
#[must_use]
pub fn default_themes_dirs() -> Vec<PathBuf> {
    default_themes_dirs_with_env(&XdgEnv::from_env())
}

/// Derives companion `themes/` directories alongside optional system and user `theme.toml` paths
/// (preserving ascending precedence so user themes override system themes).
#[must_use]
pub fn themes_dirs_for_paths(system_path: Option<&Path>, user_path: Option<&Path>) -> Vec<PathBuf> {
    let system_paths: Vec<PathBuf> = system_path.map(Path::to_path_buf).into_iter().collect();
    themes_dirs_for_layers(&system_paths, user_path)
}

/// Derives companion `themes/` directories alongside ascending `system_paths` and optional
/// `user_path` (preserving ascending precedence so user themes override data/system themes).
#[must_use]
pub fn themes_dirs_for_layers(system_paths: &[PathBuf], user_path: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for parent in system_paths.iter().filter_map(|path| path.parent()) {
        let candidate = parent.join("themes");
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    if let Some(parent) = user_path.and_then(Path::parent) {
        prioritize_user_dir(&mut dirs, parent.join("themes"));
    }
    dirs
}

/// Loads layered theme overrides from `system_path` and `user_path` onto the built-in default
/// (`kylver`), resolving named themes from companion `themes/` directories alongside each
/// path.
///
/// Missing, unreadable, or malformed TOML files are skipped gracefully so a broken edit never
/// prevents the compositor or shell from rendering with a valid theme.
#[must_use]
pub fn load_merged_from_paths(
    system_path: Option<&Path>,
    user_path: Option<&Path>,
) -> ThemeSnapshot {
    let themes_dirs = themes_dirs_for_paths(system_path, user_path);
    load_merged_from_paths_with_dirs(system_path, user_path, &themes_dirs)
}

/// Loads layered theme overrides from `system_path` and `user_path` using explicit named-theme
/// search directories `themes_dirs`.
#[must_use]
pub fn load_merged_from_paths_with_dirs(
    system_path: Option<&Path>,
    user_path: Option<&Path>,
    themes_dirs: &[PathBuf],
) -> ThemeSnapshot {
    load_merged_from_paths_with_state(system_path, user_path, themes_dirs, None)
}

/// Loads layered theme overrides from `system_path` and `user_path`, resolving named themes from
/// `themes_dirs` and applying remembered per-theme wallpaper selections from `wallpaper_state_path`
/// unless `user_path` explicitly overrides `wallpaper`.
#[must_use]
pub fn load_merged_from_paths_with_state(
    system_path: Option<&Path>,
    user_path: Option<&Path>,
    themes_dirs: &[PathBuf],
    wallpaper_state_path: Option<&Path>,
) -> ThemeSnapshot {
    let system_paths: Vec<PathBuf> = system_path.map(Path::to_path_buf).into_iter().collect();
    load_merged_from_layers_with_state(&system_paths, user_path, themes_dirs, wallpaper_state_path)
}

/// Loads layered theme overrides from ascending-precedence `system_paths` (e.g.
/// `/usr/share/kylver/theme.toml`, `/usr/local/share/kylver/theme.toml`,
/// `~/.local/share/kylver/theme.toml`) followed by optional `user_path`, resolving named themes
/// from `themes_dirs` and applying remembered per-theme wallpaper selections from
/// `wallpaper_state_path` unless `user_path` explicitly overrides `wallpaper`.
///
/// Missing, unreadable, or malformed TOML files are skipped gracefully so a broken edit never
/// prevents rendering with a valid theme.
#[must_use]
pub fn load_merged_from_layers_with_state(
    system_paths: &[PathBuf],
    user_path: Option<&Path>,
    themes_dirs: &[PathBuf],
    wallpaper_state_path: Option<&Path>,
) -> ThemeSnapshot {
    let mut tokens = SemanticTokens::default();
    let mut active_preset = DEFAULT_PRESET_NAME.to_owned();
    for path in system_paths {
        apply_layer(path, themes_dirs, &mut tokens, &mut active_preset);
    }
    let user_overrode_wallpaper = user_path
        .is_some_and(|path| apply_layer(path, themes_dirs, &mut tokens, &mut active_preset));
    let mut wallpaper_config = ThemeWallpaperSelection::default();
    if let Some(path) = wallpaper_state_path {
        let state = WallpaperState::load_from_file(path);
        if let Some(entry) = state.get(&active_preset) {
            wallpaper_config = entry.clone();
            if user_overrode_wallpaper {
                wallpaper_config.path.clear();
                wallpaper_config.fit = tokens.wallpaper_fit;
            } else if let Some((wp_path, fit)) = entry.default_image() {
                tokens.wallpaper = Some(wp_path.to_owned());
                tokens.wallpaper_fit = fit;
            }
        }
    }
    if user_overrode_wallpaper {
        wallpaper_config.fit = tokens.wallpaper_fit;
    }
    ThemeSnapshot {
        tokens: tokens.normalized(),
        revision: 1,
        active_preset,
        wallpaper_config,
    }
}

/// Returns whether the layer explicitly sets or clears the wallpaper.
fn apply_layer(
    path: &Path,
    themes_dirs: &[PathBuf],
    tokens: &mut SemanticTokens,
    active_preset: &mut String,
) -> bool {
    let Ok(ov) = ThemeOverride::from_toml_file(path) else {
        return false;
    };
    let overrides_wallpaper = ov.wallpaper.is_some();
    if let Some(preset) = ov.apply_to_with_dirs(tokens, themes_dirs) {
        *active_preset = preset;
    }
    overrides_wallpaper
}

fn prioritize_user_dir(dirs: &mut Vec<PathBuf>, user_dir: PathBuf) {
    if let Some(pos) = dirs.iter().position(|existing| existing == &user_dir) {
        dirs.remove(pos);
    }
    dirs.push(user_dir);
}
