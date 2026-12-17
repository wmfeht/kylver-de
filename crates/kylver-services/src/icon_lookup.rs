// SPDX-License-Identifier: MIT

//! Pure-Rust Freedesktop XDG icon theme detection, path resolution, bounded lookup cache, and
//! raster icon decoding.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::ServiceError;

/// Default maximum number of cached icon lookup results retained by [`XdgIconCache`].
pub const DEFAULT_ICON_CACHE_CAPACITY: usize = 128;

/// Maximum permitted raster icon dimension (width or height in pixels) enforced by
/// [`load_raster_icon`] to guard against decompression bombs.
pub const MAX_RASTER_ICON_DIMENSION: u32 = 2048;

/// Maximum permitted allocation budget in bytes when decoding a raster icon via
/// [`load_raster_icon`].
pub const MAX_RASTER_ICON_ALLOC_BYTES: u64 = 32 * 1024 * 1024;

const ICON_EXTENSIONS: &[&str] = &["svg", "svgz", "png", "ico"];

const THEME_SUBDIRS: &[&str] = &[
    "scalable/status",
    "scalable/apps",
    "scalable/panel",
    "scalable/actions",
    "scalable/devices",
    "scalable",
    "48x48/status",
    "48x48/apps",
    "48x48/panel",
    "48x48",
    "32x32/status",
    "32x32/apps",
    "32x32/panel",
    "32x32",
    "64x64/status",
    "64x64/apps",
    "64x64",
    "24x24/status",
    "24x24/apps",
    "24x24/panel",
    "24x24",
    "22x22/status",
    "22x22/apps",
    "22x22/panel",
    "22x22",
    "128x128/apps",
    "128x128/status",
    "128x128",
    "256x256/apps",
    "256x256",
    "16x16/status",
    "16x16/apps",
    "16x16/panel",
    "16x16",
    // Category-first layouts used by themes such as Papirus, Breeze, and Colloid.
    "status/scalable",
    "apps/scalable",
    "panel/scalable",
    "status/48",
    "apps/48",
    "status/32",
    "apps/32",
    "status/24",
    "apps/24",
    "panel/24",
    "status/22",
    "apps/22",
    "panel/22",
    "status/16",
    "apps/16",
    "panel/16",
    "symbolic/status",
    "symbolic/apps",
    "symbolic/panel",
    "symbolic/actions",
    "symbolic/devices",
    "status",
    "apps",
    "panel",
];

