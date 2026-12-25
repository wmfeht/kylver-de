// SPDX-License-Identifier: MIT

//! Hybrid Wayland/systemd window stash suspend/freeze/thaw orchestration on [`KylverState`].

use std::{
    collections::HashSet,
    os::unix::io::AsFd,
    time::{Duration, Instant},
};

use kylver_core::{Action, StashSuspendState, WindowId};
use smithay::reexports::{
    wayland_protocols::xdg::shell::server::xdg_toplevel,
    wayland_server::{Display, Resource, backend::ClientId, protocol::wl_surface::WlSurface},
};

use crate::{
    stash::{StashEvalDecision, StashWindowContext, ThawOutcome, open_pidfd},
    syncobj::surface_has_unsignaled_acquire_point,
    xwayland::ManagedWindow,
};

use super::KylverState;

fn unset_wayland_suspended_if_set(window: Option<&ManagedWindow>) {
    let Some(ManagedWindow::Wayland(toplevel)) = window else {
        return;
    };
    let was_suspended = toplevel.with_pending_state(|pending| {
        let had = pending.states.contains(xdg_toplevel::State::Suspended);
        pending.states.unset(xdg_toplevel::State::Suspended);
        had
    });
    if was_suspended {
        toplevel.send_configure();
    }
}

impl KylverState {
    /// Returns `true` if `xdg_wm_base::ping` hung-client checks should be sent for `id`.
    ///
    /// Always returns `false` for `ProcessFrozen` stashed windows so frozen clients are never
    /// falsely flagged as unresponsive.
    #[must_use]
    pub fn should_ping_window(&self, id: WindowId) -> bool {
        !self.stash.is_window_frozen(id)
    }

    /// Returns the shortest remaining duration until any stashed window's 250 ms freeze grace timer
    /// expires at `now`.
    #[must_use]
    pub fn next_stash_freeze_deadline(&self, now: Instant) -> Option<Duration> {
        self.stash.next_deadline(now)
    }

    /// Ingests an [`kylver_protocol::ipc::ActivitySnapshot`] pushed from `kylver-shell` over
    /// `kylver_shell_v1` v6 and re-evaluates all stashed windows.
    pub fn on_shell_activity_snapshot(&mut self, snapshot: kylver_protocol::ipc::ActivitySnapshot) {
        self.stash.on_activity_snapshot(snapshot);
        self.reevaluate_stashed_windows();
    }

    /// Shell-restart fail-safe: marks the shell activity snapshot stale so all new `FreezeUnit`
    /// transitions hold at `WaylandSuspended` until a fresh `sync_activity_snapshot` arrives.
    pub fn on_shell_activity_disconnected(&mut self) {
        self.stash.on_shell_disconnected();
        self.clear_hdr_ab_compare_and_notify();
        self.clear_active_hdr_popover_target();
    }

