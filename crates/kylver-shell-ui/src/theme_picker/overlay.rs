// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_services::ServiceHub;
use kylver_shell_core::{ComponentHost, ShellAction, ShellDispatcher, SurfaceContext};
use rune::{El, Key, KeyEvent};

use super::THEME_PICKER_MODAL_ID;
use super::state::{ThemePickerAction, ThemePickerEffect, ThemePickerState};
use super::view::{DispatchFn, ViewCtx, render_theme_picker};
use crate::luau_renderer::ScaledImagePool;

type CloseCallback = Arc<dyn Fn(&str, &ShellDispatcher) + Send + Sync>;

struct EffectCtx<'a> {
    state_ref: &'a Arc<Mutex<ThemePickerState>>,
    hub: Option<&'a ServiceHub>,
    dispatcher: &'a ShellDispatcher,
    on_close_cb: Option<&'a CloseCallback>,
}

pub struct ThemePickerOverlay {
    state: Arc<Mutex<ThemePickerState>>,
    hub: Option<ServiceHub>,
    image_pool: Arc<ScaledImagePool>,
    dispatcher: ShellDispatcher,
    on_close_cb: Option<CloseCallback>,
}

impl std::fmt::Debug for ThemePickerOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let opened = self.state.lock().map(|s| s.opened).unwrap_or(false);
        f.debug_struct("ThemePickerOverlay")
            .field("opened", &opened)
            .finish_non_exhaustive()
    }
}

impl ThemePickerOverlay {
    #[must_use]
    pub fn new(
        hub: Option<ServiceHub>,
        image_pool: Arc<ScaledImagePool>,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(ThemePickerState::default())),
            hub,
            image_pool,
            dispatcher,
            on_close_cb: None,
        }
    }

    #[must_use]
    pub fn with_on_close(mut self, cb: CloseCallback) -> Self {
        self.on_close_cb = Some(cb);
        self
    }

    #[must_use]
    pub fn state_handle(&self) -> Arc<Mutex<ThemePickerState>> {
        Arc::clone(&self.state)
    }

    pub fn open(&self, args: &serde_json::Value) {
        let filter = args
            .get("filter")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(hub) = &self.hub {
            sync_from_hub(&self.state, hub);
        }
        self.dispatch_action(ThemePickerAction::Open { filter });
    }

    pub fn close(&self, reason: &'static str) {
        self.dispatch_action(ThemePickerAction::Close { reason });
    }

    pub fn handle_key(&self, key: &KeyEvent) -> bool {
        let Some(action) = map_key_event(key, &self.state) else {
            return false;
        };
        self.dispatch_action(action);
        true
    }

    pub fn dispatch_action(&self, action: ThemePickerAction) {
        let effects = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(action);
        self.run_effects(effects);
    }

    #[must_use]
    pub fn render(&self, ctx: &SurfaceContext, look: &KylverLook) -> El {
        let cfg = &ctx.snapshot.config.appearance;
        if let Ok(mut st) = self.state.lock() {
            st.diffuse_backdrop = cfg.diffuse_backdrop;
            st.live_preview_on_navigate = cfg.live_preview_on_navigate;
        }
        let state_ref = Arc::clone(&self.state);
        let hub = self.hub.clone();
        let dispatcher = self.dispatcher.clone();
        let on_close_cb = self.on_close_cb.clone();
        let dispatch: DispatchFn =
            Arc::new(move |action: ThemePickerAction, host: &mut ComponentHost| {
                let effects = state_ref
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reduce(action);
                let ectx = EffectCtx {
                    state_ref: &state_ref,
                    hub: hub.as_ref(),
                    dispatcher: &dispatcher,
                    on_close_cb: on_close_cb.as_ref(),
                };
                execute_effects(effects, &ectx);
                host.dispatch(ShellAction::RequestRedraw);
            });
        let panel_style = kylver_kit::panel_ui::PanelStyle::from_look(look);
        render_theme_picker(&ViewCtx {
            look,
            image_pool: &self.image_pool,
            output_size: ctx.output_size(),
            corner_radius: panel_style.corner_radius,
            reduce_motion: !look.animations,
            is_light: ctx.snapshot.theme.tokens.is_light,
            dispatch,
            state_ref: &self.state,
        })
    }

    #[must_use]
    pub fn modal_id() -> &'static str {
        THEME_PICKER_MODAL_ID
    }

    fn run_effects(&self, effects: Vec<ThemePickerEffect>) {
        let ectx = EffectCtx {
            state_ref: &self.state,
            hub: self.hub.as_ref(),
            dispatcher: &self.dispatcher,
            on_close_cb: self.on_close_cb.as_ref(),
        };
        execute_effects(effects, &ectx);
    }
}

fn sync_from_hub(state_ref: &Arc<Mutex<ThemePickerState>>, hub: &ServiceHub) {
    let cfg = hub.snapshot().config.appearance;
    let themes = hub.list_theme_entries();
    let mut st = state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = st.reduce(ThemePickerAction::ConfigChanged {
        diffuse_backdrop: cfg.diffuse_backdrop,
        live_preview_on_navigate: cfg.live_preview_on_navigate,
    });
    let _ = st.reduce(ThemePickerAction::SyncThemes(themes));
}

