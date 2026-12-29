// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_services::ServiceHub;
use kylver_shell_core::{ComponentHost, ShellAction, ShellDispatcher, SurfaceContext};
use kylver_tokens::WallpaperMode;
use rune::{El, Key, KeyEvent};

use super::WALLPAPER_PICKER_MODAL_ID;
use super::state::{WallpaperPickerAction, WallpaperPickerEffect, WallpaperPickerState};
use super::view::{DispatchFn, ViewCtx, render_wallpaper_picker};
use crate::luau_renderer::ScaledImagePool;

type CloseCallback = Arc<dyn Fn(&str, &ShellDispatcher) + Send + Sync>;

struct EffectCtx<'a> {
    state_ref: &'a Arc<Mutex<WallpaperPickerState>>,
    hub: Option<&'a ServiceHub>,
    dispatcher: &'a ShellDispatcher,
    on_close_cb: Option<&'a CloseCallback>,
}

pub struct WallpaperPickerOverlay {
    state: Arc<Mutex<WallpaperPickerState>>,
    hub: Option<ServiceHub>,
    image_pool: Arc<ScaledImagePool>,
    dispatcher: ShellDispatcher,
    on_close_cb: Option<CloseCallback>,
}

impl std::fmt::Debug for WallpaperPickerOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let opened = self.state.lock().map(|s| s.opened).unwrap_or(false);
        f.debug_struct("WallpaperPickerOverlay")
            .field("opened", &opened)
            .finish_non_exhaustive()
    }
}

impl WallpaperPickerOverlay {
    #[must_use]
    pub fn new(
        hub: Option<ServiceHub>,
        image_pool: Arc<ScaledImagePool>,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(WallpaperPickerState::default())),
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
    pub fn state_handle(&self) -> Arc<Mutex<WallpaperPickerState>> {
        Arc::clone(&self.state)
    }

    pub fn open(&self, args: &serde_json::Value, opened_monitor: Option<String>) {
        let theme_override = args.get("theme").and_then(serde_json::Value::as_str);
        let all_themes = args
            .get("all_themes")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if let Some(hub) = &self.hub {
            sync_state_from_hub(&self.state, hub, theme_override, all_themes);
        }
        self.dispatch_action(WallpaperPickerAction::Open { opened_monitor });
    }

    pub fn close(&self, reason: &'static str) {
        self.dispatch_action(WallpaperPickerAction::Close { reason });
    }

    pub fn handle_key(&self, key: &KeyEvent) -> bool {
        let has_items = self
            .state
            .lock()
            .map(|s| !s.wallpapers.is_empty())
            .unwrap_or(false);
        let Some(action) = map_key_event(key, has_items) else {
            return false;
        };
        self.dispatch_action(action);
        true
    }

