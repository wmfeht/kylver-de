//! Kylver-native wallpaper discovery, fit modes, and per-theme persistent selection state.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::TokenError;
use crate::loader::normalize_theme_slug;
use crate::paths::{XdgEnv, kylver_data_dirs};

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
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("wallpapers"))
}

/// Resolves the user's Pictures wallpaper directory: `$XDG_PICTURES_DIR/Wallpapers` or
/// `~/Pictures/Wallpapers`.
#[must_use]
pub fn pictures_wallpapers_dir() -> Option<PathBuf> {
    let xdg_pictures = std::env::var_os("XDG_PICTURES_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    pictures_wallpapers_dir_with(xdg_pictures.as_deref(), home.as_deref())
}

fn pictures_wallpapers_dir_with(
    xdg_pictures_dir: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(pics) = xdg_pictures_dir.filter(|p| !p.as_os_str().is_empty()) {
        return Some(pics.join("Wallpapers"));
    }
    home.filter(|h| !h.as_os_str().is_empty())
        .map(|h| h.join("Pictures/Wallpapers"))
}

/// Deterministic helper backing [`default_wallpaper_dirs`] for isolated unit tests.
///
/// Preserves descending priority order:
/// 1. `$XDG_CONFIG_HOME/kylver/wallpapers` (`~/.config/kylver/wallpapers`)
/// 2. `$XDG_PICTURES_DIR/Wallpapers` (`~/Pictures/Wallpapers`)
/// 3. `$XDG_DATA_HOME/kylver/wallpapers` (`~/.local/share/kylver/wallpapers`)
/// 4. `<exe_dir>/../share/kylver/wallpapers` (relocatable prefix installs)
/// 5. `$XDG_DATA_DIRS` `kylver/wallpapers` entries in XDG priority order (e.g.
///    `/usr/local/share/kylver/wallpapers`, `/usr/share/kylver/wallpapers`)
#[must_use]
pub fn default_wallpaper_dirs_with_env(
    env: &XdgEnv,
    xdg_pictures_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(user_dir) = env.kylver_config_dir().map(|dir| dir.join("wallpapers")) {
        dirs.push(user_dir);
    }
    if let Some(pics_dir) = pictures_wallpapers_dir_with(xdg_pictures_dir, env.home.as_deref())
        && !dirs.contains(&pics_dir)
    {
        dirs.push(pics_dir);
    }
    for data_dir in kylver_data_dirs(env, "wallpapers").into_iter().rev() {
        if !dirs.contains(&data_dir) {
            dirs.push(data_dir);
        }
    }
    dirs
}

/// Returns the default Kylver-only wallpaper search directories in priority order:
/// 1. `~/.config/kylver/wallpapers`
/// 2. `~/Pictures/Wallpapers`
/// 3. `~/.local/share/kylver/wallpapers`
/// 4. `$XDG_DATA_DIRS` `kylver/wallpapers` (including `/usr/local/share/kylver/wallpapers` and
///    `/usr/share/kylver/wallpapers`)
#[must_use]
pub fn default_wallpaper_dirs() -> Vec<PathBuf> {
    let env = XdgEnv::from_env();
    let xdg_pictures = std::env::var_os("XDG_PICTURES_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    default_wallpaper_dirs_with_env(&env, xdg_pictures.as_deref())
}

/// Resolves the per-user wallpaper state file (`$XDG_STATE_HOME/kylver/wallpapers.toml` or
/// `~/.local/state/kylver/wallpapers.toml`) remembering the chosen wallpaper per theme.
#[must_use]
pub fn user_wallpaper_state_path() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_state_dir()
        .map(|dir| dir.join("wallpapers.toml"))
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
    if let Some(ref active) = active_slug {
        for root in roots {
            let is_user = !root.starts_with(system_root);
            for (slug, _, dir) in list_theme_subdirs(root) {
                if slug == *active {
                    collect_images_from_dir(&dir, active, is_user, &mut seen, &mut out);
                }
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
            for (slug, _, dir) in list_theme_subdirs(root) {
                if active_slug.as_deref() == Some(slug.as_str()) {
                    continue;
                }
                collect_images_from_dir(&dir, &slug, is_user, &mut seen, &mut out);
            }
        }
    }

    out
}

fn list_theme_subdirs(root: &Path) -> Vec<(String, String, PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut subdirs: Vec<(String, String, PathBuf)> = entries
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
            if slug.is_empty() {
                return None;
            }
            Some((slug, name.to_owned(), path))
        })
        .collect();
    subdirs.sort_by(|(slug_a, name_a, _), (slug_b, name_b, _)| {
        slug_a
            .cmp(slug_b)
            .then_with(|| (name_a != slug_a).cmp(&(name_b != slug_b)))
            .then_with(|| name_a.cmp(name_b))
    });
    subdirs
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_wallpaper_dirs_preserves_user_pictures_data_home_and_xdg_data_dirs_priority() {
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some("/opt/distro/share:/usr/local/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            ..XdgEnv::default()
        };

        assert_eq!(
            default_wallpaper_dirs_with_env(&env, None),
            vec![
                PathBuf::from("/home/alice/.config/kylver/wallpapers"),
                PathBuf::from("/home/alice/Pictures/Wallpapers"),
                PathBuf::from("/home/alice/.local/share/kylver/wallpapers"),
                PathBuf::from("/opt/kylver/share/kylver/wallpapers"),
                PathBuf::from("/opt/distro/share/kylver/wallpapers"),
                PathBuf::from("/usr/local/share/kylver/wallpapers"),
                PathBuf::from("/usr/share/kylver/wallpapers"),
            ]
        );

        let with_custom_pics =
            default_wallpaper_dirs_with_env(&env, Some(Path::new("/mnt/media/Pics")));
        assert_eq!(
            with_custom_pics[1],
            PathBuf::from("/mnt/media/Pics/Wallpapers")
        );
    }

    #[test]
    fn discover_matches_mixed_case_active_theme_dir_with_and_without_all_themes() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let active_dir = root.join("Everforest");
        let other_dir = root.join("Nord");
        fs::create_dir_all(&active_dir).expect("mkdir Everforest");
        fs::create_dir_all(&other_dir).expect("mkdir Nord");

        fs::write(active_dir.join("forest.png"), b"img").expect("write forest.png");
        fs::write(root.join("global.webp"), b"img").expect("write global.webp");
        fs::write(other_dir.join("fjord.jpg"), b"img").expect("write fjord.jpg");

        let active_only =
            discover_wallpapers_in_dirs(std::slice::from_ref(&root), Some("everforest"), false);
        let active_only_summary: Vec<(&str, &str)> = active_only
            .iter()
            .map(|e| (e.filename.as_str(), e.theme_slug.as_str()))
            .collect();
        assert_eq!(
            active_only_summary,
            vec![("forest.png", "everforest"), ("global.webp", "")]
        );

        let all_themes =
            discover_wallpapers_in_dirs(std::slice::from_ref(&root), Some("everforest"), true);
        let all_themes_summary: Vec<(&str, &str)> = all_themes
            .iter()
            .map(|e| (e.filename.as_str(), e.theme_slug.as_str()))
            .collect();
        assert_eq!(
            all_themes_summary,
            vec![
                ("forest.png", "everforest"),
                ("global.webp", ""),
                ("fjord.jpg", "nord"),
            ]
        );
    }

    #[test]
    fn discover_matches_underscore_active_theme_dir_with_and_without_all_themes() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let active_dir = root.join("gruvbox_dark");
        let other_dir = root.join("tokyo_night");
        fs::create_dir_all(&active_dir).expect("mkdir gruvbox_dark");
        fs::create_dir_all(&other_dir).expect("mkdir tokyo_night");

        fs::write(active_dir.join("warm.png"), b"img").expect("write warm.png");
        fs::write(root.join("plain.png"), b"img").expect("write plain.png");
        fs::write(other_dir.join("neon.png"), b"img").expect("write neon.png");

        for active_name in ["gruvbox-dark", "Gruvbox_Dark"] {
            let active_only =
                discover_wallpapers_in_dirs(std::slice::from_ref(&root), Some(active_name), false);
            let active_only_summary: Vec<(&str, &str)> = active_only
                .iter()
                .map(|e| (e.filename.as_str(), e.theme_slug.as_str()))
                .collect();
            assert_eq!(
                active_only_summary,
                vec![("warm.png", "gruvbox-dark"), ("plain.png", "")]
            );

            let all_themes =
                discover_wallpapers_in_dirs(std::slice::from_ref(&root), Some(active_name), true);
            let all_themes_summary: Vec<(&str, &str)> = all_themes
                .iter()
                .map(|e| (e.filename.as_str(), e.theme_slug.as_str()))
                .collect();
            assert_eq!(
                all_themes_summary,
                vec![
                    ("warm.png", "gruvbox-dark"),
                    ("plain.png", ""),
                    ("neon.png", "tokyo-night"),
                ]
            );
        }
    }

    #[test]
    fn discover_collects_multiple_matching_active_theme_dirs_deterministically_and_dedups() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().to_path_buf();
        let exact_dir = root.join("gruvbox-dark");
        let mixed_dir = root.join("Gruvbox_Dark");
        let underscore_dir = root.join("gruvbox_dark");
        let hidden_dir = root.join(".gruvbox-dark");
        let other_dir = root.join("Nord");
        fs::create_dir_all(&exact_dir).expect("mkdir exact");
        fs::create_dir_all(&mixed_dir).expect("mkdir mixed");
        fs::create_dir_all(&underscore_dir).expect("mkdir underscore");
        fs::create_dir_all(&hidden_dir).expect("mkdir hidden");
        fs::create_dir_all(&other_dir).expect("mkdir other");

        let exact_img = exact_dir.join("exact.png");
        fs::write(&exact_img, b"img").expect("write exact.png");
        fs::write(mixed_dir.join("mixed.png"), b"img").expect("write mixed.png");
        fs::write(underscore_dir.join("underscore.png"), b"img").expect("write underscore.png");
        fs::write(hidden_dir.join("secret.png"), b"img").expect("write secret.png");
        fs::write(other_dir.join("fjord.png"), b"img").expect("write fjord.png");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&exact_img, underscore_dir.join("dup.png"))
            .expect("symlink duplicate wallpaper");

        // Passing the same root twice also exercises canonical path deduplication.
        let roots = vec![root.clone(), root];
        let active_only = discover_wallpapers_in_dirs(&roots, Some("gruvbox-dark"), false);
        let active_only_summary: Vec<(&str, &str)> = active_only
            .iter()
            .map(|e| (e.filename.as_str(), e.theme_slug.as_str()))
            .collect();
        assert_eq!(
            active_only_summary,
            vec![
                ("exact.png", "gruvbox-dark"),
                ("mixed.png", "gruvbox-dark"),
                ("underscore.png", "gruvbox-dark"),
            ]
        );

        let all_themes = discover_wallpapers_in_dirs(&roots, Some("gruvbox-dark"), true);
        let all_themes_summary: Vec<(&str, &str)> = all_themes
            .iter()
            .map(|e| (e.filename.as_str(), e.theme_slug.as_str()))
            .collect();
        assert_eq!(
            all_themes_summary,
            vec![
                ("exact.png", "gruvbox-dark"),
                ("mixed.png", "gruvbox-dark"),
                ("underscore.png", "gruvbox-dark"),
                ("fjord.png", "nord"),
            ]
        );
    }
}
