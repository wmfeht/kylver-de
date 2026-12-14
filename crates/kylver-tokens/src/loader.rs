//! Sparse TOML theme overrides, layered system/user config loading, and atomic [`ThemeStore`]
//! reloads.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::color::Rgba;
use crate::error::TokenError;
use crate::paths::{XdgEnv, kylver_data_dirs, kylver_data_file_candidates};
use crate::presets::{BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, preset_by_name};
use crate::tokens::{
    MAX_ROUNDNESS, MAX_WINDOW_GAP, MIN_ROUNDNESS, SemanticTokens, clamp_roundness,
};
use crate::wallpaper::{
    WallpaperFit, WallpaperState, default_wallpaper_dirs, default_wallpaper_dirs_with_env,
    user_wallpaper_state_path,
};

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
        if let Some(pos) = dirs.iter().position(|existing| existing == &user_dir) {
            dirs.remove(pos);
        }
        dirs.push(user_dir);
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
    for path in system_paths.iter().map(PathBuf::as_path) {
        if let Some(parent) = path.parent() {
            let candidate = parent.join("themes");
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    if let Some(parent) = user_path.and_then(Path::parent) {
        let candidate = parent.join("themes");
        if let Some(pos) = dirs.iter().position(|existing| existing == &candidate) {
            dirs.remove(pos);
        }
        dirs.push(candidate);
    }
    dirs
}

/// Normalizes a theme slug (trimmed, lowercase, `_` replaced with `-`).
#[must_use]
pub fn normalize_theme_slug(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

/// Discovers named `.toml` themes across `dirs` (ascending precedence: later directories override
/// earlier directories on slug collision).
fn discover_themes_map_in_dirs(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut discovered: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let slug = normalize_theme_slug(stem);
            if !slug.is_empty() {
                discovered.insert(slug, path);
            }
        }
    }
    discovered
}

/// Discovers custom `.toml` theme files across `dirs` in ascending precedence order (later dirs win
/// over earlier directories on slug collision).
#[must_use]
pub fn discover_themes_in_dirs(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    discover_themes_map_in_dirs(dirs).into_iter().collect()
}

/// Metadata and resolved tokens for a single theme entry in the Theme Library catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeCatalogInfo {
    /// Canonical normalized theme slug (e.g. `"kylver-dark"`, `"tokyo-night"`, `"everforest"`).
    pub slug: String,
    /// Resolved semantic tokens for palette swatches and light/dark polarity inspection.
    pub tokens: SemanticTokens,
    /// `true` when backed by a discovered `.toml` theme file on disk (custom theme or custom
    /// override of a built-in preset slug).
    pub is_custom: bool,
    /// Path to the backing `.toml` theme file when [`Self::is_custom`] is `true`, or `None` for
    /// pure built-in presets.
    pub path: Option<PathBuf>,
}

/// Returns all available theme slugs (built-in presets in canonical order followed by discovered
/// custom `.toml` themes from `dirs`, deduplicated).
#[must_use]
pub fn available_theme_names_in_dirs(dirs: &[PathBuf]) -> Vec<String> {
    available_theme_names_from_discovered(&discover_themes_map_in_dirs(dirs))
}

fn available_theme_names_from_discovered(discovered: &BTreeMap<String, PathBuf>) -> Vec<String> {
    let mut names: Vec<String> = BUNDLED_PRESET_NAMES
        .iter()
        .map(|&name| name.to_owned())
        .collect();
    for slug in discovered.keys() {
        if !names.iter().any(|existing| existing == slug) {
            names.push(slug.clone());
        }
    }
    names
}

/// Returns catalog metadata and resolved tokens for every available theme (built-in presets in
/// canonical order followed by discovered custom `.toml` themes from `dirs`, deduplicated).
#[must_use]
pub fn available_theme_catalog_in_dirs(dirs: &[PathBuf]) -> Vec<ThemeCatalogInfo> {
    let discovered = discover_themes_map_in_dirs(dirs);
    let parsed_overrides: BTreeMap<String, ThemeOverride> = discovered
        .iter()
        .filter_map(|(slug, path)| {
            ThemeOverride::from_toml_file(path)
                .ok()
                .map(|ov| (slug.clone(), ov))
        })
        .collect();
    let mut catalog = Vec::new();
    let mut visited = HashSet::new();

    for slug in available_theme_names_from_discovered(&discovered) {
        let custom_path = parsed_overrides
            .contains_key(&slug)
            .then(|| discovered.get(&slug).cloned())
            .flatten();
        visited.clear();
        let Some((resolved_slug, tokens)) =
            resolve_theme_from_parsed(&slug, &parsed_overrides, &mut visited)
        else {
            continue;
        };
        let is_custom = custom_path.is_some();
        catalog.push(ThemeCatalogInfo {
            slug: resolved_slug,
            tokens,
            is_custom,
            path: custom_path,
        });
    }

    catalog
}

/// Resolves a theme by slug against custom `.toml` files in `dirs` (highest precedence wins)
/// before falling back to built-in presets.
#[must_use]
pub fn resolve_theme_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<(String, SemanticTokens)> {
    let discovered = discover_themes_map_in_dirs(dirs);
    let mut visited = HashSet::new();
    resolve_theme_recursive(name, &discovered, &mut visited)
}

/// Resolves a theme by slug against the default system and user `themes/` directories and
/// built-in presets.
#[must_use]
pub fn resolve_theme_default(name: &str) -> Option<(String, SemanticTokens)> {
    resolve_theme_in_dirs(name, &default_themes_dirs())
}

