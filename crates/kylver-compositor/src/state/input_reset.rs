// SPDX-License-Identifier: MIT

//! Suppressed-key tracking, keyboard modifier reset, gesture/touch/tablet cancellation, and
//! session-pause / session-lock transient input cleanup on [`KylverState`].

use std::collections::{HashMap, HashSet};

use kylver_core::{Action, GesturePhase};
use smithay::{
    backend::input::{ButtonState, Keycode, TouchSlot},
    input::{
        pointer::{
            GestureHoldEndEvent as PointerGestureHoldEndEvent,
            GesturePinchEndEvent as PointerGesturePinchEndEvent,
            GestureSwipeEndEvent as PointerGestureSwipeEndEvent, MotionEvent,
        },
        touch::TouchTarget,
    },
    reexports::wayland_server::{
        Resource,
        backend::{ClientId, ObjectId},
    },
    utils::{SERIAL_COUNTER, Serial},
    wayland::{seat::WaylandFocus, tablet_manager::TabletSeatTrait},
};

use crate::focus::FocusTarget;

use super::{ActiveGestureOwner, KylverState};

fn collect_unframed_touch_clients(
    active_slots: &HashMap<TouchSlot, FocusTarget>,
    unframed_slots: &HashSet<TouchSlot>,
) -> HashSet<ClientId> {
    active_slots
        .iter()
        .filter(|(slot, _)| unframed_slots.contains(slot))
        .filter_map(|(_, target)| target.wl_surface().and_then(|s| s.client()).map(|c| c.id()))
        .collect()
}

impl KylverState {
    /// Consumes a pending virtual terminal switch target (`1..=12`) triggered via `Ctrl+Alt+F1..F12`.
    #[must_use]
    pub fn take_pending_vt_switch(&mut self) -> Option<i32> {
        self.pending_vt_switch.take()
    }

    /// Returns `true` if `keycode`'s press was intercepted by the compositor and its release
    /// should likewise be suppressed from client delivery.
    #[must_use]
    pub(crate) fn is_key_suppressed(&self, keycode: Keycode) -> bool {
        self.suppressed_keys.contains(&keycode)
    }

    /// Marks `keycode` as suppressed so its matching release is intercepted instead of leaked.
    pub(crate) fn suppress_key(&mut self, keycode: Keycode) {
        self.suppressed_keys.insert(keycode);
    }

    /// Removes `keycode` from the suppressed-key set, returning `true` if it was present.
    pub(crate) fn take_suppressed_key(&mut self, keycode: Keycode) -> bool {
        self.suppressed_keys.remove(&keycode)
    }

    /// Clears all tracked suppressed keycodes (e.g. across VT switch / session pause or nested
    /// host focus loss where physical releases are no longer expected).
    pub fn clear_suppressed_keys(&mut self) {
        self.suppressed_keys.clear();
    }

    /// Clears all tracked suppressed pointer button codes (e.g. on VT pause or nested focus loss).
    pub fn clear_suppressed_pointer_buttons(&mut self) {
        self.suppressed_pointer_buttons.clear();
    }

    /// Releases all currently tracked pressed keys through [`Self::xkb_runtime`] and clears
    /// depressed/latched modifier state while preserving locked CapsLock/NumLock and the active
    /// XKB layout group.
    pub fn reset_keyboard_modifiers(&mut self) {
        self.active_key_repeat = None;
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();
        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let _ = xkb_runtime.reset_pressed_keys_for_pause(self, &keyboard, serial, time_ms);
        self.xkb_runtime = xkb_runtime;
    }

    fn cancel_compositor_workspace_swipe(&mut self, fingers: u32) {
        if self.core.is_overview_active() || self.core.is_locked() {
            return;
        }
        self.dispatch(Action::LayoutGesture {
            phase: GesturePhase::Cancel,
            fingers,
            dx: 0.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        });
    }

