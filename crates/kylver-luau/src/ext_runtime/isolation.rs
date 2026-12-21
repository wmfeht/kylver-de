// SPDX-License-Identifier: MIT

//! Per-extension handle, single in-flight guard, bounded event coalescing, panic containment, and
//! stale last-good render tracking so one stalled widget can never block the shell or sibling
//! widgets.

use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ext_api::{ExtensionBindings, check_topic_capability};
use crate::ext_manifest::{ExtensionKind, ExtensionManifest, ManifestSource, ModalSpec};
use crate::view_node::ViewNode;

use super::events::topic_matches;
use super::render::invoke_render;
use super::{
    CachedBarRender, ExtensionDiagnostics, ExtensionInstance, ExtensionStatus, ExtensionSummary,
    MonitorCtx, panic_message, record_extension_error,
};

mod hooks;

/// Upper bound on coalesced pending event topics retained while an extension is in-flight.
const MAX_PENDING_EVENTS_PER_EXT: usize = 32;

/// Default maximum wait for a dirty bar widget render before returning stale data and letting the
/// background worker finish.
pub const DEFAULT_BAR_RENDER_WAIT: Duration = Duration::from_millis(200);

/// Default timeout threshold after which an in-flight widget job is surfaced as stale.
pub const DEFAULT_WIDGET_STALE_TIMEOUT: Duration = Duration::from_secs(2);

/// Result of attempting to render a bar widget without blocking on a stalled VM.
#[derive(Debug, Clone)]
pub enum BarRenderOutcome {
    /// Widget produced a fresh or clean cached view node (or `None` when disabled/empty).
    Ready(Option<ViewNode>),
    /// Widget is currently busy or timed out; carries the last good view node annotated as stale
    /// (or a compact stale badge when no prior good frame exists).
    Stale(Option<ViewNode>),
}

impl BarRenderOutcome {
    /// Extracts the underlying [`ViewNode`], regardless of freshness.
    #[must_use]
    pub fn into_node(self) -> Option<ViewNode> {
        match self {
            Self::Ready(node) | Self::Stale(node) => node,
        }
    }

    /// Returns `true` when the widget fell back to stale/last-good output.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        matches!(self, Self::Stale(_))
    }
}

/// Shared lock-free/tiny-lock health snapshot readable without touching the extension's Luau VM
/// mutex.
#[derive(Debug)]
pub(super) struct ExtensionHealth {
    pub(super) status: ExtensionStatus,
    pub(super) diagnostics: ExtensionDiagnostics,
    pub(super) last_good_bar: HashMap<String, ViewNode>,
    pub(super) stale_reason: Option<String>,
}

impl ExtensionHealth {
    pub(super) fn new(status: ExtensionStatus, diagnostics: ExtensionDiagnostics) -> Self {
        Self {
            status,
            diagnostics,
            last_good_bar: HashMap::new(),
            stale_reason: None,
        }
    }

    pub(super) fn sync_from(&mut self, ext: &ExtensionInstance) {
        self.status = ext.status.clone();
        self.diagnostics.bar_renders = ext.diagnostics.bar_renders;
        self.diagnostics.bar_cache_hits = ext.diagnostics.bar_cache_hits;
        self.diagnostics.panel_renders = ext.diagnostics.panel_renders;
        self.diagnostics.hud_renders = ext.diagnostics.hud_renders;
        self.diagnostics.modal_renders = ext.diagnostics.modal_renders;
        self.diagnostics.last_render_us = ext.diagnostics.last_render_us;
        self.diagnostics.reloads = ext.diagnostics.reloads;
        self.diagnostics.errors = ext.diagnostics.errors;
        if ext.diagnostics.last_error.is_some() {
            self.diagnostics
                .last_error
                .clone_from(&ext.diagnostics.last_error);
        }
    }

    fn mark_stale(&mut self, reason: String) {
        self.diagnostics.stale = true;
        self.diagnostics.timeouts = self.diagnostics.timeouts.saturating_add(1);
        self.diagnostics.last_error = Some(reason.clone());
        self.stale_reason = Some(reason);
    }

