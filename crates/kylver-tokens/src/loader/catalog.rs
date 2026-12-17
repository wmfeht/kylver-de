// SPDX-License-Identifier: MIT

//! Discover named themes and resolve custom presets before bundled fallbacks.
use super::*;

/// Normalizes a theme slug (trimmed, lowercase, `_` replaced with `-`).
#[must_use]
pub fn normalize_theme_slug(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

/// Discovers named `.toml` themes across `dirs` (ascending precedence: later directories override
/// earlier directories on slug collision).
pub(super) fn discover_themes_map_in_dirs(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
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

pub(super) fn resolve_theme_recursive(
    name: &str,
    discovered: &BTreeMap<String, PathBuf>,
    visited: &mut HashSet<String>,
) -> Option<(String, SemanticTokens)> {
    let slug = normalize_theme_slug(name);
    if slug.is_empty() {
        return None;
    }

    if !visited.contains(&slug)
        && let Some(ov) = discovered
            .get(&slug)
            .and_then(|path| ThemeOverride::from_toml_file(path).ok())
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

pub(super) fn resolve_theme_from_parsed(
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
