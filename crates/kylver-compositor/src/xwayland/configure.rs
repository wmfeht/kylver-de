// SPDX-License-Identifier: MIT

//! Convert X11 configure requests into compositor geometry and acknowledge the result.

use kylver_core::{Action, OutputId, Rect, WindowId};
use smithay::{
    utils::{Logical, Rectangle},
    xwayland::X11Surface,
};

use crate::state::KylverState;

type Geometry = Rectangle<i32, Logical>;

fn requested_geometry(
    current: Geometry,
    (x, y): (Option<i32>, Option<i32>),
    (w, h): (Option<u32>, Option<u32>),
) -> Geometry {
    let req_x = x.unwrap_or(current.loc.x);
    let req_y = y.unwrap_or(current.loc.y);
    let req_w = w
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(current.size.w)
        .max(1);
    let req_h = h
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(current.size.h)
        .max(1);
    Rectangle::new((req_x, req_y).into(), (req_w, req_h).into())
}

impl KylverState {
    pub(super) fn configure_x11_window(
        &mut self,
        window: &X11Surface,
        position: (Option<i32>, Option<i32>),
        size: (Option<u32>, Option<u32>),
    ) {
        let req_raw = requested_geometry(window.geometry(), position, size);
        if window.is_override_redirect() {
            let _ = window.configure(req_raw);
            self.update_popup_outputs(window, req_raw);
        } else if let Some(&win_id) = self.x11_to_window.get(&window.window_id()) {
            self.configure_managed_x11(window, win_id, req_raw);
        } else {
            let _ = window.configure(req_raw);
        }
        self.needs_redraw = true;
    }

    pub(super) fn update_popup_outputs(&mut self, window: &X11Surface, geometry: Geometry) {
        self.bump_structure();
        if let Some(wl) = window.wl_surface() {
            let bounds = self.x11_rect_to_logical(geometry, None);
            self.update_surface_outputs(&wl, bounds);
        }
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
    }

    fn configure_managed_x11(&mut self, window: &X11Surface, win_id: WindowId, req_raw: Geometry) {
        let preferred_output = self.core.output_for_window(win_id);
        let allow_client_rect =
            self.core.is_floating_layout() || self.core.window(win_id).is_some_and(|w| w.floating);
        if allow_client_rect {
            let rect = self.apply_floating_request(win_id, req_raw, preferred_output);
            let _ = window.configure(rect);
        } else if let Some(pose) = self.core.window(win_id).map(|w| w.desired_pose.clone()) {
            // Keep compositor's authoritative tiled content geometry so menus align properly.
            let rect = self.x11_content_geometry(win_id, pose.rect, preferred_output);
            let _ = window.configure(rect);
        }
    }

    fn apply_floating_request(
        &mut self,
        win_id: WindowId,
        req_raw: Geometry,
        preferred_output: Option<OutputId>,
    ) -> Geometry {
        let req_logical = self.x11_rect_to_logical(req_raw, preferred_output);
        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let usable = self.usable_rect_for_window(win_id);
        let max_w = usable.width.max(1.0);
        let max_h = usable.height.max(1.0);
        let outer_w = (req_logical.width + insets.left + insets.right).min(max_w);
        let outer_h = (req_logical.height + insets.top + insets.bottom).min(max_h);
        let outer_x = (req_logical.x - insets.left)
            .clamp(usable.x, (usable.x + max_w - outer_w).max(usable.x));
        let outer_y = (req_logical.y - insets.top)
            .clamp(usable.y, (usable.y + max_h - outer_h).max(usable.y));
        let outer_rect = Rect::new(outer_x, outer_y, outer_w, outer_h);
        self.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: outer_rect,
        });
        let content_rect = insets.content_rect(outer_rect);
        let content_w = (content_rect.width.round() as i32).max(1);
        let content_h = (content_rect.height.round() as i32).max(1);
        self.dispatch(Action::WindowCommittedSize {
            id: win_id,
            size: kylver_core::Size::new(content_w, content_h),
        });
        self.logical_rect_to_x11(
            content_rect,
            self.core.output_for_window(win_id).or(preferred_output),
        )
    }

    pub(super) fn x11_content_geometry(
        &self,
        win_id: WindowId,
        outer: Rect,
        preferred_output: Option<OutputId>,
    ) -> Geometry {
        let insets = crate::ssd_input::desired_window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        self.logical_rect_to_x11(insets.content_rect(outer), preferred_output)
    }
}
