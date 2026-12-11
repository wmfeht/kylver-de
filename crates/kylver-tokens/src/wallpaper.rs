//! Kylver-native wallpaper discovery, fit modes, and per-theme persistent selection state.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::TokenError;
use crate::loader::normalize_theme_slug;

/// Immutable distribution-level wallpaper directory.
pub const SYSTEM_WALLPAPERS_DIR: &str = "/usr/share/kylver/wallpapers";

/// Supported still-image wallpaper file extensions (lowercase, without leading dot).
pub const SUPPORTED_WALLPAPER_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];

/// Scaling & alignment mode applied when fitting a wallpaper to an output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WallpaperFit {
    /// Scale preserving aspect ratio to completely fill the output, cropping overflow centered.
    #[default]
    Cover,
    /// Scale preserving aspect ratio so the entire image fits inside the output (`surface.base`
    /// fills any letterbox bars).
    Contain,
    /// Stretch non-uniformly to fill the exact output dimensions.
    Stretch,
    /// Display at 1:1 native pixel size centered on the output (`surface.base` fills margins).
    Center,
}

impl WallpaperFit {
    /// Parses a fit mode string (`"cover"`, `"contain"`, `"stretch"`, `"center"`, with `"fill"`
    /// accepted as an alias for `"cover"` and `"fit"` for `"contain"`).
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cover" | "fill" => Some(Self::Cover),
            "contain" | "fit" => Some(Self::Contain),
            "stretch" => Some(Self::Stretch),
            "center" => Some(Self::Center),
            _ => None,
        }
    }

    /// Returns the canonical wire/TOML string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
            Self::Stretch => "stretch",
            Self::Center => "center",
        }
    }
}

/// Returns `true` if `path` has a supported still-image wallpaper extension.
#[must_use]
pub fn is_supported_wallpaper_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_WALLPAPER_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// Resolves Kylver's per-user wallpaper directory: `$XDG_CONFIG_HOME/kylver/wallpapers` or
/// `~/.config/kylver/wallpapers`.
#[must_use]
pub fn user_wallpapers_dir() -> Option<PathBuf> {
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(config_home).join("kylver/wallpapers"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config/kylver/wallpapers"))
}

/// Resolves the user's Pictures wallpaper directory: `$XDG_PICTURES_DIR/Wallpapers` or
/// `~/Pictures/Wallpapers`.
#[must_use]
pub fn pictures_wallpapers_dir() -> Option<PathBuf> {
    if let Some(pics) = std::env::var_os("XDG_PICTURES_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(pics).join("Wallpapers"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join("Pictures/Wallpapers"))
}

/// Returns the default Kylver-only wallpaper search directories in priority order:
/// 1. `~/.config/kylver/wallpapers`
/// 2. `~/Pictures/Wallpapers`
/// 3. `/usr/share/kylver/wallpapers`
#[must_use]
pub fn default_wallpaper_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for candidate in [
        user_wallpapers_dir(),
        pictures_wallpapers_dir(),
        Some(PathBuf::from(SYSTEM_WALLPAPERS_DIR)),
    ]
    .into_iter()
    .flatten()
    {
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    dirs
}

/// Resolves the per-user wallpaper state file (`$XDG_STATE_HOME/kylver/wallpapers.toml` or
/// `~/.local/state/kylver/wallpapers.toml`) remembering the chosen wallpaper per theme.
#[must_use]
pub fn user_wallpaper_state_path() -> Option<PathBuf> {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(state_home).join("kylver/wallpapers.toml"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".local/state/kylver/wallpapers.toml"))
}

/// Discovered wallpaper image metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperEntry {
    /// Absolute or canonical path to the wallpaper image file.
    pub path: PathBuf,
    /// File name including extension.
    pub filename: String,
    /// Human-friendly display label derived from the file stem.
    pub label: String,
    /// Theme slug when discovered under `<root>/<theme_slug>/`, or empty string for global roots.
    pub theme_slug: String,
    /// `true` when discovered in a user-owned wallpaper directory rather than `/usr/share/kylver`.
    pub is_user: bool,
}

