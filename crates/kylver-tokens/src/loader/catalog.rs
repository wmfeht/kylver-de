// SPDX-License-Identifier: MIT

use super::*;

#[must_use]
pub fn normalize_theme_slug(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('_', "-")
}

pub(super) fn discover_themes_map_in_dirs(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut discovered: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(slug) = theme_slug_for_path(&path) {
                discovered.insert(slug, path);
            }
        }
    }
    discovered
}

fn theme_slug_for_path(path: &Path) -> Option<String> {
    if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("toml") {
        return None;
    }
    let stem = path.file_stem().and_then(|s| s.to_str())?;
    let slug = normalize_theme_slug(stem);
    if slug.is_empty() || is_skipped_default_reference(&slug, path) {
        return None;
    }
    Some(slug)
}

fn is_skipped_default_reference(slug: &str, path: &Path) -> bool {
    slug == "default" && is_default_reference_theme(path)
}

fn is_default_reference_theme(path: &Path) -> bool {
    let Ok(ov) = ThemeOverride::from_toml_file(path) else {
        return false;
    };
    let preset_matches = ov
        .preset
        .as_deref()
        .is_some_and(|p| canonical_stock_slug(p) == DEFAULT_PRESET_NAME);
    let name_matches = ov
        .name
        .as_deref()
        .is_some_and(|n| canonical_stock_slug(n) == DEFAULT_PRESET_NAME);
    preset_matches || name_matches
}

#[must_use]
pub fn discover_themes_in_dirs(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    discover_themes_map_in_dirs(dirs).into_iter().collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeCatalogInfo {
    pub slug: String,
    pub tokens: SemanticTokens,
    pub is_custom: bool,
    pub path: Option<PathBuf>,
}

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

#[must_use]
pub fn resolve_theme_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<(String, SemanticTokens)> {
    let discovered = discover_themes_map_in_dirs(dirs);
    let mut visited = HashSet::new();
    resolve_theme_recursive(name, &discovered, &mut visited)
}

#[must_use]
pub fn resolve_stock_theme_in_dirs(
    name: &str,
    stock_dirs: &[PathBuf],
) -> Option<(String, SemanticTokens)> {
    let slug = normalize_theme_slug(name);
    if slug.is_empty() {
        return None;
    }
    let discovered = discover_themes_map_in_dirs(stock_dirs);
    if discovered.contains_key(&slug) {
        let mut visited = HashSet::new();
        return resolve_theme_recursive(&slug, &discovered, &mut visited);
    }
    if BUNDLED_PRESET_NAMES.contains(&slug.as_str()) {
        return preset_by_name(&slug).map(|preset| (preset.name.clone(), preset));
    }
    None
}

#[must_use]
pub fn resolve_theme_default(name: &str) -> Option<(String, SemanticTokens)> {
    resolve_theme_in_dirs(name, &default_themes_dirs())
}

fn canonical_alias_slug(slug: &str, visited: &HashSet<String>) -> Option<String> {
    let canonical = canonical_stock_slug(slug);
    (canonical != slug && !visited.contains(&canonical)).then_some(canonical)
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
        return Some(apply_discovered_override(slug, &ov, discovered, visited));
    }

    if let Some(canonical) = canonical_alias_slug(&slug, visited)
        && let Some(ov) = discovered
            .get(&canonical)
            .and_then(|path| ThemeOverride::from_toml_file(path).ok())
    {
        return Some(apply_discovered_override(
            canonical, &ov, discovered, visited,
        ));
    }

    preset_by_name(&slug).map(|preset| (preset.name.clone(), preset))
}

fn apply_discovered_override(
    slug: String,
    ov: &ThemeOverride,
    discovered: &BTreeMap<String, PathBuf>,
    visited: &mut HashSet<String>,
) -> (String, SemanticTokens) {
    visited.insert(slug.clone());
    let mut tokens = SemanticTokens::default();
    if ov.preset.is_none() {
        // Standalone custom themes without a base preset should derive their own ANSI palette
        // from their authored colors and never inherit Everfjord's [external] editor hints.
        tokens.ansi = None;
        tokens.external.clear();
    }
    let _ = ov.apply_to_with_discovered(&mut tokens, discovered, visited);
    if ov.name.as_deref().is_none_or(|n| n.trim().is_empty()) {
        tokens.name = slug.clone();
    }
    visited.remove(&slug);
    (slug, tokens.normalized())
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
        return Some(apply_parsed_override(slug, ov, parsed, visited));
    }

    if let Some(canonical) = canonical_alias_slug(&slug, visited)
        && let Some(ov) = parsed.get(&canonical)
    {
        return Some(apply_parsed_override(canonical, ov, parsed, visited));
    }

    preset_by_name(&slug).map(|preset| (preset.name.clone(), preset))
}

fn apply_parsed_override(
    slug: String,
    ov: &ThemeOverride,
    parsed: &BTreeMap<String, ThemeOverride>,
    visited: &mut HashSet<String>,
) -> (String, SemanticTokens) {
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
    (slug, tokens.normalized())
}
