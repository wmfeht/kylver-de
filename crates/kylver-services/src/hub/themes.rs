// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{ServiceHub, ServiceHubInner, ServiceSlice, ShellDecorationSnapshot, ShellSnapshot};
use crate::{
    ServiceError, ThemeCatalogEntry, ThemeCurrentInfo, ThemePaletteSummary, ThemeSnapshot,
    ThumbnailReady, WallpaperCatalogEntry, WallpaperFit, is_system_wallpaper_dir, launcher,
};

use super::decorations::decoration_content_changed;

impl ShellSnapshot {
    pub(super) fn next_theme(&self, base: ThemeSnapshot) -> ThemeSnapshot {
        let mut next = self.config.shell_theme(base);
        next.revision = next.revision.max(self.theme.revision.saturating_add(1));
        next
    }
}

impl ServiceHubInner {
    fn lock_theme_mutations(&self) -> std::sync::MutexGuard<'_, ()> {
        self.theme_mutation_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn reload_theme(&self) -> ThemeSnapshot {
        self.reload_theme_with_changed().0
    }

    pub(super) fn reload_theme_with_changed(&self) -> (ThemeSnapshot, bool) {
        let _guard = self.lock_theme_mutations();
        // A committed change can match an active preview or be hidden by the shell tone.
        let previous = self.theme.committed_snapshot();
        let base = self.theme.reload();
        let committed_changed = previous.active_preset != base.active_preset
            || previous.tokens != base.tokens
            || previous.wallpaper_config != base.wallpaper_config;
        let (next, theme_changed) = self.publish_shell_theme(base, false);
        if theme_changed {
            self.icon_cache.invalidate();
            self.notifications.invalidate_icon_cache();
        }
        self.refresh_launcher_themes();
        if committed_changed {
            self.request_sync(false);
        }
        (next, theme_changed)
    }

    pub(super) fn reload_theme_from_watcher(&self) -> (ThemeSnapshot, bool) {
        let _guard = self.lock_theme_mutations();
        let (base, committed_changed) = self.theme.reload_for_watcher();
        let (next, theme_changed) = if committed_changed {
            let (published, changed) = self.publish_shell_theme(base, false);
            if changed {
                self.icon_cache.invalidate();
                self.notifications.invalidate_icon_cache();
            }
            self.request_sync(false);
            (published, changed)
        } else {
            (base, false)
        };
        self.refresh_launcher_themes();
        (next, theme_changed)
    }

    fn publish_shell_theme(&self, base: ThemeSnapshot, force: bool) -> (ThemeSnapshot, bool) {
        let decoration = self.resolve_decoration_for_theme(&base);
        let mut changed = false;
        let mut next = base;
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            next = snap.next_theme(next.clone());
            changed = force
                || snap.theme.tokens != next.tokens
                || snap.theme.active_preset != next.active_preset
                || snap.theme.wallpaper_config != next.wallpaper_config
                || decoration_content_changed(&snap.decoration, &decoration);
            if changed {
                snap.theme = next.clone();
                snap.decoration = decoration;
            } else {
                next.revision = snap.theme.revision;
            }
            changed
        });
        (next, changed)
    }

    fn refresh_launcher_themes(&self) {
        let theme_entries = self.theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            let mut next_tree = launcher::build_kylver_menu_tree(&snap.launcher.apps, &theme_names);
            launcher::apply_app_overrides_to_menu_tree(
                &mut next_tree,
                &snap.launcher.apps,
                &snap.launcher.pins,
                &snap.launcher.app_overrides,
            );
            if snap.launcher.theme_palettes != theme_palettes
                || snap.launcher.menu_tree != next_tree
            {
                let launcher = Arc::make_mut(&mut snap.launcher);
                launcher.theme_palettes = theme_palettes;
                launcher.menu_tree = next_tree;
                true
            } else {
                false
            }
        });
    }

    fn apply_theme(&self, next: ThemeSnapshot) -> ThemeSnapshot {
        self.icon_cache.invalidate();
        self.notifications.invalidate_icon_cache();
        let (next, _) = self.publish_shell_theme(next, true);
        self.request_sync(false);
        next
    }

    fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.lock_theme_mutations();
        let next = self.theme.preview_theme_preset(slug)?;
        Ok(self.publish_shell_theme(next, false).0)
    }

    fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        {
            let _guard = self.lock_theme_mutations();
            self.theme.remove_user_theme(slug)?;
            self.publish_shell_theme(self.theme.snapshot(), true);
        }
        self.refresh_launcher();
        Ok(())
    }

    pub(super) fn refresh_wallpaper_catalog(&self) -> bool {
        let next = crate::theme::discover_wallpaper_paths(self.theme.wallpaper_dirs());
        let changed = {
            let mut guard = self
                .wallpaper_catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard == next {
                false
            } else {
                *guard = next;
                true
            }
        };
        if changed {
            self.mutate_slice(ServiceSlice::Theme, |snap| {
                snap.theme.revision = snap.theme.revision.saturating_add(1);
                true
            });
        }
        changed
    }
}

