// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::TokenError;
use crate::loader::normalize_theme_slug;
use crate::monitor::{MonitorSelector, NormalizedRect};
use crate::paths::{XdgEnv, kylver_data_dirs};
use crate::presets::{
    DEFAULT_PRESET_NAME, LEGACY_DEFAULT_PRESET_NAME, canonical_stock_slug,
    starting_wallpaper_filename,
};

pub const SYSTEM_WALLPAPERS_DIR: &str = "/usr/share/kylver/wallpapers";

pub const SUPPORTED_WALLPAPER_EXTENSIONS: &[&str] =
    &["png", "jpg", "jpeg", "webp", "bmp", "gif", "exr", "avif"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WallpaperFit {
    #[default]
    Cover,
    Contain,
    Stretch,
    Center,
}

impl WallpaperFit {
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

#[must_use]
pub fn is_supported_wallpaper_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_WALLPAPER_EXTENSIONS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

#[must_use]
pub fn is_readable_wallpaper_file(path: &Path) -> bool {
    is_supported_wallpaper_path(path)
        && fs::File::open(path)
            .and_then(|file| file.metadata())
            .is_ok_and(|meta| meta.is_file())
}

#[must_use]
pub fn theme_wallpaper_lookup_slugs(theme_slug: &str) -> Vec<String> {
    let normalized = normalize_theme_slug(theme_slug);
    if normalized.is_empty() {
        return Vec::new();
    }
    let canonical = canonical_stock_slug(&normalized);
    if canonical == DEFAULT_PRESET_NAME {
        vec![
            DEFAULT_PRESET_NAME.to_owned(),
            LEGACY_DEFAULT_PRESET_NAME.to_owned(),
        ]
    } else {
        vec![normalized]
    }
}

#[must_use]
pub fn resolve_theme_wallpaper_fallback(
    roots: &[PathBuf],
    theme_slug: &str,
    selected: Option<&str>,
    cleared: bool,
) -> Option<String> {
    if let Some(raw) = selected.map(str::trim).filter(|s| !s.is_empty())
        && is_readable_wallpaper_file(Path::new(raw))
    {
        return Some(raw.to_owned());
    }
    if selected.is_none() && cleared {
        return None;
    }

    let entries = discover_theme_only_wallpapers(roots, theme_slug);
    if let Some(preferred) = starting_wallpaper_filename(theme_slug)
        && let Some(matched) = entries
            .iter()
            .find(|entry| entry.filename.eq_ignore_ascii_case(preferred))
    {
        return Some(matched.path.to_string_lossy().into_owned());
    }
    entries
        .into_iter()
        .next()
        .map(|entry| entry.path.to_string_lossy().into_owned())
}

fn discover_theme_only_wallpapers(roots: &[PathBuf], theme_slug: &str) -> Vec<WallpaperEntry> {
    let slugs = theme_wallpaper_lookup_slugs(theme_slug);
    if slugs.is_empty() {
        return Vec::new();
    }
    let mut collection = WallpaperCollection::default();
    for target in &slugs {
        collection.collect_themes(roots, |slug| slug == target);
    }
    collection
        .entries
        .into_iter()
        .filter(|entry| is_readable_wallpaper_file(&entry.path))
        .collect()
}

#[must_use]
pub fn user_wallpapers_dir() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("wallpapers"))
}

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

