// SPDX-License-Identifier: MIT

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
mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
mod lifecycle_wallpapers;
mod outputs;
mod portal;
mod removal;
mod wallpapers;

pub use lifecycle::{slug_from_theme_name, validate_clone_theme_name};
pub use outputs::{WallpaperOutputTarget, WallpaperOutputsInfo, resolve_wallpaper_outputs};

pub use portal::{
    choose_wallpaper_image_via_portal, decode_file_uri, file_chooser_available, has_session_bus_env,
};
pub(crate) use wallpapers::discover_wallpaper_paths;
pub use wallpapers::{import_wallpaper_to_dir, is_system_wallpaper_dir};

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
            entry.cleared = false;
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
            entry.cleared = false;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePaletteSummary {
    pub background: String,
    pub dark_background: String,
    pub darker_background: String,
    pub lighter_background: String,
    pub foreground: String,
    pub accent: String,
    pub selection: String,
    pub muted: String,
    pub red: String,
    pub orange: String,
    pub yellow: String,
    pub green: String,
    pub cyan: String,
    pub blue: String,
    pub magenta: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeOwnership {
    #[default]
    Stock,
    Modified,
    Custom,
}

impl ThemeOwnership {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stock => "Stock",
            Self::Modified => "Modified",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeCatalogEntry {
    pub slug: String,
    pub name: String,
    pub dir: String,
    pub is_user: bool,
    pub is_stock: bool,
    #[serde(default)]
    pub ownership: ThemeOwnership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_stock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloned_from: Option<String>,
    pub deletable: bool,
    pub is_active: bool,
    pub is_light: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_file_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_path: Option<String>,
    pub background_count: usize,
    pub palette: ThemePaletteSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeCurrentInfo {
    pub slug: String,
    pub name: String,
    pub is_light: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperCatalogEntry {
    pub path: String,
    pub filename: String,
    pub label: String,
    pub theme_slug: String,
    pub is_user: bool,
    pub is_video: bool,
    #[serde(default)]
    pub is_hdr: bool,
    pub is_active: bool,
    pub thumbnail_path: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub file_size: Option<u64>,
}

#[derive(Debug)]
struct ThemePreviewState {
    active_preview: Option<ThemeSnapshot>,
    last_revision: u64,
    local_commit_recorded: bool,
}

impl ThemePreviewState {
    const fn new(initial_revision: u64) -> Self {
        Self {
            active_preview: None,
            last_revision: initial_revision,
            local_commit_recorded: false,
        }
    }

    fn next_revision(&mut self, store_revision: u64) -> u64 {
        let next = self.last_revision.max(store_revision).saturating_add(1);
        self.last_revision = next;
        next
    }
}

#[derive(Clone, Debug)]
pub struct ThemeService {
    store: ThemeStore,
    watched_paths: Vec<PathBuf>,
    preview_state: Arc<Mutex<ThemePreviewState>>,
}

impl ThemeService {
    fn from_store(store: ThemeStore, watched_paths: Vec<PathBuf>) -> Self {
        let initial_revision = store.revision();
        let service = Self {
            store,
            watched_paths,
            preview_state: Arc::new(Mutex::new(ThemePreviewState::new(initial_revision))),
        };
        service.log_layer_warnings();
        service
    }

    fn log_layer_warnings(&self) {
        for warning in self.store.load_warnings() {
            tracing::warn!(
                target: "kylver_services",
                path = %warning.path.display(),
                error = %warning.message,
                "theme.toml layer issue; keeping valid overrides"
            );
        }
    }

    #[must_use]
    pub fn from_store_direct(store: ThemeStore) -> Self {
        Self::from_store(store, Vec::new())
    }

    #[must_use]
    pub fn load_default() -> Self {
        let env = kylver_tokens::XdgEnv::from_env();
        let xdg_pictures = std::env::var_os("XDG_PICTURES_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::load_default_with_env_and_pictures(&env, xdg_pictures.as_deref())
    }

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

    fn finish_local_commit(&self, mut next: ThemeSnapshot) -> ThemeSnapshot {
        let mut guard = self
            .preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_preview = None;
        guard.local_commit_recorded = true;
        next.revision = guard.next_revision(next.revision);
        next
    }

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

    #[must_use]
    pub fn committed_snapshot(&self) -> ThemeSnapshot {
        (*self.store.snapshot()).clone()
    }

    #[must_use]
    pub fn preview_slug(&self) -> Option<String> {
        self.preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_preview
            .as_ref()
            .map(|snap| snap.active_preset.clone())
    }

    #[must_use]
    pub fn reload(&self) -> ThemeSnapshot {
        let next = (*self.store.reload()).clone();
        self.log_layer_warnings();
        self.finish_committed_update(next)
    }

    #[must_use]
    pub fn reload_for_watcher(&self) -> (ThemeSnapshot, bool) {
        let previous = self.committed_snapshot();
        let next = (*self.store.reload()).clone();
        self.log_layer_warnings();
        if !committed_snapshot_changed(&previous, &next) {
            return (self.snapshot(), false);
        }
        (self.finish_committed_update(next), true)
    }

    pub fn apply_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let ov = ThemeOverride::from_toml_str(toml_payload)?;
        let next = (*self.store.apply_override(&ov)).clone();
        Ok(self.finish_committed_update(next))
    }

    pub fn apply_compositor_toml(
        &self,
        toml_payload: &str,
    ) -> Result<(ThemeSnapshot, bool), ServiceError> {
        let ov = ThemeOverride::from_toml_str(toml_payload)?;
        let previous = self.committed_snapshot();
        let local_commit = self
            .preview_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_commit_recorded;
        if self.store.user_path().is_some_and(Path::is_file) {
            let disk = (*self.store.reload()).clone();
            self.log_layer_warnings();
            if committed_snapshot_changed(&previous, &disk) {
                return Ok((self.finish_committed_update(disk), true));
            }
            if committed_matches_override(&disk, &ov, self.store.themes_dirs()) || local_commit {
                return Ok((self.snapshot(), false));
            }
        } else if committed_matches_override(&previous, &ov, self.store.themes_dirs()) {
            return Ok((self.snapshot(), false));
        }
        let next = (*self.store.apply_override(&ov)).clone();
        Ok((self.finish_committed_update(next), true))
    }

    pub fn apply_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let Some((slug, _)) = self.store.resolve_theme(preset_name) else {
            return Err(ServiceError::Config(format!(
                "unknown theme preset `{preset_name}`"
            )));
        };
        if self.store.user_path().is_some() {
            match self.store.persist_active_theme_clean(&slug) {
                Ok(()) => {
                    let next = (*self.store.reload()).clone();
                    return Ok(self.finish_local_commit(next));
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
        Ok(self.finish_local_commit(next))
    }

    pub fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        match slug {
            Some(raw_slug) => {
                let valid = validate_theme_slug(raw_slug)?;
                let Some((resolved_slug, mut tokens)) = self.store.resolve_theme(valid) else {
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
                if let Some((path, fit)) = wallpaper_config.default_image() {
                    tokens.wallpaper = Some(path.to_owned());
                    tokens.wallpaper_fit = fit;
                }
                if self.store.wallpaper_dirs().iter().any(|dir| dir.is_dir()) {
                    match kylver_tokens::resolve_theme_wallpaper_fallback(
                        self.store.wallpaper_dirs(),
                        &resolved_slug,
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

    #[must_use]
    pub fn watched_paths(&self) -> &[PathBuf] {
        &self.watched_paths
    }

    #[must_use]
    pub fn themes_dirs(&self) -> &[PathBuf] {
        self.store.themes_dirs()
    }

    #[must_use]
    pub fn user_themes_dir(&self) -> Option<PathBuf> {
        self.store
            .user_path()
            .and_then(Path::parent)
            .map(|parent| parent.join("themes"))
    }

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
        Ok(self.finish_local_commit(next))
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
            return Ok(self.finish_local_commit(next));
        }
        let next = (*self.store.apply_override(&ThemeOverride {
            wallpaper: Some(canon_str),
            wallpaper_fit: fit,
            ..ThemeOverride::default()
        }))
        .clone();
        Ok(self.finish_local_commit(next))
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
        Ok(self.finish_local_commit(next))
    }

    pub fn set_text_size(&self, px: f32) -> Result<ThemeSnapshot, ServiceError> {
        if !px.is_finite() {
            return Err(ServiceError::Config(
                "text size must be a finite number".to_owned(),
            ));
        }
        let clamped = px.clamp(8.0, 28.0);
        let patch = ThemeOverride {
            typography: Some(kylver_tokens::TypeOverride {
                base_size: Some(clamped),
                ..kylver_tokens::TypeOverride::default()
            }),
            ..ThemeOverride::default()
        };
        if self.store.user_path().is_some() {
            match self.save_theme_patch(&patch) {
                Ok(next) => return Ok(next),
                Err(err) => {
                    tracing::warn!(
                        base_size = clamped,
                        error = %err,
                        "failed to persist typography.base_size; applying in memory"
                    );
                }
            }
        }
        let next = (*self.store.apply_override(&patch)).clone();
        Ok(self.finish_local_commit(next))
    }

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

    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        self.store.available_themes()
    }

    #[must_use]
    pub fn available_presets() -> &'static [&'static str] {
        bundled_preset_names()
    }
}

fn committed_snapshot_changed(previous: &ThemeSnapshot, next: &ThemeSnapshot) -> bool {
    previous.active_preset != next.active_preset
        || previous.tokens != next.tokens
        || previous.wallpaper_config != next.wallpaper_config
}

fn committed_matches_override(
    base: &ThemeSnapshot,
    ov: &ThemeOverride,
    themes_dirs: &[PathBuf],
) -> bool {
    let mut tokens = base.tokens.clone();
    let active_preset = ov
        .apply_to_with_dirs(&mut tokens, themes_dirs)
        .unwrap_or_else(|| base.active_preset.clone());
    tokens == base.tokens && active_preset == base.active_preset
}

#[cfg(test)]
mod tests;