    /// Flushes outgoing Wayland events to all clients, explicitly probing per-client flush status
    /// for any `ClientId` currently owning a `ProcessFrozen` stashed window so sustained
    /// `WouldBlock` (`EAGAIN`) backpressure proactively thaws that client instead of letting
    /// `wayland-server` disconnect it.
    ///
    /// # Errors
    /// Returns any non-`WouldBlock` I/O error returned by `display.flush_clients()`.
    pub fn flush_display_clients(&mut self, display: &mut Display<Self>) -> std::io::Result<()> {
        let frozen_clients = self.frozen_window_client_ids();
        for client_id in frozen_clients {
            match display.backend().flush(Some(client_id.clone())) {
                Ok(()) => self.stash.clear_client_backpressure(&client_id),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    self.on_frozen_client_flush_would_block(&client_id);
                }
                Err(_) => {}
            }
        }
        match display.flush_clients() {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn wayland_window_client_id(&self, id: WindowId) -> Option<ClientId> {
        let ManagedWindow::Wayland(tl) = self.windows.get(&id)? else {
            return None;
        };
        self.display_handle
            .get_client(tl.wl_surface().id())
            .ok()
            .map(|c| c.id())
    }

    /// Returns distinct Wayland [`ClientId`]s that currently own at least one `ProcessFrozen`
    /// window.
    fn frozen_window_client_ids(&self) -> Vec<ClientId> {
        let mut seen: HashSet<ClientId> = HashSet::new();
        let mut out = Vec::new();
        for win_id in self.stash.frozen_window_ids() {
            if let Some(cid) = self.wayland_window_client_id(win_id)
                && seen.insert(cid.clone())
            {
                out.push(cid);
            }
        }
        out
    }

    /// Records a per-client `WouldBlock` (`EAGAIN`) flush event for `client_id` and proactively
    /// thaws its `ProcessFrozen` windows once backpressure becomes sustained.
    pub fn on_frozen_client_flush_would_block(&mut self, client_id: &ClientId) {
        let windows_for_client: Vec<WindowId> = self
            .stash
            .frozen_window_ids()
            .into_iter()
            .filter(|&win_id| self.wayland_window_client_id(win_id).as_ref() == Some(client_id))
            .collect();
        let transitions = self
            .stash
            .on_client_flush_backpressure(client_id.clone(), &windows_for_client);
        for (win_id, state) in transitions {
            self.mirror_window_suspend_state(win_id, state);
        }
    }

    /// Immediately thaws any `ProcessFrozen` windows owned by `client_id` (e.g. before reading a
    /// clipboard or primary-selection paste pipe from that client).
    pub(crate) fn thaw_frozen_windows_for_client(&mut self, client_id: &ClientId) {
        let matching_ids: Vec<WindowId> = self
            .windows
            .keys()
            .copied()
            .filter(|&win_id| {
                self.stash.is_window_frozen(win_id)
                    && self.wayland_window_client_id(win_id).as_ref() == Some(client_id)
            })
            .collect();
        for win_id in matching_ids {
            match self.stash.thaw_window(win_id) {
                ThawOutcome::Thawed => {
                    self.clear_stash_resume_failure(win_id);
                    self.mirror_window_suspend_state(win_id, StashSuspendState::WaylandSuspended);
                }
                ThawOutcome::NotFrozen => {}
                ThawOutcome::Failed { error, .. } => {
                    self.record_stash_resume_failure(win_id, &error, false);
                    self.mirror_window_suspend_state(win_id, StashSuspendState::ProcessFrozen);
                }
            }
        }
    }

    /// Resolves the native Wayland client ID and OS peer PID for `id` (never XWayland), preferring
    /// the PID captured at toplevel creation when available.
    fn wayland_client_and_pid(&self, id: WindowId) -> Option<(ClientId, Option<u32>)> {
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&id)? else {
            return None;
        };
        let client = self
            .display_handle
            .get_client(toplevel.wl_surface().id())
            .ok()?;
        let pid = self
            .wayland_window_pidfds
            .get(&id)
            .map(|(captured_pid, _)| *captured_pid)
            .or_else(|| {
                client
                    .get_credentials(&self.display_handle)
                    .ok()
                    .and_then(|creds| u32::try_from(creds.pid).ok())
                    .filter(|&p| p > 0)
            });
        Some((client.id(), pid))
    }

    /// Captures the native Wayland client's `(pid, pidfd)` at toplevel creation so later systemd
    /// unit resolution is immune to connect-to-stash PID reuse.
    pub(super) fn capture_wayland_window_pidfd(&mut self, id: WindowId) {
        let Some((_, Some(pid))) = self.wayland_client_and_pid(id) else {
            return;
        };
        if let Some(pidfd) = open_pidfd(pid) {
            self.wayland_window_pidfds.insert(id, (pid, pidfd));
        }
    }

    /// Resolves (with PID-level caching) the systemd user unit name for a native Wayland window
    /// `id` via its captured `pidfd` (never XWayland).
    pub(super) fn resolve_wayland_window_systemd_unit(&mut self, id: WindowId) -> Option<String> {
        if let Some((pid, pidfd)) = self.wayland_window_pidfds.get(&id) {
            let pid = *pid;
            let borrowed = pidfd.as_fd();
            return self.stash.resolve_unit_for_pidfd_cached(borrowed, pid);
        }
        let (_, Some(pid)) = self.wayland_client_and_pid(id)? else {
            return None;
        };
        let pidfd = open_pidfd(pid)?;
        let resolved = self.stash.resolve_unit_for_pidfd_cached(pidfd.as_fd(), pid);
        self.wayland_window_pidfds.insert(id, (pid, pidfd));
        resolved
    }

