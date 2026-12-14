use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{ServiceHub, ServiceHubInner, ServiceSlice, ShellDecorationSnapshot};
use crate::{
    ServiceError, ThemeCatalogEntry, ThemeCurrentInfo, ThemePaletteSummary, ThemeSnapshot,
    ThumbnailReady, WallpaperCatalogEntry, WallpaperFit, launcher,
};

use super::decorations::decoration_content_changed;

impl ServiceHubInner {
    fn reload_theme(&self) -> ThemeSnapshot {
        self.reload_theme_with_changed().0
    }

    pub(super) fn reload_theme_with_changed(&self) -> (ThemeSnapshot, bool) {
        let next = self.theme.reload();
        let next_dec = self.resolve_decoration_for_theme(&next);
        let mut theme_changed = false;
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            let tokens_changed =
                snap.theme.tokens != next.tokens || snap.theme.active_preset != next.active_preset;
            let decoration_changed = decoration_content_changed(&snap.decoration, &next_dec);
            if tokens_changed || decoration_changed {
                snap.theme = next.clone();
                if decoration_changed {
                    snap.decoration = next_dec.clone();
                }
                theme_changed = true;
                true
            } else {
                false
            }
        });
        if theme_changed {
            self.icon_cache.invalidate();
            self.notifications.invalidate_icon_cache();
        }
        self.refresh_launcher_themes();
        if theme_changed {
            self.request_sync(false);
        }
        (next, theme_changed)
    }

    fn refresh_launcher_themes(&self) {
        let theme_entries = self.theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            let next_tree = launcher::build_kylver_menu_tree(&snap.launcher.apps, &theme_names);
            if snap.launcher.theme_palettes != theme_palettes
                || snap.launcher.menu_tree != next_tree
            {
                snap.launcher.theme_palettes = theme_palettes;
                snap.launcher.menu_tree = next_tree;
                true
            } else {
                false
            }
        });
    }

    fn apply_theme(&self, next: ThemeSnapshot) -> ThemeSnapshot {
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.icon_cache.invalidate();
        self.notifications.invalidate_icon_cache();
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            snap.decoration = next_dec.clone();
            true
        });
        self.request_sync(false);
        next
    }

    fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.theme.preview_theme_preset(slug)?;
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            let dec_changed = decoration_content_changed(&snap.decoration, &next_dec);
            if snap.theme != next || dec_changed {
                snap.theme = next.clone();
                if dec_changed {
                    snap.decoration = next_dec.clone();
                }
                true
            } else {
                false
            }
        });
        Ok(next)
    }

    fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        self.theme.remove_user_theme(slug)?;
        let next = self.theme.snapshot();
        let next_dec = self.resolve_decoration_for_theme(&next);
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            snap.decoration = next_dec.clone();
            true
        });
        self.refresh_launcher();
        Ok(())
    }
}