#[must_use]
pub fn default_wallpaper_dirs() -> Vec<PathBuf> {
    let env = XdgEnv::from_env();
    let xdg_pictures = std::env::var_os("XDG_PICTURES_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    default_wallpaper_dirs_with_env(&env, xdg_pictures.as_deref())
}

#[must_use]
pub fn user_wallpaper_state_path() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_state_dir()
        .map(|dir| dir.join("wallpapers.toml"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperEntry {
    pub path: PathBuf,
    pub filename: String,
    pub label: String,
    pub theme_slug: String,
    pub is_user: bool,
    #[serde(default)]
    pub is_hdr: bool,
}

#[must_use]
pub fn discover_wallpapers_in_dirs(
    roots: &[PathBuf],
    active_theme: Option<&str>,
    include_all_themes: bool,
) -> Vec<WallpaperEntry> {
    let active_slugs = active_theme
        .map(theme_wallpaper_lookup_slugs)
        .unwrap_or_default();
    let mut wallpapers = WallpaperCollection::default();

    for active in &active_slugs {
        wallpapers.collect_themes(roots, |slug| slug == active);
    }
    for root in roots {
        if root.is_dir() {
            wallpapers.collect_images(root, "", !root.starts_with(SYSTEM_WALLPAPERS_DIR));
        }
    }
    if include_all_themes {
        wallpapers.collect_themes(roots, |slug| !active_slugs.iter().any(|a| a == slug));
    }

    wallpapers.entries
}

#[derive(Default)]
struct WallpaperCollection {
    seen: HashSet<PathBuf>,
    entries: Vec<WallpaperEntry>,
}

impl WallpaperCollection {
    fn collect_themes(&mut self, roots: &[PathBuf], include: impl Fn(&str) -> bool) {
        for root in roots {
            let is_user = !root.starts_with(SYSTEM_WALLPAPERS_DIR);
            for (slug, _, dir) in list_theme_subdirs(root) {
                if include(&slug) {
                    self.collect_images(&dir, &slug, is_user);
                }
            }
        }
    }

    fn collect_images(&mut self, dir: &Path, theme_slug: &str, is_user: bool) {
        for path in list_images(dir) {
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !self.seen.insert(canonical.clone()) {
                continue;
            }
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let label = format_wallpaper_label(&path);
            self.entries.push(WallpaperEntry {
                path: canonical.clone(),
                filename,
                label,
                theme_slug: theme_slug.to_owned(),
                is_user,
                is_hdr: crate::wallpaper_hdr::is_hdr_wallpaper_path(&canonical),
            });
        }
    }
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

fn list_images(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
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

    files
}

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WallpaperMode {
    #[default]
    Same,
    PerMonitor,
    Span,
}

impl WallpaperMode {
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "same" => Some(Self::Same),
            "per-monitor" | "per_monitor" | "permonitor" => Some(Self::PerMonitor),
            "span" => Some(Self::Span),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::PerMonitor => "per-monitor",
            Self::Span => "span",
        }
    }
}

impl fmt::Display for WallpaperMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WallpaperMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| {
            format!("invalid wallpaper mode `{s}` (expected `same`, `per-monitor`, or `span`)")
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpanSlice {
    pub src_crop: NormalizedRect,
    pub dst_rect: NormalizedRect,
}

#[must_use]
pub fn compute_span_slice_from_crop(
    output_crop: NormalizedRect,
    bbox_size: (f64, f64),
    src_size: (u32, u32),
    fit: WallpaperFit,
) -> Option<SpanSlice> {
    let (sw_u, sh_u) = src_size;
    let (bw, bh) = bbox_size;
    if sw_u == 0 || sh_u == 0 || !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
        return None;
    }
    let sw = f64::from(sw_u);
    let sh = f64::from(sh_u);
    let (img_x, img_y, img_w, img_h) = match fit {
        WallpaperFit::Stretch => (0.0, 0.0, bw, bh),
        WallpaperFit::Cover => {
            let scale = (bw / sw).max(bh / sh);
            let iw = sw * scale;
            let ih = sh * scale;
            ((bw - iw) * 0.5, (bh - ih) * 0.5, iw, ih)
        }
        WallpaperFit::Contain => {
            let scale = (bw / sw).min(bh / sh);
            let iw = sw * scale;
            let ih = sh * scale;
            ((bw - iw) * 0.5, (bh - ih) * 0.5, iw, ih)
        }
        WallpaperFit::Center => ((bw - sw) * 0.5, (bh - sh) * 0.5, sw, sh),
    };
    if img_w <= 0.0 || img_h <= 0.0 {
        return None;
    }
    let crop = output_crop.clamped();
    let ox = f64::from(crop.x) * bw;
    let oy = f64::from(crop.y) * bh;
    let ow = f64::from(crop.width) * bw;
    let oh = f64::from(crop.height) * bh;
    if ow <= 0.0 || oh <= 0.0 {
        return None;
    }

    let ix0 = ox.max(img_x);
    let iy0 = oy.max(img_y);
    let ix1 = (ox + ow).min(img_x + img_w);
    let iy1 = (oy + oh).min(img_y + img_h);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }

    let src_crop = NormalizedRect::new(
        ((ix0 - img_x) / img_w) as f32,
        ((iy0 - img_y) / img_h) as f32,
        ((ix1 - ix0) / img_w) as f32,
        ((iy1 - iy0) / img_h) as f32,
    )
    .clamped();
    let dst_rect = NormalizedRect::new(
        ((ix0 - ox) / ow) as f32,
        ((iy0 - oy) / oh) as f32,
        ((ix1 - ix0) / ow) as f32,
        ((iy1 - iy0) / oh) as f32,
    )
    .clamped();
    Some(SpanSlice { src_crop, dst_rect })
}

#[must_use]
pub fn normalized_to_pixel_rect(
    rect: NormalizedRect,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, u32, u32) {
    let max_w = max_w.max(1);
    let max_h = max_h.max(1);
    let r = rect.clamped();
    let mw = f64::from(max_w);
    let mh = f64::from(max_h);
    let x0 = ((f64::from(r.x) * mw).round() as u32).min(max_w - 1);
    let y0 = ((f64::from(r.y) * mh).round() as u32).min(max_h - 1);
    let x1 = (((f64::from(r.x) + f64::from(r.width)) * mw).round() as u32).clamp(x0 + 1, max_w);
    let y1 = (((f64::from(r.y) + f64::from(r.height)) * mh).round() as u32).clamp(y0 + 1, max_h);
    (x0, y0, x1 - x0, y1 - y0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperImage {
    pub path: String,
    #[serde(default)]
    pub fit: WallpaperFit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputWallpaperEntry {
    pub monitor: MonitorSelector,
    pub path: String,
    #[serde(default)]
    pub fit: WallpaperFit,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeWallpaperSelection {
    pub mode: WallpaperMode,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub fit: WallpaperFit,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<WallpaperImage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lockscreen: Option<WallpaperImage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<OutputWallpaperEntry>,
}

impl ThemeWallpaperSelection {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mode == WallpaperMode::Same
            && self.path.trim().is_empty()
            && !self.cleared
            && self.span.is_none()
            && self.lockscreen.is_none()
            && self.outputs.is_empty()
    }

    #[must_use]
    pub fn default_image(&self) -> Option<(&str, WallpaperFit)> {
        let trimmed = self.path.trim();
        (!trimmed.is_empty()).then_some((trimmed, self.fit))
    }

    #[must_use]
    pub fn span_image(&self) -> Option<(&str, WallpaperFit)> {
        self.span
            .as_ref()
            .and_then(|s| {
                let p = s.path.trim();
                (!p.is_empty()).then_some((p, s.fit))
            })
            .or_else(|| self.default_image())
    }

    #[must_use]
    pub fn lockscreen_image(&self) -> Option<(&str, WallpaperFit)> {
        self.lockscreen.as_ref().and_then(|s| {
            let p = s.path.trim();
            (!p.is_empty()).then_some((p, s.fit))
        })
    }

    pub fn set_output(&mut self, selector: MonitorSelector, path: String, fit: WallpaperFit) {
        let selector = selector.normalized();
        if selector.is_empty() || path.trim().is_empty() {
            return;
        }
        if let Some(existing) = self.outputs.iter_mut().find(|e| e.monitor == selector) {
            existing.path = path;
            existing.fit = fit;
        } else {
            self.outputs.push(OutputWallpaperEntry {
                monitor: selector,
                path,
                fit,
            });
        }
    }

    pub fn remove_output(&mut self, matcher: impl Fn(&MonitorSelector) -> bool) -> bool {
        let before = self.outputs.len();
        self.outputs.retain(|e| !matcher(&e.monitor));
        self.outputs.len() != before
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperState {
    pub themes: BTreeMap<String, ThemeWallpaperSelection>,
}

impl WallpaperState {
    pub fn try_load_from_file(path: &Path) -> Result<Self, TokenError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(TokenError::Io {
                    path: path.display().to_string(),
                    message: err.to_string(),
                });
            }
        };
        toml::from_str(&raw).map_err(|err| TokenError::InvalidToml(err.to_string()))
    }

    #[must_use]
    pub fn load_from_file(path: &Path) -> Self {
        Self::try_load_from_file(path).unwrap_or_default()
    }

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

    #[must_use]
    pub fn get(&self, theme_slug: &str) -> Option<&ThemeWallpaperSelection> {
        let slug = normalize_theme_slug(theme_slug);
        if let Some(entry) = self.themes.get(&slug) {
            return Some(entry);
        }
        if canonical_stock_slug(&slug) == DEFAULT_PRESET_NAME {
            self.themes
                .get(DEFAULT_PRESET_NAME)
                .or_else(|| self.themes.get(LEGACY_DEFAULT_PRESET_NAME))
        } else {
            None
        }
    }

    #[must_use]
    pub fn mode_for(&self, theme_slug: &str) -> WallpaperMode {
        self.get(theme_slug)
            .map_or(WallpaperMode::Same, |entry| entry.mode)
    }

    pub fn set(&mut self, theme_slug: &str, path: String, fit: WallpaperFit) {
        let slug = normalize_theme_slug(theme_slug);
        if !slug.is_empty() && !path.trim().is_empty() {
            let entry = self.themes.entry(slug).or_default();
            entry.path = path;
            entry.fit = fit;
            entry.cleared = false;
        }
    }

    pub fn set_mode(&mut self, theme_slug: &str, mode: WallpaperMode) {
        let slug = normalize_theme_slug(theme_slug);
        if slug.is_empty() {
            return;
        }
        let entry = self.themes.entry(slug.clone()).or_default();
        entry.mode = mode;
        if entry.is_empty() {
            self.themes.remove(&slug);
        }
    }

    pub fn set_span(&mut self, theme_slug: &str, path: String, fit: WallpaperFit) {
        let slug = normalize_theme_slug(theme_slug);
        if !slug.is_empty() && !path.trim().is_empty() {
            let entry = self.themes.entry(slug).or_default();
            entry.span = Some(WallpaperImage { path, fit });
        }
    }

    pub fn clear_span(&mut self, theme_slug: &str) -> bool {
        let slug = normalize_theme_slug(theme_slug);
        let Some(entry) = self.themes.get_mut(&slug) else {
            return false;
        };
        let removed = entry.span.take().is_some();
        if entry.is_empty() {
            self.themes.remove(&slug);
        }
        removed
    }

    pub fn set_output(
        &mut self,
        theme_slug: &str,
        selector: MonitorSelector,
        path: String,
        fit: WallpaperFit,
    ) {
        let slug = normalize_theme_slug(theme_slug);
        if slug.is_empty() || path.trim().is_empty() {
            return;
        }
        let entry = self.themes.entry(slug).or_default();
        entry.set_output(selector, path, fit);
    }

    pub fn clear_output(
        &mut self,
        theme_slug: &str,
        matcher: impl Fn(&MonitorSelector) -> bool,
    ) -> bool {
        let slug = normalize_theme_slug(theme_slug);
        let Some(entry) = self.themes.get_mut(&slug) else {
            return false;
        };
        let removed = entry.remove_output(matcher);
        if entry.is_empty() {
            self.themes.remove(&slug);
        }
        removed
    }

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
    fn per_theme_multi_monitor_and_span_round_trip_and_restore_on_theme_switch() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("wallpapers.toml");

        let mut state = WallpaperState::default();
        state.set_mode("everforest", WallpaperMode::PerMonitor);
        state.set(
            "everforest",
            "/wp/forest-default.png".to_owned(),
            WallpaperFit::Cover,
        );
        state.set_output(
            "everforest",
            MonitorSelector::by_id("dell-u2723qe"),
            "/wp/4k-ridge.png".to_owned(),
            WallpaperFit::Contain,
        );
        state.set_span(
            "everforest",
            "/wp/ultrawide-mist.png".to_owned(),
            WallpaperFit::Cover,
        );

        state.set_mode("nord", WallpaperMode::Span);
        state.set_span(
            "nord",
            "/wp/nord-pano.png".to_owned(),
            WallpaperFit::Stretch,
        );

        state.save_to_file(&path).expect("save wallpapers.toml");
        let loaded = WallpaperState::load_from_file(&path);

        let ef = loaded.get("everforest").expect("everforest entry");
        assert_eq!(ef.mode, WallpaperMode::PerMonitor);
        assert_eq!(ef.path, "/wp/forest-default.png");
        assert_eq!(ef.outputs.len(), 1);
        assert_eq!(
            ef.outputs[0].monitor,
            MonitorSelector::by_id("dell-u2723qe")
        );
        assert_eq!(ef.outputs[0].path, "/wp/4k-ridge.png");
        assert_eq!(ef.outputs[0].fit, WallpaperFit::Contain);
        assert_eq!(
            ef.span_image(),
            Some(("/wp/ultrawide-mist.png", WallpaperFit::Cover))
        );

        let nord = loaded.get("nord").expect("nord entry");
        assert_eq!(nord.mode, WallpaperMode::Span);
        assert_eq!(
            nord.span_image(),
            Some(("/wp/nord-pano.png", WallpaperFit::Stretch))
        );

        let mut cleared = loaded.clone();
        assert!(cleared.clear_output("everforest", |sel| sel.id.as_deref()
            == Some("dell-u2723qe")));
        assert!(
            cleared
                .get("everforest")
                .expect("everforest")
                .outputs
                .is_empty()
        );
        assert_eq!(cleared.get("nord"), Some(nord));
    }

    #[test]
    fn normalized_to_pixel_rect_three_way_split_has_no_seams_or_overlaps() {
        let a = normalized_to_pixel_rect(
            NormalizedRect::new(0.0, 0.0, 1.0 / 3.0, 1.0 / 3.0),
            1000,
            777,
        );
        let b = normalized_to_pixel_rect(
            NormalizedRect::new(1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0),
            1000,
            777,
        );
        let c = normalized_to_pixel_rect(
            NormalizedRect::new(2.0 / 3.0, 2.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0),
            1000,
            777,
        );
        assert_eq!(a.0, 0);
        assert_eq!(a.0 + a.2, b.0);
        assert_eq!(b.0 + b.2, c.0);
        assert_eq!(c.0 + c.2, 1000);
        assert_eq!(a.1, 0);
        assert_eq!(a.1 + a.3, b.1);
        assert_eq!(b.1 + b.3, c.1);
        assert_eq!(c.1 + c.3, 777);
    }

    #[test]
    fn clearing_default_wallpaper_preserves_mode_span_and_outputs() {
        let dir = TempDir::new().expect("tempdir");
        let theme_path = dir.path().join("theme.toml");
        let state_path = dir.path().join("wallpapers.toml");
        fs::write(&theme_path, "preset = \"nord\"\n").expect("write theme.toml");
        let store = crate::ThemeStore::load_from_paths_full(
            None,
            Some(theme_path),
            Vec::new(),
            Some(state_path.clone()),
            Vec::new(),
        );
        store
            .persist_user_wallpaper_mode("nord", WallpaperMode::PerMonitor)
            .expect("persist mode");
        store
            .persist_user_wallpaper("nord", Some("/wp/default.png"), Some(WallpaperFit::Contain))
            .expect("persist default");
        store
            .persist_user_span_wallpaper("nord", Some("/wp/span.png"), Some(WallpaperFit::Stretch))
            .expect("persist span");
        store
            .persist_user_output_wallpaper(
                "nord",
                MonitorSelector::by_id("desk-main"),
                Some("/wp/out.png"),
                Some(WallpaperFit::Center),
            )
            .expect("persist output");

        store
            .persist_user_wallpaper("nord", None, None)
            .expect("clear default");
        let state = WallpaperState::load_from_file(&state_path);
        let entry = state.get("nord").expect("entry preserved");
        assert_eq!(entry.mode, WallpaperMode::PerMonitor);
        assert!(entry.path.is_empty());
        assert_eq!(entry.fit, WallpaperFit::Cover);
        assert_eq!(
            entry.span_image(),
            Some(("/wp/span.png", WallpaperFit::Stretch))
        );
        assert_eq!(entry.outputs.len(), 1);
        assert_eq!(entry.outputs[0].path, "/wp/out.png");

        store
            .persist_user_wallpaper_entry("nord", |e| {
                e.mode = WallpaperMode::Same;
                e.cleared = false;
                e.span = None;
                e.outputs.clear();
            })
            .expect("clear remainder");
        assert!(
            WallpaperState::load_from_file(&state_path)
                .get("nord")
                .is_none()
        );
    }

    #[test]
    fn theme_toml_wallpaper_override_takes_precedence_over_wallpapers_toml() {
        let dir = TempDir::new().expect("tempdir");
        let theme_path = dir.path().join("theme.toml");
        let state_path = dir.path().join("wallpapers.toml");
        let mut ws = WallpaperState::default();
        ws.set("nord", "/wp/state.png".to_owned(), WallpaperFit::Stretch);
        ws.set_mode("nord", WallpaperMode::Same);
        ws.save_to_file(&state_path).expect("save state");

        fs::write(
            &theme_path,
            "preset = \"nord\"\nwallpaper = \"/wp/theme.png\"\nwallpaper_fit = \"contain\"\n",
        )
        .expect("write theme.toml");
        let snap = crate::load_merged_from_paths_with_state(
            None,
            Some(&theme_path),
            &[],
            Some(&state_path),
        );
        assert_eq!(snap.tokens.wallpaper.as_deref(), Some("/wp/theme.png"));
        assert_eq!(snap.tokens.wallpaper_fit, WallpaperFit::Contain);
        assert_eq!(snap.wallpaper_config.default_image(), None);
        assert_eq!(snap.wallpaper_config.fit, WallpaperFit::Contain);

        fs::write(&theme_path, "preset = \"nord\"\nwallpaper = \"\"\n")
            .expect("write clear override");
        let cleared = crate::load_merged_from_paths_with_state(
            None,
            Some(&theme_path),
            &[],
            Some(&state_path),
        );
        assert_eq!(cleared.tokens.wallpaper, None);
        assert_eq!(cleared.wallpaper_config.default_image(), None);
    }

    #[test]
    fn persist_user_wallpaper_entry_refuses_to_overwrite_malformed_wallpapers_toml() {
        let dir = TempDir::new().expect("tempdir");
        let theme_path = dir.path().join("theme.toml");
        let state_path = dir.path().join("wallpapers.toml");
        let broken = "[themes.nord\npath = \"/wp/old.png\"\n";
        fs::write(&state_path, broken).expect("write malformed wallpapers.toml");

        let store = crate::ThemeStore::load_from_paths_full(
            None,
            Some(theme_path),
            Vec::new(),
            Some(state_path.clone()),
            Vec::new(),
        );
        let err = store
            .persist_user_wallpaper_mode("nord", WallpaperMode::Span)
            .expect_err("must refuse overwriting malformed wallpapers.toml");
        assert!(matches!(err, TokenError::InvalidToml(_)));
        assert_eq!(fs::read_to_string(&state_path).expect("read"), broken);
    }

    #[test]
    fn theme_wallpaper_selection_persists_lockscreen_override() {
        let dir = TempDir::new().expect("tempdir");
        let state_path = dir.path().join("wallpapers.toml");
        let mut selection = ThemeWallpaperSelection::default();
        assert!(selection.is_empty());
        assert_eq!(selection.lockscreen_image(), None);

        selection.lockscreen = Some(WallpaperImage {
            path: "/wp/lock.png".to_owned(),
            fit: WallpaperFit::Contain,
        });
        assert!(!selection.is_empty());
        assert_eq!(
            selection.lockscreen_image(),
            Some(("/wp/lock.png", WallpaperFit::Contain))
        );

        let mut state = WallpaperState::default();
        state.themes.insert("nord".to_owned(), selection);
        state.save_to_file(&state_path).expect("save");
        let loaded = WallpaperState::try_load_from_file(&state_path).expect("load");
        assert_eq!(
            loaded
                .get("nord")
                .and_then(ThemeWallpaperSelection::lockscreen_image),
            Some(("/wp/lock.png", WallpaperFit::Contain))
        );
    }
}
