// SPDX-License-Identifier: MIT

use crate::host::{HostResult, KylverSettingsHost, LiveSettingsHost, ThemeCatalogEntry};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, ThemeCommand, WallpaperCommand};
use kylver_tokens::{ThemeOverride, ThemeSnapshot, WallpaperFit, WallpaperMode};

pub(in crate::host) fn theme_snapshot(host: &LiveSettingsHost) -> ThemeSnapshot {
    (*host.theme_store.reload()).clone()
}

pub(in crate::host) fn theme_catalog(host: &LiveSettingsHost) -> Vec<ThemeCatalogEntry> {
    host.theme_store
        .available_theme_catalog()
        .into_iter()
        .map(ThemeCatalogEntry::from)
        .collect()
}

pub(in crate::host) fn set_theme_preset(host: &LiveSettingsHost, slug: &str) -> HostResult {
    host.theme_store
        .persist_user_preset(slug)
        .map_err(|err| format!("Failed to persist theme preset `{slug}`: {err}"))?;
    host.reload_theme_and_notify(|| ControlRequest::Theme {
        command: ThemeCommand::Set {
            name: slug.to_owned(),
        },
    });
    Ok(())
}

pub(in crate::host) fn patch_theme(host: &LiveSettingsHost, patch: &ThemeOverride) -> HostResult {
    host.theme_store
        .persist_user_override(patch)
        .map_err(|err| format!("Failed to save theme override: {err}"))?;
    host.reload_theme();
    Ok(())
}

pub(in crate::host) fn reset_theme_overrides(host: &LiveSettingsHost) -> HostResult {
    host.theme_store
        .reset_user_overrides()
        .map_err(|err| format!("Failed to reset theme overrides: {err}"))?;
    host.reload_theme();
    Ok(())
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
        (WallpaperMode::PerMonitor, Some(output)) => set_output_or_default_fit(host, output, fit),
        _ => set_default_wallpaper_fit(host, fit),
    }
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

fn set_output_or_default_fit(
    host: &LiveSettingsHost,
    output: &str,
    fit: WallpaperFit,
) -> HostResult {
    if let Ok(ControlResponse::Ok {
        data: Some(data), ..
    }) = host.send_ipc(&ControlRequest::Wallpaper {
        command: WallpaperCommand::Get,
    }) {
        if let Some((path, true)) = lookup_output_wallpaper_from_ipc(&data, output) {
            return match host.send_ipc(&ControlRequest::Wallpaper {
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
            };
        }
        return set_default_wallpaper_fit(host, fit);
    }

    let snap = host.theme_snapshot();
    let sel = kylver_tokens::MonitorSelector::by_connector(output);
    let mut updated_output = false;
    host.theme_store
        .persist_user_wallpaper_entry(&snap.active_preset, |entry| {
            if let Some(out) = entry
                .outputs
                .iter_mut()
                .find(|e| e.monitor == sel || e.monitor.id.as_deref() == Some(output))
            {
                out.fit = fit;
                updated_output = true;
            }
        })
        .map_err(|err| format!("Failed to save wallpaper fit for {output}: {err}"))?;
    if !updated_output {
        return set_default_wallpaper_fit(host, fit);
    }
    let _ = host.theme_store.reload();
    Ok(())
}

fn set_default_wallpaper_fit(host: &LiveSettingsHost, fit: WallpaperFit) -> HostResult {
    let snap = host.theme_snapshot();
    let default_path = snap
        .wallpaper_config
        .default_image()
        .map(|(p, _)| p.to_owned());
    let has_state_entry = default_path.is_some();
    if let Some(path) = default_path {
        host.theme_store
            .persist_user_wallpaper_entry(&snap.active_preset, |entry| {
                entry.fit = fit;
            })
            .map_err(|err| format!("Failed to save wallpaper fit: {err}"))?;
        let _ = host.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path,
                fit: Some(fit.as_str().to_owned()),
                output: Some("all".to_owned()),
                mode: None,
            },
        });
    }
    if !has_state_entry {
        host.patch_theme(&ThemeOverride {
            wallpaper_fit: Some(fit),
            ..ThemeOverride::default()
        })?;
    }
    let _ = host.theme_store.reload();
    Ok(())
}

fn lookup_output_wallpaper_from_ipc(
    data: &serde_json::Value,
    output: &str,
) -> Option<(String, bool)> {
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
        .filter(|p| !p.is_empty())?
        .to_owned();
    let is_override = entry
        .get("source")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| s == "override");
    Some((path, is_override))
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
    fn reload_theme(&self) {
        self.reload_theme_and_notify(|| ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
    }

    pub(super) fn reload_theme_and_notify(&self, request: impl FnOnce() -> ControlRequest) {
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&request());
    }
}