/// Discovers still-image wallpapers across `roots` (Kylver-only).
///
/// Ordering:
/// 1. Per-theme subdirectories `<root>/<active_theme>/` matching `active_theme` (if provided).
/// 2. Top-level image files directly inside each `root`.
/// 3. When `include_all_themes` is `true`, all other single-level subdirectories `<root>/<other>/`.
///
/// Entries are deduplicated by canonical path and sorted cleanly within each group.
#[must_use]
pub fn discover_wallpapers_in_dirs(
    roots: &[PathBuf],
    active_theme: Option<&str>,
    include_all_themes: bool,
) -> Vec<WallpaperEntry> {
    let active_slug = active_theme
        .map(normalize_theme_slug)
        .filter(|s| !s.is_empty());
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();
    let system_root = Path::new(SYSTEM_WALLPAPERS_DIR);

    // 1. Theme-specific subdirectories matching the active theme first.
    if let Some(ref slug) = active_slug {
        for root in roots {
            let is_user = !root.starts_with(system_root);
            let themed_dir = root.join(slug);
            if themed_dir.is_dir() {
                collect_images_from_dir(&themed_dir, slug, is_user, &mut seen, &mut out);
            }
        }
    }

    // 2. Top-level global images in each root.
    for root in roots {
        let is_user = !root.starts_with(system_root);
        if root.is_dir() {
            collect_images_from_dir(root, "", is_user, &mut seen, &mut out);
        }
    }

    // 3. Optional other theme subdirectories when browsing all themes.
    if include_all_themes {
        for root in roots {
            let is_user = !root.starts_with(system_root);
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            let mut subdirs: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let path = e.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = path.file_name()?.to_str()?;
                    if name.starts_with('.') {
                        return None;
                    }
                    let slug = normalize_theme_slug(name);
                    if active_slug.as_deref() == Some(slug.as_str()) {
                        return None;
                    }
                    Some((slug, path))
                })
                .collect();
            subdirs.sort_by(|a, b| a.0.cmp(&b.0));
            for (slug, dir) in subdirs {
                collect_images_from_dir(&dir, &slug, is_user, &mut seen, &mut out);
            }
        }
    }

    out
}

fn collect_images_from_dir(
    dir: &Path,
    theme_slug: &str,
    is_user: bool,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<WallpaperEntry>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'))
                && is_supported_wallpaper_path(p)
        })
        .collect();
    files.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase())
    });

    for path in files {
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let label = format_wallpaper_label(&path);
        out.push(WallpaperEntry {
            path: canonical,
            filename,
            label,
            theme_slug: theme_slug.to_owned(),
            is_user,
        });
    }
}

/// Formats a wallpaper file stem into a clean human-readable display label.
#[must_use]
pub fn format_wallpaper_label(path: &Path) -> String {
    let raw = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Wallpaper");
    let stripped = raw.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-' || c == '_');
    let base = if stripped.is_empty() { raw } else { stripped };
    let words: Vec<String> = base
        .split(['-', '_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(chars.as_str());
                    s
                }
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Wallpaper".to_owned()
    } else {
        words.join(" ")
    }
}

/// Remembered wallpaper path and fit mode for a single theme slug.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeWallpaperSelection {
    /// Path to the selected wallpaper image.
    pub path: String,
    /// Scaling/alignment mode.
    #[serde(default)]
    pub fit: WallpaperFit,
}

/// Per-theme remembered wallpaper selections persisted in `~/.local/state/kylver/wallpapers.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperState {
    /// Map from normalized theme slug (e.g. `"everforest"`) to its remembered wallpaper selection.
    pub themes: BTreeMap<String, ThemeWallpaperSelection>,
}

impl WallpaperState {
    /// Loads [`WallpaperState`] from `path`, returning an empty state if missing or malformed.
    #[must_use]
    pub fn load_from_file(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    /// Saves [`WallpaperState`] atomically to `path` via sibling temporary file + rename.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on serialization or I/O failure.
    pub fn save_to_file(&self, path: &Path) -> Result<(), TokenError> {
        let serialized =
            toml::to_string_pretty(self).map_err(|err| TokenError::InvalidToml(err.to_string()))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| TokenError::Io {
                path: parent.display().to_string(),
                message: err.to_string(),
            })?;
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("wallpapers.toml");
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

    /// Looks up the remembered selection for `theme_slug`.
    #[must_use]
    pub fn get(&self, theme_slug: &str) -> Option<&ThemeWallpaperSelection> {
        let slug = normalize_theme_slug(theme_slug);
        self.themes.get(&slug)
    }

    /// Sets or updates the remembered wallpaper for `theme_slug`.
    pub fn set(&mut self, theme_slug: &str, path: String, fit: WallpaperFit) {
        let slug = normalize_theme_slug(theme_slug);
        if !slug.is_empty() && !path.trim().is_empty() {
            self.themes
                .insert(slug, ThemeWallpaperSelection { path, fit });
        }
    }

    /// Clears any remembered wallpaper for `theme_slug`.
    pub fn clear(&mut self, theme_slug: &str) -> bool {
        let slug = normalize_theme_slug(theme_slug);
        self.themes.remove(&slug).is_some()
    }
}