fn resolve_theme_recursive(
    name: &str,
    discovered: &BTreeMap<String, PathBuf>,
    visited: &mut HashSet<String>,
) -> Option<(String, SemanticTokens)> {
    let slug = normalize_theme_slug(name);
    if slug.is_empty() {
        return None;
    }

    if !visited.contains(&slug)
        && let Some(path) = discovered.get(&slug)
        && let Ok(ov) = ThemeOverride::from_toml_file(path)
    {
        visited.insert(slug.clone());
        let mut tokens = SemanticTokens::default();
        if ov.preset.is_none() {
            // Standalone custom themes without a base preset should derive their own ANSI palette
            // from their authored colors and never inherit Arctic Dusk's [external] editor hints.
            tokens.ansi = None;
            tokens.external.clear();
        }
        let _ = ov.apply_to_with_discovered(&mut tokens, discovered, visited);
        if ov.name.as_deref().is_none_or(|n| n.trim().is_empty()) {
            tokens.name = slug.clone();
        }
        visited.remove(&slug);
        return Some((slug, tokens.normalized()));
    }

    preset_by_name(&slug).map(|preset| (preset.name.clone(), preset))
}

fn resolve_theme_from_parsed(
    name: &str,
    parsed: &BTreeMap<String, ThemeOverride>,
    visited: &mut HashSet<String>,
) -> Option<(String, SemanticTokens)> {
    let slug = normalize_theme_slug(name);
    if slug.is_empty() {
        return None;
    }

    if !visited.contains(&slug)
        && let Some(ov) = parsed.get(&slug)
    {
        visited.insert(slug.clone());
        let mut tokens = SemanticTokens::default();
        if ov.preset.is_none() {
            tokens.ansi = None;
            tokens.external.clear();
        }
        let _ = ov.apply_to_with_parsed(&mut tokens, parsed, visited);
        if ov.name.as_deref().is_none_or(|n| n.trim().is_empty()) {
            tokens.name = slug.clone();
        }
        visited.remove(&slug);
        return Some((slug, tokens.normalized()));
    }

    preset_by_name(&slug).map(|preset| (preset.name.clone(), preset))
}

/// Sparse surface color overrides (`[surface]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceOverride {
    /// Override for `surface.base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    /// Override for `surface.raised`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised: Option<Rgba>,
    /// Override for `surface.bar`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<Rgba>,
    /// Override for `surface.elevated`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated: Option<Rgba>,
    /// Override for `surface.overlay`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay: Option<Rgba>,
    /// Override for `surface.accent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    /// Override for `surface.scrim`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrim: Option<Rgba>,
}

/// Sparse border color overrides (`[border]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BorderOverride {
    /// Override for `border.subtle`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtle: Option<Rgba>,
    /// Override for `border.base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    /// Override for `border.accent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    /// Override for `border.danger`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<Rgba>,
}

/// Sparse text color overrides (`[text]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextOverride {
    /// Override for `text.strong`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strong: Option<Rgba>,
    /// Override for `text.base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<Rgba>,
    /// Override for `text.muted`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<Rgba>,
    /// Override for `text.accent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<Rgba>,
    /// Override for `text.danger`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub danger: Option<Rgba>,
    /// Override for `text.warning`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<Rgba>,
    /// Override for `text.success`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<Rgba>,
}

/// Sparse spacing overrides (`[space]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceOverride {
    /// Override for `space.xs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xs: Option<f32>,
    /// Override for `space.sm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sm: Option<f32>,
    /// Override for `space.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md: Option<f32>,
    /// Override for `space.lg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lg: Option<f32>,
    /// Override for `space.xl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xl: Option<f32>,
    /// Override for `space.bar_height`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_height: Option<f32>,
    /// Override for `space.inner_gap` (`0..=64` px).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner_gap: Option<f32>,
    /// Override for `space.outer_gap` (`0..=64` px).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outer_gap: Option<f32>,
}

/// Sparse typography overrides (`[typography]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeOverride {
    /// Override for `typography.sans`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sans: Option<String>,
    /// Override for `typography.mono`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mono: Option<String>,
    /// Override for `typography.base_size`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_size: Option<f32>,
}

/// Sparse motion overrides (`[motion]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionOverride {
    /// Override for `motion.spring_stiffness`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spring_stiffness: Option<f32>,
    /// Override for `motion.spring_damping`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spring_damping: Option<f32>,
    /// Override for `motion.animations_enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animations_enabled: Option<bool>,
    /// Override for `motion.workspace_slide_gap`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_slide_gap: Option<f32>,
}

/// Sparse transparency & frosted-glass overrides (`[transparency]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransparencyOverride {
    /// Override for `transparency.surface_opacity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface_opacity: Option<f32>,
    /// Override for `transparency.raised_opacity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised_opacity: Option<f32>,
    /// Override for `transparency.frosted_glass`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frosted_glass: Option<bool>,
    /// Override for `transparency.backdrop_blur`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_blur: Option<f32>,
    /// Override for `transparency.unfocused_multiplier`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unfocused_multiplier: Option<f32>,
}