impl ServiceHub {
    /// Parses and applies a TOML theme payload (e.g. pushed by `kylver_shell_v1.theme_changed`),
    /// invalidates the XDG icon cache, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Token`] if `toml_payload` is malformed.
    pub fn apply_theme_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.apply_toml(toml_payload)?;
        Ok(self.inner.apply_theme(next))
    }

    /// Switches the active theme to a named bundled preset (e.g. `"tokyo-night"`), invalidates
    /// the XDG icon cache, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `preset_name` is not a recognized preset.
    pub fn apply_theme_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.apply_preset(preset_name)?;
        Ok(self.inner.apply_theme(next))
    }

    /// Returns all available theme slugs (built-in presets plus custom `.toml` themes in
    /// configured `themes/` directories).
    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        self.inner.theme.available_themes()
    }

    /// Returns all available themes (bundled presets, system themes, and custom user themes)
    /// paired with their derived 15-color [`ThemePaletteSummary`].
    #[must_use]
    pub fn available_theme_palettes(&self) -> Vec<(String, ThemePaletteSummary)> {
        self.inner.theme.available_theme_palettes()
    }

    /// Lists all available themes enriched with 15-color [`ThemePaletteSummary`] palettes,
    /// ownership/deletable flags, active status, theme-matched wallpapers, and cached thumbnails.
    #[must_use]
    pub fn list_theme_entries(&self) -> Vec<ThemeCatalogEntry> {
        self.inner
            .theme
            .list_theme_entries_with_thumbnails(Some(&self.inner.thumbnails))
    }

    /// Returns metadata describing the currently active persisted theme (independent of any
    /// transient live preview).
    #[must_use]
    pub fn current_theme_info(&self) -> ThemeCurrentInfo {
        self.inner.theme.current_theme_info()
    }

    /// Applies (`Some(slug)`) or clears (`None`) a live transient in-memory theme preview and
    /// wakes [`ServiceSlice::Theme`] subscribers without writing `theme.toml` to disk.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `slug` fails slug validation, or
    /// [`ServiceError::Config`] if `slug` does not match any known theme.
    pub fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.preview_theme_preset(slug)
    }

    /// Returns the canonical slug of the theme currently under transient preview, or `None` when
    /// no preview is active.
    #[must_use]
    pub fn preview_theme_slug(&self) -> Option<String> {
        self.inner.theme.preview_slug()
    }

    /// Safely deletes an inactive user-created `.toml` theme file strictly inside the configured
    /// user `themes/` directory, wakes [`ServiceSlice::Theme`] subscribers, and refreshes launcher
    /// theme entries.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] for invalid/traversal slugs or symlink/containment
    /// violations, [`ServiceError::Config`] for stock, active, previewed, or missing themes, or
    /// [`ServiceError::Io`] on removal failure.
    pub fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        self.inner.remove_user_theme(slug)
    }

    /// Lists discovered Kylver wallpapers for `theme_override` (or the active theme) plus global
    /// wallpaper folders, enriched with cached thumbnails and image dimensions.
    #[must_use]
    pub fn list_wallpapers(
        &self,
        theme_override: Option<&str>,
        include_all_themes: bool,
    ) -> Vec<WallpaperCatalogEntry> {
        self.inner
            .theme
            .list_wallpapers(theme_override, include_all_themes, &self.inner.thumbnails)
    }

    /// Returns the currently active wallpaper path, if any.
    #[must_use]
    pub fn current_wallpaper(&self) -> Option<String> {
        self.inner.theme.snapshot().tokens.wallpaper
    }

    /// Sets the active theme's wallpaper, persists it to `wallpapers.toml`, and wakes
    /// [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `path` is missing or an unsupported format.
    pub fn set_wallpaper(
        &self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.set_wallpaper(path, fit)?;
        Ok(self.publish_theme(next))
    }

    /// Cycles forward (`delta > 0`) or backward (`delta < 0`) through discovered wallpapers for
    /// the active theme and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if no wallpapers exist in the configured directories.
    pub fn cycle_wallpaper(&self, delta: isize) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.cycle_wallpaper(delta)?;
        Ok(self.publish_theme(next))
    }

    /// Updates the session typography base font size in pixels (`8.0..=28.0`), persists it to
    /// `theme.toml`, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `px` is non-finite.
    pub fn set_text_size(&self, px: f32) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.inner.theme.set_text_size(px)?;
        Ok(self.publish_theme(next))
    }

    fn publish_theme(&self, next: ThemeSnapshot) -> ThemeSnapshot {
        self.inner.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        self.inner.request_sync(false);
        next
    }

    /// Enqueues wallpaper thumbnail generation onto the bounded background [`crate::ThumbnailManager`]
    /// pool, invoking `on_ready` as each thumbnail finishes writing to disk.
    pub fn prefetch_wallpaper_thumbnails<I, F>(&self, paths: I, max_px: u32, on_ready: F)
    where
        I: IntoIterator<Item = PathBuf>,
        F: Fn(ThumbnailReady) + Send + Sync + 'static,
    {
        self.inner.thumbnails.prefetch(paths, max_px, on_ready);
    }

    /// Reloads the layered system and user `theme.toml` files from disk, invalidates the XDG icon
    /// cache, synchronizes the active window decoration pack, and wakes [`ServiceSlice::Theme`]
    /// subscribers.
    pub fn reload_theme(&self) -> ThemeSnapshot {
        self.inner.reload_theme()
    }

    /// Rescans and reloads `.luau` window decoration packs from configured search directories,
    /// waking [`ServiceSlice::Theme`] subscribers if the resolved active spec changed.
    pub fn reload_decorations(&self) -> ShellDecorationSnapshot {
        self.inner.reload_decorations()
    }
}
