// SPDX-License-Identifier: MIT

//! Hybrid Window Stash suspension engine (`WaylandSuspended` + `systemd --user`
//! `FreezeUnit`/`ThawUnit`).
//!
//! Stashed Wayland windows receive `xdg_toplevel::State::Suspended` (unless exempt) and, after a
//! configurable grace period (`stash.freeze_grace_ms`, default `250 ms`), isolated native Wayland
//! per-app scopes (`app-*.scope` / `app-*.service`) are atomically frozen via `systemd --user`'s
//! `org.freedesktop.systemd1.Manager.{FreezeUnit,ThawUnit}` D-Bus API using race-free `pidfd`
//! identity resolution.
//!
//! Design invariants:
//! - **Zero `unsafe` code.**
//! - **Zero raw `SIGSTOP` fallback** (non-scoped apps, XWayland windows, terminals, multi-window
//!   scopes, D-Bus service owners, and clipboard owners stay cleanly unfrozen).
//! - **Guaranteed thaw on exit/unwind:** [`StashSuspendManager`] implements [`Drop`] to
//!   synchronously thaw every tracked frozen unit even on panic or compositor exit.

mod config;
mod freezer;
mod process;

use kylver_core::{StashSuspendState, WindowId};
use kylver_protocol::ipc::ActivitySnapshot;
use smithay::reexports::wayland_server::backend::ClientId;
use std::{
    collections::{HashMap, HashSet},
    os::fd::{AsFd, BorrowedFd},
    time::{Duration, Instant},
};
use tracing::{debug, info, warn};

pub use config::{
    DEFAULT_FREEZE_GRACE_MS, DEFAULT_NEVER_FREEZE_APPS, OverviewConfig, PerfTelemetryConfig,
    StashConfig, SystemBellConfig, WorkspaceConfig, matches_app_id_pattern,
};
pub use freezer::{NoopUnitFreezer, SystemdUnitFreezer, UnitFreezer};
pub use process::{
    is_isolated_app_systemd_unit, is_pidfd_alive, open_pidfd, parse_systemd_unit_from_cgroup,
    proc_stat_is_running_state, process_has_active_pty_or_child_workload,
};

/// Re-poll backoff (ms) when `FreezeUnit` is deferred due to an unsignaled `linux-drm-syncobj-v1`
/// explicit-sync acquire point or transient active child workload, preventing a 100% CPU spin loop.
pub const FREEZE_DEFER_POLL_MS: u64 = 50;

/// Number of consecutive `WouldBlock` (`EAGAIN`) Wayland per-client flush ticks before proactively
/// thawing frozen clients so they can drain their outbound socket buffers.
pub const BACKPRESSURE_THAW_THRESHOLD: u32 = 3;

/// Compositor snapshot of all safety signals for a single stashed window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashWindowContext {
    /// Target managed window ID.
    pub id: WindowId,
    /// Window `app_id` (used for `never_suspend`, `never_freeze`, and fallback media name checks).
    pub app_id: String,
    /// `true` for native Wayland `xdg_toplevel` clients, `false` for XWayland (`ManagedWindow::X11`).
    pub is_wayland: bool,
    /// Native Wayland peer PID (`client.get_credentials().pid`), or `None` for XWayland.
    pub client_pid: Option<u32>,
    /// Resolved `systemd --user` unit name (from `pidfd`), if available.
    pub systemd_unit: Option<String>,
    /// Total count of live managed windows (stashed or non-stashed) belonging to `systemd_unit`.
    pub live_windows_in_unit: usize,
    /// `true` when this window's surface or another surface owned by the same Wayland client holds
    /// an active `zwp_idle_inhibitor_v1`.
    pub has_idle_inhibitor: bool,
    /// `true` when an active `ext-image-copy-capture-v1` toplevel session or screen recording
    /// targets this window.
    pub is_being_captured: bool,
    /// `true` when this window's client currently owns the Wayland clipboard (`wl_data_source`) or
    /// primary selection (`zwp_primary_selection_source_v1`).
    pub owns_selection: bool,
    /// `true` when this window's last committed buffer (or any child subsurface) carries an
    /// unsignaled `linux-drm-syncobj-v1` explicit-sync acquire timeline point.
    pub has_unsignaled_explicit_sync: bool,
    /// `true` when the client process has an active foreground PTY or actively running child task.
    pub has_active_child_workload: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThawOutcome {
    NotFrozen,
    Thawed,
    Failed { unit: String, error: String },
}

