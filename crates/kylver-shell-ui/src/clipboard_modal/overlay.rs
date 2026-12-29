// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kylver_kit::look::KylverLook;
use kylver_services::ServiceHub;
use kylver_shell_core::{
    ActiveModalState, ComponentHost, ShellAction, ShellDispatcher, SurfaceContext,
};
use rune::{El, Key, KeyEvent};

use super::preview_cache::PreviewCache;
use super::state::{ClipboardModalAction, ClipboardModalEffect, ClipboardModalState};
use super::view::{DispatchFn, ViewCtx, render_clipboard_modal, row_key};

const CLEAR_DISARM_DELAY: Duration = Duration::from_secs(5);

type CloseCallback = Arc<dyn Fn(&str, &ShellDispatcher) + Send + Sync>;

pub(super) struct EffectCtx<'a> {
    pub(super) state_ref: &'a Arc<Mutex<ClipboardModalState>>,
    pub(super) preview_cache: &'a PreviewCache,
    pub(super) hub: Option<&'a ServiceHub>,
    pub(super) active_modal: &'a ActiveModalState,
    pub(super) dispatcher: &'a ShellDispatcher,
    pub(super) on_close_cb: Option<&'a CloseCallback>,
}

pub struct ClipboardModalOverlay {
    state: Arc<Mutex<ClipboardModalState>>,
    preview_cache: PreviewCache,
    hub: Option<ServiceHub>,
    active_modal: ActiveModalState,
    dispatcher: ShellDispatcher,
    on_close_cb: Option<CloseCallback>,
}

impl std::fmt::Debug for ClipboardModalOverlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let opened = self.state.lock().map(|s| s.opened).unwrap_or(false);
        f.debug_struct("ClipboardModalOverlay")
            .field("opened", &opened)
            .finish_non_exhaustive()
    }
}

