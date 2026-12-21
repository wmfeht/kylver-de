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

pub(in crate::host) fn set_wallpaper_fit(host: &LiveSettingsHost, fit: WallpaperFit) -> HostResult {
    let snap = host.theme_snapshot();
    if let Some(path) = snap.tokens.wallpaper.as_deref() {
        host.theme_store
            .persist_user_wallpaper(&snap.active_preset, Some(path), Some(fit))
            .map_err(|err| format!("Failed to save wallpaper fit: {err}"))?;
        let _ = host.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: path.to_owned(),
                fit: Some(fit.as_str().to_owned()),
                output: None,
                mode: None,
            },
        });
    } else {
        host.patch_theme(&ThemeOverride {
            wallpaper_fit: Some(fit),
            ..ThemeOverride::default()
        })?;
    }
    let _ = host.theme_store.reload();
    Ok(())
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
    host.theme_store
        .persist_user_wallpaper(&snap.active_preset, None, None)
        .map_err(|err| format!("Failed to clear wallpaper: {err}"))?;
    host.reload_theme_and_notify(|| ControlRequest::Wallpaper {
        command: WallpaperCommand::Clear { output: None },
    });
    Ok(())
}

pub(in crate::host) fn clear_output_wallpaper(host: &LiveSettingsHost, output: &str) -> HostResult {
    let snap = host.theme_snapshot();
    host.theme_store
        .persist_user_output_wallpaper(
            &snap.active_preset,
            kylver_tokens::MonitorSelector::by_connector(output),
            None,
            None,
        )
        .map_err(|err| format!("Failed to clear wallpaper for {output}: {err}"))?;
    host.reload_theme_and_notify(|| ControlRequest::Wallpaper {
        command: WallpaperCommand::Clear {
            output: Some(output.to_owned()),
        },
    });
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