impl ThawOutcome {
    #[must_use]
    pub const fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    #[must_use]
    pub const fn was_thawed(&self) -> bool {
        matches!(self, Self::Thawed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitThawResult {
    pub downgraded: Vec<WindowId>,
    pub outcome: ThawOutcome,
}

/// Decision emitted by [`StashSuspendManager::evaluate_window`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashEvalDecision {
    /// Resulting effective [`StashSuspendState`] for the window.
    pub state: StashSuspendState,
    /// Whether `xdg_toplevel::State::Suspended` should be advertised on this window.
    pub set_wayland_suspended: bool,
    /// `true` if `state` changed relative to the previously tracked state.
    pub changed: bool,
    pub thaw_error: Option<String>,
}

#[derive(Debug, Clone)]
struct TrackedStashedWindow {
    state: StashSuspendState,
    unit_name: Option<String>,
    freeze_eligible_at: Option<Instant>,
}

impl TrackedStashedWindow {
    fn freeze_due(&self, now: Instant) -> bool {
        self.state == StashSuspendState::WaylandSuspended
            && self.freeze_eligible_at.is_some_and(|at| now >= at)
    }
}

impl StashWindowContext {
    fn transient_freeze_block(&self) -> bool {
        self.has_unsignaled_explicit_sync || self.has_active_child_workload
    }

    fn supports_process_freeze(&self) -> bool {
        self.is_wayland && self.client_pid.is_some() && self.live_windows_in_unit == 1
    }
}

/// Coordinates keep-active exemptions, 250 ms grace timers, `systemd --user` `FreezeUnit`/`ThawUnit`
/// lifecycle, shell-disconnect fail-safe, per-client backpressure thaws, and guaranteed [`Drop`]
/// thawing.
pub struct StashSuspendManager {
    config: StashConfig,
    freezer: Box<dyn UnitFreezer>,
    activity_snapshot: ActivitySnapshot,
    activity_snapshot_fresh: bool,
    active_media_units: HashSet<String>,
    dbus_service_units: HashSet<String>,
    cached_units_by_pid: HashMap<u32, Option<String>>,
    frozen_units: HashSet<String>,
    tracked: HashMap<WindowId, TrackedStashedWindow>,
    client_backpressure_counts: HashMap<ClientId, u32>,
}

impl std::fmt::Debug for StashSuspendManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StashSuspendManager")
            .field("config", &self.config)
            .field("activity_snapshot_fresh", &self.activity_snapshot_fresh)
            .field("frozen_units", &self.frozen_units)
            .field("tracked_count", &self.tracked.len())
            .finish_non_exhaustive()
    }
}

impl Drop for StashSuspendManager {
    fn drop(&mut self) {
        let units: Vec<String> = self.frozen_units.iter().cloned().collect();
        for unit in units {
            match self.freezer.thaw_unit(&unit) {
                Ok(()) => {
                    self.frozen_units.remove(&unit);
                    info!(
                        unit = %unit,
                        "thawed frozen systemd unit during StashSuspendManager drop"
                    );
                }
                Err(err) => {
                    warn!(
                        unit = %unit,
                        error = %err,
                        "failed to thaw frozen systemd unit during StashSuspendManager drop"
                    );
                }
            }
        }
    }
}

impl StashSuspendManager {
    /// Creates a new [`StashSuspendManager`] with an explicit [`StashConfig`] and [`UnitFreezer`].
    #[must_use]
    pub fn new(config: StashConfig, freezer: Box<dyn UnitFreezer>) -> Self {
        Self {
            config,
            freezer,
            activity_snapshot: ActivitySnapshot::default(),
            activity_snapshot_fresh: false,
            active_media_units: HashSet::new(),
            dbus_service_units: HashSet::new(),
            cached_units_by_pid: HashMap::new(),
            frozen_units: HashSet::new(),
            tracked: HashMap::new(),
            client_backpressure_counts: HashMap::new(),
        }
    }