impl ClipboardModalOverlay {
    #[must_use]
    pub fn new(
        hub: Option<ServiceHub>,
        active_modal: ActiveModalState,
        dispatcher: ShellDispatcher,
    ) -> Self {
        let state = Arc::new(Mutex::new(ClipboardModalState::default()));
        if let Some(hub_ref) = &hub {
            subscribe_clipboard_updates(hub_ref, Arc::clone(&state), dispatcher.clone());
        }
        Self {
            state,
            preview_cache: PreviewCache::new(),
            hub,
            active_modal,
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
    pub fn state_handle(&self) -> Arc<Mutex<ClipboardModalState>> {
        Arc::clone(&self.state)
    }

    #[must_use]
    pub(crate) fn preview_cache(&self) -> PreviewCache {
        self.preview_cache.clone()
    }

    pub fn open(&self, args: &serde_json::Value) {
        let query = args
            .get("query")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(hub) = &self.hub {
            let snap = hub.snapshot();
            let entries = hub.clipboard().list();
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.config = snap.config.clipboard.normalized();
            let _ = st.reduce(ClipboardModalAction::Open { query });
            let _ = st.reduce(ClipboardModalAction::SyncEntries(entries));
        } else {
            self.dispatch_action(ClipboardModalAction::Open { query });
        }
    }

    pub fn close(&self, reason: &'static str) {
        self.dispatch_action(ClipboardModalAction::Close { reason });
    }

    pub fn handle_key(&self, key: &KeyEvent) -> Option<(bool, Option<String>)> {
        let action = map_key_event(key)?;
        self.dispatch_action(action);
        let reveal = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .selected_id()
                .map(|id| row_key(guard.selected + 1, &id))
        };
        Some((true, reveal))
    }

    pub fn dispatch_action(&self, action: ClipboardModalAction) {
        let effects = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(action);
        let ectx = EffectCtx {
            state_ref: &self.state,
            preview_cache: &self.preview_cache,
            hub: self.hub.as_ref(),
            active_modal: &self.active_modal,
            dispatcher: &self.dispatcher,
            on_close_cb: self.on_close_cb.as_ref(),
        };
        execute_effects(effects, &ectx);
    }

    #[must_use]
    pub fn render(&self, ctx: &SurfaceContext, look: &KylverLook) -> El {
        let cfg = ctx.snapshot.config.clipboard.normalized();
        if let Ok(mut st) = self.state.lock() {
            st.config = cfg;
        }
        let state_ref = Arc::clone(&self.state);
        let preview_cache = self.preview_cache.clone();
        let hub = self.hub.clone();
        let active_modal = self.active_modal.clone();
        let dispatcher = self.dispatcher.clone();
        let on_close_cb = self.on_close_cb.clone();
        let dispatch: DispatchFn = Arc::new(
            move |action: ClipboardModalAction, host: &mut ComponentHost| {
                let effects = state_ref
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reduce(action);
                let ectx = EffectCtx {
                    state_ref: &state_ref,
                    preview_cache: &preview_cache,
                    hub: hub.as_ref(),
                    active_modal: &active_modal,
                    dispatcher: &dispatcher,
                    on_close_cb: on_close_cb.as_ref(),
                };
                execute_effects(effects, &ectx);
                host.dispatch(ShellAction::RequestRedraw);
            },
        );
        let panel_style = kylver_kit::panel_ui::PanelStyle::from_look(look);
        render_clipboard_modal(&ViewCtx {
            look,
            preview_cache: &self.preview_cache,
            dispatcher: &self.dispatcher,
            output_size: ctx.output_size(),
            corner_radius: panel_style.corner_radius,
            dispatch,
            state_ref: &self.state,
        })
    }
}

fn subscribe_clipboard_updates(
    hub: &ServiceHub,
    state: Arc<Mutex<ClipboardModalState>>,
    dispatcher: ShellDispatcher,
) {
    hub.clipboard().subscribe(move |entries| {
        let mut guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.opened {
            return;
        }
        let _ = guard.reduce(ClipboardModalAction::SyncEntries(entries.to_vec()));
        drop(guard);
        dispatcher.dispatch(ShellAction::RequestRedraw);
    });
}

fn map_key_event(key: &KeyEvent) -> Option<ClipboardModalAction> {
    let no_mod = !key.mods.ctrl && !key.mods.alt && !key.mods.logo && !key.mods.cmd;
    if let Key::Text(text) = &key.key {
        return map_text_key(
            text,
            key.mods.ctrl && !key.mods.alt && !key.mods.logo && !key.mods.cmd,
            no_mod,
        );
    }
    map_non_text_key(&key.key, key.mods.shift)
}

fn map_text_key(text: &str, plain_ctrl: bool, no_mod: bool) -> Option<ClipboardModalAction> {
    if plain_ctrl {
        return map_ctrl_key(text);
    }
    no_mod.then(|| ClipboardModalAction::TypeText(text.to_owned()))
}

fn map_ctrl_key(text: &str) -> Option<ClipboardModalAction> {
    match text.to_ascii_lowercase().as_str() {
        "k" => Some(ClipboardModalAction::MoveUp),
        "j" | "n" => Some(ClipboardModalAction::MoveDown),
        "p" => Some(ClipboardModalAction::TogglePin { id: None }),
        "d" => Some(ClipboardModalAction::DeleteEntry { id: None }),
        "u" => Some(ClipboardModalAction::ClearQuery),
        _ => None,
    }
}

fn map_non_text_key(key: &Key, shift: bool) -> Option<ClipboardModalAction> {
    match key {
        Key::Escape => Some(ClipboardModalAction::Escape),
        Key::Up => Some(ClipboardModalAction::MoveUp),
        Key::Down => Some(ClipboardModalAction::MoveDown),
        Key::PageUp => Some(ClipboardModalAction::PageUp),
        Key::PageDown => Some(ClipboardModalAction::PageDown),
        Key::Home => Some(ClipboardModalAction::Home),
        Key::End => Some(ClipboardModalAction::End),
        Key::Enter => Some(ClipboardModalAction::Confirm),
        Key::Backspace => Some(ClipboardModalAction::Backspace),
        Key::Delete if shift => Some(ClipboardModalAction::TriggerClear {
            include_pinned: true,
        }),
        Key::Delete => Some(ClipboardModalAction::DeleteEntry { id: None }),
        _ => None,
    }
}

pub(super) fn execute_effects(effects: Vec<ClipboardModalEffect>, ectx: &EffectCtx<'_>) {
    for eff in effects {
        match eff {
            ClipboardModalEffect::PasteEntry { id } => execute_paste(&id, ectx),
            ClipboardModalEffect::CopyEntry { id } => execute_copy(&id, ectx),
            ClipboardModalEffect::TogglePin { id } => execute_toggle_pin(&id, ectx),
            ClipboardModalEffect::DeleteEntry { id } => execute_delete(&id, ectx),
            ClipboardModalEffect::ClearHistory { include_pinned } => {
                execute_clear(include_pinned, ectx);
            }
            ClipboardModalEffect::ArmClearTimer { generation } => {
                spawn_clear_disarm_timer(
                    Arc::clone(ectx.state_ref),
                    ectx.dispatcher.clone(),
                    generation,
                );
            }
            ClipboardModalEffect::CloseModal { reason } => {
                ectx.preview_cache.clear();
                if let Some(cb) = ectx.on_close_cb {
                    cb(reason, ectx.dispatcher);
                }
            }
        }
    }
}

fn execute_paste(id: &str, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        dispatch_paste_succeeded(ectx);
        return;
    };
    if let Err(err) = hub.clipboard().copy_entry(id) {
        tracing::warn!(entry_id = id, error = %err, "clipboard copy failed; keeping modal open");
        let _ = ectx
            .state_ref
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(ClipboardModalAction::ActionFailed(
                "Could not copy entry to clipboard".to_owned(),
            ));
        return;
    }
    let target_id = ectx.active_modal.target_window_id();
    let target_alive = target_id.is_some_and(|tid| {
        hub.snapshot()
            .compositor
            .raw()
            .windows
            .iter()
            .any(|w| w.id == tid && !w.stashed)
    });
    // `wl-copy` exits after roundtripping `set_selection`; close modal first to drop keyboard grab.
    dispatch_paste_succeeded(ectx);
    if let Some(window_id) = target_id.filter(|_| target_alive) {
        ectx.dispatcher.dispatch(ShellAction::PasteToWindow {
            window_id,
            entry_id: id.to_owned(),
        });
    }
}

