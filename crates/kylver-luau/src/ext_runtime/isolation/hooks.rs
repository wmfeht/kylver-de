// SPDX-License-Identifier: MIT

//! Panic-contained, non-blocking event, action, IPC, surface, and modal invocation methods for
//! [`ExtensionHandle`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::error::LuauError;
use crate::ext_api::check_topic_capability;
use crate::ext_manifest::ExtensionKind;
use crate::view_node::ViewNode;

use super::{DEFAULT_BAR_RENDER_WAIT, ExtensionHandle};
use crate::ext_runtime::callbacks::{
    IpcRequest, Update, apply_update_to_instance, finish_callback,
};
use crate::ext_runtime::events::deliver_event_to_instance;
use crate::ext_runtime::modal::{modal_hook_on_instance, open_outcome};
use crate::ext_runtime::render::{Surface, render_surface_on_instance};
use crate::ext_runtime::{
    ExtensionInstance, ExtensionStatus, ModalCtx, ModalOpenOutcome, OverlayCtx, PanelCtx,
    panic_message, split_lua_error, to_lua_value,
};

const WORKER_RUNNING: u8 = 0;
const WORKER_DONE: u8 = 1;
const WORKER_TIMED_OUT: u8 = 2;

pub(super) struct TimedWorkerState {
    phase: AtomicU8,
}

impl TimedWorkerState {
    pub(super) fn new() -> Self {
        Self {
            phase: AtomicU8::new(WORKER_RUNNING),
        }
    }

    pub(super) fn complete_worker(&self) -> bool {
        match self.phase.compare_exchange(
            WORKER_RUNNING,
            WORKER_DONE,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => false,
            Err(WORKER_TIMED_OUT) => true,
            Err(other) => {
                debug_assert_eq!(other, WORKER_TIMED_OUT);
                false
            }
        }
    }

