// SPDX-License-Identifier: MIT

use std::os::unix::io::OwnedFd;

use smithay::{
    backend::input::TabletToolDescriptor,
    delegate_content_type, delegate_cursor_shape, delegate_dmabuf, delegate_drm_syncobj,
    delegate_foreign_toplevel_list, delegate_fractional_scale, delegate_idle_inhibit,
    delegate_keyboard_shortcuts_inhibit, delegate_pointer_constraints, delegate_pointer_gestures,
    delegate_presentation, delegate_relative_pointer, delegate_seat, delegate_shm,
    delegate_single_pixel_buffer, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration, delegate_xdg_shell, delegate_xdg_system_bell,
    delegate_xwayland_keyboard_grab, delegate_xwayland_shell,
    input::{Seat, SeatHandler, SeatState, keyboard::LedState, pointer::CursorImageStatus},
    reexports::{
        wayland_protocols::{
            wp::tablet::zv2::server::{
                zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
                zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
                zwp_tablet_tool_v2::ZwpTabletToolV2,
                zwp_tablet_v2::ZwpTabletV2,
            },
            xdg::dialog::v1::server::{
                xdg_dialog_v1::{self, XdgDialogV1},
                xdg_wm_dialog_v1::{self, XdgWmDialogV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource,
            backend::ClientId,
            delegate_dispatch, delegate_global_dispatch,
            protocol::{
                wl_callback::WlCallback, wl_compositor::WlCompositor,
                wl_data_device_manager::DndAction, wl_data_source::WlDataSource,
                wl_output::WlOutput, wl_subcompositor::WlSubcompositor,
                wl_subsurface::WlSubsurface, wl_surface::WlSurface,
            },
        },
    },
    utils::SERIAL_COUNTER,
    wayland::{
        compositor::{CompositorState, SubsurfaceUserData, SurfaceUserData},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor,
        },
        output::{OutputManagerState, OutputUserData, WlOutputData},
        seat::WaylandFocus,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                default_action_chooser, set_data_device_focus,
            },
            primary_selection::{
                PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
            },
        },
        shell::xdg::{ToplevelSurface, dialog::XdgDialogState},
        tablet_manager::{
            TabletManagerState, TabletSeatHandler, TabletSeatUserData, TabletToolUserData,
            TabletUserData,
        },
    },
};
use tracing::debug;

use crate::focus::FocusTarget;

use super::{DndIcon, KylverState, SelectionOrigin};

impl SeatHandler for KylverState {
    type KeyboardFocus = FocusTarget;
    type PointerFocus = FocusTarget;
    type TouchFocus = FocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&FocusTarget>) {
        if self.core.is_locked() {
            set_data_device_focus(&self.display_handle, seat, None);
            set_primary_focus(&self.display_handle, seat, None);
            crate::ime::sync_text_input_focus(self, None);
            self.sync_shortcuts_inhibit_on_focus(seat, None);
            return;
        }
        let client = focused
            .and_then(WaylandFocus::wl_surface)
            .and_then(|s| self.display_handle.get_client(s.id()).ok());
        set_data_device_focus(&self.display_handle, seat, client.clone());
        set_primary_focus(&self.display_handle, seat, client);
        crate::ime::sync_text_input_focus(self, focused);
        self.sync_xwayland_selections_on_focus_change(focused);
        self.sync_shortcuts_inhibit_on_focus(seat, focused);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if self.core.is_locked() {
            let Some(lock_client) = self.session_lock.active_client_id() else {
                return;
            };
            if let CursorImageStatus::Surface(ref surf) = image
                && !surf.client().is_some_and(|c| c.id() == lock_client)
            {
                return;
            }
        }
        if self.set_cursor_status(image) {
            self.sync_image_copy_cursors();
            self.needs_redraw = true;
        }
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: LedState) {
        self.record_led_state(led_state);
    }
}

impl TabletSeatHandler for KylverState {
    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
        if self.core.is_locked() {
            return;
        }
        if self.set_cursor_status(image) {
            self.sync_image_copy_cursors();
            self.needs_redraw = true;
        }
    }
}

impl KeyboardShortcutsInhibitHandler for KylverState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.on_new_shortcuts_inhibitor(inhibitor);
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.on_shortcuts_inhibitor_destroyed(inhibitor);
    }
}