    fn clear_stale(&mut self) {
        self.diagnostics.stale = false;
        self.stale_reason = None;
    }
}

/// RAII guard marking an extension's single in-flight execution slot as occupied until dropped.
pub struct InFlightGuard {
    in_flight: Arc<AtomicBool>,
    started_at: Arc<Mutex<Option<Instant>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        *self
            .started_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.in_flight.store(false, Ordering::Release);
    }
}

/// Cloneable, thread-safe handle to a single sandboxed extension instance.
///
/// Operations on [`ExtensionHandle`] acquire only that extension's private VM mutex (never the
/// global [`super::ExtensionManager`] lock), catch unexpected panics, enforce CPU and wall-clock
/// budgets, and preserve the last good bar render on transient stalls/timeouts.
#[derive(Clone)]
pub struct ExtensionHandle {
    id: Arc<str>,
    manifest: Arc<ExtensionManifest>,
    source: ManifestSource,
    dir: PathBuf,
    interrupt_budget: Duration,
    wall_budget: Duration,
    stale_after: Duration,
    instance: Arc<Mutex<ExtensionInstance>>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    health: Arc<Mutex<ExtensionHealth>>,
    in_flight: Arc<AtomicBool>,
    in_flight_since: Arc<Mutex<Option<Instant>>>,
    dirty_pending: Arc<AtomicBool>,
    pending_events: Arc<Mutex<BTreeMap<String, serde_json::Value>>>,
    pending_config: Arc<Mutex<Option<serde_json::Value>>>,
}

impl std::fmt::Debug for ExtensionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionHandle")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("in_flight", &self.is_in_flight())
            .finish_non_exhaustive()
    }
}

