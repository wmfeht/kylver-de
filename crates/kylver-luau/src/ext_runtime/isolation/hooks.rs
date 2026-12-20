// SPDX-License-Identifier: MIT

//! Panic-contained, non-blocking event, action, IPC, surface, and modal invocation methods for
//! [`ExtensionHandle`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread;

use serde::Serialize;

use crate::error::LuauError;
use crate::ext_api::check_topic_capability;
use crate::view_node::ViewNode;

use super::ExtensionHandle;
use crate::ext_runtime::callbacks::{
    IpcRequest, Update, apply_update_to_instance, finish_callback,
};
use crate::ext_runtime::events::deliver_event_to_instance;
use crate::ext_runtime::modal::{modal_hook_on_instance, open_outcome};
use crate::ext_runtime::render::{Surface, render_surface_on_instance};
use crate::ext_runtime::{
    ExtensionStatus, ModalCtx, ModalOpenOutcome, OverlayCtx, PanelCtx, panic_message,
    split_lua_error, to_lua_value,
};

impl ExtensionHandle {
    /// Delivers a topic event synchronously on this extension's private mutex (panic-contained).
    pub fn deliver_event(&self, topic: &str, payload: &serde_json::Value) -> bool {
        if check_topic_capability(topic, |cap| self.manifest.has_capability(cap)).is_err() {
            return false;
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = self.lock_instance();
            if !matches!(ext.status, ExtensionStatus::Active) {
                return false;
            }
            let (changed, timed_out) = deliver_event_to_instance(
                &mut ext,
                topic,
                payload,
                self.interrupt_budget,
                self.wall_budget,
            );
            let mut health = self.lock_health();
            health.sync_from(&ext);
            if timed_out {
                health.mark_stale(format!("event '{topic}' timed out"));
            }
            changed
        }));
        match result {
            Ok(changed) => changed,
            Err(payload) => {
                self.record_panic("deliver_event", &panic_message(payload.as_ref()));
                true
            }
        }
    }

    /// Schedules an event on an isolated per-widget worker if idle, or coalesces it into the
    /// bounded pending map when an earlier update for this widget is still running.
    pub fn spawn_event_if_idle(
        &self,
        topic: String,
        payload: serde_json::Value,
        on_complete: impl Fn(bool) + Send + Sync + 'static,
    ) -> bool {
        self.spawn_events_if_idle(vec![(topic, payload)], on_complete)
    }

    /// Schedules a batch of events for a single extension in order on its isolated worker, or
    /// coalesces them into the bounded pending map if an earlier job is still running.
    ///
    /// Re-checks `pending_events` after releasing the in-flight slot so events enqueued across
    /// the release boundary are never stranded.
    pub fn spawn_events_if_idle(
        &self,
        events: Vec<(String, serde_json::Value)>,
        on_complete: impl Fn(bool) + Send + Sync + 'static,
    ) -> bool {
        let subscribed: Vec<(String, serde_json::Value)> = events
            .into_iter()
            .filter(|(topic, _)| self.subscribes_to(topic))
            .collect();
        if subscribed.is_empty() {
            return false;
        }
        let Some(guard) = self.try_acquire_in_flight() else {
            for (topic, payload) in subscribed {
                self.enqueue_pending_event(topic, payload);
            }
            return false;
        };
        // Merge the incoming batch into `pending_events` before draining so any older payload
        // stranded during a prior click/render is overwritten by the newer payload for that topic.
        for (topic, payload) in subscribed {
            self.enqueue_pending_event(topic, payload);
        }
        let batch = self.take_pending_events();
        if batch.is_empty() {
            drop(guard);
            return false;
        }
        let worker_handle = self.clone();
        let on_complete = Arc::new(on_complete);
        let thread_name = format!("kylver-ev-{}", self.id);
        let spawned = thread::Builder::new().name(thread_name).spawn(move || {
            drain_event_batch(worker_handle, guard, batch, on_complete);
        });
        if let Err(err) = spawned {
            tracing::warn!(
                extension = %self.id,
                error = %err,
                "failed to spawn isolated event worker for extension"
            );
            return false;
        }
        true
    }

    /// Dispatches a UI action synchronously on this extension's private mutex (panic-contained).
    ///
    /// # Errors
    /// Returns [`LuauError::InterruptTimeout`] or [`LuauError::ExtensionRuntime`].
    pub fn dispatch_action(
        &self,
        action_id: &str,
        payload: serde_json::Value,
    ) -> Result<(), LuauError> {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = self.lock_instance();
            let res = apply_update_to_instance(
                &mut ext,
                &self.id,
                Update::Action(action_id, payload),
                self.interrupt_budget,
                self.wall_budget,
            );
            let mut health = self.lock_health();
            health.sync_from(&ext);
            if matches!(res, Err(LuauError::InterruptTimeout { .. })) {
                health.mark_stale(format!("action '{action_id}' timed out"));
            }
            res
        }));
        self.unwrap_runtime_result("on_action", result)
    }

    /// Dispatches a UI action asynchronously on an isolated worker without blocking the UI thread.
    /// Returns `false` if this extension is already running a stalled/in-flight update.
    pub fn dispatch_action_nonblocking(
        &self,
        action_id: String,
        payload: serde_json::Value,
        on_complete: impl FnOnce() + Send + 'static,
    ) -> bool {
        let Some(guard) = self.try_acquire_in_flight() else {
            tracing::debug!(
                extension = %self.id,
                action = %action_id,
                "dropping overlapping action while extension update is still in flight"
            );
            return false;
        };
        let worker_handle = self.clone();
        let thread_name = format!("kylver-act-{}", self.id);
        let spawned = thread::Builder::new().name(thread_name).spawn(move || {
            let _in_flight = guard;
            let ok = worker_handle.dispatch_action(&action_id, payload).is_ok();
            drop(_in_flight);
            if ok || worker_handle.is_stale() {
                on_complete();
            }
        });
        spawned.is_ok()
    }

    /// Runs a UI action on an isolated worker, waiting up to `wait_budget` so healthy clicks and
    /// hovers land on the current frame while stalled actions never freeze the shell.
    ///
    /// Returns `true` if the action completed successfully within `wait_budget`. On timeout,
    /// marks the widget stale, leaves the single in-flight worker running, and calls
    /// `on_complete` when it eventually finishes.
    pub fn dispatch_action_with_timeout(
        &self,
        action_id: String,
        payload: serde_json::Value,
        wait_budget: std::time::Duration,
        on_complete: impl FnOnce() + Send + 'static,
    ) -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        let Some(guard) = self.try_acquire_in_flight() else {
            tracing::debug!(
                extension = %self.id,
                action = %action_id,
                "dropping overlapping action while extension update is still in flight"
            );
            return false;
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_worker = Arc::clone(&timed_out);
        let worker_handle = self.clone();
        let thread_name = format!("kylver-act-{}", self.id);
        let spawned = thread::Builder::new().name(thread_name).spawn(move || {
            let ok = worker_handle.dispatch_action(&action_id, payload).is_ok();
            let timed_out_now = timed_out_worker.load(Ordering::Acquire);
            drop(guard);
            let _ = tx.send(ok);
            finish_timed_worker(
                &worker_handle,
                timed_out_now,
                ok || worker_handle.is_stale(),
                on_complete,
            );
        });
        if let Err(err) = spawned {
            self.mark_stale(format!("failed to spawn action worker: {err}"));
            return false;
        }
        if let Ok(ok) = rx.recv_timeout(wait_budget) {
            return ok;
        }
        timed_out.store(true, Ordering::Release);
        self.mark_stale(format!(
            "action timed out after {}ms",
            wait_budget.as_millis()
        ));
        false
    }

    /// Attempts a non-blocking `on_action` call without waiting on an in-flight VM.
    ///
    /// # Errors
    /// Returns [`LuauError`] if the action itself errors or times out.
    pub fn try_dispatch_action(
        &self,
        action_id: &str,
        payload: serde_json::Value,
    ) -> Result<bool, LuauError> {
        let Some(_guard) = self.try_acquire_in_flight() else {
            return Ok(false);
        };
        let Ok(mut ext) = self.instance.try_lock() else {
            return Ok(false);
        };
        let res = catch_unwind(AssertUnwindSafe(|| {
            let outcome = apply_update_to_instance(
                &mut ext,
                &self.id,
                Update::Action(action_id, payload),
                self.interrupt_budget,
                self.wall_budget,
            );
            self.sync_health_from(&ext);
            outcome
        }));
        self.unwrap_runtime_result("on_action", res).map(|()| true)
    }

    /// Delivers `on_config_changed` synchronously on this extension's private mutex.
    ///
    /// # Errors
    /// Returns [`LuauError::InterruptTimeout`] or [`LuauError::ExtensionRuntime`].
    pub fn on_config_changed(&self, new_config: serde_json::Value) -> Result<(), LuauError> {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = self.lock_instance();
            let res = apply_update_to_instance(
                &mut ext,
                &self.id,
                Update::Config(new_config),
                self.interrupt_budget,
                self.wall_budget,
            );
            self.sync_health_from(&ext);
            res
        }));
        self.unwrap_runtime_result("on_config_changed", result)
    }

    /// Dispatches an IPC command synchronously on this extension's private mutex.
    ///
    /// # Errors
    /// Returns [`LuauError::IpcTargetNotFound`], [`LuauError::InterruptTimeout`], or
    /// [`LuauError::ExtensionRuntime`].
    pub fn on_ipc(
        &self,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, LuauError> {
        self.invoke_ipc(target, action, args, false)
    }

    /// Dispatches an IPC command without blocking if this extension's VM is currently busy.
    ///
    /// # Errors
    /// Returns [`LuauError`] on re-entrancy, busy VM, timeout, or runtime failure.
    pub fn try_on_ipc(
        &self,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value, LuauError> {
        self.invoke_ipc(target, action, args, true)
    }

    /// Non-blocking panel render returning a compact stale badge if the widget VM is busy.
    pub fn try_render_panel(&self, panel_ctx: &PanelCtx) -> Option<ViewNode> {
        self.try_render_surface(Surface::Panel, "render_panel", panel_ctx, true)
    }

    /// Non-blocking HUD render returning `None` if the widget VM is busy.
    pub fn try_render_hud(&self, overlay_ctx: &OverlayCtx) -> Option<ViewNode> {
        self.try_render_surface(Surface::Hud, "render_hud", overlay_ctx, false)
    }

    /// Non-blocking modal render returning a compact stale badge if the widget VM is busy.
    pub fn try_render_modal(&self, ctx: &ModalCtx) -> Option<ViewNode> {
        self.try_render_surface(Surface::Modal, "render_modal", ctx, true)
    }

    /// Invokes a modal's `on_open` hook on its private mutex (panic-contained).
    pub fn on_modal_open(
        &self,
        args: serde_json::Value,
        ctx: &ModalCtx,
    ) -> Option<ModalOpenOutcome> {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = self.lock_instance();
            let out = modal_hook_on_instance(
                &mut ext,
                "on_open",
                self.interrupt_budget,
                self.wall_budget,
                |hook| {
                    let lua_args =
                        to_lua_value(hook.lua, &args).map_err(|e| split_lua_error(&e, false))?;
                    let lua_ctx =
                        to_lua_value(hook.lua, ctx).map_err(|e| split_lua_error(&e, false))?;
                    let guard = hook.guard();
                    let ret = hook
                        .function
                        .call::<mlua::Value>((hook.state, lua_args, lua_ctx))
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                    guard.check_timeout()?;
                    open_outcome(ret, &guard)
                },
            );
            self.sync_health_from(&ext);
            out
        }));
        result.unwrap_or_else(|payload| {
            self.record_panic("on_modal_open", &panic_message(payload.as_ref()));
            None
        })
    }

    /// Invokes a modal's `on_close` hook without blocking if its VM is currently stuck.
    pub fn try_on_modal_close(&self, reason: &str) {
        let Ok(mut ext) = self.instance.try_lock() else {
            return;
        };
        let res = catch_unwind(AssertUnwindSafe(|| {
            let _ = modal_hook_on_instance(
                &mut ext,
                "on_close",
                self.interrupt_budget,
                self.wall_budget,
                |hook| {
                    let guard = hook.guard();
                    hook.function
                        .call::<()>((hook.state, reason))
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                    guard.check_timeout()
                },
            );
            self.sync_health_from(&ext);
        }));
        if let Err(payload) = res {
            self.record_panic("on_modal_close", &panic_message(payload.as_ref()));
        }
    }

    /// Dispatches a keyboard event to a modal without blocking if its VM is currently stuck.
    pub fn try_on_modal_key_with_reveal(
        &self,
        key_event: serde_json::Value,
    ) -> (bool, Option<String>) {
        let Ok(mut ext) = self.instance.try_lock() else {
            return (false, None);
        };
        let res = catch_unwind(AssertUnwindSafe(|| {
            let out = modal_hook_on_instance(
                &mut ext,
                "on_key",
                self.interrupt_budget,
                self.wall_budget,
                |hook| {
                    let lua_event = to_lua_value(hook.lua, &key_event)
                        .map_err(|e| split_lua_error(&e, false))?;
                    let guard = hook.guard();
                    let (ret, target) = hook
                        .function
                        .call::<(mlua::Value, mlua::Value)>((hook.state, lua_event))
                        .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                    guard.check_timeout()?;
                    let reveal = match target {
                        mlua::Value::String(key) => key.to_str().ok().map(|s| s.to_owned()),
                        _ => None,
                    };
                    Ok((matches!(ret, mlua::Value::Boolean(true)), reveal))
                },
            )
            .unwrap_or_default();
            self.sync_health_from(&ext);
            out
        }));
        res.unwrap_or_else(|payload| {
            self.record_panic("on_modal_key", &panic_message(payload.as_ref()));
            (false, None)
        })
    }

    fn try_render_surface<C: Serialize>(
        &self,
        surface: Surface,
        op: &str,
        ctx: &C,
        badge_when_busy: bool,
    ) -> Option<ViewNode> {
        let Ok(mut ext) = self.instance.try_lock() else {
            if !badge_when_busy {
                return None;
            }
            let reason = self
                .stale_reason()
                .unwrap_or_else(|| "widget busy".to_owned());
            return Some(ViewNode::stale_badge(&self.id, &reason));
        };
        let out = catch_unwind(AssertUnwindSafe(|| {
            let node = render_surface_on_instance(
                &mut ext,
                &self.id,
                surface,
                ctx,
                self.interrupt_budget,
                self.wall_budget,
            );
            self.sync_health_from(&ext);
            node
        }));
        out.unwrap_or_else(|payload| {
            let msg = panic_message(payload.as_ref());
            self.record_panic(op, &msg);
            Some(ViewNode::error_badge(&self.id, &msg))
        })
    }

    fn invoke_ipc(
        &self,
        target: &str,
        action: &str,
        args: Vec<serde_json::Value>,
        non_blocking: bool,
    ) -> Result<serde_json::Value, LuauError> {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = if non_blocking {
                self.instance
                    .try_lock()
                    .map_err(|_| LuauError::ExtensionRuntime {
                        extension_id: self.id.to_string(),
                        message: "extension is currently busy".to_owned(),
                        traceback: String::new(),
                    })?
            } else {
                self.lock_instance()
            };
            match &ext.status {
                ExtensionStatus::Disabled => {
                    return Err(LuauError::IpcTargetNotFound(target.to_owned()));
                }
                ExtensionStatus::Error { message, traceback } => {
                    return Err(LuauError::ExtensionRuntime {
                        extension_id: self.id.to_string(),
                        message: message.clone(),
                        traceback: traceback.clone(),
                    });
                }
                ExtensionStatus::Active => {}
            }
            let Some(lua) = ext.lua.as_ref() else {
                return Ok(serde_json::Value::Null);
            };
            let call_res = IpcRequest {
                target,
                action,
                args,
            }
            .invoke(
                lua,
                &ext.interrupt_budget,
                self.interrupt_budget,
                self.wall_budget,
            );
            let res = finish_callback(&mut ext, &self.id, self.interrupt_budget, call_res);
            self.sync_health_from(&ext);
            res
        }));
        self.unwrap_runtime_result("on_ipc", result)
    }

    fn unwrap_runtime_result<T>(
        &self,
        op: &str,
        result: std::thread::Result<Result<T, LuauError>>,
    ) -> Result<T, LuauError> {
        match result {
            Ok(res) => res,
            Err(payload) => {
                let msg = panic_message(payload.as_ref());
                self.record_panic(op, &msg);
                Err(LuauError::ExtensionRuntime {
                    extension_id: self.id.to_string(),
                    message: msg,
                    traceback: String::new(),
                })
            }
        }
    }
    pub(super) fn kick_pending_events(&self, on_complete: impl Fn(bool) + Send + Sync + 'static) {
        if self.is_stale() || !self.has_pending_events() {
            return;
        }
        let Some(guard) = self.try_acquire_in_flight() else {
            return;
        };
        let batch = self.take_pending_events();
        if batch.is_empty() {
            drop(guard);
            return;
        }
        let worker_handle = self.clone();
        let on_complete = Arc::new(on_complete);
        let thread_name = format!("kylver-ev-{}", self.id);
        let _ = thread::Builder::new().name(thread_name).spawn(move || {
            drain_event_batch(worker_handle, guard, batch, on_complete);
        });
    }
}

