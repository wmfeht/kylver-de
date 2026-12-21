// SPDX-License-Identifier: MIT

//! Bind and release input devices as seat capabilities change.

use wayland_client::protocol::wl_seat;
use wayland_client::{Proxy, QueueHandle};

use super::{WaylandEvent, WaylandShellState};

impl WaylandShellState {
    /// Returns `true` when `wl_touch` is currently bound on the active `wl_seat`.
    #[must_use]
    pub const fn has_touch(&self) -> bool {
        self.touch.is_some()
    }

    pub(super) fn update_pointer(
        &mut self,
        seat: &wl_seat::WlSeat,
        caps: wl_seat::Capability,
        qh: &QueueHandle<Self>,
    ) {
        if caps.contains(wl_seat::Capability::Pointer) {
            self.pointer.get_or_insert_with(|| seat.get_pointer(qh, ()));
        } else if let Some(pointer) = self.pointer.take() {
            if pointer.version() >= 3 {
                pointer.release();
            }
            self.pointer_axis.reset();
            if let Some(surface_id) = self.pointer_focus.take() {
                self.events
                    .push_back(WaylandEvent::PointerLeave { surface_id });
            }
        }
    }

    pub(super) fn update_keyboard(
        &mut self,
        seat: &wl_seat::WlSeat,
        caps: wl_seat::Capability,
        qh: &QueueHandle<Self>,
    ) {
        if caps.contains(wl_seat::Capability::Keyboard) {
            self.keyboard
                .get_or_insert_with(|| seat.get_keyboard(qh, ()));
        } else if let Some(keyboard) = self.keyboard.take() {
            if keyboard.version() >= 3 {
                keyboard.release();
            }
            if let Some(surface_id) = self.keyboard_focus.take() {
                self.events
                    .push_back(WaylandEvent::KeyboardLeave { surface_id });
            }
        }
    }

    pub(super) fn update_touch(
        &mut self,
        seat: &wl_seat::WlSeat,
        caps: wl_seat::Capability,
        qh: &QueueHandle<Self>,
    ) {
        if caps.contains(wl_seat::Capability::Touch) {
            self.touch.get_or_insert_with(|| seat.get_touch(qh, ()));
        } else if let Some(touch) = self.touch.take() {
            if touch.version() >= 3 {
                touch.release();
            }
            for cancelled in self.touch_tracker.on_cancel() {
                self.events.push_back(cancelled.into());
            }
        }
    }
}
