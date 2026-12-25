// SPDX-License-Identifier: MIT

//! Pointer motion (relative and absolute), focus-follows-mouse hover policy, pointer focus
//! synchronization, and DnD cancellation on [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, WindowId};
use kylver_luau::FocusPolicy;
use smithay::{
    input::pointer::{MotionEvent, RelativeMotionEvent},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial},
    wayland::{
        compositor::RegionAttributes,
        pointer_constraints::{PointerConstraint, with_pointer_constraint},
        seat::WaylandFocus,
    },
};

use crate::focus::FocusTarget;

use super::KylverState;

enum ActivePointerConstraint {
    Locked,
    Confined(Option<RegionAttributes>),
    None,
}

struct ConfinedMotionTarget<'a> {
    wl: &'a WlSurface,
    bounds: Rectangle<f64, Logical>,
    region: Option<&'a RegionAttributes>,
}

struct UnconstrainedMotionSpec<'a> {
    next: Point<f64, Logical>,
    rel_event: Option<&'a RelativeMotionEvent>,
    time_msec: u32,
    moved: bool,
}

fn is_nonzero_delta(delta: Point<f64, Logical>) -> bool {
    delta.x != 0.0 || delta.y != 0.0
}

fn point_in_confined_region(
    p: Point<f64, Logical>,
    origin: Point<f64, Logical>,
    region: Option<&RegionAttributes>,
    xw_scale: Option<(f64, f64)>,
) -> bool {
    let Some(r) = region else {
        return true;
    };
    let raw_local = p - origin;
    let local = match xw_scale {
        Some((sx, sy)) => Point::<f64, Logical>::from((raw_local.x * sx, raw_local.y * sy)),
        None => raw_local,
    };
    r.contains(local.to_i32_round())
}

impl KylverState {
    /// Returns the active workspace layout's declared [`FocusPolicy`] (`Hover` for tiling layouts,
    /// `Click` for floating layouts).
    #[must_use]
    pub fn active_focus_policy(&self) -> FocusPolicy {
        self.layout_registry
            .focus_policy_for(self.core.active_layout_id())
    }

    fn is_hover_focus_blocked(&self) -> bool {
        self.core.is_overview_active()
            || self.pointer.is_grabbed()
            || self.core.active_grab().is_some()
            || self.shell.exclusive_keyboard_surface().is_some()
    }