pub(super) fn finish_timed_worker(
    handle: &ExtensionHandle,
    timed_out: bool,
    notify_on_timeout: bool,
    on_complete: impl FnOnce() + Send + 'static,
) {
    if timed_out {
        if notify_on_timeout {
            on_complete();
        }
        return;
    }
    if !handle.is_stale() && handle.has_pending_events() {
        let cb = std::sync::Mutex::new(Some(on_complete));
        handle.kick_pending_events(move |changed| {
            if changed
                && let Some(f) = cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
            {
                f();
            }
        });
    }
}

fn drain_event_batch(
    handle: ExtensionHandle,
    mut guard: super::InFlightGuard,
    mut batch: Vec<(String, serde_json::Value)>,
    on_complete: Arc<dyn Fn(bool) + Send + Sync>,
) {
    let mut any_changed = false;
    loop {
        for (topic, payload) in batch {
            any_changed |= handle.deliver_event(&topic, &payload);
            if handle.is_stale() {
                break;
            }
        }
        if handle.is_stale() {
            drop(guard);
            on_complete(any_changed);
            return;
        }
        let next = handle.take_pending_events();
        if !next.is_empty() {
            batch = next;
            continue;
        }
        drop(guard);
        // Re-check after releasing `in_flight` so an event enqueued right before drop is never
        // stranded until some unrelated future event arrives.
        if handle.has_pending_events()
            && let Some(reacquired) = handle.try_acquire_in_flight()
        {
            guard = reacquired;
            let retry = handle.take_pending_events();
            if !retry.is_empty() {
                batch = retry;
                continue;
            }
            drop(guard);
        }
        on_complete(any_changed);
        return;
    }
}
