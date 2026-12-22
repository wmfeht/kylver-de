// SPDX-License-Identifier: MIT

//! Surface hit testing (lock surfaces, shell panels, override-redirect X11 windows, Wayland
//! `xdg_popup`s, managed windows + subsurfaces) and popup unconstraining on [`KylverState`].

use kylver_core::{Rect, WindowId, WindowPose};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use smithay::{
    desktop::{
        PopupKind, PopupManager, WindowSurfaceType, find_popup_root_surface,
        utils::under_from_surface_tree,
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle},
    wayland::{
        compositor::{SubsurfaceCachedState, get_parent, with_states},
        shell::xdg::{PopupSurface, PositionerState},
    },
};

use crate::{focus::FocusTarget, shell_protocol::panel_layer_rank, xwayland::ManagedWindow};

use super::{KylverState, window_geometry_offset};

struct HitWindowCandidate {
    effective_z: i32,
    win_id: WindowId,
    pose_x: f32,
    pose_y: f32,
    pose_rect: Rect,
    local_x: f64,
    local_y: f64,
    is_transformed: bool,
}

fn is_identity_pose_transform(scale: f32, rotation: f32) -> bool {
    (scale - 1.0).abs() <= 1e-4 && rotation.abs() <= 1e-4
}

fn has_hittable_extent(pose: &WindowPose) -> bool {
    pose.scale > f32::EPSILON && pose.rect.width > 0.0 && pose.rect.height > 0.0
}

fn inverse_pose_local_point_unbounded(
    pose: &WindowPose,
    offset_x: f32,
    offset_y: f32,
    pos: Point<f64, Logical>,
) -> Option<(f64, f64)> {
    let inputs = [
        pos.x,
        pos.y,
        f64::from(pose.scale),
        f64::from(pose.rotation),
        f64::from(pose.rect.x),
        f64::from(pose.rect.y),
        f64::from(offset_x),
        f64::from(offset_y),
        f64::from(pose.rect.width),
        f64::from(pose.rect.height),
        f64::from(pose.anchor.x),
        f64::from(pose.anchor.y),
    ];
    if !inputs.into_iter().all(f64::is_finite) {
        return None;
    }
    if !has_hittable_extent(pose) {
        return None;
    }
    let width = f64::from(pose.rect.width);
    let height = f64::from(pose.rect.height);
    let anchor_local_x = width * f64::from(pose.anchor.x);
    let anchor_local_y = height * f64::from(pose.anchor.y);
    let origin_x = f64::from(pose.rect.x) + f64::from(offset_x) + anchor_local_x;
    let origin_y = f64::from(pose.rect.y) + f64::from(offset_y) + anchor_local_y;

    let dx = pos.x - origin_x;
    let dy = pos.y - origin_y;

    let (sin_r, cos_r) = (-f64::from(pose.rotation)).sin_cos();
    let unrotated_x = dx * cos_r - dy * sin_r;
    let unrotated_y = dx * sin_r + dy * cos_r;

    let scale = f64::from(pose.scale);
    Some((
        unrotated_x / scale + anchor_local_x,
        unrotated_y / scale + anchor_local_y,
    ))
}

fn inverse_pose_local_point(
    pose: &WindowPose,
    offset_x: f32,
    offset_y: f32,
    pos: Point<f64, Logical>,
) -> Option<(f64, f64)> {
    let (local_x, local_y) = inverse_pose_local_point_unbounded(pose, offset_x, offset_y, pos)?;
    let in_x = (0.0..f64::from(pose.rect.width)).contains(&local_x);
    let in_y = (0.0..f64::from(pose.rect.height)).contains(&local_y);
    (in_x && in_y).then_some((local_x, local_y))
}

