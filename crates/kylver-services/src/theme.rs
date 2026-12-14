//! Native Kylver TOML theme service backed by [`kylver_tokens::ThemeStore`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kylver_tokens::Rgba;
use serde::{Deserialize, Serialize};

pub use kylver_tokens::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, SUPPORTED_WALLPAPER_EXTENSIONS, SYSTEM_THEME_PATH,
    SYSTEM_THEMES_DIR, SYSTEM_WALLPAPERS_DIR, SemanticTokens, ThemeCatalogInfo, ThemeOverride,
    ThemeSnapshot, ThemeStore, ThemeWallpaperSelection, WallpaperEntry, WallpaperFit,
    WallpaperState, available_theme_catalog_in_dirs, available_theme_names_in_dirs,
    bundled_preset_names, bundled_presets, default_themes_dirs, default_wallpaper_dirs,
    discover_wallpapers_in_dirs, is_supported_wallpaper_path, normalize_theme_slug,
    pictures_wallpapers_dir, preset_by_name, resolve_theme_default, resolve_theme_in_dirs,
    themes_dirs_for_paths, user_theme_path, user_themes_dir, user_wallpaper_state_path,
    user_wallpapers_dir,
};

use crate::ServiceError;
use crate::thumbnails::{ThumbnailManager, read_image_dimensions};

/// Formats a theme slug (e.g. `"tokyo-night"`) into a clean title-cased display name
/// (e.g. `"Tokyo Night"`).
#[must_use]
pub fn format_theme_display_name(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Validates a raw theme slug, rejecting empty strings, path separators, traversal sequences,
/// null bytes, leading dots/dashes/underscores, and control characters.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `slug` fails validation.
pub fn validate_theme_slug(slug: &str) -> Result<&str, ServiceError> {
    if slug.chars().any(char::is_control) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid theme slug: {slug:?}"
        )));
    }
    let trimmed = slug.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('.')
        || trimmed.starts_with('-')
        || trimmed.starts_with('_')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains("..")
    {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid theme slug: {slug:?}"
        )));
    }
    let normalized = normalize_theme_slug(trimmed);
    if normalized.is_empty() || normalized.starts_with('-') {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid theme slug: {slug:?}"
        )));
    }
    Ok(trimmed)
}

fn display_name_for_theme(slug: &str, token_name: &str) -> String {
    let trimmed = token_name.trim();
    if trimmed.is_empty() || trimmed == slug {
        format_theme_display_name(slug)
    } else {
        trimmed.to_owned()
    }
}

fn path_is_inside_dir(path: &Path, dir: &Path) -> bool {
    let Ok(canon_dir) = std::fs::canonicalize(dir) else {
        return false;
    };
    let Ok(canon_path) = std::fs::canonicalize(path) else {
        return false;
    };
    canon_path.starts_with(&canon_dir) && canon_path != canon_dir
}

/// 15-color hex palette summary derived from [`SemanticTokens`] matching
/// `types/kylver-shell.d.luau::ThemePalette` for swatches and fallback theme posters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePaletteSummary {
    /// Primary canvas background (`#rrggbb`).
    pub background: String,
    /// Slightly darkened background shade (`#rrggbb`).
    pub dark_background: String,
    /// Deepest background shade (`#rrggbb`).
    pub darker_background: String,
    /// Raised / elevated lighter background shade (`#rrggbb`).
    pub lighter_background: String,
    /// Primary high-contrast foreground text color (`#rrggbb`).
    pub foreground: String,
    /// Theme primary accent color (`#rrggbb`).
    pub accent: String,
    /// Selection highlight fill derived from background and accent (`#rrggbb`).
    pub selection: String,
    /// Secondary muted foreground color (`#rrggbb`).
    pub muted: String,
    /// Semantic red / danger swatch (`#rrggbb`).
    pub red: String,
    /// Semantic orange swatch interpolated between danger and warning (`#rrggbb`).
    pub orange: String,
    /// Semantic yellow / warning swatch (`#rrggbb`).
    pub yellow: String,
    /// Semantic green / success swatch (`#rrggbb`).
    pub green: String,
    /// Semantic cyan swatch interpolated between accent and success (`#rrggbb`).
    pub cyan: String,
    /// Semantic blue / accent ink swatch (`#rrggbb`).
    pub blue: String,
    /// Semantic magenta swatch interpolated between accent and danger (`#rrggbb`).
    pub magenta: String,
}

impl ThemePaletteSummary {
    /// Derives a complete 15-color [`ThemePaletteSummary`] from resolved [`SemanticTokens`].
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        let base = tokens.surface.base;
        let black = Rgba::from_rgb8(0, 0, 0);

        let dark_bg = if !tokens.is_light && tokens.surface.bar.luminance() < base.luminance() {
            tokens.surface.bar
        } else {
            base.blend(black, if tokens.is_light { 0.08 } else { 0.18 })
        };
        let darker_bg = base.blend(black, if tokens.is_light { 0.16 } else { 0.34 });
        let lighter_bg = if tokens.is_light {
            tokens.surface.raised
        } else {
            tokens.surface.elevated
        };

        let selection = base.blend(tokens.surface.accent, 0.28);
        let red = tokens.text.danger;
        let yellow = tokens.text.warning;
        let orange = red.blend(yellow, 0.55);
        let green = tokens.text.success;
        let blue = tokens.text.accent;
        let cyan = blue.blend(green, 0.45);
        let magenta = blue.blend(red, 0.48);

        Self {
            background: base.to_hex_rgb(),
            dark_background: dark_bg.to_hex_rgb(),
            darker_background: darker_bg.to_hex_rgb(),
            lighter_background: lighter_bg.to_hex_rgb(),
            foreground: tokens.text.strong.to_hex_rgb(),
            accent: tokens.surface.accent.to_hex_rgb(),
            selection: selection.to_hex_rgb(),
            muted: tokens.text.muted.to_hex_rgb(),
            red: red.to_hex_rgb(),
            orange: orange.to_hex_rgb(),
            yellow: yellow.to_hex_rgb(),
            green: green.to_hex_rgb(),
            cyan: cyan.to_hex_rgb(),
            blue: blue.to_hex_rgb(),
            magenta: magenta.to_hex_rgb(),
        }
    }
}

impl From<&SemanticTokens> for ThemePaletteSummary {
    fn from(tokens: &SemanticTokens) -> Self {
        Self::from_tokens(tokens)
    }
}

/// Rich theme catalog entry returned to the shell and Luau theme picker matching
/// `types/kylver-shell.d.luau::ThemeEntry`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeCatalogEntry {
    /// Canonical normalized theme slug (e.g. `"tokyo-night"`, `"everforest"`).
    pub slug: String,
    /// Human-readable display name (e.g. `"Tokyo Night"`).
    pub name: String,
    /// Backing theme directory path for file-based themes, or empty string for pure built-in
    /// presets.
    pub dir: String,
    /// `true` when backed by a `.toml` file strictly inside the user's `themes/` directory.
    pub is_user: bool,
    /// `true` when this slug is a bundled stock preset or provided by a system/data themes
    /// directory.
    pub is_stock: bool,
    /// `true` when this user theme may be safely removed (`is_user && !is_stock && !is_active`
    /// and not currently under transient preview).
    pub deletable: bool,
    /// `true` when this theme is the currently active persisted theme.
    pub is_active: bool,
    /// `true` when authored for light surfaces.
    pub is_light: bool,
    /// First theme-matched wallpaper path if present, else `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
    /// File size in bytes of [`Self::preview_path`], if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_file_size: Option<u64>,
    /// Cached thumbnail image path for [`Self::preview_path`] if already generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
    /// Number of theme-matched wallpapers discovered for this theme.
    pub background_count: usize,
    /// Derived 15-color palette summary for swatches and procedural fallback posters.
    pub palette: ThemePaletteSummary,
}

/// Metadata describing the currently active persisted theme matching
/// `types/kylver-shell.d.luau::ThemeCurrent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeCurrentInfo {
    /// Canonical normalized slug of the active persisted theme.
    pub slug: String,
    /// Human-readable display name of the active persisted theme.
    pub name: String,
    /// `true` when the active persisted theme is authored for light surfaces.
    pub is_light: bool,
    /// Active wallpaper path for the persisted theme, or `None` when none is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
}

/// Rich wallpaper catalog entry returned to the shell and Luau wallpaper picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperCatalogEntry {
    /// Canonical filesystem path to the wallpaper image.
    pub path: String,
    /// File name including extension.
    pub filename: String,
    /// Human-readable display label.
    pub label: String,
    /// Theme slug when discovered under `<root>/<theme_slug>/`, or empty for global roots.
    pub theme_slug: String,
    /// `true` when discovered in a user-owned wallpaper directory.
    pub is_user: bool,
    /// `true` for video loops (always `false` for v1 still-image wallpapers).
    pub is_video: bool,
    /// `true` if this entry is currently active for the active theme.
    pub is_active: bool,
    /// Cached thumbnail image path if already generated by [`ThumbnailManager`].
    pub thumbnail_path: Option<String>,
    /// Source image width in pixels (header-probed without full decode).
    pub width: Option<u32>,
    /// Source image height in pixels (header-probed without full decode).
    pub height: Option<u32>,
    /// File size in bytes.
    pub file_size: Option<u64>,
}

#[derive(Debug)]
struct ThemePreviewState {
    active_preview: Option<ThemeSnapshot>,
    last_revision: u64,
}