fn map_confirm_key(key: &KeyEvent) -> Option<ThemePickerAction> {
    match &key.key {
        Key::Escape => Some(ThemePickerAction::ConfirmDeleteCancel),
        Key::Left | Key::Right | Key::Tab => Some(ThemePickerAction::ConfirmToggleChoice),
        Key::Enter => Some(ThemePickerAction::ConfirmAccept),
        Key::Text(t) if t == " " => Some(ThemePickerAction::ConfirmAccept),
        Key::Text(t) if t == "h" || t == "l" => Some(ThemePickerAction::ConfirmToggleChoice),
        _ => None,
    }
}

fn map_text_key(text: &str, filter_empty: bool) -> ThemePickerAction {
    if text == " " && filter_empty {
        ThemePickerAction::TogglePreview
    } else {
        ThemePickerAction::TypeText(text.to_owned())
    }
}

fn map_key_event(
    key: &KeyEvent,
    state_ref: &Arc<Mutex<ThemePickerState>>,
) -> Option<ThemePickerAction> {
    let (confirm_open, filter_empty) = state_ref
        .lock()
        .map(|s| (s.confirm_delete.is_some(), s.filter.is_empty()))
        .unwrap_or((false, true));
    if confirm_open {
        return map_confirm_key(key);
    }
    let no_mods = !key.mods.ctrl && !key.mods.alt && !key.mods.logo;
    match &key.key {
        Key::Escape => Some(ThemePickerAction::Escape),
        Key::Left => Some(ThemePickerAction::Step(-1)),
        Key::Right => Some(ThemePickerAction::Step(1)),
        Key::Tab => Some(ThemePickerAction::Step(if key.mods.shift { -1 } else { 1 })),
        Key::Home => Some(ThemePickerAction::Home),
        Key::End => Some(ThemePickerAction::End),
        Key::Enter => Some(ThemePickerAction::ApplySelected {
            keep_open: key.mods.shift,
        }),
        Key::Backspace => Some(ThemePickerAction::Backspace),
        Key::Delete => Some(ThemePickerAction::RequestDelete),
        Key::Text(t) if no_mods => Some(map_text_key(t, filter_empty)),
        _ => None,
    }
}

fn execute_effects(effects: Vec<ThemePickerEffect>, ectx: &EffectCtx<'_>) {
    for effect in effects {
        execute_one_effect(effect, ectx);
    }
}

fn execute_one_effect(effect: ThemePickerEffect, ectx: &EffectCtx<'_>) {
    match effect {
        ThemePickerEffect::PreviewColors(slug) => run_preview(slug, ectx),
        ThemePickerEffect::ApplyTheme { slug, keep_open } => run_apply(slug, keep_open, ectx),
        ThemePickerEffect::RemoveTheme(slug) => run_remove(slug, ectx),
        ThemePickerEffect::PrefetchThumbnails { paths, max_px } => {
            run_prefetch(paths, max_px, ectx);
        }
        ThemePickerEffect::AllowFallbackLater => {
            let _ = ectx
                .state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reduce(ThemePickerAction::AllowDirectFallback);
        }
        ThemePickerEffect::CloseModal { reason } => {
            if let Some(cb) = ectx.on_close_cb {
                cb(reason, ectx.dispatcher);
            }
        }
    }
}

fn run_preview(slug: Option<String>, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    if let Err(err) = hub.preview_theme_preset(slug.as_deref()) {
        tracing::warn!(error = %err, "theme picker preview failed");
        return;
    }
    let _ = ectx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(ThemePickerAction::PreviewSucceeded(slug));
    ectx.dispatcher.dispatch(ShellAction::RequestRedraw);
}

fn run_apply(slug: String, keep_open: bool, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    if let Err(err) = hub.apply_theme_preset(&slug) {
        tracing::warn!(error = %err, "theme picker apply failed");
        let _ = ectx
            .state_ref
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(ThemePickerAction::ApplyFailed {
                error: err.to_string(),
            });
        return;
    }
    let follow = ectx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(ThemePickerAction::ApplySucceeded {
            slug: slug.clone(),
            keep_open,
        });
    ectx.dispatcher
        .dispatch(ShellAction::ApplyThemePreset(slug));
    execute_effects(follow, ectx);
    if keep_open {
        ectx.dispatcher.dispatch(ShellAction::RequestRedraw);
    }
}

fn run_remove(slug: String, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    let removed = hub.remove_user_theme(&slug);
    let refreshed = hub.list_theme_entries();
    let follow = match removed {
        Ok(()) => {
            let mut st = ectx
                .state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut out = st.reduce(ThemePickerAction::RemoveSucceeded(slug));
            out.extend(st.reduce(ThemePickerAction::SyncThemes(refreshed)));
            out
        }
        Err(err) => {
            tracing::warn!(error = %err, "theme picker delete failed");
            let mut st = ectx
                .state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = st.reduce(ThemePickerAction::SyncThemes(refreshed));
            st.reduce(ThemePickerAction::RemoveFailed(slug))
        }
    };
    execute_effects(follow, ectx);
    ectx.dispatcher.dispatch(ShellAction::RequestRedraw);
}

fn run_prefetch(paths: Vec<std::path::PathBuf>, max_px: u32, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    let st_clone = Arc::clone(ectx.state_ref);
    let disp = ectx.dispatcher.clone();
    hub.prefetch_wallpaper_thumbnails(paths, max_px, move |ready| {
        let _ = st_clone
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(ThemePickerAction::ThumbnailReady {
                source_path: ready.source_path.to_string_lossy().into_owned(),
                thumbnail_path: ready.thumbnail_path.to_string_lossy().into_owned(),
            });
        disp.dispatch(ShellAction::RequestRedraw);
    });
}