/// Decoded RGBA8 raster icon image loaded from disk via `image`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterIcon {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel buffer (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Decodes a raster icon file (PNG, JPEG, WebP, BMP, or GIF) into tightly packed RGBA8 pixels
/// with strict dimension (`<= 2048×2048`) and allocation (`<= 32 MiB`) limits.
///
/// # Errors
/// Returns [`ServiceError::Image`] if the file cannot be read, exceeds dimension/allocation
/// limits, has zero dimensions, or cannot be decoded as a supported raster image format.
pub fn load_raster_icon(path: &Path) -> Result<RasterIcon, ServiceError> {
    use image::ImageDecoder;

    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_RASTER_ICON_DIMENSION);
    limits.max_image_height = Some(MAX_RASTER_ICON_DIMENSION);
    limits.max_alloc = Some(MAX_RASTER_ICON_ALLOC_BYTES);

    let mut reader =
        image::ImageReader::open(path).map_err(|err| ServiceError::Image(err.to_string()))?;
    reader.limits(limits);
    let reader = reader
        .with_guessed_format()
        .map_err(|err| ServiceError::Image(err.to_string()))?;
    let decoder = reader
        .into_decoder()
        .map_err(|err| ServiceError::Image(err.to_string()))?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(ServiceError::Image(
            "raster icon has zero width or height".to_owned(),
        ));
    }
    if width > MAX_RASTER_ICON_DIMENSION || height > MAX_RASTER_ICON_DIMENSION {
        return Err(ServiceError::Image(format!(
            "raster icon dimensions {width}x{height} exceed maximum {MAX_RASTER_ICON_DIMENSION}x{MAX_RASTER_ICON_DIMENSION}"
        )));
    }
    let img = image::DynamicImage::from_decoder(decoder)
        .map_err(|err| ServiceError::Image(err.to_string()))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(RasterIcon {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// Detects whether an icon name or filename follows the freedesktop `*-symbolic` convention.
#[must_use]
pub fn is_symbolic_icon(name_or_path: &str) -> bool {
    let trimmed = name_or_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stem = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed);
    let lower = stem.to_ascii_lowercase();
    let without_ext = lower
        .strip_suffix(".symbolic.png")
        .or_else(|| lower.strip_suffix(".svgz"))
        .or_else(|| lower.strip_suffix(".svg"))
        .or_else(|| lower.strip_suffix(".png"))
        .or_else(|| lower.strip_suffix(".ico"))
        .unwrap_or(&lower);
    lower.ends_with(".symbolic.png")
        || without_ext.ends_with("-symbolic")
        || without_ext.ends_with("-symbolic-rtl")
        || without_ext.ends_with("-symbolic-ltr")
}

fn push_unique_path(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !candidate.as_os_str().is_empty() && !dirs.iter().any(|existing| existing == &candidate) {
        dirs.push(candidate);
    }
}

/// Default XDG icon theme search directories on Linux.
#[must_use]
pub fn default_xdg_icon_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME")
        && !xdg_data.trim().is_empty()
    {
        let data_home = PathBuf::from(xdg_data);
        push_unique_path(&mut dirs, data_home.join("icons"));
        push_unique_path(&mut dirs, data_home.join("pixmaps"));
        push_unique_path(&mut dirs, data_home.join("flatpak/exports/share/icons"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        let home_path = PathBuf::from(&home);
        push_unique_path(&mut dirs, home_path.join(".local/share/icons"));
        push_unique_path(&mut dirs, home_path.join(".icons"));
        push_unique_path(&mut dirs, home_path.join(".local/share/pixmaps"));
        push_unique_path(
            &mut dirs,
            home_path.join(".local/share/flatpak/exports/share/icons"),
        );
    }
    if let Ok(xdg_data_dirs) = std::env::var("XDG_DATA_DIRS") {
        for raw_dir in xdg_data_dirs.split(':') {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let base = PathBuf::from(trimmed);
            push_unique_path(&mut dirs, base.join("icons"));
            push_unique_path(&mut dirs, base.join("pixmaps"));
        }
    }
    push_unique_path(&mut dirs, PathBuf::from("/usr/local/share/icons"));
    push_unique_path(&mut dirs, PathBuf::from("/usr/share/icons"));
    push_unique_path(&mut dirs, PathBuf::from("/usr/share/icons/hicolor"));
    push_unique_path(&mut dirs, PathBuf::from("/usr/share/pixmaps"));
    push_unique_path(
        &mut dirs,
        PathBuf::from("/var/lib/flatpak/exports/share/icons"),
    );
    dirs
}

fn is_safe_theme_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn is_safe_relative_icon_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['\\', '\0']) {
        return false;
    }
    let mut saw_normal = false;
    for comp in Path::new(name).components() {
        match comp {
            std::path::Component::Normal(_) => saw_normal = true,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return false,
        }
    }
    saw_normal
}

fn push_unique_theme(themes: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim().trim_matches(|c| c == '"' || c == '\'');
    if is_safe_theme_name(trimmed) && !themes.iter().any(|existing| existing == trimmed) {
        themes.push(trimmed.to_owned());
    }
}

