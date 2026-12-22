// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
    /// Enforces all compositor-side security lockdown invariants upon entering a locked phase:
    /// cancels grabs, popups, DnD, pointer constraints, overview/swipe state, clears
    /// `wl_data_device` & primary selection focus, resets cursor state, aborts pending
    /// `zwlr_screencopy` frames & screenshots, stops active screen recordings, and strips
    /// keyboard/pointer focus.
    pub(crate) fn enforce_lock_entry_lockdown(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();

        // 1. Cancel any active drag-and-drop session without re-entering desktop surfaces.
        if self.dnd_active {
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
        }
        self.dnd_icon = None;

        // 2. Dismiss all active `xdg_popup`s and unset pointer/keyboard grabs.
        let toplevel_surfaces: Vec<WlSurface> = self
            .windows
            .values()
            .filter_map(|win| match win {
                ManagedWindow::Wayland(toplevel) => Some(toplevel.wl_surface().clone()),
                ManagedWindow::X11(_) => None,
            })
            .collect();
        for root in &toplevel_surfaces {
            let popups: Vec<_> = PopupManager::popups_for_surface(root)
                .map(|(popup, _)| popup)
                .collect();
            for popup in popups {
                let _ = PopupManager::dismiss_popup(root, &popup);
            }
        }
        self.popups.cleanup();

        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, serial, time_ms);
        }

        // 3. Deactivate any active pointer lock/confinement constraint and clear gesture drags.
        self.deactivate_pointer_constraint();
        self.clear_lock_transient_input_state();

        // 4. Clear keyboard, pointer, cursor bitmap, clipboard, and primary selection focus.
        self.clear_seat_focus_for_lock();

        // 5. Abort pending `zwlr_screencopy` and `ext-image-copy-capture-v1` frames, drop queued
        //    screenshots, and stop any active screen recording immediately so locked credentials
        //    can never be captured.
        if let Some(stop_event) = self.capture.abort_all_for_session_lock() {
            self.shell.send_capture_event(&stop_event);
        }
        self.image_capture.abort_all_for_session_lock();
        let _ = self.hdr_store.force_clear_all_calibration_patches();
        self.sync_x11_hidden_states();

        self.needs_redraw = true;
    }

    /// Strips seat keyboard, pointer, cursor bitmap, clipboard, and primary selection focus while
    /// locked.
    pub(crate) fn clear_seat_focus_for_lock(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        keyboard.set_focus(self, None, serial);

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
        pointer.frame(self);

        // Reset cursor image so a pre-lock background client's custom cursor bitmap or hidden
        // cursor never persists onto the lock screen.
        self.set_cursor_status(CursorImageStatus::default_named());

        set_data_device_focus(&self.display_handle, &self.seat, None);
        set_primary_focus(&self.display_handle, &self.seat, None);
        crate::ime::clear_ime_for_session_lock(self);
        self.suspend_selections_for_session_lock();
    }

    pub(super) fn focus_new_lock_surface(&mut self, surface: WlSurface) {
        // Focus the new lock surface once the lock is confirmed (`locked` sent) if no live
        // lock surface already holds keyboard focus. While `locked` is still pending,
        // keyboard focus stays cleared until confirmation.
        if !self.session_lock.has_confirmed_lock()
            || self.core.session_lock_phase() != SessionLockPhase::Locked
        {
            return;
        }
        if self.current_live_lock_focus().is_none() {
            self.set_lock_focus(Some(FocusTarget::LockSurface(surface)));
        }
    }

    fn current_live_lock_focus(&self) -> Option<FocusTarget> {
        self.keyboard.current_focus().filter(|focus| {
            matches!(focus, FocusTarget::LockSurface(surf)
                if surf.alive() && self.session_lock.contains_surface(&surf.id()))
        })
    }

    fn desired_lock_focus(&self) -> Option<FocusTarget> {
        if self.core.session_lock_phase() != SessionLockPhase::Locked
            || !self.session_lock.has_confirmed_lock()
        {
            return None;
        }
        if let Some(focus) = self.current_live_lock_focus() {
            return Some(focus);
        }
        let under_output = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.outputs.primary_output())
            .map(|out| out.id);
        under_output
            .and_then(|oid| self.session_lock.surface_for_output(oid))
            .or_else(|| self.session_lock.preferred_live_surface())
            .map(|entry| FocusTarget::LockSurface(entry.lock_surface.wl_surface().clone()))
    }

    fn set_lock_focus(&mut self, desired: Option<FocusTarget>) {
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(self, desired, serial);
    }

    /// Enforces exclusive keyboard focus on an active `FocusTarget::LockSurface` (or `None` while
    /// locking, before any lock surface exists, or in `LockedCrashed`).
    pub(crate) fn sync_lock_keyboard_focus(&mut self) {
        let desired = self.desired_lock_focus();
        if self.keyboard.current_focus() != desired {
            self.deactivate_pointer_constraint();
            self.set_lock_focus(desired);
        }
    }

    /// Resolves the exclusive pointer focus target while locked: returns
    /// `Some((FocusTarget::LockSurface(surf), (out_x, out_y)))` ONLY for the active output's
    /// committed live lock surface, and `None` otherwise (never windows, popups, or shell panels).
    #[must_use]
    pub(crate) fn lock_surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if self.core.session_lock_phase() != SessionLockPhase::Locked {
            return None;
        }
        let out = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.outputs.primary_output())?;
        let entry = self.session_lock.committed_surface_for_output(out.id)?;
        let origin: Point<f64, Logical> =
            (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y)).into();
        Some((
            FocusTarget::LockSurface(entry.lock_surface.wl_surface().clone()),
            origin,
        ))
    }
}
