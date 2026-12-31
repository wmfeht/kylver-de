// SPDX-License-Identifier: MIT

use std::{cell::Cell, time::Duration};

use kylver_core::{OutputId, WindowId};
use kylver_gpu::PanelId;
use smithay::{
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::IsAlive,
    wayland::compositor::{SurfaceAttributes, TraversalAction, with_surface_tree_downward},
    xwayland::X11Surface,
};

use crate::{output_registry::ManagedOutput, state::KylverState, xwayland::ManagedWindow};

pub(super) fn drm_frame_interval(refresh_mhz: u32) -> Duration {
    let hz_milli = u64::from(refresh_mhz.max(1_000));
    Duration::from_micros((1_000_000_000 / hz_milli).max(1_000))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct IdleFramePacingSources {
    pub(super) vrr_active: bool,
    pub(super) vrr_post_flip_ready: bool,
    pub(super) direct_scanout_tearing_active: bool,
    pub(super) async_flip_post_flip_ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct IdleFrameCallbackPacing {
    pub(super) refresh_mhz: u32,
    pub(super) unpaced_present_active: bool,
    pub(super) post_flip_immediate_available: bool,
}

impl IdleFrameCallbackPacing {
    #[must_use]
    pub(super) const fn from_sources(refresh_mhz: u32, src: IdleFramePacingSources) -> Self {
        let unpaced_present_active = src.vrr_active || src.direct_scanout_tearing_active;
        let post_flip_immediate_available = (src.vrr_active && src.vrr_post_flip_ready)
            || (src.direct_scanout_tearing_active && src.async_flip_post_flip_ready);
        Self {
            refresh_mhz,
            unpaced_present_active,
            post_flip_immediate_available,
        }
    }

    const fn allow_immediate(self) -> bool {
        self.unpaced_present_active && self.post_flip_immediate_available
    }

    #[must_use]
    pub(super) fn interval(self) -> Duration {
        if self.allow_immediate() {
            Duration::ZERO
        } else {
            drm_frame_interval(self.refresh_mhz)
        }
    }

    #[must_use]
    pub(super) fn wait(self, elapsed_since_last_cb: Duration) -> Duration {
        self.interval().saturating_sub(elapsed_since_last_cb)
    }

    #[must_use]
    pub(super) fn should_send(self, elapsed_since_last_cb: Duration) -> bool {
        self.allow_immediate() || elapsed_since_last_cb >= drm_frame_interval(self.refresh_mhz)
    }
}

pub(super) fn surface_tree_has_frame_callbacks(surface: &WlSurface) -> bool {
    let found = Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            if !states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .is_empty()
            {
                found.set(true);
            }
        },
        |_, _, &()| !found.get(),
    );
    found.get()
}

fn send_frames_surface_tree(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
}

pub(super) fn override_redirect_belongs_to_output(
    state: &KylverState,
    or_win: &X11Surface,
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

pub(super) fn pointer_belongs_to_output(state: &KylverState, output_id: OutputId) -> bool {
    match state.output_at_point(state.pointer_location) {
        Some(out) => out.id == output_id,
        None => state.primary_output().is_some_and(|p| p.id == output_id),
    }
}

fn captured_off_workspace_window_belongs_to_output(
    state: &KylverState,
    win_id: WindowId,
    output_id: OutputId,
) -> bool {
    if !state.is_window_actively_captured(win_id) {
        return false;
    }
    if window_is_on_active_independent_output(state, win_id, output_id) {
        return false;
    }
    let target_output = state
        .core
        .output_for_window(win_id)
        .filter(|&oid| {
            state
                .outputs
                .get(oid)
                .is_some_and(ManagedOutput::is_independent)
        })
        .or_else(|| state.primary_output().map(|out| out.id));
    target_output == Some(output_id)
}

fn window_is_on_active_independent_output(
    state: &KylverState,
    win_id: WindowId,
    output_id: OutputId,
) -> bool {
    let Some(win) = state.core.window(win_id) else {
        return false;
    };
    state
        .core
        .output(output_id)
        .is_some_and(|out| out.is_independent() && out.active_workspace == win.workspace)
}

fn visit_managed_window_surfaces(
    window: &ManagedWindow,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    let Some(wl) = window.wl_surface() else {
        return false;
    };
    if visitor(&wl) {
        return true;
    }
    if window.as_wayland().is_none() {
        return false;
    }
    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
        if visitor(popup.wl_surface()) {
            return true;
        }
    }
    false
}

fn visit_output_window_surfaces(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    visit_active_output_windows(state, output_id, visitor)
        || visit_captured_off_workspace_windows(state, output_id, visitor)
}

fn visit_active_output_windows(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .filter_map(|win| state.windows.get(&win.id))
        .any(|window| visit_managed_window_surfaces(window, visitor))
}

fn visit_captured_off_workspace_windows(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    if !state.has_active_toplevel_captures() {
        return false;
    }
    state
        .windows
        .iter()
        .filter(|&(&win_id, _)| {
            captured_off_workspace_window_belongs_to_output(state, win_id, output_id)
        })
        .any(|(_, window)| visit_managed_window_surfaces(window, visitor))
}

fn visit_layer_surfaces(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    if state.core.is_locked() {
        return false;
    }
    let has_fullscreen = state.core.has_fullscreen_on_output(output_id);
    for record in state.layer_shell.mapped_surfaces_for_output(output_id) {
        if !record.is_visible(has_fullscreen) || !record.wl_surface.alive() {
            continue;
        }
        if visitor(&record.wl_surface) {
            return true;
        }
        for (popup, _) in PopupManager::popups_for_surface(&record.wl_surface) {
            let popup_wl = popup.wl_surface();
            if popup_wl.alive() && visitor(popup_wl) {
                return true;
            }
        }
    }
    false
}