impl ThemePreviewState {
    const fn new(initial_revision: u64) -> Self {
        Self {
            active_preview: None,
            last_revision: initial_revision,
        }
    }

    fn next_revision(&mut self, store_revision: u64) -> u64 {
        let next = self.last_revision.max(store_revision).saturating_add(1);
        self.last_revision = next;
        next
    }
}

/// Reactive wrapper around [`ThemeStore`] providing disk reloads, TOML payload application,
/// preset switching, rich theme catalog queries, transient live preview, and safe user-theme
/// removal for [`crate::ServiceHub`].
#[derive(Clone, Debug)]
pub struct ThemeService {
    store: ThemeStore,
    watched_paths: Vec<PathBuf>,
    preview_state: Arc<Mutex<ThemePreviewState>>,
}

impl ThemeService {
    fn from_store(store: ThemeStore, watched_paths: Vec<PathBuf>) -> Self {
        let initial_revision = store.revision();
        Self {
            store,
            watched_paths,
            preview_state: Arc::new(Mutex::new(ThemePreviewState::new(initial_revision))),
        }
    }

    /// Creates a live [`ThemeService`] layering ascending `$XDG_DATA_DIRS` / `$XDG_DATA_HOME`
    /// `theme.toml` files (e.g. `/usr/share/kylver/theme.toml`,
    /// `/usr/local/share/kylver/theme.toml`, `~/.local/share/kylver/theme.toml`) with
    /// `~/.config/kylver/theme.toml` and `~/.local/state/kylver/wallpapers.toml`.
    #[must_use]
    pub fn load_default() -> Self {
        let env = kylver_tokens::XdgEnv::from_env();
        let xdg_pictures = std::env::var_os("XDG_PICTURES_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::load_default_with_env_and_pictures(&env, xdg_pictures.as_deref())
    }

    /// Deterministic helper backing [`Self::load_default`] for isolated unit tests.
    #[must_use]
    pub fn load_default_with_env(env: &kylver_tokens::XdgEnv) -> Self {
        Self::load_default_with_env_and_pictures(env, None)
    }

    fn load_default_with_env_and_pictures(
        env: &kylver_tokens::XdgEnv,
        xdg_pictures: Option<&Path>,
    ) -> Self {
        let system_paths = kylver_tokens::kylver_data_file_candidates(env, "theme.toml");
        let user_path = env.kylver_config_dir().map(|dir| dir.join("theme.toml"));
        let themes_dirs = kylver_tokens::loader::default_themes_dirs_with_env(env);
        let wallpaper_state_path = env
            .kylver_state_dir()
            .map(|dir| dir.join("wallpapers.toml"));
        let wallpaper_dirs =
            kylver_tokens::wallpaper::default_wallpaper_dirs_with_env(env, xdg_pictures);
        Self::from_layers_full(
            system_paths,
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        )
    }

    /// Creates a [`ThemeService`] pinned to explicit system and user theme paths.
    #[must_use]
    pub fn from_paths(system_path: Option<PathBuf>, user_path: Option<PathBuf>) -> Self {
        let store = ThemeStore::load_from_paths(system_path.clone(), user_path.clone());
        let mut watched_paths = Vec::new();
        if let Some(p) = system_path {
            watched_paths.push(p);
        }
        if let Some(p) = user_path {
            watched_paths.push(p);
        }
        if let Some(p) = store.wallpaper_state_path() {
            watched_paths.push(p.to_path_buf());
        }
        Self::from_store(store, watched_paths)
    }

    /// Creates a [`ThemeService`] with explicit theme, wallpaper-state, and wallpaper-search paths.
    #[must_use]
    pub fn from_paths_full(
        system_path: Option<PathBuf>,
        user_path: Option<PathBuf>,
        wallpaper_state_path: Option<PathBuf>,
        wallpaper_dirs: Vec<PathBuf>,
    ) -> Self {
        let themes_dirs = themes_dirs_for_paths(system_path.as_deref(), user_path.as_deref());
        Self::from_layers_full(
            system_path.into_iter().collect(),
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        )
    }

    /// Creates a [`ThemeService`] layering ascending `system_paths` before `user_path` with
    /// explicit named-theme directories, wallpaper state path, and wallpaper search directories.
    #[must_use]
    pub fn from_layers_full(
        system_paths: Vec<PathBuf>,
        user_path: Option<PathBuf>,
        themes_dirs: Vec<PathBuf>,
        wallpaper_state_path: Option<PathBuf>,
        wallpaper_dirs: Vec<PathBuf>,
    ) -> Self {
        let mut watched_paths = Vec::new();
        for p in &system_paths {
            if !watched_paths.contains(p) {
                watched_paths.push(p.clone());
            }
        }
        if let Some(ref p) = user_path
            && !watched_paths.contains(p)
        {
            watched_paths.push(p.clone());
        }
        if let Some(ref p) = wallpaper_state_path
            && !watched_paths.contains(p)
        {
            watched_paths.push(p.clone());
        }
        let store = ThemeStore::load_from_layers_full(
            system_paths,
            user_path,
            themes_dirs,
            wallpaper_state_path,
            wallpaper_dirs,
        );
        Self::from_store(store, watched_paths)
    }

    /// Creates an isolated offline [`ThemeService`] seeded with the built-in dark default theme.
    #[must_use]
    pub fn offline() -> Self {
        Self::from_store(ThemeStore::load_from_paths(None, None), Vec::new())
    }

    fn finish_committed_update(&self, mut next: ThemeSnapshot) -> ThemeSnapshot {
        let mut guard = self
            .preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_preview = None;
        next.revision = guard.next_revision(next.revision);
        next
    }

    /// Returns the current live [`ThemeSnapshot`] (reflecting an active transient preview when
    /// previewing, or the committed theme otherwise).
    #[must_use]
    pub fn snapshot(&self) -> ThemeSnapshot {
        let guard = self
            .preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref snap) = guard.active_preview {
            return snap.clone();
        }
        let mut snap = (*self.store.snapshot()).clone();
        snap.revision = snap.revision.max(guard.last_revision);
        snap
    }

    /// Returns the currently committed (persisted) [`ThemeSnapshot`], ignoring any active
    /// transient preview.
    #[must_use]
    pub fn committed_snapshot(&self) -> ThemeSnapshot {
        (*self.store.snapshot()).clone()
    }

    /// Returns the canonical slug of the theme currently under transient preview, or `None` when
    /// no preview is active.
    #[must_use]
    pub fn preview_slug(&self) -> Option<String> {
        self.preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_preview
            .as_ref()
            .map(|snap| snap.active_preset.clone())
    }

    /// Reloads the configured system and user TOML files from disk, clears any active transient
    /// preview, and returns the updated [`ThemeSnapshot`].
    #[must_use]
    pub fn reload(&self) -> ThemeSnapshot {
        let next = (*self.store.reload()).clone();
        self.finish_committed_update(next)
    }

