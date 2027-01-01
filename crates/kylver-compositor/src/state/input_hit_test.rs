// SPDX-License-Identifier: MIT

use kylver_core::{LayerLevel, Rect, WindowId, WindowPose};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use smithay::{
    desktop::{
        PopupKind, PopupManager, WindowSurfaceType, find_popup_root_surface,
        get_popup_toplevel_coords, utils::under_from_surface_tree,
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle},
    wayland::{
        compositor::{SubsurfaceCachedState, SurfaceAttributes, get_parent, with_states},
        shell::xdg::{PopupSurface, PositionerState},
    },
};

use crate::{
    focus::FocusTarget, layer_shell::layer_level_rank, shell_protocol::panel_layer_rank,
    xwayland::ManagedWindow,
};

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

fn surface_contains_input_rect(
    surface: &WlSurface,
    rel: Point<f64, Logical>,
    rect: (i32, i32, i32, i32),
) -> bool {
    let (x, y, w, h) = rect;
    if w <= 0 || h <= 0 {
        return false;
    }
    let rx = f64::from(x);
    let ry = f64::from(y);
    if rel.x < rx || rel.x >= rx + f64::from(w) || rel.y < ry || rel.y >= ry + f64::from(h) {
        return false;
    }
    let surf_pt: Point<i32, Logical> = (rel.x.floor() as i32, rel.y.floor() as i32).into();
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region
            .as_ref()
            .is_none_or(|region| region.contains(surf_pt))
    })
}

fn inverse_pose_local_point(
    pose: &WindowPose,
    offset_x: f32,
    offset_y: f32,
    pos: Point<f64, Logical>,
) -> Option<(f64, f64)> {
    const EDGE_EPS: f64 = 1e-9;
    pose.projected_corners()?;
    let (local_x, local_y) = pose.unproject_point_f64((offset_x, offset_y), (pos.x, pos.y))?;
    let in_x = (-EDGE_EPS..f64::from(pose.rect.width)).contains(&local_x);
    let in_y = (-EDGE_EPS..f64::from(pose.rect.height)).contains(&local_y);
    (in_x && in_y).then_some((local_x.max(0.0), local_y.max(0.0)))
}

fn projected_popup_anchor_origin(
    pose: &WindowPose,
    offset: (f32, f32),
    local: (f32, f32),
) -> (i32, i32) {
    if let Some((sx, sy)) = pose.project_point_with_offset(offset, local) {
        (sx.round() as i32, sy.round() as i32)
    } else {
        (
            (pose.rect.x + offset.0 + local.0).round() as i32,
            (pose.rect.y + offset.1 + local.1).round() as i32,
        )
    }
}

pub(crate) fn subsurface_root_and_offset(
    surface: &WlSurface,
) -> Option<(WlSurface, Point<i32, Logical>)> {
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
        if parent == cur {
            return None;
        }
        cur = parent;
    }
    None
}

pub(crate) enum WarpRootPlacement {
    ManagedWindow {
        pose: WindowPose,
        offset: (f32, f32),
        insets: kylver_ssd::SsdInsets,
        anchor_delta: (f32, f32),
        geo_offset: Point<i32, Logical>,
        content_size: kylver_core::Size,
        is_x11: bool,
    },
    Flat {
        origin: Point<f64, Logical>,
        fallback_size: Option<kylver_core::Size>,
        is_x11: bool,
    },
}

fn managed_identity_root_origin(
    pose: &WindowPose,
    offset: (f32, f32),
    insets: kylver_ssd::SsdInsets,
    anchor_delta: (f32, f32),
    geo_offset: Point<i32, Logical>,
) -> Point<f64, Logical> {
    let content_origin_x = pose.rect.x + offset.0 + insets.left + anchor_delta.0;
    let content_origin_y = pose.rect.y + offset.1 + insets.top + anchor_delta.1;
    (
        f64::from(content_origin_x.round() as i32 - geo_offset.x),
        f64::from(content_origin_y.round() as i32 - geo_offset.y),
    )
        .into()
}

impl WarpRootPlacement {
    #[must_use]
    pub(crate) const fn is_x11(&self) -> bool {
        match self {
            Self::ManagedWindow { is_x11, .. } | Self::Flat { is_x11, .. } => *is_x11,
        }
    }

    #[must_use]
    pub(crate) const fn fallback_size(&self) -> Option<kylver_core::Size> {
        match self {
            Self::ManagedWindow { content_size, .. } => Some(*content_size),
            Self::Flat { fallback_size, .. } => *fallback_size,
        }
    }

    #[must_use]
    pub(crate) fn root_local_in_content(&self, root_local: Point<f64, Logical>) -> bool {
        let Self::ManagedWindow {
            geo_offset,
            content_size,
            ..
        } = self
        else {
            return true;
        };
        let content_x = root_local.x - f64::from(geo_offset.x);
        let content_y = root_local.y - f64::from(geo_offset.y);
        content_x >= 0.0
            && content_y >= 0.0
            && content_x < f64::from(content_size.width)
            && content_y < f64::from(content_size.height)
    }

    #[must_use]
    pub(crate) fn project_root_local(
        &self,
        root_local: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        match self {
            Self::Flat { origin, .. } => {
                Some((origin.x + root_local.x, origin.y + root_local.y).into())
            }
            Self::ManagedWindow {
                pose,
                offset,
                insets,
                anchor_delta,
                geo_offset,
                ..
            } => {
                if pose.is_identity_transform() {
                    let origin = managed_identity_root_origin(
                        pose,
                        *offset,
                        *insets,
                        *anchor_delta,
                        *geo_offset,
                    );
                    Some((origin.x + root_local.x, origin.y + root_local.y).into())
                } else {
                    let pose_local_x = root_local.x + f64::from(insets.left + anchor_delta.0)
                        - f64::from(geo_offset.x);
                    let pose_local_y = root_local.y + f64::from(insets.top + anchor_delta.1)
                        - f64::from(geo_offset.y);
                    let (gx, gy) =
                        pose.project_point_with_offset_f64(*offset, (pose_local_x, pose_local_y))?;
                    Some((gx, gy).into())
                }
            }
        }
    }

