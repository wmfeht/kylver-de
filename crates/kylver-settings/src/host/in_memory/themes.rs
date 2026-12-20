// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost, ThemeCatalogEntry};
use kylver_tokens::{SemanticTokens, ThemeOverride, ThemeSnapshot, WallpaperFit};

pub(in crate::host) fn theme_snapshot(host: &InMemorySettingsHost) -> ThemeSnapshot {
    host.lock().theme_snapshot.clone()
}

pub(in crate::host) fn theme_catalog(host: &InMemorySettingsHost) -> Vec<ThemeCatalogEntry> {
    host.lock().catalog.clone()
}

pub(in crate::host) fn set_theme_preset(host: &InMemorySettingsHost, slug: &str) -> HostResult {
    let mut g = host.lock();
    let Some(entry) = g.catalog.iter().find(|e| e.slug == slug).cloned() else {
        return Err(format!("Unknown theme `{slug}`"));
    };
    g.theme_snapshot.tokens = entry.tokens;
    g.theme_snapshot.active_preset = entry.slug;
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn patch_theme(
    host: &InMemorySettingsHost,
    patch: &ThemeOverride,
) -> HostResult {
    let mut g = host.lock();
    let mut tokens = g.theme_snapshot.tokens.clone();
    if let Some(preset) = patch.apply_to(&mut tokens) {
        g.theme_snapshot.active_preset = preset;
    }
    g.theme_snapshot.tokens = tokens.normalized();
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn reset_theme_overrides(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    let active = g.theme_snapshot.active_preset.clone();
    if let Some(entry) = g.catalog.iter().find(|e| e.slug == active).cloned() {
        g.theme_snapshot.tokens = entry.tokens;
    } else {
        g.theme_snapshot.tokens = SemanticTokens::default();
    }
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn set_wallpaper_fit(
    host: &InMemorySettingsHost,
    fit: WallpaperFit,
) -> HostResult {
    let mut g = host.lock();
    g.theme_snapshot.tokens.wallpaper_fit = fit;
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn clear_wallpaper(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.theme_snapshot.tokens.wallpaper = None;
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn open_wallpaper_picker(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.wallpaper_picker_opened = g.wallpaper_picker_opened.saturating_add(1);
    Ok(())
}

impl super::InMemoryInner {
    pub(super) fn advance_theme_revision(&mut self) {
        self.theme_snapshot.revision = self.theme_snapshot.revision.saturating_add(1);
    }
}
