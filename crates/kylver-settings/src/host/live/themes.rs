// SPDX-License-Identifier: MIT

use crate::host::{HostResult, KylverSettingsHost, LiveSettingsHost, ThemeCatalogEntry};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, ThemeCommand, WallpaperCommand};
use kylver_services::{ThemeOwnership, ThemeService};
use kylver_tokens::{
    StyleColorRef, ThemeOverride, ThemeSnapshot, WallpaperFit, WallpaperMode, WindowStylesOverride,
};

pub(in crate::host) fn theme_snapshot(host: &LiveSettingsHost) -> ThemeSnapshot {
    (*host.theme_store.reload()).clone()
}

pub(in crate::host) fn theme_catalog(host: &LiveSettingsHost) -> Vec<ThemeCatalogEntry> {
    let service = ThemeService::from_store_direct(host.theme_store.clone());
    let service_entries = service.list_theme_entries();
    host.theme_store
        .available_theme_catalog()
        .into_iter()
        .map(|info| {
            let mut entry = ThemeCatalogEntry::from(info);
            if let Some(svc) = service_entries.iter().find(|s| s.slug == entry.slug) {
                entry.ownership = svc.ownership;
                entry.is_custom = svc.ownership != ThemeOwnership::Stock;
                entry.stock_available = svc.is_stock;
                entry.origin_stock.clone_from(&svc.origin_stock);
                entry.cloned_from.clone_from(&svc.cloned_from);
            }
            entry
        })
        .collect()
}

pub(in crate::host) fn set_theme_preset(host: &LiveSettingsHost, slug: &str) -> HostResult {
    host.theme_store
        .persist_active_theme_clean(slug)
        .map_err(|err| format!("Failed to persist theme preset `{slug}`: {err}"))?;
    host.reload_theme_and_notify(|| ControlRequest::Theme {
        command: ThemeCommand::Set {
            name: slug.to_owned(),
        },
    });
    Ok(())
}

fn save_theme_service_edit(
    host: &LiveSettingsHost,
    label: &str,
    edit: impl FnOnce(&ThemeService) -> Result<ThemeSnapshot, kylver_services::ServiceError>,
) -> HostResult {
    let service = ThemeService::from_store_direct(host.theme_store.clone());
    edit(&service).map_err(|err| format!("Failed to save {label}: {err}"))?;
    host.reload_theme();
    Ok(())
}

pub(in crate::host) fn patch_theme(host: &LiveSettingsHost, patch: &ThemeOverride) -> HostResult {
    save_theme_service_edit(host, "theme change", |service| {
        service.save_theme_patch(patch)
    })
}

pub(in crate::host) fn save_window_styles(
    host: &LiveSettingsHost,
    styles: &WindowStylesOverride,
) -> HostResult {
    save_theme_service_edit(host, "window styles", |service| {
        service.save_window_styles(styles)
    })
}

pub(in crate::host) fn save_bar_background_color(
    host: &LiveSettingsHost,
    color: Option<&StyleColorRef>,
) -> HostResult {
    save_theme_service_edit(host, "bar background color", |service| {
        service.save_bar_background_color(color)
    })
}

pub(in crate::host) fn reset_theme_overrides(host: &LiveSettingsHost) -> HostResult {
    let service = ThemeService::from_store_direct(host.theme_store.clone());
    let active = host.theme_store.snapshot().active_preset.clone();
    if service.is_modified_stock_alias(&active) {
        service
            .reset_theme_to_stock(&active)
            .map_err(|err| format!("Failed to reset theme overrides: {err}"))?;
    } else {
        host.theme_store
            .reset_user_overrides()
            .map_err(|err| format!("Failed to reset theme overrides: {err}"))?;
    }
    host.reload_theme();
    Ok(())
}

pub(in crate::host) fn reset_theme_to_stock(host: &LiveSettingsHost, slug: &str) -> HostResult {
    let service = ThemeService::from_store_direct(host.theme_store.clone());
    service
        .reset_theme_to_stock(slug)
        .map_err(|err| err.to_string())?;
    host.reload_theme();
    Ok(())
}

pub(in crate::host) fn clone_theme(
    host: &LiveSettingsHost,
    source_slug: &str,
    new_name: &str,
) -> Result<String, String> {
    let service = ThemeService::from_store_direct(host.theme_store.clone());
    let (new_slug, _) = service
        .clone_theme(source_slug, new_name)
        .map_err(|err| err.to_string())?;
    host.reload_theme_and_notify(|| ControlRequest::Theme {
        command: ThemeCommand::Set {
            name: new_slug.clone(),
        },
    });
    Ok(new_slug)
}