    pub(super) fn timeout_caller(&self) -> bool {
        self.phase
            .compare_exchange(
                WORKER_RUNNING,
                WORKER_TIMED_OUT,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

pub(super) enum TimedWorkerOutcome<T> {
    Ready(T),
    TimedOut(String),
    SpawnFailed(std::io::Error),
}

pub(super) struct TimedWorkerRequest<Work> {
    pub(super) handle: ExtensionHandle,
    pub(super) guard: super::InFlightGuard,
    pub(super) thread_name: String,
    pub(super) wait_budget: Duration,
    pub(super) timeout_label: &'static str,
    pub(super) work: Work,
    pub(super) on_complete: Arc<dyn Fn() + Send + Sync>,
}

pub(super) fn run_timed_worker<T, Work>(req: TimedWorkerRequest<Work>) -> TimedWorkerOutcome<T>
where
    T: Send + 'static,
    Work: FnOnce(&ExtensionHandle) -> (T, bool) + Send + 'static,
{
    let TimedWorkerRequest {
        handle,
        guard,
        thread_name,
        wait_budget,
        timeout_label,
        work,
        on_complete,
    } = req;
    let (tx, rx) = mpsc::sync_channel(1);
    let state = Arc::new(TimedWorkerState::new());
    let worker_state = Arc::clone(&state);
    let worker_handle = handle.clone();
    let worker_on_complete = Arc::clone(&on_complete);
    let spawned = thread::Builder::new().name(thread_name).spawn(move || {
        let (value, clear_stale_if_late) = work(&worker_handle);
        // Complete phase and clear stale while still holding `guard` so a newer worker cannot
        // start, time out, and have its active stale flag wiped by this worker's late cleanup.
        let timed_out_now = {
            let mut health = worker_handle.lock_health();
            let late = worker_state.complete_worker();
            if late && clear_stale_if_late {
                health.clear_stale();
            }
            late
        };
        // Release in-flight before waking the caller or kicking pending work so follow-up calls
        // never observe a finished worker as still busy.
        drop(guard);
        // A caller that observes `DONE` in `timeout_caller` blocks on `rx.recv()` until this send
        // completes, and a caller woken by `recv_timeout` also sees `guard` already dropped.
        let _ = tx.send(value);
        finish_timed_worker(&worker_handle, timed_out_now, worker_on_complete);
    });
    if let Err(err) = spawned {
        return TimedWorkerOutcome::SpawnFailed(err);
    }
    if let Ok(value) = rx.recv_timeout(wait_budget) {
        return TimedWorkerOutcome::Ready(value);
    }
    let reason = format!(
        "{timeout_label} timed out after {}ms",
        wait_budget.as_millis()
    );
    let won_timeout = {
        let mut health = handle.lock_health();
        if state.timeout_caller() {
            health.mark_stale(reason.clone());
            true
        } else {
            false
        }
    };
    if !won_timeout && let Ok(value) = rx.recv() {
        return TimedWorkerOutcome::Ready(value);
    }
    TimedWorkerOutcome::TimedOut(reason)
}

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
        let acquired = self.try_acquire_in_flight();
        self.spawn_events_with_initial_guard(acquired, subscribed, on_complete)
    }

    fn spawn_events_with_initial_guard(
        &self,
        acquired: Option<super::InFlightGuard>,
        events: Vec<(String, serde_json::Value)>,
        on_complete: impl Fn(bool) + Send + Sync + 'static,
    ) -> bool {
        // Merge incoming events into `pending_events` before draining so any older payload
        // stranded during a prior click/render is overwritten by the newer payload for that topic.
        for (topic, payload) in events {
            self.enqueue_pending_event(topic, payload);
        }
        // Re-check `try_acquire_in_flight` after enqueueing to close the TOCTOU window where
        // the active worker exited right between the first attempt and enqueue.
        let Some(guard) = acquired.or_else(|| self.try_acquire_in_flight()) else {
            return false;
        };
        self.spawn_pending_worker(guard, on_complete)
    }

    /// Schedules a latest-wins `on_config_changed` update on this extension's isolated worker if
    /// idle, or stores it in the pending config slot to be drained as soon as the active job ends.
    pub fn spawn_config_if_idle(
        &self,
        new_config: serde_json::Value,
        on_complete: impl Fn(bool) + Send + Sync + 'static,
    ) -> bool {
        let acquired = self.try_acquire_in_flight();
        self.enqueue_pending_config(new_config);
        let Some(guard) = acquired.or_else(|| self.try_acquire_in_flight()) else {
            return false;
        };
        self.spawn_pending_worker(guard, on_complete)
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
            self.record_update_health(&ext, &format!("action '{action_id}' timed out"), &res);
            res
        }));
        self.unwrap_runtime_result("on_action", result)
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
        wait_budget: Duration,
        on_complete: impl Fn() + Send + Sync + 'static,
    ) -> bool {
        let deadline = Instant::now() + wait_budget;
        let Some(guard) = self.try_acquire_in_flight_until(deadline) else {
            tracing::debug!(
                extension = %self.id,
                action = %action_id,
                "dropping overlapping action while extension update is still in flight"
            );
            return false;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            drop(guard);
            tracing::debug!(
                extension = %self.id,
                action = %action_id,
                "dropping overlapping action after exhausting wait budget"
            );
            return false;
        }
        let req = TimedWorkerRequest {
            handle: self.clone(),
            guard,
            thread_name: format!("kylver-act-{}", self.id),
            wait_budget: remaining,
            timeout_label: "action",
            work: move |handle: &ExtensionHandle| {
                let ok = handle.dispatch_action(&action_id, payload).is_ok();
                let clear_stale = ok && matches!(handle.status(), ExtensionStatus::Active);
                (ok, clear_stale)
            },
            on_complete: Arc::new(on_complete),
        };
        match run_timed_worker(req) {
            TimedWorkerOutcome::Ready(ok) => ok,
            TimedWorkerOutcome::TimedOut(_) => false,
            TimedWorkerOutcome::SpawnFailed(err) => {
                self.mark_stale(format!("failed to spawn action worker: {err}"));
                false
            }
        }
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
            self.record_update_health(&ext, &format!("action '{action_id}' timed out"), &outcome);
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
            self.record_update_health(&ext, "config update timed out", &res);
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
        self.render_panel_with_timeout(panel_ctx, DEFAULT_BAR_RENDER_WAIT, || {})
    }

    /// Renders a panel on an isolated worker bounded by `wait_budget`, returning a stale badge on
    /// timeout and invoking `on_complete` when the worker finishes.
    pub fn render_panel_with_timeout(
        &self,
        panel_ctx: &PanelCtx,
        wait_budget: Duration,
        on_complete: impl Fn() + Send + Sync + 'static,
    ) -> Option<ViewNode> {
        self.render_surface_with_timeout(
            Surface::Panel,
            "render_panel",
            panel_ctx.clone(),
            true,
            wait_budget,
            on_complete,
        )
    }

    /// Non-blocking HUD render returning `None` if the widget VM is busy.
    pub fn try_render_hud(&self, overlay_ctx: &OverlayCtx) -> Option<ViewNode> {
        self.render_hud_with_timeout(overlay_ctx, DEFAULT_BAR_RENDER_WAIT, || {})
    }

    /// Renders a HUD overlay on an isolated worker bounded by `wait_budget`, returning `None` on
    /// timeout and invoking `on_complete` when the worker finishes.
    pub fn render_hud_with_timeout(
        &self,
        overlay_ctx: &OverlayCtx,
        wait_budget: Duration,
        on_complete: impl Fn() + Send + Sync + 'static,
    ) -> Option<ViewNode> {
        self.render_surface_with_timeout(
            Surface::Hud,
            "render_hud",
            overlay_ctx.clone(),
            false,
            wait_budget,
            on_complete,
        )
    }

    /// Non-blocking modal render returning a compact stale badge if the widget VM is busy.
    pub fn try_render_modal(&self, ctx: &ModalCtx) -> Option<ViewNode> {
        self.render_modal_with_timeout(ctx, DEFAULT_BAR_RENDER_WAIT, || {})
    }

    /// Renders a modal on an isolated worker bounded by `wait_budget`, returning a stale badge on
    /// timeout and invoking `on_complete` when the worker finishes.
    pub fn render_modal_with_timeout(
        &self,
        ctx: &ModalCtx,
        wait_budget: Duration,
        on_complete: impl Fn() + Send + Sync + 'static,
    ) -> Option<ViewNode> {
        self.render_surface_with_timeout(
            Surface::Modal,
            "render_modal",
            ctx.clone(),
            true,
            wait_budget,
            on_complete,
        )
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

    fn render_surface_with_timeout<C>(
        &self,
        surface: Surface,
        op: &'static str,
        ctx: C,
        badge_when_busy: bool,
        wait_budget: Duration,
        on_complete: impl Fn() + Send + Sync + 'static,
    ) -> Option<ViewNode>
    where
        C: Serialize + Send + 'static,
    {
        let deadline = Instant::now() + wait_budget;
        let Some(guard) = self.try_acquire_in_flight_until(deadline) else {
            return self.busy_surface_fallback(badge_when_busy, "update in progress");
        };
        if let Some(fast) = self.try_surface_fast_status(surface) {
            drop(guard);
            return fast;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            drop(guard);
            return self.busy_surface_fallback(badge_when_busy, "update in progress");
        }
        let req = TimedWorkerRequest {
            handle: self.clone(),
            guard,
            thread_name: format!("kylver-ui-{}", self.id),
            wait_budget: remaining,
            timeout_label: op,
            work: move |handle: &ExtensionHandle| handle.render_surface_sync(surface, op, &ctx),
            on_complete: Arc::new(on_complete),
        };
        match run_timed_worker(req) {
            TimedWorkerOutcome::Ready(node) => node,
            TimedWorkerOutcome::TimedOut(reason) => {
                self.busy_surface_fallback(badge_when_busy, &reason)
            }
            TimedWorkerOutcome::SpawnFailed(err) => {
                let reason = format!("failed to spawn {op} worker: {err}");
                self.mark_stale(&reason);
                self.busy_surface_fallback(badge_when_busy, &reason)
            }
        }
    }

    fn try_acquire_in_flight_until(&self, deadline: Instant) -> Option<super::InFlightGuard> {
        loop {
            if let Some(guard) = self.try_acquire_in_flight() {
                return Some(guard);
            }
            if self.is_stale() || Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn try_surface_fast_status(&self, surface: Surface) -> Option<Option<ViewNode>> {
        let Ok(ext) = self.instance.try_lock() else {
            return None;
        };
        if matches!(surface, Surface::Modal) && !ext.manifest.has_kind(ExtensionKind::Modal) {
            return Some(None);
        }
        match &ext.status {
            ExtensionStatus::Disabled => Some(None),
            ExtensionStatus::Error { message, .. } => {
                Some(Some(ViewNode::error_badge(&self.id, message)))
            }
            ExtensionStatus::Active => None,
        }
    }

    fn render_surface_sync<C: Serialize>(
        &self,
        surface: Surface,
        op: &str,
        ctx: &C,
    ) -> (Option<ViewNode>, bool) {
        let out = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = self.lock_instance();
            let node = render_surface_on_instance(
                &mut ext,
                &self.id,
                surface,
                ctx,
                self.interrupt_budget,
                self.wall_budget,
            );
            let is_active = matches!(ext.status, ExtensionStatus::Active);
            let mut health = self.lock_health();
            health.sync_from(&ext);
            if is_active {
                health.clear_stale();
            }
            (node, is_active)
        }));
        out.unwrap_or_else(|payload| {
            let msg = panic_message(payload.as_ref());
            self.record_panic(op, &msg);
            (Some(ViewNode::error_badge(&self.id, &msg)), false)
        })
    }

    fn busy_surface_fallback(
        &self,
        badge_when_busy: bool,
        default_reason: &str,
    ) -> Option<ViewNode> {
        if !badge_when_busy {
            return None;
        }
        let reason = self
            .stale_reason()
            .unwrap_or_else(|| default_reason.to_owned());
        Some(ViewNode::stale_badge(&self.id, &reason))
    }

    fn record_update_health(
        &self,
        ext: &ExtensionInstance,
        timeout_reason: &str,
        res: &Result<(), LuauError>,
    ) {
        let mut health = self.lock_health();
        health.sync_from(ext);
        match res {
            Ok(()) if matches!(ext.status, ExtensionStatus::Active) => {
                health.clear_stale();
            }
            Err(LuauError::InterruptTimeout { .. }) => {
                health.mark_stale(timeout_reason.to_owned());
            }
            _ => {}
        }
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
            let res = finish_callback(
                &mut ext,
                &self.id,
                self.interrupt_budget,
                self.wall_budget,
                call_res,
            );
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
    fn spawn_pending_worker(
        &self,
        guard: super::InFlightGuard,
        on_complete: impl Fn(bool) + Send + Sync + 'static,
    ) -> bool {
        let Some(PendingBatch {
            guard,
            config: pending_cfg,
            events: batch,
        }) = take_pending_or_release(self, guard)
        else {
            return false;
        };
        let worker_handle = self.clone();
        let requeue_cfg = pending_cfg.clone();
        let requeue_events = batch.clone();
        let on_complete = Arc::new(on_complete);
        let thread_name = format!("kylver-ev-{}", self.id);
        let spawned = thread::Builder::new().name(thread_name).spawn(move || {
            drain_pending_work(worker_handle, guard, pending_cfg, batch, on_complete);
        });
        if let Err(err) = spawned {
            if let Some(cfg) = requeue_cfg {
                self.requeue_pending_config(cfg);
            }
            self.requeue_pending_events(requeue_events);
            tracing::warn!(
                extension = %self.id,
                error = %err,
                "failed to spawn isolated event worker for extension"
            );
            return false;
        }
        true
    }

    pub(super) fn kick_pending_events(&self, on_complete: impl Fn(bool) + Send + Sync + 'static) {
        if self.is_stale() || !self.has_pending_work() {
            return;
        }
        let Some(guard) = self.try_acquire_in_flight() else {
            return;
        };
        let _ = self.spawn_pending_worker(guard, on_complete);
    }
}

