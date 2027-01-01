// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{
    Action, CloseOverviewMode, LayerKeyboardInteractivity, LayerLevel, OverviewItemId,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
    KeyboardInteractivity, PanelLayer,
};
use smithay::{
    backend::input::ButtonState,
    input::pointer::{ButtonEvent, MotionEvent},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{SERIAL_COUNTER, Serial},
    wayland::seat::WaylandFocus,
};

use crate::{focus::FocusTarget, shell_protocol::panel_layer_rank};

use super::KylverState;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

#[derive(Clone, Copy)]
struct PointerButtonInput {
    button: u32,
    state: ButtonState,
    time_msec: u32,
    serial: Serial,
}

impl KylverState {
    fn send_seat_pointer_button(&mut self, input: PointerButtonInput, serial: Serial) {
        let pointer = self.pointer.clone();
        pointer.button(
            self,
            &ButtonEvent {
                button: input.button,
                state: input.state,
                serial,
                time: input.time_msec,
            },
        );
        pointer.frame(self);
    }

    fn pointer_focus_client_id(
        &self,
    ) -> Option<smithay::reexports::wayland_server::backend::ClientId> {
        self.pointer
            .current_focus()
            .and_then(|f| f.wl_surface().and_then(|s| s.client()).map(|c| c.id()))
    }

    pub(super) fn focus_on_demand_panel_if_applicable(
        &mut self,
        panel_surface: &WlSurface,
        serial: Serial,
    ) {
        if self.has_exclusive_keyboard_overlay() {
            return;
        }
        let on_demand = self
            .shell
            .panel_for_surface(panel_surface)
            .is_some_and(|p| p.keyboard_interactivity == KeyboardInteractivity::OnDemand);
        if on_demand {
            if self.core.is_overview_active() {
                self.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            }
            let keyboard = self.keyboard.clone();
            if keyboard.is_grabbed() {
                keyboard.unset_grab(self);
            }
            keyboard.set_focus(
                self,
                Some(FocusTarget::ShellPanel(panel_surface.clone())),
                serial,
            );
        }
    }

    pub(super) fn release_on_demand_overlay_focus_to_window(&mut self, serial: Serial) {
        if self.has_exclusive_keyboard_overlay() {
            return;
        }
        let on_demand_focused = match self.keyboard.current_focus() {
            Some(FocusTarget::ShellPanel(ref surf)) => self
                .shell
                .panel_for_surface(surf)
                .is_some_and(|p| p.keyboard_interactivity == KeyboardInteractivity::OnDemand),
            Some(FocusTarget::LayerSurface(ref surf)) => self
                .layer_shell
                .record_for_surface(&surf.id())
                .is_some_and(|r| {
                    r.current.keyboard_interactivity == LayerKeyboardInteractivity::OnDemand
                }),
            Some(FocusTarget::Wayland(ref surf)) => self
                .resolve_surface_root(surf)
                .and_then(|root| self.layer_shell.record_for_surface(&root.id()))
                .is_some_and(|r| {
                    r.current.keyboard_interactivity == LayerKeyboardInteractivity::OnDemand
                }),
            _ => false,
        };
        if !on_demand_focused {
            return;
        }
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let target = self.focused_window_target();
        keyboard.set_focus(self, target, serial);
    }

    pub(super) fn handle_layer_surface_direct_contact(
        &mut self,
        surface: &WlSurface,
        serial: Serial,
    ) {
        if self.has_exclusive_keyboard_overlay() {
            return;
        }
        let Some(root) = self.resolve_surface_root(surface) else {
            return;
        };
        let Some((root_wl, layer, interactivity)) =
            self.layer_shell.record_for_surface(&root.id()).map(|rec| {
                (
                    rec.wl_surface.clone(),
                    rec.current.layer,
                    rec.current.keyboard_interactivity,
                )
            })
        else {
            return;
        };
        match interactivity {
            LayerKeyboardInteractivity::OnDemand => {
                if self.core.is_overview_active() {
                    self.dispatch(Action::CloseOverview {
                        mode: CloseOverviewMode::Cancel,
                    });
                }
                let keyboard = self.keyboard.clone();
                if keyboard.is_grabbed() {
                    keyboard.unset_grab(self);
                }
                keyboard.set_focus(self, Some(FocusTarget::LayerSurface(root_wl)), serial);
            }
            LayerKeyboardInteractivity::None
                if matches!(layer, LayerLevel::Background | LayerLevel::Bottom) =>
            {
                self.release_on_demand_overlay_focus_to_window(serial);
            }
            LayerKeyboardInteractivity::None | LayerKeyboardInteractivity::Exclusive => {}
        }
    }