impl ExtensionHandle {
    pub(super) fn new(
        instance: ExtensionInstance,
        interrupt_budget: Duration,
        wall_budget: Duration,
    ) -> Self {
        let id: Arc<str> = Arc::from(instance.manifest.id.as_str());
        let manifest = Arc::new(instance.manifest.clone());
        let source = instance.source;
        let dir = instance.dir.clone();
        let bindings = Arc::clone(&instance.bindings);
        let health = Arc::new(Mutex::new(ExtensionHealth::new(
            instance.status.clone(),
            instance.diagnostics.clone(),
        )));
        Self {
            id,
            manifest,
            source,
            dir,
            interrupt_budget,
            wall_budget,
            stale_after: DEFAULT_WIDGET_STALE_TIMEOUT,
            instance: Arc::new(Mutex::new(instance)),
            bindings,
            health,
            in_flight: Arc::new(AtomicBool::new(false)),
            in_flight_since: Arc::new(Mutex::new(None)),
            dirty_pending: Arc::new(AtomicBool::new(false)),
            pending_events: Arc::new(Mutex::new(BTreeMap::new())),
            pending_config: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns the extension's unique identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the parsed manifest metadata.
    #[must_use]
    pub fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    /// Returns the discovery source (`Bundled` or `User`).
    #[must_use]
    pub const fn source(&self) -> ManifestSource {
        self.source
    }

    /// Returns the directory containing this extension on disk.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns `true` if this extension declares `kind`.
    #[must_use]
    pub fn has_kind(&self, kind: ExtensionKind) -> bool {
        self.manifest.has_kind(kind)
    }

    /// Returns the effective [`ModalSpec`] if declared.
    #[must_use]
    pub fn modal_spec(&self) -> Option<ModalSpec> {
        self.manifest.effective_modal_spec()
    }

    /// Returns the live [`ExtensionStatus`] without blocking on the VM mutex.
    #[must_use]
    pub fn status(&self) -> ExtensionStatus {
        self.lock_health().status.clone()
    }

    /// Returns live [`ExtensionDiagnostics`] without blocking on the VM mutex.
    #[must_use]
    pub fn diagnostics(&self) -> ExtensionDiagnostics {
        let health = self.lock_health();
        self.live_diagnostics(&health)
    }

    /// Returns a complete [`ExtensionSummary`] without blocking on the VM mutex.
    #[must_use]
    pub fn summary(&self) -> ExtensionSummary {
        let health = self.lock_health();
        ExtensionSummary {
            id: self.id.to_string(),
            manifest: (*self.manifest).clone(),
            source: self.source,
            dir: self.dir.clone(),
            status: health.status.clone(),
            diagnostics: self.live_diagnostics(&health),
        }
    }

    /// Returns `true` when an isolated job is currently executing for this extension.
    #[must_use]
    pub fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Attempts to claim the single in-flight execution slot for this extension.
    #[must_use]
    pub fn try_acquire_in_flight(&self) -> Option<InFlightGuard> {
        self.in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        *self
            .in_flight_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        Some(InFlightGuard {
            in_flight: Arc::clone(&self.in_flight),
            started_at: Arc::clone(&self.in_flight_since),
        })
    }

    /// Returns `true` when this extension is marked stale or has been in-flight past its timeout.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        self.lock_health().diagnostics.stale || self.in_flight_timed_out()
    }

    /// Returns the most recent stale/timeout reason, if any.
    #[must_use]
    pub fn stale_reason(&self) -> Option<String> {
        let reason = self.lock_health().stale_reason.clone();
        reason.or_else(|| {
            self.elapsed_in_flight()
                .filter(|d| *d >= self.stale_after)
                .map(|d| format!("update still running after {}ms", d.as_millis()))
        })
    }

    /// Records a timeout/stall without wiping the last good rendered bar value.
    pub fn mark_stale(&self, reason: impl Into<String>) {
        self.lock_health().mark_stale(reason.into());
    }

    /// Clears stale state after a healthy update/render completes.
    pub fn clear_stale(&self) {
        self.lock_health().clear_stale();
    }

    /// Returns the last successfully rendered bar node for `monitor_name`, if any.
    #[must_use]
    pub fn last_good_bar(&self, monitor_name: &str) -> Option<ViewNode> {
        self.lock_health().last_good_bar.get(monitor_name).cloned()
    }

    /// Returns the last good bar node annotated as stale (or a compact stale badge if none exists).
    #[must_use]
    pub fn stale_bar_fallback(&self, monitor_name: &str, reason: &str) -> ViewNode {
        match self.last_good_bar(monitor_name) {
            Some(node) => node.with_stale_hint(&self.id, reason),
            None => ViewNode::stale_badge(&self.id, reason),
        }
    }

    /// Marks the extension's bar cache dirty without blocking if its VM is currently busy.
    pub fn mark_dirty_nonblocking(&self) {
        self.dirty_pending.store(true, Ordering::Release);
        if let Ok(mut ext) = self.instance.try_lock() {
            self.flush_dirty_locked(&mut ext);
        }
    }

    /// Returns `true` if this extension is permitted to receive `topic` and subscribed to it.
    #[must_use]
    pub fn subscribes_to(&self, topic: &str) -> bool {
        if check_topic_capability(topic, |cap| self.manifest.has_capability(cap)).is_err() {
            return false;
        }
        self.bindings
            .lock()
            .map(|b| {
                b.subscribed_topics
                    .iter()
                    .any(|pat| topic_matches(pat, topic))
            })
            .unwrap_or(false)
    }

    /// Returns `true` if this extension owns IPC `target` (either explicitly registered or by ID).
    #[must_use]
    pub fn owns_ipc_target(&self, target: &str) -> bool {
        if self.id.as_ref() == target {
            return true;
        }
        self.bindings
            .lock()
            .map(|b| b.ipc_targets.contains(target))
            .unwrap_or(false)
    }

    /// Coalesces `payload` under `topic` while an update for this extension is already in-flight.
    pub fn enqueue_pending_event(&self, topic: String, payload: serde_json::Value) {
        let mut queue = self
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.contains_key(&topic) || queue.len() < MAX_PENDING_EVENTS_PER_EXT {
            queue.insert(topic, payload);
        }
    }

    /// Drains any coalesced pending events accumulated while this extension was busy.
    #[must_use]
    pub fn take_pending_events(&self) -> Vec<(String, serde_json::Value)> {
        let mut queue = self
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let items = queue.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        queue.clear();
        items
    }

    /// Re-inserts drained pending events after a thread spawn failure without overwriting newer
    /// keys already queued.
    pub(super) fn requeue_pending_events(&self, items: Vec<(String, serde_json::Value)>) {
        let mut queue = self
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (topic, payload) in items {
            if queue.len() < MAX_PENDING_EVENTS_PER_EXT {
                queue.entry(topic).or_insert(payload);
            }
        }
    }

    /// Returns `true` when coalesced events are waiting to be drained.
    #[must_use]
    pub fn has_pending_events(&self) -> bool {
        !self
            .pending_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    /// Stores the latest configuration update while this extension is busy (latest-wins).
    pub fn enqueue_pending_config(&self, config: serde_json::Value) {
        *self
            .pending_config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(config);
    }

    /// Takes the queued latest configuration update, if any.
    #[must_use]
    pub fn take_pending_config(&self) -> Option<serde_json::Value> {
        self.pending_config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Re-inserts a drained configuration update only if no newer update has arrived.
    pub(super) fn requeue_pending_config(&self, config: serde_json::Value) {
        let mut slot = self
            .pending_config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(config);
        }
    }

    /// Returns `true` when a pending configuration update is waiting to be drained.
    #[must_use]
    pub fn has_pending_config(&self) -> bool {
        self.pending_config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Returns `true` when either pending events or a pending config update are queued.
    pub(super) fn has_pending_work(&self) -> bool {
        self.has_pending_events() || self.has_pending_config()
    }

    /// Overrides the stale detection threshold for in-flight updates (primarily for tests).
    #[must_use]
    pub const fn with_stale_after(mut self, stale_after: Duration) -> Self {
        self.stale_after = stale_after;
        self
    }

    /// Evaluates `render_bar` synchronously on this extension's private mutex (panic-contained).
    pub fn render_bar(&self, monitor_ctx: &MonitorCtx) -> Option<ViewNode> {
        self.render_bar_inner(monitor_ctx).0
    }

    fn render_bar_inner(&self, monitor_ctx: &MonitorCtx) -> (Option<ViewNode>, bool) {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut ext = self.lock_instance();
            self.flush_dirty_locked(&mut ext);
            let out = render_bar_on_instance(
                &mut ext,
                &self.id,
                monitor_ctx,
                self.interrupt_budget,
                self.wall_budget,
            );
            let is_active = matches!(ext.status, ExtensionStatus::Active);
            self.record_bar_render_health(&ext, monitor_ctx, &out);
            (out, is_active)
        }));
        match result {
            Ok(outcome) => outcome,
            Err(payload) => {
                let msg = panic_message(payload.as_ref());
                self.record_panic("render_bar", &msg);
                (Some(ViewNode::error_badge(&self.id, &msg)), false)
            }
        }
    }