/// Sparse drop-shadow & glow effect overrides (`[effects]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SurfaceEffectsOverride {
    /// Override for `effects.shadow_blur`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_blur: Option<f32>,
    /// Override for `effects.shadow_spread`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_spread: Option<f32>,
    /// Override for `effects.shadow_offset_y`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_offset_y: Option<f32>,
    /// Override for `effects.glow_blur`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_blur: Option<f32>,
    /// Override for `effects.glow_spread`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_spread: Option<f32>,
    /// Override for `effects.glow_enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glow_enabled: Option<bool>,
    /// Override for `effects.bar_glow`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_glow: Option<bool>,
    /// Override for `effects.shadow_enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_enabled: Option<bool>,
    /// Override for `effects.bar_shadow`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_shadow: Option<bool>,
    /// Override for `effects.panel_border`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_border: Option<bool>,
    /// Override for `effects.bar_border`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_border: Option<bool>,
    /// Override for `effects.bar_decoration_effects`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_decoration_effects: Option<bool>,
    /// Override for `effects.shell_inherit_decorations`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_inherit_decorations: Option<bool>,
}

/// Sparse 16-color ANSI terminal palette overrides (`[ansi]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnsiOverride {
    /// Override for ANSI color 0 (`black`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub black: Option<Rgba>,
    /// Override for ANSI color 1 (`red`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub red: Option<Rgba>,
    /// Override for ANSI color 2 (`green`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub green: Option<Rgba>,
    /// Override for ANSI color 3 (`yellow`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yellow: Option<Rgba>,
    /// Override for ANSI color 4 (`blue`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blue: Option<Rgba>,
    /// Override for ANSI color 5 (`magenta`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magenta: Option<Rgba>,
    /// Override for ANSI color 6 (`cyan`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cyan: Option<Rgba>,
    /// Override for ANSI color 7 (`white`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub white: Option<Rgba>,
    /// Override for ANSI color 8 (`bright_black`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_black: Option<Rgba>,
    /// Override for ANSI color 9 (`bright_red`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_red: Option<Rgba>,
    /// Override for ANSI color 10 (`bright_green`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_green: Option<Rgba>,
    /// Override for ANSI color 11 (`bright_yellow`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_yellow: Option<Rgba>,
    /// Override for ANSI color 12 (`bright_blue`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_blue: Option<Rgba>,
    /// Override for ANSI color 13 (`bright_magenta`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_magenta: Option<Rgba>,
    /// Override for ANSI color 14 (`bright_cyan`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_cyan: Option<Rgba>,
    /// Override for ANSI color 15 (`bright_white`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bright_white: Option<Rgba>,
}

impl AnsiOverride {
    /// Returns `true` if at least one ANSI color override is set.
    #[must_use]
    pub const fn has_any(&self) -> bool {
        self.black.is_some()
            || self.red.is_some()
            || self.green.is_some()
            || self.yellow.is_some()
            || self.blue.is_some()
            || self.magenta.is_some()
            || self.cyan.is_some()
            || self.white.is_some()
            || self.bright_black.is_some()
            || self.bright_red.is_some()
            || self.bright_green.is_some()
            || self.bright_yellow.is_some()
            || self.bright_blue.is_some()
            || self.bright_magenta.is_some()
            || self.bright_cyan.is_some()
            || self.bright_white.is_some()
    }
}

/// Sparse TOML theme override document layered on top of a built-in preset or base theme.
///
/// Colors accept `#RGB`, `#RRGGBB`, or `#RRGGBBAA` hex strings. `roundness` accepts either a
/// floating-point multiplier (`0.0..=2.0`) or an integer percentage (`0..=200`), both clamped
/// safely into `[0.0, 2.0]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverride {
    /// Optional built-in preset slug to start from (e.g. `"tokyo-night"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Optional custom display name override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional light/dark polarity override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_light: Option<bool>,
    /// Optional base corner radius override in logical pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_radius: Option<f32>,
    /// Optional parametric roundness override (`0.0..=2.0` float or `0..=200` integer percent).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_roundness"
    )]
    pub roundness: Option<f32>,
    /// Optional window decoration pack identifier override (e.g. `"kylver.default"`,
    /// `"kylver.neon"`, `"kylver.minimal"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoration: Option<String>,
    /// Optional desktop wallpaper image path override (empty string clears wallpaper).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper: Option<String>,
    /// Optional desktop wallpaper scaling/alignment fit mode override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper_fit: Option<WallpaperFit>,
    /// Sparse surface color overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<SurfaceOverride>,
    /// Sparse border color overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderOverride>,
    /// Sparse text color overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<TextOverride>,
    /// Sparse spacing overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceOverride>,
    /// Sparse typography overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typography: Option<TypeOverride>,
    /// Sparse motion overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<MotionOverride>,
    /// Sparse transparency overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transparency: Option<TransparencyOverride>,
    /// Sparse drop-shadow and glow overrides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects: Option<SurfaceEffectsOverride>,
    /// Sparse 16-color ANSI terminal palette overrides (`[ansi]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ansi: Option<AnsiOverride>,
    /// Sparse per-target external theme hints (`[external.<target>]`), merged per target key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub external: BTreeMap<String, BTreeMap<String, String>>,
}