    /// Creates a production [`StashSuspendManager`] backed by [`SystemdUnitFreezer`].
    #[must_use]
    pub fn with_systemd(config: StashConfig) -> Self {
        Self::new(config, Box::new(SystemdUnitFreezer::new()))
    }

    /// Creates an offline [`StashSuspendManager`] backed by [`NoopUnitFreezer`] (used in tests).
    #[must_use]
    pub fn offline(config: StashConfig) -> Self {
        Self::new(config, Box::new(NoopUnitFreezer))
    }

    /// Returns a shared reference to the active [`StashConfig`].
    #[must_use]
    pub const fn config(&self) -> &StashConfig {
        &self.config
    }

    /// Replaces the active [`StashConfig`].
    pub fn set_config(&mut self, config: StashConfig) {
        self.config = config;
    }

    /// Replaces the [`UnitFreezer`] backend (useful for injecting mock freezers in tests).
    pub fn set_freezer(&mut self, freezer: Box<dyn UnitFreezer>) {
        // Thaw any previously frozen units on the old backend before swapping, retaining failures.
        let units: Vec<String> = self.frozen_units.iter().cloned().collect();
        for unit in units {
            let _ = self.thaw_tracked_unit(&unit);
        }
        self.cached_units_by_pid.clear();
        self.freezer = freezer;
        self.rebuild_activity_unit_sets();
    }

    /// Returns `true` if a fresh `sync_activity_snapshot` has been received from a live
    /// `kylver-shell` connection.
    #[must_use]
    pub const fn is_activity_snapshot_fresh(&self) -> bool {
        self.activity_snapshot_fresh
    }

    /// Returns the most recently received [`ActivitySnapshot`].
    #[must_use]
    pub const fn activity_snapshot(&self) -> &ActivitySnapshot {
        &self.activity_snapshot
    }

    /// Returns the set of currently frozen systemd user unit names.
    #[must_use]
    pub const fn frozen_units(&self) -> &HashSet<String> {
        &self.frozen_units
    }

    /// Returns `true` when at least one tracked stashed window has a pending grace-period freeze
    /// deadline.
    #[must_use]
    pub fn has_pending_freeze_deadlines(&self) -> bool {
        self.tracked.values().any(|entry| {
            entry.state == StashSuspendState::WaylandSuspended && entry.freeze_eligible_at.is_some()
        })
    }

    /// Returns `true` when at least one tracked stashed window's freeze deadline has elapsed at
    /// `now` (enabling zero-cost O(1) early returns in the compositor main loop).
    #[must_use]
    pub fn has_due_freeze(&self, now: Instant) -> bool {
        self.tracked.values().any(|entry| entry.freeze_due(now))
    }

    /// Returns the [`WindowId`]s of tracked stashed windows whose freeze deadline has elapsed at
    /// `now`.
    #[must_use]
    pub fn due_freeze_window_ids(&self, now: Instant) -> Vec<WindowId> {
        self.tracked
            .iter()
            .filter_map(|(&id, entry)| entry.freeze_due(now).then_some(id))
            .collect()
    }

    /// Returns all currently `ProcessFrozen` [`WindowId`]s.
    #[must_use]
    pub fn frozen_window_ids(&self) -> Vec<WindowId> {
        self.tracked
            .iter()
            .filter_map(|(&id, entry)| {
                (entry.state == StashSuspendState::ProcessFrozen).then_some(id)
            })
            .collect()
    }

    /// Returns `true` when `id` is currently in [`StashSuspendState::ProcessFrozen`].
    #[must_use]
    pub fn is_window_frozen(&self, id: WindowId) -> bool {
        self.tracked
            .get(&id)
            .is_some_and(|entry| entry.state == StashSuspendState::ProcessFrozen)
    }

    /// Returns the currently tracked [`StashSuspendState`] for `id`, if stashed.
    #[must_use]
    pub fn window_state(&self, id: WindowId) -> Option<StashSuspendState> {
        self.tracked.get(&id).map(|entry| entry.state)
    }