pub(in crate::host) fn set_wallpaper_fit(
    host: &LiveSettingsHost,
    mode: WallpaperMode,
    target_output: Option<&str>,
    fit: WallpaperFit,
) -> HostResult {
    let target = target_output
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    match (mode, target) {
        (WallpaperMode::Span, _) => set_span_or_default_fit(host, fit),
        (WallpaperMode::PerMonitor, Some(output)) => set_output_fit(host, output, fit),
        _ => set_default_wallpaper_fit(host, fit),
    }
}

fn shared_wallpaper_path(snap: &ThemeSnapshot) -> Option<String> {
    snap.wallpaper_config
        .default_image()
        .map(|(p, _)| p.to_owned())
        .or_else(|| snap.tokens.wallpaper.clone())
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
}

fn set_span_or_default_fit(host: &LiveSettingsHost, fit: WallpaperFit) -> HostResult {
    let snap = host.theme_snapshot();
    if let Some(span_path) = snap
        .wallpaper_config
        .span
        .as_ref()
        .map(|s| s.path.trim().to_owned())
        .filter(|p| !p.is_empty())
    {
        host.theme_store
            .persist_user_wallpaper_entry(&snap.active_preset, |entry| {
                if let Some(span) = &mut entry.span {
                    span.fit = fit;
                }
            })
            .map_err(|err| format!("Failed to save span wallpaper fit: {err}"))?;
        let _ = host.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: span_path,
                fit: Some(fit.as_str().to_owned()),
                output: None,
                mode: Some(WallpaperMode::Span.as_str().to_owned()),
            },
        });
        let _ = host.theme_store.reload();
        return Ok(());
    }
    set_default_wallpaper_fit(host, fit)
}

fn set_output_fit(host: &LiveSettingsHost, output: &str, fit: WallpaperFit) -> HostResult {
    if let Ok(ControlResponse::Ok {
        data: Some(data), ..
    }) = host.send_ipc(&ControlRequest::Wallpaper {
        command: WallpaperCommand::Get,
    }) {
        return set_output_fit_ipc(host, &data, output, fit);
    }
    set_output_fit_offline(host, output, fit)
}

fn set_output_fit_ipc(
    host: &LiveSettingsHost,
    data: &serde_json::Value,
    output: &str,
    fit: WallpaperFit,
) -> HostResult {
    let Some(entry) = lookup_output_wallpaper_from_ipc(data, output) else {
        return Err(format!("Display {output} is not currently available"));
    };
    if entry.mirror_of.is_some() || entry.source == "mirror" {
        return Err(format!(
            "Cannot customize wallpaper fit for mirrored display {output}"
        ));
    }
    if entry.source == "span" {
        return Err(format!(
            "Cannot set per-monitor wallpaper fit for {output} in span mode"
        ));
    }
    let Some(path) = entry.path else {
        return Err(format!(
            "No wallpaper image is set to customize for {output}"
        ));
    };
    match host.send_ipc(&ControlRequest::Wallpaper {
        command: WallpaperCommand::Set {
            path,
            fit: Some(fit.as_str().to_owned()),
            output: Some(output.to_owned()),
            mode: None,
        },
    })? {
        ControlResponse::Ok { .. } => {
            let _ = host.theme_store.reload();
            Ok(())
        }
        ControlResponse::Err { message } => Err(message),
    }
}

fn set_output_fit_offline(host: &LiveSettingsHost, output: &str, fit: WallpaperFit) -> HostResult {
    let snap = host.theme_snapshot();
    let sel = kylver_tokens::MonitorSelector::by_connector(output);
    let fallback_path = shared_wallpaper_path(&snap);
    let mut updated_output = false;
    host.theme_store
        .persist_user_wallpaper_entry(&snap.active_preset, |entry| {
            if let Some(out) = entry.outputs.iter_mut().find(|e| {
                !e.path.trim().is_empty()
                    && (e.monitor == sel || e.monitor.id.as_deref() == Some(output))
            }) {
                out.fit = fit;
                updated_output = true;
            } else if let Some(path) = entry
                .default_image()
                .map(|(p, _)| p.to_owned())
                .or(fallback_path)
            {
                entry.set_output(sel.clone(), path, fit);
                updated_output = true;
            }
        })
        .map_err(|err| format!("Failed to save wallpaper fit for {output}: {err}"))?;
    if !updated_output {
        return Err(format!(
            "No wallpaper image is set to customize for {output}"
        ));
    }
    let _ = host.theme_store.reload();
    Ok(())
}