impl SelectionHandler for KylverState {
    type SelectionUserData = SelectionOrigin;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        self.on_selection_changed(ty, source);
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if self.core.is_locked() {
            debug!(?ty, %mime_type, "blocked selection send while session is locked");
            return;
        }
        match user_data {
            SelectionOrigin::XWayland(_xwm) => {
                if let (Some(xwm), Some(loop_handle)) =
                    (self.xwm.as_mut(), self.xwayland_loop_handle.as_ref())
                    && let Err(err) = xwm.send_selection(ty, mime_type, fd, loop_handle.clone())
                {
                    debug!(?ty, error = %err, "failed to forward X11 selection to Wayland");
                }
            }
            SelectionOrigin::CompositorPersisted(generation) => {
                self.on_send_persisted_selection(*generation, &mime_type, fd);
            }
        }
    }
}

impl DataDeviceHandler for KylverState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }

    fn action_choice(&mut self, available: DndAction, preferred: DndAction) -> DndAction {
        if self.modifiers.ctrl && available.contains(DndAction::Copy) {
            return DndAction::Copy;
        }
        if self.modifiers.shift && available.contains(DndAction::Move) {
            return DndAction::Move;
        }
        default_action_chooser(available, preferred)
    }
}

impl PrimarySelectionHandler for KylverState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl ClientDndGrabHandler for KylverState {
    fn started(&mut self, source: Option<WlDataSource>, icon: Option<WlSurface>, seat: Seat<Self>) {
        let drag_input = self.toplevel_drag.take_pending_input();
        if self.core.is_locked() {
            if let Some(pointer) = seat.get_pointer() {
                let serial = SERIAL_COUNTER.next_serial();
                let time_ms = self.elapsed_ms();
                pointer.unset_grab(self, serial, time_ms);
            }
            self.dnd_active = false;
            self.dnd_icon = None;
            self.needs_redraw = true;
            debug!("rejected Wayland DnD grab while session is locked");
            return;
        }
        if self.dnd_active || self.toplevel_drag.has_active_drag() {
            debug!("ignoring overlapping Wayland DnD grab callback");
            return;
        }
        self.deactivate_pointer_constraint();
        let source_id = source.as_ref().map(Resource::id);
        self.dnd_active = true;
        self.dnd_icon = icon.map(|surface| DndIcon {
            surface,
            offset: (0, 0).into(),
        });
        self.toplevel_drag.set_active_dnd_source(source_id.clone());
        if let Some(drag_id) = self.toplevel_drag.on_drag_started(source_id, drag_input) {
            self.activate_attached_drag_toplevel(drag_id);
        }
        self.sync_dnd_icon_output_membership();
        self.needs_redraw = true;
        debug!(
            has_icon = self.dnd_icon.is_some(),
            has_toplevel_drag = self.toplevel_drag.has_active_drag(),
            "started Wayland DnD grab"
        );
    }

    fn dropped(&mut self, _target: Option<WlSurface>, validated: bool, _seat: Seat<Self>) {
        let expected_source = self.toplevel_drag.take_active_dnd_source();
        self.defer_finish_active_toplevel_drag_for_source(expected_source.as_ref());
        self.dnd_active = false;
        self.dnd_icon = None;
        self.needs_redraw = true;
        debug!(validated, "finished Wayland DnD grab");
    }
}

impl ServerDndGrabHandler for KylverState {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}

// Expand `delegate_compositor!(KylverState)` so `WlRegion` can drop non-positive rectangle
// dimensions (`width <= 0 || height <= 0`) before Smithay 0.7.0's `Size::from` debug_assert
// panics on negative client regions (e.g. LibreOffice sending `(-1, -1)`).
delegate_global_dispatch!(KylverState: [
    WlCompositor: ()
] => CompositorState);
delegate_global_dispatch!(KylverState: [
    WlSubcompositor: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlCompositor: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlSurface: SurfaceUserData
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlCallback: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlSubcompositor: ()
] => CompositorState);
delegate_dispatch!(KylverState: [
    WlSubsurface: SubsurfaceUserData
] => CompositorState);

delegate_shm!(KylverState);
delegate_dmabuf!(KylverState);
delegate_drm_syncobj!(KylverState);
delegate_global_dispatch!(KylverState: [
    WlOutput: WlOutputData
] => OutputManagerState);
delegate_dispatch!(KylverState: [
    WlOutput: OutputUserData
] => OutputManagerState);

delegate_xdg_shell!(KylverState);
delegate_xdg_decoration!(KylverState);
delegate_xdg_system_bell!(KylverState);
delegate_global_dispatch!(KylverState: [
    XdgWmDialogV1: ()
] => XdgDialogState);