pub(super) fn finish_timed_worker(
    handle: &ExtensionHandle,
    timed_out: bool,
    on_complete: Arc<dyn Fn() + Send + Sync>,
) {
    if timed_out {
        on_complete();
    }
    if !handle.is_stale() && handle.has_pending_work() {
        let cb = Arc::clone(&on_complete);
        handle.kick_pending_events(move |changed| {
            if changed {
                cb();
            }
        });
    }
}

struct PendingBatch {
    guard: super::InFlightGuard,
    config: Option<serde_json::Value>,
    events: Vec<(String, serde_json::Value)>,
}

fn take_pending_or_release(
    handle: &ExtensionHandle,
    mut guard: super::InFlightGuard,
) -> Option<PendingBatch> {
    loop {
        let config = handle.take_pending_config();
        let events = handle.take_pending_events();
        if config.is_some() || !events.is_empty() {
            return Some(PendingBatch {
                guard,
                config,
                events,
            });
        }
        drop(guard);
        // Re-check after releasing `in_flight` so work enqueued right before drop is never
        // stranded until some unrelated future event arrives.
        if handle.has_pending_work()
            && let Some(reacquired) = handle.try_acquire_in_flight()
        {
            guard = reacquired;
            continue;
        }
        return None;
    }
}

fn drain_pending_work(
    handle: ExtensionHandle,
    mut guard: super::InFlightGuard,
    mut pending_cfg: Option<serde_json::Value>,
    mut batch: Vec<(String, serde_json::Value)>,
    on_complete: Arc<dyn Fn(bool) + Send + Sync>,
) {
    let mut any_changed = false;
    loop {
        if let Some(cfg) = pending_cfg.take() {
            match handle.on_config_changed(cfg) {
                Ok(()) => any_changed = true,
                Err(err) => {
                    tracing::warn!(
                        extension = %handle.id(),
                        error = %err,
                        "failed to notify extension of shell.toml setting update"
                    );
                }
            }
        }
        if !handle.is_stale() {
            for (topic, payload) in batch {
                any_changed |= handle.deliver_event(&topic, &payload);
                if handle.is_stale() {
                    break;
                }
            }
        }
        if handle.is_stale() {
            drop(guard);
            on_complete(any_changed);
            return;
        }
        let Some(next) = take_pending_or_release(&handle, guard) else {
            on_complete(any_changed);
            return;
        };
        guard = next.guard;
        pending_cfg = next.config;
        batch = next.events;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::ext_runtime::ExtensionManager;
    use crate::host_bridge::NoopHostBridge;

    #[test]
    fn timed_worker_state_handles_done_before_timeout_and_timeout_before_done() {
        // Case A: worker finishes first (`RUNNING -> DONE`), caller loses `timeout_caller`.
        let state_a = TimedWorkerState::new();
        assert!(!state_a.complete_worker());
        assert!(!state_a.timeout_caller());

        // Case B: caller times out first (`RUNNING -> TIMED_OUT`), worker observes `true`.
        let state_b = TimedWorkerState::new();
        assert!(state_b.timeout_caller());
        assert!(state_b.complete_worker());
    }

    fn load_test_handle(id: &str, init_luau: &str) -> ExtensionHandle {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\nkinds = [\"bar\"]\n"),
        )
        .expect("manifest");
        std::fs::write(dir.join("init.luau"), init_luau).expect("script");
        let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
        mgr.load_extension_dir(&dir, crate::ext_manifest::ManifestSource::User)
            .expect("load");
        mgr.extension_handle(id).expect("handle")
    }

    #[test]
    fn requeue_pending_preserves_newer_keys_and_config() {
        let handle = load_test_handle(
            "test.requeue",
            "return { render_bar = function() return ui.text('ok') end }",
        );

        handle.enqueue_pending_event("a".to_owned(), json!("newer"));
        handle.requeue_pending_events(vec![
            ("a".to_owned(), json!("older")),
            ("b".to_owned(), json!("restored")),
        ]);
        let drained = handle.take_pending_events();
        assert_eq!(
            drained,
            vec![
                ("a".to_owned(), json!("newer")),
                ("b".to_owned(), json!("restored")),
            ]
        );

        handle.enqueue_pending_config(json!({ "v": 2 }));
        handle.requeue_pending_config(json!({ "v": 1 }));
        assert_eq!(handle.take_pending_config(), Some(json!({ "v": 2 })));

        handle.requeue_pending_config(json!({ "v": 1 }));
        assert_eq!(handle.take_pending_config(), Some(json!({ "v": 1 })));
    }

    #[test]
    fn timed_worker_boundary_handshake_delivers_ready_or_calls_on_complete() {
        let handle = load_test_handle(
            "test.boundary",
            "return { render_bar = function() return ui.text('ok') end }",
        );

        // Fast worker returns Ready without calling on_complete or marking stale.
        let completed = Arc::new(AtomicUsize::new(0));
        let completed_cb = Arc::clone(&completed);
        let guard = handle.try_acquire_in_flight().expect("guard");
        let out = run_timed_worker(TimedWorkerRequest {
            handle: handle.clone(),
            guard,
            thread_name: "test-boundary-fast".to_owned(),
            wait_budget: Duration::from_secs(1),
            timeout_label: "test",
            work: |_: &ExtensionHandle| (42_u32, true),
            on_complete: Arc::new(move || {
                completed_cb.fetch_add(1, Ordering::SeqCst);
            }),
        });
        assert!(matches!(out, TimedWorkerOutcome::Ready(42)));
        assert!(!handle.is_stale());
        assert_eq!(completed.load(Ordering::SeqCst), 0);

        // Slow worker triggers TimedOut, marks stale, then clears stale and calls on_complete.
        let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let release_worker = Arc::clone(&release);
        let finished = Arc::new(AtomicBool::new(false));
        let finished_cb = Arc::clone(&finished);
        let guard = handle.try_acquire_in_flight().expect("guard");
        let out = run_timed_worker(TimedWorkerRequest {
            handle: handle.clone(),
            guard,
            thread_name: "test-boundary-slow".to_owned(),
            wait_budget: Duration::from_millis(15),
            timeout_label: "test",
            work: move |_: &ExtensionHandle| {
                let (lock, cv) = &*release_worker;
                let mut ready = lock.lock().expect("lock");
                while !*ready {
                    ready = cv.wait(ready).expect("wait");
                }
                (99_u32, true)
            },
            on_complete: Arc::new(move || {
                finished_cb.store(true, Ordering::SeqCst);
            }),
        });
        assert!(matches!(out, TimedWorkerOutcome::TimedOut(_)));
        assert!(handle.is_stale());
        {
            let (lock, cv) = &*release;
            *lock.lock().expect("lock") = true;
            cv.notify_all();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !finished.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(finished.load(Ordering::SeqCst));
        assert!(!handle.is_stale());
    }

    #[test]
    fn enqueue_after_drop_wakes_and_drains_event() {
        let handle = load_test_handle(
            "test.wakeup",
            r#"
local M = {}
function M.init()
    shell.on("demo.wake")
    return { label = "initial" }
end
function M.on_event(state, _topic, payload)
    state.label = payload.label
    return true
end
function M.render_bar(state)
    return ui.text(state.label)
end
return M
"#,
        );

        // Simulate initial `try_acquire_in_flight()` seeing the previous worker (`None`), then
        // that worker dropping `guard` right before `enqueue_pending_event` runs.
        let (tx, rx) = mpsc::channel();
        assert!(handle.spawn_events_with_initial_guard(
            None,
            vec![("demo.wake".to_owned(), json!({ "label": "woken" }))],
            move |changed| {
                let _ = tx.send(changed);
            },
        ));
        assert!(rx.recv_timeout(Duration::from_secs(2)).expect("woken"));
        assert!(matches!(
            handle.render_bar(&crate::ext_runtime::MonitorCtx::default()),
            Some(ViewNode::Text { text, .. }) if text == "woken"
        ));
    }

    #[test]
    fn late_timed_out_worker_holds_in_flight_until_stale_cleared() {
        let handle = load_test_handle(
            "test.late_stale",
            "return { render_bar = function() return ui.text('ok') end }",
        );

        let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let release_worker = Arc::clone(&release);
        let (work_done_tx, work_done_rx) = mpsc::channel();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_cb = Arc::clone(&finished);
        let guard = handle.try_acquire_in_flight().expect("guard");

        let out = run_timed_worker(TimedWorkerRequest {
            handle: handle.clone(),
            guard,
            thread_name: "test-late-worker-1".to_owned(),
            wait_budget: Duration::from_millis(15),
            timeout_label: "worker-1",
            work: move |_: &ExtensionHandle| {
                let (lock, cv) = &*release_worker;
                let mut ready = lock.lock().expect("lock");
                while !*ready {
                    ready = cv.wait(ready).expect("wait");
                }
                let _ = work_done_tx.send(());
                (1_u32, true)
            },
            on_complete: Arc::new(move || {
                finished_cb.store(true, Ordering::SeqCst);
            }),
        });
        assert!(matches!(out, TimedWorkerOutcome::TimedOut(_)));
        assert!(handle.is_stale());

        // Hold `health` across Worker 1's return. Before the fix, Worker 1 dropped `in_flight`
        // before locking `health`, letting a newer worker acquire the slot, mark itself stale,
        // and then have that stale flag wiped by Worker 1's late `clear_stale()`.
        let health = handle.lock_health();
        {
            let (lock, cv) = &*release;
            *lock.lock().expect("lock") = true;
            cv.notify_all();
        }
        work_done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker 1 work exited");
        std::thread::sleep(Duration::from_millis(30));

        let in_flight_still_held = handle.is_in_flight();
        drop(health);

        let deadline = Instant::now() + Duration::from_secs(2);
        while !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(finished.load(Ordering::SeqCst));
        assert!(
            in_flight_still_held,
            "late timed-out worker released in_flight before clearing stale under health lock"
        );
        assert!(!handle.is_stale());
        assert_eq!(handle.stale_reason(), None);
    }

    #[test]
    fn dispatch_action_with_timeout_waits_for_brief_in_flight_update() {
        let handle = load_test_handle(
            "test.action_wait",
            r#"
local M = {}
function M.init()
    return { count = 0 }
end
function M.on_action(state, action_id)
    if action_id == "inc" then
        state.count += 1
    end
end
function M.render_bar(state)
    return ui.text(tostring(state.count))
end
return M
"#,
        );

        let guard = handle.try_acquire_in_flight().expect("guard");
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            drop(guard);
        });
        assert!(handle.dispatch_action_with_timeout(
            "inc".to_owned(),
            json!({}),
            Duration::from_millis(200),
            || {},
        ));
        releaser.join().expect("join releaser");
        assert!(matches!(
            handle.render_bar(&crate::ext_runtime::MonitorCtx::default()),
            Some(ViewNode::Text { text, .. }) if text == "1"
        ));

        let stale_guard = handle.try_acquire_in_flight().expect("stale guard");
        handle.mark_stale("stalled");
        let start = Instant::now();
        assert!(!handle.dispatch_action_with_timeout(
            "inc".to_owned(),
            json!({}),
            Duration::from_millis(200),
            || {},
        ));
        assert!(start.elapsed() < Duration::from_millis(100));
        drop(stale_guard);
    }
}
