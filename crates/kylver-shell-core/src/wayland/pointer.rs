// SPDX-License-Identifier: MIT

//! Pointer focus, buttons, and frame-batched scroll deltas.

use rune::PointerButton;
use wayland_client::protocol::wl_pointer;

use super::{ObjectId, WaylandEvent, WaylandShellState};

/// Linux `input-event-codes.h` mouse button codes.
pub(super) const BTN_LEFT: u32 = 0x110;
pub(super) const BTN_RIGHT: u32 = 0x111;
pub(super) const BTN_MIDDLE: u32 = 0x112;
pub(super) const BTN_SIDE: u32 = 0x113;
pub(super) const BTN_EXTRA: u32 = 0x114;

/// Translates a Linux `input-event-codes.h` button number into a Rune [`PointerButton`].
#[must_use]
pub const fn translate_linux_button(button: u32) -> PointerButton {
    match button {
        BTN_LEFT => PointerButton::Primary,
        BTN_RIGHT => PointerButton::Secondary,
        BTN_MIDDLE => PointerButton::Middle,
        BTN_SIDE => PointerButton::Back,
        BTN_EXTRA => PointerButton::Forward,
        other => PointerButton::Other(other as u16),
    }
}

impl WaylandShellState {
    pub(super) fn pointer_leave(&mut self, surface_id: ObjectId) {
        if self.pointer_focus.as_ref() == Some(&surface_id) {
            self.pointer_focus = None;
        }
        self.has_pending_axis = false;
        self.pending_axis_dx = 0.0;
        self.pending_axis_dy = 0.0;
        self.events
            .push_back(WaylandEvent::PointerLeave { surface_id });
    }

    pub(super) fn pointer_motion(&mut self, x: f32, y: f32) {
        self.pointer_pos = (x, y);
        if let Some(surface_id) = self.pointer_focus.clone() {
            self.events
                .push_back(WaylandEvent::PointerMove { surface_id, x, y });
        }
    }

    pub(super) fn pointer_button(&mut self, button: u32, btn_state: wl_pointer::ButtonState) {
        if let Some(surface_id) = self.pointer_focus.clone() {
            let (x, y) = self.pointer_pos;
            let pressed = btn_state == wl_pointer::ButtonState::Pressed;
            let rune_button = translate_linux_button(button);
            self.events.push_back(WaylandEvent::PointerButton {
                surface_id,
                x,
                y,
                button: rune_button,
                pressed,
            });
        }
    }

    pub(super) fn accumulate_axis(&mut self, axis: wl_pointer::Axis, value: f64) {
        // Wayland positive VerticalScroll scrolls down (content moves up); Rune positive
        // `dy` moves content down.
        match axis {
            wl_pointer::Axis::VerticalScroll => {
                self.pending_axis_dy -= value as f32;
                self.has_pending_axis = true;
            }
            wl_pointer::Axis::HorizontalScroll => {
                self.pending_axis_dx -= value as f32;
                self.has_pending_axis = true;
            }
            _ => {}
        }
    }

    pub(super) fn flush_axis(&mut self) {
        if !self.has_pending_axis {
            return;
        }
        let dx = self.pending_axis_dx;
        let dy = self.pending_axis_dy;
        self.pending_axis_dx = 0.0;
        self.pending_axis_dy = 0.0;
        self.has_pending_axis = false;
        if let Some(surface_id) = self.pointer_focus.clone() {
            let (x, y) = self.pointer_pos;
            self.events.push_back(WaylandEvent::PointerScroll {
                surface_id,
                x,
                y,
                dx,
                dy,
            });
        }
    }
}