impl ServiceHub {
    pub fn apply_theme_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.apply_toml(toml_payload)?;
        Ok(self.inner.apply_theme(next))
    }

    pub fn apply_compositor_theme_toml(
        &self,
        toml_payload: &str,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let (next, changed) = self.inner.theme.apply_compositor_toml(toml_payload)?;
        if changed {
            Ok(self.inner.apply_theme(next))
        } else {
            Ok(next)
        }
    }

    pub fn apply_theme_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.apply_preset(preset_name)?;
        Ok(self.inner.apply_theme(next))
    }

    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        self.inner.theme.available_themes()
    }

    #[must_use]
    pub fn available_theme_palettes(&self) -> Vec<(String, ThemePaletteSummary)> {
        self.inner.theme.available_theme_palettes()
    }

    #[must_use]
    pub fn list_theme_entries(&self) -> Vec<ThemeCatalogEntry> {
        self.inner
            .theme
            .list_theme_entries_with_thumbnails(Some(&self.inner.thumbnails))
    }

    #[must_use]
    pub fn current_theme_info(&self) -> ThemeCurrentInfo {
        self.inner.theme.current_theme_info()
    }

    pub fn preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.preview_theme_preset(slug)
    }

    #[must_use]
    pub fn preview_theme_slug(&self) -> Option<String> {
        self.inner.theme.preview_slug()
    }

    pub fn remove_user_theme(&self, slug: &str) -> Result<(), ServiceError> {
        self.inner.remove_user_theme(slug)
    }

    pub fn save_theme_patch(
        &self,
        patch: &kylver_tokens::ThemeOverride,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.save_theme_patch(patch)?;
        let published = self.inner.apply_theme(next);
        self.inner.refresh_launcher_themes();
        Ok(published)
    }

    pub fn save_window_styles(
        &self,
        styles: &kylver_tokens::WindowStylesOverride,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.save_window_styles(styles)?;
        let published = self.inner.apply_theme(next);
        self.inner.refresh_launcher_themes();
        Ok(published)
    }

    pub fn save_bar_background_color(
        &self,
        color: Option<&kylver_tokens::StyleColorRef>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.save_bar_background_color(color)?;
        let published = self.inner.apply_theme(next);
        self.inner.refresh_launcher_themes();
        Ok(published)
    }

    pub fn reset_theme_to_stock(&self, slug: &str) -> Result<ThemeSnapshot, ServiceError> {
        let published = {
            let _guard = self.inner.lock_theme_mutations();
            let next = self.inner.theme.reset_theme_to_stock(slug)?;
            let published = self.inner.apply_theme(next);
            self.inner.refresh_launcher_themes();
            published
        };
        let _ = self.inner.refresh_wallpaper_catalog();
        Ok(published)
    }

    pub fn clone_theme(
        &self,
        source_slug: &str,
        new_name: &str,
    ) -> Result<(String, ThemeSnapshot), ServiceError> {
        let (slug, published) = {
            let _guard = self.inner.lock_theme_mutations();
            let (slug, next) = self.inner.theme.clone_theme(source_slug, new_name)?;
            let published = self.inner.apply_theme(next);
            self.inner.refresh_launcher_themes();
            (slug, published)
        };
        let _ = self.inner.refresh_wallpaper_catalog();
        Ok((slug, published))
    }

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

    #[must_use]
    pub fn wallpaper_dirs(&self) -> Vec<PathBuf> {
        self.inner.theme.wallpaper_dirs().to_vec()
    }

    #[must_use]
    pub fn user_wallpaper_dirs(&self) -> Vec<PathBuf> {
        self.inner
            .theme
            .wallpaper_dirs()
            .iter()
            .filter(|dir| !is_system_wallpaper_dir(dir))
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn primary_wallpaper_dir(&self) -> Option<PathBuf> {
        self.inner
            .theme
            .wallpaper_dirs()
            .iter()
            .find(|dir| !is_system_wallpaper_dir(dir))
            .cloned()
    }

    pub fn import_wallpaper(&self, src: &Path) -> Result<PathBuf, ServiceError> {
        let dest = self.inner.theme.import_wallpaper(src)?;
        let _ = self.inner.refresh_wallpaper_catalog();
        Ok(dest)
    }

    pub fn refresh_wallpaper_catalog(&self) -> bool {
        self.inner.refresh_wallpaper_catalog()
    }

    #[must_use]
    pub fn current_wallpaper(&self) -> Option<String> {
        self.inner.theme.snapshot().tokens.wallpaper
    }

    pub fn set_wallpaper(
        &self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.set_wallpaper(path, fit)?;
        Ok(self.publish_theme(next))
    }

    pub fn wallpaper_mode(&self) -> kylver_tokens::WallpaperMode {
        self.inner.theme.snapshot().wallpaper_config.mode
    }

    #[must_use]
    pub fn wallpaper_outputs(&self) -> crate::WallpaperOutputsInfo {
        let snap = self.snapshot();
        crate::resolve_wallpaper_outputs(snap.compositor.outputs(), &snap.theme)
    }

    pub fn set_wallpaper_mode(
        &self,
        mode: kylver_tokens::WallpaperMode,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.set_wallpaper_mode(mode)?;
        Ok(self.publish_theme(next))
    }

    pub fn set_wallpaper_targeted(
        &self,
        path: &str,
        fit: Option<WallpaperFit>,
        output: Option<&str>,
        mode: Option<kylver_tokens::WallpaperMode>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self
            .inner
            .theme
            .set_wallpaper_targeted(path, fit, output, mode)?;
        Ok(self.publish_theme(next))
    }

    pub fn clear_wallpaper_targeted(
        &self,
        output: Option<&str>,
    ) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.clear_wallpaper_targeted(output)?;
        Ok(self.publish_theme(next))
    }

    pub fn cycle_wallpaper(&self, delta: isize) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.cycle_wallpaper(delta)?;
        Ok(self.publish_theme(next))
    }

    pub fn set_text_size(&self, px: f32) -> Result<ThemeSnapshot, ServiceError> {
        let _guard = self.inner.lock_theme_mutations();
        let next = self.inner.theme.set_text_size(px)?;
        Ok(self.publish_theme(next))
    }

    fn publish_theme(&self, next: ThemeSnapshot) -> ThemeSnapshot {
        let (next, _) = self.inner.publish_shell_theme(next, true);
        self.inner.request_sync(false);
        next
    }

    pub fn prefetch_wallpaper_thumbnails<I, F>(&self, paths: I, max_px: u32, on_ready: F)
    where
        I: IntoIterator<Item = PathBuf>,
        F: Fn(ThumbnailReady) + Send + Sync + 'static,
    {
        self.inner.thumbnails.prefetch(paths, max_px, on_ready);
    }

    pub fn reload_theme(&self) -> ThemeSnapshot {
        self.inner.reload_theme()
    }

    pub fn reload_decorations(&self) -> ShellDecorationSnapshot {
        self.inner.reload_decorations()
    }
}
