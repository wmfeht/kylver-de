// SPDX-License-Identifier: MIT

//! Idle inhibition (`zwp_idle_inhibit_manager_v1`), user activity notifications
//! (`ext-idle-notify-v1`), DPMS power requests, and lock-state shell broadcasts on
//! [`KylverState`].

use std::time::{Duration, Instant};

use kylver_core::{Action, DpmsMode, WindowId};
use smithay::{
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::IsAlive,
    wayland::compositor::{get_role, with_states},
};

use crate::output_registry::ManagedOutput;

use super::{KylverState, managed_window_metadata};

struct InhibitorPeer(String);

impl KylverState {
    fn is_surface_alive(surface: &WlSurface) -> bool {
        surface.is_alive() && surface.alive()
    }

    fn is_window_visible_for_idle(&self, win_id: WindowId) -> bool {
        self.core.window(win_id).is_some_and(|w| {
            self.core.is_workspace_key_visible(w.workspace_key())
                && !w.desired_pose.hidden
                && w.desired_pose.opacity > 0.01
        })
    }

    fn is_excluded_non_roleless_surface(&self, root: &WlSurface) -> bool {
        let root_id = root.id();
        if self.session_lock.contains_surface(&root_id)
            || self.unmapped_wayland_toplevels.contains_key(&root_id)
        {
            return true;
        }
        self.override_redirect_windows
            .iter()
            .any(|w| w.wl_surface().as_ref().is_some_and(|wl| wl.id() == root_id))
    }

    fn is_unlocked_surface_visible_for_idle(&self, surface: &WlSurface, root: &WlSurface) -> bool {
        if let Some(&win_id) = self.surface_to_window.get(&root.id()) {
            return self.is_window_visible_for_idle(win_id);
        }
        if let Some(panel) = self.shell.panel_for_surface(root) {
            return panel.visible
                && panel.effective_output_id().is_none_or(|oid| {
                    self.outputs
                        .get(oid)
                        .is_some_and(ManagedOutput::is_independent)
                });
        }
        if self.is_excluded_non_roleless_surface(root) {
            return false;
        }
        get_role(surface).is_none() && get_role(root).is_none()
    }

    /// Evaluates whether `surface` is currently visible on an active output for
    /// `zwp_idle_inhibit_manager_v1` purposes.
    ///
    /// While the session is locked, background windows, desktop shell panels, and role-less
    /// surfaces are censored and never inhibit idle; only a committed, live
    /// `ext_session_lock_surface_v1` that explicitly created an inhibitor counts as visible.
    ///
    /// While unlocked, plain role-less `wl_surface`s (with no window, panel, lock surface,
    /// subsurface, popup, or other Wayland role — e.g. `sway-audio-idle-inhibit`) are treated as
    /// visible, matching Sway and Hyprland. Unmapped `xdg_toplevel` surfaces retain the
    /// `"xdg_toplevel"` role and therefore do not inhibit idle while unmapped.
    #[must_use]
    pub fn is_surface_visible_for_idle_inhibit(&self, surface: &WlSurface) -> bool {
        self.visible_inhibitor_root(surface).is_some()
    }

    fn visible_inhibitor_root(&self, surface: &WlSurface) -> Option<WlSurface> {
        if !Self::is_surface_alive(surface) {
            return None;
        }
        let root = self.resolve_surface_root(surface)?;
        if !Self::is_surface_alive(&root) {
            return None;
        }
        let visible = if self.core.is_locked() {
            self.session_lock.live_surfaces().any(|entry| {
                entry.committed_frame && entry.lock_surface.wl_surface().id() == root.id()
            })
        } else {
            self.is_unlocked_surface_visible_for_idle(surface, &root)
        };
        visible.then_some(root)
    }

    fn active_inhibitor_roots(&self) -> impl Iterator<Item = WlSurface> {
        self.idle_tracker
            .inhibiting_surfaces()
            .filter_map(|surface| self.visible_inhibitor_root(surface))
    }

    // Build from live visibility: workspace and lock snapshots may precede the next timer poll.
    pub(super) fn wayland_inhibitors(&self) -> Vec<String> {
        let mut apps: Vec<_> = self
            .active_inhibitor_roots()
            .map(|root| self.inhibitor_label(&root))
            .collect();
        apps.sort_unstable();
        apps.dedup();
        apps
    }

