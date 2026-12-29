// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_luau::{ModalChrome, ModalKeyPolicy, ModalPlacement, ModalSpec};
use kylver_services::ServiceHub;
use kylver_shell_core::{ActiveModal, ComponentHost, ShellAction, SurfaceContext};
use rune::{El, KeyEvent};

use super::LuauModalSurface;
use crate::theme_picker::{
    THEME_PICKER_MODAL_ID, ThemePickerAction, ThemePickerEffect, ThemePickerState,
    is_theme_picker_id,
};
use crate::wallpaper_picker::{
    WALLPAPER_PICKER_MODAL_ID, WallpaperPickerAction, WallpaperPickerEffect, WallpaperPickerState,
    is_wallpaper_picker_id,
};

pub(super) struct NativeOutsideClickCtx<'a> {
    pub(super) ext_id: &'a str,
    pub(super) theme_state: &'a Arc<Mutex<ThemePickerState>>,
    pub(super) wallpaper_state: &'a Arc<Mutex<WallpaperPickerState>>,
    pub(super) hub: Option<&'a ServiceHub>,
}

pub(super) fn is_native_picker_id(id: &str) -> bool {
    is_theme_picker_id(id) || is_wallpaper_picker_id(id)
}

pub(super) fn resolve_native_modal(requested: &str) -> Option<(&'static str, ModalSpec)> {
    let id = if is_theme_picker_id(requested) {
        THEME_PICKER_MODAL_ID
    } else if is_wallpaper_picker_id(requested) {
        WALLPAPER_PICKER_MODAL_ID
    } else {
        return None;
    };
    let spec = ModalSpec {
        placement: ModalPlacement::Center,
        max_width_fraction: 0.94,
        max_height_fraction: 0.85,
        keys: ModalKeyPolicy::Exclusive,
        backdrop_dim: true,
        dismiss_on_outside_click: true,
        dismiss_on_escape: false,
        chrome: ModalChrome::Frameless,
        preload_on_start: true,
        ..ModalSpec::default()
    };
    Some((id, spec))
}

pub(super) fn dismiss_native_outside_click(
    ctx: &NativeOutsideClickCtx<'_>,
    host: &mut ComponentHost,
) -> bool {
    if ctx.ext_id == THEME_PICKER_MODAL_ID {
        revert_theme_on_outside_click(ctx.theme_state, ctx.hub);
        return true;
    }
    if ctx.ext_id == WALLPAPER_PICKER_MODAL_ID {
        revert_wallpaper_on_outside_click(ctx.wallpaper_state, ctx.hub, host);
        return true;
    }
    false
}

pub(super) fn close_native_picker(surface: &LuauModalSurface, ext_id: &str, reason: &str) {
    let reason_static = match reason {
        "apply" => "apply",
        "escape" => "escape",
        "outside_click" => "outside_click",
        "replaced" => "replaced",
        "toggle" => "toggle",
        "command" => "command",
        _ => "close",
    };
    if ext_id == THEME_PICKER_MODAL_ID {
        surface.native_theme_picker.close(reason_static);
    } else if ext_id == WALLPAPER_PICKER_MODAL_ID {
        surface.native_wallpaper_picker.close(reason_static);
    }
}

pub(super) fn handle_native_key(
    surface: &LuauModalSurface,
    ext_id: &str,
    key: &KeyEvent,
) -> Option<bool> {
    if ext_id == THEME_PICKER_MODAL_ID {
        Some(surface.native_theme_picker.handle_key(key))
    } else if ext_id == WALLPAPER_PICKER_MODAL_ID {
        Some(surface.native_wallpaper_picker.handle_key(key))
    } else {
        None
    }
}