impl ThemeOverride {
    /// Parses a sparse [`ThemeOverride`] from a TOML string.
    ///
    /// # Errors
    ///
    /// Returns [`TokenError::InvalidToml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, TokenError> {
        toml::from_str(raw).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }

    /// Reads and parses a sparse [`ThemeOverride`] from a TOML file on disk.
    ///
    /// # Errors
    ///
    /// Returns [`TokenError::Io`] if reading fails, or [`TokenError::InvalidToml`] if parsing
    /// fails.
    pub fn from_toml_file(path: &Path) -> Result<Self, TokenError> {
        let raw = fs::read_to_string(path).map_err(|err| TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Self::from_toml_str(&raw)
    }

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

    fn apply_fields(&self, tokens: &mut SemanticTokens) {
        if let Some(name) = self.name.as_deref() {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                tokens.name = trimmed.to_owned();
            }
        }
        if let Some(is_light) = self.is_light {
            tokens.is_light = is_light;
        }
        if let Some(base_radius) = self.base_radius {
            tokens.base_radius = base_radius;
        }
        if let Some(roundness) = self.roundness {
            tokens.roundness = clamp_roundness(roundness);
        }
        if let Some(decoration) = self.decoration.as_deref() {
            let trimmed = decoration.trim();
            if !trimmed.is_empty() {
                tokens.decoration = trimmed.to_owned();
            }
        }
        if let Some(wallpaper) = self.wallpaper.as_deref() {
            let trimmed = wallpaper.trim();
            tokens.wallpaper = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if let Some(fit) = self.wallpaper_fit {
            tokens.wallpaper_fit = fit;
        }

        if let Some(surface) = &self.surface {
            if let Some(v) = surface.base {
                tokens.surface.base = v;
            }
            if let Some(v) = surface.raised {
                tokens.surface.raised = v;
            }
            if let Some(v) = surface.bar {
                tokens.surface.bar = v;
            }
            if let Some(v) = surface.elevated {
                tokens.surface.elevated = v;
            }
            if let Some(v) = surface.overlay {
                tokens.surface.overlay = v;
            }
            if let Some(v) = surface.accent {
                tokens.surface.accent = v;
            }
            if let Some(v) = surface.scrim {
                tokens.surface.scrim = v;
            }
        }

        if let Some(border) = &self.border {
            if let Some(v) = border.subtle {
                tokens.border.subtle = v;
            }
            if let Some(v) = border.base {
                tokens.border.base = v;
            }
            if let Some(v) = border.accent {
                tokens.border.accent = v;
            }
            if let Some(v) = border.danger {
                tokens.border.danger = v;
            }
        }

        if let Some(text) = &self.text {
            if let Some(v) = text.strong {
                tokens.text.strong = v;
            }
            if let Some(v) = text.base {
                tokens.text.base = v;
            }
            if let Some(v) = text.muted {
                tokens.text.muted = v;
            }
            if let Some(v) = text.accent {
                tokens.text.accent = v;
            }
            if let Some(v) = text.danger {
                tokens.text.danger = v;
            }
            if let Some(v) = text.warning {
                tokens.text.warning = v;
            }
            if let Some(v) = text.success {
                tokens.text.success = v;
            }
        }

        if let Some(space) = &self.space {
            if let Some(v) = space.xs {
                tokens.space.xs = v;
            }
            if let Some(v) = space.sm {
                tokens.space.sm = v;
            }
            if let Some(v) = space.md {
                tokens.space.md = v;
            }
            if let Some(v) = space.lg {
                tokens.space.lg = v;
            }
            if let Some(v) = space.xl {
                tokens.space.xl = v;
            }
            if let Some(v) = space.bar_height {
                tokens.space.bar_height = v;
            }
            if let Some(v) = space.inner_gap {
                tokens.space.inner_gap = v;
            }
            if let Some(v) = space.outer_gap {
                tokens.space.outer_gap = v;
            }
        }

        if let Some(typography) = &self.typography {
            if let Some(sans) = &typography.sans {
                tokens.typography.sans = sans.clone();
            }
            if let Some(mono) = &typography.mono {
                tokens.typography.mono = mono.clone();
            }
            if let Some(base_size) = typography.base_size {
                tokens.typography.base_size = base_size;
            }
        }

        if let Some(motion) = &self.motion {
            if let Some(v) = motion.spring_stiffness {
                tokens.motion.spring_stiffness = v;
            }
            if let Some(v) = motion.spring_damping {
                tokens.motion.spring_damping = v;
            }
            if let Some(v) = motion.animations_enabled {
                tokens.motion.animations_enabled = v;
            }
            if let Some(v) = motion.workspace_slide_gap {
                tokens.motion.workspace_slide_gap = v;
            }
        }

        if let Some(transparency) = &self.transparency {
            if let Some(v) = transparency.surface_opacity {
                tokens.transparency.surface_opacity = v;
            }
            if let Some(v) = transparency.raised_opacity {
                tokens.transparency.raised_opacity = v;
            }
            if let Some(v) = transparency.frosted_glass {
                tokens.transparency.frosted_glass = v;
            }
            if let Some(v) = transparency.backdrop_blur {
                tokens.transparency.backdrop_blur = v;
            }
            if let Some(v) = transparency.unfocused_multiplier {
                tokens.transparency.unfocused_multiplier = v;
            }
        }

        if let Some(effects) = &self.effects {
            if let Some(v) = effects.shadow_blur {
                tokens.effects.shadow_blur = v;
            }
            if let Some(v) = effects.shadow_spread {
                tokens.effects.shadow_spread = v;
            }
            if let Some(v) = effects.shadow_offset_y {
                tokens.effects.shadow_offset_y = v;
            }
            if let Some(v) = effects.glow_blur {
                tokens.effects.glow_blur = v;
            }
            if let Some(v) = effects.glow_spread {
                tokens.effects.glow_spread = v;
            }
            if let Some(v) = effects.glow_enabled {
                tokens.effects.glow_enabled = Some(v);
            }
            if let Some(v) = effects.bar_glow {
                tokens.effects.bar_glow = v;
            }
            if let Some(v) = effects.shadow_enabled {
                tokens.effects.shadow_enabled = Some(v);
            }
            if let Some(v) = effects.bar_shadow {
                tokens.effects.bar_shadow = v;
            }
            if let Some(v) = effects.panel_border {
                tokens.effects.panel_border = v;
            }
            if let Some(v) = effects.bar_border {
                tokens.effects.bar_border = v;
            }
            if let Some(v) = effects.bar_decoration_effects {
                tokens.effects.bar_decoration_effects = v;
            }
            if let Some(v) = effects.shell_inherit_decorations {
                tokens.effects.shell_inherit_decorations = v;
            }
        }

        if let Some(ansi_ov) = &self.ansi
            && ansi_ov.has_any()
        {
            let mut palette = tokens.resolved_ansi();
            if let Some(v) = ansi_ov.black {
                palette.black = v;
            }
            if let Some(v) = ansi_ov.red {
                palette.red = v;
            }
            if let Some(v) = ansi_ov.green {
                palette.green = v;
            }
            if let Some(v) = ansi_ov.yellow {
                palette.yellow = v;
            }
            if let Some(v) = ansi_ov.blue {
                palette.blue = v;
            }
            if let Some(v) = ansi_ov.magenta {
                palette.magenta = v;
            }
            if let Some(v) = ansi_ov.cyan {
                palette.cyan = v;
            }
            if let Some(v) = ansi_ov.white {
                palette.white = v;
            }
            if let Some(v) = ansi_ov.bright_black {
                palette.bright_black = v;
            }
            if let Some(v) = ansi_ov.bright_red {
                palette.bright_red = v;
            }
            if let Some(v) = ansi_ov.bright_green {
                palette.bright_green = v;
            }
            if let Some(v) = ansi_ov.bright_yellow {
                palette.bright_yellow = v;
            }
            if let Some(v) = ansi_ov.bright_blue {
                palette.bright_blue = v;
            }
            if let Some(v) = ansi_ov.bright_magenta {
                palette.bright_magenta = v;
            }
            if let Some(v) = ansi_ov.bright_cyan {
                palette.bright_cyan = v;
            }
            if let Some(v) = ansi_ov.bright_white {
                palette.bright_white = v;
            }
            tokens.ansi = Some(palette);
        }

        for (target, hints) in &self.external {
            let target_key = target.trim();
            if target_key.is_empty() {
                continue;
            }
            let entry = tokens.external.entry(target_key.to_owned()).or_default();
            for (k, v) in hints {
                let key = k.trim();
                if key.is_empty() {
                    continue;
                }
                let val = v.trim();
                if val.is_empty() {
                    entry.remove(key);
                } else {
                    entry.insert(key.to_owned(), val.to_owned());
                }
            }
            if entry.is_empty() {
                tokens.external.remove(target_key);
            }
        }

        *tokens = tokens.clone().normalized();
    }
}