    pub(super) fn sync_keyboard_focus_to_focused_window(&mut self, serial: Serial) {
        let expected = self.focused_window_target();
        if self.shell.exclusive_keyboard_surface().is_none()
            && self.keyboard.current_focus() != expected
        {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, expected, serial);
        }
    }

    fn hover_focus_target(&self, win_id: WindowId) -> Option<WindowId> {
        let hoverable = self
            .core
            .window(win_id)
            .is_some_and(|w| w.desired_pose.hover_focusable);
        if !hoverable || self.popup_surface_under_pointer().is_some() {
            return None;
        }
        let target_id = self.topmost_modal_descendant(win_id).unwrap_or(win_id);
        let skip =
            self.core.focused_window() == Some(target_id) || self.core.is_window_stashed(target_id);
        (!skip).then_some(target_id)
    }

    fn maybe_focus_on_hover(
        &mut self,
        under: Option<&FocusTarget>,
        hit_window_id: Option<WindowId>,
        serial: Serial,
    ) {
        let Some(win_id) = hit_window_id else {
            return;
        };
        if self.core.focused_window() == Some(win_id) || self.is_hover_focus_blocked() {
            return;
        }
        if !matches!(under, Some(FocusTarget::Wayland(_) | FocusTarget::X11(_))) {
            return;
        }
        let Some(target_id) = self.hover_focus_target(win_id) else {
            return;
        };
        self.dispatch(Action::FocusWindow { id: target_id });
        self.sync_keyboard_focus_to_focused_window(serial);
    }

    fn query_active_pointer_constraint(&self, wl: &WlSurface) -> ActivePointerConstraint {
        with_pointer_constraint(wl, &self.pointer, |constraint| {
            match constraint.as_deref() {
                Some(PointerConstraint::Locked(_))
                    if constraint.as_ref().is_some_and(|c| c.is_active()) =>
                {
                    ActivePointerConstraint::Locked
                }
                Some(PointerConstraint::Confined(confined))
                    if constraint.as_ref().is_some_and(|c| c.is_active()) =>
                {
                    ActivePointerConstraint::Confined(confined.region().cloned())
                }
                _ => ActivePointerConstraint::None,
            }
        })
    }

    fn resolve_confined_next_point(
        &self,
        target: &ConfinedMotionTarget<'_>,
        delta: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        let bounds = target.bounds;
        let max_x = (bounds.loc.x + bounds.size.w - 1.0).max(bounds.loc.x);
        let max_y = (bounds.loc.y + bounds.size.h - 1.0).max(bounds.loc.y);
        let clamp_to_bounds = |p: Point<f64, Logical>| {
            self.clamp_pointer(
                (
                    p.x.clamp(bounds.loc.x, max_x),
                    p.y.clamp(bounds.loc.y, max_y),
                )
                    .into(),
            )
        };
        let xw_scale = self.xwayland_surface_scale(target.wl);
        let candidates = [
            clamp_to_bounds(self.pointer_location + delta),
            clamp_to_bounds((self.pointer_location.x + delta.x, self.pointer_location.y).into()),
            clamp_to_bounds((self.pointer_location.x, self.pointer_location.y + delta.y).into()),
        ];
        candidates
            .into_iter()
            .find(|&cand| point_in_confined_region(cand, bounds.loc, target.region, xw_scale))
            .unwrap_or(self.pointer_location)
    }

    fn apply_constrained_relative_motion(
        &mut self,
        rel_event: &RelativeMotionEvent,
        serial: Serial,
        time_msec: u32,
    ) -> Option<bool> {
        let focus = self.pointer.current_focus()?;
        let wl = focus.wl_surface().map(std::borrow::Cow::into_owned)?;
        match self.query_active_pointer_constraint(&wl) {
            ActivePointerConstraint::Locked => {
                let origin = self
                    .surface_bounds_for_wl(&wl)
                    .map(|r| r.loc)
                    .unwrap_or_default();
                let pointer = self.pointer.clone();
                pointer.relative_motion(self, Some((focus, origin)), rel_event);
                pointer.frame(self);
                Some(false)
            }
            ActivePointerConstraint::Confined(region) => {
                let bounds = self.surface_bounds_for_wl(&wl)?;
                let target = ConfinedMotionTarget {
                    wl: &wl,
                    bounds,
                    region: region.as_ref(),
                };
                let next = self.resolve_confined_next_point(&target, rel_event.delta);
                self.pointer_location = next;
                self.sync_image_copy_cursors();
                self.last_pointer_surface_local = Some(next - bounds.loc);
                let pointer = self.pointer.clone();
                pointer.motion(
                    self,
                    Some((focus.clone(), bounds.loc)),
                    &MotionEvent {
                        location: next,
                        serial,
                        time: time_msec,
                    },
                );
                pointer.relative_motion(self, Some((focus, bounds.loc)), rel_event);
                pointer.frame(self);
                self.sync_cursor_output_membership();
                Some(true)
            }
            ActivePointerConstraint::None => None,
        }
    }

    fn update_active_grab_pointer(&mut self, next: Point<f64, Logical>) {
        self.pointer_location = next;
        self.sync_image_copy_cursors();
        self.dispatch(Action::UpdateGrab {
            pointer: (next.x as f32, next.y as f32),
        });
        self.sync_all_window_output_memberships();
    }

    fn move_pointer_across_outputs(&mut self, next: Point<f64, Logical>) {
        self.pointer_location = next;
        // Hovering across outputs to reach STOP would revoke the inspected frame before the click.
        #[cfg(debug_assertions)]
        if self.broker_badge.inspection {
            return;
        }
        self.sync_pointer_output_focus(next);
    }

    fn deliver_unconstrained_pointer_motion(&mut self, spec: UnconstrainedMotionSpec<'_>) {
        self.move_pointer_across_outputs(spec.next);
        self.sync_image_copy_cursors();
        let serial = SERIAL_COUNTER.next_serial();
        let under_hit = self.surface_under_pointer_with_window();
        let hit_window_id = under_hit.as_ref().and_then(|(_, _, id)| *id);
        let under = under_hit.map(|(target, origin, _)| (target, origin));
        self.record_pointer_motion_target(under.as_ref(), spec.next);
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location: spec.next,
                serial,
                time: spec.time_msec,
            },
        );
        if let Some(rel) = spec.rel_event {
            pointer.relative_motion(self, under.clone(), rel);
        }
        pointer.frame(self);
        self.sync_cursor_output_membership();

        if !self.core.is_locked()
            && let Some((ref target, origin)) = under
        {
            self.try_activate_pointer_constraint(target, origin);
        }
        if spec.moved {
            self.maybe_focus_on_hover(under.as_ref().map(|(t, _)| t), hit_window_id, serial);
        }
    }

    /// Processes a relative pointer device motion event (`libinput` / hardware mouse) with full
    /// `zwp_relative_pointer_v1` and `zwp_pointer_constraints_v1` (locked / confined) support.
    ///
    /// Returns `true` if the visible cursor position moved on screen.
    pub fn apply_relative_pointer_motion(
        &mut self,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        time_msec: u32,
        utime: u64,
    ) -> bool {
        self.notify_user_activity(Instant::now());
        self.auto_centered_pointer = None;
        if self.core.is_overview_active() {
            let next = self.clamp_pointer(self.pointer_location + delta);
            self.handle_overview_pointer_motion(next, delta, time_msec);
            return true;
        }
        if self.core.active_grab().is_some() {
            let next = self.clamp_pointer(self.pointer_location + delta);
            self.update_active_grab_pointer(next);
            return true;
        }

        let rel_event = RelativeMotionEvent {
            delta,
            delta_unaccel,
            utime,
        };
        if self.has_active_pointer_constraint() {
            let serial = SERIAL_COUNTER.next_serial();
            if let Some(moved) =
                self.apply_constrained_relative_motion(&rel_event, serial, time_msec)
            {
                return moved;
            }
        }

        let next = self.clamp_pointer(self.pointer_location + delta);
        self.deliver_unconstrained_pointer_motion(UnconstrainedMotionSpec {
            next,
            rel_event: Some(&rel_event),
            time_msec,
            moved: is_nonzero_delta(delta),
        });
        true
    }

    /// Applies a clamped pointer position to either an active grab or Wayland client pointer focus.
    pub fn apply_pointer_motion(&mut self, pos: Point<f64, Logical>, time_msec: u32) {
        self.notify_user_activity(Instant::now());
        self.auto_centered_pointer = None;
        let prev = self.pointer_location;
        let pos = self.clamp_pointer(pos);
        let delta = pos - prev;

        if self.core.is_overview_active() {
            self.handle_overview_pointer_motion(pos, delta, time_msec);
            return;
        }
        if self.core.active_grab().is_some() {
            self.update_active_grab_pointer(pos);
            return;
        }
        if self.has_active_pointer_constraint() {
            let utime = u64::from(time_msec) * 1_000;
            let _ = self.apply_relative_pointer_motion(delta, delta, time_msec, utime);
            return;
        }

        let moved = is_nonzero_delta(delta);
        let rel_event = moved.then_some(RelativeMotionEvent {
            delta,
            delta_unaccel: delta,
            utime: u64::from(time_msec) * 1_000,
        });
        self.deliver_unconstrained_pointer_motion(UnconstrainedMotionSpec {
            next: pos,
            rel_event: rel_event.as_ref(),
            time_msec,
            moved,
        });
    }

    /// Returns whether the Wayland seat pointer currently holds an active grab (e.g. a Chromium
    /// `xdg_popup` context menu grab).
    #[must_use]
    pub fn has_popup_grab(&self) -> bool {
        self.pointer.is_grabbed()
    }

    #[inline]
    pub(crate) fn record_pointer_motion_target(
        &mut self,
        under: Option<&(FocusTarget, Point<f64, Logical>)>,
        location: Point<f64, Logical>,
    ) {
        self.last_pointer_surface_local = under.map(|(_, origin)| location - *origin);
    }

    fn pointer_focus_sync_blocked(&self) -> bool {
        self.pointer.is_grabbed()
            || self.dnd_active
            || self.core.active_grab().is_some()
            || self.has_active_pointer_constraint()
    }

    fn pointer_target_unchanged(&self, under: Option<&(FocusTarget, Point<f64, Logical>)>) -> bool {
        let current_focus = self.pointer.current_focus();
        match (current_focus.as_ref(), under) {
            (None, None) => true,
            (Some(cur), Some((next, next_origin))) if cur == next => {
                let next_local = self.pointer_location - *next_origin;
                self.last_pointer_surface_local.is_some_and(|prev| {
                    (prev.x - next_local.x).abs() < 1e-6 && (prev.y - next_local.y).abs() < 1e-6
                })
            }
            _ => false,
        }
    }

    /// Synchronizes pointer focus at the current cursor position if (and only if) the surface
    /// under the pointer or its surface-local coordinates changed since the last pointer update.
    ///
    /// No-ops while a pointer grab (`xdg_popup` / DnD), compositor interactive move/resize grab,
    /// or active pointer lock/confinement is held, and never triggers focus-follows-mouse hover
    /// stealing.
    pub fn sync_pointer_focus_if_changed(&mut self, time_msec: u32) {
        if self.pointer_focus_sync_blocked() {
            return;
        }
        let under = self.surface_under_pointer();
        if self.pointer_target_unchanged(under.as_ref()) {
            if under.is_none() {
                self.last_pointer_surface_local = None;
            }
            return;
        }
        self.record_pointer_motion_target(under.as_ref(), self.pointer_location);
        let constraint_target = under.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
        if !self.dnd_active
            && let Some((ref target, origin)) = constraint_target
        {
            self.try_activate_pointer_constraint(target, origin);
        }
    }

    /// Refreshes pointer focus (or active `DnDGrab` target surface) at the current pointer
    /// coordinates without moving the cursor (used after DnD drops and cross-workspace drags).
    ///
    /// No-ops while an active pointer lock or confinement is held so unrelated panel/output
    /// refreshes never emit `wl_pointer.motion` or steal focus from the constrained surface.
    pub fn refresh_pointer_focus(&mut self, time_msec: u32) {
        if self.has_active_pointer_constraint() {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let under = self.surface_under_pointer();
        if !self.pointer.is_grabbed() {
            self.record_pointer_motion_target(under.as_ref(), self.pointer_location);
        }
        let constraint_target = under.clone();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
        if !self.dnd_active
            && let Some((ref target, origin)) = constraint_target
        {
            self.try_activate_pointer_constraint(target, origin);
        }
    }

    /// Cancels an active client-initiated drag-and-drop session (e.g. when pressing `Escape`),
    /// sending `wl_data_source::cancelled` and restoring pointer focus cleanly.
    pub fn cancel_dnd(&mut self, serial: Serial, time_msec: u32) {
        if !self.dnd_active {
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
                time: time_msec,
            },
        );
        pointer.unset_grab(self, serial, time_msec);
        pointer.frame(self);
        self.dnd_active = false;
        self.dnd_icon = None;
        self.refresh_pointer_focus(time_msec);
        self.needs_redraw = true;
    }
}