    pub(super) fn is_layer_rooted_wayland_surface(&self, surface: &WlSurface) -> bool {
        self.resolve_surface_root(surface)
            .is_some_and(|root| self.layer_shell.contains_root(&root.id()))
    }

    pub(super) fn handle_overview_chrome_contact(&mut self, target: &FocusTarget, serial: Serial) {
        match target {
            FocusTarget::ShellPanel(panel_surface) => {
                self.focus_on_demand_panel_if_applicable(panel_surface, serial);
            }
            FocusTarget::LayerSurface(layer_surface) => {
                self.handle_layer_surface_direct_contact(layer_surface, serial);
            }
            FocusTarget::Wayland(popup_surface) => {
                self.handle_layer_surface_direct_contact(popup_surface, serial);
            }
            _ => {}
        }
    }

    fn focus_lock_surface_on_press(&mut self, serial: Serial) {
        let Some((FocusTarget::LockSurface(lock_surf), _)) = self.surface_under_pointer() else {
            return;
        };
        let target = Some(FocusTarget::LockSurface(lock_surf));
        if self.keyboard.current_focus() == target {
            return;
        }
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        keyboard.set_focus(self, target, serial);
    }

    fn apply_locked_pointer_button(&mut self, input: PointerButtonInput) {
        if input.state == ButtonState::Pressed {
            self.focus_lock_surface_on_press(input.serial);
        }
        self.send_seat_pointer_button(input, input.serial);
        if input.state == ButtonState::Released {
            self.sync_pointer_focus_if_changed(input.time_msec);
        }
    }

    fn handle_overview_left_click(&mut self, px: f32, py: f32, time_msec: u32) {
        let pt = (px, py).into();
        match self.overview_filter_bar_hit(pt) {
            super::overview::OverviewFilterBarHit::StashToggle => {
                self.dispatch(Action::OverviewToggleStashFilter);
                return;
            }
            super::overview::OverviewFilterBarHit::Bar => return,
            super::overview::OverviewFilterBarHit::None => {}
        }
        match self.overview_launch_failure_hit(pt) {
            super::overview::OverviewTargetStripHit::Retry => {
                self.dispatch(Action::OverviewRetryFailedLaunch);
                self.sync_pointer_focus_if_changed(time_msec);
                return;
            }
            super::overview::OverviewTargetStripHit::EditSearch => {
                self.dispatch(Action::OverviewDismissLaunchFailure);
                return;
            }
            super::overview::OverviewTargetStripHit::Strip => return,
            super::overview::OverviewTargetStripHit::None => {}
        }
        if self.overview_empty_state_contains(pt) {
            return;
        }
        if let Some(item) = self.overview_item_at(px, py) {
            let mode = if self.modifiers.shift {
                CloseOverviewMode::PullToCurrent
            } else {
                CloseOverviewMode::Confirm
            };
            self.dispatch(Action::OverviewSelectItem(item));
            self.dispatch(Action::CloseOverview { mode });
        } else if self.overview_empty_workspace_hint_contains(pt) {
            return;
        } else {
            self.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
        }
        self.sync_pointer_focus_if_changed(time_msec);
    }

    fn apply_overview_button_press(&mut self, button: u32, time_msec: u32) {
        let px = self.pointer_location.x as f32;
        let py = self.pointer_location.y as f32;
        match button {
            BTN_LEFT => self.handle_overview_left_click(px, py, time_msec),
            BTN_MIDDLE => {
                if let Some(OverviewItemId::Window(win_id)) = self.overview_item_at(px, py) {
                    let _ = self.close_window(win_id);
                }
            }
            BTN_RIGHT => {
                self.overview_pan_drag = true;
            }
            _ => {}
        }
    }

    fn pointer_f32_coords(&self) -> (f32, f32) {
        (
            self.pointer_location.x as f32,
            self.pointer_location.y as f32,
        )
    }

    fn top_shell_panel_under_pointer(
        &self,
    ) -> Option<(
        FocusTarget,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )> {
        self.shell_panel_under_pointer_in_layers(
            panel_layer_rank(PanelLayer::Bar),
            panel_layer_rank(PanelLayer::Overlay),
        )
    }