impl Dispatch<XdgWmDialogV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgWmDialogV1,
        request: xdg_wm_dialog_v1::Request,
        data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let dialog_target = match &request {
            xdg_wm_dialog_v1::Request::GetXdgDialog { toplevel, .. } => state
                .xdg_shell_state
                .get_toplevel(toplevel)
                .map(|t| t.wl_surface().id()),
            _ => None,
        };
        let had_dialog = dialog_target
            .as_ref()
            .is_some_and(|wl_id| state.xdg_dialog_surfaces.contains(wl_id));
        <XdgDialogState as Dispatch<XdgWmDialogV1, (), Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
        if !had_dialog && let Some(wl_id) = dialog_target {
            state.xdg_dialog_surfaces.insert(wl_id.clone());
            if let Some(&win_id) = state.surface_to_window.get(&wl_id)
                && state.has_non_modal_dialog_parent(win_id)
            {
                let _ = state.apply_auto_float_placement(win_id, true);
                state.sync_core_modal_parents();
            }
        }
    }
}

impl Dispatch<XdgDialogV1, ToplevelSurface> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgDialogV1,
        request: xdg_dialog_v1::Request,
        data: &ToplevelSurface,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_destroy = matches!(request, xdg_dialog_v1::Request::Destroy);
        <XdgDialogState as Dispatch<XdgDialogV1, ToplevelSurface, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
        if is_destroy {
            let wl_id = data.wl_surface().id();
            if state.xdg_dialog_surfaces.remove(&wl_id)
                && state.surface_to_window.contains_key(&wl_id)
            {
                state.sync_core_modal_parents();
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        client_id: ClientId,
        resource: &XdgDialogV1,
        data: &ToplevelSurface,
    ) {
        <XdgDialogState as Dispatch<XdgDialogV1, ToplevelSurface, Self>>::destroyed(
            state, client_id, resource, data,
        );
        let wl_id = data.wl_surface().id();
        if state.xdg_dialog_surfaces.remove(&wl_id) && state.surface_to_window.contains_key(&wl_id)
        {
            state.sync_core_modal_parents();
        }
    }
}
delegate_foreign_toplevel_list!(KylverState);
delegate_seat!(KylverState);
delegate_viewporter!(KylverState);
delegate_single_pixel_buffer!(KylverState);
delegate_fractional_scale!(KylverState);
delegate_xdg_activation!(KylverState);
delegate_cursor_shape!(KylverState);
delegate_relative_pointer!(KylverState);
delegate_pointer_constraints!(KylverState);
delegate_pointer_gestures!(KylverState);
delegate_idle_inhibit!(KylverState);
delegate_keyboard_shortcuts_inhibit!(KylverState);
delegate_presentation!(KylverState);
delegate_content_type!(KylverState);
delegate_xwayland_shell!(KylverState);
delegate_xwayland_keyboard_grab!(KylverState);

delegate_global_dispatch!(KylverState: [
    ZwpTabletManagerV2: ()
] => TabletManagerState);
delegate_dispatch!(KylverState: [
    ZwpTabletV2: TabletUserData
] => TabletManagerState);
delegate_dispatch!(KylverState: [
    ZwpTabletToolV2: TabletToolUserData
] => TabletManagerState);

impl Dispatch<ZwpTabletManagerV2, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpTabletManagerV2,
        request: zwp_tablet_manager_v2::Request,
        data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_get_seat = matches!(
            request,
            zwp_tablet_manager_v2::Request::GetTabletSeat { .. }
        );
        <TabletManagerState as Dispatch<ZwpTabletManagerV2, (), Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
        if is_get_seat {
            let count = state.tablet_seat_clients.entry(client.id()).or_insert(0);
            *count = count.saturating_add(1);
        }
    }
}

impl Dispatch<ZwpTabletSeatV2, TabletSeatUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpTabletSeatV2,
        request: zwp_tablet_seat_v2::Request,
        data: &TabletSeatUserData,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <TabletManagerState as Dispatch<ZwpTabletSeatV2, TabletSeatUserData, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client_id: ClientId,
        resource: &ZwpTabletSeatV2,
        data: &TabletSeatUserData,
    ) {
        <TabletManagerState as Dispatch<ZwpTabletSeatV2, TabletSeatUserData, Self>>::destroyed(
            state,
            client_id.clone(),
            resource,
            data,
        );
        if let Some(count) = state.tablet_seat_clients.get_mut(&client_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.tablet_seat_clients.remove(&client_id);
            }
        }
    }
}