/// Immutable snapshot of the resolved theme published atomically by [`ThemeStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeSnapshot {
    /// Resolved semantic design tokens.
    pub tokens: SemanticTokens,
    /// Monotonically increasing revision counter bumped on every reload or update.
    pub revision: u64,
    /// Active built-in preset slug (`"kylver"` by default).
    pub active_preset: String,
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
    let mut user_overrode_wallpaper = false;

    for path in system_paths {
        if let Ok(ov) = ThemeOverride::from_toml_file(path)
            && let Some(preset) = ov.apply_to_with_dirs(&mut tokens, themes_dirs)
        {
            active_preset = preset;
        }
    }

    if let Some(path) = user_path
        && let Ok(ov) = ThemeOverride::from_toml_file(path)
    {
        user_overrode_wallpaper = ov.wallpaper.is_some();
        if let Some(preset) = ov.apply_to_with_dirs(&mut tokens, themes_dirs) {
            active_preset = preset;
        }
    }

    if !user_overrode_wallpaper && let Some(state_path) = wallpaper_state_path {
        let state = WallpaperState::load_from_file(state_path);
        if let Some(entry) = state.get(&active_preset)
            && !entry.path.trim().is_empty()
        {
            tokens.wallpaper = Some(entry.path.clone());
            tokens.wallpaper_fit = entry.fit;
        }
    }

    ThemeSnapshot {
        tokens: tokens.normalized(),
        revision: 1,
        active_preset,
    }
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
        let next = Arc::new(ThemeSnapshot {
            tokens,
            revision: guard.revision.saturating_add(1),
            active_preset,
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
        if let Some(state_path) = self.wallpaper_state_path.as_deref() {
            let state = WallpaperState::load_from_file(state_path);
            if let Some(entry) = state.get(&slug)
                && !entry.path.trim().is_empty()
            {
                tokens.wallpaper = Some(entry.path.clone());
                tokens.wallpaper_fit = entry.fit;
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
        });
        *guard = Arc::clone(&next);
        next
    }

    /// Persists `preset = "<preset_name>"` into the configured user `theme.toml` (when present)
    /// and clears any stale top-level `decoration` or `wallpaper` override so the chosen theme's
    /// own decoration pack and remembered per-theme wallpaper apply cleanly.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] if the existing file cannot be
    /// parsed or written atomically.
    pub fn persist_user_preset(&self, preset_name: &str) -> Result<(), TokenError> {
        let slug = normalize_theme_slug(preset_name);
        self.update_user_toml_table(|table| {
            table.insert("preset".to_owned(), toml::Value::String(slug));
            table.remove("decoration");
            table.remove("wallpaper");
            table.remove("wallpaper_fit");
        })
    }

    /// Persists a per-theme wallpaper selection into `wallpapers.toml` (and clears any stale
    /// global `wallpaper` override in `theme.toml` if present). Passing `path = None` clears the
    /// remembered wallpaper for `theme_slug`.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::wallpaper_state_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on write failure.
    pub fn persist_user_wallpaper(
        &self,
        theme_slug: &str,
        path: Option<&str>,
        fit: Option<WallpaperFit>,
    ) -> Result<(), TokenError> {
        if let Some(state_path) = self.wallpaper_state_path.as_deref() {
            let mut state = WallpaperState::load_from_file(state_path);
            match path.map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => {
                    let effective_fit = fit.unwrap_or_else(|| {
                        state
                            .get(theme_slug)
                            .map_or(WallpaperFit::Cover, |existing| existing.fit)
                    });
                    state.set(theme_slug, p.to_owned(), effective_fit);
                }
                None => {
                    state.clear(theme_slug);
                }
            }
            state.save_to_file(state_path)?;
        }
        if let Some(user_path) = self.user_path.as_deref()
            && user_path.exists()
        {
            let _ = self.update_user_toml_table(|table| {
                table.remove("wallpaper");
                table.remove("wallpaper_fit");
            });
        }
        Ok(())
    }

    /// Persists `decoration = "<decoration_id>"` into the configured user `theme.toml`.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_decoration(&self, decoration_id: &str) -> Result<(), TokenError> {
        let trimmed = decoration_id.trim().to_owned();
        self.update_user_toml_table(|table| {
            table.insert("decoration".to_owned(), toml::Value::String(trimmed));
        })
    }

    /// Persists `roundness = <0.0..=2.0>` into the configured user `theme.toml`.
    ///
    /// Writes a TOML floating-point multiplier clamped to `[0.0, 2.0]` so every value —
    /// including `0.01` (1%) and `0.02` (2%), which would collide with legacy integer
    /// multiplier shorthand `1` / `2` if serialized as integer percentages — round-trips
    /// accurately on reload.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None` and `roundness` is finite.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidValue`] if `roundness` is non-finite (`NaN` or `±Inf`), or
    /// [`TokenError::InvalidToml`] / [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_roundness(&self, roundness: f32) -> Result<(), TokenError> {
        if !roundness.is_finite() {
            return Err(TokenError::InvalidValue(
                "roundness must be a finite number".to_owned(),
            ));
        }
        let clamped = f32_to_toml_f64(clamp_roundness(roundness));
        self.update_user_toml_table(|table| {
            table.insert("roundness".to_owned(), toml::Value::Float(clamped));
        })
    }

    /// Persists `[typography] base_size = <px>` into the configured user `theme.toml`.
    ///
    /// Clamps `px` to `[8.0, 28.0]`. Returns `Ok(())` as a no-op when [`Self::user_path`] is
    /// `None` and `px` is finite.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidValue`] if `px` is non-finite (`NaN` or `±Inf`), or
    /// [`TokenError::InvalidToml`] / [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_base_size(&self, px: f32) -> Result<(), TokenError> {
        if !px.is_finite() {
            return Err(TokenError::InvalidValue(
                "typography.base_size must be a finite number".to_owned(),
            ));
        }
        let clamped = f32_to_toml_f64(px.clamp(8.0, 28.0));
        self.update_user_toml_table(|table| {
            let entry = table
                .entry("typography".to_owned())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::Table::new());
            }
            if let Some(typo) = entry.as_table_mut() {
                typo.insert("base_size".to_owned(), toml::Value::Float(clamped));
            }
        })
    }

    /// Atomically merges all `Some(...)` fields from `patch` into the configured user `theme.toml`
    /// while preserving all untouched keys and sub-tables.
    ///
    /// - `roundness: Some(v)` is clamped via [`clamp_roundness`] before writing.
    /// - `wallpaper: Some("")` (or whitespace-only) removes the `wallpaper` key cleanly.
    /// - Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_override(&self, patch: &ThemeOverride) -> Result<(), TokenError> {
        self.update_user_toml_table(|table| {
            merge_override_into_toml_table(table, patch);
        })
    }

    /// Clears all sparse override keys and sub-tables in the configured user `theme.toml` while
    /// preserving `preset = "<active_preset>"` (or the currently active preset slug from
    /// [`Self::snapshot`]), writing atomically.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on parse or filesystem failure.
    pub fn reset_user_overrides(&self) -> Result<(), TokenError> {
        let fallback_preset = normalize_theme_slug(&self.snapshot().active_preset);
        self.update_user_toml_table(|table| {
            let preset = table
                .get("preset")
                .and_then(toml::Value::as_str)
                .map(normalize_theme_slug)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if fallback_preset.is_empty() {
                        DEFAULT_PRESET_NAME.to_owned()
                    } else {
                        fallback_preset
                    }
                });
            table.clear();
            table.insert("preset".to_owned(), toml::Value::String(preset));
        })
    }

    fn update_user_toml_table(
        &self,
        mutate: impl FnOnce(&mut toml::Table),
    ) -> Result<(), TokenError> {
        let Some(path) = self.user_path.as_deref() else {
            return Ok(());
        };
        let mut table = if path.exists() {
            let raw = fs::read_to_string(path).map_err(|err| TokenError::Io {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
            toml::from_str::<toml::Table>(&raw)
                .map_err(|err| TokenError::InvalidToml(err.to_string()))?
        } else {
            toml::Table::new()
        };

        mutate(&mut table);

        let serialized = toml::to_string_pretty(&table)
            .map_err(|err| TokenError::InvalidToml(err.to_string()))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| TokenError::Io {
                path: parent.display().to_string(),
                message: err.to_string(),
            })?;
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("theme.toml");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, serialized).map_err(|err| TokenError::Io {
            path: tmp_path.display().to_string(),
            message: err.to_string(),
        })?;
        fs::rename(&tmp_path, path).map_err(|err| TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Ok(())
    }
}