    pub fn dispatch_action(&self, action: WallpaperPickerAction) {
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
        let dispatch: DispatchFn = Arc::new(
            move |action: WallpaperPickerAction, host: &mut ComponentHost| {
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
            },
        );
        let panel_style = kylver_kit::panel_ui::PanelStyle::from_look(look);
        render_wallpaper_picker(&ViewCtx {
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
        WALLPAPER_PICKER_MODAL_ID
    }

    fn run_effects(&self, effects: Vec<WallpaperPickerEffect>) {
        let ectx = EffectCtx {
            state_ref: &self.state,
            hub: self.hub.as_ref(),
            dispatcher: &self.dispatcher,
            on_close_cb: self.on_close_cb.as_ref(),
        };
        execute_effects(effects, &ectx);
    }
}

fn has_no_primary_mods(mods: rune::Mods) -> bool {
    !mods.ctrl && !mods.alt && !mods.logo
}

fn map_vim_step(text: &str, mods: rune::Mods) -> Option<WallpaperPickerAction> {
    if !has_no_primary_mods(mods) {
        return None;
    }
    match text {
        "h" => Some(WallpaperPickerAction::Step(-1)),
        "l" => Some(WallpaperPickerAction::Step(1)),
        _ => None,
    }
}

fn map_key_event(key: &KeyEvent, has_items: bool) -> Option<WallpaperPickerAction> {
    match &key.key {
        Key::Escape => Some(WallpaperPickerAction::Escape),
        Key::Left => Some(WallpaperPickerAction::Step(-1)),
        Key::Right => Some(WallpaperPickerAction::Step(1)),
        Key::Text(t) => map_vim_step(t, key.mods),
        Key::Tab if has_items => Some(WallpaperPickerAction::Step(if key.mods.shift {
            -1
        } else {
            1
        })),
        Key::Home => Some(WallpaperPickerAction::Home),
        Key::End => Some(WallpaperPickerAction::End),
        Key::Enter if has_items => Some(WallpaperPickerAction::ApplySelected {
            keep_open: key.mods.shift,
        }),
        _ => None,
    }
}

fn portal_ready(hub: &ServiceHub) -> bool {
    !hub.monitors().is_offline() && kylver_services::has_session_bus_env()
}

fn sync_state_from_hub(
    state_ref: &Arc<Mutex<WallpaperPickerState>>,
    hub: &ServiceHub,
    theme_override: Option<&str>,
    all_themes: bool,
) {
    let cfg = hub.snapshot().config.appearance;
    let wallpapers = hub.list_wallpapers(theme_override, all_themes);
    let out_info = hub.wallpaper_outputs();
    let dirs = hub
        .wallpaper_dirs()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let user_dirs: Vec<String> = hub
        .user_wallpaper_dirs()
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let primary_dir = user_dirs.first().cloned();
    let can_open_folder = primary_dir.is_some();
    let can_choose_image = can_open_folder && portal_ready(hub);
    let mode = WallpaperMode::parse_str(&out_info.mode).unwrap_or_else(|| hub.wallpaper_mode());

    let mut st = state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = st.reduce(WallpaperPickerAction::ConfigChanged {
        diffuse_backdrop: cfg.diffuse_backdrop,
        live_preview_on_navigate: cfg.live_preview_on_navigate,
    });
    let _ = st.reduce(WallpaperPickerAction::SyncWallpapers(wallpapers));
    let _ = st.reduce(WallpaperPickerAction::SyncOutputs {
        available: out_info.available,
        mode: Some(mode),
        outputs: out_info.outputs,
        mirrored: out_info.mirrored,
        default_wallpaper: out_info.default_wallpaper,
        span_wallpaper: out_info.span_wallpaper,
    });
    let _ = st.reduce(WallpaperPickerAction::SyncDirs {
        dirs,
        user_dirs,
        primary_dir,
        can_choose_image,
        can_open_folder,
    });
}

fn refresh_outputs_from_hub(state_ref: &Arc<Mutex<WallpaperPickerState>>, hub: &ServiceHub) {
    let out_info = hub.wallpaper_outputs();
    let mode = WallpaperMode::parse_str(&out_info.mode);
    let mut st = state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = st.reduce(WallpaperPickerAction::SyncOutputs {
        available: out_info.available,
        mode,
        outputs: out_info.outputs,
        mirrored: out_info.mirrored,
        default_wallpaper: out_info.default_wallpaper,
        span_wallpaper: out_info.span_wallpaper,
    });
}

fn execute_effects(effects: Vec<WallpaperPickerEffect>, ectx: &EffectCtx<'_>) {
    for effect in effects {
        execute_one_effect(effect, ectx);
    }
}

fn execute_one_effect(effect: WallpaperPickerEffect, ectx: &EffectCtx<'_>) {
    match effect {
        WallpaperPickerEffect::SetWallpaper { path, output, mode } => {
            run_set_wallpaper(&path, output.as_deref(), mode, ectx);
        }
        WallpaperPickerEffect::ApplyWallpaper {
            path,
            output,
            mode,
            keep_open,
        } => {
            run_apply_wallpaper(
                ApplyWallpaperRequest {
                    path: &path,
                    output: output.as_deref(),
                    mode,
                    keep_open,
                },
                ectx,
            );
        }
        WallpaperPickerEffect::ClearWallpaper { output } => {
            run_clear_wallpaper(output.as_deref(), ectx);
        }
        WallpaperPickerEffect::SetMode(mode) => run_set_mode(mode, ectx),
        WallpaperPickerEffect::RefreshOutputs => {
            if let Some(hub) = ectx.hub {
                refresh_outputs_from_hub(ectx.state_ref, hub);
            }
        }
        WallpaperPickerEffect::PrefetchThumbnails { paths, max_px } => {
            run_prefetch(paths, max_px, ectx);
        }
        WallpaperPickerEffect::ChooseImage => run_choose_image(ectx),
        WallpaperPickerEffect::OpenFolder => run_open_folder(ectx),
        WallpaperPickerEffect::AllowFallbackLater => {
            let _ = ectx
                .state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reduce(WallpaperPickerAction::AllowDirectFallback);
        }
        WallpaperPickerEffect::CloseModal { reason } => {
            if let Some(cb) = ectx.on_close_cb {
                cb(reason, ectx.dispatcher);
            }
        }
    }
}

fn run_set_wallpaper(
    path: &str,
    output: Option<&str>,
    mode: Option<WallpaperMode>,
    ectx: &EffectCtx<'_>,
) {
    let Some(hub) = ectx.hub else {
        return;
    };
    match hub.set_wallpaper_targeted(path, None, output, mode) {
        Ok(_) => ectx.dispatcher.dispatch(ShellAction::ReloadTheme),
        Err(err) => tracing::warn!(error = %err, "wallpaper picker preview failed"),
    }
}

struct ApplyWallpaperRequest<'a> {
    path: &'a str,
    output: Option<&'a str>,
    mode: Option<WallpaperMode>,
    keep_open: bool,
}

fn run_apply_wallpaper(req: ApplyWallpaperRequest<'_>, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    let result = hub.set_wallpaper_targeted(req.path, None, req.output, req.mode);
    let follow = match result {
        Ok(_) => {
            ectx.dispatcher.dispatch(ShellAction::ReloadTheme);
            ectx.state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reduce(WallpaperPickerAction::ApplySucceeded {
                    keep_open: req.keep_open,
                })
        }
        Err(err) => {
            tracing::warn!(error = %err, "wallpaper picker apply failed");
            ectx.state_ref
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .reduce(WallpaperPickerAction::ApplyFailed {
                    error: err.to_string(),
                })
        }
    };
    execute_effects(follow, ectx);
}

fn run_clear_wallpaper(output: Option<&str>, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    match hub.clear_wallpaper_targeted(output) {
        Ok(_) => ectx.dispatcher.dispatch(ShellAction::ReloadTheme),
        Err(err) => tracing::warn!(error = %err, "wallpaper picker clear failed"),
    }
}

fn run_set_mode(mode: WallpaperMode, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    match hub.set_wallpaper_mode(mode) {
        Ok(_) => ectx.dispatcher.dispatch(ShellAction::ReloadTheme),
        Err(err) => tracing::warn!(error = %err, "wallpaper picker set_mode failed"),
    }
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
            .reduce(WallpaperPickerAction::ThumbnailReady {
                source_path: ready.source_path.to_string_lossy().into_owned(),
                thumbnail_path: ready.thumbnail_path.to_string_lossy().into_owned(),
            });
        disp.dispatch(ShellAction::RequestRedraw);
    });
}