    /// Parses a TOML theme payload (either a sparse [`ThemeOverride`] or a full
    /// [`SemanticTokens`] document pushed via `kylver_shell_v1.theme_changed`), clears any active
    /// transient preview, and applies it atomically to the committed store.
    ///
    /// # Errors
    /// Returns [`ServiceError::Token`] if `toml_payload` is not valid TOML or contains invalid
    /// color values.
    pub fn apply_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let ov = ThemeOverride::from_toml_str(toml_payload)?;
        let next = (*self.store.apply_override(&ov)).clone();
        Ok(self.finish_committed_update(next))
    }

    /// Switches to a named theme (custom `.toml` in configured `themes/` directories or a bundled
    /// preset such as `"tokyo-night"`, `"nord"`, `"kylver-light"`), clearing any active transient
    /// preview.
    ///
    /// When a user `theme.toml` path is configured, persists `preset = "<slug>"` atomically so the
    /// compositor and future sessions observe the same theme.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `preset_name` does not match any custom or built-in
    /// theme.
    pub fn apply_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let Some((slug, _)) = self.store.resolve_theme(preset_name) else {
            return Err(ServiceError::Config(format!(
                "unknown theme preset `{preset_name}`"
            )));
        };
        if self.store.user_path().is_some() {
            match self.store.persist_user_preset(&slug) {
                Ok(()) => {
                    let next = (*self.store.reload()).clone();
                    return Ok(self.finish_committed_update(next));
                }
                Err(err) => {
                    tracing::warn!(
                        preset = %slug,
                        error = %err,
                        "failed to persist theme preset to theme.toml; applying in memory"
                    );
                }
            }
        }
        let next = self
            .store
            .set_theme(&slug)
            .map(|snap| (*snap).clone())
            .map_err(ServiceError::Token)?;
        Ok(self.finish_committed_update(next))
    }

    /// Applies or clears a live transient in-memory theme preview without writing `theme.toml` to
    /// disk.
    ///
    /// - When `slug` is `Some(name)`: resolves tokens for `name` purely in memory and updates the
    ///   live snapshot while preserving the original committed [`ThemeSnapshot`] in the underlying
    ///   [`ThemeStore`]. Chaining multiple previews (`Some(a)` -> `Some(b)`) preserves the
    ///   original committed theme so a subsequent `None` restores the original persisted theme.
    /// - When `slug` is `None`: clears any active preview and restores the committed
    ///   [`ThemeSnapshot`].
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `slug` fails strict slug validation, or
    /// [`ServiceError::Config`] if `slug` does not match any known theme.
    pub fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        match slug {
            Some(raw_slug) => {
                let valid = validate_theme_slug(raw_slug)?;
                let Some((resolved_slug, tokens)) = self.store.resolve_theme(valid) else {
                    return Err(ServiceError::Config(format!(
                        "unknown theme preset `{raw_slug}`"
                    )));
                };
                let mut guard = self
                    .preview_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let store_rev = self.store.revision();
                let revision = guard.next_revision(store_rev);
                let preview = ThemeSnapshot {
                    tokens,
                    revision,
                    active_preset: resolved_slug,
                };
                guard.active_preview = Some(preview.clone());
                Ok(preview)
            }
            None => {
                let mut guard = self
                    .preview_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut committed = (*self.store.snapshot()).clone();
                let was_previewing = guard.active_preview.take().is_some();
                if was_previewing {
                    committed.revision = guard.next_revision(committed.revision);
                } else {
                    committed.revision = committed.revision.max(guard.last_revision);
                }
                Ok(committed)
            }
        }
    }

    /// Returns the filesystem paths watched for live theme reloads.
    #[must_use]
    pub fn watched_paths(&self) -> &[PathBuf] {
        &self.watched_paths
    }

    /// Returns the named-theme directories searched by this service.
    #[must_use]
    pub fn themes_dirs(&self) -> &[PathBuf] {
        self.store.themes_dirs()
    }

    /// Returns the configured user-owned `themes/` directory (sibling to the configured user
    /// `theme.toml` path), or `None` when running offline with no user config path.
    #[must_use]
    pub fn user_themes_dir(&self) -> Option<PathBuf> {
        self.store
            .user_path()
            .and_then(Path::parent)
            .map(|parent| parent.join("themes"))
    }

    /// Returns the Kylver wallpaper directories searched by this service.
    #[must_use]
    pub fn wallpaper_dirs(&self) -> &[PathBuf] {
        self.store.wallpaper_dirs()
    }

    fn non_user_themes_dirs(&self) -> Vec<PathBuf> {
        let user_dir = self.user_themes_dir();
        let canon_user = user_dir
            .as_deref()
            .and_then(|dir| std::fs::canonicalize(dir).ok());
        self.store
            .themes_dirs()
            .iter()
            .filter(|dir| {
                if user_dir.as_deref() == Some(dir.as_path()) {
                    return false;
                }
                if let (Some(cu), Ok(cd)) = (canon_user.as_ref(), std::fs::canonicalize(dir))
                    && &cd == cu
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect()
    }

    fn theme_matched_wallpaper_paths(&self, info: &ThemeCatalogInfo) -> Vec<PathBuf> {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut paths: Vec<PathBuf> = Vec::new();

        if validate_theme_slug(&info.slug).is_ok() {
            for root in self.store.wallpaper_dirs() {
                let Ok(canon_root) = std::fs::canonicalize(root) else {
                    continue;
                };
                if !canon_root.is_dir() {
                    continue;
                }
                let themed_dir = root.join(&info.slug);
                let Ok(canon_themed_dir) = std::fs::canonicalize(&themed_dir) else {
                    continue;
                };
                if !canon_themed_dir.starts_with(&canon_root)
                    || canon_themed_dir == canon_root
                    || !canon_themed_dir.is_dir()
                {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(&canon_themed_dir) else {
                    continue;
                };
                let mut candidates: Vec<(String, PathBuf)> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let path = entry.path();
                        let name = path.file_name()?.to_str()?.to_owned();
                        if name.starts_with('.') {
                            return None;
                        }
                        Some((name, path))
                    })
                    .collect();
                candidates.sort_by(|(a_name, _), (b_name, _)| {
                    a_name
                        .to_ascii_lowercase()
                        .cmp(&b_name.to_ascii_lowercase())
                        .then_with(|| a_name.cmp(b_name))
                });
                for (_, candidate) in candidates {
                    let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
                        continue;
                    };
                    if !canon_file.starts_with(&canon_root)
                        || canon_file == canon_root
                        || !canon_file.is_file()
                        || !is_supported_wallpaper_path(&canon_file)
                    {
                        continue;
                    }
                    if seen.insert(canon_file.clone()) {
                        paths.push(canon_file);
                    }
                }
            }
        }

        if let Some(explicit) = info.tokens.wallpaper.as_deref() {
            let raw = Path::new(explicit.trim());
            if raw.is_absolute()
                && let Ok(canonical) = std::fs::canonicalize(raw)
                && canonical.is_file()
                && is_supported_wallpaper_path(&canonical)
                && seen.insert(canonical.clone())
            {
                paths.insert(0, canonical);
            }
        }

        paths
    }

    /// Returns all available themes (bundled presets, system themes, and custom user themes)
    /// paired with their derived 15-color [`ThemePaletteSummary`].
    #[must_use]
    pub fn available_theme_palettes(&self) -> Vec<(String, ThemePaletteSummary)> {
        self.store
            .available_theme_catalog()
            .into_iter()
            .map(|info| (info.slug, ThemePaletteSummary::from_tokens(&info.tokens)))
            .collect()
    }

    /// Lists all available themes enriched with 15-color palette summaries, user/stock/deletable
    /// ownership flags, active status (reflecting the committed persisted theme), and
    /// theme-matched wallpaper metadata.
    #[must_use]
    pub fn list_theme_entries(&self) -> Vec<ThemeCatalogEntry> {
        self.list_theme_entries_with_thumbnails(None)
    }

    /// Lists all available themes enriched with 15-color palette summaries, ownership/deletable
    /// flags, theme-matched wallpaper metadata, and optional cached thumbnail lookups.
    #[must_use]
    pub fn list_theme_entries_with_thumbnails(
        &self,
        thumbnails: Option<&ThumbnailManager>,
    ) -> Vec<ThemeCatalogEntry> {
        let committed_slug = self.committed_snapshot().active_preset;
        let preview_slug = self.preview_slug();
        let user_dir = self.user_themes_dir();
        let stock_file_slugs: HashSet<String> =
            kylver_tokens::discover_themes_in_dirs(&self.non_user_themes_dirs())
                .into_iter()
                .map(|(slug, _)| slug)
                .collect();

        self.store
            .available_theme_catalog()
            .into_iter()
            .map(|info| {
                let is_user = match (info.path.as_deref(), user_dir.as_deref()) {
                    (Some(path), Some(dir)) => path_is_inside_dir(path, dir),
                    _ => false,
                };
                let is_regular_user_file = info.path.as_deref().is_some_and(|p| {
                    std::fs::symlink_metadata(p).is_ok_and(|meta| meta.file_type().is_file())
                });
                let is_stock = BUNDLED_PRESET_NAMES.contains(&info.slug.as_str())
                    || stock_file_slugs.contains(&info.slug);
                let is_active = info.slug == committed_slug;
                let is_previewed = preview_slug.as_deref() == Some(info.slug.as_str());
                let deletable = is_user
                    && is_regular_user_file
                    && validate_theme_slug(&info.slug).is_ok()
                    && !is_stock
                    && !is_active
                    && !is_previewed;

                let dir = info
                    .path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let name = display_name_for_theme(&info.slug, &info.tokens.name);
                let is_light = info.tokens.is_light;
                let palette = ThemePaletteSummary::from_tokens(&info.tokens);

                let wallpapers = self.theme_matched_wallpaper_paths(&info);
                let background_count = wallpapers.len();
                let first_wallpaper = wallpapers.first();
                let preview_path = first_wallpaper.map(|p| p.to_string_lossy().into_owned());
                let preview_file_size =
                    first_wallpaper.and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()));
                let thumbnail_path = first_wallpaper.and_then(|p| {
                    thumbnails
                        .and_then(|mgr| mgr.cached_path_for(p))
                        .map(|cached| cached.to_string_lossy().into_owned())
                });

                ThemeCatalogEntry {
                    slug: info.slug,
                    name,
                    dir,
                    is_user,
                    is_stock,
                    deletable,
                    is_active,
                    is_light,
                    preview_path,
                    preview_file_size,
                    thumbnail_path,
                    background_count,
                    palette,
                }
            })
            .collect()
    }

    /// Returns metadata describing the currently active persisted theme (independent of any
    /// transient live preview).
    #[must_use]
    pub fn current_theme_info(&self) -> ThemeCurrentInfo {
        let committed = self.committed_snapshot();
        let name = display_name_for_theme(&committed.active_preset, &committed.tokens.name);
        let background = committed
            .tokens
            .wallpaper
            .filter(|bg| !bg.trim().is_empty());
        ThemeCurrentInfo {
            slug: committed.active_preset,
            name,
            is_light: committed.tokens.is_light,
            background,
        }
    }

    /// Safely removes a user-created `.toml` theme file strictly inside [`Self::user_themes_dir`].
    ///
    /// Refuses invalid or traversal slugs, all bundled/stock themes, the currently active
    /// persisted theme, any theme currently under transient preview, symlinks, non-`.toml` files,
    /// and any target whose canonical path escapes [`Self::user_themes_dir`]. When multiple regular
    /// `.toml` files in [`Self::user_themes_dir`] normalize to the same slug (e.g.
    /// `sunset-glow.toml` and `sunset_glow.toml`), validates and removes all of them so the slug is
    /// completely gone on `Ok(())`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] on invalid slugs or path-containment violations,
    /// [`ServiceError::Config`] when the theme is stock, active, previewed, or missing, or
    /// [`ServiceError::Io`] if deleting the file fails.
    pub fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        let valid = validate_theme_slug(slug)?;
        let normalized = normalize_theme_slug(valid);

        if BUNDLED_PRESET_NAMES.contains(&normalized.as_str()) {
            return Err(ServiceError::Config(format!(
                "cannot remove bundled stock theme `{normalized}`"
            )));
        }
        let is_system_stock = kylver_tokens::discover_themes_in_dirs(&self.non_user_themes_dirs())
            .into_iter()
            .any(|(candidate, _)| candidate == normalized);
        if is_system_stock {
            return Err(ServiceError::Config(format!(
                "cannot remove stock theme `{normalized}`"
            )));
        }

        let committed_slug = self.committed_snapshot().active_preset;
        if committed_slug == normalized {
            return Err(ServiceError::Config(format!(
                "cannot remove active theme `{normalized}`"
            )));
        }
        if self.preview_slug().as_deref() == Some(normalized.as_str()) {
            return Err(ServiceError::Config(format!(
                "cannot remove theme `{normalized}` while it is being previewed"
            )));
        }

        let Some(user_dir) = self.user_themes_dir() else {
            return Err(ServiceError::Config(
                "user themes directory is not configured".to_owned(),
            ));
        };
        let canonical_user_dir = std::fs::canonicalize(&user_dir)
            .map_err(|_| ServiceError::Config(format!("user theme `{normalized}` not found")))?;
        if !canonical_user_dir.is_dir() {
            return Err(ServiceError::Config(format!(
                "user theme `{normalized}` not found"
            )));
        }

        let candidates = find_user_theme_files(&canonical_user_dir, &normalized);
        if candidates.is_empty() {
            return Err(ServiceError::Config(format!(
                "user theme `{normalized}` not found"
            )));
        }

        let mut unlink_targets = Vec::with_capacity(candidates.len());
        for candidate in &candidates {
            let Some(file_name) = candidate.file_name() else {
                return Err(ServiceError::InvalidArgs(format!(
                    "theme `{normalized}` has invalid filename"
                )));
            };
            let link_meta = std::fs::symlink_metadata(candidate).map_err(|_| {
                ServiceError::Config(format!("user theme `{normalized}` not found"))
            })?;
            if link_meta.file_type().is_symlink() {
                return Err(ServiceError::InvalidArgs(format!(
                    "refusing to remove symlinked theme `{normalized}`"
                )));
            }
            if !link_meta.file_type().is_file() {
                return Err(ServiceError::InvalidArgs(format!(
                    "theme `{normalized}` target is not a regular file"
                )));
            }

            let canonical_target = std::fs::canonicalize(candidate).map_err(|_| {
                ServiceError::InvalidArgs(format!("theme `{normalized}` target cannot be resolved"))
            })?;
            if !canonical_target.starts_with(&canonical_user_dir)
                || canonical_target.parent() != Some(canonical_user_dir.as_path())
                || canonical_target.file_name() != Some(file_name)
            {
                return Err(ServiceError::InvalidArgs(format!(
                    "theme `{normalized}` escapes user themes directory"
                )));
            }
            if canonical_target
                .extension()
                .and_then(|ext| ext.to_str())
                .is_none_or(|ext| !ext.eq_ignore_ascii_case("toml"))
            {
                return Err(ServiceError::InvalidArgs(format!(
                    "theme `{normalized}` target is not a .toml file"
                )));
            }

            unlink_targets.push(canonical_user_dir.join(file_name));
        }

        for target in unlink_targets {
            std::fs::remove_file(&target)?;
        }

        let mut guard = self
            .preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let store_rev = self.store.revision();
        let rev = guard.next_revision(store_rev);
        if let Some(ref mut preview) = guard.active_preview {
            preview.revision = rev;
        }
        Ok(())
    }

    /// Lists discovered Kylver wallpapers enriched with cached thumbnail paths, file sizes, and
    /// header-probed dimensions.
    #[must_use]
    pub fn list_wallpapers(
        &self,
        theme_override: Option<&str>,
        include_all_themes: bool,
        thumbnails: &ThumbnailManager,
    ) -> Vec<WallpaperCatalogEntry> {
        let snap = self.store.snapshot();
        let target_theme = theme_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&snap.active_preset);
        let active_canon = snap
            .tokens
            .wallpaper
            .as_deref()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p)));

        discover_wallpapers_in_dirs(
            self.store.wallpaper_dirs(),
            Some(target_theme),
            include_all_themes,
        )
        .into_iter()
        .map(|entry| {
            let is_active = active_canon
                .as_ref()
                .is_some_and(|active| active == &entry.path);
            let thumbnail_path = thumbnails
                .cached_path_for(&entry.path)
                .map(|p| p.to_string_lossy().into_owned());
            let (width, height) = read_image_dimensions(&entry.path)
                .map_or((None, None), |(w, h)| (Some(w), Some(h)));
            let file_size = std::fs::metadata(&entry.path).ok().map(|m| m.len());
            WallpaperCatalogEntry {
                path: entry.path.to_string_lossy().into_owned(),
                filename: entry.filename,
                label: entry.label,
                theme_slug: entry.theme_slug,
                is_user: entry.is_user,
                is_video: false,
                is_active,
                thumbnail_path,
                width,
                height,
                file_size,
            }
        })
        .collect()
    }

    /// Sets the active theme's wallpaper to `path`, persisting the per-theme selection in
    /// `wallpapers.toml` when configured and clearing any active transient preview.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `path` does not exist or is an unsupported image format.
    pub fn set_wallpaper(
        &self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let raw = Path::new(path.trim());
        if !raw.is_file() {
            return Err(ServiceError::Config(format!(
                "wallpaper file not found: {}",
                raw.display()
            )));
        }
        if !is_supported_wallpaper_path(raw) {
            return Err(ServiceError::Config(format!(
                "unsupported wallpaper format: {}",
                raw.display()
            )));
        }
        let canonical = std::fs::canonicalize(raw).unwrap_or_else(|_| raw.to_path_buf());
        let canon_str = canonical.to_string_lossy().into_owned();
        let active_preset = self.store.snapshot().active_preset.clone();
        if self.store.wallpaper_state_path().is_some() {
            match self
                .store
                .persist_user_wallpaper(&active_preset, Some(&canon_str), fit)
            {
                Ok(()) => {
                    let next = (*self.store.reload()).clone();
                    return Ok(self.finish_committed_update(next));
                }
                Err(err) => {
                    tracing::warn!(
                        wallpaper = %canon_str,
                        error = %err,
                        "failed to persist wallpaper selection; applying in memory"
                    );
                }
            }
        }
        let next = (*self.store.apply_override(&ThemeOverride {
            wallpaper: Some(canon_str),
            wallpaper_fit: fit,
            ..ThemeOverride::default()
        }))
        .clone();
        Ok(self.finish_committed_update(next))
    }

    /// Updates `[typography] base_size` (clamped to `8.0..=28.0` px), persists it into the user
    /// `theme.toml` when configured, clears any active transient preview, and reloads the active
    /// [`ThemeSnapshot`].
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `px` is non-finite.
    pub fn set_text_size(&self, px: f32) -> Result<ThemeSnapshot, ServiceError> {
        if !px.is_finite() {
            return Err(ServiceError::Config(
                "text size must be a finite number".to_owned(),
            ));
        }
        let clamped = px.clamp(8.0, 28.0);
        if self.store.user_path().is_some() {
            match self.store.persist_user_base_size(clamped) {
                Ok(()) => {
                    let next = (*self.store.reload()).clone();
                    return Ok(self.finish_committed_update(next));
                }
                Err(err) => {
                    tracing::warn!(
                        base_size = clamped,
                        error = %err,
                        "failed to persist typography.base_size; applying in memory"
                    );
                }
            }
        }
        let next = (*self.store.apply_override(&ThemeOverride {
            typography: Some(kylver_tokens::TypeOverride {
                base_size: Some(clamped),
                ..kylver_tokens::TypeOverride::default()
            }),
            ..ThemeOverride::default()
        }))
        .clone();
        Ok(self.finish_committed_update(next))
    }

    /// Cycles forward (`delta > 0`) or backward (`delta < 0`) through discovered wallpapers for
    /// the active theme and global Kylver wallpaper roots.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if no wallpapers exist in the configured directories.
    pub fn cycle_wallpaper(&self, delta: isize) -> Result<ThemeSnapshot, ServiceError> {
        let snap = self.store.snapshot();
        let entries = discover_wallpapers_in_dirs(
            self.store.wallpaper_dirs(),
            Some(&snap.active_preset),
            false,
        );
        if entries.is_empty() {
            return Err(ServiceError::Config(
                "no wallpapers found in ~/.config/kylver/wallpapers or ~/Pictures/Wallpapers"
                    .to_owned(),
            ));
        }
        let current_idx = snap.tokens.wallpaper.as_deref().and_then(|cur| {
            let cur_canon = std::fs::canonicalize(cur).unwrap_or_else(|_| PathBuf::from(cur));
            entries
                .iter()
                .position(|e| e.path == cur_canon || e.path.to_string_lossy() == cur)
        });
        let len = entries.len() as isize;
        let next_idx = match current_idx {
            Some(idx) => ((idx as isize + delta).rem_euclid(len)) as usize,
            None if delta < 0 => entries.len() - 1,
            None => 0,
        };
        let target = entries[next_idx].path.to_string_lossy().into_owned();
        self.set_wallpaper(&target, None)
    }

    /// Returns all available theme slugs (built-in presets plus discovered custom `.toml` themes).
    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        self.store.available_themes()
    }

    /// Returns all bundled preset names supported by `kylver-tokens`.
    #[must_use]
    pub fn available_presets() -> &'static [&'static str] {
        bundled_preset_names()
    }
}