    #[must_use]
    pub fn window_unit(&self, id: WindowId) -> Option<&str> {
        self.tracked
            .get(&id)
            .and_then(|entry| entry.unit_name.as_deref())
    }

    /// Resolves and caches the systemd unit for a native Wayland client identified by its captured
    /// `pidfd` and `pid`.
    #[must_use]
    pub fn resolve_unit_for_pidfd_cached(
        &mut self,
        pidfd: BorrowedFd<'_>,
        pid: u32,
    ) -> Option<String> {
        if !is_pidfd_alive(pidfd) {
            self.cached_units_by_pid.remove(&pid);
            return None;
        }
        if let Some(cached) = self.cached_units_by_pid.get(&pid) {
            return cached.clone();
        }
        let resolved = self.freezer.resolve_unit_for_pidfd(pidfd, pid);
        self.cached_units_by_pid.insert(pid, resolved.clone());
        resolved
    }

    /// Resolves the systemd unit for a native Wayland client `pid` via safe `pidfd_open` +
    /// [`UnitFreezer::resolve_unit_for_pidfd`], using the cached lookup when available.
    #[must_use]
    pub fn resolve_unit_for_pid(&mut self, pid: u32) -> Option<String> {
        let pidfd = open_pidfd(pid)?;
        self.resolve_unit_for_pidfd_cached(pidfd.as_fd(), pid)
    }

    /// Invalidates any cached systemd unit lookup for `pid` (called when the last window for that
    /// PID is destroyed).
    pub fn invalidate_pid_cache(&mut self, pid: u32) {
        self.cached_units_by_pid.remove(&pid);
    }

    /// Updates the live [`ActivitySnapshot`] pushed from `kylver-shell`, resolves isolated app
    /// scopes for all reported PIDs (catching multi-process helper subprocesses inside the same
    /// `app-*.scope`), and marks the snapshot fresh.
    pub fn on_activity_snapshot(&mut self, mut snapshot: ActivitySnapshot) {
        snapshot.normalize();
        self.activity_snapshot = snapshot;
        self.activity_snapshot_fresh = true;
        self.rebuild_activity_unit_sets();
    }

    fn rebuild_activity_unit_sets(&mut self) {
        self.active_media_units.clear();
        self.dbus_service_units.clear();
        let isolated_units = |pid: &u32| {
            self.freezer
                .resolve_unit_for_activity_pid(*pid)
                .filter(|unit| is_isolated_app_systemd_unit(unit))
        };
        self.active_media_units.extend(
            self.activity_snapshot
                .active_media_pids
                .iter()
                .filter_map(isolated_units),
        );
        self.dbus_service_units.extend(
            self.activity_snapshot
                .dbus_service_pids
                .iter()
                .filter_map(isolated_units),
        );
    }

    /// Shell-restart fail-safe: marks the activity snapshot stale/unknown when `kylver-shell`
    /// disconnects so all new `FreezeUnit` transitions are held at `WaylandSuspended` until a
    /// fresh `sync_activity_snapshot` arrives.
    pub fn on_shell_disconnected(&mut self) {
        self.activity_snapshot_fresh = false;
        for entry in self.tracked.values_mut() {
            entry.freeze_eligible_at = None;
        }
    }

