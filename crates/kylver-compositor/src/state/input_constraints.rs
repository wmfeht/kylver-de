// SPDX-License-Identifier: MIT

use kylver_core::{Rect, Size, WindowId};
use smithay::{
    input::pointer::{MotionEvent, PointerHandle},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        pointer_constraints::{
            PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
        },
        seat::WaylandFocus,
    },
};

use crate::{focus::FocusTarget, xwayland::ManagedWindow};

use super::{
    ContentResizeAnchor, KylverState, compute_resize_anchor_offset, effective_window_geometry,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct SurfaceBounds {
    pub(crate) origin: Point<f64, Logical>,
    pub(crate) content: Rectangle<f64, Logical>,
}

impl SurfaceBounds {
    fn from_rect(content: Rectangle<f64, Logical>) -> Self {
        Self {
            origin: content.loc,
            content,
        }
    }

    pub(crate) fn clamp_point(self, p: Point<f64, Logical>) -> Point<f64, Logical> {
        let max_x = (self.content.loc.x + self.content.size.w - 1.0).max(self.content.loc.x);
        let max_y = (self.content.loc.y + self.content.size.h - 1.0).max(self.content.loc.y);
        (
            p.x.clamp(self.content.loc.x, max_x),
            p.y.clamp(self.content.loc.y, max_y),
        )
            .into()
    }
}

fn is_finite_point(pt: Point<f64, Logical>) -> bool {
    pt.x.is_finite() && pt.y.is_finite()
}

fn pointer_focus_matches_surface(
    pointer: &PointerHandle<KylverState>,
    surface: &WlSurface,
) -> bool {
    pointer
        .current_focus()
        .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
        .is_some_and(|wl| wl == *surface)
}

impl KylverState {
    #[must_use]
    pub fn clamp_pointer(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        if self.outputs.independent_output_count() > 0 {
            return self
                .outputs
                .clamp_pointer_to_outputs(pos, self.pointer_location);
        }
        let out_size = self.core.output_size();
        let max_x = f64::from((out_size.width - 1).max(0));
        let max_y = f64::from((out_size.height - 1).max(0));
        (pos.x.clamp(0.0, max_x), pos.y.clamp(0.0, max_y)).into()
    }

    #[must_use]
    pub fn is_pointer_locked(&self) -> bool {
        let Some(focus) = self.pointer.current_focus() else {
            return false;
        };
        let Some(wl) = focus.wl_surface() else {
            return false;
        };
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            matches!(
                constraint.as_deref(),
                Some(PointerConstraint::Locked(_)) if constraint.as_ref().is_some_and(|c| c.is_active())
            )
        })
    }

    #[must_use]
    pub fn has_active_pointer_constraint(&self) -> bool {
        let Some(focus) = self.pointer.current_focus() else {
            return false;
        };
        let Some(wl) = focus.wl_surface() else {
            return false;
        };
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active())
        })
    }

    pub fn deactivate_pointer_constraint(&mut self) {
        let Some(focus) = self.pointer.current_focus() else {
            return;
        };
        let Some(wl) = focus.wl_surface() else {
            return;
        };
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            if let Some(c) = constraint
                && c.is_active()
            {
                c.deactivate();
            }
        });
    }

    #[must_use]
    pub fn content_resize_anchor(&self, win_id: WindowId) -> ContentResizeAnchor {
        if let Some(kylver_core::ActiveGrab::Resize { window, edges, .. }) = self.core.active_grab()
            && *window == win_id
        {
            return ContentResizeAnchor::from_edges(*edges);
        }
        self.pending_resize_anchors
            .get(&win_id)
            .map_or(ContentResizeAnchor::default(), |entry| entry.anchor)
    }

    #[must_use]
    pub fn resize_anchor_offset_for_window(
        &self,
        win_id: WindowId,
        content_rect: Rect,
    ) -> (f32, f32) {
        let anchor = self.content_resize_anchor(win_id);
        if !anchor.is_anchored() {
            return (0.0, 0.0);
        }
        let committed = self
            .core
            .window(win_id)
            .map_or(Size::new(0, 0), |w| w.committed_size);
        compute_resize_anchor_offset(content_rect, committed, anchor)
    }

    fn window_surface_bounds(
        &self,
        win_id: WindowId,
        surface: &WlSurface,
    ) -> Option<SurfaceBounds> {
        let win = self.core.window(win_id)?;
        let pose = self
            .visual_pose(win_id)
            .unwrap_or_else(|| win.desired_pose.clone());
        let raw_vis_w = f64::from(pose.rect.width * pose.scale);
        let raw_vis_h = f64::from(pose.rect.height * pose.scale);
        let vis_x = f64::from(pose.rect.x)
            + (f64::from(pose.rect.width) - raw_vis_w) * f64::from(pose.anchor.x);
        let vis_y = f64::from(pose.rect.y)
            + (f64::from(pose.rect.height) - raw_vis_h) * f64::from(pose.anchor.y);
        let is_wayland = self
            .windows
            .get(&win_id)
            .and_then(ManagedWindow::as_wayland)
            .is_some();
        let eff_geo = is_wayland
            .then(|| effective_window_geometry(surface, None))
            .flatten();
        let geo_offset = eff_geo.map(|geo| geo.loc).unwrap_or_default();
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        let (anchor_dx, anchor_dy) = self.resize_anchor_offset_for_window(win_id, content_rect);
        let pose_scale = f64::from(pose.scale.clamp(0.05, 8.0));
        let content_x = vis_x + f64::from(insets.left + anchor_dx) * pose_scale;
        let content_y = vis_y + f64::from(insets.top + anchor_dy) * pose_scale;
        let (content_w_base, content_h_base) = match eff_geo {
            Some(geo) => (
                f64::from((content_rect.width.round() as i32).min(geo.size.w)),
                f64::from((content_rect.height.round() as i32).min(geo.size.h)),
            ),
            None => (
                f64::from(content_rect.width),
                f64::from(content_rect.height),
            ),
        };
        let content_w = (content_w_base * pose_scale).max(1.0);
        let content_h = (content_h_base * pose_scale).max(1.0);
        let content_origin_x = content_x.round() as i32;
        let content_origin_y = content_y.round() as i32;
        let geo_dx = (f64::from(geo_offset.x) * pose_scale).round() as i32;
        let geo_dy = (f64::from(geo_offset.y) * pose_scale).round() as i32;
        Some(SurfaceBounds {
            origin: (
                f64::from(content_origin_x - geo_dx),
                f64::from(content_origin_y - geo_dy),
            )
                .into(),
            content: Rectangle::new(
                (f64::from(content_origin_x), f64::from(content_origin_y)).into(),
                (content_w, content_h).into(),
            ),
        })
    }

    pub(crate) fn surface_bounds_for_wl(&self, surface: &WlSurface) -> Option<SurfaceBounds> {
        if let Some(&win_id) = self.surface_to_window.get(&surface.id()) {
            return self.window_surface_bounds(win_id, surface);
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            let geo = self.x11_surface_logical_rect(or_win);
            return Some(SurfaceBounds::from_rect(Rectangle::new(
                (f64::from(geo.x), f64::from(geo.y)).into(),
                (
                    f64::from(geo.width.max(1.0)),
                    f64::from(geo.height.max(1.0)),
                )
                    .into(),
            )));
        }
        if let Some(record) = self.layer_shell.record_for_surface(&surface.id()) {
            let (out_x, out_y) = self
                .core
                .output(record.output_id)
                .map_or((0.0, 0.0), |out| {
                    (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y))
                });
            return Some(SurfaceBounds::from_rect(Rectangle::new(
                (
                    out_x + f64::from(record.geometry.x),
                    out_y + f64::from(record.geometry.y),
                )
                    .into(),
                (
                    f64::from(record.geometry.width.max(1)),
                    f64::from(record.geometry.height.max(1)),
                )
                    .into(),
            )));
        }
        let panel = self.shell.panel_for_surface(surface)?;
        let (out_x, out_y) = self.panel_output(panel).map_or((0.0, 0.0), |out| {
            (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y))
        });
        Some(SurfaceBounds::from_rect(Rectangle::new(
            (
                out_x + f64::from(panel.geometry.x),
                out_y + f64::from(panel.geometry.y),
            )
                .into(),
            (
                f64::from(panel.geometry.width.max(1)),
                f64::from(panel.geometry.height.max(1)),
            )
                .into(),
        )))
    }

    fn activate_surface_constraint_at_local(
        &self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        raw_local: Point<f64, Logical>,
    ) {
        let local = if let Some((sx, sy)) = self.xwayland_surface_scale(surface) {
            Point::<f64, Logical>::from((raw_local.x * sx, raw_local.y * sy))
        } else {
            raw_local
        };
        with_pointer_constraint(surface, pointer, |constraint| {
            let Some(c) = constraint else {
                return;
            };
            if c.is_active() {
                return;
            }
            if c.region()
                .is_none_or(|region| region.contains(local.to_i32_round()))
            {
                c.activate();
            }
        });
    }

    fn activate_surface_constraint_at_origin(
        &self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        origin: Point<f64, Logical>,
    ) {
        self.activate_surface_constraint_at_local(surface, pointer, self.pointer_location - origin);
    }

    fn exclusive_allows_surface(&self, surface: Option<&WlSurface>) -> bool {
        let Some(exclusive) = self.exclusive_keyboard_target() else {
            return true;
        };
        let Some(surface) = surface else {
            return false;
        };
        let Some(exclusive_wl) = exclusive.wl_surface() else {
            return false;
        };
        let root_id = self
            .resolve_surface_root(surface)
            .map_or_else(|| surface.id(), |root| root.id());
        exclusive_wl.id() == root_id
    }

    #[must_use]
    pub(super) fn can_activate_pointer_constraint_for(&self, surface: Option<&WlSurface>) -> bool {
        !self.core.is_locked()
            && !self.core.is_overview_active()
            && self.exclusive_allows_surface(surface)
            && !self.pointer.is_grabbed()
            && self.core.active_grab().is_none()
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn can_activate_pointer_constraint(&self) -> bool {
        self.can_activate_pointer_constraint_for(None)
    }

    pub(crate) fn try_activate_pointer_constraint(
        &self,
        target: &FocusTarget,
        origin: Point<f64, Logical>,
    ) {
        let Some(wl) = target.wl_surface() else {
            return;
        };
        if !self.can_activate_pointer_constraint_for(Some(wl.as_ref())) {
            return;
        }
        self.activate_surface_constraint_at_origin(&wl, &self.pointer, origin);
    }

    fn enter_pointer_for_new_constraint(&mut self, surface: &WlSurface) {
        if self.has_active_pointer_constraint() {
            return;
        }
        let Some((target, origin)) = self.surface_under_pointer() else {
            return;
        };
        if !target.wl_surface().is_some_and(|wl| wl.as_ref() == surface) {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.last_pointer_surface_local = Some(self.pointer_location - origin);
        let ptr = self.pointer.clone();
        ptr.motion(
            self,
            Some((target, origin)),
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: self.elapsed_ms(),
            },
        );
        ptr.frame(self);
    }
    fn apply_locked_cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let Some(bounds) = self.surface_bounds_for_wl(surface) else {
            return;
        };
        let logical_hint = if let Some((sx, sy)) = self.xwayland_surface_scale(surface) {
            Point::<f64, Logical>::from((location.x / sx, location.y / sy))
        } else {
            location
        };
        let next = self.clamp_pointer(bounds.clamp_point(bounds.origin + logical_hint));
        self.auto_centered_pointer = None;
        self.pointer_location = next;
        pointer.set_location(next);
        self.sync_cursor_output_membership();
        self.sync_image_copy_cursors();
        self.needs_redraw = true;
    }
}

