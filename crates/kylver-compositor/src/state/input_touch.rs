// SPDX-License-Identifier: MIT

//! Touchscreen event handling (`wl_touch`), direct-contact & DnD-drop focus arbitration, and
//! absolute output coordinate mapping on [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, CloseOverviewMode, Rect, WindowId};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
    KeyboardInteractivity, PanelLayer,
};
use smithay::{
    backend::input::{AbsolutePositionEvent, InputBackend, TouchSlot},
    input::touch::{
        DownEvent as TouchDownEventData, MotionEvent as TouchMotionEventData,
        UpEvent as TouchUpEventData,
    },
    reexports::wayland_server::Resource,
    utils::{Logical, Point, SERIAL_COUNTER, Serial, Size as SmithaySize, Transform},
    wayland::seat::WaylandFocus,
};

use crate::{focus::FocusTarget, shell_protocol::panel_layer_rank};

use super::{InputDeviceContext, KylverState};

struct TouchDownDelivery {
    slot: TouchSlot,
    pos: Point<f64, Logical>,
    serial: Serial,
    time_msec: u32,
    record_serial: bool,
}

impl KylverState {
    pub(crate) fn touch_location_for_slot(&self, slot: TouchSlot) -> Option<Point<f64, Logical>> {
        self.active_touch_locations.get(&slot).copied()
    }

