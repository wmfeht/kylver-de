// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{Action, CloseOverviewMode, Rect, WindowId};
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

use crate::focus::FocusTarget;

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

    pub(super) fn focus_surface_on_direct_contact(
        &mut self,
        pos: Point<f64, Logical>,
        hit: Option<&(FocusTarget, Point<f64, Logical>, Option<WindowId>)>,
        serial: Serial,
    ) {
        self.sync_pointer_output_focus(pos);
        match hit {
            Some((FocusTarget::ShellPanel(panel_surface), _, None)) => {
                self.focus_on_demand_panel_if_applicable(panel_surface, serial);
            }
            Some((FocusTarget::LayerSurface(layer_surface), _, None)) => {
                self.handle_layer_surface_direct_contact(layer_surface, serial);
            }
            Some((FocusTarget::Wayland(surface), _, None))
                if self.is_layer_rooted_wayland_surface(surface) =>
            {
                self.handle_layer_surface_direct_contact(surface, serial);
            }
            Some((_, _, Some(win_id))) => {
                self.focus_managed_window_or_modal(*win_id, serial);
            }
            None => {
                self.release_on_demand_overlay_focus_to_window(serial);
            }
            _ => {}
        }
    }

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
            match grab_data.focus {
                Some((
                    target @ (FocusTarget::ShellPanel(_) | FocusTarget::LayerSurface(_)),
                    origin,
                )) => {
                    self.deliver_touch_down_to_target(target, origin, delivery);
                }
                Some((target @ FocusTarget::Wayland(_), origin)) if matches!(&target, FocusTarget::Wayland(surf) if self.is_layer_rooted_wayland_surface(surf)) =>
                {
                    self.deliver_touch_down_to_target(target, origin, delivery);
                }
                _ => {}
            }
            return;
        }
        if let Some((target, origin)) = self.overview_chrome_under_point(delivery.pos) {
            self.handle_overview_chrome_contact(&target, delivery.serial);
            self.deliver_touch_down_to_target(target, origin, delivery);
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
            self.release_on_demand_overlay_focus_to_window(delivery.serial);
            return;
        };
        let hit_ref = (target.clone(), origin, hit_window);
        self.focus_surface_on_direct_contact(pos, Some(&hit_ref), delivery.serial);
        self.deliver_touch_down_to_target(target, origin, delivery);
    }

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
            let is_touch_drag =
                self.dnd_active && self.toplevel_drag.is_active_touch_drag_slot(slot);
            if is_touch_drag {
                self.position_active_dragged_toplevel_at(pos);
            }
            let excluded = is_touch_drag
                .then(|| self.toplevel_drag.active_dragged_window_id())
                .flatten();
            self.surface_under_point_excluding_window(pos, excluded)
                .map(|(target, origin, _)| (target, origin))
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
        if self.toplevel_drag.has_pending_finalize() {
            self.flush_pending_toplevel_drag_finalize();
        }
    }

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
        if dnd_dropped {
            self.flush_pending_toplevel_drag_finalize();
            if let Some(pos) = drop_pos {
                self.focus_after_dnd_drop(pos, serial);
            }
        }
    }

    pub fn handle_touch_cancel(&mut self, _slot: TouchSlot) {
        self.cancel_active_touches();
    }

    pub fn handle_touch_frame(&mut self) {
        if self.core.is_locked() && !std::mem::take(&mut self.lock_touch_frame_pending) {
            return;
        }
        self.touch_unframed_slots.clear();
        let touch = self.touch.clone();
        touch.frame(self);
    }
}