    /// Non-blocking bar render: returns immediately with stale last-good output if this extension's
    /// VM is currently busy.
    pub fn try_render_bar(&self, monitor_ctx: &MonitorCtx) -> BarRenderOutcome {
        if self.is_in_flight() {
            return self.stale_outcome(&monitor_ctx.monitor_name, "update in progress");
        }
        let Ok(mut ext) = self.instance.try_lock() else {
            return self.stale_outcome(&monitor_ctx.monitor_name, "widget busy");
        };
        self.flush_dirty_locked(&mut ext);
        if let Some(reason) = self.stale_reason()
            && matches!(ext.status, ExtensionStatus::Active)
            && !ext.dirty
            && let Some(cached) = ext.bar_cache.get(&monitor_ctx.monitor_name)
            && &cached.ctx == monitor_ctx
        {
            return BarRenderOutcome::Stale(Some(
                self.stale_bar_fallback(&monitor_ctx.monitor_name, &reason),
            ));
        }
        let out = render_bar_on_instance(
            &mut ext,
            &self.id,
            monitor_ctx,
            self.interrupt_budget,
            self.wall_budget,
        );
        self.record_bar_render_health(&ext, monitor_ctx, &out);
        BarRenderOutcome::Ready(out)
    }

    /// Renders a bar widget without letting slow I/O or scripts block the caller past
    /// `wait_budget`.
    ///
    /// Clean cached renders return synchronously with zero thread overhead. Dirty renders run on
    /// an isolated worker protected by the extension's single in-flight guard; if `wait_budget`
    /// elapses, this marks the widget stale, returns its last good bar node, and invokes
    /// `on_complete` once the worker eventually finishes.
    pub fn render_bar_with_timeout(
        &self,
        monitor_ctx: &MonitorCtx,
        wait_budget: Duration,
        on_complete: impl Fn() + Send + Sync + 'static,
    ) -> BarRenderOutcome {
        if let Some(fast) = self.try_cached_bar_fast(monitor_ctx) {
            return fast;
        }
        let Some(guard) = self.try_acquire_in_flight() else {
            return self.stale_outcome(&monitor_ctx.monitor_name, "update already running");
        };
        let worker_ctx = monitor_ctx.clone();
        let req = hooks::TimedWorkerRequest {
            handle: self.clone(),
            guard,
            thread_name: format!("kylver-bar-{}", self.id),
            wait_budget,
            timeout_label: "render",
            work: move |handle: &ExtensionHandle| handle.render_bar_inner(&worker_ctx),
            on_complete: Arc::new(on_complete),
        };
        match hooks::run_timed_worker(req) {
            hooks::TimedWorkerOutcome::Ready(node) => BarRenderOutcome::Ready(node),
            hooks::TimedWorkerOutcome::TimedOut(reason) => BarRenderOutcome::Stale(Some(
                self.stale_bar_fallback(&monitor_ctx.monitor_name, &reason),
            )),
            hooks::TimedWorkerOutcome::SpawnFailed(err) => {
                let reason = format!("failed to spawn widget worker: {err}");
                self.mark_stale(&reason);
                BarRenderOutcome::Stale(Some(
                    self.stale_bar_fallback(&monitor_ctx.monitor_name, &reason),
                ))
            }
        }
    }

