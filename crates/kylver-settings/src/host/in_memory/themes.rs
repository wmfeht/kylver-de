// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost, ThemeCatalogEntry};
use kylver_services::{ThemeOwnership, validate_clone_theme_name};
use kylver_tokens::{
    MonitorSelector, SemanticTokens, StyleColorRef, ThemeOverride, ThemeSnapshot, WallpaperFit,
    WallpaperMode, WindowStylesOverride, normalize_theme_slug,
};
use std::path::PathBuf;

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
    g.refresh_sync_tone_from_appearance();
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn patch_theme(
    host: &InMemorySettingsHost,
    patch: &ThemeOverride,
) -> HostResult {
    let mut g = host.lock();
    let mut tokens = g.theme_snapshot.tokens.clone();
    if let Some(preset) = patch.apply_to(&mut tokens)
        && g.theme_snapshot.active_preset != preset
    {
        g.theme_snapshot.active_preset = preset;
        g.refresh_sync_tone_from_appearance();
    }
    let next = tokens.normalized();
    if next == g.theme_snapshot.tokens {
        return Ok(());
    }
    commit_in_memory_theme_edit(&mut g, next);
    Ok(())
}

pub(in crate::host) fn save_window_styles(
    host: &InMemorySettingsHost,
    styles: &WindowStylesOverride,
) -> HostResult {
    let mut g = host.lock();
    let mut tokens = g.theme_snapshot.tokens.clone();
    let mut normalized = styles.clone().normalized();
    normalized.prune_matching_defaults(&tokens.window_styles.defaults);
    tokens.window_styles.overrides = normalized;
    let next = tokens.normalized();
    if next == g.theme_snapshot.tokens {
        return Ok(());
    }
    commit_in_memory_theme_edit(&mut g, next);
    Ok(())
}

pub(in crate::host) fn save_bar_background_color(
    host: &InMemorySettingsHost,
    color: Option<&StyleColorRef>,
) -> HostResult {
    let mut g = host.lock();
    let mut tokens = g.theme_snapshot.tokens.clone();
    tokens.bar_background_color = color
        .cloned()
        .map(StyleColorRef::normalized)
        .filter(|c| c.token_name().is_none_or(|t| !t.is_empty()));
    let next = tokens.normalized();
    if next == g.theme_snapshot.tokens {
        return Ok(());
    }
    commit_in_memory_theme_edit(&mut g, next);
    Ok(())
}

pub(super) fn commit_in_memory_theme_edit(g: &mut super::InMemoryInner, mut next: SemanticTokens) {
    let active = g.theme_snapshot.active_preset.clone();
    if let Some(entry) = g.catalog.iter_mut().find(|e| e.slug == active) {
        if entry.ownership == ThemeOwnership::Stock {
            entry.ownership = ThemeOwnership::Modified;
            entry.is_custom = true;
            entry.origin_stock = Some(active.clone());
            entry.path = Some(PathBuf::from(format!(
                "/virtual/config/kylver/themes/{active}.toml"
            )));
            next.origin_stock = Some(active.clone());
        }
        entry.tokens = next.clone();
    }
    g.theme_snapshot.tokens = next;
    g.advance_theme_revision();
}