    /// Evaluates keep-active exemptions and `FreezeUnit` safety guards for a stashed window at
    /// `now`.
    ///
    /// Never calls `FreezeUnit` directly on initial stash (transitions after the grace timer in
    /// [`Self::tick`]); immediately calls `ThawUnit` if an already-frozen window becomes exempt or
    /// loses freeze eligibility.
    pub fn evaluate_window(&mut self, ctx: &StashWindowContext, now: Instant) -> StashEvalDecision {
        let previous = self.tracked.get(&ctx.id).cloned();
        let prev_state = previous.as_ref().map(|entry| entry.state);
        let prev_unit = previous
            .as_ref()
            .and_then(|entry| entry.unit_name.as_deref());
        let prev_eligible_at = previous.as_ref().and_then(|entry| entry.freeze_eligible_at);

        // XWayland windows lack `xdg_toplevel::State::Suspended` and NEVER enter `ProcessFrozen`;
        // mirror `StashedExempt` so overview cards do not show a misleading "Suspended" badge.
        if !ctx.is_wayland || self.is_keep_active_exempt(ctx) {
            return self.track_exempt(ctx, prev_state, prev_unit);
        }

        let eligible_base = self.is_freeze_eligible_ignoring_transient_blocks(ctx);
        let eligible_now = eligible_base && !ctx.transient_freeze_block();
        if prev_state == Some(StashSuspendState::ProcessFrozen)
            && let Some(decision) = self.retain_frozen_unit(ctx, prev_unit, eligible_now)
        {
            return decision;
        }

        // Preserve any already-running grace timer while base freeze eligibility remains true so
        // unrelated re-evaluations or waiting on explicit sync do not reset the 250 ms countdown.
        let freeze_eligible_at = if eligible_base {
            Some(prev_eligible_at.unwrap_or_else(|| now + self.config.freeze_grace_duration()))
        } else {
            None
        };

        self.tracked.insert(
            ctx.id,
            TrackedStashedWindow {
                state: StashSuspendState::WaylandSuspended,
                unit_name: ctx.systemd_unit.clone(),
                freeze_eligible_at,
            },
        );

        StashEvalDecision {
            state: StashSuspendState::WaylandSuspended,
            set_wayland_suspended: true,
            changed: prev_state != Some(StashSuspendState::WaylandSuspended),
            thaw_error: None,
        }
    }

    pub(crate) fn promote_if_exempt(
        &mut self,
        ctx: &StashWindowContext,
    ) -> Option<StashEvalDecision> {
        if ctx.is_wayland && !self.is_keep_active_exempt(ctx) {
            return None;
        }
        let previous = self.tracked.get(&ctx.id).cloned();
        let prev_state = previous.as_ref().map(|entry| entry.state);
        let prev_unit = previous
            .as_ref()
            .and_then(|entry| entry.unit_name.as_deref());
        Some(self.track_exempt(ctx, prev_state, prev_unit))
    }

    fn track_exempt(
        &mut self,
        ctx: &StashWindowContext,
        prev_state: Option<StashSuspendState>,
        prev_unit: Option<&str>,
    ) -> StashEvalDecision {
        if let Some((unit, error)) = self.failed_exempt_thaw_unit(prev_state, prev_unit) {
            return self.retain_failed_frozen_window(ctx.id, &unit, error);
        }
        self.tracked.insert(
            ctx.id,
            TrackedStashedWindow {
                state: StashSuspendState::StashedExempt,
                unit_name: ctx.is_wayland.then(|| ctx.systemd_unit.clone()).flatten(),
                freeze_eligible_at: None,
            },
        );
        StashEvalDecision {
            state: StashSuspendState::StashedExempt,
            set_wayland_suspended: false,
            changed: prev_state != Some(StashSuspendState::StashedExempt),
            thaw_error: None,
        }
    }

    fn failed_exempt_thaw_unit(
        &mut self,
        prev_state: Option<StashSuspendState>,
        prev_unit: Option<&str>,
    ) -> Option<(String, String)> {
        if prev_state != Some(StashSuspendState::ProcessFrozen) {
            return None;
        }
        let unit = prev_unit?;
        match self.thaw_tracked_unit(unit) {
            ThawOutcome::Failed { error, .. } => Some((unit.to_owned(), error)),
            ThawOutcome::Thawed | ThawOutcome::NotFrozen => None,
        }
    }

    fn retain_failed_frozen_window(
        &mut self,
        id: WindowId,
        unit: &str,
        error: String,
    ) -> StashEvalDecision {
        self.tracked.insert(
            id,
            TrackedStashedWindow {
                state: StashSuspendState::ProcessFrozen,
                unit_name: Some(unit.to_owned()),
                freeze_eligible_at: None,
            },
        );
        StashEvalDecision {
            state: StashSuspendState::ProcessFrozen,
            set_wayland_suspended: true,
            changed: false,
            thaw_error: Some(error),
        }
    }