fn dispatch_paste_succeeded(ectx: &EffectCtx<'_>) {
    let follow_up = ectx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(ClipboardModalAction::PasteSucceeded);
    execute_effects(follow_up, ectx);
}

fn execute_copy(id: &str, ectx: &EffectCtx<'_>) {
    let Some(hub) = ectx.hub else {
        return;
    };
    if let Err(err) = hub.clipboard().copy_entry(id) {
        tracing::warn!(entry_id = id, error = %err, "clipboard copy failed");
        let _ = ectx
            .state_ref
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reduce(ClipboardModalAction::ActionFailed(
                "Could not copy entry to clipboard".to_owned(),
            ));
    }
}

fn apply_state_action(ectx: &EffectCtx<'_>, action: ClipboardModalAction) {
    let _ = ectx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reduce(action);
}

fn run_hub_mutation<T>(
    ectx: &EffectCtx<'_>,
    meta: (&'static str, &'static str),
    f: impl FnOnce(&ServiceHub) -> Result<Option<T>, kylver_services::ServiceError>,
    on_ok: impl FnOnce(T) -> ClipboardModalAction,
) {
    let (op, err_msg) = meta;
    let Some(hub) = ectx.hub else {
        return;
    };
    match f(hub) {
        Ok(Some(val)) => apply_state_action(ectx, on_ok(val)),
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(op, error = %err, "clipboard mutation failed");
            apply_state_action(ectx, ClipboardModalAction::ActionFailed(err_msg.to_owned()));
        }
    }
}

fn execute_toggle_pin(id: &str, ectx: &EffectCtx<'_>) {
    let id_owned = id.to_owned();
    run_hub_mutation(
        ectx,
        ("toggle_pin", "Could not update pin state"),
        |hub| hub.clipboard().toggle_pin(id).map(Some),
        move |pinned| ClipboardModalAction::PinUpdated {
            id: id_owned,
            pinned,
        },
    );
}

fn execute_delete(id: &str, ectx: &EffectCtx<'_>) {
    let id_owned = id.to_owned();
    run_hub_mutation(
        ectx,
        ("delete", "Could not delete clipboard entry"),
        |hub| hub.clipboard().delete_entry(id).map(|ok| ok.then_some(())),
        move |()| ClipboardModalAction::EntryDeleted { id: id_owned },
    );
}

fn execute_clear(include_pinned: bool, ectx: &EffectCtx<'_>) {
    run_hub_mutation(
        ectx,
        ("clear", "Could not clear clipboard history"),
        |hub| hub.clipboard().clear_with_options(include_pinned).map(Some),
        move |()| ClipboardModalAction::HistoryCleared { include_pinned },
    );
}

fn spawn_clear_disarm_timer(
    state: Arc<Mutex<ClipboardModalState>>,
    dispatcher: ShellDispatcher,
    generation: u64,
) {
    let _ = std::thread::Builder::new()
        .name("kylver-clip-disarm".to_owned())
        .spawn(move || {
            std::thread::sleep(CLEAR_DISARM_DELAY);
            let changed = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let before = guard.clear_confirm;
                let _ = guard.reduce(ClipboardModalAction::ClearTimerFired { generation });
                before && !guard.clear_confirm
            };
            if changed {
                dispatcher.dispatch(ShellAction::RequestRedraw);
            }
        });
}
