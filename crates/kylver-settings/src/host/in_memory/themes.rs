// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost, ThemeCatalogEntry};
use kylver_tokens::{
    MonitorSelector, SemanticTokens, ThemeOverride, ThemeSnapshot, WallpaperFit, WallpaperMode,
};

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