fn visit_output_auxiliary_surfaces(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    visit_layer_surfaces(state, output_id, visitor)
        || visit_override_redirect_surfaces(state, output_id, visitor)
        || (pointer_belongs_to_output(state, output_id) && visit_pointer_surfaces(state, visitor))
        || visit_ime_popup_surfaces(state, output_id, visitor)
}

fn visit_override_redirect_surfaces(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    state
        .override_redirect_windows
        .iter()
        .filter(|or_win| override_redirect_belongs_to_output(state, or_win, output_id))
        .filter_map(|or_win| or_win.wl_surface())
        .any(|wl| visitor(&wl))
}

fn visit_pointer_surfaces(
    state: &KylverState,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && visitor(cursor_surface)
    {
        return true;
    }
    if let Some(ref dnd_icon) = state.dnd_icon
        && visitor(&dnd_icon.surface)
    {
        return true;
    }
    false
}

fn visit_ime_popup_surfaces(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    if state.core.is_locked() {
        return false;
    }
    let ime_popups = if state.core.outputs().len() > 1 {
        state.ime.visible_popups_for_output(output_id)
    } else {
        state.ime.visible_popups()
    };
    for popup in ime_popups {
        if visitor(popup.surface.wl_surface()) {
            return true;
        }
    }
    false
}

fn visit_locked_surfaces_for_output(
    state: &KylverState,
    output_id: OutputId,
    visitor: &mut impl FnMut(&WlSurface) -> bool,
) -> bool {
    if let Some(entry) = state.session_lock.surface_for_output(output_id)
        && visitor(entry.lock_surface.wl_surface())
    {
        return true;
    }
    if pointer_belongs_to_output(state, output_id)
        && let Some(cursor_surface) = state.lock_owned_cursor_surface()
        && visitor(cursor_surface)
    {
        return true;
    }
    false
}

fn visit_visible_surfaces_for_output(
    state: &KylverState,
    output_id: OutputId,
    mut visitor: impl FnMut(&WlSurface) -> bool,
) -> bool {
    if state.core.is_locked() {
        return visit_locked_surfaces_for_output(state, output_id, &mut visitor);
    }
    visit_output_window_surfaces(state, output_id, &mut visitor)
        || visit_output_auxiliary_surfaces(state, output_id, &mut visitor)
}

pub(super) fn has_visible_pending_frame_callbacks_for_output(
    state: &KylverState,
    output_id: OutputId,
) -> bool {
    visit_visible_surfaces_for_output(state, output_id, surface_tree_has_frame_callbacks)
}

pub(super) fn send_visible_frame_callbacks_for_output(
    state: &KylverState,
    output_id: OutputId,
    mirror_source: Option<OutputId>,
) {
    // Mirrored outputs let their independent source output pace client frame callbacks unless
    // the source is no longer registered.
    if let Some(src_id) = mirror_source
        && state.outputs.get(src_id).is_some_and(|o| o.enabled)
    {
        return;
    }

    let time_ms = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    let _ = visit_visible_surfaces_for_output(state, output_id, |surface| {
        send_frames_surface_tree(surface, time_ms);
        false
    });
}

pub(super) fn flush_overlay_frame_dones(state: &KylverState, dones: Vec<(PanelId, u32, u32)>) {
    for (panel_id, slot_idx, frame_seq) in dones {
        if let Some(panel) = state.shell.panel(panel_id)
            && panel.resource.is_alive()
        {
            panel.resource.frame_done(slot_idx, frame_seq);
        }
    }
}

#[cfg(test)]
mod layer_shell_tests {
    use super::*;
    use crate::backend::scene::layer_surfaces::test_helpers::{TestLayerClient, make_state};
    use kylver_core::{Action, Size};

    #[test]
    fn frame_callbacks_include_visible_layers_and_skip_occluded_or_locked() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let out_id = state.core.focused_output();
        let mut client = TestLayerClient::connect(&mut display, &mut state);

        let (top_wl, top_ls_id, _) =
            client.create_mapped_layer(&mut display, &mut state, 2, "cb-top", (200, 40), 0);
        let (popup_wl, _) = client.add_layer_popup(
            &mut display,
            &mut state,
            &top_ls_id,
            (0, 0, 100, 40),
            (80, 60),
            (0, 0),
        );
        client.request_frame(&top_wl);
        client.pump(&mut display, &mut state);
        assert!(has_visible_pending_frame_callbacks_for_output(
            &state, out_id
        ));
        send_visible_frame_callbacks_for_output(&state, out_id, None);
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out_id
        ));

        client.request_frame(&popup_wl);
        client.pump(&mut display, &mut state);
        assert!(has_visible_pending_frame_callbacks_for_output(
            &state, out_id
        ));

        client.create_fullscreen_window(&mut display, &mut state, out_id);
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out_id
        ));

        let (ov_wl, _, _) =
            client.create_mapped_layer(&mut display, &mut state, 3, "cb-ov", (100, 30), 0);
        client.request_frame(&ov_wl);
        client.pump(&mut display, &mut state);
        assert!(has_visible_pending_frame_callbacks_for_output(
            &state, out_id
        ));

        state.dispatch(Action::LockSession);
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out_id
        ));
    }
}