    /// Cancels all active multi-finger gestures (both compositor-owned and client-owned
    /// `zwp_pointer_gestures_v1` swipe/pinch/hold streams), sending `cancelled = true` to clients
    /// so no gesture can stick across VT pause or session lock.
    pub(super) fn cancel_active_gestures(&mut self, serial: Serial, time_ms: u32) {
        let owner = self.active_gesture_owner.take();
        let swipe = self.active_swipe.take();
        match owner {
            Some(ActiveGestureOwner::ClientSwipe) => {
                let pointer = self.pointer.clone();
                pointer.gesture_swipe_end(
                    self,
                    &PointerGestureSwipeEndEvent {
                        serial,
                        time: time_ms,
                        cancelled: true,
                    },
                );
            }
            Some(ActiveGestureOwner::ClientPinch) => {
                let pointer = self.pointer.clone();
                pointer.gesture_pinch_end(
                    self,
                    &PointerGesturePinchEndEvent {
                        serial,
                        time: time_ms,
                        cancelled: true,
                    },
                );
            }
            Some(ActiveGestureOwner::ClientHold) => {
                let pointer = self.pointer.clone();
                pointer.gesture_hold_end(
                    self,
                    &PointerGestureHoldEndEvent {
                        serial,
                        time: time_ms,
                        cancelled: true,
                    },
                );
            }
            Some(ActiveGestureOwner::CompositorWorkspace) => {
                if let Some(swipe) = swipe {
                    self.cancel_compositor_workspace_swipe(swipe.fingers);
                }
            }
            Some(ActiveGestureOwner::CompositorOverview) | None => {}
        }
        self.overview_pan_drag = false;
    }

    fn cancel_framed_touch_slots(
        &mut self,
        active_slots: HashMap<TouchSlot, FocusTarget>,
        unframed_slots: &HashSet<TouchSlot>,
        already_cancelled: &mut HashSet<ClientId>,
    ) {
        if active_slots.is_empty() {
            return;
        }
        let seat = self.seat.clone();
        let cancel_seq = SERIAL_COUNTER.next_serial();
        for (slot, target) in active_slots {
            if unframed_slots.contains(&slot) {
                continue;
            }
            let cid = target.wl_surface().and_then(|s| s.client()).map(|c| c.id());
            if cid.as_ref().is_some_and(|c| already_cancelled.contains(c)) {
                continue;
            }
            TouchTarget::cancel(&target, &seat, self, cancel_seq);
            if let Some(cid) = cid {
                already_cancelled.insert(cid);
            }
        }
    }

    /// Cancels all active `wl_touch` contact points, clears tracked slot state, and unsets any
    /// active Smithay touch grab (including `frame_pending` slots after a pre-lock `TouchUp`).
    pub(super) fn cancel_active_touches(&mut self) {
        let active_slots = std::mem::take(&mut self.active_touch_points);
        let unframed_slots = std::mem::take(&mut self.touch_unframed_slots);
        self.active_touch_origins.clear();
        self.active_touch_locations.clear();
        self.lock_touch_frame_pending = false;

        let mut already_cancelled = collect_unframed_touch_clients(&active_slots, &unframed_slots);

        let touch = self.touch.clone();
        touch.cancel(self);
        if touch.is_grabbed() {
            touch.unset_grab(self);
        }

        // Smithay 0.7's `TouchInternal::cancel` skips slots whose `current >= pending` (i.e. any
        // slot finalized by `touch.frame()`, which is the common case on VT pause / session lock).
        self.cancel_framed_touch_slots(active_slots, &unframed_slots, &mut already_cancelled);
    }

    /// Prunes tracked `wl_touch` slots and unsets any active touch grab targeting `surface_id`
    /// when that surface is destroyed, unmapped, or disconnected.
    pub(crate) fn prune_touch_points_for_surface(&mut self, surface_id: &ObjectId) {
        let stale_slots: Vec<TouchSlot> = self
            .active_touch_points
            .iter()
            .filter_map(|(&slot, target)| {
                target
                    .wl_surface()
                    .is_some_and(|s| s.id() == *surface_id)
                    .then_some(slot)
            })
            .collect();
        for slot in stale_slots {
            self.active_touch_points.remove(&slot);
            self.active_touch_origins.remove(&slot);
            self.active_touch_locations.remove(&slot);
            self.touch_unframed_slots.remove(&slot);
        }
        let grab_matches = self
            .touch
            .grab_start_data()
            .and_then(|data| data.focus)
            .is_some_and(|(target, _)| target.wl_surface().is_some_and(|s| s.id() == *surface_id));
        if grab_matches {
            let touch = self.touch.clone();
            touch.unset_grab(self);
        }
    }