    #[must_use]
    pub(crate) fn unproject_root_local(
        &self,
        global: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        match self {
            Self::Flat { origin, .. } => Some((global.x - origin.x, global.y - origin.y).into()),
            Self::ManagedWindow {
                pose,
                offset,
                insets,
                anchor_delta,
                geo_offset,
                ..
            } => {
                if pose.is_identity_transform() {
                    let origin = managed_identity_root_origin(
                        pose,
                        *offset,
                        *insets,
                        *anchor_delta,
                        *geo_offset,
                    );
                    Some((global.x - origin.x, global.y - origin.y).into())
                } else {
                    let (pose_local_x, pose_local_y) =
                        pose.unproject_point_f64(*offset, (global.x, global.y))?;
                    Some(
                        (
                            pose_local_x - f64::from(insets.left + anchor_delta.0)
                                + f64::from(geo_offset.x),
                            pose_local_y - f64::from(insets.top + anchor_delta.1)
                                + f64::from(geo_offset.y),
                        )
                            .into(),
                    )
                }
            }
        }
    }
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
            FocusTarget::ShellPanel(_)
            | FocusTarget::LayerSurface(_)
            | FocusTarget::LockSurface(_) => return None,
        };
        let (root, sub_offset) = subsurface_root_and_offset(&wl)?;
        let &win_id = self.surface_to_window.get(&root.id())?;
        let win = self.core.window(win_id)?;
        let (pose, offset_x, offset_y) =
            self.active_window_visual_pose_ref(win, self.reconciler.is_workspace_sliding())?;
        if pose.is_identity_transform() || pose.projected_corners().is_none() {
            return None;
        }
        let local = pose.unproject_point_f64((offset_x, offset_y), (pos.x, pos.y))?;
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

    fn window_warp_placement(&self, win_id: WindowId) -> Option<WarpRootPlacement> {
        let win = self.core.window(win_id)?;
        if !self.core.is_workspace_key_visible(win.workspace_key()) {
            return None;
        }
        let sliding = self.reconciler.is_workspace_sliding();
        let (pose, offset_x, offset_y) = self.active_window_visual_pose_ref(win, sliding)?;
        if !is_pose_opaque_and_shown(pose, win.desired_pose.opacity) {
            return None;
        }
        let managed = self.windows.get(&win_id)?;
        let wl_surface = managed.wl_surface()?;
        let is_x11 = managed.as_wayland().is_none();
        let eff_geo = (!is_x11)
            .then(|| super::effective_window_geometry(&wl_surface, None))
            .flatten();
        let geo_offset = eff_geo.map(|geo| geo.loc).unwrap_or_default();
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        let (content_w, content_h) = match eff_geo {
            Some(geo) => (
                (content_rect.width.round() as i32).min(geo.size.w),
                (content_rect.height.round() as i32).min(geo.size.h),
            ),
            None => (
                content_rect.width.round() as i32,
                content_rect.height.round() as i32,
            ),
        };
        if content_w <= 0 || content_h <= 0 {
            return None;
        }
        let anchor_delta = self.resize_anchor_offset_for_window(win_id, content_rect);
        Some(WarpRootPlacement::ManagedWindow {
            pose: pose.clone(),
            offset: (offset_x, offset_y),
            insets,
            anchor_delta,
            geo_offset,
            content_size: kylver_core::Size::new(content_w, content_h),
            is_x11,
        })
    }

    fn popup_warp_placement(
        &self,
        popup: &PopupKind,
        root: &WlSurface,
    ) -> Option<WarpRootPlacement> {
        let popup_root = find_popup_root_surface(popup).ok()?;
        let popup_geo = popup.geometry();
        let fallback_size = (popup_geo.size.w > 0 && popup_geo.size.h > 0)
            .then(|| kylver_core::Size::new(popup_geo.size.w, popup_geo.size.h));
        if let Some(record) = self.layer_shell.record_for_surface(&popup_root.id()) {
            let (out_x, out_y) =
                self.layer_output_origin_if_hit_testable(record.output_id, record.current.layer)?;
            let (_, popup_loc) = PopupManager::popups_for_surface(&record.wl_surface)
                .find(|(p, _)| p.wl_surface() == root)?;
            return Some(WarpRootPlacement::Flat {
                origin: (
                    out_x + f64::from(record.geometry.x + popup_loc.x - popup_geo.loc.x),
                    out_y + f64::from(record.geometry.y + popup_loc.y - popup_geo.loc.y),
                )
                    .into(),
                fallback_size,
                is_x11: false,
            });
        }
        let &win_id = self.surface_to_window.get(&popup_root.id())?;
        let win = self.core.window(win_id)?;
        if !self.core.is_workspace_key_visible(win.workspace_key()) {
            return None;
        }
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&win_id)? else {
            return None;
        };
        let sliding = self.reconciler.is_workspace_sliding();
        let (pose, ox, oy) = self.active_window_visual_pose_ref(win, sliding)?;
        if !is_pose_opaque_and_shown(pose, win.desired_pose.opacity)
            || pose.projected_corners().is_none()
        {
            return None;
        }
        let (_, popup_loc) = PopupManager::popups_for_surface(toplevel.wl_surface())
            .find(|(p, _)| p.wl_surface() == root)?;
        let insets = crate::ssd_input::window_content_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let (sx, sy) = pose.project_point_with_offset(
            (ox, oy),
            (
                insets.left + popup_loc.x as f32,
                insets.top + popup_loc.y as f32,
            ),
        )?;
        Some(WarpRootPlacement::Flat {
            origin: (
                f64::from(sx.round() as i32 - popup_geo.loc.x),
                f64::from(sy.round() as i32 - popup_geo.loc.y),
            )
                .into(),
            fallback_size,
            is_x11: false,
        })
    }

    pub(crate) fn warp_root_placement(&self, root: &WlSurface) -> Option<WarpRootPlacement> {
        if let Some(&win_id) = self.surface_to_window.get(&root.id()) {
            return self.window_warp_placement(win_id);
        }
        if let Some(popup) = self.popups.find_popup(root) {
            return self.popup_warp_placement(&popup, root);
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(root))
        {
            let geo = self.x11_surface_logical_rect(or_win);
            return Some(WarpRootPlacement::Flat {
                origin: (f64::from(geo.x), f64::from(geo.y)).into(),
                fallback_size: Some(kylver_core::Size::new(
                    geo.width.max(1.0).round() as i32,
                    geo.height.max(1.0).round() as i32,
                )),
                is_x11: true,
            });
        }
        if let Some(record) = self.layer_shell.record_for_surface(&root.id()) {
            let (out_x, out_y) =
                self.layer_output_origin_if_hit_testable(record.output_id, record.current.layer)?;
            return Some(WarpRootPlacement::Flat {
                origin: (
                    out_x + f64::from(record.geometry.x),
                    out_y + f64::from(record.geometry.y),
                )
                    .into(),
                fallback_size: (record.geometry.width > 0 && record.geometry.height > 0)
                    .then(|| kylver_core::Size::new(record.geometry.width, record.geometry.height)),
                is_x11: false,
            });
        }
        let panel = self.shell.panel_for_surface(root)?;
        let (out_x, out_y) = self.panel_output(panel).map_or((0.0, 0.0), |out| {
            (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y))
        });
        Some(WarpRootPlacement::Flat {
            origin: (
                out_x + f64::from(panel.geometry.x),
                out_y + f64::from(panel.geometry.y),
            )
                .into(),
            fallback_size: (panel.geometry.width > 0 && panel.geometry.height > 0)
                .then(|| {
                    Some(kylver_core::Size::new(
                        i32::try_from(panel.geometry.width).ok()?,
                        i32::try_from(panel.geometry.height).ok()?,
                    ))
                })
                .flatten(),
            is_x11: false,
        })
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

    #[cfg(test)]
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
            is_transformed: !pose.is_identity_transform(),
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

    fn layer_output_origin_if_hit_testable(
        &self,
        output_id: kylver_core::OutputId,
        layer: LayerLevel,
    ) -> Option<(f64, f64)> {
        let (out_x, out_y, has_fullscreen) = if let Some(out) = self.outputs.get(output_id) {
            if !out.is_independent() {
                return None;
            }
            (
                f64::from(out.logical_rect.x),
                f64::from(out.logical_rect.y),
                self.core.has_fullscreen_on_output(output_id),
            )
        } else if let Some(out) = self.core.output(output_id) {
            (
                f64::from(out.logical_rect.x),
                f64::from(out.logical_rect.y),
                self.core.has_fullscreen_on_output(output_id),
            )
        } else {
            (0.0, 0.0, self.core.has_active_fullscreen())
        };
        if has_fullscreen && layer != LayerLevel::Overlay {
            return None;
        }
        Some((out_x, out_y))
    }

    fn sorted_mapped_layers(
        &self,
        include: impl Fn(LayerLevel) -> bool,
    ) -> Vec<&crate::layer_shell::LayerSurfaceRecord> {
        if self.layer_shell.is_empty() {
            return Vec::new();
        }
        let mut records: Vec<_> = self
            .layer_shell
            .all_mapped_records()
            .filter(|r| include(r.current.layer))
            .collect();
        if records.len() > 1 {
            records.sort_unstable_by_key(|r| {
                std::cmp::Reverse((layer_level_rank(r.current.layer), r.mapped_order, r.id))
            });
        }
        records
    }

    fn layer_surface_under_point_for_level(
        &self,
        pos: Point<f64, Logical>,
        level: LayerLevel,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        for record in self.sorted_mapped_layers(|layer| layer == level) {
            let Some((out_x, out_y)) =
                self.layer_output_origin_if_hit_testable(record.output_id, record.current.layer)
            else {
                continue;
            };
            let origin: Point<f64, Logical> = (
                out_x + f64::from(record.geometry.x),
                out_y + f64::from(record.geometry.y),
            )
                .into();
            let rel: Point<f64, Logical> = (pos.x - origin.x, pos.y - origin.y).into();
            if let Some((surf, sub_loc)) =
                under_from_surface_tree(&record.wl_surface, rel, (0, 0), WindowSurfaceType::ALL)
            {
                let hit_origin: Point<f64, Logical> = (
                    origin.x + f64::from(sub_loc.x),
                    origin.y + f64::from(sub_loc.y),
                )
                    .into();
                return Some((FocusTarget::LayerSurface(surf), hit_origin));
            }
            if !self.track_renderer_buffers
                && surface_contains_input_rect(
                    &record.wl_surface,
                    rel,
                    (0, 0, record.geometry.width, record.geometry.height),
                )
            {
                return Some((FocusTarget::LayerSurface(record.wl_surface.clone()), origin));
            }
        }
        None
    }

    fn layer_popups_under_point(
        &self,
        pos: Point<f64, Logical>,
        overlay_only: bool,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let records = self.sorted_mapped_layers(|layer| {
            if overlay_only {
                layer == LayerLevel::Overlay
            } else {
                layer != LayerLevel::Overlay
            }
        });
        for record in records {
            let Some((out_x, out_y)) =
                self.layer_output_origin_if_hit_testable(record.output_id, record.current.layer)
            else {
                continue;
            };
            // Forward order yields children before parents so nested submenus hit-test first.
            for (popup, popup_loc) in PopupManager::popups_for_surface(&record.wl_surface) {
                let popup_geo = popup.geometry();
                let popup_origin: Point<f64, Logical> = (
                    out_x + f64::from(record.geometry.x + popup_loc.x - popup_geo.loc.x),
                    out_y + f64::from(record.geometry.y + popup_loc.y - popup_geo.loc.y),
                )
                    .into();
                let rel: Point<f64, Logical> =
                    (pos.x - popup_origin.x, pos.y - popup_origin.y).into();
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
                if !self.track_renderer_buffers
                    && surface_contains_input_rect(
                        popup.wl_surface(),
                        rel,
                        (
                            popup_geo.loc.x,
                            popup_geo.loc.y,
                            popup_geo.size.w,
                            popup_geo.size.h,
                        ),
                    )
                {
                    return Some((
                        FocusTarget::Wayland(popup.wl_surface().clone()),
                        popup_origin,
                    ));
                }
            }
        }
        None
    }

    pub(crate) fn layer_popup_or_upper_surface_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.layer_popups_under_point(pos, true)
            .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Overlay))
            .or_else(|| self.layer_popups_under_point(pos, false))
            .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Top))
    }

    pub(crate) fn overview_chrome_under_point(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let overlay = self
            .shell_panel_under_point_in_layers(
                pos,
                panel_layer_rank(PanelLayer::Overlay),
                panel_layer_rank(PanelLayer::Overlay),
            )
            .or_else(|| self.layer_popups_under_point(pos, true))
            .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Overlay));
        if overlay.is_some() || !self.overview_show_top_chrome() {
            return overlay;
        }
        self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Top),
            panel_layer_rank(PanelLayer::Top),
        )
        .or_else(|| self.layer_popups_under_point(pos, false))
        .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Top))
        .or_else(|| {
            self.shell_panel_under_point_in_layers(
                pos,
                panel_layer_rank(PanelLayer::Bar),
                panel_layer_rank(PanelLayer::Bar),
            )
        })
    }

    fn overlay_or_popup_surface_under_point_excluding(
        &self,
        pos: Point<f64, Logical>,
        excluded_window: Option<WindowId>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Overlay),
            panel_layer_rank(PanelLayer::Overlay),
        )
        .or_else(|| self.layer_popups_under_point(pos, true))
        .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Overlay))
        .or_else(|| {
            self.shell_panel_under_point_in_layers(
                pos,
                panel_layer_rank(PanelLayer::Top),
                panel_layer_rank(PanelLayer::Top),
            )
        })
        .or_else(|| self.layer_popups_under_point(pos, false))
        .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Top))
        .or_else(|| self.popup_surface_under_point_excluding(pos, excluded_window))
        .or_else(|| {
            self.shell_panel_under_point_in_layers(
                pos,
                panel_layer_rank(PanelLayer::Bar),
                panel_layer_rank(PanelLayer::Bar),
            )
        })
    }

    pub(crate) fn surface_under_point_with_window(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        self.surface_under_point_excluding_window(pos, None)
    }

    pub(crate) fn surface_under_point_excluding_window(
        &self,
        pos: Point<f64, Logical>,
        excluded_window: Option<WindowId>,
    ) -> Option<(FocusTarget, Point<f64, Logical>, Option<WindowId>)> {
        if self.core.is_locked() {
            return self
                .lock_surface_under_point(pos)
                .map(|(target, origin)| (target, origin, None));
        }
        if self.core.is_overview_active() {
            return self
                .overview_chrome_under_point(pos)
                .map(|(target, origin)| (target, origin, None));
        }
        if let Some((target, origin)) =
            self.overlay_or_popup_surface_under_point_excluding(pos, excluded_window)
        {
            return Some((target, origin, None));
        }

        let sliding = self.reconciler.is_workspace_sliding();
        let best = self
            .core
            .window_order()
            .iter()
            .filter(|&&win_id| excluded_window != Some(win_id))
            .filter_map(|&win_id| self.hit_window_candidate_at(win_id, pos, sliding))
            .max_by_key(|c| (c.effective_z, c.win_id));

        if let Some(cand) = best
            && let Some(hit) = self.resolve_window_candidate_surface(&cand, pos)
        {
            return Some(hit);
        }

        self.shell_panel_under_point_in_layers(
            pos,
            panel_layer_rank(PanelLayer::Bottom),
            panel_layer_rank(PanelLayer::Bottom),
        )
        .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Bottom))
        .or_else(|| {
            self.shell_panel_under_point_in_layers(
                pos,
                panel_layer_rank(PanelLayer::Background),
                panel_layer_rank(PanelLayer::Background),
            )
        })
        .or_else(|| self.layer_surface_under_point_for_level(pos, LayerLevel::Background))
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
        let sliding = self.reconciler.is_workspace_sliding();
        let visual_pose = self
            .core
            .window(win_id)
            .and_then(|w| self.active_window_visual_pose_ref(w, sliding));
        if visual_pose.is_some_and(|(pose, _, _)| pose.projected_corners().is_none()) {
            return None;
        }
        let popups: Vec<_> = PopupManager::popups_for_surface(toplevel.wl_surface()).collect();
        for (popup, popup_loc) in popups.into_iter().rev() {
            let popup_geo_loc = popup.geometry().loc;
            let (anchor_x, anchor_y) = if let Some((pose, ox, oy)) = visual_pose {
                let Some((sx, sy)) = pose.project_point_with_offset(
                    (ox, oy),
                    (
                        insets.left + popup_loc.x as f32,
                        insets.top + popup_loc.y as f32,
                    ),
                ) else {
                    continue;
                };
                (sx.round() as i32, sy.round() as i32)
            } else {
                (
                    (win_origin.0 + insets.left).round() as i32 + popup_loc.x,
                    (win_origin.1 + insets.top).round() as i32 + popup_loc.y,
                )
            };
            let popup_origin: Point<f64, Logical> = (
                f64::from(anchor_x - popup_geo_loc.x),
                f64::from(anchor_y - popup_geo_loc.y),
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
        self.popup_surface_under_point_excluding(pos, None)
    }

    fn popup_surface_under_point_excluding(
        &self,
        pos: Point<f64, Logical>,
        excluded_window: Option<WindowId>,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if self.core.is_overview_active() {
            return None;
        }
        if let Some(or_hit) = self.override_redirect_under_point(pos) {
            return Some(or_hit);
        }
        for (_, win_id, win_x, win_y) in self.collect_visible_popup_parents() {
            if excluded_window == Some(win_id) {
                continue;
            }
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
        if let Some(record) = self.layer_shell.record_for_surface(&root.id()) {
            let (out_x, out_y) = self.core.output(record.output_id).map_or((0, 0), |out| {
                (
                    out.logical_rect.x.round() as i32,
                    out.logical_rect.y.round() as i32,
                )
            });
            return (out_x + record.geometry.x, out_y + record.geometry.y).into();
        }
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
        let (ax, ay) = projected_popup_anchor_origin(&pose, (0.0, 0.0), (insets.left, insets.top));
        (ax, ay).into()
    }

    pub(super) fn unconstrain_popup(&self, surface: &PopupSurface, positioner: PositionerState) {
        let popup = PopupKind::Xdg(surface.clone());
        let root = find_popup_root_surface(&popup).ok();
        let layer_output_id = root
            .as_ref()
            .and_then(|r| self.layer_shell.record_for_surface(&r.id()))
            .map(|rec| rec.output_id);
        let is_layer = layer_output_id.is_some();
        let parent_origin = self.popup_parent_toplevel_origin(&popup);
        let effective_origin = parent_origin + get_popup_toplevel_coords(&popup);
        let parent_output_id = layer_output_id
            .or_else(|| {
                root.as_ref()
                    .and_then(|r| self.surface_to_window.get(&r.id()).copied())
                    .and_then(|win_id| self.core.output_for_window(win_id))
            })
            .unwrap_or_else(|| self.core.focused_output());

        let target = if let Some(out_core) = self.core.output(parent_output_id) {
            let bounds = if is_layer || self.core.has_fullscreen_on_output(parent_output_id) {
                out_core.logical_rect
            } else {
                out_core.usable_global_rect()
            };
            Rectangle::new(
                (
                    bounds.x.round() as i32 - effective_origin.x,
                    bounds.y.round() as i32 - effective_origin.y,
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
            let top = if is_layer || self.core.has_active_fullscreen() {
                0
            } else {
                self.core.top_inset()
            };
            Rectangle::new(
                (-effective_origin.x, top - effective_origin.y).into(),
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

#[cfg(test)]
mod tests {
    use std::{
        ffi::CString,
        fs::File,
        os::{
            fd::AsFd,
            unix::{
                io::{OwnedFd, RawFd},
                net::UnixStream,
            },
        },
        sync::{Arc, Mutex},
    };

    use kylver_core::{
        Action, LayerKeyboardInteractivity, OutputCoreState, OutputId, OutputInsets, Rect, Size,
    };
    use kylver_protocol::{
        ipc::SceneTarget,
        wayland::client::{
            kylver_shell_manager_v1::{
                KylverShellManagerV1, PanelLayer as ClientPanelLayer, PanelRole as ClientPanelRole,
            },
            kylver_shell_panel_v1::KylverShellPanelV1,
        },
    };
    use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
    use smithay::{
        backend::input::{ButtonState, TouchSlot},
        desktop::{PopupManager, WindowSurfaceType, utils::under_from_surface_tree},
        input::touch::{GrabStartData as TouchGrabStartData, TouchGrab, TouchInnerHandle},
        reexports::{
            wayland_protocols_wlr::layer_shell::v1::server::{
                zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
            },
            wayland_server::{Display, Resource, protocol::wl_surface::WlSurface},
        },
        utils::{Logical, Point, SERIAL_COUNTER, Serial},
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle,
        backend::{
            Backend, ObjectData, ObjectId as ClientObjectId,
            protocol::{Argument, Message},
        },
        delegate_noop,
        protocol::{
            wl_buffer, wl_compositor, wl_output, wl_region, wl_registry, wl_seat, wl_shm,
            wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
        },
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
    };

    use crate::{
        focus::FocusTarget,
        ssd_input::{has_obstructing_layer_surface_or_popup_at, has_obstructing_panel_at},
        state::{ClientState, KylverState},
    };

    const BTN_LEFT: u32 = 0x110;
    const LAYER_BACKGROUND: u32 = 0;
    const LAYER_TOP: u32 = 2;
    const LAYER_OVERLAY: u32 = 3;
    const KB_NONE: u32 = 0;
    const KB_EXCLUSIVE: u32 = 1;
    const KB_ON_DEMAND: u32 = 2;
    const ANCHOR_TOP: u32 = 1;
    const ANCHOR_BOTTOM: u32 = 2;
    const ANCHOR_LEFT: u32 = 4;
    const ANCHOR_RIGHT: u32 = 8;

    #[derive(Default)]
    struct LayerLog {
        configures: Vec<(u32, u32, u32)>,
    }

    #[derive(Default)]
    struct PopupLog {
        configures: Vec<(i32, i32, i32, i32)>,
        done_count: usize,
    }

    #[derive(Default)]
    struct XdgSurfLog {
        serials: Vec<u32>,
    }

    struct NoopData;

    impl ObjectData for NoopData {
        fn event(
            self: Arc<Self>,
            _: &Backend,
            _: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }

        fn destroyed(&self, _: ClientObjectId) {}
    }

    struct LayerData(Arc<Mutex<LayerLog>>);

    impl ObjectData for LayerData {
        fn event(
            self: Arc<Self>,
            _: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            if msg.opcode == 0
                && let [Argument::Uint(serial), Argument::Uint(w), Argument::Uint(h)] =
                    msg.args.as_slice()
            {
                lock(&self.0).configures.push((*serial, *w, *h));
            }
            None
        }

        fn destroyed(&self, _: ClientObjectId) {}
    }

    fn lock<T>(m: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[derive(Default)]
    struct ProtoClient {
        compositor: Option<wl_compositor::WlCompositor>,
        subcompositor: Option<wl_subcompositor::WlSubcompositor>,
        shm: Option<wl_shm::WlShm>,
        seat: Option<wl_seat::WlSeat>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        shell_mgr: Option<KylverShellManagerV1>,
        outputs: Vec<wl_output::WlOutput>,
        layer_shell_global: Option<(u32, u32)>,
        registry: Option<wl_registry::WlRegistry>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for ProtoClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "wl_subcompositor" => {
                        state.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                    "wl_seat" => state.seat = Some(reg.bind(name, version.min(9), qh, ())),
                    "wl_output" => state.outputs.push(reg.bind(name, version.min(4), qh, ())),
                    "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                    "kylver_shell_manager_v1" => {
                        state.shell_mgr = Some(reg.bind(name, version, qh, ()));
                    }
                    "zwlr_layer_shell_v1" => state.layer_shell_global = Some((name, version)),
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ProtoClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }

    impl Dispatch<xdg_surface::XdgSurface, Arc<Mutex<XdgSurfLog>>> for ProtoClient {
        fn event(
            _: &mut Self,
            _: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            log: &Arc<Mutex<XdgSurfLog>>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                lock(log).serials.push(serial);
            }
        }
    }

    impl Dispatch<xdg_popup::XdgPopup, Arc<Mutex<PopupLog>>> for ProtoClient {
        fn event(
            _: &mut Self,
            _: &xdg_popup::XdgPopup,
            event: xdg_popup::Event,
            log: &Arc<Mutex<PopupLog>>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                xdg_popup::Event::Configure {
                    x,
                    y,
                    width,
                    height,
                } => lock(log).configures.push((x, y, width, height)),
                xdg_popup::Event::PopupDone => lock(log).done_count += 1,
                _ => {}
            }
        }
    }

    delegate_noop!(ProtoClient: ignore wl_compositor::WlCompositor);
    delegate_noop!(ProtoClient: ignore wl_subcompositor::WlSubcompositor);
    delegate_noop!(ProtoClient: ignore wl_subsurface::WlSubsurface);
    delegate_noop!(ProtoClient: ignore wl_shm::WlShm);
    delegate_noop!(ProtoClient: ignore wl_shm_pool::WlShmPool);
    delegate_noop!(ProtoClient: ignore wl_buffer::WlBuffer);
    delegate_noop!(ProtoClient: ignore wl_region::WlRegion);
    delegate_noop!(ProtoClient: ignore wl_surface::WlSurface);
    delegate_noop!(ProtoClient: ignore wl_output::WlOutput);
    delegate_noop!(ProtoClient: ignore wl_seat::WlSeat);
    delegate_noop!(ProtoClient: ignore xdg_positioner::XdgPositioner);
    delegate_noop!(ProtoClient: ignore xdg_toplevel::XdgToplevel);
    delegate_noop!(ProtoClient: ignore KylverShellManagerV1);
    delegate_noop!(ProtoClient: ignore KylverShellPanelV1);

    struct WireClient {
        server_client: smithay::reexports::wayland_server::Client,
        conn: Connection,
        queue: EventQueue<ProtoClient>,
        data: ProtoClient,
    }

    impl WireClient {
        fn qh(&self) -> QueueHandle<ProtoClient> {
            self.queue.handle()
        }

        fn create_surface(&self) -> wl_surface::WlSurface {
            self.data
                .compositor
                .as_ref()
                .expect("compositor")
                .create_surface(&self.qh(), ())
        }

        fn create_shm_buffer(&self, w: i32, h: i32) -> wl_buffer::WlBuffer {
            let stride = w * 4;
            let len = (stride * h) as usize;
            let fd = memfd_create(
                "kylver-hit-test",
                MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
            )
            .expect("memfd");
            let file = File::from(fd);
            file.set_len(len as u64).expect("set_len");
            let _ = fcntl_add_seals(&file, SealFlags::SHRINK);
            let pool = self.data.shm.as_ref().expect("shm").create_pool(
                file.as_fd(),
                len as i32,
                &self.qh(),
                (),
            );
            pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &self.qh(), ())
        }

        fn set_input_region(
            &self,
            surface: &wl_surface::WlSurface,
            rect: Option<(i32, i32, i32, i32)>,
        ) {
            let region = self
                .data
                .compositor
                .as_ref()
                .expect("compositor")
                .create_region(&self.qh(), ());
            if let Some((x, y, w, h)) = rect {
                region.add(x, y, w, h);
            }
            surface.set_input_region(Some(&region));
            region.destroy();
        }

        fn bind_layer_shell(&self) -> ClientObjectId {
            let (name, version) = self.data.layer_shell_global.expect("zwlr_layer_shell_v1");
            let reg = self.data.registry.as_ref().expect("registry");
            self.conn
                .backend()
                .send_request(
                    Message {
                        sender_id: reg.id(),
                        opcode: 0,
                        args: vec![
                            Argument::Uint(name),
                            Argument::Str(Some(Box::new(
                                CString::new("zwlr_layer_shell_v1").expect("cstr"),
                            ))),
                            Argument::Uint(version.min(5)),
                            Argument::NewId(ClientObjectId::null()),
                        ]
                        .into(),
                    },
                    Some(Arc::new(NoopData)),
                    Some((ZwlrLayerShellV1::interface(), version.min(5))),
                )
                .expect("bind layer shell")
        }

        fn get_layer_surface(
            &self,
            shell: &ClientObjectId,
            surface: &wl_surface::WlSurface,
            layer: u32,
            namespace: &str,
        ) -> (ClientObjectId, Arc<Mutex<LayerLog>>) {
            let log = Arc::new(Mutex::new(LayerLog::default()));
            let id = self
                .conn
                .backend()
                .send_request(
                    Message {
                        sender_id: shell.clone(),
                        opcode: 0,
                        args: vec![
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Object(surface.id()),
                            Argument::Object(ClientObjectId::null()),
                            Argument::Uint(layer),
                            Argument::Str(Some(Box::new(CString::new(namespace).expect("cstr")))),
                        ]
                        .into(),
                    },
                    Some(Arc::new(LayerData(Arc::clone(&log)))),
                    Some((ZwlrLayerSurfaceV1::interface(), 5)),
                )
                .expect("get_layer_surface");
            (id, log)
        }

        fn send_ls(
            &self,
            id: &ClientObjectId,
            opcode: u16,
            args: Vec<Argument<ClientObjectId, RawFd>>,
        ) {
            let _ = self.conn.backend().send_request(
                Message {
                    sender_id: id.clone(),
                    opcode,
                    args: args.into(),
                },
                None,
                None,
            );
        }

        fn make_popup(
            &self,
            parent: Option<&xdg_surface::XdgSurface>,
            pos_size: (i32, i32),
            anchor_rect: (i32, i32, i32, i32),
        ) -> (
            wl_surface::WlSurface,
            xdg_surface::XdgSurface,
            xdg_popup::XdgPopup,
            Arc<Mutex<XdgSurfLog>>,
            Arc<Mutex<PopupLog>>,
        ) {
            let surf = self.create_surface();
            let wm = self.data.wm_base.as_ref().expect("wm_base");
            let slog = Arc::new(Mutex::new(XdgSurfLog::default()));
            let xsurf = wm.get_xdg_surface(&surf, &self.qh(), Arc::clone(&slog));
            let pos = wm.create_positioner(&self.qh(), ());
            pos.set_size(pos_size.0, pos_size.1);
            pos.set_anchor_rect(anchor_rect.0, anchor_rect.1, anchor_rect.2, anchor_rect.3);
            pos.set_anchor(xdg_positioner::Anchor::BottomLeft);
            pos.set_gravity(xdg_positioner::Gravity::BottomRight);
            let plog = Arc::new(Mutex::new(PopupLog::default()));
            let popup = xsurf.get_popup(parent, &pos, &self.qh(), Arc::clone(&plog));
            (surf, xsurf, popup, slog, plog)
        }
    }

    struct LayerSpec<'a> {
        layer: u32,
        anchor: u32,
        size: (u32, u32),
        buf_size: (i32, i32),
        exclusive_zone: i32,
        kb: u32,
        namespace: &'a str,
    }

    struct Harness {
        display: Display<KylverState>,
        state: KylverState,
    }

    impl Harness {
        fn new(size: Size) -> Self {
            let display = Display::new().expect("display");
            let state = KylverState::new(
                display.handle(),
                "kylver-layer-input-test".to_owned(),
                size,
                true,
                None,
                None,
                None,
            )
            .expect("state");
            Self { display, state }
        }

        fn connect(&mut self, trusted_shell: bool) -> WireClient {
            let (server_stream, client_stream) = UnixStream::pair().expect("pair");
            let mut client_state = ClientState::default();
            client_state.is_trusted_shell = trusted_shell;
            let server_client = self
                .display
                .handle()
                .insert_client(server_stream, Arc::new(client_state))
                .expect("insert client");
            let conn = Connection::from_socket(client_stream).expect("conn");
            let queue = conn.new_event_queue::<ProtoClient>();
            let registry = conn.display().get_registry(&queue.handle(), ());
            let mut client = WireClient {
                server_client,
                conn,
                queue,
                data: ProtoClient {
                    registry: Some(registry),
                    ..ProtoClient::default()
                },
            };
            self.pump(&mut client);
            client
        }

        fn pump(&mut self, client: &mut WireClient) {
            for _ in 0..8 {
                let _ = client.conn.flush();
                let _ = self.display.dispatch_clients(&mut self.state);
                let _ = self.display.flush_clients();
                let _ = client.queue.dispatch_pending(&mut client.data);
                if let Some(guard) = client.conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = client.queue.dispatch_pending(&mut client.data);
            }
        }

        fn server_surface(&self, client: &WireClient, surf: &wl_surface::WlSurface) -> WlSurface {
            client
                .server_client
                .object_from_protocol_id(&self.display.handle(), surf.id().protocol_id())
                .expect("server wl_surface")
        }

        fn map_layer(
            &mut self,
            client: &mut WireClient,
            shell: &ClientObjectId,
            spec: LayerSpec<'_>,
        ) -> (wl_surface::WlSurface, ClientObjectId, WlSurface) {
            let surf = client.create_surface();
            let (ls, log) = client.get_layer_surface(shell, &surf, spec.layer, spec.namespace);
            client.send_ls(&ls, 1, vec![Argument::Uint(spec.anchor)]);
            client.send_ls(
                &ls,
                0,
                vec![Argument::Uint(spec.size.0), Argument::Uint(spec.size.1)],
            );
            client.send_ls(&ls, 2, vec![Argument::Int(spec.exclusive_zone)]);
            client.send_ls(&ls, 4, vec![Argument::Uint(spec.kb)]);
            surf.commit();
            self.pump(client);
            let serial = lock(&log).configures[0].0;
            let buf = client.create_shm_buffer(spec.buf_size.0, spec.buf_size.1);
            client.send_ls(&ls, 6, vec![Argument::Uint(serial)]);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(client);
            let server_wl = self.server_surface(client, &surf);
            (surf, ls, server_wl)
        }

        fn map_toplevel(
            &mut self,
            client: &mut WireClient,
            app_id: &str,
            size: (i32, i32),
        ) -> (kylver_core::WindowId, wl_surface::WlSurface, WlSurface) {
            let surf = client.create_surface();
            let wm = client.data.wm_base.as_ref().expect("wm_base");
            let slog = Arc::new(Mutex::new(XdgSurfLog::default()));
            let xsurf = wm.get_xdg_surface(&surf, &client.qh(), Arc::clone(&slog));
            let top = xsurf.get_toplevel(&client.qh(), ());
            top.set_app_id(app_id.to_owned());
            surf.commit();
            self.pump(client);
            let serial = *lock(&slog).serials.last().expect("toplevel configure");
            let buf = client.create_shm_buffer(size.0, size.1);
            xsurf.ack_configure(serial);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(client);
            let server_wl = self.server_surface(client, &surf);
            let win_id = *self
                .state
                .surface_to_window
                .get(&server_wl.id())
                .expect("mapped win_id");
            (win_id, surf, server_wl)
        }

        fn attach_and_map_popup(
            &mut self,
            client: &mut WireClient,
            surf: &wl_surface::WlSurface,
            xsurf: &xdg_surface::XdgSurface,
            slog: &Arc<Mutex<XdgSurfLog>>,
            buf_size: (i32, i32),
        ) -> WlSurface {
            let serial = *lock(slog).serials.last().expect("popup configure");
            let buf = client.create_shm_buffer(buf_size.0, buf_size.1);
            xsurf.ack_configure(serial);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(client);
            self.server_surface(client, surf)
        }
    }

    struct StubTouchGrab(TouchGrabStartData<KylverState>);

    impl TouchGrab<KylverState> for StubTouchGrab {
        fn down(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: Option<(FocusTarget, Point<f64, Logical>)>,
            _: &smithay::input::touch::DownEvent,
            _: Serial,
        ) {
        }
        fn up(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: &smithay::input::touch::UpEvent,
            _: Serial,
        ) {
        }
        fn motion(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: Option<(FocusTarget, Point<f64, Logical>)>,
            _: &smithay::input::touch::MotionEvent,
            _: Serial,
        ) {
        }
        fn frame(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: Serial,
        ) {
        }
        fn cancel(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: Serial,
        ) {
        }
        fn shape(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: &smithay::input::touch::ShapeEvent,
            _: Serial,
        ) {
        }
        fn orientation(
            &mut self,
            _: &mut KylverState,
            _: &mut TouchInnerHandle<'_, KylverState>,
            _: &smithay::input::touch::OrientationEvent,
            _: Serial,
        ) {
        }
        fn start_data(&self) -> &TouchGrabStartData<KylverState> {
            &self.0
        }
        fn unset(&mut self, _: &mut KylverState) {}
    }

    #[test]
    fn layer_shell_hit_testing_honors_input_region_fullscreen_and_z_order() {
        let mut h = Harness::new(Size::new(1280, 720));
        let mut client = h.connect(false);
        let shell = client.bind_layer_shell();

        let (win_id, _, win_wl) = h.map_toplevel(&mut client, "org.test.app", (800, 600));
        h.state.dispatch(Action::ToggleFloating { id: win_id });
        h.state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(0.0, 40.0, 800.0, 600.0),
        });
        while h.state.reconciler.reconcile(&h.state.core, 1.0 / 60.0) {}
        let (_, _, bg_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_BACKGROUND,
                anchor: ANCHOR_TOP | ANCHOR_BOTTOM | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 0),
                buf_size: (1280, 720),
                exclusive_zone: -1,
                kb: KB_NONE,
                namespace: "swaybg",
            },
        );
        let (top_surf, _, top_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 40),
                buf_size: (1280, 40),
                exclusive_zone: 40,
                kb: KB_NONE,
                namespace: "waybar",
            },
        );
        let (ov_surf, _, ov_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_OVERLAY,
                anchor: ANCHOR_TOP | ANCHOR_LEFT,
                size: (400, 300),
                buf_size: (400, 300),
                exclusive_zone: 0,
                kb: KB_NONE,
                namespace: "toast",
            },
        );
        client.set_input_region(&ov_surf, Some((200, 100, 100, 100)));
        ov_surf.commit();
        h.pump(&mut client);

        // Background sits behind windows; click-through overlay region falls through to top bar / window.
        assert_eq!(
            h.state
                .surface_under_point((250.0, 150.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(ov_wl.clone()))
        );
        assert_eq!(
            h.state
                .surface_under_point((100.0, 20.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(top_wl.clone()))
        );
        assert!(matches!(
            h.state.surface_under_point((100.0, 200.0).into()).map(|(t, _)| t),
            Some(FocusTarget::Wayland(ref s)) if s == &win_wl
        ));
        assert_eq!(
            h.state
                .surface_under_point((1200.0, 680.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(bg_wl))
        );

        // Restricting top bar input region makes it click-through too.
        client.set_input_region(&top_surf, Some((0, 0, 50, 40)));
        top_surf.commit();
        h.pump(&mut client);
        assert!(!has_obstructing_layer_surface_or_popup_at(
            &h.state, 100.0, 20.0
        ));
        assert!(has_obstructing_layer_surface_or_popup_at(
            &h.state, 20.0, 20.0
        ));
        assert!(has_obstructing_panel_at(&h.state, 250.0, 150.0));
        assert!(!has_obstructing_panel_at(&h.state, 1200.0, 680.0));

        // Fullscreen hides Top from hit-testing and SSD obstruction while keeping Overlay.
        h.state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        while h.state.reconciler.reconcile(&h.state.core, 1.0 / 60.0) {}
        assert!(!has_obstructing_layer_surface_or_popup_at(
            &h.state, 20.0, 20.0
        ));
        assert!(has_obstructing_layer_surface_or_popup_at(
            &h.state, 250.0, 150.0
        ));
        assert_eq!(
            h.state
                .surface_under_point((250.0, 150.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(ov_wl))
        );
        assert_eq!(
            h.state
                .surface_under_point((20.0, 20.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::Wayland(win_wl))
        );
    }

    #[test]
    fn layer_shell_nested_popup_defers_parentless_unconstrains_and_hits_child_first() {
        let mut h = Harness::new(Size::new(1280, 720));
        let mut client = h.connect(false);
        let shell = client.bind_layer_shell();

        let (_, bar_ls, bar_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 32),
                buf_size: (1280, 32),
                exclusive_zone: 32,
                kb: KB_NONE,
                namespace: "waybar",
            },
        );

        // Parentless xdg_popup must be deferred before zwlr_layer_surface_v1::get_popup.
        let (p1_surf, p1_xsurf, p1_popup, p1_slog, p1_plog) =
            client.make_popup(None, (200, 120), (10, 0, 10, 32));
        h.pump(&mut client);
        assert!(lock(&p1_plog).configures.is_empty());
        let p1_server_pre = h.server_surface(&client, &p1_surf);
        assert!(h.state.popups.find_popup(&p1_server_pre).is_none());

        // Attach to layer surface before committing; configure unconstrains against FULL output rect (y=0..720).
        client.send_ls(&bar_ls, 5, vec![Argument::Object(p1_popup.id())]);
        p1_surf.commit();
        h.pump(&mut client);
        let p1_cfg = lock(&p1_plog).configures[0];
        assert_eq!(p1_cfg, (10, 32, 200, 120));
        let p1_wl = h.attach_and_map_popup(&mut client, &p1_surf, &p1_xsurf, &p1_slog, (200, 120));
        assert!(PopupManager::popups_for_surface(&bar_wl).next().is_some());

        // Nested submenu placed beyond right edge (10 + 180 + 150 > 1280 would flip/slide):
        // verify unconstraining runs in parent popup's coordinate space via get_popup_toplevel_coords.
        let (p2_surf, p2_xsurf, _, p2_slog, p2_plog) =
            client.make_popup(Some(&p1_xsurf), (180, 100), (0, 0, 40, 20));
        p2_surf.commit();
        h.pump(&mut client);
        let p2_cfg = lock(&p2_plog).configures[0];
        assert_eq!(p2_cfg, (0, 20, 180, 100));
        let p2_wl = h.attach_and_map_popup(&mut client, &p2_surf, &p2_xsurf, &p2_slog, (180, 100));

        // Overlapping point (20, 60): nested child submenu must hit-test BEFORE parent menu.
        let hit = h.state.surface_under_point((20.0, 60.0).into());
        assert_eq!(hit.map(|(t, _)| t), Some(FocusTarget::Wayland(p2_wl)));
        // Non-overlapping area of parent menu still hits parent.
        let parent_hit = h.state.surface_under_point((195.0, 40.0).into());
        assert_eq!(
            parent_hit.map(|(t, _)| t),
            Some(FocusTarget::Wayland(p1_wl))
        );
        // Point on popup triggers SSD obstruction even though it sits below the 32px bar.
        assert!(has_obstructing_layer_surface_or_popup_at(
            &h.state, 20.0, 60.0
        ));

        // Nested submenu on a right-edge parent popup slides cleanly using get_popup_toplevel_coords.
        let (pr_surf, pr_xsurf, pr_popup, pr_slog, pr_plog) =
            client.make_popup(None, (160, 80), (1120, 0, 10, 32));
        client.send_ls(&bar_ls, 5, vec![Argument::Object(pr_popup.id())]);
        h.pump(&mut client);
        assert_eq!(lock(&pr_plog).configures[0], (1120, 32, 160, 80));
        let _pr_wl = h.attach_and_map_popup(&mut client, &pr_surf, &pr_xsurf, &pr_slog, (160, 80));
        let (sub_surf, sub_xsurf, _, _, sub_plog) = {
            let surf = client.create_surface();
            let wm = client.data.wm_base.as_ref().expect("wm_base");
            let slog = Arc::new(Mutex::new(XdgSurfLog::default()));
            let xsurf = wm.get_xdg_surface(&surf, &client.qh(), slog);
            let pos = wm.create_positioner(&client.qh(), ());
            pos.set_size(200, 80);
            pos.set_anchor_rect(100, 0, 20, 20);
            pos.set_anchor(xdg_positioner::Anchor::BottomLeft);
            pos.set_gravity(xdg_positioner::Gravity::BottomRight);
            pos.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::SlideX);
            let plog = Arc::new(Mutex::new(PopupLog::default()));
            let _popup = xsurf.get_popup(Some(&pr_xsurf), &pos, &client.qh(), Arc::clone(&plog));
            (surf, xsurf, (), (), plog)
        };
        sub_surf.commit();
        h.pump(&mut client);
        // Without get_popup_toplevel_coords, x=100+200=300 fits; with offset=1120, it slides to 1280-1120-200=-40.
        assert_eq!(lock(&sub_plog).configures[0].0, -40);
        drop(sub_xsurf);
    }

    #[test]
    fn layer_shell_on_demand_focus_overview_close_wallpaper_and_desktop_unfocus() {
        let mut h = Harness::new(Size::new(1280, 720));
        let mut client = h.connect(false);
        let shell = client.bind_layer_shell();

        let (win_id, _, win_wl) = h.map_toplevel(&mut client, "kitty", (600, 400));
        h.state.dispatch(Action::ToggleFloating { id: win_id });
        h.state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(100.0, 100.0, 600.0, 400.0),
        });
        while h.state.reconciler.reconcile(&h.state.core, 1.0 / 60.0) {}
        h.state.dispatch(Action::FocusWindow { id: win_id });
        let (_, _, bg_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_BACKGROUND,
                anchor: ANCHOR_TOP | ANCHOR_BOTTOM | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 0),
                buf_size: (1280, 720),
                exclusive_zone: -1,
                kb: KB_NONE,
                namespace: "swww",
            },
        );
        let (_, _, od_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_LEFT,
                size: (300, 40),
                buf_size: (300, 40),
                exclusive_zone: 0,
                kb: KB_ON_DEMAND,
                namespace: "widget",
            },
        );
        let (_, _, none_top_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_RIGHT,
                size: (200, 40),
                buf_size: (200, 40),
                exclusive_zone: 0,
                kb: KB_NONE,
                namespace: "clock",
            },
        );

        // Clicking OnDemand layer while Overview is active closes Overview and focuses layer.
        h.state.dispatch(Action::OpenOverview);
        assert!(h.state.core.is_overview_active());
        h.state.apply_pointer_motion((50.0, 20.0).into(), 10);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 11);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 12);
        assert!(!h.state.core.is_overview_active());
        assert_eq!(
            h.state.keyboard.current_focus(),
            Some(FocusTarget::LayerSurface(od_wl.clone()))
        );

        // Clicking Top/None delivers pointer event without stealing keyboard focus.
        h.state.apply_pointer_motion((1200.0, 20.0).into(), 13);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 14);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 15);
        assert_eq!(
            h.state.keyboard.current_focus(),
            Some(FocusTarget::LayerSurface(od_wl.clone()))
        );
        assert_eq!(
            h.state.pointer.current_focus(),
            Some(FocusTarget::LayerSurface(none_top_wl))
        );

        // Clicking Background/None wallpaper releases OnDemand focus back to focused window.
        assert_eq!(
            h.state
                .surface_under_point((1200.0, 680.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(bg_wl))
        );
        h.state.apply_pointer_motion((1200.0, 680.0).into(), 16);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 17);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 18);
        assert_eq!(
            h.state.keyboard.current_focus(),
            Some(FocusTarget::Wayland(win_wl.clone()))
        );

        // Refocus OnDemand, then verify Mod+Click on it does not start a window grab.
        h.state.apply_pointer_motion((50.0, 20.0).into(), 19);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 20);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 21);
        assert_eq!(
            h.state.keyboard.current_focus(),
            Some(FocusTarget::LayerSurface(od_wl))
        );
        h.state.modifiers.logo = true;
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 22);
        assert!(h.state.core.active_grab().is_none());
        h.state.modifiers.logo = false;
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 23);

        // Clicking empty desktop (no surface) also releases OnDemand focus back to window.
        h.state
            .release_on_demand_overlay_focus_to_window(SERIAL_COUNTER.next_serial());
        assert_eq!(
            h.state.keyboard.current_focus(),
            Some(FocusTarget::Wayland(win_wl))
        );
    }

    #[test]
    fn layer_shell_none_popup_grab_is_pointer_only_and_protected_modal_rejects_grab() {
        let mut h = Harness::new(Size::new(1280, 720));
        let mut client = h.connect(false);
        let mut trusted = h.connect(true);
        let shell = client.bind_layer_shell();

        let (win_id, _, win_wl) = h.map_toplevel(&mut client, "alacritty", (600, 400));
        h.state.dispatch(Action::FocusWindow { id: win_id });
        h.state.keyboard.clone().set_focus(
            &mut h.state,
            Some(FocusTarget::Wayland(win_wl.clone())),
            SERIAL_COUNTER.next_serial(),
        );

        let (_, bar_ls, _) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 32),
                buf_size: (1280, 32),
                exclusive_zone: 32,
                kb: KB_NONE,
                namespace: "waybar",
            },
        );

        let seat = client.data.seat.clone().expect("wl_seat");
        let (p1_surf, _, p1_popup, _, _) = client.make_popup(None, (180, 100), (10, 0, 10, 32));
        client.send_ls(&bar_ls, 5, vec![Argument::Object(p1_popup.id())]);
        p1_popup.grab(&seat, 1);
        p1_surf.commit();
        h.pump(&mut client);

        // Layer root is None -> pointer grab installed, keyboard focus remains on window, no keyboard grab.
        assert!(h.state.pointer.is_grabbed());
        assert!(!h.state.keyboard.is_grabbed());
        assert_eq!(
            h.state.keyboard.current_focus(),
            Some(FocusTarget::Wayland(win_wl))
        );

        // Release grab and show a protected kylver_shell_v1 modal -> new popup grab must be rejected.
        h.state
            .pointer
            .clone()
            .unset_grab(&mut h.state, SERIAL_COUNTER.next_serial(), 50);
        let p_surf = trusted.create_surface();
        let panel = trusted.data.shell_mgr.as_ref().expect("mgr").create_panel(
            &p_surf,
            None,
            ClientPanelRole::Modal,
            ClientPanelLayer::Overlay,
            "polkit-prompt".to_owned(),
            &trusted.qh(),
            (),
        );
        panel.set_geometry(0, 0, 400, 200);
        panel.set_protected(1);
        panel.set_visible(1);
        h.pump(&mut trusted);
        assert!(h.state.shell.protected_visible());

        let (p2_surf, _, p2_popup, _, p2_plog) =
            client.make_popup(None, (120, 80), (20, 0, 10, 32));
        client.send_ls(&bar_ls, 5, vec![Argument::Object(p2_popup.id())]);
        p2_popup.grab(&seat, 2);
        p2_surf.commit();
        h.pump(&mut client);
        assert_eq!(lock(&p2_plog).done_count, 1);
        assert!(!h.state.pointer.is_grabbed());
    }

    #[test]
    fn layer_shell_ime_geometry_app_id_scene_targets_constraints_and_overview() {
        let mut h = Harness::new(Size::new(1280, 720));
        let mut client = h.connect(false);
        let shell = client.bind_layer_shell();

        let (win_id, _, win_wl) = h.map_toplevel(&mut client, "kitty", (600, 400));
        h.state.dispatch(Action::FocusWindow { id: win_id });

        let (_, bar_ls, bar_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 32),
                buf_size: (1280, 32),
                exclusive_zone: 32,
                kb: KB_NONE,
                namespace: "waybar",
            },
        );
        let (p_surf, p_xsurf, p_popup, p_slog, _) =
            client.make_popup(None, (200, 100), (10, 0, 10, 32));
        client.send_ls(&bar_ls, 5, vec![Argument::Object(p_popup.id())]);
        h.pump(&mut client);
        let p_wl = h.attach_and_map_popup(&mut client, &p_surf, &p_xsurf, &p_slog, (200, 100));

        // ime/popup.rs resolves layer-surface output-local geometry and output_id.
        let (ime_rect, ime_out) = crate::ime::resolve_parent_geometry(&h.state, &bar_wl);
        assert_eq!(ime_rect.loc, (0, 0).into());
        assert_eq!(ime_rect.size, (1280, 32).into());
        assert_eq!(ime_out, h.state.core.focused_output());

        // focused_target_app_id returns "" for both LayerSurface and layer-rooted popup.
        assert_eq!(
            h.state
                .focused_target_app_id(&FocusTarget::LayerSurface(bar_wl.clone())),
            ""
        );
        assert_eq!(
            h.state
                .focused_target_app_id(&FocusTarget::Wayland(p_wl.clone())),
            ""
        );
        assert_eq!(
            h.state
                .focused_target_app_id(&FocusTarget::Wayland(win_wl.clone())),
            "kitty"
        );

        // Layer-rooted popup maps pointer_target to its root LayerSurface namespace.
        h.state.apply_pointer_motion((20.0, 40.0).into(), 29);
        assert_eq!(
            h.state.pointer_target(),
            Some(SceneTarget::LayerSurface {
                namespace: "waybar".to_owned(),
            })
        );

        // SceneTarget mapping and blocking_modal for exclusive overlay layer surface.
        let (_, _, ov_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_OVERLAY,
                anchor: ANCHOR_TOP | ANCHOR_LEFT,
                size: (400, 300),
                buf_size: (400, 300),
                exclusive_zone: 0,
                kb: KB_EXCLUSIVE,
                namespace: "fuzzel",
            },
        );
        assert_eq!(
            h.state.keyboard_owner(),
            Some(SceneTarget::LayerSurface {
                namespace: "fuzzel".to_owned(),
            })
        );
        assert_eq!(
            h.state.blocking_modal(),
            Some(SceneTarget::LayerSurface {
                namespace: "fuzzel".to_owned(),
            })
        );
        h.state.apply_pointer_motion((20.0, 40.0).into(), 30);
        assert_eq!(
            h.state.pointer_target(),
            Some(SceneTarget::LayerSurface {
                namespace: "fuzzel".to_owned(),
            })
        );

        // Pointer constraints: bounds resolved for layer surface; exclusive blocks others but allows self.
        assert!(h.state.surface_bounds_for_wl(&ov_wl).is_some());
        assert!(h.state.can_activate_pointer_constraint_for(Some(&ov_wl)));
        assert!(!h.state.can_activate_pointer_constraint_for(Some(&win_wl)));
        assert!(!h.state.can_activate_pointer_constraint_for(Some(&p_wl)));

        // Non-matching client popup grab is rejected while exclusive overlay owns seat.
        let seat = client.data.seat.clone().expect("wl_seat");
        let (p2_surf, _, p2_popup, _, p2_plog) =
            client.make_popup(None, (100, 80), (50, 0, 10, 32));
        client.send_ls(&bar_ls, 5, vec![Argument::Object(p2_popup.id())]);
        p2_popup.grab(&seat, 9);
        p2_surf.commit();
        h.pump(&mut client);
        assert_eq!(lock(&p2_plog).done_count, 1);

        // Clean up exclusive surface via non-exclusive update before testing overview chrome toggle.
        let _ = (win_id, bar_wl, ov_wl);
        assert_eq!(
            h.state
                .layer_shell
                .all_surfaces()
                .find(|r| r.namespace == "fuzzel")
                .map(|r| r.current.keyboard_interactivity),
            Some(LayerKeyboardInteractivity::Exclusive)
        );
    }

    #[test]
    fn layer_shell_overview_chrome_four_insets_grab_touch_and_lockdown() {
        let mut h = Harness::new(Size::new(1280, 720));
        let out_id = OutputId::DEFAULT;
        h.state.dispatch(Action::OutputAdded(OutputCoreState {
            id: out_id,
            name: "eDP-1".to_owned(),
            logical_rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::new(32, 40, 16, 24),
            active_workspace: 1,
            prev_workspace: 1,
            mirror_of: None,
            enabled: true,
        }));
        let mut client = h.connect(false);
        let shell = client.bind_layer_shell();
        let (bar_surf, bar_ls, bar_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_TOP,
                anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
                size: (0, 32),
                buf_size: (1280, 32),
                exclusive_zone: 32,
                kb: KB_NONE,
                namespace: "waybar",
            },
        );
        let (_, _, ov_wl) = h.map_layer(
            &mut client,
            &shell,
            LayerSpec {
                layer: LAYER_OVERLAY,
                anchor: ANCHOR_TOP | ANCHOR_RIGHT,
                size: (100, 100),
                buf_size: (100, 100),
                exclusive_zone: 0,
                kb: KB_NONE,
                namespace: "osd",
            },
        );
        let (p_surf, p_xsurf, p_popup, p_slog, _) =
            client.make_popup(None, (150, 90), (10, 0, 10, 32));
        client.send_ls(&bar_ls, 5, vec![Argument::Object(p_popup.id())]);
        h.pump(&mut client);
        let p_wl = h.attach_and_map_popup(&mut client, &p_surf, &p_xsurf, &p_slog, (150, 90));

        // 4-edge insets applied when overview_show_top_chrome is true, zeroed when false.
        h.state.dispatch(Action::SetOutputInsets {
            output: out_id,
            insets: OutputInsets::new(32, 40, 16, 24),
        });
        let vp_shown = h.state.overview_viewport_rect(h.state.core.overview());
        assert_eq!(vp_shown.x, 16.0);
        assert_eq!(vp_shown.width, 1280.0 - 16.0 - 24.0);
        assert_eq!(
            vp_shown.height,
            720.0 - (32.0 + kylver_core::OVERVIEW_FILTER_HUD_INSET) - 40.0
        );
        assert!(
            h.state
                .overview_chrome_under_point((20.0, 10.0).into())
                .is_some()
        );
        assert!(
            h.state
                .overview_chrome_under_point((20.0, 50.0).into())
                .is_some()
        );
        assert_eq!(
            h.state
                .overview_chrome_under_point((1250.0, 50.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(ov_wl.clone()))
        );

        h.state.core.set_overview_show_top_chrome(false);
        let vp_hidden = h.state.overview_viewport_rect(h.state.core.overview());
        assert_eq!(vp_hidden.x, 0.0);
        assert_eq!(vp_hidden.width, 1280.0);
        assert!(
            h.state
                .overview_chrome_under_point((20.0, 10.0).into())
                .is_none()
        );
        assert!(
            h.state
                .overview_chrome_under_point((20.0, 50.0).into())
                .is_none()
        );
        assert_eq!(
            h.state
                .overview_chrome_under_point((1250.0, 50.0).into())
                .map(|(t, _)| t),
            Some(FocusTarget::LayerSurface(ov_wl.clone()))
        );

        // Clicking visible Overlay chrome in Overview records an input serial for clipboard/grabs.
        h.state.dispatch(Action::OpenOverview);
        h.state.recent_input_serials.clear();
        h.state.apply_pointer_motion((1250.0, 50.0).into(), 40);
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 41);
        assert!(!h.state.recent_input_serials.is_empty());
        h.state
            .apply_pointer_button(BTN_LEFT, ButtonState::Released, 42);

        // Overview tab-indicator click bails out when pointer is over Top/Overlay layer surface.
        h.state.dispatch(Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Cancel,
        });
        h.state.apply_pointer_motion((20.0, 10.0).into(), 42);
        assert!(
            !h.state
                .try_handle_tab_indicator_click(BTN_LEFT, SERIAL_COUNTER.next_serial())
        );
        h.state.dispatch(Action::OpenOverview);

        // Touch grab rooted at LayerSurface is preserved in Overview touch down.
        let touch = h.state.touch.clone();
        touch.set_grab(
            &mut h.state,
            StubTouchGrab(TouchGrabStartData {
                focus: Some((
                    FocusTarget::LayerSurface(ov_wl.clone()),
                    (1180.0, 0.0).into(),
                )),
                slot: TouchSlot::from(Some(0)),
                location: (1250.0, 50.0).into(),
            }),
            SERIAL_COUNTER.next_serial(),
        );
        h.state
            .handle_touch_down(TouchSlot::from(Some(1)), (100.0, 400.0).into(), 43);
        assert!(h.state.core.is_overview_active());
        assert_eq!(
            h.state.active_touch_points.get(&TouchSlot::from(Some(1))),
            Some(&FocusTarget::LayerSurface(ov_wl))
        );
        touch.unset_grab(&mut h.state);

        // Subsurface touch slot is pruned when root surface ID is passed to prune_touch_points_for_surface.
        let sub_client = client.create_surface();
        let sub = client
            .data
            .subcompositor
            .as_ref()
            .expect("subcompositor")
            .get_subsurface(&sub_client, &bar_surf, &client.qh(), ());
        sub_client.commit();
        bar_surf.commit();
        h.pump(&mut client);
        let sub_wl = h.server_surface(&client, &sub_client);
        assert!(
            under_from_surface_tree(&bar_wl, (5.0, 5.0).into(), (0, 0), WindowSurfaceType::ALL)
                .is_some()
        );
        h.state
            .active_touch_points
            .insert(TouchSlot::from(Some(7)), FocusTarget::LayerSurface(sub_wl));
        h.state.prune_touch_points_for_surface(&bar_wl.id());
        assert!(
            !h.state
                .active_touch_points
                .contains_key(&TouchSlot::from(Some(7)))
        );
        drop(sub);

        // enforce_lock_entry_lockdown dismisses layer-shell popups and clears layer focus.
        assert!(h.state.popups.find_popup(&p_wl).is_some());
        h.state.keyboard.clone().set_focus(
            &mut h.state,
            Some(FocusTarget::LayerSurface(bar_wl)),
            Serial::from(1),
        );
        h.state.enforce_lock_entry_lockdown();
        assert!(h.state.popups.find_popup(&p_wl).is_none());
        assert!(h.state.keyboard.current_focus().is_none());
    }
}
