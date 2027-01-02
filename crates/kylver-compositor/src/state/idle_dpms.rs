// SPDX-License-Identifier: MIT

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
                && !w.is_hidden()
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
        if let Some(record) = self.layer_shell.record_for_surface(&root.id()) {
            let independent = self
                .outputs
                .get(record.output_id)
                .is_some_and(ManagedOutput::is_independent);
            return independent
                && record.is_visible(self.core.has_fullscreen_on_output(record.output_id));
        }
        if self.is_excluded_non_roleless_surface(root) {
            return false;
        }
        get_role(surface).is_none() && get_role(root).is_none()
    }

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
        apps.extend(self.idle_tracker.portal_inhibitor_labels());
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

    pub fn recompute_idle_inhibition(&mut self, now: Instant) {
        let _ = self.idle_tracker.prune_dead_inhibitors();
        if self.idle_tracker.inhibitor_surface_count() == 0
            && self.idle_tracker.portal_inhibitor_count() == 0
            && !self.idle_tracker.is_inhibited()
            && self.idle_tracker.active_roots.is_empty()
            && self.idle_tracker.active_portal_flags == 0
            && self.idle_tracker.active_portal_labels.is_empty()
        {
            return;
        }
        let surfaces_changed = !self.active_inhibitor_roots().map(|root| root.id()).eq(self
            .idle_tracker
            .active_roots
            .iter()
            .cloned());
        if surfaces_changed {
            self.idle_tracker.active_roots = self
                .active_inhibitor_roots()
                .map(|root| root.id())
                .collect();
        }
        let portal_flags = self.idle_tracker.portal_inhibit_flags();
        let portal_labels = self.idle_tracker.portal_inhibitor_labels();
        let portal_changed = portal_flags != self.idle_tracker.active_portal_flags
            || portal_labels != self.idle_tracker.active_portal_labels;
        if portal_changed {
            self.idle_tracker.active_portal_flags = portal_flags;
            self.idle_tracker.active_portal_labels = portal_labels;
        }
        let inhibited =
            !self.idle_tracker.active_roots.is_empty() || self.idle_tracker.portal_blocks_idle();
        self.idle_tracker.set_inhibited(inhibited, now);
        if surfaces_changed || portal_changed {
            self.push_shell_state_snapshot();
        }
    }

    pub fn notify_user_activity(&mut self, now: Instant) {
        self.idle_tracker.notify_activity(now);
    }

    #[must_use]
    pub fn next_idle_deadline(&self, now: Instant) -> Option<Duration> {
        self.idle_tracker.next_deadline(now)
    }

    pub fn poll_idle_notifications(&mut self, now: Instant) {
        self.recompute_idle_inhibition(now);
        let _ = self.idle_tracker.poll(now);
    }

    pub fn request_dpms(&mut self, mode: DpmsMode, target_output: Option<String>) {
        if let Some(output_name) = target_output {
            self.suppress_dpms_broadcast = true;
            let powered = if let Some(output_id) = self.core.output_id_by_name(&output_name) {
                self.dispatch(Action::SetOutputDpms {
                    output: output_id,
                    mode,
                });
                self.core
                    .desired_output_power(output_id)
                    .is_some_and(kylver_core::DesiredOutputPower::is_on)
            } else {
                self.dispatch(Action::SetDpms(mode));
                self.core.is_dpms_on()
            };
            self.suppress_dpms_broadcast = false;
            self.broadcast_dpms_if_changed(&output_name, powered);
            return;
        }
        self.dispatch(Action::SetDpms(mode));
    }

    pub(super) fn broadcast_dpms_if_changed(&mut self, output_name: &str, powered: bool) {
        if self.last_broadcast_dpms.get(output_name) == Some(&powered) {
            return;
        }
        self.last_broadcast_dpms
            .insert(output_name.to_owned(), powered);
        self.shell.broadcast_dpms_changed(output_name, powered);
    }

    #[must_use]
    pub const fn take_pending_wake_key_swallow(&mut self) -> bool {
        let armed = self.pending_wake_key_swallow;
        self.pending_wake_key_swallow = false;
        armed
    }

    #[must_use]
    pub const fn take_pending_suspend_request(&mut self) -> bool {
        let pending = self.pending_suspend_request;
        self.pending_suspend_request = false;
        pending
    }

    pub(crate) fn sync_lock_state_broadcast(&mut self) {
        let prev = self.last_broadcast_lock_state;
        let current = (self.core.is_locked(), self.is_session_lock_secure());
        if current != prev {
            self.last_broadcast_lock_state = current;
            if current.0 && !prev.0 {
                // `enforce_lock_entry_lockdown` already invokes `clear_lock_transient_input_state`,
                // so guard against emitting a duplicate `"close"` command here.
                self.close_hdr_popover_if_active();
                self.cancel_active_hotkeys_for_lock();
            }
            self.shell
                .broadcast_lock_state_changed(current.0, current.1);
            self.sync_portal_screensaver_state();
        }
    }
}