pub(super) fn open_native_target(
    surface: &LuauModalSurface,
    resolved_id: &str,
    parsed_args: &serde_json::Value,
    monitor_name: &str,
) -> bool {
    if resolved_id == THEME_PICKER_MODAL_ID {
        surface.native_theme_picker.open(parsed_args);
        return true;
    }
    if resolved_id == WALLPAPER_PICKER_MODAL_ID {
        let mon = (!monitor_name.is_empty()).then(|| monitor_name.to_owned());
        surface.native_wallpaper_picker.open(parsed_args, mon);
        return true;
    }
    false
}

pub(super) fn render_native_modal(
    surface: &LuauModalSurface,
    modal: &ActiveModal,
    ctx: &SurfaceContext,
    look: &KylverLook,
) -> Option<El> {
    if modal.ext_id == THEME_PICKER_MODAL_ID {
        ensure_theme_picker_open(surface, &modal.args);
        return Some(surface.native_theme_picker.render(ctx, look));
    }
    if modal.ext_id == WALLPAPER_PICKER_MODAL_ID {
        ensure_wallpaper_picker_open(surface, modal);
        return Some(surface.native_wallpaper_picker.render(ctx, look));
    }
    None
}

fn ensure_theme_picker_open(surface: &LuauModalSurface, args: &serde_json::Value) {
    let opened = surface
        .native_theme_picker
        .state_handle()
        .lock()
        .is_ok_and(|s| s.opened);
    if !opened {
        surface.native_theme_picker.open(args);
    }
}

fn ensure_wallpaper_picker_open(surface: &LuauModalSurface, modal: &ActiveModal) {
    let opened = surface
        .native_wallpaper_picker
        .state_handle()
        .lock()
        .is_ok_and(|s| s.opened);
    if !opened {
        surface
            .native_wallpaper_picker
            .open(&modal.args, modal.monitor.clone());
    }
}

fn revert_theme_on_outside_click(
    theme_state: &Arc<Mutex<ThemePickerState>>,
    hub: Option<&ServiceHub>,
) {
    let effects = theme_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(ThemePickerAction::Close {
            reason: "outside_click",
        });
    let Some(hub) = hub else {
        return;
    };
    for eff in effects {
        if let ThemePickerEffect::PreviewColors(None) = eff
            && let Err(err) = hub.preview_theme_preset(None)
        {
            tracing::warn!(error = %err, "theme picker outside-click revert failed");
        }
    }
}

fn revert_wallpaper_on_outside_click(
    wallpaper_state: &Arc<Mutex<WallpaperPickerState>>,
    hub: Option<&ServiceHub>,
    host: &mut ComponentHost,
) {
    let effects = wallpaper_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(WallpaperPickerAction::Close {
            reason: "outside_click",
        });
    let Some(hub) = hub else {
        return;
    };
    for eff in effects {
        apply_wallpaper_revert_effect(eff, hub, host);
    }
}

fn apply_wallpaper_revert_effect(
    eff: WallpaperPickerEffect,
    hub: &ServiceHub,
    host: &mut ComponentHost,
) {
    match eff {
        WallpaperPickerEffect::SetWallpaper { path, output, mode } => {
            match hub.set_wallpaper_targeted(&path, None, output.as_deref(), mode) {
                Ok(_) => host.dispatch(ShellAction::ReloadTheme),
                Err(err) => {
                    tracing::warn!(error = %err, "wallpaper picker outside-click revert failed");
                }
            }
        }
        WallpaperPickerEffect::ClearWallpaper { output } => {
            match hub.clear_wallpaper_targeted(output.as_deref()) {
                Ok(_) => host.dispatch(ShellAction::ReloadTheme),
                Err(err) => {
                    tracing::warn!(error = %err, "wallpaper picker outside-click clear failed");
                }
            }
        }
        WallpaperPickerEffect::SetMode(mode) => match hub.set_wallpaper_mode(mode) {
            Ok(_) => host.dispatch(ShellAction::ReloadTheme),
            Err(err) => {
                tracing::warn!(error = %err, "wallpaper picker outside-click mode revert failed");
            }
        },
        _ => {}
    }
}
