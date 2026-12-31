// SPDX-License-Identifier: MIT

use super::PendingPresentationFeedbacks;
use crate::{state::KylverState, xwayland::ManagedWindow};
use kylver_core::OutputId;
use smithay::{
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        compositor::{TraversalAction, with_surface_tree_downward},
        presentation::PresentationFeedbackCachedState,
    },
};

impl PendingPresentationFeedbacks {
    pub fn take_from_surface(&mut self, surface: &WlSurface) {
        with_surface_tree_downward(
            surface,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                let mut guard = states.cached_state.get::<PresentationFeedbackCachedState>();
                self.callbacks.append(&mut guard.current().callbacks);
                if let Some(barrier_id) =
                    crate::frame_pacing::active_fifo_barrier_id_from_states(states)
                {
                    self.fifo_barriers.push((surf.id(), barrier_id));
                }
            },
            |_, _, ()| true,
        );
    }

    pub(super) fn take_lock_surfaces(
        &mut self,
        state: &KylverState,
        output: Option<OutputId>,
        include_pointer: bool,
    ) {
        for entry in state.session_lock.live_surfaces() {
            if output.is_none_or(|id| entry.output_id == id) {
                self.take_from_surface(entry.lock_surface.wl_surface());
            }
        }
        if include_pointer {
            self.take_lock_cursor(state);
        }
    }

    fn take_lock_cursor(&mut self, state: &KylverState) {
        let CursorImageStatus::Surface(ref cursor) = state.cursor_status else {
            return;
        };
        let Some(lock_client) = state.session_lock.active_client_id() else {
            return;
        };
        if cursor.client().is_some_and(|c| c.id() == lock_client) {
            self.take_from_surface(cursor);
        }
    }

    pub(super) fn take_window(&mut self, window: &ManagedWindow) {
        let Some(wl) = window.wl_surface() else {
            return;
        };
        self.take_from_surface(&wl);
        if window.as_wayland().is_some() {
            for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                self.take_from_surface(popup.wl_surface());
            }
        }
    }

    pub(super) fn take_override_redirects(
        &mut self,
        state: &KylverState,
        output: Option<OutputId>,
    ) {
        for or_win in &state.override_redirect_windows {
            if output.is_some_and(|id| !override_redirect_on_output(state, or_win, id)) {
                continue;
            }
            if let Some(wl) = or_win.wl_surface() {
                self.take_from_surface(&wl);
            }
        }
    }

    fn take_panels(&mut self, state: &KylverState, output: Option<(OutputId, OutputId)>) {
        for panel in state.shell.panels() {
            if !panel.visible {
                continue;
            }
            if let Some((target, focused)) = output
                && panel.effective_output_id().unwrap_or(focused) != target
            {
                continue;
            }
            self.take_from_surface(&panel.surface);
        }
    }

    fn take_layer_surfaces(&mut self, state: &KylverState, output: Option<OutputId>) {
        for record in state.layer_shell.all_mapped_records() {
            if output.is_some_and(|id| record.output_id != id) {
                continue;
            }
            if !record.is_visible(state.core.has_fullscreen_on_output(record.output_id)) {
                continue;
            }
            self.take_from_surface(&record.wl_surface);
            for (popup, _loc) in PopupManager::popups_for_surface(&record.wl_surface) {
                self.take_from_surface(popup.wl_surface());
            }
        }
    }

    pub(super) fn take_output_shell(&mut self, state: &KylverState, output_id: OutputId) {
        let focused_output = state.core.focused_output();
        self.take_panels(state, Some((output_id, focused_output)));
        self.take_layer_surfaces(state, Some(output_id));

        for rune_rec in state.rune_surfaces.surfaces() {
            let visible_on_output = match state.surface_to_window.get(&rune_rec.surface_id) {
                Some(&win_id) => state
                    .core
                    .windows_back_to_front_on_output(output_id)
                    .iter()
                    .any(|w| w.id == win_id),
                None => focused_output == output_id,
            };
            if visible_on_output {
                self.take_from_surface(&rune_rec.surface);
            }
        }
    }

    pub(super) fn take_visible_shell(&mut self, state: &KylverState) {
        self.take_panels(state, None);
        self.take_layer_surfaces(state, None);

        for rune_rec in state.rune_surfaces.surfaces() {
            let visible = match state.surface_to_window.get(&rune_rec.surface_id) {
                Some(&win_id) => state.is_window_visible(win_id),
                None => true,
            };
            if visible {
                self.take_from_surface(&rune_rec.surface);
            }
        }
    }

    pub(super) fn take_pointer_surfaces(&mut self, state: &KylverState) {
        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status {
            self.take_from_surface(cursor_surface);
        }
        if let Some(ref dnd_icon) = state.dnd_icon {
            self.take_from_surface(&dnd_icon.surface);
        }
    }
}

fn override_redirect_on_output(
    state: &KylverState,
    or_win: &smithay::xwayland::X11Surface,
    output_id: OutputId,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    let geo = state.x11_surface_logical_rect(or_win);
    let cx = f64::from(geo.x) + f64::from(geo.width.max(1.0)) * 0.5;
    let cy = f64::from(geo.y) + f64::from(geo.height.max(1.0)) * 0.5;
    match state.output_at_point((cx, cy).into()) {
        Some(out) => out.id == output_id,
        None => state.primary_output().is_some_and(|p| p.id == output_id),
    }
}