    /// Resolves an optional Wayland output connector mapping for a touchscreen or tablet device.
    pub(super) fn resolve_mapped_output<'a>(
        &'a self,
        device_ctx: Option<&'a InputDeviceContext>,
        dev_id: &str,
    ) -> Option<&'a str> {
        device_ctx
            .and_then(|ctx| ctx.mapped_output.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.device_mapped_outputs
                    .get(dev_id)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    /// Maps a normalized `[0.0..=1.0]` absolute input coordinate `(norm_x, norm_y)` (in physical
    /// panel axes) into global logical compositor coordinates for an output with `logical_rect`
    /// and `transform` (`Normal`, `_90`, `_180`, `_270`, `Flipped`, `Flipped90`, `Flipped180`,
    /// `Flipped270`).
    #[must_use]
    pub(crate) fn map_normalized_point_to_output(
        norm_x: f64,
        norm_y: f64,
        logical_rect: Rect,
        transform: Transform,
    ) -> Point<f64, Logical> {
        let logical_size: SmithaySize<f64, Logical> = (
            f64::from(logical_rect.width).max(1.0),
            f64::from(logical_rect.height).max(1.0),
        )
            .into();
        let unrotated_size = transform.invert().transform_size(logical_size);
        let raw: Point<f64, Logical> =
            (norm_x * unrotated_size.w, norm_y * unrotated_size.h).into();
        let transformed = transform.transform_point_in(raw, &unrotated_size);
        (
            f64::from(logical_rect.x) + transformed.x,
            f64::from(logical_rect.y) + transformed.y,
        )
            .into()
    }

    /// Maps an [`AbsolutePositionEvent`] into global logical compositor coordinates, honoring an
    /// optional `mapped_output` connector name and the target output's [`Transform`] (rotation /
    /// flip), otherwise targeting the focused or primary independent output.
    pub(super) fn map_absolute_event_to_logical<B: InputBackend, E: AbsolutePositionEvent<B>>(
        &self,
        event: &E,
        mapped_output: Option<&str>,
    ) -> Point<f64, Logical> {
        let target_output = mapped_output
            .and_then(|name| {
                self.outputs
                    .iter()
                    .find(|out| out.enabled && out.is_independent() && out.info.name == name)
            })
            .or_else(|| {
                self.focused_output()
                    .filter(|out| out.enabled && out.is_independent())
                    .or_else(|| self.primary_output())
            });

        if let Some(out) = target_output {
            let transform = out.wl_output.current_transform();
            let norm = event.position_transformed((1, 1).into());
            Self::map_normalized_point_to_output(norm.x, norm.y, out.logical_rect, transform)
        } else {
            let out_size = self.core.output_size();
            event.position_transformed((out_size.width.max(1), out_size.height.max(1)).into())
        }
    }

    fn focus_managed_window_or_modal(&mut self, win_id: WindowId, serial: Serial) {
        if let Some(modal_id) = self.topmost_modal_descendant(win_id) {
            self.redirect_focus_to_modal(modal_id, serial);
            return;
        }
        self.dispatch(Action::FocusWindow { id: win_id });
        self.sync_keyboard_focus_to_focused_window(serial);
    }

    fn focus_on_demand_shell_panel_for_contact(
        &mut self,
        panel_surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        serial: Serial,
    ) {
        if self.shell.exclusive_keyboard_surface().is_some() {
            return;
        }
        let on_demand = self
            .shell
            .panel_for_surface(panel_surface)
            .is_some_and(|p| p.keyboard_interactivity == KeyboardInteractivity::OnDemand);
        if on_demand {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(
                self,
                Some(FocusTarget::ShellPanel(panel_surface.clone())),
                serial,
            );
        }
    }

    /// Focuses the touched or stylus-tapped managed window or `OnDemand` shell panel during an
    /// unlocked interaction, honoring modal redirects and exclusive shell keyboard panels.
    pub(super) fn focus_surface_on_direct_contact(
        &mut self,
        pos: Point<f64, Logical>,
        hit: Option<&(FocusTarget, Point<f64, Logical>, Option<WindowId>)>,
        serial: Serial,
    ) {
        self.sync_pointer_output_focus(pos);
        match hit {
            Some((FocusTarget::ShellPanel(panel_surface), _, None)) => {
                self.focus_on_demand_shell_panel_for_contact(panel_surface, serial);
            }
            Some((_, _, Some(win_id))) => {
                self.focus_managed_window_or_modal(*win_id, serial);
            }
            _ => {}
        }
    }

    /// Synchronizes focused output and managed window focus after a completed drag-and-drop drop
    /// at `pos` (once the DnD grab has unwound so pointer/touch handle locks are no longer held).
    pub(super) fn focus_after_dnd_drop(&mut self, pos: Point<f64, Logical>, serial: Serial) {
        let blocked = self.core.is_locked()
            || self.core.is_overview_active()
            || self.core.active_grab().is_some();
        if blocked {
            return;
        }
        if let Some((_, _, Some(win_id))) = self.surface_under_point_with_window(pos) {
            self.focus_managed_window_or_modal(win_id, serial);
        } else {
            self.sync_pointer_output_focus(pos);
        }
    }

    fn deliver_touch_down_to_target(
        &mut self,
        target: FocusTarget,
        origin: Point<f64, Logical>,
        delivery: TouchDownDelivery,
    ) {
        let receiving_client = delivery
            .record_serial
            .then(|| target.wl_surface().and_then(|s| s.client()).map(|c| c.id()))
            .flatten();
        self.active_touch_points
            .insert(delivery.slot, target.clone());
        self.active_touch_origins.insert(delivery.slot, origin);
        self.active_touch_locations
            .insert(delivery.slot, delivery.pos);
        self.touch_unframed_slots.insert(delivery.slot);
        let touch = self.touch.clone();
        touch.down(
            self,
            Some((target, origin)),
            &TouchDownEventData {
                slot: delivery.slot,
                location: delivery.pos,
                serial: delivery.serial,
                time: delivery.time_msec,
            },
        );
        if let Some(client_id) = receiving_client {
            self.record_input_serial(delivery.serial, client_id, Instant::now());
        }
    }

    fn handle_locked_touch_down(&mut self, mut delivery: TouchDownDelivery) {
        let _ = self.poll_session_lock();
        let raw_under = self
            .touch
            .grab_start_data()
            .map_or_else(|| self.lock_surface_under_point(delivery.pos), |g| g.focus);
        let Some((target @ FocusTarget::LockSurface(_), origin)) = raw_under else {
            return;
        };
        if !self.touch.is_grabbed() && self.keyboard.current_focus().as_ref() != Some(&target) {
            let keyboard = self.keyboard.clone();
            if keyboard.is_grabbed() {
                keyboard.unset_grab(self);
            }
            keyboard.set_focus(self, Some(target.clone()), delivery.serial);
        }
        self.lock_touch_frame_pending = true;
        delivery.record_serial = false;
        self.deliver_touch_down_to_target(target, origin, delivery);
    }

    fn try_handle_overview_hud_touch(
        &mut self,
        pt: smithay::utils::Point<f32, Logical>,
        time_msec: u32,
    ) -> bool {
        match self.overview_filter_bar_hit(pt) {
            super::overview::OverviewFilterBarHit::StashToggle => {
                self.dispatch(Action::OverviewToggleStashFilter);
                return true;
            }
            super::overview::OverviewFilterBarHit::Bar => return true,
            super::overview::OverviewFilterBarHit::None => {}
        }
        match self.overview_launch_failure_hit(pt) {
            super::overview::OverviewTargetStripHit::Retry => {
                self.dispatch(Action::OverviewRetryFailedLaunch);
                self.sync_pointer_focus_if_changed(time_msec);
                true
            }
            super::overview::OverviewTargetStripHit::EditSearch => {
                self.dispatch(Action::OverviewDismissLaunchFailure);
                true
            }
            super::overview::OverviewTargetStripHit::Strip => true,
            super::overview::OverviewTargetStripHit::None => false,
        }
    }

    fn handle_overview_touch_down(&mut self, delivery: TouchDownDelivery) {
        if let Some(grab_data) = self.touch.grab_start_data() {
            if let Some((target @ FocusTarget::ShellPanel(_), origin)) = grab_data.focus {
                self.deliver_touch_down_to_target(target, origin, delivery);
            }
            return;
        }
        let panel_hit = self.shell_panel_under_point_in_layers(
            delivery.pos,
            panel_layer_rank(PanelLayer::Bar),
            panel_layer_rank(PanelLayer::Overlay),
        );
        if let Some((FocusTarget::ShellPanel(panel_surface), origin)) = panel_hit {
            self.focus_on_demand_shell_panel_for_contact(&panel_surface, delivery.serial);
            self.deliver_touch_down_to_target(
                FocusTarget::ShellPanel(panel_surface),
                origin,
                delivery,
            );
            return;
        }
        let pt = (delivery.pos.x as f32, delivery.pos.y as f32).into();
        if self.try_handle_overview_hud_touch(pt, delivery.time_msec)
            || self.overview_empty_state_contains(pt)
        {
            return;
        }
        if let Some(item) = self.overview_item_at(pt.x, pt.y) {
            self.dispatch(Action::OverviewSelectItem(item));
            self.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            });
        } else if self.overview_empty_workspace_hint_contains(pt) {
            return;
        } else {
            self.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
        }
        self.sync_pointer_focus_if_changed(delivery.time_msec);
    }

    /// Delivers a logical `wl_touch` contact-down event at `pos`, enforcing lock-screen isolation,
    /// overview isolation, multi-finger grab attribution, focus updates, slot tracking, and
    /// `xdg_activation_v1` input serial recording strictly for the actual receiving client.
    pub fn handle_touch_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        let delivery = TouchDownDelivery {
            slot,
            pos,
            serial: SERIAL_COUNTER.next_serial(),
            time_msec,
            record_serial: true,
        };
        if self.core.is_locked() {
            self.handle_locked_touch_down(delivery);
            return;
        }
        if self.core.is_overview_active() {
            self.handle_overview_touch_down(delivery);
            return;
        }
        if let Some(grab_data) = self.touch.grab_start_data() {
            if let Some((grab_target, grab_origin)) = grab_data.focus {
                self.deliver_touch_down_to_target(grab_target, grab_origin, delivery);
            }
            return;
        }
        let hit = self.surface_under_point_with_window(pos);
        let hit_wl = hit
            .as_ref()
            .and_then(|(target, _, _)| target.wl_surface().map(std::borrow::Cow::into_owned));
        if self.dismiss_topmost_hdr_popover_if_outside(hit_wl.as_ref()) {
            return;
        }
        let Some((target, origin, hit_window)) = hit else {
            return;
        };
        let hit_ref = (target.clone(), origin, hit_window);
        self.focus_surface_on_direct_contact(pos, Some(&hit_ref), delivery.serial);
        self.deliver_touch_down_to_target(target, origin, delivery);
    }

    /// Delivers a logical `wl_touch` motion event at `pos` for `slot`, enforcing lock-screen
    /// isolation so pre-lock contacts can never leak motion to background windows.
    pub fn handle_touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        time_msec: u32,
    ) {
        self.notify_user_activity(Instant::now());
        let under = if self.core.is_locked() {
            if !matches!(
                self.active_touch_points.get(&slot),
                Some(FocusTarget::LockSurface(_))
            ) {
                return;
            }
            self.lock_touch_frame_pending = true;
            self.lock_surface_under_point(pos)
        } else {
            if !self.active_touch_points.contains_key(&slot) {
                return;
            }
            self.active_touch_locations.insert(slot, pos);
            self.surface_under_point(pos)
        };
        self.touch_unframed_slots.insert(slot);
        let touch = self.touch.clone();
        touch.motion(
            self,
            under,
            &TouchMotionEventData {
                slot,
                location: pos,
                time: time_msec,
            },
        );
    }

    /// Delivers a `wl_touch` contact-up event for `slot`, dropping non-lock-surface slots safely
    /// while locked.
    pub fn handle_touch_up(&mut self, slot: TouchSlot, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        let prev = self.active_touch_points.remove(&slot);
        self.active_touch_origins.remove(&slot);
        let drop_pos = self.active_touch_locations.remove(&slot);
        self.touch_unframed_slots.remove(&slot);
        let Some(prev) = prev else {
            return;
        };
        if self.core.is_locked() {
            if !matches!(prev, FocusTarget::LockSurface(_)) {
                return;
            }
            self.lock_touch_frame_pending = true;
        }
        let was_dnd = self.dnd_active;
        let serial = SERIAL_COUNTER.next_serial();
        let touch = self.touch.clone();
        touch.up(
            self,
            &TouchUpEventData {
                slot,
                serial,
                time: time_msec,
            },
        );
        let dnd_dropped = was_dnd && !self.dnd_active;
        if dnd_dropped && let Some(pos) = drop_pos {
            self.focus_after_dnd_drop(pos, serial);
        }
    }

    /// Cancels active `wl_touch` sessions and clears tracked contact slots.
    pub fn handle_touch_cancel(&mut self, _slot: TouchSlot) {
        self.cancel_active_touches();
    }

    /// Emits `wl_touch::frame` to finalize the current batch of touch events, suppressing frames
    /// while locked unless a lock-surface touch event occurred since lock entry.
    pub fn handle_touch_frame(&mut self) {
        if self.core.is_locked() && !std::mem::take(&mut self.lock_touch_frame_pending) {
            return;
        }
        self.touch_unframed_slots.clear();
        let touch = self.touch.clone();
        touch.frame(self);
    }
}
