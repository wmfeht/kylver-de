// SPDX-License-Identifier: MIT

//! Native Kylver TOML theme service backed by [`kylver_tokens::ThemeStore`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kylver_tokens::Rgba;
use serde::{Deserialize, Serialize};

pub use kylver_tokens::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, OutputWallpaperEntry,
    SUPPORTED_WALLPAPER_EXTENSIONS, SYSTEM_THEME_PATH, SYSTEM_THEMES_DIR, SYSTEM_WALLPAPERS_DIR,
    SemanticTokens, ThemeCatalogInfo, ThemeOverride, ThemeSnapshot, ThemeStore,
    ThemeWallpaperSelection, WallpaperEntry, WallpaperFit, WallpaperImage, WallpaperMode,
    WallpaperState, available_theme_catalog_in_dirs, available_theme_names_in_dirs,
    bundled_preset_names, bundled_presets, default_themes_dirs, default_wallpaper_dirs,
    discover_wallpapers_in_dirs, is_supported_wallpaper_path, normalize_theme_slug,
    pictures_wallpapers_dir, preset_by_name, resolve_theme_default, resolve_theme_in_dirs,
    themes_dirs_for_paths, user_theme_path, user_themes_dir, user_wallpaper_state_path,
    user_wallpapers_dir,
};

use crate::ServiceError;
use crate::thumbnails::{ThumbnailManager, read_image_dimensions};

mod catalog;
mod outputs;
mod portal;
mod removal;
mod wallpapers;

pub use outputs::{WallpaperOutputTarget, WallpaperOutputsInfo, resolve_wallpaper_outputs};

