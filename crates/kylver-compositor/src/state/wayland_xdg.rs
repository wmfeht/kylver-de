// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{Action, ChromeMode, LayerKeyboardInteractivity, ResizeEdges, Size, WindowId};
use smithay::{
    desktop::{
        PopupGrab, PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy,
        find_popup_root_surface,
    },
    input::{Seat, pointer::Focus},
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_server::{
            Resource,
            protocol::{wl_output, wl_seat, wl_surface::WlSurface},
        },
    },
    utils::Serial,
    wayland::{
        foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
        fractional_scale::FractionalScaleHandler,
        output::OutputHandler,
        seat::WaylandFocus,
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            decoration::XdgDecorationHandler, dialog::XdgDialogHandler,
        },
        xdg_system_bell::XdgSystemBellHandler,
    },
};
use tracing::{debug, warn};

use crate::focus::FocusTarget;

use super::{KylverState, UnmappedWaylandToplevel, effects::set_xdg_state_flag};

type ConfigureKey = (Size, Option<ChromeMode>, bool, bool, bool, bool);

fn map_xdg_resize_edge(edges: xdg_toplevel::ResizeEdge) -> Option<ResizeEdges> {
    match edges {
        xdg_toplevel::ResizeEdge::Top => Some(ResizeEdges::TOP),
        xdg_toplevel::ResizeEdge::Bottom => Some(ResizeEdges::BOTTOM),
        xdg_toplevel::ResizeEdge::Left => Some(ResizeEdges::LEFT),
        xdg_toplevel::ResizeEdge::Right => Some(ResizeEdges::RIGHT),
        xdg_toplevel::ResizeEdge::TopLeft => Some(ResizeEdges::TOP_LEFT),
        xdg_toplevel::ResizeEdge::TopRight => Some(ResizeEdges::TOP_RIGHT),
        xdg_toplevel::ResizeEdge::BottomLeft => Some(ResizeEdges::BOTTOM_LEFT),
        xdg_toplevel::ResizeEdge::BottomRight => Some(ResizeEdges::BOTTOM_RIGHT),
        _ => None,
    }
}

fn grab_conflicts(is_grabbed: bool, matches_cur: bool, matches_prev: bool) -> bool {
    is_grabbed && !matches_cur && !matches_prev
}

impl KylverState {
    fn window_configure_key(&self, id: WindowId) -> Option<ConfigureKey> {
        self.core.window(id).map(|w| {
            (
                w.configured_size,
                self.core.configured_chrome(id),
                w.activated,
                w.configured_tiled,
                w.configured_fullscreen,
                w.configured_maximized,
            )
        })
    }

    fn pointer_f32(&self) -> (f32, f32) {
        (
            self.pointer_location.x as f32,
            self.pointer_location.y as f32,
        )
    }

    fn exclusive_blocks_root(&self, root_surface: &WlSurface) -> bool {
        self.exclusive_keyboard_target().is_some_and(|target| {
            target.wl_surface().map(|s| s.id()).as_ref() != Some(&root_surface.id())
        })
    }

