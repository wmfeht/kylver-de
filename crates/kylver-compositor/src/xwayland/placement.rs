// SPDX-License-Identifier: MIT

//! Initial floating size, position and maximization policy for a newly mapped X11 window.

use kylver_core::{Action, OutputId, Rect, WindowId};
use smithay::{
    utils::{Logical, Rectangle},
    xwayland::{X11Surface, xwm::WmWindowType},
};

use super::output_space::rounded_rect;
use crate::state::KylverState;

type Geometry = Rectangle<i32, Logical>;

/// Adding a floating dialog can temporarily unmaximize windows on its workspace.
pub(super) struct FloatingPlacement {
    initial_geo: Geometry,
    transient_parent: Option<WindowId>,
    workspace: u32,
    maximized: Vec<WindowId>,
    last_focus: Option<WindowId>,
}

impl KylverState {
    pub(super) fn initial_x11_geometry(
        &self,
        initial_raw_geo: Geometry,
        predicted_output: Option<OutputId>,
    ) -> Geometry {
        if !self.xwayland_uses_per_output_native_space() {
            return initial_raw_geo;
        }
        if initial_raw_geo.loc.x == 0 && initial_raw_geo.loc.y == 0 {
            let size = self.xwayland_output_space.logical_size(
                (initial_raw_geo.size.w, initial_raw_geo.size.h),
                predicted_output,
                false,
            );
            return Rectangle::new((0, 0).into(), size.into());
        }
        rounded_rect(self.x11_rect_to_logical(initial_raw_geo, predicted_output))
    }

    pub(super) fn plan_x11_placement(
        &self,
        initial_geo: Geometry,
        auto_float: bool,
        transient: Option<(WindowId, u32)>,
    ) -> Option<FloatingPlacement> {
        let target_workspace = transient.map(|(_, workspace)| workspace);
        let is_target_floating_layout = target_workspace.map_or_else(
            || self.core.is_floating_layout(),
            |ws| self.core.is_workspace_floating_layout(ws),
        );
        let honor_floating_size = auto_float
            || (is_target_floating_layout
                && initial_geo.size.w >= 160
                && initial_geo.size.h >= 120);
        let effective_ws = target_workspace.unwrap_or_else(|| self.core.active_workspace());
        if !honor_floating_size {
            return None;
        }
        let (maximized, last_focus) = self.snapshot_maximized(effective_ws);
        Some(FloatingPlacement {
            initial_geo,
            transient_parent: transient.map(|(parent, _)| parent),
            workspace: effective_ws,
            maximized,
            last_focus,
        })
    }

    fn snapshot_maximized(&self, workspace: u32) -> (Vec<WindowId>, Option<WindowId>) {
        if workspace != self.core.active_workspace() {
            return (Vec::new(), None);
        }
        let maximized = self
            .core
            .window_order()
            .iter()
            .copied()
            .filter(|&id| {
                self.core
                    .window(id)
                    .is_some_and(|w| w.workspace == workspace && w.maximized)
            })
            .collect();
        (maximized, self.core.last_maximized_focus(workspace))
    }

    pub(super) fn place_floating_x11(
        &mut self,
        id: WindowId,
        mut plan: FloatingPlacement,
        was_focused: bool,
    ) {
        let restored = self.restore_x11_maximized(id, &mut plan);
        let rect = self.initial_floating_x11_rect(id, &plan);
        self.dispatch(Action::SetFloatingRect { id, rect });
        if restored && was_focused {
            self.restore_x11_focus(id, plan.workspace);
        }
    }

    fn restore_x11_focus(&mut self, id: WindowId, workspace: u32) {
        if self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        if self.core.is_workspace_visible(workspace) {
            self.dispatch(Action::FocusWindow { id });
        }
    }