fn set_default_wallpaper_fit(host: &LiveSettingsHost, fit: WallpaperFit) -> HostResult {
    let snap = host.theme_snapshot();
    if snap.wallpaper_config.default_image().is_some() {
        host.theme_store
            .persist_user_wallpaper_entry(&snap.active_preset, |entry| {
                entry.fit = fit;
            })
            .map_err(|err| format!("Failed to save wallpaper fit: {err}"))?;
        host.reload_theme();
        return Ok(());
    }
    host.patch_theme(&ThemeOverride {
        wallpaper_fit: Some(fit),
        ..ThemeOverride::default()
    })
}

struct IpcOutputWallpaper {
    path: Option<String>,
    source: String,
    mirror_of: Option<String>,
}

fn lookup_output_wallpaper_from_ipc(
    data: &serde_json::Value,
    output: &str,
) -> Option<IpcOutputWallpaper> {
    let entry = data
        .get("outputs")
        .and_then(serde_json::Value::as_array)?
        .iter()
        .find(|item| {
            item.get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(output))
        })?;
    let path = entry
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_owned);
    let source = entry
        .get("source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mirror_of = entry
        .get("mirror_of")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    Some(IpcOutputWallpaper {
        path,
        source,
        mirror_of,
    })
}

pub(in crate::host) fn set_wallpaper_mode(
    host: &LiveSettingsHost,
    mode: WallpaperMode,
) -> HostResult {
    let snap = host.theme_snapshot();
    host.theme_store
        .persist_user_wallpaper_mode(&snap.active_preset, mode)
        .map_err(|err| format!("Failed to save wallpaper mode: {err}"))?;
    host.reload_theme_and_notify(|| ControlRequest::Wallpaper {
        command: WallpaperCommand::Mode {
            mode: mode.as_str().to_owned(),
        },
    });
    Ok(())
}

pub(in crate::host) fn clear_wallpaper(host: &LiveSettingsHost) -> HostResult {
    let snap = host.theme_snapshot();
    match snap.wallpaper_config.mode {
        WallpaperMode::Span => {
            host.theme_store
                .persist_user_span_wallpaper(&snap.active_preset, None, None)
                .map_err(|err| format!("Failed to clear span wallpaper: {err}"))?;
        }
        WallpaperMode::Same | WallpaperMode::PerMonitor => {
            host.theme_store
                .persist_user_wallpaper(&snap.active_preset, None, None)
                .map_err(|err| format!("Failed to clear wallpaper: {err}"))?;
        }
    }
    let output =
        (snap.wallpaper_config.mode == WallpaperMode::PerMonitor).then(|| "all".to_owned());
    host.reload_theme_and_notify(|| ControlRequest::Wallpaper {
        command: WallpaperCommand::Clear { output },
    });
    Ok(())
}

pub(in crate::host) fn clear_output_wallpaper(host: &LiveSettingsHost, output: &str) -> HostResult {
    match host.send_ipc(&ControlRequest::Wallpaper {
        command: WallpaperCommand::Clear {
            output: Some(output.to_owned()),
        },
    }) {
        Ok(ControlResponse::Ok { .. }) => {
            let _ = host.theme_store.reload();
            return Ok(());
        }
        Ok(ControlResponse::Err { message }) => return Err(message),
        Err(_) => {}
    }
    let snap = host.theme_snapshot();
    let sel = kylver_tokens::MonitorSelector::by_connector(output);
    host.theme_store
        .persist_user_wallpaper_entry(&snap.active_preset, |entry| {
            entry.remove_output(|existing| {
                existing == &sel || existing.id.as_deref() == Some(output)
            });
        })
        .map_err(|err| format!("Failed to clear wallpaper for {output}: {err}"))?;
    let _ = host.theme_store.reload();
    Ok(())
}

pub(in crate::host) fn open_wallpaper_picker(host: &LiveSettingsHost) -> HostResult {
    match host.send_ipc(&ControlRequest::Wallpaper {
        command: WallpaperCommand::Picker,
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}

impl LiveSettingsHost {
    pub(super) fn reload_theme(&self) {
        self.reload_theme_and_notify(|| ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
    }

    pub(super) fn reload_theme_and_notify(&self, request: impl FnOnce() -> ControlRequest) {
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&request());
    }
}