fn parse_gtk_icon_theme(contents: &str) -> Option<String> {
    contents.lines().map(str::trim).find_map(|line| {
        if line.is_empty() || line.starts_with(['#', '[']) {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("gtk-icon-theme-name") {
            return None;
        }
        let theme = value.trim().trim_matches(['"', '\'']);
        (!theme.is_empty()).then(|| theme.to_owned())
    })
}

/// Detects active icon theme names from an explicit XDG config directory (`kylver/icons.theme`,
/// `gtk-3.0/settings.ini`, and `gtk-4.0/settings.ini`).
#[must_use]
pub fn detect_active_icon_themes_from(config_home: Option<&Path>) -> Vec<String> {
    let mut themes = Vec::new();
    let Some(cfg_dir) = config_home else {
        return themes;
    };
    if let Ok(raw) = std::fs::read_to_string(cfg_dir.join("kylver/icons.theme"))
        && let Some(first) = raw.lines().map(str::trim).find(|l| !l.is_empty())
    {
        push_unique_theme(&mut themes, first);
    }
    for rel in ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"] {
        if let Ok(raw) = std::fs::read_to_string(cfg_dir.join(rel))
            && let Some(theme) = parse_gtk_icon_theme(&raw)
        {
            push_unique_theme(&mut themes, &theme);
        }
    }
    themes
}

/// Detects active icon themes from the user's XDG config directory (`kylver/icons.theme` and
/// GTK 3/4 `settings.ini`).
#[must_use]
pub fn detect_active_icon_themes() -> Vec<String> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        });
    detect_active_icon_themes_from(config_home.as_deref())
}

fn parse_index_theme_inherits(contents: &str) -> Vec<String> {
    let mut in_icon_theme = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_icon_theme = trimmed.eq_ignore_ascii_case("[Icon Theme]");
            continue;
        }
        if !in_icon_theme {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("Inherits") {
            return value
                .split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| is_safe_theme_name(part))
                .collect();
        }
    }
    Vec::new()
}

fn enqueue_theme(theme: &str, ordered: &mut Vec<String>, queue: &mut VecDeque<String>) {
    if is_safe_theme_name(theme) && !ordered.iter().any(|existing| existing == theme) {
        ordered.push(theme.to_owned());
        queue.push_back(theme.to_owned());
    }
}

fn inherited_themes(roots: &[PathBuf], theme: &Path) -> Vec<String> {
    roots
        .iter()
        .find_map(|root| std::fs::read_to_string(root.join(theme).join("index.theme")).ok())
        .map_or_else(Vec::new, |contents| parse_index_theme_inherits(&contents))
}

const MAX_THEMES: usize = 24;

fn enqueue_parents(parents: Vec<String>, ordered: &mut Vec<String>, queue: &mut VecDeque<String>) {
    for parent in parents {
        if ordered.len() >= MAX_THEMES {
            break;
        }
        enqueue_theme(&parent, ordered, queue);
    }
}

fn expand_theme_search_order(active_themes: &[String], roots: &[PathBuf]) -> Vec<String> {
    const FALLBACK_THEMES: &[&str] = &[
        "hicolor",
        "Adwaita",
        "Papirus-Dark",
        "Papirus",
        "Yaru",
        "breeze-dark",
        "breeze",
    ];

    let mut ordered = Vec::new();
    let mut queue = VecDeque::new();
    for theme in active_themes {
        enqueue_theme(theme.trim(), &mut ordered, &mut queue);
    }
    while let Some(theme) = queue.pop_front() {
        if ordered.len() >= MAX_THEMES {
            break;
        }
        let parents = inherited_themes(roots, Path::new(&theme));
        enqueue_parents(parents, &mut ordered, &mut queue);
    }

    for &fallback in FALLBACK_THEMES {
        push_unique_theme(&mut ordered, fallback);
    }
    ordered
}

