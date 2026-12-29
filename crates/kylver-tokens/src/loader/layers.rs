// SPDX-License-Identifier: MIT

use crate::wallpaper::is_readable_wallpaper_file;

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

#[derive(Debug, Clone, Copy)]
pub struct ThemeLayerPaths<'a> {
    pub system_paths: &'a [PathBuf],
    pub user_path: Option<&'a Path>,
    pub themes_dirs: &'a [PathBuf],
    pub wallpaper_state_path: Option<&'a Path>,
    pub wallpaper_dirs: &'a [PathBuf],
}

#[must_use]
pub fn load_merged_from_layers_with_state(
    system_paths: &[PathBuf],
    user_path: Option<&Path>,
    themes_dirs: &[PathBuf],
    wallpaper_state_path: Option<&Path>,
) -> ThemeSnapshot {
    load_merged_from_layer_paths(&ThemeLayerPaths {
        system_paths,
        user_path,
        themes_dirs,
        wallpaper_state_path,
        wallpaper_dirs: &[],
    })
}

#[must_use]
pub fn load_merged_from_layer_paths(paths: &ThemeLayerPaths<'_>) -> ThemeSnapshot {
    let mut tokens = SemanticTokens::default();
    let mut active_preset = DEFAULT_PRESET_NAME.to_owned();
    for path in paths.system_paths {
        apply_layer(path, paths.themes_dirs, &mut tokens, &mut active_preset);
    }
    let user_overrode_wallpaper = paths
        .user_path
        .is_some_and(|path| apply_layer(path, paths.themes_dirs, &mut tokens, &mut active_preset));
    let mut wallpaper_config = load_theme_wallpaper_selection(
        paths.wallpaper_state_path,
        &active_preset,
        user_overrode_wallpaper,
        &mut tokens,
    );
    apply_wallpaper_fallback(
        paths.wallpaper_dirs,
        &active_preset,
        &mut tokens,
        &mut wallpaper_config,
    );
    ThemeSnapshot {
        tokens: tokens.normalized(),
        revision: 1,
        active_preset,
        wallpaper_config,
    }
}

fn load_theme_wallpaper_selection(
    wallpaper_state_path: Option<&Path>,
    active_preset: &str,
    user_overrode_wallpaper: bool,
    tokens: &mut SemanticTokens,
) -> ThemeWallpaperSelection {
    let mut wallpaper_config = wallpaper_state_path
        .and_then(|path| {
            WallpaperState::load_from_file(path)
                .get(active_preset)
                .cloned()
        })
        .unwrap_or_default();
    if user_overrode_wallpaper {
        wallpaper_config.path.clear();
        wallpaper_config.fit = tokens.wallpaper_fit;
        if tokens.wallpaper.is_none() {
            wallpaper_config.cleared = true;
        }
    } else if let Some((wp_path, fit)) = wallpaper_config.default_image() {
        tokens.wallpaper = Some(wp_path.to_owned());
        tokens.wallpaper_fit = fit;
    }
    wallpaper_config
}

fn apply_wallpaper_fallback(
    wallpaper_dirs: &[PathBuf],
    active_preset: &str,
    tokens: &mut SemanticTokens,
    wallpaper_config: &mut ThemeWallpaperSelection,
) {
    if !wallpaper_dirs.iter().any(|dir| dir.is_dir()) {
        return;
    }
    if wallpaper_config.span.as_ref().is_some_and(|span| {
        !span.path.trim().is_empty() && !is_readable_wallpaper_file(Path::new(&span.path))
    }) {
        wallpaper_config.span = None;
    }
    wallpaper_config.outputs.retain(|entry| {
        entry.path.trim().is_empty() || is_readable_wallpaper_file(Path::new(&entry.path))
    });
    match resolve_theme_wallpaper_fallback(
        wallpaper_dirs,
        active_preset,
        tokens.wallpaper.as_deref(),
        wallpaper_config.cleared,
    ) {
        Some(resolved) => {
            if tokens.wallpaper.as_deref() != Some(resolved.as_str()) {
                tokens.wallpaper = Some(resolved);
                tokens.wallpaper_fit = WallpaperFit::Cover;
            }
        }
        None => {
            tokens.wallpaper = None;
        }
    }
}

fn apply_layer(
    path: &Path,
    themes_dirs: &[PathBuf],
    tokens: &mut SemanticTokens,
    active_preset: &mut String,
) -> bool {
    let Some(ov) = parse_theme_layer_lenient(path) else {
        return false;
    };
    let overrides_wallpaper = ov.wallpaper.is_some();
    if let Some(preset) = ov.apply_to_with_dirs(tokens, themes_dirs) {
        *active_preset = preset;
    }
    overrides_wallpaper
}

fn parse_theme_layer_lenient(path: &Path) -> Option<ThemeOverride> {
    let raw = fs::read_to_string(path).ok()?;
    if let Ok(ov) = ThemeOverride::from_toml_str(&raw) {
        return Some(ov);
    }
    let table = toml::from_str::<toml::Table>(&raw).ok()?;
    let mut kept = toml::Table::new();
    let mut prefix = Vec::new();
    merge_valid_theme_fields(&mut kept, &mut prefix, table);
    toml::Value::Table(kept).try_into::<ThemeOverride>().ok()
}

fn theme_table_at_path_mut<'a>(
    mut table: &'a mut toml::Table,
    path: &[String],
) -> &'a mut toml::Table {
    for segment in path {
        if !table.get(segment).is_some_and(toml::Value::is_table) {
            table.insert(segment.clone(), toml::Value::Table(toml::Table::new()));
        }
        table = table
            .get_mut(segment)
            .and_then(toml::Value::as_table_mut)
            .expect("inserted theme table at segment");
    }
    table
}

fn try_insert_valid_theme_value(
    root: &mut toml::Table,
    path: &[String],
    key: &str,
    value: &toml::Value,
) {
    let mut candidate = root.clone();
    theme_table_at_path_mut(&mut candidate, path).insert(key.to_owned(), value.clone());
    if toml::Value::Table(candidate.clone())
        .try_into::<ThemeOverride>()
        .is_ok()
    {
        *root = candidate;
    }
}

fn merge_valid_theme_fields(root: &mut toml::Table, path: &mut Vec<String>, overlay: toml::Table) {
    for (key, value) in overlay {
        match value {
            toml::Value::Table(sub) => {
                let mut candidate = root.clone();
                theme_table_at_path_mut(&mut candidate, path)
                    .insert(key.clone(), toml::Value::Table(sub.clone()));
                if toml::Value::Table(candidate.clone())
                    .try_into::<ThemeOverride>()
                    .is_ok()
                {
                    *root = candidate;
                } else {
                    path.push(key);
                    merge_valid_theme_fields(root, path, sub);
                    path.pop();
                }
            }
            other => try_insert_valid_theme_value(root, path, &key, &other),
        }
    }
}

fn prioritize_user_dir(dirs: &mut Vec<PathBuf>, user_dir: PathBuf) {
    if let Some(pos) = dirs.iter().position(|existing| existing == &user_dir) {
        dirs.remove(pos);
    }
    dirs.push(user_dir);
}