pub(in crate::host) fn reset_theme_overrides(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    let active = g.theme_snapshot.active_preset.clone();
    if let Some(stock) = g.stock_tokens.get(&active).cloned() {
        if let Some(entry) = g.catalog.iter_mut().find(|e| e.slug == active)
            && entry.ownership == ThemeOwnership::Modified
        {
            entry.ownership = ThemeOwnership::Stock;
            entry.is_custom = false;
            entry.origin_stock = None;
            entry.path = None;
            entry.tokens = stock.clone();
        }
        g.theme_snapshot.tokens = stock;
    } else if let Some(entry) = g.catalog.iter().find(|e| e.slug == active).cloned() {
        g.theme_snapshot.tokens = entry.tokens;
    } else {
        g.theme_snapshot.tokens = SemanticTokens::default();
    }
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn reset_theme_to_stock(host: &InMemorySettingsHost, slug: &str) -> HostResult {
    let mut g = host.lock();
    let norm = normalize_theme_slug(slug);
    let is_stock_available = g
        .catalog
        .iter()
        .find(|e| e.slug == norm)
        .is_some_and(|e| e.stock_available);
    if !is_stock_available {
        return Err(format!(
            "Stock theme `{norm}` is no longer available; keeping your configuration intact."
        ));
    }
    let Some(stock_tokens) = g.stock_tokens.get(&norm).cloned() else {
        return Err(format!(
            "Stock theme `{norm}` is no longer available; keeping your configuration intact."
        ));
    };
    let Some(entry) = g.catalog.iter_mut().find(|e| e.slug == norm) else {
        return Err(format!("Theme `{norm}` not found."));
    };
    if entry.ownership != ThemeOwnership::Modified {
        return Err(format!("Theme `{norm}` has no user copy to reset."));
    }
    entry.ownership = ThemeOwnership::Stock;
    entry.is_custom = false;
    entry.origin_stock = None;
    entry.path = None;
    entry.tokens = stock_tokens.clone();
    if g.theme_snapshot.active_preset == norm {
        g.theme_snapshot.tokens = stock_tokens;
    }
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn clone_theme(
    host: &InMemorySettingsHost,
    source_slug: &str,
    new_name: &str,
) -> Result<String, String> {
    let mut g = host.lock();
    let source_norm = normalize_theme_slug(source_slug);
    let existing: Vec<String> = g.catalog.iter().map(|e| e.slug.clone()).collect();
    let target_slug = validate_clone_theme_name(new_name, existing.iter().map(String::as_str))?;

    let (source_name, source_tokens) = if g.theme_snapshot.active_preset == source_norm {
        let name = g
            .catalog
            .iter()
            .find(|e| e.slug == source_norm)
            .map_or_else(|| source_norm.clone(), |e| e.name.clone());
        (name, g.theme_snapshot.tokens.clone())
    } else if let Some(entry) = g.catalog.iter().find(|e| e.slug == source_norm) {
        (entry.name.clone(), entry.tokens.clone())
    } else {
        return Err(format!("Unknown theme `{source_norm}`"));
    };

    let mut cloned = source_tokens;
    cloned.name = new_name.trim().to_owned();
    cloned.origin_stock = None;
    cloned.cloned_from = Some(source_name.clone());

    let new_entry = ThemeCatalogEntry {
        slug: target_slug.clone(),
        name: new_name.trim().to_owned(),
        is_light: cloned.is_light,
        is_custom: true,
        ownership: ThemeOwnership::Custom,
        origin_stock: None,
        cloned_from: Some(source_name),
        stock_available: false,
        path: Some(PathBuf::from(format!(
            "/virtual/config/kylver/themes/{target_slug}.toml"
        ))),
        tokens: cloned.clone(),
    };
    g.catalog.insert(0, new_entry);
    g.theme_snapshot.active_preset = target_slug.clone();
    g.theme_snapshot.tokens = cloned;
    g.refresh_sync_tone_from_appearance();
    g.advance_theme_revision();
    Ok(target_slug)
}

pub(in crate::host) fn set_wallpaper_fit(
    host: &InMemorySettingsHost,
    mode: WallpaperMode,
    target_output: Option<&str>,
    fit: WallpaperFit,
) -> HostResult {
    let mut g = host.lock();
    let target = target_output
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    match (mode, target) {
        (WallpaperMode::Span, _) => {
            if let Some(span) = &mut g.theme_snapshot.wallpaper_config.span
                && !span.path.trim().is_empty()
            {
                span.fit = fit;
            } else {
                g.theme_snapshot.tokens.wallpaper_fit = fit;
                g.theme_snapshot.wallpaper_config.fit = fit;
            }
        }
        (WallpaperMode::PerMonitor, Some(output)) => {
            set_in_memory_output_fit(&mut g, output, fit)?;
        }
        _ => {
            g.theme_snapshot.tokens.wallpaper_fit = fit;
            g.theme_snapshot.wallpaper_config.fit = fit;
            g.sync_fallback_output_summaries();
        }
    }
    g.advance_theme_revision();
    Ok(())
}

fn set_in_memory_output_fit(
    g: &mut super::InMemoryInner,
    output: &str,
    fit: WallpaperFit,
) -> HostResult {
    let sel = MonitorSelector::by_connector(output);
    let path = if let Some(out) = g
        .theme_snapshot
        .wallpaper_config
        .outputs
        .iter_mut()
        .find(|e| {
            !e.path.trim().is_empty()
                && (e.monitor == sel || e.monitor.id.as_deref() == Some(output))
        }) {
        out.fit = fit;
        out.path.clone()
    } else if let Some(shared) = g
        .theme_snapshot
        .wallpaper_config
        .default_image()
        .map(|(p, _)| p.to_owned())
        .or_else(|| g.theme_snapshot.tokens.wallpaper.clone())
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
    {
        g.theme_snapshot
            .wallpaper_config
            .set_output(sel, shared.clone(), fit);
        shared
    } else {
        return Err(format!(
            "No wallpaper image is set to customize for {output}"
        ));
    };
    g.set_output_summary_wallpaper(output, Some(path), fit, "override");
    Ok(())
}

pub(in crate::host) fn set_wallpaper_mode(
    host: &InMemorySettingsHost,
    mode: WallpaperMode,
) -> HostResult {
    let mut g = host.lock();
    g.theme_snapshot.wallpaper_config.mode = mode;
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn clear_wallpaper(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    if g.theme_snapshot.wallpaper_config.mode == WallpaperMode::Span {
        g.theme_snapshot.wallpaper_config.span = None;
    } else {
        g.theme_snapshot.tokens.wallpaper = None;
        g.theme_snapshot.wallpaper_config.path.clear();
        g.theme_snapshot.wallpaper_config.fit = WallpaperFit::default();
        g.sync_fallback_output_summaries();
    }
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn clear_output_wallpaper(
    host: &InMemorySettingsHost,
    output: &str,
) -> HostResult {
    let mut g = host.lock();
    let sel = MonitorSelector::by_connector(output);
    g.theme_snapshot
        .wallpaper_config
        .remove_output(|existing| existing == &sel || existing.id.as_deref() == Some(output));
    let (default_path, default_fit) = g.default_wallpaper_pair();
    g.set_output_summary_wallpaper(output, default_path, default_fit, "fallback");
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

    fn default_wallpaper_pair(&self) -> (Option<String>, WallpaperFit) {
        let wp_cfg = &self.theme_snapshot.wallpaper_config;
        if let Some((path, fit)) = wp_cfg.default_image() {
            return (Some(path.to_owned()), fit);
        }
        (
            self.theme_snapshot.tokens.wallpaper.clone(),
            self.theme_snapshot.tokens.wallpaper_fit,
        )
    }

    fn set_output_summary_wallpaper(
        &mut self,
        output: &str,
        path: Option<String>,
        fit: WallpaperFit,
        source: &str,
    ) {
        if let Some(summary) = self
            .displays
            .outputs
            .iter_mut()
            .find(|o| o.name == output && o.wallpaper_source.is_some())
        {
            summary.wallpaper = path;
            summary.wallpaper_fit = Some(fit);
            summary.wallpaper_source = Some(source.to_owned());
        }
    }

    fn sync_fallback_output_summaries(&mut self) {
        let (path, fit) = self.default_wallpaper_pair();
        for summary in &mut self.displays.outputs {
            if summary.wallpaper_source.as_deref() == Some("fallback") {
                summary.wallpaper.clone_from(&path);
                summary.wallpaper_fit = Some(fit);
            }
        }
    }
}
