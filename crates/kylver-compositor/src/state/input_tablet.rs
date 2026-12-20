// SPDX-License-Identifier: MIT

//! Graphics tablet (`zwp_tablet_v2`) proximity, axis, tip, and button event handling with
//! pointer fallback synthesis on [`KylverState`].

use std::time::Instant;

use smithay::{
    backend::input::{
        AbsolutePositionEvent, ButtonState, Device, Event, InputBackend, ProximityState,
        TabletToolButtonEvent, TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent,
        TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
    wayland::{
        seat::WaylandFocus,
        tablet_manager::{TabletDescriptor, TabletHandle, TabletSeatTrait, TabletToolHandle},
    },
};

use super::{InputDeviceContext, KylverState};

struct PreparedTabletEvent {
    pos: Point<f64, Logical>,
    serial: Serial,
    time_ms: u32,
    tablet: TabletHandle,
    tool_desc: TabletToolDescriptor,
    tool: TabletToolHandle,
}

fn is_nonzero_tablet_pressure(pressure: f64) -> bool {
    pressure.is_finite()
        && pressure > 0.0
        && (pressure.clamp(0.0, 1.0) * 65535.0).round() as u32 > 0
}

fn map_tablet_side_button(raw_button: u32) -> u32 {
    match raw_button {
        0x14b => 0x111, // BTN_STYLUS -> BTN_RIGHT
        0x14c => 0x112, // BTN_STYLUS2 -> BTN_MIDDLE
        other => other,
    }
}

impl KylverState {
    fn surface_supports_tablet(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|client| self.tablet_seat_clients.contains_key(&client.id()))
    }

    fn track_active_tablet_tool(&mut self, desc: &TabletToolDescriptor) {
        if !self.active_tablet_tools.contains(desc) {
            self.active_tablet_tools.push(desc.clone());
        }
    }

    fn untrack_active_tablet_tool(&mut self, desc: &TabletToolDescriptor) {
        self.active_tablet_tools.retain(|existing| existing != desc);
        self.tablet_tool_nonzero_pressure.remove(desc);
    }

    fn queue_tablet_tool_axes<B: InputBackend, E: TabletToolEvent<B>>(
        &mut self,
        tool_desc: &TabletToolDescriptor,
        tool: &TabletToolHandle,
        event: &E,
    ) {
        if event.pressure_has_changed() {
            let pressure = event.pressure();
            tool.pressure(pressure);
            if is_nonzero_tablet_pressure(pressure) {
                self.tablet_tool_nonzero_pressure.insert(tool_desc.clone());
            } else {
                self.tablet_tool_nonzero_pressure.remove(tool_desc);
            }
        }
        if event.distance_has_changed() {
            tool.distance(event.distance());
        }
        if event.tilt_has_changed() {
            tool.tilt(event.tilt());
        }
        if event.rotation_has_changed() {
            tool.rotation(event.rotation());
        }
        if event.slider_has_changed() {
            tool.slider_position(event.slider_position());
        }
        if event.wheel_has_changed() {
            tool.wheel(event.wheel_delta(), event.wheel_delta_discrete());
        }
    }

    fn tablet_tool_proximity_out(
        &mut self,
        tool_desc: &TabletToolDescriptor,
        tool: &TabletToolHandle,
        time_ms: u32,
    ) {
        self.tablet_tool_nonzero_pressure.remove(tool_desc);
        tool.proximity_out(time_ms);
    }

    fn prepare_positioned_tablet_event<B: InputBackend, E>(
        &mut self,
        event: &E,
        device_ctx: Option<&InputDeviceContext>,
    ) -> Option<PreparedTabletEvent>
    where
        E: Event<B> + TabletToolEvent<B> + AbsolutePositionEvent<B>,
    {
        self.notify_user_activity(Instant::now());
        let time_ms = event.time_msec();
        if self.core.is_locked() {
            self.cancel_active_tablet_tools(time_ms, false);
            return None;
        }
        let dev_id = event.device().id();
        let mapped_output = self
            .resolve_mapped_output(device_ctx, &dev_id)
            .map(str::to_owned);
        let raw_pos = self.map_absolute_event_to_logical(event, mapped_output.as_deref());
        let pos = self.clamp_pointer(raw_pos);
        let serial = SERIAL_COUNTER.next_serial();
        let dh = self.display_handle.clone();
        let tablet_seat = self.seat.tablet_seat();
        let tablet_desc = TabletDescriptor::from(&event.device());
        let tablet = tablet_seat.add_tablet::<Self>(&dh, &tablet_desc);
        let tool_desc = event.tool();
        let tool = tablet_seat.add_tool::<Self>(self, &dh, &tool_desc);
        Some(PreparedTabletEvent {
            pos,
            serial,
            time_ms,
            tablet,
            tool_desc,
            tool,
        })
    }

    fn tablet_target_at(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (target, origin) = self.surface_under_point(pos)?;
        let wl = target.wl_surface()?.into_owned();
        self.surface_supports_tablet(&wl).then_some((wl, origin))
    }

    fn release_tablet_fallback_on_proximity_out(&mut self, time_ms: u32) {
        if std::mem::take(&mut self.tablet_fallback_tip_down) {
            self.apply_pointer_button(0x110, ButtonState::Released, time_ms);
        }
        let held_buttons: Vec<u32> = self.tablet_fallback_buttons.drain().collect();
        for button in held_buttons {
            self.apply_pointer_button(button, ButtonState::Released, time_ms);
        }
    }

    pub(super) fn handle_tablet_tool_proximity<B: InputBackend>(
        &mut self,
        event: B::TabletToolProximityEvent,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        let Some(prep) = self.prepare_positioned_tablet_event(&event, device_ctx) else {
            return;
        };
        if event.state() == ProximityState::Out {
            self.untrack_active_tablet_tool(&prep.tool_desc);
            self.tablet_tool_proximity_out(&prep.tool_desc, &prep.tool, prep.time_ms);
            self.suppressed_tablet_buttons.clear();
            self.suppressed_tablet_tip = false;
            self.release_tablet_fallback_on_proximity_out(prep.time_ms);
            return;
        }
        self.track_active_tablet_tool(&prep.tool_desc);
        self.tablet_tool_nonzero_pressure.remove(&prep.tool_desc);
        self.auto_centered_pointer = None;
        self.pointer_location = prep.pos;
        self.needs_redraw = true;
        if self.core.is_overview_active() || self.tablet_fallback_tip_down {
            self.tablet_tool_proximity_out(&prep.tool_desc, &prep.tool, prep.time_ms);
            self.apply_pointer_motion(prep.pos, prep.time_ms);
            return;
        }
        if let Some((wl, origin)) = self.tablet_target_at(prep.pos) {
            prep.tool.proximity_in(
                prep.pos,
                (wl, origin),
                &prep.tablet,
                prep.serial,
                prep.time_ms,
            );
            self.sync_cursor_output_membership();
        } else {
            self.apply_pointer_motion(prep.pos, prep.time_ms);
        }
    }

    pub(super) fn handle_tablet_tool_axis<B: InputBackend>(
        &mut self,
        event: B::TabletToolAxisEvent,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        let Some(prep) = self.prepare_positioned_tablet_event(&event, device_ctx) else {
            return;
        };
        self.track_active_tablet_tool(&prep.tool_desc);
        self.auto_centered_pointer = None;
        self.pointer_location = prep.pos;
        self.needs_redraw = true;
        if self.core.is_overview_active() || self.tablet_fallback_tip_down {
            self.tablet_tool_proximity_out(&prep.tool_desc, &prep.tool, prep.time_ms);
            self.apply_pointer_motion(prep.pos, prep.time_ms);
            return;
        }
        if let Some((wl, origin)) = self.tablet_target_at(prep.pos) {
            self.queue_tablet_tool_axes(&prep.tool_desc, &prep.tool, &event);
            prep.tool.motion(
                prep.pos,
                Some((wl, origin)),
                &prep.tablet,
                prep.serial,
                prep.time_ms,
            );
            self.sync_cursor_output_membership();
        } else {
            self.tablet_tool_proximity_out(&prep.tool_desc, &prep.tool, prep.time_ms);
            self.apply_pointer_motion(prep.pos, prep.time_ms);
        }
    }

    fn emit_zero_pressure_if_needed(&mut self, prep: &PreparedTabletEvent) {
        let had_nonzero = self.tablet_tool_nonzero_pressure.remove(&prep.tool_desc);
        let has_cap = prep
            .tool_desc
            .capabilities
            .contains(TabletToolCapabilities::PRESSURE);
        if had_nonzero && has_cap {
            prep.tool.pressure(0.0);
        }
    }

    fn deliver_tablet_tip_fallback(
        &mut self,
        prep: &PreparedTabletEvent,
        tip_state: TabletToolTipState,
    ) {
        self.tablet_tool_proximity_out(&prep.tool_desc, &prep.tool, prep.time_ms);
        self.apply_pointer_motion(prep.pos, prep.time_ms);
        if tip_state == TabletToolTipState::Down {
            self.tablet_fallback_tip_down = true;
            self.apply_pointer_button(0x110, ButtonState::Pressed, prep.time_ms);
        }
    }

    fn deliver_tablet_tip_to_surface<B: InputBackend>(
        &mut self,
        prep: &PreparedTabletEvent,
        event: &B::TabletToolTipEvent,
        hit: &(
            crate::focus::FocusTarget,
            Point<f64, Logical>,
            Option<kylver_core::WindowId>,
        ),
    ) {
        let Some(wl) = hit.0.wl_surface().map(std::borrow::Cow::into_owned) else {
            return;
        };
        let origin = hit.1;
        let tip_state = event.tip_state();
        let client_id = wl.client().map(|c| c.id());
        if tip_state == TabletToolTipState::Down {
            if self.dismiss_topmost_hdr_popover_if_outside(Some(&wl)) {
                self.suppressed_tablet_tip = true;
                return;
            }
            self.suppressed_tablet_tip = false;
            self.focus_surface_on_direct_contact(prep.pos, Some(hit), prep.serial);
        }
        self.queue_tablet_tool_axes(&prep.tool_desc, &prep.tool, event);
        if tip_state == TabletToolTipState::Up {
            self.emit_zero_pressure_if_needed(prep);
        }
        prep.tool.motion(
            prep.pos,
            Some((wl, origin)),
            &prep.tablet,
            prep.serial,
            prep.time_ms,
        );
        self.sync_cursor_output_membership();
        match tip_state {
            TabletToolTipState::Down => {
                prep.tool.tip_down(prep.serial, prep.time_ms);
                if let Some(cid) = client_id {
                    self.record_input_serial(prep.serial, cid, Instant::now());
                }
            }
            TabletToolTipState::Up => prep.tool.tip_up(prep.time_ms),
        }
    }

    pub(super) fn handle_tablet_tool_tip<B: InputBackend>(
        &mut self,
        event: B::TabletToolTipEvent,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        let Some(prep) = self.prepare_positioned_tablet_event(&event, device_ctx) else {
            return;
        };
        self.track_active_tablet_tool(&prep.tool_desc);
        self.auto_centered_pointer = None;
        self.pointer_location = prep.pos;
        self.needs_redraw = true;

        let tip_state = event.tip_state();
        if tip_state == TabletToolTipState::Up && self.suppressed_tablet_tip {
            self.suppressed_tablet_tip = false;
            return;
        }
        if tip_state == TabletToolTipState::Up && std::mem::take(&mut self.tablet_fallback_tip_down)
        {
            self.tablet_tool_proximity_out(&prep.tool_desc, &prep.tool, prep.time_ms);
            self.apply_pointer_motion(prep.pos, prep.time_ms);
            self.apply_pointer_button(0x110, ButtonState::Released, prep.time_ms);
            return;
        }
        if self.core.is_overview_active() {
            self.deliver_tablet_tip_fallback(&prep, tip_state);
            return;
        }

        let hit = self
            .surface_under_point_with_window(prep.pos)
            .filter(|(target, _, _)| {
                target
                    .wl_surface()
                    .is_some_and(|wl| self.surface_supports_tablet(&wl))
            });
        let Some(hit) = hit else {
            self.deliver_tablet_tip_fallback(&prep, tip_state);
            return;
        };
        self.deliver_tablet_tip_to_surface::<B>(&prep, &event, &hit);
    }

    fn press_tablet_fallback_button(
        &mut self,
        mapped_button: u32,
        btn_state: ButtonState,
        time_ms: u32,
    ) {
        if btn_state == ButtonState::Pressed {
            self.tablet_fallback_buttons.insert(mapped_button);
            self.apply_pointer_button(mapped_button, ButtonState::Pressed, time_ms);
        }
    }

    pub(super) fn handle_tablet_tool_button<B: InputBackend>(
        &mut self,
        event: B::TabletToolButtonEvent,
    ) {
        self.notify_user_activity(Instant::now());
        let time_ms = event.time_msec();
        let raw_button = event.button();
        let btn_state = event.button_state();
        if btn_state == ButtonState::Released && self.suppressed_tablet_buttons.remove(&raw_button)
        {
            return;
        }
        if self.core.is_locked() {
            self.cancel_active_tablet_tools(time_ms, false);
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let dh = self.display_handle.clone();
        let tool_desc = event.tool();
        let tool = self
            .seat
            .tablet_seat()
            .add_tool::<Self>(self, &dh, &tool_desc);
        self.track_active_tablet_tool(&tool_desc);

        let mapped_button = map_tablet_side_button(raw_button);
        if btn_state == ButtonState::Released && self.tablet_fallback_buttons.remove(&mapped_button)
        {
            self.apply_pointer_button(mapped_button, ButtonState::Released, time_ms);
            return;
        }
        if self.core.is_overview_active() {
            self.tablet_tool_proximity_out(&tool_desc, &tool, time_ms);
            self.press_tablet_fallback_button(mapped_button, btn_state, time_ms);
            return;
        }
        let Some((wl, _)) = self.tablet_target_at(self.pointer_location) else {
            self.press_tablet_fallback_button(mapped_button, btn_state, time_ms);
            return;
        };
        if btn_state == ButtonState::Pressed
            && self.dismiss_topmost_hdr_popover_if_outside(Some(&wl))
        {
            self.suppressed_tablet_buttons.insert(raw_button);
            return;
        }
        tool.button(raw_button, btn_state, serial, time_ms);
        if btn_state == ButtonState::Pressed
            && let Some(client) = wl.client()
        {
            self.record_input_serial(serial, client.id(), Instant::now());
        }
    }
}