    fn inhibitor_label(&self, root: &WlSurface) -> String {
        if let Some(window) = self
            .surface_to_window
            .get(&root.id())
            .and_then(|id| self.windows.get(id))
        {
            let (app_id, title) = managed_window_metadata(window);
            for label in [app_id.trim(), title.trim()] {
                if !label.is_empty() {
                    return label.to_owned();
                }
            }
        }
        // Cache the peer name on its surface, never reading procfs in the idle poll loop.
        with_states(root, |states| {
            states.data_map.insert_if_missing_threadsafe(|| {
                InhibitorPeer(
                    self.peer_name(root)
                        .unwrap_or_else(|| "Wayland app".to_owned()),
                )
            });
            states
                .data_map
                .get::<InhibitorPeer>()
                .expect("inserted above")
                .0
                .clone()
        })
    }

    fn peer_name(&self, surface: &WlSurface) -> Option<String> {
        let client = surface.client()?;
        let pid = client.get_credentials(&self.display_handle).ok()?.pid;
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_owned())
    }

    /// Prunes dead `zwp_idle_inhibit_manager_v1` surfaces, recomputes effective visibility across
    /// active workspaces, visible shell panels, and active lock surfaces, and updates
    /// [`Self::idle_tracker`] inhibition state at `now`.
    pub fn recompute_idle_inhibition(&mut self, now: Instant) {
        let _ = self.idle_tracker.prune_dead_inhibitors();
        if self.idle_tracker.inhibitor_surface_count() == 0 && !self.idle_tracker.is_inhibited() {
            return;
        }
        let changed = !self.active_inhibitor_roots().map(|root| root.id()).eq(self
            .idle_tracker
            .active_roots
            .iter()
            .cloned());
        if changed {
            self.idle_tracker.active_roots = self
                .active_inhibitor_roots()
                .map(|root| root.id())
                .collect();
        }
        self.idle_tracker
            .set_inhibited(!self.idle_tracker.active_roots.is_empty(), now);
        if changed {
            self.push_shell_state_snapshot();
        }
    }

    /// Records user input activity at `now`, resetting all `ext-idle-notify-v1` timers and
    /// emitting `resumed` for any currently idled notifications.
    pub fn notify_user_activity(&mut self, now: Instant) {
        self.idle_tracker.notify_activity(now);
    }

    /// Returns the shortest remaining [`Duration`] until the next `ext-idle-notify-v1` deadline
    /// at `now`, or `None` when no non-idled, uninhibited notifications are pending.
    #[must_use]
    pub fn next_idle_deadline(&self, now: Instant) -> Option<Duration> {
        self.idle_tracker.next_deadline(now)
    }

    /// Reconciles `zwp_idle_inhibit_manager_v1` surface liveness/visibility and polls all
    /// `ext-idle-notify-v1` timers at `now`, emitting `idled` events for expired deadlines.
    pub fn poll_idle_notifications(&mut self, now: Instant) {
        self.recompute_idle_inhibition(now);
        let _ = self.idle_tracker.poll(now);
    }

    /// Dispatches a DPMS power request (from `kylver_shell_manager_v1.set_dpms` or control IPC)
    /// targeting an optional connector name (`None` targets all connected outputs).
    pub fn request_dpms(&mut self, mode: DpmsMode, target_output: Option<String>) {
        self.pending_dpms_target_output = target_output;
        self.dispatch(Action::SetDpms(mode));
        self.pending_dpms_target_output = None;
    }

    /// Broadcasts `kylver_shell_manager_v1.dpms_changed(output_name, powered)` to v4+ shell
    /// managers only when the effective power state for `output_name` changed.
    pub(super) fn broadcast_dpms_if_changed(&mut self, output_name: &str, powered: bool) {
        if self.last_broadcast_dpms.get(output_name) == Some(&powered) {
            return;
        }
        self.last_broadcast_dpms
            .insert(output_name.to_owned(), powered);
        self.shell.broadcast_dpms_changed(output_name, powered);
    }

    /// Takes the latest pending `(powered, optional_output_name)` DPMS power state transition
    /// emitted by `Effect::ApplyDpms` for hardware/nested backends to execute.
    #[must_use]
    pub fn take_pending_dpms_apply(&mut self) -> Option<(bool, Option<String>)> {
        self.pending_dpms_apply.take()
    }

    /// Broadcasts `kylver_shell_manager_v1.lock_state_changed(locked, secure)` to v4+ shell
    /// managers whenever `(self.core.is_locked(), self.is_session_lock_secure())` transitions.
    pub(crate) fn sync_lock_state_broadcast(&mut self) {
        let prev = self.last_broadcast_lock_state;
        let current = (self.core.is_locked(), self.is_session_lock_secure());
        if current != prev {
            self.last_broadcast_lock_state = current;
            if current.0 && !prev.0 {
                // `enforce_lock_entry_lockdown` already invokes `clear_lock_transient_input_state`,
                // so guard against emitting a duplicate `"close"` command here.
                self.close_hdr_popover_if_active();
            }
            self.shell
                .broadcast_lock_state_changed(current.0, current.1);
        }
    }
}