impl PointerConstraintsHandler for KylverState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if !self.can_activate_pointer_constraint_for(Some(surface)) {
            return;
        }
        if !pointer_focus_matches_surface(pointer, surface) {
            self.enter_pointer_for_new_constraint(surface);
        }
        if !pointer_focus_matches_surface(pointer, surface) {
            return;
        }
        let local = self
            .transformed_surface_local_for_target(
                &FocusTarget::Wayland(surface.clone()),
                self.pointer_location,
            )
            .unwrap_or_else(|| {
                let origin = self
                    .surface_bounds_for_wl(surface)
                    .map(|b| b.origin)
                    .unwrap_or_default();
                self.pointer_location - origin
            });
        self.activate_surface_constraint_at_local(surface, pointer, local);
        self.needs_redraw = true;
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if self.core.is_locked() || !is_finite_point(location) {
            return;
        }
        if !pointer_focus_matches_surface(pointer, surface) {
            return;
        }
        let active_lock = with_pointer_constraint(surface, pointer, |constraint| {
            matches!(
                constraint.as_deref(),
                Some(PointerConstraint::Locked(_))
                    if constraint.as_ref().is_some_and(|c| c.is_active())
            )
        });
        if active_lock {
            self.apply_locked_cursor_position_hint(surface, pointer, location);
        }
    }
}