    fn install_popup_seat_grabs(
        &mut self,
        seat: &Seat<Self>,
        root_surface: &WlSurface,
        mut grab: PopupGrab<Self>,
        serial: Serial,
    ) {
        let layer_blocks_keyboard = self
            .layer_shell
            .record_for_surface(&root_surface.id())
            .is_some_and(|rec| {
                rec.current.keyboard_interactivity == LayerKeyboardInteractivity::None
            });
        let exclusive_blocks_keyboard = self.exclusive_blocks_root(root_surface);
        let keyboard = (!layer_blocks_keyboard && !exclusive_blocks_keyboard)
            .then(|| seat.get_keyboard())
            .flatten();
        let ime_grab_active = keyboard
            .as_ref()
            .is_some_and(crate::ime::is_ime_keyboard_grab);
        let prev_serial = grab.previous_serial().unwrap_or(serial);

        let kbd_conflicts = keyboard.as_ref().is_some_and(|kbd| {
            !ime_grab_active
                && grab_conflicts(
                    kbd.is_grabbed(),
                    kbd.has_grab(serial),
                    kbd.has_grab(prev_serial),
                )
        });
        if kbd_conflicts {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }
        if let Some(pointer) = seat.get_pointer() {
            if grab_conflicts(
                pointer.is_grabbed(),
                pointer.has_grab(serial),
                pointer.has_grab(prev_serial),
            ) {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
        if let Some(kbd) = keyboard
            && !ime_grab_active
        {
            kbd.set_focus(self, grab.current_grab(), serial);
            kbd.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
    }

    pub(super) fn track_initial_maximize(&mut self, id: WindowId, requested: bool) {
        if let Some(placement) = self.pending_toplevel_placement.get_mut(&id) {
            placement.client_maximize = requested;
        }
    }

    pub(super) fn has_initial_maximize(&self, id: WindowId) -> bool {
        self.pending_toplevel_placement
            .get(&id)
            .is_some_and(|placement| placement.client_maximize)
    }

    pub(super) fn apply_wayland_client_maximize(&mut self, id: WindowId, maximized: bool) {
        // A redundant request must not take ownership of a user-maximized window.
        let already_maximized = self.core.window(id).is_some_and(|w| w.maximized);
        let client_owned = !already_maximized || self.has_initial_maximize(id);
        self.request_client_maximized(id, maximized);
        // Dispatch cancels any earlier intent, including when the user chose the same state.
        self.track_initial_maximize(id, maximized && client_owned);
    }

    pub(super) fn reconcile_initial_maximize(&mut self, id: WindowId) {
        if !self.has_initial_maximize(id) {
            return;
        }
        let Some(win) = self.core.window(id) else {
            return;
        };
        let maximized = self.uses_floating_placement(win);
        if win.fullscreen {
            self.core.set_fullscreen_restore_maximized(id, maximized);
        } else if win.maximized != maximized {
            self.dispatch(Action::SetMaximized { id, maximized });
            self.track_initial_maximize(id, true);
        }
        self.configure_xdg_placement(id, false);
    }

    fn reply_if_unconfigured(&mut self, id: WindowId, before: Option<ConfigureKey>) {
        if before == self.window_configure_key(id) {
            self.configure_xdg_placement(id, true);
        }
    }

    fn handle_maximize_state_request(&mut self, surface: ToplevelSurface, maximized: bool) {
        let wl_id = surface.wl_surface().id();
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            unmapped.requested_maximized = Some(maximized);
            if surface.is_initial_configure_sent() {
                self.configure_remapping_toplevel(&surface, Some(maximized));
            }
            return;
        }
        let Some(&id) = self.surface_to_window.get(&wl_id) else {
            surface.send_configure();
            return;
        };
        let before = self.window_configure_key(id);
        self.apply_wayland_client_maximize(id, maximized);
        self.reply_if_unconfigured(id, before);
    }

    fn handle_fullscreen_state_request(&mut self, surface: ToplevelSurface, fullscreen: bool) {
        let wl_id = surface.wl_surface().id();
        if let Some(unmapped) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            unmapped.requested_fullscreen = Some(fullscreen);
            let requested_maximized = unmapped.requested_maximized;
            surface.with_pending_state(|pending| {
                set_xdg_state_flag(
                    &mut pending.states,
                    xdg_toplevel::State::Fullscreen,
                    fullscreen,
                );
            });
            if surface.is_initial_configure_sent() {
                self.configure_remapping_toplevel(&surface, requested_maximized);
            }
            return;
        }
        if let Some(&id) = self.surface_to_window.get(&wl_id) {
            let before = self.window_configure_key(id);
            self.dispatch(Action::SetFullscreen { id, fullscreen });
            self.reply_if_unconfigured(id, before);
        }
    }

    fn handle_toplevel_metadata_changed(&mut self, surface: &ToplevelSurface) {
        if let Some(&win_id) = self.surface_to_window.get(&surface.wl_surface().id())
            && self.sync_window_metadata(win_id)
        {
            return;
        }
        self.push_shell_state_snapshot();
    }

    fn apply_server_side_decoration(&self, toplevel: &ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if !self
            .unmapped_wayland_toplevels
            .contains_key(&toplevel.wl_surface().id())
            || toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }
    }
}