    pub(super) fn instance_arc(&self) -> &Arc<Mutex<ExtensionInstance>> {
        &self.instance
    }

    pub(super) fn lock_health(&self) -> std::sync::MutexGuard<'_, ExtensionHealth> {
        self.health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn lock_instance(&self) -> std::sync::MutexGuard<'_, ExtensionInstance> {
        self.instance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(super) fn has_lua(&self) -> bool {
        self.instance.try_lock().is_ok_and(|ext| ext.lua.is_some())
    }

    fn live_diagnostics(&self, health: &ExtensionHealth) -> ExtensionDiagnostics {
        let mut diag = health.diagnostics.clone();
        if self.in_flight_timed_out() {
            diag.stale = true;
        }
        diag
    }

    fn in_flight_timed_out(&self) -> bool {
        self.elapsed_in_flight()
            .is_some_and(|d| d >= self.stale_after)
    }

    fn elapsed_in_flight(&self) -> Option<Duration> {
        self.in_flight_since
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|started| started.elapsed())
    }

    fn stale_outcome(&self, monitor_name: &str, default_reason: &str) -> BarRenderOutcome {
        if let Some(reason) = self.stale_reason() {
            return BarRenderOutcome::Stale(Some(self.stale_bar_fallback(monitor_name, &reason)));
        }
        let node = self
            .last_good_bar(monitor_name)
            .unwrap_or_else(|| ViewNode::stale_badge(&self.id, default_reason));
        BarRenderOutcome::Stale(Some(node))
    }

    fn flush_dirty_locked(&self, ext: &mut ExtensionInstance) {
        if self.dirty_pending.swap(false, Ordering::AcqRel) {
            ext.dirty = true;
            ext.bar_cache.clear();
            ext.last_panel_open.clear();
        }
    }

    fn sync_health_from(&self, ext: &ExtensionInstance) {
        self.lock_health().sync_from(ext);
    }

    fn record_panic(&self, op: &str, detail: &str) {
        tracing::error!(
            extension = %self.id,
            operation = op,
            panic = %detail,
            "isolated panic inside Luau extension runtime"
        );
        let msg = format!("extension panicked during {op}: {detail}");
        let mut health = self.lock_health();
        health.status = ExtensionStatus::Error {
            message: msg.clone(),
            traceback: String::new(),
        };
        health.diagnostics.errors = health.diagnostics.errors.saturating_add(1);
        health.diagnostics.last_error = Some(msg);
    }

    fn record_bar_render_health(
        &self,
        ext: &ExtensionInstance,
        monitor_ctx: &MonitorCtx,
        out: &Option<ViewNode>,
    ) {
        let mut health = self.lock_health();
        health.sync_from(ext);
        if matches!(ext.status, ExtensionStatus::Active) {
            health.clear_stale();
            match out {
                Some(node) => {
                    health
                        .last_good_bar
                        .insert(monitor_ctx.monitor_name.clone(), node.clone());
                }
                None => {
                    health.last_good_bar.remove(&monitor_ctx.monitor_name);
                }
            }
        }
    }

    fn try_cached_bar_fast(&self, monitor_ctx: &MonitorCtx) -> Option<BarRenderOutcome> {
        if self.is_in_flight() {
            return Some(self.stale_outcome(&monitor_ctx.monitor_name, "update in progress"));
        }
        let Ok(mut ext) = self.instance.try_lock() else {
            return Some(self.stale_outcome(&monitor_ctx.monitor_name, "widget busy"));
        };
        self.flush_dirty_locked(&mut ext);
        match &ext.status {
            ExtensionStatus::Disabled => return Some(BarRenderOutcome::Ready(None)),
            ExtensionStatus::Error { message, .. } => {
                return Some(BarRenderOutcome::Ready(Some(ViewNode::error_badge(
                    &self.id, message,
                ))));
            }
            ExtensionStatus::Active => {}
        }
        let panel_open_changed = ext.last_panel_open.get(&monitor_ctx.monitor_name).copied()
            != Some(monitor_ctx.panel_open);
        if panel_open_changed {
            ext.bar_cache.remove(&monitor_ctx.monitor_name);
            return None;
        }
        let cached = ext.cached_bar(monitor_ctx, false)?;
        let node = cached.node.clone();
        self.sync_health_from(&ext);
        if let Some(reason) = self.stale_reason() {
            return Some(BarRenderOutcome::Stale(Some(
                self.stale_bar_fallback(&monitor_ctx.monitor_name, &reason),
            )));
        }
        Some(BarRenderOutcome::Ready(node))
    }
}

