// SPDX-License-Identifier: MIT

//! Visual bell pulse tracking and rate-limited `xdg_system_bell_v1::ring` handling on
//! [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, WindowId};
use smithay::{
    reexports::wayland_server::{Resource, backend::ClientId, protocol::wl_surface::WlSurface},
    wayland::compositor::get_parent,
};

use super::{
    BELL_MIN_INTERVAL, KylverState, MAX_BELL_RATE_LIMIT_CLIENTS, MAX_MODAL_CHAIN_DEPTH,
    VISUAL_BELL_DURATION,
};

impl KylverState {
    /// Returns the timestamp of the most recent visual bell pulse, if any.
    #[must_use]
    pub const fn last_visual_bell(&self) -> Option<Instant> {
        self.last_visual_bell
    }

    /// Returns the cumulative number of accepted `xdg_system_bell_v1::ring` requests.
    #[must_use]
    pub const fn system_bell_count(&self) -> u64 {
        self.system_bell_count
    }

    /// Drains the most recent pending system bell event (`Some(target_window_id)`) for
    /// `kylver-shell` or an audio bridge to trigger an audible system bell when configured.
    pub fn take_pending_bell_event(&mut self) -> Option<Option<WindowId>> {
        self.pending_bell_event.take()
    }

    /// Computes the normalized visual bell flash intensity in `0.0..=1.0` at `now` (decays
    /// smoothly to `0.0` over [`VISUAL_BELL_DURATION`], and returns `0.0` while session-locked).
    #[must_use]
    pub fn visual_bell_alpha(&self, now: Instant) -> f32 {
        if self.core.is_locked() {
            return 0.0;
        }
        let Some(started) = self.last_visual_bell else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= VISUAL_BELL_DURATION {
            return 0.0;
        }
        let t = elapsed.as_secs_f32() / VISUAL_BELL_DURATION.as_secs_f32();
        (1.0 - t).clamp(0.0, 1.0)
    }

    pub(super) fn record_visual_bell_pulse(&mut self, now: Instant) {
        if self.core.is_locked() {
            return;
        }
        if self
            .last_visual_bell
            .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
        {
            return;
        }
        self.last_visual_bell = Some(now);
        self.needs_redraw = true;
    }

    fn resolve_surface_window_id(&self, surface: &WlSurface) -> Option<WindowId> {
        let mut current = surface.clone();
        for _ in 0..MAX_MODAL_CHAIN_DEPTH {
            if let Some(&id) = self.surface_to_window.get(&current.id()) {
                return Some(id);
            }
            let Some(parent) = get_parent(&current) else {
                break;
            };
            if parent.id() == current.id() {
                break;
            }
            current = parent;
        }
        None
    }

    fn record_client_bell_rate_limit(&mut self, cid: ClientId, now: Instant) -> bool {
        if self
            .bell_last_ring_by_client
            .get(&cid)
            .is_some_and(|prev| now.saturating_duration_since(*prev) < BELL_MIN_INTERVAL)
        {
            return false;
        }
        if self.bell_last_ring_by_client.len() >= MAX_BELL_RATE_LIMIT_CLIENTS
            && let Some(oldest_key) = self
                .bell_last_ring_by_client
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| k.clone())
        {
            self.bell_last_ring_by_client.remove(&oldest_key);
        }
        self.bell_last_ring_by_client.insert(cid, now);
        true
    }

    fn accept_bell_rate_limit(&mut self, client_id: Option<ClientId>, now: Instant) -> bool {
        if let Some(cid) = client_id {
            return self.record_client_bell_rate_limit(cid, now);
        }
        if self
            .bell_last_unattributed_ring
            .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
        {
            return false;
        }
        self.bell_last_unattributed_ring = Some(now);
        true
    }

    /// Handles an `xdg_system_bell_v1::ring` request at an explicit monotonic timestamp `now`,
    /// enforcing session-lock gating, per-client / unattributed [`BELL_MIN_INTERVAL`] rate
    /// limiting, background-window urgency marking, and visual/shell bell hooks.
    ///
    /// Returns `true` when the bell was accepted (not locked and not rate-limited).
    pub(crate) fn ring_system_bell_at(
        &mut self,
        surface: Option<&WlSurface>,
        now: Instant,
    ) -> bool {
        if self.core.is_locked() {
            return false;
        }
        self.bell_last_ring_by_client
            .retain(|_, ts| now.saturating_duration_since(*ts) < BELL_MIN_INTERVAL);

        let client_id = surface.and_then(|wl| {
            wl.client()
                .or_else(|| self.display_handle.get_client(wl.id()).ok())
                .map(|c| c.id())
        });
        if !self.accept_bell_rate_limit(client_id, now) {
            return false;
        }

        let target_window = surface.and_then(|wl| self.resolve_surface_window_id(wl));
        if let Some(id) = target_window {
            let is_focused_visible = self.core.focused_window() == Some(id)
                && self
                    .core
                    .window(id)
                    .is_some_and(|w| self.core.is_workspace_key_visible(w.workspace_key()));
            if !is_focused_visible {
                self.dispatch(Action::SetUrgent { id, urgent: true });
            }
        }

        self.system_bell_count = self.system_bell_count.saturating_add(1);
        self.pending_bell_event = Some(target_window);
        self.record_visual_bell_pulse(now);
        true
    }
}