    fn restore_x11_maximized(&mut self, id: WindowId, plan: &mut FloatingPlacement) -> bool {
        plan.maximized.retain(|&wid| {
            wid != id
                && self
                    .core
                    .window(wid)
                    .is_some_and(|w| w.workspace == plan.workspace && !w.maximized)
        });
        // Restore the previously focused maximized window last.
        let last = plan.last_focus.filter(|id| plan.maximized.contains(id));
        let others = plan
            .maximized
            .iter()
            .copied()
            .filter(|&id| Some(id) != last);
        for id in others.chain(last) {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
        }
        !plan.maximized.is_empty()
    }

    fn initial_floating_x11_rect(&self, id: WindowId, plan: &FloatingPlacement) -> Rect {
        let initial_geo = plan.initial_geo;
        let transient_parent = plan.transient_parent;
        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let usable = self.usable_rect_for_window(id);
        let usable_x = usable.x.round() as i32;
        let usable_y = usable.y.round() as i32;
        let max_w = (usable.width.round() as i32).max(200);
        let max_h = (usable.height.round() as i32).max(120);
        let extra_w = (insets.left + insets.right).round() as i32;
        let extra_h = (insets.top + insets.bottom).round() as i32;
        let w = initial_geo
            .size
            .w
            .max(200)
            .saturating_add(extra_w)
            .min(max_w);
        let h = initial_geo
            .size
            .h
            .max(120)
            .saturating_add(extra_h)
            .min(max_h);
        let anchor_rect = transient_parent
            .and_then(|pid| self.core.window(pid).map(|pw| pw.desired_pose.rect))
            .filter(|r| r.width >= 1.0 && r.height >= 1.0)
            .unwrap_or(usable);
        let desired_x = initial_geo.loc.x - insets.left.round() as i32;
        let desired_y = initial_geo.loc.y - insets.top.round() as i32;
        let max_x = (usable_x + max_w - w).max(usable_x);
        let max_y = (usable_y + max_h - h).max(usable_y);
        // A left-edge x coordinate is treated as unspecified; the top-edge y is valid.
        let x = position_or_center(
            (initial_geo.loc.x > usable_x).then_some(desired_x),
            usable_x..=max_x,
            (anchor_rect.x, anchor_rect.width),
            w,
        );
        let y = position_or_center(
            (initial_geo.loc.y >= usable_y).then_some(desired_y),
            usable_y..=max_y,
            (anchor_rect.y, anchor_rect.height),
            h,
        );
        Rect::new(x as f32, y as f32, w as f32, h as f32)
    }
}

fn position_or_center(
    requested: Option<i32>,
    bounds: std::ops::RangeInclusive<i32>,
    (origin, extent): (f32, f32),
    size: i32,
) -> i32 {
    requested.filter(|v| bounds.contains(v)).unwrap_or_else(|| {
        let centered = (origin + (extent - size as f32) * 0.5).round() as i32;
        centered.clamp(*bounds.start(), *bounds.end())
    })
}

/// Returns `true` for secondary X11 dialogs, splashes, utilities, or fixed-size windows (such as
/// Steam's updater/sign-in/notification dialogs) that should float at their requested size instead
/// of being stretched into a full tiled slot.
#[must_use]
pub fn should_auto_float_x11(window: &X11Surface) -> bool {
    if window.is_popup() {
        return true;
    }
    if matches!(
        window.window_type(),
        Some(
            WmWindowType::Dialog
                | WmWindowType::Splash
                | WmWindowType::Utility
                | WmWindowType::Notification
                | WmWindowType::Toolbar
                | WmWindowType::Menu
                | WmWindowType::PopupMenu
                | WmWindowType::DropdownMenu
                | WmWindowType::Tooltip
        )
    ) {
        return true;
    }
    let Some(hints) = window.size_hints() else {
        return false;
    };
    let (Some(min), Some(max)) = (hints.min_size, hints.max_size) else {
        return false;
    };
    min.0 > 0 && min.1 > 0 && min == max
}
