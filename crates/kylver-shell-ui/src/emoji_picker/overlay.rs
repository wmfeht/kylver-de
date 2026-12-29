// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_services::ServiceHub;
use kylver_shell_core::{ComponentHost, ShellAction, ShellDispatcher, SurfaceContext};
use rune::{El, Key, KeyEvent};

use super::catalog::{
    CatalogPaths, load_catalog, load_recents, resolve_recents_path, save_recents_atomic,
};
use super::state::{EmojiPickerAction, EmojiPickerEffect, EmojiPickerState, MoveDir};
use super::view::{DispatchFn, ViewCtx, render_emoji_picker};

type CloseCallback = Arc<dyn Fn(&str, &ShellDispatcher) + Send + Sync>;
#[cfg(test)]
type CopyHook = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub(super) struct EffectCtx<'a> {
    pub(super) state_ref: &'a Arc<Mutex<EmojiPickerState>>,
    pub(super) hub: Option<&'a ServiceHub>,
    pub(super) dispatcher: &'a ShellDispatcher,
    pub(super) on_close_cb: Option<&'a CloseCallback>,
    #[cfg(test)]
    pub(super) copy_hook: Option<&'a CopyHook>,
}

pub struct EmojiPickerOverlay {
    state: Arc<Mutex<EmojiPickerState>>,
    hub: Option<ServiceHub>,
    dispatcher: ShellDispatcher,
    on_close_cb: Option<CloseCallback>,
    #[cfg(test)]
    copy_hook: Option<CopyHook>,
}

impl std::fmt::Debug for EmojiPickerOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let opened = self.state.lock().map(|s| s.opened).unwrap_or(false);
        f.debug_struct("EmojiPickerOverlay")
            .field("opened", &opened)
            .finish_non_exhaustive()
    }
}