fn run_open_folder(ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    let Some(dir) = hub.primary_wallpaper_dir() else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_ok() {
        ectx.dispatcher
            .dispatch(ShellAction::OpenFile(dir.to_string_lossy().into_owned()));
    }
}

fn run_choose_image(ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    if !portal_ready(hub) {
        return;
    }
    let hub_clone = hub.clone();
    let st_clone = Arc::clone(ectx.state_ref);
    let disp = ectx.dispatcher.clone();
    hub.spawn_task(import_chosen_wallpaper(hub_clone, st_clone, disp));
}

async fn import_chosen_wallpaper(
    hub: ServiceHub,
    state_ref: Arc<Mutex<WallpaperPickerState>>,
    dispatcher: ShellDispatcher,
) {
    let token = format!("kylver_wp_native_{}", std::process::id());
    let Ok(Some(picked)) = kylver_services::choose_wallpaper_image_via_portal(&token).await else {
        return;
    };
    let import_hub = hub.clone();
    let Ok(Ok(dest)) = hub
        .spawn_blocking(move || import_hub.import_wallpaper(&picked))
        .await
    else {
        return;
    };
    let refreshed = hub.list_wallpapers(None, false);
    let _ = state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(WallpaperPickerAction::WallpaperImported {
            wallpapers: refreshed,
            path: Some(dest.to_string_lossy().into_owned()),
        });
    dispatcher.dispatch(ShellAction::RequestRedraw);
}