fn subsurface_root_and_offset(surface: &WlSurface) -> Option<(WlSurface, Point<i32, Logical>)> {
    let mut cur = surface.clone();
    let mut offset: Point<i32, Logical> = (0, 0).into();
    for _ in 0..KylverState::MAX_SURFACE_PARENT_DEPTH {
        let Some(parent) = get_parent(&cur) else {
            return Some((cur, offset));
        };
        let loc = with_states(&cur, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        offset.x += loc.x;
        offset.y += loc.y;
        cur = parent;
    }
    None
}

fn point_in_logical_rect(pos: Point<f64, Logical>, rect: Rect) -> bool {
    let in_x = pos.x >= f64::from(rect.x) && pos.x < f64::from(rect.x + rect.width);
    let in_y = pos.y >= f64::from(rect.y) && pos.y < f64::from(rect.y + rect.height);
    in_x && in_y
}

fn is_pose_opaque_and_shown(pose: &WindowPose, desired_opacity: f32) -> bool {
    if pose.hidden {
        return false;
    }
    pose.opacity > 0.01 || desired_opacity > 0.01
}

impl KylverState {
    pub(crate) fn transformed_surface_local_for_target(
        &self,
        target: &FocusTarget,
        pos: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        let wl = match target {
            FocusTarget::Wayland(s) => s.clone(),
            FocusTarget::X11(x) => x.wl_surface()?,
            FocusTarget::ShellPanel(_) | FocusTarget::LockSurface(_) => return None,
        };
        let (root, sub_offset) = subsurface_root_and_offset(&wl)?;
        let &win_id = self.surface_to_window.get(&root.id())?;
        let win = self.core.window(win_id)?;
        let (pose, offset_x, offset_y) =
            self.active_window_visual_pose_ref(win, self.reconciler.is_workspace_sliding())?;
        if is_identity_pose_transform(pose.scale, pose.rotation) {
            return None;
        }
        let local = inverse_pose_local_point_unbounded(pose, offset_x, offset_y, pos)?;
        let root_local = self.root_surface_local(win_id, pose.rect, local)?;
        Some(
            (
                root_local.x - f64::from(sub_offset.x),
                root_local.y - f64::from(sub_offset.y),
            )
                .into(),
        )
    }

    fn root_surface_local(
        &self,
        win_id: WindowId,
        pose_rect: Rect,
        (local_x, local_y): (f64, f64),
    ) -> Option<Point<f64, Logical>> {
        let window = self.windows.get(&win_id)?;
        let wl_surface = window.wl_surface()?;
        let geo_offset = if window.as_wayland().is_some() {
            window_geometry_offset(&wl_surface)
        } else {
            (0, 0).into()
        };
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose_rect);
        let (anchor_dx, anchor_dy) = self.resize_anchor_offset_for_window(win_id, content_rect);
        Some(
            (
                local_x - f64::from(insets.left + anchor_dx) + f64::from(geo_offset.x),
                local_y - f64::from(insets.top + anchor_dy) + f64::from(geo_offset.y),
            )
                .into(),
        )
    }

    pub(super) fn active_window_visual_pose_ref<'a>(
        &'a self,
        w: &'a kylver_core::WindowState,
        sliding: bool,
    ) -> Option<(&'a WindowPose, f32, f32)> {
        if let Some(visual) = self.reconciler.visual_pose_ref(w.id) {
            Some(visual)
        } else if self.core.is_overview_active() {
            let (sx, sy) = self.reconciler.overview_scroll_offset();
            Some((&w.desired_pose, -sx, -sy))
        } else if !sliding || w.workspace != self.core.active_workspace() {
            Some((&w.desired_pose, 0.0, 0.0))
        } else {
            None
        }
    }

    pub(crate) fn surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.surface_under_point(self.pointer_location)
    }

    pub(crate) fn surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.surface_under_point_with_window(pos)
            .map(|(target, origin, _)| (target, origin))
    }

    pub(super) fn lock_surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if pos == self.pointer_location {
            return self.lock_surface_under_pointer();
        }
        if self.core.session_lock_phase() != kylver_core::SessionLockPhase::Locked {
            return None;
        }
        let out = self
            .outputs
            .output_at_point(pos)
            .or_else(|| self.outputs.primary_output())?;
        let entry = self.session_lock.committed_surface_for_output(out.id)?;
        let origin: Point<f64, Logical> =
            (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y)).into();
        Some((
            FocusTarget::LockSurface(entry.lock_surface.wl_surface().clone()),
            origin,
        ))
    }

    pub(super) fn surface_under_pointer_with_window(
        &self,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        self.surface_under_point_with_window(self.pointer_location)
    }

    fn hit_window_candidate_at(
        &self,
        win_id: WindowId,
        pos: Point<f64, Logical>,
        sliding: bool,
    ) -> Option<HitWindowCandidate> {
        let w = self.core.window(win_id)?;
        if !self.core.is_workspace_key_visible(w.workspace_key()) {
            return None;
        }
        let (pose, offset_x, offset_y) = self.active_window_visual_pose_ref(w, sliding)?;
        if !is_pose_opaque_and_shown(pose, w.desired_pose.opacity) {
            return None;
        }
        let (local_x, local_y) = inverse_pose_local_point(pose, offset_x, offset_y, pos)?;
        self.windows.get(&win_id)?.wl_surface()?;
        Some(HitWindowCandidate {
            effective_z: self.effective_modal_z_index(win_id, pose.z_index),
            win_id,
            pose_x: pose.rect.x + offset_x,
            pose_y: pose.rect.y + offset_y,
            pose_rect: pose.rect,
            local_x,
            local_y,
            is_transformed: !is_identity_pose_transform(pose.scale, pose.rotation),
        })
    }

    fn resolve_window_candidate_surface(
        &self,
        cand: &HitWindowCandidate,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        let window = self.windows.get(&cand.win_id)?;
        let wl_surface = window.wl_surface()?;
        // Supply a virtual origin (`pos - surface_local`) for scaled/rotated windows so Smithay
        // and non-FocusTarget callers (constraints, tablet tools) see inverse-transformed coords.
        let (surface_origin, rel) = if cand.is_transformed {
            let rel =
                self.root_surface_local(cand.win_id, cand.pose_rect, (cand.local_x, cand.local_y))?;
            let virtual_origin: Point<f64, Logical> = (pos.x - rel.x, pos.y - rel.y).into();
            (virtual_origin, rel)
        } else {
            let geo_offset = if window.as_wayland().is_some() {
                window_geometry_offset(&wl_surface)
            } else {
                (0, 0).into()
            };
            let insets = crate::ssd_input::window_content_insets(
                self,
                cand.win_id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let content_rect = insets.content_rect(cand.pose_rect);
            let (anchor_dx, anchor_dy) =
                self.resize_anchor_offset_for_window(cand.win_id, content_rect);
            let content_origin_x = cand.pose_x + insets.left + anchor_dx;
            let content_origin_y = cand.pose_y + insets.top + anchor_dy;
            let origin: Point<f64, Logical> = (
                f64::from(content_origin_x.round() as i32 - geo_offset.x),
                f64::from(content_origin_y.round() as i32 - geo_offset.y),
            )
                .into();
            let rel: Point<f64, Logical> = (pos.x - origin.x, pos.y - origin.y).into();
            (origin, rel)
        };
        if let ManagedWindow::X11(x11) = window {
            return Some((
                FocusTarget::X11(x11.clone()),
                surface_origin,
                Some(cand.win_id),
            ));
        }
        if let Some((surf, sub_loc)) =
            under_from_surface_tree(&wl_surface, rel, (0, 0), WindowSurfaceType::ALL)
        {
            let hit_origin: Point<f64, Logical> = (
                surface_origin.x + f64::from(sub_loc.x),
                surface_origin.y + f64::from(sub_loc.y),
            )
                .into();
            return Some((FocusTarget::Wayland(surf), hit_origin, Some(cand.win_id)));
        }
        Some((
            FocusTarget::Wayland(wl_surface),
            surface_origin,
            Some(cand.win_id),
        ))
    }

    fn overlay_or_popup_surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Top),
            panel_layer_rank(PanelLayer::Overlay),
        )
        .or_else(|| self.popup_surface_under_point(pos))
        .or_else(|| {
            self.shell_panel_under_point_in_layers(
                pos,
                panel_layer_rank(PanelLayer::Bar),
                panel_layer_rank(PanelLayer::Bar),
            )
        })
    }

    pub(super) fn surface_under_point_with_window(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        if self.core.is_locked() {
            return self
                .lock_surface_under_point(pos)
                .map(|(target, origin)| (target, origin, None));
        }
        if self.broker_badge_contains(pos) {
            return None;
        }
        if self.core.is_overview_active() {
            return self
                .shell_panel_under_point_in_layers(
                    pos,
                    panel_layer_rank(PanelLayer::Bar),
                    panel_layer_rank(PanelLayer::Overlay),
                )
                .map(|(target, origin)| (target, origin, None));
        }
        if let Some((target, origin)) = self.overlay_or_popup_surface_under_point(pos) {
            return Some((target, origin, None));
        }

        let sliding = self.reconciler.is_workspace_sliding();
        let best = self
            .core
            .window_order()
            .iter()
            .filter_map(|&win_id| self.hit_window_candidate_at(win_id, pos, sliding))
            .max_by_key(|c| (c.effective_z, c.win_id));

        if let Some(cand) = best
            && let Some(hit) = self.resolve_window_candidate_surface(&cand, pos)
        {
            return Some(hit);
        }

        self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Background),
            panel_layer_rank(PanelLayer::Bottom),
        )
        .map(|(target, origin)| (target, origin, None))
    }

    pub(super) fn popup_surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.popup_surface_under_point(self.pointer_location)
    }

    fn override_redirect_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        for or_win in self.override_redirect_windows.iter().rev() {
            if or_win.wl_surface().is_none() {
                continue;
            }
            let geo = self.x11_surface_logical_rect(or_win);
            if point_in_logical_rect(
                pos,
                Rect::new(geo.x, geo.y, geo.width.max(1.0), geo.height.max(1.0)),
            ) {
                let origin: Point<f64, Logical> = (f64::from(geo.x), f64::from(geo.y)).into();
                return Some((FocusTarget::X11(or_win.clone()), origin));
            }
        }
        None
    }

    fn visible_popup_parent_entry(
        &self,
        win_id: WindowId,
        sliding: bool,
    ) -> Option<(i32, WindowId, f32, f32)> {
        let w = self.core.window(win_id)?;
        if !self.core.is_workspace_key_visible(w.workspace_key()) {
            return None;
        }
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&win_id)? else {
            return None;
        };
        PopupManager::popups_for_surface(toplevel.wl_surface()).next()?;
        let (pose, offset_x, offset_y) = self.active_window_visual_pose_ref(w, sliding)?;
        is_pose_opaque_and_shown(pose, w.desired_pose.opacity).then_some((
            self.effective_modal_z_index(win_id, pose.z_index),
            win_id,
            pose.rect.x + offset_x,
            pose.rect.y + offset_y,
        ))
    }

    pub(super) fn collect_visible_popup_parents(&self) -> Vec<(i32, WindowId, f32, f32)> {
        let sliding = self.reconciler.is_workspace_sliding();
        let mut popup_parents: Vec<(i32, WindowId, f32, f32)> = self
            .core
            .window_order()
            .iter()
            .filter_map(|&win_id| self.visible_popup_parent_entry(win_id, sliding))
            .collect();
        if popup_parents.len() > 1 {
            popup_parents.sort_unstable_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        }
        popup_parents
    }

    fn hit_test_popups_for_window(
        &self,
        win_id: WindowId,
        win_origin: (f32, f32),
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&win_id) else {
            return None;
        };
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let win_origin_x = (win_origin.0 + insets.left).round() as i32;
        let win_origin_y = (win_origin.1 + insets.top).round() as i32;
        let popups: Vec<_> = PopupManager::popups_for_surface(toplevel.wl_surface()).collect();
        for (popup, popup_loc) in popups.into_iter().rev() {
            let popup_geo_loc = popup.geometry().loc;
            let popup_origin: Point<f64, Logical> = (
                f64::from(win_origin_x + popup_loc.x - popup_geo_loc.x),
                f64::from(win_origin_y + popup_loc.y - popup_geo_loc.y),
            )
                .into();
            let rel: Point<f64, Logical> = (pos.x - popup_origin.x, pos.y - popup_origin.y).into();
            if let Some((surf, sub_loc)) =
                under_from_surface_tree(popup.wl_surface(), rel, (0, 0), WindowSurfaceType::ALL)
            {
                let hit_origin: Point<f64, Logical> = (
                    popup_origin.x + f64::from(sub_loc.x),
                    popup_origin.y + f64::from(sub_loc.y),
                )
                    .into();
                return Some((FocusTarget::Wayland(surf), hit_origin));
            }
        }
        None
    }

    fn popup_surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if self.core.is_overview_active() {
            return None;
        }
        if let Some(or_hit) = self.override_redirect_under_point(pos) {
            return Some(or_hit);
        }
        for (_, win_id, win_x, win_y) in self.collect_visible_popup_parents() {
            if let Some(hit) = self.hit_test_popups_for_window(win_id, (win_x, win_y), pos) {
                return Some(hit);
            }
        }
        None
    }

    fn popup_parent_toplevel_origin(&self, popup: &PopupKind) -> Point<i32, Logical> {
        let Ok(root) = find_popup_root_surface(popup) else {
            return (0, 0).into();
        };
        let Some(&win_id) = self.surface_to_window.get(&root.id()) else {
            return (0, 0).into();
        };
        let Some(pose) = self.visual_pose(win_id) else {
            return (0, 0).into();
        };
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        (content_rect.x.round() as i32, content_rect.y.round() as i32).into()
    }

    pub(super) fn unconstrain_popup(&self, surface: &PopupSurface, positioner: PositionerState) {
        let popup = PopupKind::Xdg(surface.clone());
        let parent_origin = self.popup_parent_toplevel_origin(&popup);
        let parent_output_id = find_popup_root_surface(&popup)
            .ok()
            .and_then(|root| self.surface_to_window.get(&root.id()).copied())
            .and_then(|win_id| self.core.output_for_window(win_id))
            .unwrap_or_else(|| self.core.focused_output());

        let target = if let Some(out_core) = self.core.output(parent_output_id) {
            let bounds = if self.core.has_fullscreen_on_output(parent_output_id) {
                out_core.logical_rect
            } else {
                out_core.usable_global_rect()
            };
            Rectangle::new(
                (
                    bounds.x.round() as i32 - parent_origin.x,
                    bounds.y.round() as i32 - parent_origin.y,
                )
                    .into(),
                (
                    (bounds.width.round() as i32).max(1),
                    (bounds.height.round() as i32).max(1),
                )
                    .into(),
            )
        } else {
            let out = self.core.output_size();
            let top = if self.core.has_active_fullscreen() {
                0
            } else {
                self.core.top_inset()
            };
            Rectangle::new(
                (-parent_origin.x, top - parent_origin.y).into(),
                (out.width.max(1), (out.height - top).max(1)).into(),
            )
        };

        let unconstrained = positioner.get_unconstrained_geometry(target);
        surface.with_pending_state(|state| {
            state.geometry = unconstrained;
            state.positioner = positioner;
        });
    }
}