pub(super) fn render_bar_on_instance(
    ext: &mut ExtensionInstance,
    ext_id: &str,
    monitor_ctx: &MonitorCtx,
    budget: Duration,
    wall_budget: Duration,
) -> Option<ViewNode> {
    match &ext.status {
        ExtensionStatus::Disabled => return None,
        ExtensionStatus::Error { message, .. } => {
            return Some(ViewNode::error_badge(ext_id, message));
        }
        ExtensionStatus::Active => {}
    }
    let panel_open_changed =
        ext.last_panel_open.get(&monitor_ctx.monitor_name).copied() != Some(monitor_ctx.panel_open);
    if panel_open_changed {
        ext.bar_cache.remove(&monitor_ctx.monitor_name);
    }
    if let Some(cached) = ext.cached_bar(monitor_ctx, panel_open_changed) {
        return cached.node.clone();
    }
    let started = Instant::now();
    let result = invoke_render(ext, &["render_bar"], monitor_ctx, budget, wall_budget);
    let elapsed_us = started.elapsed().as_micros() as u64;
    match result {
        Ok(node) => {
            ext.diagnostics.bar_renders += 1;
            ext.diagnostics.last_render_us = elapsed_us;
            ext.last_panel_open
                .insert(monitor_ctx.monitor_name.clone(), monitor_ctx.panel_open);
            ext.bar_cache.insert(
                monitor_ctx.monitor_name.clone(),
                CachedBarRender {
                    ctx: monitor_ctx.clone(),
                    node: node.clone(),
                },
            );
            ext.dirty = false;
            node
        }
        Err((message, traceback)) => {
            record_extension_error(ext, &message, &traceback);
            Some(ViewNode::error_badge(ext_id, &message))
        }
    }
}