    fn release_tablet_fallback_presses(&mut self, time_ms: u32, send_release: bool) {
        let tip_down = std::mem::take(&mut self.tablet_fallback_tip_down);
        let held_buttons: Vec<u32> = self.tablet_fallback_buttons.drain().collect();
        if !send_release || self.core.is_locked() {
            return;
        }
        if tip_down {
            self.apply_pointer_button(0x110, ButtonState::Released, time_ms);
        }
        for button in held_buttons {
            self.apply_pointer_button(button, ButtonState::Released, time_ms);
        }
    }

    /// Emits `proximity_out` for all tablet tools currently in proximity and clears any synthetic
    /// fallback stylus tip or side button presses.
    pub(super) fn cancel_active_tablet_tools(&mut self, time_ms: u32, send_fallback_release: bool) {
        let tablet_seat = self.seat.tablet_seat();
        self.tablet_tool_nonzero_pressure.clear();
        self.suppressed_tablet_buttons.clear();
        self.suppressed_tablet_tip = false;
        for tool_desc in std::mem::take(&mut self.active_tablet_tools) {
            if let Some(tool) = tablet_seat.get_tool(&tool_desc) {
                tool.proximity_out(time_ms);
            }
        }
        self.release_tablet_fallback_presses(time_ms, send_fallback_release);
    }

    fn cancel_dnd_for_session_pause(&mut self, serial: Serial, time_ms: u32) {
        if !self.dnd_active {
            return;
        }
        if !self.core.is_locked() {
            self.cancel_dnd(serial, time_ms);
            return;
        }
        self.last_pointer_surface_local = None;
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: time_ms,
            },
        );
        pointer.unset_grab(self, serial, time_ms);
        pointer.frame(self);
        self.dnd_active = false;
        self.dnd_icon = None;
    }

    fn unset_remaining_seat_grabs(&mut self, serial: Serial, time_ms: u32) {
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, serial, time_ms);
            pointer.frame(self);
        }
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let touch = self.touch.clone();
        if touch.is_grabbed() {
            touch.unset_grab(self);
        }
    }

    /// Resets all transient input state prior to `SessionEvent::PauseSession` / VT switch:
    /// - Releases all held hardware keys and clears depressed/latched XKB modifiers while
    ///   preserving locked CapsLock/NumLock and the active XKB layout group.
    /// - Cancels active `wl_touch` sessions via `touch.cancel(...)`.
    /// - Ends any active client or compositor swipe/pinch/hold gesture with `cancelled = true`.
    /// - Emits `proximity_out` for any in-proximity tablet tools.
    /// - Cancels active drag-and-drop and unsets active pointer/keyboard/touch grabs.
    pub fn reset_input_state_for_session_pause(&mut self) {
        self.active_key_repeat = None;
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();

        let mut xkb_runtime = std::mem::take(&mut self.xkb_runtime);
        let keyboard = self.keyboard.clone();
        let _ = xkb_runtime.reset_pressed_keys_for_pause(self, &keyboard, serial, time_ms);
        self.xkb_runtime = xkb_runtime;

        self.suppressed_pointer_buttons.clear();
        self.cancel_active_touches();
        self.cancel_active_gestures(serial, time_ms);
        self.cancel_active_tablet_tools(time_ms, true);
        self.cancel_dnd_for_session_pause(serial, time_ms);
        self.unset_remaining_seat_grabs(serial, time_ms);

        if self.core.active_grab().is_some() && !self.core.is_locked() {
            self.dispatch(Action::EndGrab);
        }
        self.needs_redraw = true;
    }

    pub(crate) fn clear_lock_transient_input_state(&mut self) {
        self.active_key_repeat = None;
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();
        self.cancel_active_touches();
        self.cancel_active_gestures(serial, time_ms);
        self.cancel_active_tablet_tools(time_ms, false);
        self.overview_pan_drag = false;
        self.active_swipe = None;
        self.close_hdr_popover_if_active();
    }

    pub(crate) fn prepare_seat_for_locked_release(&mut self, time_ms: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        self.clear_lock_transient_input_state();
        self.cancel_dnd_for_session_pause(serial, time_ms);
        self.unset_remaining_seat_grabs(serial, time_ms);
        self.deactivate_pointer_constraint();
    }
}