pub use portal::{
    choose_wallpaper_image_via_portal, decode_file_uri, file_chooser_available, has_session_bus_env,
};
pub(crate) use wallpapers::discover_wallpaper_paths;
pub use wallpapers::{import_wallpaper_to_dir, is_system_wallpaper_dir};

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
    let invalid_start = trimmed.is_empty() || trimmed.starts_with(['.', '-', '_']);
    if invalid_start || contains_path_syntax(trimmed) {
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

fn contains_path_syntax(slug: &str) -> bool {
    slug.contains(['/', '\\', '\0']) || slug.contains("..")
}

fn validate_wallpaper_file(path: &str) -> Result<String, ServiceError> {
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
    Ok(canonical.to_string_lossy().into_owned())
}

fn apply_service_wallpaper_write(
    entry: &mut ThemeWallpaperSelection,
    (is_all, target, effective_mode): (bool, Option<&str>, WallpaperMode),
    canon_str: &str,
    fit: Option<WallpaperFit>,
    mode: Option<WallpaperMode>,
) {
    if let Some(m) = mode {
        entry.mode = m;
    }
    match (is_all, target, effective_mode) {
        (true, _, WallpaperMode::Span) => {
            entry.path = canon_str.to_owned();
            entry.fit = fit.unwrap_or(entry.fit);
            let span_fit = fit
                .or_else(|| entry.span.as_ref().map(|s| s.fit))
                .unwrap_or(entry.fit);
            entry.span = Some(WallpaperImage {
                path: canon_str.to_owned(),
                fit: span_fit,
            });
        }
        (true, _, _) | (false, None, WallpaperMode::Same | WallpaperMode::PerMonitor) => {
            entry.path = canon_str.to_owned();
            entry.fit = fit.unwrap_or(entry.fit);
        }
        (false, None, WallpaperMode::Span) => {
            let span_fit = fit
                .or_else(|| entry.span.as_ref().map(|s| s.fit))
                .unwrap_or(entry.fit);
            entry.span = Some(WallpaperImage {
                path: canon_str.to_owned(),
                fit: span_fit,
            });
        }
        (false, Some(name), _) => {
            let selector = kylver_tokens::MonitorSelector::by_connector(name);
            let out_fit = fit
                .or_else(|| {
                    entry
                        .outputs
                        .iter()
                        .find(|e| e.monitor == selector)
                        .map(|e| e.fit)
                })
                .unwrap_or(entry.fit);
            entry.set_output(selector, canon_str.to_owned(), out_fit);
        }
    }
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
    #[serde(default)]
    pub is_hdr: bool,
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
                let wallpaper_config = self
                    .store
                    .wallpaper_state()
                    .get(&resolved_slug)
                    .cloned()
                    .unwrap_or_default();
                let preview = ThemeSnapshot {
                    tokens,
                    revision,
                    active_preset: resolved_slug,
                    wallpaper_config,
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
                is_hdr: entry.is_hdr,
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
        self.set_wallpaper_targeted(path, fit, None, None)
    }

    pub fn set_wallpaper_mode(&self, mode: WallpaperMode) -> Result<ThemeSnapshot, ServiceError> {
        let active_preset = self.store.snapshot().active_preset.clone();
        if self.store.wallpaper_state_path().is_some() {
            self.store
                .persist_user_wallpaper_mode(&active_preset, mode)
                .map_err(|err| {
                    ServiceError::Config(format!("failed to persist wallpaper mode: {err}"))
                })?;
        }
        let next = (*self.store.reload()).clone();
        Ok(self.finish_committed_update(next))
    }

    pub fn set_wallpaper_targeted(
        &self,
        path: &str,
        fit: Option<WallpaperFit>,
        output: Option<&str>,
        mode: Option<WallpaperMode>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let canon_str = validate_wallpaper_file(path)?;
        let snap = self.store.snapshot();
        let active_preset = snap.active_preset.clone();
        let effective_mode = mode.unwrap_or(snap.wallpaper_config.mode);
        let target = output.map(str::trim).filter(|s| !s.is_empty());
        let is_all = target.is_some_and(|s| s.eq_ignore_ascii_case("all"));
        if !is_all && target.is_some() && effective_mode == WallpaperMode::Span {
            return Err(ServiceError::Config(
                "cannot combine output target with span mode (use \"all\" or omit output)"
                    .to_owned(),
            ));
        }

        if self.store.wallpaper_state_path().is_some() {
            let clear_theme_toml = is_all
                || (target.is_none()
                    && matches!(
                        effective_mode,
                        WallpaperMode::Same | WallpaperMode::PerMonitor
                    ));
            self.store
                .persist_user_wallpaper_update(&active_preset, clear_theme_toml, |entry| {
                    apply_service_wallpaper_write(
                        entry,
                        (is_all, target, effective_mode),
                        &canon_str,
                        fit,
                        mode,
                    );
                })
                .map_err(|err| {
                    ServiceError::Config(format!("failed to persist wallpaper selection: {err}"))
                })?;
            let next = (*self.store.reload()).clone();
            return Ok(self.finish_committed_update(next));
        }
        let next = (*self.store.apply_override(&ThemeOverride {
            wallpaper: Some(canon_str),
            wallpaper_fit: fit,
            ..ThemeOverride::default()
        }))
        .clone();
        Ok(self.finish_committed_update(next))
    }

    pub fn clear_wallpaper_targeted(
        &self,
        output: Option<&str>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let snap = self.store.snapshot();
        let active_preset = snap.active_preset.clone();
        let current_mode = snap.wallpaper_config.mode;
        let target = output.map(str::trim).filter(|s| !s.is_empty());
        let is_all = target.is_some_and(|s| s.eq_ignore_ascii_case("all"));
        if self.store.wallpaper_state_path().is_some() {
            let res = match (is_all, target, current_mode) {
                (true, _, _) | (false, None, WallpaperMode::Same | WallpaperMode::PerMonitor) => {
                    self.store
                        .persist_user_wallpaper(&active_preset, None, None)
                }
                (false, None, WallpaperMode::Span) => {
                    self.store
                        .persist_user_span_wallpaper(&active_preset, None, None)
                }
                (false, Some(name), _) => self.store.persist_user_output_wallpaper(
                    &active_preset,
                    kylver_tokens::MonitorSelector::by_connector(name),
                    None,
                    None,
                ),
            };
            res.map_err(|err| ServiceError::Config(format!("failed to clear wallpaper: {err}")))?;
        }
        let next = (*self.store.reload()).clone();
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

#[cfg(test)]
mod tests;