    fn count_live_windows_in_unit(&mut self, id: WindowId, target_unit: Option<&str>) -> usize {
        let Some(target_unit) = target_unit else {
            return 0;
        };
        let other_wayland_ids: Vec<WindowId> = self
            .windows
            .iter()
            .filter_map(|(&other_id, managed)| {
                (other_id != id && matches!(managed, ManagedWindow::Wayland(_))).then_some(other_id)
            })
            .collect();
        let mut count = 1_usize;
        for other_id in other_wayland_ids {
            if self
                .resolve_wayland_window_systemd_unit(other_id)
                .as_deref()
                == Some(target_unit)
            {
                count += 1;
            }
        }
        count
    }

    fn wayland_has_unsignaled_sync(&self, id: WindowId, surface: &WlSurface) -> bool {
        #[cfg(test)]
        let test_flag = self.test_unsignaled_sync_windows.contains(&id);
        #[cfg(not(test))]
        let test_flag = {
            let _ = id;
            false
        };
        test_flag || surface_has_unsignaled_acquire_point(surface)
    }

    fn wayland_has_active_child_workload(client_pid: Option<u32>) -> bool {
        #[cfg(test)]
        {
            let _ = client_pid;
            false
        }
        #[cfg(not(test))]
        {
            client_pid.is_some_and(crate::stash::process_has_active_pty_or_child_workload)
        }
    }

    fn build_wayland_stash_context(
        &mut self,
        id: WindowId,
        app_id: String,
        surface: &WlSurface,
    ) -> StashWindowContext {
        let (client_id, client_pid) = match self.wayland_client_and_pid(id) {
            Some((cid, pid)) => (Some(cid), pid),
            None => (None, None),
        };
        let systemd_unit = self.resolve_wayland_window_systemd_unit(id);
        let live_windows_in_unit = self.count_live_windows_in_unit(id, systemd_unit.as_deref());
        let has_idle_inhibitor = self.idle_tracker.surface_has_inhibitor(surface)
            || client_id.as_ref().is_some_and(|cid| {
                self.idle_tracker
                    .client_has_inhibitor(&self.display_handle, cid)
            });
        let is_being_captured =
            self.image_capture.is_window_captured(id) || self.capture.is_recording_window(id);
        let owns_selection = client_id.as_ref().is_some_and(|cid| {
            self.clipboard_owner_client.as_ref() == Some(cid)
                || self.primary_selection_owner_client.as_ref() == Some(cid)
        });

        StashWindowContext {
            id,
            app_id,
            is_wayland: true,
            client_pid,
            systemd_unit,
            live_windows_in_unit,
            has_idle_inhibitor,
            is_being_captured,
            owns_selection,
            has_unsignaled_explicit_sync: self.wayland_has_unsignaled_sync(id, surface),
            has_active_child_workload: Self::wayland_has_active_child_workload(client_pid),
        }
    }

    fn build_minimal_stash_context(
        &self,
        id: WindowId,
        app_id: String,
        is_wayland: bool,
    ) -> StashWindowContext {
        StashWindowContext {
            id,
            app_id,
            is_wayland,
            client_pid: None,
            systemd_unit: None,
            live_windows_in_unit: 0,
            has_idle_inhibitor: false,
            is_being_captured: self.image_capture.is_window_captured(id)
                || self.capture.is_recording_window(id),
            owns_selection: false,
            has_unsignaled_explicit_sync: false,
            has_active_child_workload: false,
        }
    }

