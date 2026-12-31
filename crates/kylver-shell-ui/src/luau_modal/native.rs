// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_luau::{ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement, ModalSpec};
use kylver_services::ServiceHub;
use kylver_shell_core::{ActiveModal, ComponentHost, ShellAction, SurfaceContext};
use rune::{El, KeyEvent, Tx};

use super::LuauModalSurface;
use crate::clipboard_modal::{CLIPBOARD_MODAL_ID, is_clipboard_modal_id};
use crate::emoji_picker::{EMOJI_PICKER_MODAL_ID, is_emoji_picker_id};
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
    pub(super) clipboard_state: &'a Arc<Mutex<crate::clipboard_modal::ClipboardModalState>>,
    pub(super) clipboard_cache: &'a crate::clipboard_modal::PreviewCache,
    pub(super) emoji_state: &'a Arc<Mutex<crate::emoji_picker::EmojiPickerState>>,
    pub(super) hub: Option<&'a ServiceHub>,
}

pub(super) fn is_native_picker_id(id: &str) -> bool {
    is_theme_picker_id(id)
        || is_wallpaper_picker_id(id)
        || is_clipboard_modal_id(id)
        || is_emoji_picker_id(id)
}

pub fn resolve_native_modal(requested: &str) -> Option<(&'static str, ModalSpec)> {
    if is_theme_picker_id(requested) {
        return Some((THEME_PICKER_MODAL_ID, frameless_picker_spec()));
    }
    if is_wallpaper_picker_id(requested) {
        return Some((WALLPAPER_PICKER_MODAL_ID, frameless_picker_spec()));
    }
    if is_clipboard_modal_id(requested) {
        return Some((CLIPBOARD_MODAL_ID, clipboard_modal_spec()));
    }
    if is_emoji_picker_id(requested) {
        return Some((EMOJI_PICKER_MODAL_ID, emoji_modal_spec()));
    }
    None
}

fn modal_spec(
    width: Option<f32>,
    max_width_fraction: f32,
    chrome: ModalChrome,
    card_padding: Option<f32>,
) -> ModalSpec {
    ModalSpec {
        placement: ModalPlacement::Center,
        width,
        max_width_fraction,
        max_height_fraction: 0.85,
        keys: ModalKeyPolicy::Exclusive,
        backdrop_dim: true,
        dismiss_on_outside_click: true,
        dismiss_on_escape: false,
        chrome,
        card_padding,
        preload_on_start: matches!(chrome, ModalChrome::Frameless),
        ..ModalSpec::default()
    }
}

fn frameless_picker_spec() -> ModalSpec {
    modal_spec(None, 0.94, ModalChrome::Frameless, None)
}

fn clipboard_modal_spec() -> ModalSpec {
    modal_spec(Some(760.0), 0.90, ModalChrome::Card, Some(0.0))
}

fn emoji_modal_spec() -> ModalSpec {
    modal_spec(Some(480.0), 0.90, ModalChrome::Card, None)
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
    if ctx.ext_id == CLIPBOARD_MODAL_ID {
        let _ = ctx
            .clipboard_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(crate::clipboard_modal::ClipboardModalAction::Close {
                reason: "outside_click",
            });
        ctx.clipboard_cache.clear();
        return true;
    }
    if ctx.ext_id == EMOJI_PICKER_MODAL_ID {
        let _ = ctx
            .emoji_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(crate::emoji_picker::EmojiPickerAction::Close {
                reason: "outside_click",
            });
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
        "hide" => "hide",
        _ => "close",
    };
    match ext_id {
        THEME_PICKER_MODAL_ID => surface.native_theme_picker.close(reason_static),
        WALLPAPER_PICKER_MODAL_ID => surface.native_wallpaper_picker.close(reason_static),
        CLIPBOARD_MODAL_ID => surface.native_clipboard_modal.close(reason_static),
        EMOJI_PICKER_MODAL_ID => surface.native_emoji_picker.close(reason_static),
        _ => {}
    }
}

pub(super) fn handle_native_key(
    surface: &LuauModalSurface,
    ext_id: &str,
    key: &KeyEvent,
    tx: &mut Tx,
) -> Option<bool> {
    match ext_id {
        THEME_PICKER_MODAL_ID => Some(surface.native_theme_picker.handle_key(key)),
        WALLPAPER_PICKER_MODAL_ID => Some(surface.native_wallpaper_picker.handle_key(key)),
        CLIPBOARD_MODAL_ID => {
            let (handled, reveal) = surface.native_clipboard_modal.handle_key(key)?;
            if let Some(target) = reveal {
                tx.scroll_into_view(target);
            }
            Some(handled)
        }
        EMOJI_PICKER_MODAL_ID => Some(surface.native_emoji_picker.handle_key(key)),
        _ => None,
    }
}