fn insert_opt_rgba(table: &mut toml::Table, key: &str, value: Option<Rgba>) {
    if let Some(color) = value {
        table.insert(key.to_owned(), toml::Value::String(color.to_string()));
    }
}

fn f32_to_toml_f64(value: f32) -> f64 {
    let normalized = if value == 0.0 { 0.0 } else { value };
    normalized
        .to_string()
        .parse::<f64>()
        .unwrap_or_else(|_| f64::from(normalized))
}

fn insert_opt_f32(table: &mut toml::Table, key: &str, value: Option<f32>) {
    if let Some(v) = value
        && v.is_finite()
    {
        table.insert(key.to_owned(), toml::Value::Float(f32_to_toml_f64(v)));
    }
}

fn insert_opt_bool(table: &mut toml::Table, key: &str, value: Option<bool>) {
    if let Some(v) = value {
        table.insert(key.to_owned(), toml::Value::Boolean(v));
    }
}

fn insert_opt_trimmed_or_remove(table: &mut toml::Table, key: &str, value: Option<&str>) {
    if let Some(raw) = value {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            table.remove(key);
        } else {
            table.insert(key.to_owned(), toml::Value::String(trimmed.to_owned()));
        }
    }
}

fn merge_subtable(root: &mut toml::Table, key: &str, merge: impl FnOnce(&mut toml::Table)) {
    if let Some(existing) = root.get_mut(key).and_then(toml::Value::as_table_mut) {
        merge(existing);
        if existing.is_empty() {
            root.remove(key);
        }
        return;
    }
    let mut sub = toml::Table::new();
    merge(&mut sub);
    if !sub.is_empty() {
        root.insert(key.to_owned(), toml::Value::Table(sub));
    }
}