impl EmojiPickerOverlay {
    #[must_use]
    pub fn new(hub: Option<ServiceHub>, dispatcher: ShellDispatcher) -> Self {
        Self {
            state: Arc::new(Mutex::new(EmojiPickerState::default())),
            hub,
            dispatcher,
            on_close_cb: None,
            #[cfg(test)]
            copy_hook: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_copy_hook(mut self, hook: CopyHook) -> Self {
        self.copy_hook = Some(hook);
        self
    }

    #[must_use]
    pub fn with_on_close(mut self, cb: CloseCallback) -> Self {
        self.on_close_cb = Some(cb);
        self
    }

    #[must_use]
    pub fn state_handle(&self) -> Arc<Mutex<EmojiPickerState>> {
        Arc::clone(&self.state)
    }

    pub fn open(&self, args: &serde_json::Value, output_size: (f32, f32), font_scale: f32) {
        let explicit_path = args
            .get("emojis_path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let recents_override = args
            .get("recents_path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let query = args
            .get("query")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let category = args
            .get("category")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("All")
            .to_owned();
        let inline_emojis = args.get("emojis");

        let config = self
            .hub
            .as_ref()
            .map(|h| h.snapshot().config.emoji.normalized())
            .unwrap_or_default();
        let catalog = load_catalog(
            CatalogPaths {
                explicit_path,
                config_path: &config.emojis_path,
            },
            inline_emojis,
        );
        let recents_path = resolve_recents_path(&recents_override);
        let recents = load_recents(recents_path.as_deref(), config.max_recents as usize);

        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.config = config;
        st.apply_catalog(catalog);
        st.set_recents(recents);
        let page_rows = st.compute_layout(output_size, font_scale).rows;
        let _ = st.reduce(EmojiPickerAction::Open {
            query,
            category,
            recents_override,
            page_rows,
        });
    }

    pub fn close(&self, reason: &'static str) {
        self.dispatch_action(EmojiPickerAction::Close { reason });
    }

    pub fn handle_key(&self, key: &KeyEvent) -> bool {
        let Some(action) = map_key_event(key) else {
            return false;
        };
        self.dispatch_action(action);
        true
    }

    pub fn dispatch_action(&self, action: EmojiPickerAction) {
        let effects = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(action);
        let ectx = EffectCtx {
            state_ref: &self.state,
            hub: self.hub.as_ref(),
            dispatcher: &self.dispatcher,
            on_close_cb: self.on_close_cb.as_ref(),
            #[cfg(test)]
            copy_hook: self.copy_hook.as_ref(),
        };
        execute_effects(effects, &ectx);
    }

    #[must_use]
    pub fn render(&self, ctx: &SurfaceContext, look: &KylverLook) -> El {
        let cfg = ctx.snapshot.config.emoji.clone().normalized();
        if let Ok(mut st) = self.state.lock() {
            let _ = st.reduce(EmojiPickerAction::SyncConfig(cfg));
        }
        let state_ref = Arc::clone(&self.state);
        let hub = self.hub.clone();
        let dispatcher = self.dispatcher.clone();
        let on_close_cb = self.on_close_cb.clone();
        #[cfg(test)]
        let copy_hook = self.copy_hook.clone();
        let dispatch: DispatchFn =
            Arc::new(move |action: EmojiPickerAction, host: &mut ComponentHost| {
                let effects = state_ref
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reduce(action);
                let ectx = EffectCtx {
                    state_ref: &state_ref,
                    hub: hub.as_ref(),
                    dispatcher: &dispatcher,
                    on_close_cb: on_close_cb.as_ref(),
                    #[cfg(test)]
                    copy_hook: copy_hook.as_ref(),
                };
                execute_effects(effects, &ectx);
                host.dispatch(ShellAction::RequestRedraw);
            });
        let panel_style = kylver_kit::panel_ui::PanelStyle::from_look(look);
        render_emoji_picker(&ViewCtx {
            look,
            output_size: ctx.output_size(),
            corner_radius: panel_style.corner_radius,
            has_emoji_font: kylver_kit::fonts::has_emoji_font(),
            dispatch,
            state_ref: &self.state,
        })
    }
}

fn map_key_event(key: &KeyEvent) -> Option<EmojiPickerAction> {
    let no_mod = !key.mods.ctrl && !key.mods.alt && !key.mods.logo && !key.mods.cmd;
    if let Key::Text(text) = &key.key {
        let plain_ctrl = key.mods.ctrl && !key.mods.alt && !key.mods.logo && !key.mods.cmd;
        return map_text_key(text, plain_ctrl, no_mod);
    }
    map_non_text_key(&key.key, key.mods.shift)
}

fn map_text_key(text: &str, plain_ctrl: bool, no_mod: bool) -> Option<EmojiPickerAction> {
    if plain_ctrl {
        return match text.to_ascii_lowercase().as_str() {
            "h" => Some(EmojiPickerAction::Move(MoveDir::Left)),
            "l" => Some(EmojiPickerAction::Move(MoveDir::Right)),
            "k" => Some(EmojiPickerAction::Move(MoveDir::Up)),
            "j" => Some(EmojiPickerAction::Move(MoveDir::Down)),
            "u" => Some(EmojiPickerAction::ClearQuery),
            _ => None,
        };
    }
    no_mod.then(|| EmojiPickerAction::TypeText(text.to_owned()))
}

fn map_non_text_key(key: &Key, shift: bool) -> Option<EmojiPickerAction> {
    match key {
        Key::Escape => Some(EmojiPickerAction::Escape),
        Key::Left => Some(EmojiPickerAction::Move(MoveDir::Left)),
        Key::Right => Some(EmojiPickerAction::Move(MoveDir::Right)),
        Key::Up => Some(EmojiPickerAction::Move(MoveDir::Up)),
        Key::Down => Some(EmojiPickerAction::Move(MoveDir::Down)),
        Key::PageUp => Some(EmojiPickerAction::Move(MoveDir::PageUp)),
        Key::PageDown => Some(EmojiPickerAction::Move(MoveDir::PageDown)),
        Key::Home => Some(EmojiPickerAction::Move(MoveDir::Home)),
        Key::End => Some(EmojiPickerAction::Move(MoveDir::End)),
        Key::Tab => Some(EmojiPickerAction::CycleCategory(if shift { -1 } else { 1 })),
        Key::Enter => Some(EmojiPickerAction::Confirm),
        Key::Backspace => Some(EmojiPickerAction::Backspace),
        _ => None,
    }
}

pub(super) fn execute_effects(effects: Vec<EmojiPickerEffect>, ectx: &EffectCtx<'_>) {
    for eff in effects {
        match eff {
            EmojiPickerEffect::CopyAndRecord { glyph } => execute_copy(&glyph, ectx),
            EmojiPickerEffect::SaveRecents {
                path_override,
                recents,
            } => {
                if let Some(path) = resolve_recents_path(&path_override)
                    && let Err(err) = save_recents_atomic(&path, &recents)
                {
                    tracing::warn!(path = %path.display(), error = %err, "failed to save emoji recents");
                }
            }
            EmojiPickerEffect::CloseModal { reason } => {
                if let Some(cb) = ectx.on_close_cb {
                    cb(reason, ectx.dispatcher);
                }
            }
        }
    }
}

fn copy_glyph_via_ctx(glyph: &str, ectx: &EffectCtx<'_>) -> Result<(), String> {
    #[cfg(test)]
    if let Some(hook) = ectx.copy_hook {
        return hook(glyph);
    }
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    match ectx.hub {
        Some(hub) => hub
            .clipboard()
            .copy_text(glyph, wayland_display.as_deref())
            .map_err(|err| err.to_string()),
        None => Ok(()),
    }
}

fn execute_copy(glyph: &str, ectx: &EffectCtx<'_>) {
    match copy_glyph_via_ctx(glyph, ectx) {
        Ok(()) => {
            let follow_up = ectx
                .state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reduce(EmojiPickerAction::CopySucceeded {
                    glyph: glyph.to_owned(),
                });
            execute_effects(follow_up, ectx);
        }
        Err(err) => {
            tracing::warn!(glyph, error = %err, "emoji clipboard copy failed; keeping modal open");
            let _ = ectx
                .state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reduce(EmojiPickerAction::CopyFailed(
                    "Could not copy emoji to clipboard".to_owned(),
                ));
        }
    }
}