    fn retain_frozen_unit(
        &mut self,
        ctx: &StashWindowContext,
        prev_unit: Option<&str>,
        eligible_now: bool,
    ) -> Option<StashEvalDecision> {
        let still_same_frozen_unit = eligible_now
            && prev_unit.is_some_and(|u| {
                ctx.systemd_unit.as_deref() == Some(u) && self.frozen_units.contains(u)
            });
        if still_same_frozen_unit {
            return Some(StashEvalDecision {
                state: StashSuspendState::ProcessFrozen,
                set_wayland_suspended: true,
                changed: false,
                thaw_error: None,
            });
        }
        if let Some(unit) = prev_unit
            && let ThawOutcome::Failed { error, .. } = self.thaw_tracked_unit(unit)
        {
            self.cancel_freeze(ctx.id);
            return Some(StashEvalDecision {
                state: StashSuspendState::ProcessFrozen,
                set_wayland_suspended: true,
                changed: false,
                thaw_error: Some(error),
            });
        }
        None
    }

    /// Advances pending 250 ms grace timers at `now`, re-verifying every guard (including
    /// explicit-sync readiness) before calling `systemd --user` `FreezeUnit`.
    ///
    /// When freezing is deferred due to an unsignaled explicit-sync acquire point or active child
    /// workload, advances `freeze_eligible_at` forward by [`FREEZE_DEFER_POLL_MS`] (`50 ms`) so
    /// [`Self::next_deadline`] never returns `Duration::ZERO` in a busy loop.
    ///
    /// Returns all `(WindowId, StashSuspendState)` transitions produced on this tick.
    pub fn tick(
        &mut self,
        now: Instant,
        contexts: &[StashWindowContext],
    ) -> Vec<(WindowId, StashSuspendState)> {
        let mut transitions = Vec::new();
        for ctx in contexts {
            if let Some(state) = self.tick_window(ctx, now) {
                transitions.push((ctx.id, state));
            }
        }
        transitions
    }

    fn tick_window(&mut self, ctx: &StashWindowContext, now: Instant) -> Option<StashSuspendState> {
        if !self.tracked.get(&ctx.id)?.freeze_due(now) {
            return None;
        }

        // Re-evaluate exemptions and all freeze safety guards before invoking `FreezeUnit`.
        if !ctx.is_wayland || self.is_keep_active_exempt(ctx) {
            let decision = self.evaluate_window(ctx, now);
            return decision.changed.then_some(decision.state);
        }
        if !self.is_freeze_eligible_ignoring_transient_blocks(ctx) {
            self.cancel_freeze(ctx.id);
            return None;
        }
        // Transient guards (explicit-sync acquire fence or active child workload): reschedule
        // with bounded 50 ms backoff so the compositor loop never busy-spins at 100% CPU.
        if ctx.transient_freeze_block() {
            if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                entry_mut.freeze_eligible_at =
                    Some(now + Duration::from_millis(FREEZE_DEFER_POLL_MS));
            }
            return None;
        }