fn merge_override_into_toml_table(table: &mut toml::Table, patch: &ThemeOverride) {
    if let Some(raw) = patch.preset.as_deref() {
        let slug = normalize_theme_slug(raw);
        if !slug.is_empty() {
            table.insert("preset".to_owned(), toml::Value::String(slug));
        }
    }
    insert_opt_trimmed_or_remove(table, "name", patch.name.as_deref());
    insert_opt_bool(table, "is_light", patch.is_light);
    insert_opt_f32(table, "base_radius", patch.base_radius);
    if let Some(v) = patch.roundness {
        table.insert(
            "roundness".to_owned(),
            toml::Value::Float(f32_to_toml_f64(clamp_roundness(v))),
        );
    }
    insert_opt_trimmed_or_remove(table, "decoration", patch.decoration.as_deref());
    insert_opt_trimmed_or_remove(table, "wallpaper", patch.wallpaper.as_deref());
    if let Some(fit) = patch.wallpaper_fit {
        table.insert(
            "wallpaper_fit".to_owned(),
            toml::Value::String(fit.as_str().to_owned()),
        );
    }

    if let Some(surface) = &patch.surface {
        merge_subtable(table, "surface", |sub| {
            insert_opt_rgba(sub, "base", surface.base);
            insert_opt_rgba(sub, "raised", surface.raised);
            insert_opt_rgba(sub, "bar", surface.bar);
            insert_opt_rgba(sub, "elevated", surface.elevated);
            insert_opt_rgba(sub, "overlay", surface.overlay);
            insert_opt_rgba(sub, "accent", surface.accent);
            insert_opt_rgba(sub, "scrim", surface.scrim);
        });
    }

    if let Some(border) = &patch.border {
        merge_subtable(table, "border", |sub| {
            insert_opt_rgba(sub, "subtle", border.subtle);
            insert_opt_rgba(sub, "base", border.base);
            insert_opt_rgba(sub, "accent", border.accent);
            insert_opt_rgba(sub, "danger", border.danger);
        });
    }

    if let Some(text) = &patch.text {
        merge_subtable(table, "text", |sub| {
            insert_opt_rgba(sub, "strong", text.strong);
            insert_opt_rgba(sub, "base", text.base);
            insert_opt_rgba(sub, "muted", text.muted);
            insert_opt_rgba(sub, "accent", text.accent);
            insert_opt_rgba(sub, "danger", text.danger);
            insert_opt_rgba(sub, "warning", text.warning);
            insert_opt_rgba(sub, "success", text.success);
        });
    }

    if let Some(space) = &patch.space {
        merge_subtable(table, "space", |sub| {
            insert_opt_f32(sub, "xs", space.xs);
            insert_opt_f32(sub, "sm", space.sm);
            insert_opt_f32(sub, "md", space.md);
            insert_opt_f32(sub, "lg", space.lg);
            insert_opt_f32(sub, "xl", space.xl);
            insert_opt_f32(sub, "bar_height", space.bar_height);
            insert_opt_f32(
                sub,
                "inner_gap",
                space
                    .inner_gap
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, MAX_WINDOW_GAP).round()),
            );
            insert_opt_f32(
                sub,
                "outer_gap",
                space
                    .outer_gap
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, MAX_WINDOW_GAP).round()),
            );
        });
    }

    if let Some(typography) = &patch.typography {
        merge_subtable(table, "typography", |sub| {
            insert_opt_trimmed_or_remove(sub, "sans", typography.sans.as_deref());
            insert_opt_trimmed_or_remove(sub, "mono", typography.mono.as_deref());
            insert_opt_f32(sub, "base_size", typography.base_size);
        });
    }

    if let Some(motion) = &patch.motion {
        merge_subtable(table, "motion", |sub| {
            insert_opt_f32(sub, "spring_stiffness", motion.spring_stiffness);
            insert_opt_f32(sub, "spring_damping", motion.spring_damping);
            insert_opt_bool(sub, "animations_enabled", motion.animations_enabled);
            insert_opt_f32(sub, "workspace_slide_gap", motion.workspace_slide_gap);
        });
    }

    if let Some(transparency) = &patch.transparency {
        merge_subtable(table, "transparency", |sub| {
            insert_opt_f32(sub, "surface_opacity", transparency.surface_opacity);
            insert_opt_f32(sub, "raised_opacity", transparency.raised_opacity);
            insert_opt_bool(sub, "frosted_glass", transparency.frosted_glass);
            insert_opt_f32(sub, "backdrop_blur", transparency.backdrop_blur);
            insert_opt_f32(
                sub,
                "unfocused_multiplier",
                transparency.unfocused_multiplier,
            );
        });
    }

    if let Some(effects) = &patch.effects {
        merge_subtable(table, "effects", |sub| {
            insert_opt_f32(sub, "shadow_blur", effects.shadow_blur);
            insert_opt_f32(sub, "shadow_spread", effects.shadow_spread);
            insert_opt_f32(sub, "shadow_offset_y", effects.shadow_offset_y);
            insert_opt_f32(sub, "glow_blur", effects.glow_blur);
            insert_opt_f32(sub, "glow_spread", effects.glow_spread);
            insert_opt_bool(sub, "glow_enabled", effects.glow_enabled);
            insert_opt_bool(sub, "bar_glow", effects.bar_glow);
            insert_opt_bool(sub, "shadow_enabled", effects.shadow_enabled);
            insert_opt_bool(sub, "bar_shadow", effects.bar_shadow);
            insert_opt_bool(sub, "panel_border", effects.panel_border);
            insert_opt_bool(sub, "bar_border", effects.bar_border);
            insert_opt_bool(
                sub,
                "bar_decoration_effects",
                effects.bar_decoration_effects,
            );
            insert_opt_bool(
                sub,
                "shell_inherit_decorations",
                effects.shell_inherit_decorations,
            );
        });
    }

    if let Some(ansi) = &patch.ansi {
        merge_subtable(table, "ansi", |sub| {
            insert_opt_rgba(sub, "black", ansi.black);
            insert_opt_rgba(sub, "red", ansi.red);
            insert_opt_rgba(sub, "green", ansi.green);
            insert_opt_rgba(sub, "yellow", ansi.yellow);
            insert_opt_rgba(sub, "blue", ansi.blue);
            insert_opt_rgba(sub, "magenta", ansi.magenta);
            insert_opt_rgba(sub, "cyan", ansi.cyan);
            insert_opt_rgba(sub, "white", ansi.white);
            insert_opt_rgba(sub, "bright_black", ansi.bright_black);
            insert_opt_rgba(sub, "bright_red", ansi.bright_red);
            insert_opt_rgba(sub, "bright_green", ansi.bright_green);
            insert_opt_rgba(sub, "bright_yellow", ansi.bright_yellow);
            insert_opt_rgba(sub, "bright_blue", ansi.bright_blue);
            insert_opt_rgba(sub, "bright_magenta", ansi.bright_magenta);
            insert_opt_rgba(sub, "bright_cyan", ansi.bright_cyan);
            insert_opt_rgba(sub, "bright_white", ansi.bright_white);
        });
    }

    if !patch.external.is_empty() {
        merge_subtable(table, "external", |ext_table| {
            for (target, hints) in &patch.external {
                let target_key = target.trim();
                if target_key.is_empty() {
                    continue;
                }
                merge_subtable(ext_table, target_key, |target_table| {
                    for (k, v) in hints {
                        let key = k.trim();
                        if key.is_empty() {
                            continue;
                        }
                        // Persist empty strings verbatim (`""`) so explicitly suppressing an
                        // inherited preset hint survives reload rather than resurrecting it.
                        target_table
                            .insert(key.to_owned(), toml::Value::String(v.trim().to_owned()));
                    }
                });
            }
        });
    }
}

fn deserialize_optional_roundness<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: Deserializer<'de>,
{
    struct RoundnessVisitor;

    impl<'de> Visitor<'de> for RoundnessVisitor {
        type Value = Option<f32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a float multiplier in 0.0..=2.0 or an integer percentage in 0..=200")
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Self::Value, D2::Error> {
            deserializer.deserialize_any(self)
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
            Ok(Some(normalize_integer_roundness(value)))
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
            let clamped = i64::try_from(value).unwrap_or(i64::MAX);
            Ok(Some(normalize_integer_roundness(clamped)))
        }

        fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
            if !value.is_finite() {
                return Ok(Some(1.0));
            }
            let clamped = value.clamp(f64::from(MIN_ROUNDNESS), f64::from(MAX_ROUNDNESS)) as f32;
            Ok(Some(clamped))
        }
    }

    deserializer.deserialize_any(RoundnessVisitor)
}

fn normalize_integer_roundness(value: i64) -> f32 {
    if value <= 0 {
        0.0
    } else if value <= 2 {
        value as f32
    } else {
        (value.min(200) as f32) / 100.0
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
}