pub(super) fn open_native_target(
    surface: &LuauModalSurface,
    resolved_id: &str,
    parsed_args: &serde_json::Value,
    modal_ctx: &ModalCtx,
) -> bool {
    match resolved_id {
        THEME_PICKER_MODAL_ID => {
            surface.native_theme_picker.open(parsed_args);
            true
        }
        WALLPAPER_PICKER_MODAL_ID => {
            let mon = (!modal_ctx.monitor_name.is_empty()).then(|| modal_ctx.monitor_name.clone());
            surface.native_wallpaper_picker.open(parsed_args, mon);
            true
        }
        CLIPBOARD_MODAL_ID => {
            surface.native_clipboard_modal.open(parsed_args);
            true
        }
        EMOJI_PICKER_MODAL_ID => {
            surface.native_emoji_picker.open(
                parsed_args,
                (
                    modal_ctx.monitor_width as f32,
                    modal_ctx.monitor_height as f32,
                ),
                modal_ctx.font_scale,
            );
            true
        }
        _ => false,
    }
}

pub(super) fn render_native_modal(
    surface: &LuauModalSurface,
    modal: &ActiveModal,
    ctx: &SurfaceContext,
    look: &KylverLook,
) -> Option<El> {
    match modal.ext_id.as_str() {
        THEME_PICKER_MODAL_ID => {
            ensure_theme_picker_open(surface, &modal.args);
            Some(surface.native_theme_picker.render(ctx, look))
        }
        WALLPAPER_PICKER_MODAL_ID => {
            ensure_wallpaper_picker_open(surface, modal);
            Some(surface.native_wallpaper_picker.render(ctx, look))
        }
        CLIPBOARD_MODAL_ID => {
            ensure_clipboard_modal_open(surface, &modal.args);
            Some(surface.native_clipboard_modal.render(ctx, look))
        }
        EMOJI_PICKER_MODAL_ID => {
            ensure_emoji_picker_open(surface, &modal.args, ctx, look);
            Some(surface.native_emoji_picker.render(ctx, look))
        }
        _ => None,
    }
}

fn is_opened<T>(handle: &Arc<Mutex<T>>, opened: impl FnOnce(&T) -> bool) -> bool {
    handle.lock().is_ok_and(|s| opened(&s))
}

fn ensure_theme_picker_open(surface: &LuauModalSurface, args: &serde_json::Value) {
    if !is_opened(&surface.native_theme_picker.state_handle(), |s| s.opened) {
        surface.native_theme_picker.open(args);
    }
}

fn ensure_wallpaper_picker_open(surface: &LuauModalSurface, modal: &ActiveModal) {
    if !is_opened(&surface.native_wallpaper_picker.state_handle(), |s| {
        s.opened
    }) {
        surface
            .native_wallpaper_picker
            .open(&modal.args, modal.monitor.clone());
    }
}

fn ensure_clipboard_modal_open(surface: &LuauModalSurface, args: &serde_json::Value) {
    if !is_opened(&surface.native_clipboard_modal.state_handle(), |s| s.opened) {
        surface.native_clipboard_modal.open(args);
    }
}

fn ensure_emoji_picker_open(
    surface: &LuauModalSurface,
    args: &serde_json::Value,
    ctx: &SurfaceContext,
    look: &KylverLook,
) {
    if !is_opened(&surface.native_emoji_picker.state_handle(), |s| s.opened) {
        surface
            .native_emoji_picker
            .open(args, ctx.output_size(), look.font_scale());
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kylver_services::ServiceHub;
    use kylver_shell_core::{ComponentHost, ShellDispatcher, SurfaceContext};

    use super::*;
    use crate::clipboard_modal::{ClipboardModalAction, ClipboardModalState, PreviewCache};

    struct EmptyComponent;

    impl kylver_shell_core::ShellComponent for EmptyComponent {
        fn spec(&self) -> kylver_shell_core::SurfaceSpec {
            kylver_shell_core::SurfaceSpec::tooltip()
        }

        fn view(&self, _ctx: &SurfaceContext, _cx: &mut rune::Cx<ComponentHost>) -> El {
            rune::el()
        }
    }

    #[test]
    fn outside_click_dismiss_clears_clipboard_preview_cache() {
        let theme_state = Arc::new(Mutex::new(ThemePickerState::default()));
        let wallpaper_state = Arc::new(Mutex::new(WallpaperPickerState::default()));
        let clipboard_state = Arc::new(Mutex::new(ClipboardModalState::default()));
        let emoji_state = Arc::new(Mutex::new(crate::emoji_picker::EmojiPickerState::default()));
        let clipboard_cache = PreviewCache::default();

        let _ = clipboard_state
            .lock()
            .expect("state lock")
            .reduce(ClipboardModalAction::Open {
                query: String::new(),
            });
        clipboard_cache.seed_failed_for_test("/tmp/sample.png", 64);
        assert_eq!(clipboard_cache.entry_count(), 1);

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new("luau-modal", snap, None, (800.0, 600.0), 1.0, true);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut host = ComponentHost::new(
            Box::new(EmptyComponent),
            ctx,
            ShellDispatcher::from_mpsc(tx),
        );

        let handled = dismiss_native_outside_click(
            &NativeOutsideClickCtx {
                ext_id: CLIPBOARD_MODAL_ID,
                theme_state: &theme_state,
                wallpaper_state: &wallpaper_state,
                clipboard_state: &clipboard_state,
                clipboard_cache: &clipboard_cache,
                emoji_state: &emoji_state,
                hub: Some(&hub),
            },
            &mut host,
        );
        assert!(handled);
        assert!(!clipboard_state.lock().expect("state lock").opened);
        assert_eq!(clipboard_cache.entry_count(), 0);
        hub.stop();
    }
}