fn percent_escape(bytes: &[u8]) -> Option<u8> {
    let digits = bytes.strip_prefix(b"%")?.get(..2)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

pub(crate) fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(decoded) = percent_escape(&bytes[i..]) {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

pub(crate) fn has_file_uri_prefix(raw: &str) -> bool {
    raw.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
}

pub(crate) fn parse_icon_file_uri(raw: &str) -> Option<PathBuf> {
    if !has_file_uri_prefix(raw) {
        return None;
    }
    let rest = &raw[7..];
    let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
        format!("/{after_host}")
    } else if rest.starts_with('/') {
        rest.to_owned()
    } else {
        return None;
    };
    let decoded = percent_decode_path(&path_part);
    if decoded.contains('\0') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn is_nonempty_icon_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn has_known_icon_extension(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".svg", ".svgz", ".png", ".ico", ".webp", ".jpg", ".jpeg", ".bmp", ".gif", ".xpm",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

fn is_supported_icon_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return true;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "svg" | "svgz" | "png" | "ico" | "webp" | "jpg" | "jpeg" | "bmp" | "gif"
    )
}

fn exact_icon(path: &Path) -> Option<PathBuf> {
    (is_supported_icon_extension(path) && is_nonempty_icon_file(path)).then(|| path.to_owned())
}

fn with_icon_extension(mut candidate: impl FnMut(&str) -> PathBuf) -> Option<PathBuf> {
    ICON_EXTENSIONS
        .iter()
        .map(|ext| candidate(ext))
        .find(|path| is_nonempty_icon_file(path))
}

fn resolve_direct_icon_path(path: &Path) -> Option<PathBuf> {
    exact_icon(path).or_else(|| {
        let raw = path.to_str()?;
        if has_known_icon_extension(raw) {
            with_icon_extension(|ext| path.with_extension(ext))
        } else {
            with_icon_extension(|ext| PathBuf::from(format!("{raw}.{ext}")))
        }
    })
}

struct RelativeIcon<'a>(&'a str);

impl RelativeIcon<'_> {
    fn in_dir(&self, dir: &Path) -> Option<PathBuf> {
        let name = self.0;
        if has_known_icon_extension(name) {
            return exact_icon(&dir.join(name)).or_else(|| {
                with_icon_extension(|ext| dir.join(Path::new(name).with_extension(ext)))
            });
        }
        with_icon_extension(|ext| dir.join(format!("{name}.{ext}")))
            .or_else(|| exact_icon(&dir.join(name)))
    }

    fn in_theme(&self, root: &Path) -> Option<PathBuf> {
        if !root.is_dir() {
            return None;
        }
        THEME_SUBDIRS
            .iter()
            .map(|sub| root.join(sub))
            .filter(|dir| dir.is_dir())
            .find_map(|dir| self.in_dir(&dir))
            .or_else(|| self.in_dir(root))
    }

    fn in_app_root(&self, root: &Path, themes: &[String]) -> Option<PathBuf> {
        if !root.is_dir() {
            return None;
        }
        self.in_dir(root)
            .or_else(|| self.in_theme(root))
            .or_else(|| {
                themes
                    .iter()
                    .find_map(|theme| self.in_theme(&root.join(theme)))
            })
    }

    fn search(
        &self,
        app: Option<PathBuf>,
        roots: &[PathBuf],
        active: &[String],
    ) -> Option<PathBuf> {
        let all_roots: Vec<_> = app.iter().chain(roots).cloned().collect();
        let themes = expand_theme_search_order(active, &all_roots);
        if let Some(found) = app
            .as_deref()
            .and_then(|root| self.in_app_root(root, &themes))
        {
            return Some(found);
        }
        for theme in &themes {
            let mut dirs = roots.iter().filter(|root| root.is_dir());
            if let Some(found) = dirs.find_map(|root| self.in_theme(&root.join(theme))) {
                return Some(found);
            }
        }
        roots
            .iter()
            .filter(|root| root.is_dir())
            .find_map(|root| self.in_theme(root))
    }
}

fn app_theme_root(raw: &str) -> Option<PathBuf> {
    let path = raw.trim();
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    if has_file_uri_prefix(path) {
        parse_icon_file_uri(path)
    } else {
        Some(PathBuf::from(path))
    }
}