fn find_user_theme_files(canonical_user_dir: &Path, normalized_slug: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(canonical_user_dir) else {
        return Vec::new();
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let is_toml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
            let stem_matches = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| normalize_theme_slug(stem) == normalized_slug);
            is_toml && stem_matches
        })
        .collect();
    matches.sort();
    matches
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn applies_toml_overrides_and_presets_cleanly() {
        let svc = ThemeService::offline();
        let initial = svc.snapshot();
        assert_eq!(initial.active_preset, DEFAULT_PRESET_NAME);

        let after_preset = svc.apply_preset("tokyo-night").expect("apply preset");
        assert_eq!(after_preset.active_preset, "tokyo-night");
        assert!(after_preset.revision > initial.revision);

        let after_toml = svc
            .apply_toml("roundness = 150\n[surface]\naccent = \"#ff55aa\"\n")
            .expect("apply toml");
        assert!((after_toml.tokens.roundness - 1.5).abs() < 1e-6);
        assert_eq!(after_toml.tokens.surface.accent.to_hex_rgb(), "#ff55aa");
        assert!(svc.apply_toml("[[[invalid").is_err());
        assert!(svc.apply_preset("no-such-preset").is_err());
    }

    #[test]
    fn reloads_from_explicit_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user_path = dir.path().join("theme.toml");
        fs::write(&user_path, "preset = \"nord\"\n").expect("write nord");

        let svc = ThemeService::from_paths(None, Some(user_path.clone()));
        assert_eq!(svc.snapshot().active_preset, "nord");

        fs::write(&user_path, "preset = \"gruvbox-dark\"\n").expect("write gruvbox");
        let reloaded = svc.reload();
        assert_eq!(reloaded.active_preset, "gruvbox-dark");

        // Custom named theme in sibling `themes/` directory is discovered and persisted on apply.
        let themes_dir = dir.path().join("themes");
        fs::create_dir_all(&themes_dir).expect("mkdir themes");
        fs::write(
            themes_dir.join("everforest.toml"),
            "name = \"everforest\"\ndecoration = \"everforest\"\n[surface]\naccent = \"#7fbbb3\"\n",
        )
        .expect("write everforest");

        assert!(svc.available_themes().contains(&"everforest".to_owned()));
        let applied = svc.apply_preset("everforest").expect("apply everforest");
        assert_eq!(applied.active_preset, "everforest");
        assert_eq!(applied.tokens.decoration, "everforest");
        assert_eq!(applied.tokens.surface.accent.to_hex_rgb(), "#7fbbb3");
        let persisted = fs::read_to_string(&user_path).expect("read persisted theme.toml");
        assert!(persisted.contains("preset = \"everforest\""));
    }

    #[test]
    fn load_default_with_env_layers_xdg_data_dirs_data_home_and_user_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys_share = dir.path().join("usr/share");
        let home = dir.path().join("home/alice");
        let data_home = home.join(".local/share");
        let config_home = home.join(".config");

        let sys_kylver = sys_share.join("kylver");
        let data_kylver = data_home.join("kylver");
        let cfg_kylver = config_home.join("kylver");
        fs::create_dir_all(sys_kylver.join("themes")).expect("mkdir sys");
        fs::create_dir_all(data_kylver.join("themes")).expect("mkdir data");
        fs::create_dir_all(&cfg_kylver).expect("mkdir cfg");

        fs::write(
            sys_kylver.join("theme.toml"),
            "preset = \"tokyo-night\"\n[space]\nbar_height = 38.0\n",
        )
        .expect("write sys theme.toml");
        fs::write(data_kylver.join("theme.toml"), "roundness = 160\n")
            .expect("write data theme.toml");
        fs::write(
            cfg_kylver.join("theme.toml"),
            "[surface]\naccent = \"#aa55ff\"\n",
        )
        .expect("write cfg theme.toml");

        let env = kylver_tokens::XdgEnv {
            home: Some(home),
            xdg_data_dirs: Some(sys_share.display().to_string()),
            ..kylver_tokens::XdgEnv::default()
        };

        let svc = ThemeService::load_default_with_env(&env);
        let snap = svc.snapshot();
        assert_eq!(snap.active_preset, "tokyo-night");
        assert_eq!(snap.tokens.space.bar_height, 38.0);
        assert!((snap.tokens.roundness - 1.6).abs() < 1e-6);
        assert_eq!(snap.tokens.surface.accent.to_hex_rgb(), "#aa55ff");
        assert!(svc.watched_paths().contains(&sys_kylver.join("theme.toml")));
        assert!(
            svc.watched_paths()
                .contains(&data_kylver.join("theme.toml"))
        );
        assert!(svc.watched_paths().contains(&cfg_kylver.join("theme.toml")));
    }

    fn assert_valid_hex_rgb(value: &str, field: &str) {
        assert_eq!(
            value.len(),
            7,
            "expected #rrggbb for {field}, got {value:?}"
        );
        assert!(
            value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit()),
            "expected valid hex RGB for {field}, got {value:?}"
        );
    }

    fn assert_full_palette(palette: &ThemePaletteSummary) {
        assert_valid_hex_rgb(&palette.background, "background");
        assert_valid_hex_rgb(&palette.dark_background, "dark_background");
        assert_valid_hex_rgb(&palette.darker_background, "darker_background");
        assert_valid_hex_rgb(&palette.lighter_background, "lighter_background");
        assert_valid_hex_rgb(&palette.foreground, "foreground");
        assert_valid_hex_rgb(&palette.accent, "accent");
        assert_valid_hex_rgb(&palette.selection, "selection");
        assert_valid_hex_rgb(&palette.muted, "muted");
        assert_valid_hex_rgb(&palette.red, "red");
        assert_valid_hex_rgb(&palette.orange, "orange");
        assert_valid_hex_rgb(&palette.yellow, "yellow");
        assert_valid_hex_rgb(&palette.green, "green");
        assert_valid_hex_rgb(&palette.cyan, "cyan");
        assert_valid_hex_rgb(&palette.blue, "blue");
        assert_valid_hex_rgb(&palette.magenta, "magenta");
    }

    #[test]
    fn list_theme_entries_populates_palette_flags_and_theme_wallpapers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(dir.path());
        let sys_themes = dir.path().join("system/themes");
        let user_themes = dir.path().join("config/themes");
        let wallpapers_root = dir.path().join("config/wallpapers");
        fs::create_dir_all(&sys_themes).expect("mkdir sys themes");
        fs::create_dir_all(&user_themes).expect("mkdir user themes");
        fs::create_dir_all(wallpapers_root.join("everforest")).expect("mkdir theme wallpapers");

        // System-provided theme (non-bundled, non-user -> is_stock=true, deletable=false).
        fs::write(
            sys_themes.join("solarized.toml"),
            "name = \"Solarized Dark\"\n[surface]\naccent = \"#268bd2\"\n",
        )
        .expect("write system solarized");

        // Active user theme -> is_user=true, is_stock=false, is_active=true, deletable=false.
        fs::write(
            user_themes.join("everforest.toml"),
            "name = \"Everforest\"\n[surface]\nbase = \"#2b3339\"\naccent = \"#a7c080\"\n",
        )
        .expect("write everforest");

        // Inactive user theme -> is_user=true, is_stock=false, is_active=false, deletable=true.
        fs::write(
            user_themes.join("sunset_glow.toml"),
            "is_light = true\n[surface]\nbase = \"#fff4eb\"\naccent = \"#e06c3a\"\n",
        )
        .expect("write sunset_glow");

        // User override of bundled stock preset -> is_user=true, is_stock=true, deletable=false.
        fs::write(
            user_themes.join("tokyo-night.toml"),
            "preset = \"tokyo-night\"\n[surface]\naccent = \"#ff77aa\"\n",
        )
        .expect("write tokyo-night override");

        // Active persisted theme is `everforest`.
        fs::write(
            dir.path().join("config/theme.toml"),
            "preset = \"everforest\"\n",
        )
        .expect("write user theme.toml");

        // Theme-matched wallpapers for `everforest` + one global wallpaper that must not pollute
        // themes without their own subdir.
        let wp_a = wallpapers_root.join("everforest/01-pine.png");
        let wp_b = wallpapers_root.join("everforest/02-mist.jpg");
        let wp_global = wallpapers_root.join("global-sky.png");
        fs::write(&wp_a, b"fake-png-bytes-1234").expect("write wp_a");
        fs::write(&wp_b, b"fake-jpg-bytes").expect("write wp_b");
        fs::write(&wp_global, b"global-png").expect("write global");

        let hub = crate::ServiceHub::with_paths(paths);
        let entries = hub.list_theme_entries();
        assert!(entries.len() >= BUNDLED_PRESET_NAMES.len() + 3);

        for entry in &entries {
            assert_full_palette(&entry.palette);
        }

        // Bundled dark theme (unmodified stock).
        let nord = entries
            .iter()
            .find(|e| e.slug == "nord")
            .expect("nord entry");
        assert_eq!(nord.name, "Nord");
        assert!(nord.is_stock);
        assert!(!nord.is_user);
        assert!(!nord.deletable);
        assert!(!nord.is_active);
        assert!(!nord.is_light);
        assert_eq!(nord.dir, "");
        assert_eq!(nord.background_count, 0);
        assert!(nord.preview_path.is_none());
        assert!(nord.preview_file_size.is_none());
        assert!(nord.thumbnail_path.is_none());

        // Bundled light theme.
        let light = entries
            .iter()
            .find(|e| e.slug == "kylver-light")
            .expect("kylver-light entry");
        assert_eq!(light.name, "Kylver Light");
        assert!(light.is_light);
        assert!(light.is_stock);
        assert!(!light.deletable);

        // User override of stock preset: is_user=true, is_stock=true, deletable=false.
        let tokyo = entries
            .iter()
            .find(|e| e.slug == "tokyo-night")
            .expect("tokyo-night entry");
        assert!(tokyo.is_user);
        assert!(tokyo.is_stock);
        assert!(!tokyo.deletable);
        assert_eq!(tokyo.palette.accent, "#ff77aa");

        // System-provided custom theme: is_stock=true, is_user=false, deletable=false.
        let solarized = entries
            .iter()
            .find(|e| e.slug == "solarized")
            .expect("solarized entry");
        assert_eq!(solarized.name, "Solarized Dark");
        assert!(solarized.is_stock);
        assert!(!solarized.is_user);
        assert!(!solarized.deletable);

        // Active user theme: is_user=true, is_stock=false, is_active=true, deletable=false.
        let everforest = entries
            .iter()
            .find(|e| e.slug == "everforest")
            .expect("everforest entry");
        assert_eq!(everforest.name, "Everforest");
        assert!(everforest.is_user);
        assert!(!everforest.is_stock);
        assert!(everforest.is_active);
        assert!(!everforest.deletable);
        assert_eq!(everforest.background_count, 2);
        assert_eq!(
            everforest.preview_path.as_deref(),
            Some(
                fs::canonicalize(&wp_a)
                    .expect("canon wp_a")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert_eq!(everforest.preview_file_size, Some(19));
        assert!(everforest.thumbnail_path.is_none());
        assert_eq!(everforest.palette.background, "#2b3339");
        assert_eq!(everforest.palette.accent, "#a7c080");

        // Inactive user theme: is_user=true, is_stock=false, is_active=false, deletable=true.
        let sunset = entries
            .iter()
            .find(|e| e.slug == "sunset-glow")
            .expect("sunset-glow entry");
        assert_eq!(sunset.name, "Sunset Glow");
        assert!(sunset.is_user);
        assert!(!sunset.is_stock);
        assert!(!sunset.is_active);
        assert!(sunset.deletable);
        assert!(sunset.is_light);

        // Verify JSON field names match `types/kylver-shell.d.luau`.
        let json_val = serde_json::to_value(everforest).expect("serialize ThemeCatalogEntry");
        let palette_obj = json_val
            .get("palette")
            .and_then(serde_json::Value::as_object)
            .expect("palette object");
        for key in [
            "background",
            "dark_background",
            "darker_background",
            "lighter_background",
            "foreground",
            "accent",
            "selection",
            "muted",
            "red",
            "orange",
            "yellow",
            "green",
            "cyan",
            "blue",
            "magenta",
        ] {
            assert!(
                palette_obj.contains_key(key),
                "missing palette key `{key}` in serialized JSON"
            );
        }

        // Current theme info reflects persisted active theme and omits `background` when unset.
        let current = hub.current_theme_info();
        assert_eq!(current.slug, "everforest");
        assert_eq!(current.name, "Everforest");
        assert!(!current.is_light);
        assert_eq!(current.background, None);
        let current_json = serde_json::to_value(&current).expect("serialize ThemeCurrentInfo");
        assert!(current_json.get("background").is_none());

        // Setting a wallpaper populates `ThemeCurrentInfo.background` with `Some(canonical_path)`.
        let _ = hub
            .set_wallpaper(&wp_a.to_string_lossy(), None)
            .expect("set wallpaper");
        let current_with_bg = hub.current_theme_info();
        assert_eq!(
            current_with_bg.background.as_deref(),
            Some(
                fs::canonicalize(&wp_a)
                    .expect("canon wp_a")
                    .to_string_lossy()
                    .as_ref()
            )
        );
    }

    #[test]
    fn preview_theme_preset_chains_without_disk_writes_and_restores_original_committed_theme() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(dir.path());
        let user_theme_file = dir.path().join("config/theme.toml");
        let user_themes = dir.path().join("config/themes");
        fs::create_dir_all(&user_themes).expect("mkdir user themes");

        // Seed a committed user theme with custom override in `theme.toml`.
        fs::write(
            user_themes.join("my-active.toml"),
            "name = \"My Active\"\n[surface]\naccent = \"#12ab34\"\n",
        )
        .expect("write my-active");
        fs::write(
            user_themes.join("my-inactive.toml"),
            "name = \"My Inactive\"\n[surface]\naccent = \"#9944cc\"\n",
        )
        .expect("write my-inactive");
        let initial_toml = "preset = \"my-active\"\nroundness = 160\n";
        fs::write(&user_theme_file, initial_toml).expect("write theme.toml");
        let mtime_before = fs::metadata(&user_theme_file)
            .expect("stat theme.toml")
            .modified()
            .expect("mtime");

        let hub = crate::ServiceHub::with_paths(paths);
        let original = hub.snapshot().theme;
        assert_eq!(original.active_preset, "my-active");
        assert!((original.tokens.roundness - 1.6).abs() < 1e-6);
        assert_eq!(original.tokens.surface.accent.to_hex_rgb(), "#12ab34");

        let slice_hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&slice_hits);
        hub.subscribe_slices(&[crate::ServiceSlice::Theme], move |_| {
            hits_cb.fetch_add(1, Ordering::AcqRel);
        });
        let rev0 = hub.snapshot().slices.theme;

        // Clearing preview when NO preview is active is an idempotent no-op.
        let noop = hub
            .preview_theme_preset(None)
            .expect("noop revert without active preview");
        assert_eq!(noop, original);
        assert_eq!(hub.snapshot().slices.theme, rev0);
        assert_eq!(slice_hits.load(Ordering::Acquire), 0);

        // Preview A: `tokyo-night`.
        let prev_a = hub
            .preview_theme_preset(Some("tokyo-night"))
            .expect("preview tokyo-night");
        assert_eq!(prev_a.active_preset, "tokyo-night");
        assert_eq!(hub.snapshot().theme.active_preset, "tokyo-night");
        assert_eq!(hub.preview_theme_slug().as_deref(), Some("tokyo-night"));
        assert_eq!(hub.snapshot().slices.theme, rev0 + 1);
        assert_eq!(slice_hits.load(Ordering::Acquire), 1);

        // Persisted theme remains active in `current_theme_info()` and `list_theme_entries()`,
        // protecting `my-active` from deletion during preview.
        assert_eq!(hub.current_theme_info().slug, "my-active");
        let entries_during_a = hub.list_theme_entries();
        let active_entry = entries_during_a
            .iter()
            .find(|e| e.slug == "my-active")
            .expect("my-active entry");
        assert!(active_entry.is_active);
        assert!(!active_entry.deletable);

        // Preview B (chained directly from A): `my-inactive`.
        let prev_b = hub
            .preview_theme_preset(Some("my-inactive"))
            .expect("preview my-inactive");
        assert_eq!(prev_b.active_preset, "my-inactive");
        assert_eq!(prev_b.tokens.surface.accent.to_hex_rgb(), "#9944cc");
        assert_eq!(hub.snapshot().theme.active_preset, "my-inactive");
        assert_eq!(hub.preview_theme_slug().as_deref(), Some("my-inactive"));
        assert_eq!(hub.snapshot().slices.theme, rev0 + 2);
        assert_eq!(slice_hits.load(Ordering::Acquire), 2);

        // While previewing `my-inactive`, BOTH `my-active` (persisted) and `my-inactive`
        // (previewed) are protected from deletion.
        let entries_during_b = hub.list_theme_entries();
        assert!(
            !entries_during_b
                .iter()
                .find(|e| e.slug == "my-active")
                .expect("my-active")
                .deletable
        );
        assert!(
            !entries_during_b
                .iter()
                .find(|e| e.slug == "my-inactive")
                .expect("my-inactive")
                .deletable
        );

        // Invalid preview slugs fail without disturbing active preview B.
        assert!(hub.preview_theme_preset(Some("../escape")).is_err());
        assert!(hub.preview_theme_preset(Some("nonexistent")).is_err());
        assert_eq!(hub.snapshot().theme.active_preset, "my-inactive");
        assert_eq!(hub.preview_theme_slug().as_deref(), Some("my-inactive"));

        // Revert preview (`None`): must restore EXACT original committed `my-active` (including
        // `roundness = 1.6`), NOT preview A (`tokyo-night`)!
        let restored = hub.preview_theme_preset(None).expect("revert preview");
        assert_eq!(restored.active_preset, "my-active");
        assert_eq!(restored.tokens, original.tokens);
        assert!(restored.revision > prev_b.revision);
        assert_eq!(hub.snapshot().theme.active_preset, "my-active");
        assert_eq!(hub.snapshot().theme.tokens, original.tokens);
        assert_eq!(hub.preview_theme_slug(), None);
        assert_eq!(hub.snapshot().slices.theme, rev0 + 3);
        assert_eq!(slice_hits.load(Ordering::Acquire), 3);

        // Second consecutive `preview_theme_preset(None)` is also a clean idempotent no-op.
        let second_noop = hub
            .preview_theme_preset(None)
            .expect("second revert is noop");
        assert_eq!(second_noop, restored);
        assert_eq!(hub.snapshot().slices.theme, rev0 + 3);
        assert_eq!(slice_hits.load(Ordering::Acquire), 3);

        // `theme.toml` on disk was NEVER modified.
        assert_eq!(
            fs::read_to_string(&user_theme_file).expect("read theme.toml"),
            initial_toml
        );
        let mtime_after = fs::metadata(&user_theme_file)
            .expect("stat theme.toml after")
            .modified()
            .expect("mtime after");
        assert_eq!(mtime_before, mtime_after);
    }

    #[test]
    fn commit_and_reload_clear_preview_state_so_stale_revert_never_overwrites() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(dir.path());
        fs::create_dir_all(dir.path().join("config/wallpapers")).expect("mkdir wallpapers");
        fs::write(
            dir.path().join("config/theme.toml"),
            "preset = \"kylver-dark\"\n",
        )
        .expect("write initial theme.toml");
        let wallpaper_file = dir.path().join("config/wallpapers/calm.png");
        fs::write(&wallpaper_file, b"png-bytes").expect("write wallpaper");

        let hub = crate::ServiceHub::with_paths(paths);
        assert_eq!(hub.snapshot().theme.active_preset, "kylver-dark");

        // Preview A -> Commit B -> stale Revert(None) MUST keep B.
        let _ = hub
            .preview_theme_preset(Some("tokyo-night"))
            .expect("preview A");
        assert_eq!(hub.preview_theme_slug().as_deref(), Some("tokyo-night"));

        let applied = hub.apply_theme_preset("nord").expect("commit B");
        assert_eq!(applied.active_preset, "nord");
        assert_eq!(hub.preview_theme_slug(), None);
        assert_eq!(hub.snapshot().theme.active_preset, "nord");

        let after_stale_revert = hub
            .preview_theme_preset(None)
            .expect("stale revert after commit");
        assert_eq!(after_stale_revert.active_preset, "nord");
        assert_eq!(hub.snapshot().theme.active_preset, "nord");

        // Preview A -> disk reload -> stale Revert(None) MUST keep reloaded theme.
        let _ = hub
            .preview_theme_preset(Some("gruvbox-dark"))
            .expect("preview gruvbox");
        fs::write(
            dir.path().join("config/theme.toml"),
            "preset = \"catppuccin-mocha\"\n",
        )
        .expect("write catppuccin");
        let reloaded = hub.reload_theme();
        assert_eq!(reloaded.active_preset, "catppuccin-mocha");
        assert_eq!(hub.preview_theme_slug(), None);

        let after_reload_revert = hub
            .preview_theme_preset(None)
            .expect("stale revert after reload");
        assert_eq!(after_reload_revert.active_preset, "catppuccin-mocha");

        // Preview A -> set_wallpaper -> stale Revert(None) MUST keep committed theme + wallpaper.
        let _ = hub
            .preview_theme_preset(Some("tokyo-night"))
            .expect("preview before set_wallpaper");
        let after_wp = hub
            .set_wallpaper(&wallpaper_file.to_string_lossy(), None)
            .expect("set wallpaper");
        assert_eq!(after_wp.active_preset, "catppuccin-mocha");
        assert_eq!(hub.preview_theme_slug(), None);
        let canon_wp = fs::canonicalize(&wallpaper_file)
            .expect("canon wp")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            after_wp.tokens.wallpaper.as_deref(),
            Some(canon_wp.as_str())
        );
        let after_wp_revert = hub
            .preview_theme_preset(None)
            .expect("stale revert after set_wallpaper");
        assert_eq!(
            after_wp_revert.tokens.wallpaper.as_deref(),
            Some(canon_wp.as_str())
        );

        // Preview A -> set_text_size -> stale Revert(None) MUST keep updated text size.
        let _ = hub
            .preview_theme_preset(Some("nord"))
            .expect("preview before set_text_size");
        let after_text = hub.set_text_size(16.0).expect("set text size");
        assert!((after_text.tokens.typography.base_size - 16.0).abs() < 1e-6);
        assert_eq!(hub.preview_theme_slug(), None);
        let after_text_revert = hub
            .preview_theme_preset(None)
            .expect("stale revert after set_text_size");
        assert!((after_text_revert.tokens.typography.base_size - 16.0).abs() < 1e-6);

        // Preview A -> apply_theme_toml -> stale Revert(None) MUST keep applied TOML tokens.
        let _ = hub
            .preview_theme_preset(Some("kylver-light"))
            .expect("preview light");
        let toml_applied = hub
            .apply_theme_toml("[surface]\naccent = \"#44ee88\"\n")
            .expect("apply toml");
        assert_eq!(toml_applied.tokens.surface.accent.to_hex_rgb(), "#44ee88");
        assert_eq!(hub.preview_theme_slug(), None);
        let after_toml_revert = hub
            .preview_theme_preset(None)
            .expect("stale revert after apply_toml");
        assert_eq!(
            after_toml_revert.tokens.surface.accent.to_hex_rgb(),
            "#44ee88"
        );
    }

    #[test]
    fn remove_user_theme_enforces_strict_validation_containment_and_deletes_inactive_user_theme() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(dir.path());
        let sys_themes = dir.path().join("system/themes");
        let user_themes = dir.path().join("config/themes");
        fs::create_dir_all(&sys_themes).expect("mkdir sys themes");
        fs::create_dir_all(&user_themes).expect("mkdir user themes");

        // External file outside `user_themes_dir` targeted by an escaping symlink.
        let outside_file = dir.path().join("outside-secret.toml");
        fs::write(&outside_file, "[surface]\naccent = \"#112233\"\n").expect("write outside");
        symlink(&outside_file, user_themes.join("escaped-link.toml")).expect("create symlink");

        // System stock theme.
        fs::write(
            sys_themes.join("distro-stock.toml"),
            "[surface]\naccent = \"#556677\"\n",
        )
        .expect("write distro-stock");

        // User override of bundled stock preset.
        fs::write(
            user_themes.join("nord.toml"),
            "preset = \"nord\"\n[surface]\naccent = \"#88c0d0\"\n",
        )
        .expect("write nord override");

        // Active user theme.
        fs::write(
            user_themes.join("active-custom.toml"),
            "[surface]\naccent = \"#aabbcc\"\n",
        )
        .expect("write active-custom");
        fs::write(
            dir.path().join("config/theme.toml"),
            "preset = \"active-custom\"\n",
        )
        .expect("write theme.toml");

        // Inactive user theme (deletable).
        let removable_path = user_themes.join("removable-custom.toml");
        fs::write(&removable_path, "[surface]\naccent = \"#ddeeff\"\n")
            .expect("write removable-custom");

        let hub = crate::ServiceHub::with_paths(paths);

        // Reject invalid / traversal slugs (including control chars before trim and leading `_`).
        for bad in [
            "",
            "   ",
            "../escape",
            "foo/bar",
            "foo\\bar",
            "foo\0bar",
            ".hidden",
            "-leading-dash",
            "_leading",
            "\nfoo\r",
        ] {
            assert!(
                hub.remove_user_theme(bad).is_err(),
                "expected invalid slug {bad:?} to be rejected"
            );
        }

        // Reject bundled stock presets (including uppercase variants), user override of stock
        // preset, and system stock themes.
        assert!(hub.remove_user_theme("tokyo-night").is_err());
        assert!(hub.remove_user_theme("nord").is_err());
        assert!(hub.remove_user_theme("NORD").is_err());
        assert!(user_themes.join("nord.toml").exists());
        assert!(hub.remove_user_theme("distro-stock").is_err());
        assert!(sys_themes.join("distro-stock.toml").exists());

        // Reject active persisted user theme (including mixed-case/underscore variants, both
        // normally and while previewing another theme).
        assert!(hub.remove_user_theme("active-custom").is_err());
        assert!(hub.remove_user_theme("Active_Custom").is_err());
        let _ = hub
            .preview_theme_preset(Some("removable-custom"))
            .expect("preview removable-custom");
        assert!(hub.remove_user_theme("active-custom").is_err());

        // Reject theme currently under transient preview.
        assert!(hub.remove_user_theme("removable-custom").is_err());
        assert!(removable_path.exists());

        // Clear preview so `removable-custom` becomes deletable.
        let _ = hub.preview_theme_preset(None).expect("clear preview");

        // Reject symlink escaping `user_themes_dir()` and preserve external target file.
        assert!(hub.remove_user_theme("escaped-link").is_err());
        assert!(outside_file.exists());

        // Reject nonexistent slug.
        assert!(hub.remove_user_theme("does-not-exist").is_err());

        // Cleanly delete inactive user `.toml` theme and verify catalog updates & slice bumps.
        let rev_before = hub.snapshot().slices.theme;
        hub.remove_user_theme("removable-custom")
            .expect("remove inactive user theme");
        assert!(!removable_path.exists());
        assert!(hub.snapshot().slices.theme > rev_before);
        assert!(
            !hub.list_theme_entries()
                .iter()
                .any(|e| e.slug == "removable-custom")
        );
        assert!(
            !hub.available_themes()
                .contains(&"removable-custom".to_owned())
        );
    }

    #[test]
    fn security_edge_cases_symlink_spoofing_traversal_and_duplicate_slugs() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(dir.path());
        let user_themes = dir.path().join("config/themes");
        let wallpapers_root = dir.path().join("config/wallpapers");
        fs::create_dir_all(&user_themes).expect("mkdir user themes");
        fs::create_dir_all(&wallpapers_root).expect("mkdir wallpapers");

        // 1. Internal symlink inside `user_themes_dir`: `alias.toml -> real.toml` must report
        // `deletable == false` and be rejected by `remove_user_theme`.
        let real_theme = user_themes.join("real-theme.toml");
        let alias_theme = user_themes.join("alias-theme.toml");
        fs::write(&real_theme, "[surface]\naccent = \"#11aa77\"\n").expect("write real");
        symlink(&real_theme, &alias_theme).expect("symlink alias -> real");

        // 2. Traversal filename `...toml` (stem `..`) + decoy `.png` in parent `config/` dir.
        fs::write(
            dir.path().join("config/decoy.png"),
            b"not-a-theme-wallpaper",
        )
        .expect("write parent decoy");
        fs::write(
            user_themes.join("...toml"),
            "[surface]\naccent = \"#ff0000\"\n",
        )
        .expect("write dotdot toml");

        // 3. Symlinked explicit wallpaper spoofing `.png` extension -> non-image secret file, plus
        // relative explicit wallpaper path.
        let secret_txt = dir.path().join("secret.txt");
        fs::write(&secret_txt, b"top-secret-contents").expect("write secret");
        let spoof_png = dir.path().join("evil.png");
        symlink(&secret_txt, &spoof_png).expect("symlink evil.png -> secret.txt");
        fs::write(
            user_themes.join("spoof-explicit.toml"),
            format!(
                "wallpaper = \"{}\"\n[surface]\naccent = \"#223344\"\n",
                spoof_png.display()
            ),
        )
        .expect("write spoof-explicit");
        fs::write(
            user_themes.join("relative-explicit.toml"),
            "wallpaper = \"relative/pic.png\"\n[surface]\naccent = \"#334455\"\n",
        )
        .expect("write relative-explicit");

        // 4. Symlink inside `<wallpapers_root>/<slug>/` spoofing extension or escaping root.
        let spoof_dir = wallpapers_root.join("spoof-dir");
        fs::create_dir_all(&spoof_dir).expect("mkdir spoof-dir");
        symlink(&secret_txt, spoof_dir.join("01-spoof.png")).expect("symlink 01-spoof.png");
        let outside_png = dir.path().join("outside.png");
        fs::write(&outside_png, b"outside-image").expect("write outside.png");
        symlink(&outside_png, spoof_dir.join("02-escape.png")).expect("symlink 02-escape.png");
        fs::write(
            user_themes.join("spoof-dir.toml"),
            "[surface]\naccent = \"#445566\"\n",
        )
        .expect("write spoof-dir");

        // 5. Duplicate normalized user theme files (`sunset-glow.toml` + `sunset_glow.toml`).
        let dup_hyphen = user_themes.join("sunset-glow.toml");
        let dup_underscore = user_themes.join("sunset_glow.toml");
        fs::write(&dup_hyphen, "[surface]\naccent = \"#ff9944\"\n").expect("write hyphen");
        fs::write(&dup_underscore, "[surface]\naccent = \"#ffaa55\"\n").expect("write underscore");

        let hub = crate::ServiceHub::with_paths(paths);
        let entries = hub.list_theme_entries();

        // Internal symlink is NOT deletable and is rejected by `remove_user_theme`.
        let alias_entry = entries
            .iter()
            .find(|e| e.slug == "alias-theme")
            .expect("alias-theme entry");
        assert!(!alias_entry.deletable);
        assert!(hub.remove_user_theme("alias-theme").is_err());
        assert!(alias_theme.symlink_metadata().is_ok());
        assert!(real_theme.exists());

        // `...toml` (`slug == ".."`) cannot traverse into parent wallpaper dir and is not deletable.
        if let Some(dotdot) = entries.iter().find(|e| e.slug == "..") {
            assert!(!dotdot.deletable);
            assert_eq!(dotdot.background_count, 0);
            assert!(dotdot.preview_path.is_none());
            assert!(dotdot.preview_file_size.is_none());
        }

        // Spoofed/relative explicit wallpapers and escaping themed-dir symlinks are all ignored.
        for slug in ["spoof-explicit", "relative-explicit", "spoof-dir"] {
            let entry = entries
                .iter()
                .find(|e| e.slug == slug)
                .expect("spoof test entry");
            assert_eq!(
                entry.background_count, 0,
                "expected 0 wallpapers for {slug}"
            );
            assert!(
                entry.preview_path.is_none(),
                "expected no preview_path for {slug}"
            );
            assert!(
                entry.preview_file_size.is_none(),
                "expected no preview_file_size for {slug}"
            );
        }

        // Slug validation rejects leading underscore and embedded/leading control characters.
        assert!(validate_theme_slug("_leading").is_err());
        assert!(validate_theme_slug("\nfoo\r").is_err());
        assert!(hub.preview_theme_preset(Some("_leading")).is_err());
        assert!(hub.preview_theme_preset(Some("\nfoo\r")).is_err());

        // Removing a duplicate normalized user theme removes ALL matching `.toml` files cleanly.
        hub.remove_user_theme("sunset-glow")
            .expect("remove duplicate normalized user theme");
        assert!(!dup_hyphen.exists());
        assert!(!dup_underscore.exists());
        assert!(
            !hub.list_theme_entries()
                .iter()
                .any(|e| e.slug == "sunset-glow")
        );
        assert!(!hub.available_themes().contains(&"sunset-glow".to_owned()));
    }

    #[test]
    fn launcher_theme_palettes_include_dark_light_and_custom_themes_and_reload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = crate::ServicePaths::in_dir(dir.path());
        let user_themes = dir.path().join("config/themes");
        fs::create_dir_all(&user_themes).expect("mkdir user themes");

        let custom_file = user_themes.join("my-sunset.toml");
        fs::write(
            &custom_file,
            r##"
name = "My Sunset"
is_light = false

[surface]
base = "#1c1418"
elevated = "#2f2229"
accent = "#e87a5d"

[text]
strong = "#f5e6d3"
danger = "#e05a6d"
warning = "#f2c14e"
success = "#7bc47f"
"##,
        )
        .expect("write custom theme");

        let hub = crate::ServiceHub::with_paths(paths);
        let snap = hub.snapshot();

        // Dark bundled preset.
        let tokyo = snap
            .launcher
            .theme_palettes
            .get("tokyo-night")
            .expect("tokyo-night palette in launcher snapshot");
        assert_full_palette(tokyo);
        assert_eq!(tokyo.background, "#1a1b26");
        assert_eq!(tokyo.accent, "#7aa2f7");
        assert_eq!(tokyo.foreground, "#c0caf5");

        // Light bundled preset.
        let light = snap
            .launcher
            .theme_palettes
            .get("kylver-light")
            .expect("kylver-light palette in launcher snapshot");
        assert_full_palette(light);
        let light_tokens = preset_by_name("kylver-light").expect("kylver-light preset");
        assert_eq!(light.background, light_tokens.surface.base.to_hex_rgb());
        assert_eq!(light.foreground, light_tokens.text.strong.to_hex_rgb());
        assert_eq!(light.accent, light_tokens.surface.accent.to_hex_rgb());

        // Custom user theme.
        let custom = snap
            .launcher
            .theme_palettes
            .get("my-sunset")
            .expect("my-sunset palette in launcher snapshot");
        assert_full_palette(custom);
        assert_eq!(custom.background, "#1c1418");
        assert_eq!(custom.lighter_background, "#2f2229");
        assert_eq!(custom.foreground, "#f5e6d3");
        assert_eq!(custom.accent, "#e87a5d");
        assert_eq!(custom.red, "#e05a6d");
        assert_eq!(custom.yellow, "#f2c14e");
        assert_eq!(custom.green, "#7bc47f");

        // Updating custom theme on disk and calling reload_theme refreshes launcher theme_palettes.
        fs::write(
            &custom_file,
            r##"
name = "My Sunset"
is_light = false

[surface]
base = "#241920"
elevated = "#382832"
accent = "#ff8c69"

[text]
strong = "#fff2e0"
"##,
        )
        .expect("update custom theme");

        let _ = hub.reload_theme();
        let reloaded = hub.snapshot();
        let updated_custom = reloaded
            .launcher
            .theme_palettes
            .get("my-sunset")
            .expect("updated my-sunset palette");
        assert_eq!(updated_custom.background, "#241920");
        assert_eq!(updated_custom.accent, "#ff8c69");
        assert_eq!(updated_custom.foreground, "#fff2e0");
    }

    #[test]
    fn reload_theme_does_not_notify_theme_slice_when_theme_is_unchanged() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().expect("tempdir");
        let cfg_dir = dir.path().join("config");
        fs::create_dir_all(&cfg_dir).expect("mkdir config");
        fs::write(cfg_dir.join("theme.toml"), "preset = \"nord\"\n").expect("write theme.toml");

        let paths = crate::ServicePaths::in_dir(dir.path());
        let hub = crate::ServiceHub::with_paths(paths);

        let theme_events = Arc::new(AtomicUsize::new(0));
        let theme_events_cb = Arc::clone(&theme_events);
        hub.subscribe_slices(&[crate::ServiceSlice::Theme], move |_| {
            theme_events_cb.fetch_add(1, Ordering::AcqRel);
        });

        // Reloading with identical disk state must not broadcast Theme slice changes.
        let _ = hub.reload_theme();
        assert_eq!(
            theme_events.load(Ordering::Acquire),
            0,
            "unchanged reload_theme must not notify Theme subscribers"
        );

        // Changing the active preset on disk must broadcast once.
        fs::write(cfg_dir.join("theme.toml"), "preset = \"tokyo-night\"\n")
            .expect("update theme.toml");
        let _ = hub.reload_theme();
        assert_eq!(
            theme_events.load(Ordering::Acquire),
            1,
            "changed reload_theme must notify Theme subscribers"
        );
    }
}