    /// Builds the full safety evaluation context for a managed or core-only stashed window `id`.
    fn build_stash_window_context(&mut self, id: WindowId) -> Option<StashWindowContext> {
        let app_id = self.core.window(id)?.app_id.clone();
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(tl)) => {
                let surface = tl.wl_surface().clone();
                Some(self.build_wayland_stash_context(id, app_id, &surface))
            }
            Some(ManagedWindow::X11(_)) => {
                Some(self.build_minimal_stash_context(id, app_id, false))
            }
            None => Some(self.build_minimal_stash_context(id, app_id, true)),
        }
    }

    pub(super) fn mirror_window_suspend_state(&mut self, id: WindowId, state: StashSuspendState) {
        let _ = kylver_core::reduce_with_layout(
            &mut self.core,
            Action::WindowSuspendStateChanged { id, state },
            None,
        );
        self.needs_redraw = true;
        self.decorations_dirty = true;
    }

    fn apply_stash_eval_decision(&mut self, id: WindowId, decision: StashEvalDecision) {
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(toplevel)) => {
                let needs_configure = toplevel.with_pending_state(|pending| {
                    let had_suspended = pending.states.contains(xdg_toplevel::State::Suspended);
                    let had_activated = pending.states.contains(xdg_toplevel::State::Activated);
                    let had_fullscreen = pending.states.contains(xdg_toplevel::State::Fullscreen);
                    pending.states.unset(xdg_toplevel::State::Activated);
                    pending.states.unset(xdg_toplevel::State::Fullscreen);
                    if decision.set_wayland_suspended {
                        pending.states.set(xdg_toplevel::State::Suspended);
                    } else {
                        pending.states.unset(xdg_toplevel::State::Suspended);
                    }
                    had_activated
                        || had_fullscreen
                        || (had_suspended != decision.set_wayland_suspended)
                });
                if needs_configure {
                    toplevel.send_configure();
                }
            }
            Some(ManagedWindow::X11(x11)) => {
                let _ = x11.set_fullscreen(false);
                let _ = x11.set_activated(false);
            }
            None => {}
        }
        self.mirror_window_suspend_state(id, decision.state);
    }

    /// Evaluates keep-active exemptions and freeze eligibility for a single stashed window `id`.
    pub fn evaluate_stash_suspend_for_window(&mut self, id: WindowId, now: Instant) {
        if !self.core.is_window_stashed(id) {
            return;
        }
        let Some(ctx) = self.build_stash_window_context(id) else {
            return;
        };
        let decision = self.stash.evaluate_window(&ctx, now);
        self.apply_stash_eval_decision(id, decision);
    }

    /// Re-evaluates all currently stashed windows (called when `ActivitySnapshot`, idle
    /// inhibitors, toplevel captures, selection ownership, or `[stash]` config changes).
    pub fn reevaluate_stashed_windows(&mut self) {
        let stashed_ids = self.core.stashed_window_order();
        if stashed_ids.is_empty() {
            return;
        }
        let now = Instant::now();
        for id in stashed_ids {
            self.evaluate_stash_suspend_for_window(id, now);
        }
    }

    fn collect_due_stash_contexts(&mut self, now: Instant) -> Vec<StashWindowContext> {
        let due_ids = self.stash.due_freeze_window_ids(now);
        let mut contexts = Vec::with_capacity(due_ids.len());
        for id in due_ids {
            if !self.core.is_window_stashed(id) {
                continue;
            }
            if let Some(ctx) = self.build_stash_window_context(id) {
                contexts.push(ctx);
            }
        }
        contexts
    }

    /// Advances stashed-window 250 ms freeze grace timers at `now` and mirrors any resulting
    /// [`StashSuspendState`] transitions into `kylver-core`.
    ///
    /// Performs an O(1) early return when no freeze deadline is currently due (zero per-frame
    /// D-Bus/proc overhead). Returns `true` if any stashed window transitioned state.
    pub fn tick_stash_suspend(&mut self, now: Instant) -> bool {
        if !self.stash.has_due_freeze(now) {
            return false;
        }
        let contexts = self.collect_due_stash_contexts(now);
        if contexts.is_empty() {
            return false;
        }
        let transitions = self.stash.tick(now, &contexts);
        if transitions.is_empty() {
            return false;
        }
        for (id, next_state) in transitions {
            if next_state == StashSuspendState::StashedExempt {
                unset_wayland_suspended_if_set(self.windows.get(&id));
            }
            self.mirror_window_suspend_state(id, next_state);
        }
        self.push_shell_state_snapshot();
        true
    }

    pub(super) fn wake_stashed_toplevel_before_close(&mut self, id: WindowId) -> bool {
        let is_stashed = self.core.is_window_stashed(id);
        if !is_stashed && !self.stash.is_window_frozen(id) {
            return true;
        }
        match self.stash.thaw_window(id) {
            ThawOutcome::Thawed => {
                let _ = self.clear_stash_resume_failure(id);
                let next = if is_stashed {
                    StashSuspendState::WaylandSuspended
                } else {
                    StashSuspendState::Active
                };
                self.mirror_window_suspend_state(id, next);
                self.wake_toplevel_for_close(id);
                true
            }
            ThawOutcome::NotFrozen => {
                let _ = self.clear_stash_resume_failure(id);
                self.wake_toplevel_for_close(id);
                true
            }
            ThawOutcome::Failed { error, .. } => {
                self.record_stash_resume_failure(id, &error, true);
                self.mirror_window_suspend_state(id, StashSuspendState::ProcessFrozen);
                self.push_shell_state_snapshot();
                false
            }
        }
    }

    fn wake_toplevel_for_close(&self, id: WindowId) {
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(_)) => {
                unset_wayland_suspended_if_set(self.windows.get(&id));
            }
            Some(ManagedWindow::X11(x11)) if x11.is_minimized() => {
                let _ = x11.set_suspended(false);
            }
            Some(ManagedWindow::X11(_)) | None => {}
        }
    }

    pub(super) fn send_window_close_now(&self, id: WindowId) {
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(toplevel)) => toplevel.send_close(),
            Some(ManagedWindow::X11(x11)) => {
                let _ = x11.close();
            }
            None => {}
        }
    }

    fn window_resume_label(&self, id: WindowId) -> String {
        let Some(win) = self.core.window(id) else {
            return "window".to_owned();
        };
        let app_id = win.app_id.trim();
        if !app_id.is_empty() {
            return app_id.to_owned();
        }
        let title = win.title.trim();
        if !title.is_empty() {
            return title.to_owned();
        }
        "window".to_owned()
    }

    pub(super) fn record_stash_resume_failure(
        &mut self,
        id: WindowId,
        error: &str,
        close_after_thaw: bool,
    ) {
        self.pending_stash_resumes.insert(id, close_after_thaw);
        if self.shell.is_connected() {
            let label = self.window_resume_label(id);
            let args_json = serde_json::json!([id.0.to_string(), label, error]).to_string();
            self.shell
                .send_hardware_command("notifications", "stash-resume-failed", &args_json);
        }
    }

    pub(crate) fn clear_stash_resume_failure(&mut self, id: WindowId) -> bool {
        let Some(close_after_thaw) = self.pending_stash_resumes.remove(&id) else {
            return false;
        };
        if self.shell.is_connected() {
            let args_json = serde_json::json!([id.0.to_string()]).to_string();
            self.shell
                .send_hardware_command("notifications", "stash-resume-cleared", &args_json);
        }
        close_after_thaw
    }

    pub fn retry_stash_resume(&mut self, id: WindowId) -> ThawOutcome {
        if self.core.window(id).is_none() {
            let _ = self.clear_stash_resume_failure(id);
            return self.stash.resume_window(id);
        }
        let is_stashed = self.core.is_window_stashed(id);
        let outcome = if is_stashed {
            self.stash.thaw_window(id)
        } else {
            self.stash.resume_window(id)
        };
        match &outcome {
            ThawOutcome::Thawed | ThawOutcome::NotFrozen => {
                let close_after_thaw = self.clear_stash_resume_failure(id);
                if is_stashed {
                    if outcome.was_thawed() {
                        self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
                    }
                    if close_after_thaw {
                        self.wake_toplevel_for_close(id);
                        self.send_window_close_now(id);
                    }
                } else {
                    unset_wayland_suspended_if_set(self.windows.get(&id));
                    self.mirror_window_suspend_state(id, StashSuspendState::Active);
                    if close_after_thaw {
                        self.send_window_close_now(id);
                    }
                }
            }
            ThawOutcome::Failed { error, .. } => {
                let close_after_thaw = self
                    .pending_stash_resumes
                    .get(&id)
                    .copied()
                    .unwrap_or(false);
                self.record_stash_resume_failure(id, error, close_after_thaw);
                self.mirror_window_suspend_state(id, StashSuspendState::ProcessFrozen);
            }
        }
        self.push_shell_state_snapshot();
        outcome
    }
}