/// Resolves an icon name against `icon_theme_path`, explicit `active_themes`, and XDG icon
/// search roots.
#[must_use]
pub fn resolve_xdg_icon_with_themes(
    icon_name: &str,
    icon_theme_path: Option<&str>,
    extra_roots: &[PathBuf],
    active_themes: &[String],
) -> Option<PathBuf> {
    let trimmed = icon_name.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }

    if has_file_uri_prefix(trimmed) {
        let uri_path = parse_icon_file_uri(trimmed)?;
        return resolve_direct_icon_path(&uri_path);
    }
    let direct = Path::new(trimmed);
    if direct.is_absolute() {
        return resolve_direct_icon_path(direct);
    }
    if !is_safe_relative_icon_name(trimmed) {
        return None;
    }

    RelativeIcon(trimmed).search(
        icon_theme_path.and_then(app_theme_root),
        extra_roots,
        active_themes,
    )
}

/// Resolves an icon name against `icon_theme_path`, active GTK/Kylver icon themes, and standard
/// XDG icon search roots.
#[must_use]
pub fn resolve_xdg_icon(
    icon_name: &str,
    icon_theme_path: Option<&str>,
    extra_roots: &[PathBuf],
) -> Option<PathBuf> {
    let active_themes = detect_active_icon_themes();
    resolve_xdg_icon_with_themes(icon_name, icon_theme_path, extra_roots, &active_themes)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    icon_name: String,
    icon_theme_path: Option<String>,
}

struct IconCacheInner {
    capacity: usize,
    generation: u64,
    entries: HashMap<CacheKey, Option<PathBuf>>,
    order: VecDeque<CacheKey>,
    active_themes: Option<Vec<String>>,
}