    fn apply_overview_pointer_button(&mut self, input: PointerButtonInput) {
        let releasing_pan_drag = input.state == ButtonState::Released && input.button == BTN_RIGHT;
        if releasing_pan_drag && self.overview_pan_drag {
            self.overview_pan_drag = false;
            self.refresh_overview_hover_from_pointer();
            return;
        }
        if self.pointer.is_grabbed() {
            self.deliver_pointer_button_to_seat(input);
            return;
        }
        if let Some((target, _)) = self.overview_chrome_under_point(self.pointer_location) {
            if input.state == ButtonState::Pressed {
                self.handle_overview_chrome_contact(&target, input.serial);
                self.sync_stale_pointer_focus_before_press(input.time_msec);
            }
            self.deliver_pointer_button_to_seat(input);
            return;
        }
        if input.state == ButtonState::Pressed {
            self.apply_overview_button_press(input.button, input.time_msec);
        }
    }

    pub(super) fn try_handle_tab_indicator_click(&mut self, button: u32, serial: Serial) -> bool {
        if button != BTN_LEFT || self.is_mod_held() {
            return false;
        }
        if self.top_shell_panel_under_pointer().is_some()
            || self
                .layer_popup_or_upper_surface_under_point(self.pointer_location)
                .is_some()
            || self.popup_surface_under_pointer().is_some()
        {
            return false;
        }
        let (px, py) = self.pointer_f32_coords();
        let Some(clicked_id) = self.tab_indicator_window_at(px, py) else {
            return false;
        };
        self.dispatch(Action::FocusWindow { id: clicked_id });
        self.sync_keyboard_focus_to_focused_window(serial);
        true
    }

    fn dispatch_mod_window_grab(
        &mut self,
        win_id: kylver_core::WindowId,
        button: u32,
        pos: (f32, f32),
    ) {
        if button == BTN_LEFT {
            self.dispatch(Action::BeginMove {
                window: win_id,
                pointer: pos,
            });
        } else {
            self.dispatch(Action::BeginResize {
                window: win_id,
                pointer: pos,
                edges: None,
            });
        }
    }

    fn try_begin_mod_window_grab(&mut self, button: u32, serial: Serial) -> bool {
        let grab_button = button == BTN_LEFT || button == BTN_RIGHT;
        if !self.is_mod_held() || !grab_button {
            return false;
        }
        let px = self.pointer_location.x as f32;
        let py = self.pointer_location.y as f32;
        let Some((win_id, _, _)) = self.window_at_visual(px, py) else {
            return false;
        };
        if let Some(modal_id) = self.topmost_modal_descendant(win_id) {
            self.redirect_focus_to_modal(modal_id, serial);
            return true;
        }
        self.dispatch_mod_window_grab(win_id, button, (px, py));
        true
    }

    fn try_focus_clicked_window(&mut self, serial: Serial) -> bool {
        if self.popup_surface_under_pointer().is_some()
            || self
                .layer_popup_or_upper_surface_under_point(self.pointer_location)
                .is_some()
        {
            return false;
        }
        let px = self.pointer_location.x as f32;
        let py = self.pointer_location.y as f32;
        let Some((win_id, _, _)) = self.window_at_visual(px, py) else {
            self.release_on_demand_overlay_focus_to_window(serial);
            return false;
        };
        if let Some(modal_id) = self.topmost_modal_descendant(win_id) {
            self.redirect_focus_to_modal(modal_id, serial);
            return true;
        }
        self.dispatch(Action::FocusWindow { id: win_id });
        self.sync_keyboard_focus_to_focused_window(serial);
        false
    }

    fn sync_stale_pointer_focus_before_press(&mut self, time_msec: u32) {
        let under = self.surface_under_pointer();
        if self.pointer.current_focus().as_ref() == under.as_ref().map(|(target, _)| target) {
            return;
        }
        let enter_serial = SERIAL_COUNTER.next_serial();
        self.record_pointer_motion_target(under.as_ref(), self.pointer_location);
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: self.pointer_location,
                serial: enter_serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
    }

    fn handle_button_press_focus_or_grab(&mut self, input: PointerButtonInput) -> bool {
        match self.surface_under_pointer() {
            Some((FocusTarget::ShellPanel(panel_surface), _)) => {
                self.focus_on_demand_panel_if_applicable(&panel_surface, input.serial);
                return false;
            }
            Some((FocusTarget::LayerSurface(layer_surface), _)) => {
                self.handle_layer_surface_direct_contact(&layer_surface, input.serial);
                return false;
            }
            Some((FocusTarget::Wayland(surface), _))
                if self.is_layer_rooted_wayland_surface(&surface) =>
            {
                self.handle_layer_surface_direct_contact(&surface, input.serial);
                return false;
            }
            _ => {}
        }
        if self
            .layer_popup_or_upper_surface_under_point(self.pointer_location)
            .is_some()
        {
            return false;
        }
        self.try_begin_mod_window_grab(input.button, input.serial)
            || self.try_focus_clicked_window(input.serial)
    }

