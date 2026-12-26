// SPDX-License-Identifier: MIT

use super::*;

pub const SYSTEM_THEME_PATH: &str = "/usr/share/kylver/theme.toml";

pub const SYSTEM_THEMES_DIR: &str = "/usr/share/kylver/themes";

#[must_use]
pub fn user_theme_path() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("theme.toml"))
}

#[must_use]
pub fn user_themes_dir() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("themes"))
}

#[must_use]
pub fn default_themes_dirs_with_env(env: &XdgEnv) -> Vec<PathBuf> {
    let mut dirs = kylver_data_dirs(env, "themes");
    if let Some(user_dir) = env.kylver_config_dir().map(|dir| dir.join("themes")) {
        prioritize_user_dir(&mut dirs, user_dir);
    }
    dirs
}

#[must_use]
pub fn default_themes_dirs() -> Vec<PathBuf> {
    default_themes_dirs_with_env(&XdgEnv::from_env())
}

#[must_use]
pub fn themes_dirs_for_paths(system_path: Option<&Path>, user_path: Option<&Path>) -> Vec<PathBuf> {
    let system_paths: Vec<PathBuf> = system_path.map(Path::to_path_buf).into_iter().collect();
    themes_dirs_for_layers(&system_paths, user_path)
}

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

#[must_use]
pub fn load_merged_from_paths(
    system_path: Option<&Path>,
    user_path: Option<&Path>,
) -> ThemeSnapshot {
    let themes_dirs = themes_dirs_for_paths(system_path, user_path);
    load_merged_from_paths_with_dirs(system_path, user_path, &themes_dirs)
}

#[must_use]
pub fn load_merged_from_paths_with_dirs(
    system_path: Option<&Path>,
    user_path: Option<&Path>,
    themes_dirs: &[PathBuf],
) -> ThemeSnapshot {
    load_merged_from_paths_with_state(system_path, user_path, themes_dirs, None)
}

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