        self.freeze_window(ctx)
    }

    fn cancel_freeze(&mut self, id: WindowId) {
        if let Some(entry) = self.tracked.get_mut(&id) {
            entry.freeze_eligible_at = None;
        }
    }

    fn freeze_window(&mut self, ctx: &StashWindowContext) -> Option<StashSuspendState> {
        let Some(unit) = ctx.systemd_unit.clone() else {
            self.cancel_freeze(ctx.id);
            return None;
        };

        match self.freezer.freeze_unit(&unit) {
            Ok(()) => {
                info!(
                    window_id = ctx.id.0,
                    unit = %unit,
                    "froze isolated systemd user unit for stashed window"
                );
                self.frozen_units.insert(unit.clone());
                if let Some(entry_mut) = self.tracked.get_mut(&ctx.id) {
                    entry_mut.state = StashSuspendState::ProcessFrozen;
                    entry_mut.unit_name = Some(unit);
                    entry_mut.freeze_eligible_at = None;
                }
                Some(StashSuspendState::ProcessFrozen)
            }
            Err(err) => {
                debug!(
                    window_id = ctx.id.0,
                    unit = %unit,
                    error = %err,
                    "FreezeUnit failed; keeping stashed window in WaylandSuspended"
                );
                self.cancel_freeze(ctx.id);
                None
            }
        }
    }

    /// Returns the shortest remaining [`Duration`] until the next pending grace-period freeze
    /// deadline at `now`, or `None` when no stashed window is awaiting freeze.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        let mut shortest: Option<Duration> = None;
        for entry in self.tracked.values() {
            if entry.state != StashSuspendState::WaylandSuspended {
                continue;
            }
            let Some(deadline) = entry.freeze_eligible_at else {
                continue;
            };
            let rem = deadline.saturating_duration_since(now);
            shortest = Some(match shortest {
                Some(cur) => cur.min(rem),
                None => rem,
            });
        }
        shortest
    }

    pub fn resume_window(&mut self, id: WindowId) -> ThawOutcome {
        let Some(entry) = self.tracked.get(&id).cloned() else {
            return ThawOutcome::NotFrozen;
        };
        if entry.state == StashSuspendState::ProcessFrozen
            && let Some(unit) = entry.unit_name
        {
            let outcome = self.thaw_tracked_unit(&unit);
            if !outcome.is_failed() {
                self.tracked.remove(&id);
            } else {
                self.cancel_freeze(id);
            }
            return outcome;
        }
        self.tracked.remove(&id);
        ThawOutcome::NotFrozen
    }

    pub fn thaw_window(&mut self, id: WindowId) -> ThawOutcome {
        let Some(unit) = self.take_frozen_unit_for_thaw(id) else {
            return ThawOutcome::NotFrozen;
        };
        let outcome = self.thaw_tracked_unit(&unit);
        if !outcome.is_failed() {
            self.downgrade_window_if_frozen(id);
        }
        outcome
    }

    fn take_frozen_unit_for_thaw(&mut self, id: WindowId) -> Option<String> {
        let entry = self.tracked.get_mut(&id)?;
        entry.freeze_eligible_at = None;
        (entry.state == StashSuspendState::ProcessFrozen)
            .then(|| entry.unit_name.clone())
            .flatten()
    }

    fn downgrade_window_if_frozen(&mut self, id: WindowId) {
        if let Some(entry) = self.tracked.get_mut(&id)
            && entry.state == StashSuspendState::ProcessFrozen
        {
            entry.state = StashSuspendState::WaylandSuspended;
        }
    }

    pub fn thaw_unit_if_frozen(&mut self, unit: &str) -> UnitThawResult {
        self.clear_freeze_deadline_for_unit(unit);
        let outcome = self.thaw_tracked_unit(unit);
        let downgraded = if outcome.is_failed() {
            Vec::new()
        } else {
            self.downgrade_frozen_windows_in_unit(unit)
        };
        UnitThawResult {
            downgraded,
            outcome,
        }
    }

    fn clear_freeze_deadline_for_unit(&mut self, unit: &str) {
        for entry in self.tracked.values_mut() {
            if entry.unit_name.as_deref() == Some(unit) {
                entry.freeze_eligible_at = None;
            }
        }
    }

    fn downgrade_frozen_windows_in_unit(&mut self, unit: &str) -> Vec<WindowId> {
        self.tracked
            .iter_mut()
            .filter(|(_, entry)| {
                entry.unit_name.as_deref() == Some(unit)
                    && entry.state == StashSuspendState::ProcessFrozen
            })
            .map(|(&win_id, entry)| {
                entry.state = StashSuspendState::WaylandSuspended;
                win_id
            })
            .collect()
    }

    /// Records a Wayland outbound flush `WouldBlock` (`EAGAIN`) event for `client_id`.
    ///
    /// Once sustained (`>= BACKPRESSURE_THAW_THRESHOLD`), proactively thaws every `ProcessFrozen`
    /// window owned by that client (downgrading to `WaylandSuspended`) so the client drains its
    /// Wayland socket instead of being disconnected by `wayland-server`.
    pub fn on_client_flush_backpressure(
        &mut self,
        client_id: ClientId,
        windows_for_client: &[WindowId],
    ) -> Vec<(WindowId, ThawOutcome)> {
        let count = self
            .client_backpressure_counts
            .entry(client_id.clone())
            .and_modify(|c| *c = c.saturating_add(1))
            .or_insert(1);
        if *count < BACKPRESSURE_THAW_THRESHOLD {
            return Vec::new();
        }
        self.client_backpressure_counts.remove(&client_id);
        let mut outcomes = Vec::new();
        for &win_id in windows_for_client {
            let outcome = self.thaw_window(win_id);
            if !matches!(outcome, ThawOutcome::NotFrozen) {
                outcomes.push((win_id, outcome));
            }
        }
        outcomes
    }

    /// Clears the accumulated flush-backpressure counter for `client_id` after a clean flush.
    pub fn clear_client_backpressure(&mut self, client_id: &ClientId) {
        self.client_backpressure_counts.remove(client_id);
    }

    /// Clears all accumulated flush-backpressure counters.
    pub fn clear_all_backpressure(&mut self) {
        self.client_backpressure_counts.clear();
    }

    fn thaw_tracked_unit(&mut self, unit: &str) -> ThawOutcome {
        if !self.frozen_units.contains(unit) {
            return ThawOutcome::NotFrozen;
        }
        match self.freezer.thaw_unit(unit) {
            Ok(()) => {
                self.frozen_units.remove(unit);
                info!(unit = %unit, "thawed systemd user unit");
                ThawOutcome::Thawed
            }
            Err(error) => {
                warn!(
                    unit = %unit,
                    error = %error,
                    "failed to thaw systemd user unit; retaining for retry and cleanup"
                );
                ThawOutcome::Failed {
                    unit: unit.to_owned(),
                    error,
                }
            }
        }
    }

    fn is_keep_active_exempt(&self, ctx: &StashWindowContext) -> bool {
        if self.config.is_never_suspend(&ctx.app_id) {
            return true;
        }
        if ctx.has_idle_inhibitor || ctx.is_being_captured {
            return true;
        }
        if let Some(pid) = ctx.client_pid
            && self
                .activity_snapshot
                .active_media_pids
                .binary_search(&pid)
                .is_ok()
        {
            return true;
        }
        if let Some(unit) = ctx.systemd_unit.as_deref()
            && self.active_media_units.contains(unit)
        {
            return true;
        }
        matches_active_media_app_name(&ctx.app_id, &self.activity_snapshot.active_media_app_names)
    }

    fn is_freeze_eligible_ignoring_transient_blocks(&self, ctx: &StashWindowContext) -> bool {
        if !self.config.enable_freeze || !self.activity_snapshot_fresh {
            return false;
        }
        if !ctx.supports_process_freeze() {
            return false;
        }
        if self.config.is_never_freeze(&ctx.app_id) || ctx.owns_selection {
            return false;
        }
        self.is_freezable_app_unit(ctx)
    }

    fn is_freezable_app_unit(&self, ctx: &StashWindowContext) -> bool {
        let Some(unit) = ctx.systemd_unit.as_deref() else {
            return false;
        };
        if !is_isolated_app_systemd_unit(unit) {
            return false;
        }
        if let Some(pid) = ctx.client_pid
            && self
                .activity_snapshot
                .dbus_service_pids
                .binary_search(&pid)
                .is_ok()
        {
            return false;
        }
        !self.dbus_service_units.contains(unit)
    }
}

/// Matches a window `app_id` (or its reverse-DNS leaf segment, e.g. `"org.mozilla.firefox"` ->
/// `"firefox"`) against normalized lowercase `active_media_app_names`.
#[must_use]
pub fn matches_active_media_app_name(app_id: &str, active_names: &[String]) -> bool {
    if active_names.is_empty() {
        return false;
    }
    let normalized = app_id.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    let leaf = normalized
        .rsplit('.')
        .next()
        .unwrap_or(&normalized)
        .strip_suffix(".desktop")
        .unwrap_or_else(|| normalized.rsplit('.').next().unwrap_or(&normalized));
    active_names.iter().any(|name| {
        let candidate = name.trim().to_ascii_lowercase();
        let candidate_stem = candidate.strip_suffix(".desktop").unwrap_or(&candidate);
        !candidate_stem.is_empty()
            && (candidate_stem == normalized
                || candidate_stem == leaf
                || normalized
                    .strip_suffix(".desktop")
                    .is_some_and(|stem| stem == candidate_stem))
    })
}

#[cfg(test)]
mod tests;