    fn is_ungrabbed_button_press(&self, state: ButtonState) -> bool {
        state == ButtonState::Pressed
            && !self.pointer.is_grabbed()
            && !self.has_active_pointer_constraint()
    }

    fn prepare_ungrabbed_button_press(&mut self, input: PointerButtonInput) -> bool {
        if !self.is_ungrabbed_button_press(input.state) {
            return false;
        }
        let under_surface = self
            .surface_under_pointer()
            .and_then(|(target, _)| target.wl_surface().map(std::borrow::Cow::into_owned));
        if self.dismiss_topmost_hdr_popover_if_outside(under_surface.as_ref()) {
            self.suppressed_pointer_buttons.insert(input.button);
            return true;
        }
        self.sync_pointer_output_focus(self.pointer_location);
        if self.try_handle_tab_indicator_click(input.button, input.serial)
            || self.handle_button_press_focus_or_grab(input)
        {
            return true;
        }
        self.sync_stale_pointer_focus_before_press(input.time_msec);
        false
    }

    fn deliver_pointer_button_to_seat(&mut self, input: PointerButtonInput) {
        let target_client = (input.state == ButtonState::Pressed)
            .then(|| self.pointer_focus_client_id())
            .flatten();
        let was_dnd = self.dnd_active;
        let button_serial = SERIAL_COUNTER.next_serial();
        self.send_seat_pointer_button(input, button_serial);
        if let Some(client_id) = target_client {
            self.record_input_serial(button_serial, client_id, Instant::now());
        }

        if was_dnd && !self.dnd_active {
            self.flush_pending_toplevel_drag_finalize();
            self.focus_after_dnd_drop(self.pointer_location, button_serial);
            self.refresh_pointer_focus(input.time_msec);
        } else if input.state == ButtonState::Released {
            self.sync_pointer_focus_if_changed(input.time_msec);
        }
    }

    fn try_end_active_grab(&mut self, state: ButtonState) -> bool {
        if state != ButtonState::Released || self.core.active_grab().is_none() {
            return false;
        }
        self.dispatch(Action::EndGrab);
        self.sync_all_window_output_memberships();
        true
    }

    pub fn apply_pointer_button(&mut self, button: u32, state: ButtonState, time_msec: u32) {
        if !self.core.is_locked() && self.is_input_capture_active() {
            let should_forward = match state {
                ButtonState::Pressed => {
                    self.notify_user_activity(Instant::now());
                    true
                }
                ButtonState::Released => {
                    self.portal_bridge.input_capture.has_captured_button(button)
                }
            };
            if should_forward && self.forward_captured_pointer_button(button, state, time_msec) {
                match state {
                    ButtonState::Pressed => {
                        self.suppressed_pointer_buttons.insert(button);
                    }
                    ButtonState::Released => {
                        self.suppressed_pointer_buttons.remove(&button);
                    }
                }
                return;
            }
        }
        if state == ButtonState::Released {
            let hk = self.hotkeys.on_button_release(button, time_msec);
            if !hk.actions.is_empty() {
                self.dispatch_hotkey_actions(hk.actions);
            }
            let was_suppressed = self.suppressed_pointer_buttons.remove(&button);
            if hk.consume || was_suppressed {
                return;
            }
        }
        if state == ButtonState::Pressed {
            self.notify_user_activity(Instant::now());
            if !self.core.is_overview_active() {
                let mods = crate::hotkeys::HotkeyModifiers::from_modifiers_state(&self.modifiers);
                let hk =
                    self.hotkeys
                        .on_button_press(button, mods, self.core.is_locked(), time_msec);
                if !hk.actions.is_empty() {
                    self.dispatch_hotkey_actions(hk.actions);
                }
                if hk.consume {
                    self.suppressed_pointer_buttons.insert(button);
                    return;
                }
            }
        }
        let input = PointerButtonInput {
            button,
            state,
            time_msec,
            serial: SERIAL_COUNTER.next_serial(),
        };
        if self.core.is_locked() {
            self.apply_locked_pointer_button(input);
            return;
        }
        if self.core.is_overview_active() {
            self.apply_overview_pointer_button(input);
            return;
        }
        if self.try_end_active_grab(state) || self.prepare_ungrabbed_button_press(input) {
            return;
        }
        self.deliver_pointer_button_to_seat(input);
    }

    pub(crate) fn clear_suppressed_pointer_button(&mut self, button: u32) {
        self.suppressed_pointer_buttons.remove(&button);
    }

    #[cfg(test)]
    pub(crate) fn is_pointer_button_suppressed(&self, button: u32) -> bool {
        self.suppressed_pointer_buttons.contains(&button)
    }
}