impl OutputHandler for KylverState {
    fn output_bound(&mut self, output: smithay::output::Output, wl_output: wl_output::WlOutput) {
        crate::ext_workspace::on_wl_output_bound(self, &output, &wl_output);
        crate::wlr_foreign_toplevel::on_wl_output_bound(self, &output, &wl_output);
    }
}

impl XdgShellHandler for KylverState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        self.unmapped_wayland_toplevels.insert(
            wl_id,
            UnmappedWaylandToplevel {
                surface,
                requested_minimized: false,
                requested_maximized: None,
                requested_fullscreen: None,
                awaiting_initial_commit: true,
            },
        );
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        self.on_toplevel_drag_surface_gone(&wl_id);
        crate::toplevel_icon::clear_surface_toplevel_icon(surface.wl_surface());
        crate::toplevel_tag::clear_surface_toplevel_tag(surface.wl_surface());
        self.xdg_dialog_surfaces.remove(&wl_id);
        self.unmapped_wayland_toplevels.remove(&wl_id);
        let _ = self.unmanage_wayland_toplevel(&wl_id, "xdg_toplevel destroyed");
        self.on_session_toplevel_destroyed(&wl_id);
        if !self.rune_surfaces.prune_dead_surfaces().is_empty() {
            self.needs_redraw = true;
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        if surface.get_parent_surface().is_none() {
            return;
        }
        self.bump_structure();
        let popup_kind = PopupKind::Xdg(surface.clone());
        let root = find_popup_root_surface(&popup_kind).ok();
        let parent_win = root
            .as_ref()
            .and_then(|r| self.surface_to_window.get(&r.id()).copied());
        let parent_layer_out = root
            .as_ref()
            .and_then(|r| self.layer_shell.record_for_surface(&r.id()))
            .map(|rec| rec.output_id);
        if let Some(out_id) = parent_layer_out
            .or_else(|| parent_win.and_then(|win_id| self.core.output_for_window(win_id)))
        {
            self.sync_surface_to_output(surface.wl_surface(), out_id);
        } else {
            self.enter_surface_on_focused_output(surface.wl_surface());
        }
        self.unconstrain_popup(&surface, positioner);
        if let Err(err) = self.popups.track_popup(popup_kind) {
            warn!(error = %err, "failed to track xdg_popup");
        }
        if let Some(win_id) = parent_win {
            self.sync_window_output_membership(win_id);
        }
        if let Err(err) = surface.send_configure() {
            warn!(error = %err, "failed to configure xdg_popup");
        }
        self.recompute_idle_inhibition(Instant::now());
        self.needs_redraw = true;
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.bump_structure();
        self.popups.cleanup();
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.recompute_idle_inhibition(Instant::now());
        self.needs_redraw = true;
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        if self.core.is_locked() || self.shell.protected_visible() {
            surface.send_popup_done();
            return;
        }
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface.clone());
        let Ok(root_surface) = find_popup_root_surface(&kind) else {
            surface.send_popup_done();
            return;
        };
        if self.exclusive_blocks_root(&root_surface) {
            surface.send_popup_done();
            return;
        }
        let root_target = if self.layer_shell.contains_root(&root_surface.id()) {
            FocusTarget::LayerSurface(root_surface.clone())
        } else {
            FocusTarget::Wayland(root_surface.clone())
        };
        match self.popups.grab_popup(root_target, kind, &seat, serial) {
            Ok(grab) => self.install_popup_seat_grabs(&seat, &root_surface, grab, serial),
            Err(err) => debug!(?err, "denied xdg_popup grab"),
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.unconstrain_popup(&surface, positioner);
        let popup_kind = PopupKind::Xdg(surface.clone());
        if let Ok(root) = find_popup_root_surface(&popup_kind)
            && let Some(&win_id) = self.surface_to_window.get(&root.id())
        {
            self.sync_window_output_membership(win_id);
        }
        surface.send_repositioned(token);
        if let Err(err) = surface.send_configure() {
            warn!(error = %err, "failed to configure repositioned xdg_popup");
        }
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.needs_redraw = true;
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            let pointer = self.pointer_f32();
            self.dispatch(Action::BeginMove {
                window: id,
                pointer,
            });
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            let pointer = self.pointer_f32();
            self.dispatch(Action::BeginResize {
                window: id,
                pointer,
                edges: map_xdg_resize_edge(edges),
            });
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        if let Some(&id) = self.surface_to_window.get(&wl_id) {
            self.dispatch(Action::SetMinimized {
                id,
                minimized: true,
            });
        } else if let Some(pending) = self.unmapped_wayland_toplevels.get_mut(&wl_id) {
            pending.requested_minimized = true;
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.handle_maximize_state_request(surface, true);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.handle_maximize_state_request(surface, false);
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<wl_output::WlOutput>,
    ) {
        self.handle_fullscreen_state_request(surface, true);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.handle_fullscreen_state_request(surface, false);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.handle_toplevel_metadata_changed(&surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.handle_toplevel_metadata_changed(&surface);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        self.bump_structure();
        let win_id = self
            .surface_to_window
            .get(&surface.wl_surface().id())
            .copied();
        if let Some(id) = win_id {
            self.headless_modal_parents.remove(&id);
        }
        if self.has_elevated_dialogs() || win_id.is_some_and(|id| self.is_elevated_dialog(id)) {
            self.sync_core_modal_parents();
        }
        let Some(id) = win_id else {
            return;
        };
        self.notify_window_hdr_changed(id);
        if self.maybe_rescue_overview_close_modal_for_child(id) {
            return;
        }
        if !self.relocate_unmapped_child_to_parent_workspace(id) {
            self.finish_child_placement(id, false);
        }
        crate::wlr_foreign_toplevel::sync_wlr_foreign_toplevels(self);
    }
}

impl XdgDialogHandler for KylverState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        let Some(&id) = self.surface_to_window.get(&toplevel.wl_surface().id()) else {
            return;
        };
        self.bump_structure();
        if is_modal {
            let was_focused = self.core.focused_window() == Some(id);
            self.modal_windows.insert(id);
            self.sync_core_modal_parents();
            if self.maybe_rescue_overview_close_modal_for_child(id) {
                return;
            }
            let restored_maximized = was_focused && self.restore_pending_maximized_for_modal(id);
            self.finish_child_placement(id, restored_maximized);
        } else {
            let was_focused = self.core.focused_window() == Some(id);
            let parent_id = self.modal_parent_window(id);
            self.headless_modal_parents.remove(&id);
            if self.modal_windows.remove(&id) {
                self.sync_core_modal_parents();
                self.restore_focus_after_modal(parent_id, was_focused);
            }
        }
    }
}

impl XdgSystemBellHandler for KylverState {
    fn ring(&mut self, surface: Option<WlSurface>) {
        let _ = self.ring_system_bell_at(surface.as_ref(), Instant::now());
    }
}

impl ForeignToplevelListHandler for KylverState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list
    }
}

impl XdgDecorationHandler for KylverState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.apply_server_side_decoration(&toplevel);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        self.apply_server_side_decoration(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.apply_server_side_decoration(&toplevel);
    }
}

impl FractionalScaleHandler for KylverState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.sync_surface_preferred_scale(&surface);
    }
}