impl IconCacheInner {
    fn make_room(&mut self) {
        while self.entries.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// Bounded in-memory cache of resolved XDG icon paths (default 128 entries), safe to share across
/// threads and cheaply invalidated on theme reload.
pub struct XdgIconCache {
    roots: Vec<PathBuf>,
    explicit_themes: Option<Vec<String>>,
    inner: Mutex<IconCacheInner>,
}

impl XdgIconCache {
    /// Creates a new bounded icon cache using default XDG roots and live theme detection.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self::with_roots(capacity, default_xdg_icon_dirs(), None)
    }

    /// Creates a new bounded icon cache with explicit roots and optional pinned theme list (ideal
    /// for deterministic offline tests).
    #[must_use]
    pub fn with_roots(
        capacity: usize,
        roots: Vec<PathBuf>,
        explicit_themes: Option<Vec<String>>,
    ) -> Self {
        Self {
            roots,
            explicit_themes,
            inner: Mutex::new(IconCacheInner {
                capacity: capacity.max(1),
                generation: 0,
                entries: HashMap::new(),
                order: VecDeque::new(),
                active_themes: None,
            }),
        }
    }

    /// Clears all cached paths and cached active theme list (call on theme reload).
    pub fn invalidate(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.generation = guard.generation.wrapping_add(1);
        guard.entries.clear();
        guard.order.clear();
        guard.active_themes = None;
    }

    /// Returns the number of currently cached icon lookups.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when the cache has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Resolves `icon_name` through the bounded cache.
    #[must_use]
    pub fn resolve(&self, icon_name: &str, icon_theme_path: Option<&str>) -> Option<PathBuf> {
        let trimmed = icon_name.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return None;
        }
        let key = CacheKey {
            icon_name: trimmed.to_owned(),
            icon_theme_path: icon_theme_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        };

        let (themes, lookup_gen) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hit) = guard.entries.get(&key) {
                return hit.clone();
            }
            let themes = if let Some(ref cached_themes) = guard.active_themes {
                cached_themes.clone()
            } else {
                let detected = self
                    .explicit_themes
                    .clone()
                    .unwrap_or_else(detect_active_icon_themes);
                guard.active_themes = Some(detected.clone());
                detected
            };
            (themes, guard.generation)
        };

        let resolved = resolve_xdg_icon_with_themes(trimmed, icon_theme_path, &self.roots, &themes);

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.generation == lookup_gen && !guard.entries.contains_key(&key) {
            guard.make_room();
            guard.order.push_back(key.clone());
            guard.entries.insert(key, resolved.clone());
        }
        resolved
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn xdg_icon_cache_bounds_capacity_and_invalidates_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let hicolor = dir.path().join("hicolor/48x48/apps");
        fs::create_dir_all(&hicolor).expect("mkdir");
        for i in 0..5 {
            fs::write(hicolor.join(format!("app-{i}.png")), b"png").expect("write");
        }

        let cache = XdgIconCache::with_roots(3, vec![dir.path().to_path_buf()], Some(Vec::new()));
        for i in 0..5 {
            let resolved = cache.resolve(&format!("app-{i}"), None);
            assert!(resolved.is_some());
        }
        assert_eq!(cache.len(), 3, "cache must enforce strict capacity bound");

        assert_eq!(cache.resolve("does-not-exist", None), None);
        assert_eq!(cache.len(), 3);

        cache.invalidate();
        assert!(cache.is_empty());
    }

    #[test]
    fn resolves_theme_inheritance_symbolic_names_and_rejects_traversal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let child_theme = dir.path().join("KylverDark");
        let parent_theme = dir.path().join("BaseIcons/scalable/apps");
        fs::create_dir_all(&child_theme).expect("mkdir child");
        fs::create_dir_all(&parent_theme).expect("mkdir parent");

        fs::write(
            child_theme.join("index.theme"),
            "[Icon Theme]\nName=KylverDark\nInherits=BaseIcons,hicolor\n",
        )
        .expect("write index.theme");
        let expected = parent_theme.join("foot.svg");
        fs::write(&expected, b"<svg/>").expect("write svg");

        let resolved = resolve_xdg_icon_with_themes(
            "foot",
            None,
            &[dir.path().to_path_buf()],
            &["KylverDark".to_owned()],
        );
        assert_eq!(resolved.as_deref(), Some(expected.as_path()));

        assert!(is_symbolic_icon("network-wireless-symbolic"));
        assert!(is_symbolic_icon("/usr/share/icons/foo-symbolic.svg"));
        assert!(!is_symbolic_icon("firefox"));

        // Path traversal must be rejected.
        assert_eq!(
            resolve_xdg_icon_with_themes("../etc/passwd", None, &[dir.path().to_path_buf()], &[]),
            None
        );
    }

    #[test]
    fn detects_active_themes_from_kylver_and_gtk_settings() {
        let cfg = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(cfg.path().join("kylver")).expect("mkdir kylver");
        fs::create_dir_all(cfg.path().join("gtk-3.0")).expect("mkdir gtk-3.0");
        fs::write(cfg.path().join("kylver/icons.theme"), "Papirus-Dark\n").expect("write kylver");
        fs::write(
            cfg.path().join("gtk-3.0/settings.ini"),
            "[Settings]\ngtk-icon-theme-name=Adwaita\n",
        )
        .expect("write gtk");

        let themes = detect_active_icon_themes_from(Some(cfg.path()));
        assert_eq!(themes, vec!["Papirus-Dark", "Adwaita"]);
    }

    #[test]
    fn decodes_raster_png_icon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let png_path = dir.path().join("sample.png");
        let mut img = image::RgbaImage::new(2, 2);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        img.save(&png_path).expect("save png");

        let decoded = load_raster_icon(&png_path).expect("decode png");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.rgba.len(), 16);
        assert_eq!(&decoded.rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn rejects_oversized_raster_icon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let oversized_path = dir.path().join("oversized.png");
        let img = image::RgbaImage::new(MAX_RASTER_ICON_DIMENSION + 1, 1);
        img.save(&oversized_path).expect("save oversized png");

        let err = load_raster_icon(&oversized_path).expect_err("oversized icon must fail");
        assert!(matches!(err, ServiceError::Image(_)));
    }
}
