// SPDX-License-Identifier: MIT

//! Per-surface `wl_output` enter/leave membership, preferred scale/transform propagation, and
//! cursor/pointer output tracking on [`KylverState`].

use std::sync::Mutex;

use kylver_core::{Action, OutputId, Rect, WindowId};
use smithay::{
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_output, wl_surface::WlSurface},
    },
    utils::{Logical, Point},
    wayland::{
        compositor::{SurfaceData, TraversalAction, with_states, with_surface_tree_downward},
        fractional_scale::with_fractional_scale,
    },
};

use crate::{output_registry::ManagedOutput, xwayland::ManagedWindow};

use super::{KylverState, SurfaceOutputState};

pub(super) fn rects_overlap(a: Rect, b: Rect) -> bool {
    let ax1 = a.x + a.width.max(0.0);
    let ay1 = a.y + a.height.max(0.0);
    let bx1 = b.x + b.width.max(0.0);
    let by1 = b.y + b.height.max(0.0);
    let x_overlaps = a.x < bx1 && ax1 > b.x;
    let y_overlaps = a.y < by1 && ay1 > b.y;
    x_overlaps && y_overlaps
}

pub(super) const MAX_PREFERRED_SCALE_120: u32 = 480;

pub(super) fn effective_window_preferred_scale_120(output_scale_120: u32, pose_scale: f32) -> u32 {
    let base = output_scale_120.max(60);
    if !pose_scale.is_finite() || pose_scale <= 1.0 + 1e-3 {
        return base;
    }
    let scaled = (f64::from(base) * f64::from(pose_scale)).round();
    if !scaled.is_finite() {
        return base;
    }
    let clamped = scaled.clamp(f64::from(base), f64::from(MAX_PREFERRED_SCALE_120));
    (clamped as u32).max(base)
}

#[derive(Clone, Copy)]
struct ScaleSyncTarget {
    pose_scale: Option<f32>,
    output_changed: bool,
}

fn resolve_scale_120_for_sync(
    output_scale_120: u32,
    last_scale_120: u32,
    target: ScaleSyncTarget,
) -> u32 {
    match target.pose_scale {
        Some(scale) => effective_window_preferred_scale_120(output_scale_120, scale),
        None if !target.output_changed && last_scale_120 > 0 => {
            last_scale_120.max(output_scale_120)
        }
        None => output_scale_120,
    }
}

pub(super) fn ceil_scale_from_120(scale_120: u32) -> i32 {
    i32::try_from(scale_120.max(60).div_ceil(120).max(1)).unwrap_or(1)
}

pub(super) const fn wl_output_transform_from_quarter_turns(turns: u8) -> wl_output::Transform {
    match turns % 4 {
        1 => wl_output::Transform::_90,
        2 => wl_output::Transform::_180,
        3 => wl_output::Transform::_270,
        _ => wl_output::Transform::Normal,
    }
}

fn is_better_preferred_scale(candidate: (u32, bool), best: Option<(u32, bool, u8)>) -> bool {
    let Some((best_s120, best_focused, _)) = best else {
        return true;
    };
    let (s120, is_focused) = candidate;
    if s120 != best_s120 {
        return s120 > best_s120;
    }
    is_focused && !best_focused
}

fn emit_surface_v6_preferences(
    surface: &WlSurface,
    guard: &mut SurfaceOutputState,
    scale_120: u32,
    transform: u8,
) {
    let ceil_scale = ceil_scale_from_120(scale_120);
    let prev_ceil = if guard.last_scale_120 == 0 {
        0
    } else {
        ceil_scale_from_120(guard.last_scale_120)
    };
    if surface.version() >= 6 {
        if prev_ceil != ceil_scale {
            surface.preferred_buffer_scale(ceil_scale);
        }
        if guard.last_transform != transform {
            surface.preferred_buffer_transform(wl_output_transform_from_quarter_turns(transform));
        }
    }
    guard.last_scale_120 = scale_120;
    guard.last_transform = transform;
}

fn diff_entered_outputs(
    states: &SurfaceData,
    desired: &[OutputId],
) -> (Vec<OutputId>, Vec<OutputId>) {
    states
        .data_map
        .insert_if_missing_threadsafe(|| Mutex::new(SurfaceOutputState::default()));
    let Some(lock) = states.data_map.get::<Mutex<SurfaceOutputState>>() else {
        return (Vec::new(), desired.to_vec());
    };
    let mut guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let to_leave: Vec<OutputId> = guard
        .entered
        .iter()
        .copied()
        .filter(|oid| !desired.contains(oid))
        .collect();
    let to_enter: Vec<OutputId> = desired
        .iter()
        .copied()
        .filter(|oid| !guard.entered.contains(oid))
        .collect();
    guard.entered.clear();
    guard.entered.extend_from_slice(desired);
    (to_leave, to_enter)
}

fn leave_surface_tree_on_output(surface: &WlSurface, output_id: OutputId, output: &Output) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |surf, states, &()| {
            if let Some(lock) = states.data_map.get::<Mutex<SurfaceOutputState>>() {
                let mut guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.entered.retain(|&oid| oid != output_id);
            }
            output.leave(surf);
        },
        |_, _, &()| true,
    );
}

fn leave_window_surfaces_on_output(
    window: &ManagedWindow,
    output_id: OutputId,
    wl_output: &Output,
) {
    let Some(wl) = window.wl_surface() else {
        return;
    };
    leave_surface_tree_on_output(&wl, output_id, wl_output);
    if window.as_wayland().is_none() {
        return;
    }
    for (popup, _) in PopupManager::popups_for_surface(&wl) {
        leave_surface_tree_on_output(popup.wl_surface(), output_id, wl_output);
    }
}

impl KylverState {
    /// Computes the preferred fractional scale (`scale_120`, in 1/120th units) and quarter-turn
    /// transform (`0..=3`) for a surface whose entered outputs are `entered`, falling back to the
    /// focused or primary output when not yet entered.
    pub(super) fn resolve_preferred_scale_and_transform(&self, entered: &[OutputId]) -> (u32, u8) {
        let focused_id = self.core.focused_output();
        let mut best: Option<(u32, bool, u8)> = None;
        for &oid in entered {
            let Some(out) = self.outputs.get(oid).filter(|o| o.is_independent()) else {
                continue;
            };
            let s120 = out.info.scale_120.max(60);
            let is_focused = oid == focused_id;
            if is_better_preferred_scale((s120, is_focused), best) {
                best = Some((s120, is_focused, out.info.transform % 4));
            }
        }
        if let Some((s120, _, transform)) = best {
            return (s120, transform);
        }
        if let Some(fallback) = self.focused_output().or_else(|| self.primary_output()) {
            return (fallback.info.scale_120.max(60), fallback.info.transform % 4);
        }
        (120, 0)
    }

    pub(super) fn is_scale_boost_blocked(&self) -> bool {
        self.core.is_overview_active()
            || self.core.active_grab().is_some()
            || self.core.snap_tiled_springs()
            || self.reconciler.is_workspace_sliding()
            || self.reconciler.is_animating()
    }

    fn settled_window_pose_scale(&self, id: WindowId) -> Option<f32> {
        let window = self.windows.get(&id)?;
        if window.as_wayland().is_none() {
            return Some(1.0);
        }
        if self.is_scale_boost_blocked() || self.reconciler.is_window_geometry_animating(id) {
            return None;
        }
        self.reconciler.visual_pose(id).map(|pose| pose.scale)
    }

    pub(super) fn sync_settled_window_preferred_scales(&self) {
        if self.is_scale_boost_blocked() {
            return;
        }
        for &id in self.windows.keys() {
            if self.reconciler.visual_pose(id).is_some() {
                self.sync_window_output_membership(id);
            }
        }
    }

    /// Synchronizes `wp_fractional_scale_v1::preferred_scale` and (for `wl_surface` v6+)
    /// `wl_surface::preferred_buffer_scale` / `wl_surface::preferred_buffer_transform` for
    /// `surface` using its tracked [`SurfaceOutputState`] entered outputs (falling back to the
    /// focused/primary output if not yet entered).
    pub fn sync_surface_preferred_scale(&self, surface: &WlSurface) {
        let pose_scale = self
            .window_id_for_surface(surface)
            .map_or(Some(1.0), |id| self.settled_window_pose_scale(id));
        let target = ScaleSyncTarget {
            pose_scale,
            output_changed: false,
        };
        with_states(surface, |states| {
            self.sync_surface_preferred_scale_with_states(surface, states, target);
        });
    }

    fn sync_surface_preferred_scale_with_states(
        &self,
        surface: &WlSurface,
        states: &SurfaceData,
        target: ScaleSyncTarget,
    ) {
        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(SurfaceOutputState::default()));
        let scale_120 = if let Some(lock) = states.data_map.get::<Mutex<SurfaceOutputState>>() {
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (output_scale_120, transform) =
                self.resolve_preferred_scale_and_transform(&guard.entered);
            let scale_120 =
                resolve_scale_120_for_sync(output_scale_120, guard.last_scale_120, target);
            emit_surface_v6_preferences(surface, &mut guard, scale_120, transform);
            scale_120
        } else {
            let output_scale_120 = self.resolve_preferred_scale_and_transform(&[]).0;
            resolve_scale_120_for_sync(
                output_scale_120,
                0,
                ScaleSyncTarget {
                    output_changed: true,
                    ..target
                },
            )
        };

        with_fractional_scale(states, |fs| {
            fs.set_preferred_scale(f64::from(scale_120) / 120.0);
        });
    }

    /// Updates `wl_output::enter` / `wl_output::leave` membership and preferred fractional scale /
    /// buffer scale / buffer transform recursively across `surface` and its subsurface tree based
    /// on global logical `bounds` (used for surfaces rendered across every overlapping output, such
    /// as XWayland override-redirect windows and drag-and-drop icons).
    pub fn update_surface_outputs(&mut self, surface: &WlSurface, bounds: Rect) {
        self.sync_surface_outputs_by_bounds(surface, bounds, None);
    }

    pub(crate) fn sync_surface_outputs_for_lock(
        &self,
        surface: &WlSurface,
        _bounds: Rect,
        output_id: OutputId,
    ) {
        self.sync_surface_to_output(surface, output_id);
    }

    pub(super) fn sync_surface_to_output(&self, surface: &WlSurface, output_id: OutputId) {
        let target_id = Some(output_id)
            .filter(|&oid| {
                self.outputs
                    .get(oid)
                    .is_some_and(ManagedOutput::is_independent)
            })
            .or_else(|| self.focused_output().map(|out| out.id))
            .or_else(|| self.primary_output().map(|out| out.id));
        let desired: Vec<OutputId> = target_id.into_iter().collect();
        self.sync_surface_outputs_exact(surface, &desired);
    }

    fn sync_surface_outputs_by_bounds(
        &self,
        surface: &WlSurface,
        bounds: Rect,
        fallback_output: Option<OutputId>,
    ) {
        let mut desired: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|out| out.is_independent() && rects_overlap(bounds, out.logical_rect))
            .map(|out| out.id)
            .collect();
        if desired.is_empty() {
            let fallback = fallback_output
                .filter(|&oid| {
                    self.outputs
                        .get(oid)
                        .is_some_and(ManagedOutput::is_independent)
                })
                .or_else(|| self.focused_output().map(|out| out.id));
            if let Some(oid) = fallback {
                desired.push(oid);
            }
        }
        self.sync_surface_outputs_exact(surface, &desired);
    }

    fn emit_output_membership_diff(
        &self,
        surf: &WlSurface,
        to_leave: &[OutputId],
        to_enter: &[OutputId],
    ) {
        for out in to_leave.iter().filter_map(|&oid| self.outputs.get(oid)) {
            out.wl_output.leave(surf);
        }
        for out in to_enter.iter().filter_map(|&oid| self.outputs.get(oid)) {
            out.wl_output.enter(surf);
        }
    }

    pub(super) fn sync_surface_outputs_exact(&self, surface: &WlSurface, desired: &[OutputId]) {
        self.sync_surface_outputs_exact_with_scale(surface, desired, Some(1.0));
    }

    fn sync_surface_outputs_exact_with_scale(
        &self,
        surface: &WlSurface,
        desired: &[OutputId],
        pose_scale: Option<f32>,
    ) {
        with_surface_tree_downward(
            surface,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |surf, states, &()| {
                let (to_leave, to_enter) = diff_entered_outputs(states, desired);
                let output_changed = !to_leave.is_empty() || !to_enter.is_empty();
                self.emit_output_membership_diff(surf, &to_leave, &to_enter);
                self.sync_surface_preferred_scale_with_states(
                    surf,
                    states,
                    ScaleSyncTarget {
                        pose_scale,
                        output_changed,
                    },
                );
            },
            |_, _, &()| true,
        );
    }

    /// Sends `wl_output::enter` and syncs preferred fractional scale for `surface` (and its
    /// subsurfaces) on the currently focused (or primary) output.
    pub(crate) fn enter_surface_on_focused_output(&self, surface: &WlSurface) {
        if let Some(target) = self.focused_output() {
            self.sync_surface_outputs_exact(surface, &[target.id]);
        }
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` events and preferred fractional scale
    /// for window `id`, its subsurfaces, and its `xdg_popup` children based on its owning output.
    ///
    /// Managed windows and their popups are rendered strictly per output workspace (never drawn on
    /// neighbouring outputs), so membership follows the owning independent output rather than raw
    /// logical rectangle overlap — preventing off-screen scroll columns or overhanging floating
    /// windows from entering an adjacent output and adopting its preferred scale.
    pub fn sync_window_output_membership(&self, id: WindowId) {
        let Some(window) = self.windows.get(&id) else {
            return;
        };
        let Some(wl) = window.wl_surface() else {
            return;
        };
        let target_id = self
            .core
            .output_for_window(id)
            .filter(|&oid| {
                self.outputs
                    .get(oid)
                    .is_some_and(ManagedOutput::is_independent)
            })
            .or_else(|| self.focused_output().map(|out| out.id))
            .or_else(|| self.primary_output().map(|out| out.id));
        let desired: Vec<OutputId> = target_id.into_iter().collect();

        let pose_scale = self.settled_window_pose_scale(id);
        self.sync_surface_outputs_exact_with_scale(&wl, &desired, pose_scale);

        if window.as_wayland().is_some() {
            let popups: Vec<WlSurface> = PopupManager::popups_for_surface(&wl)
                .map(|(popup, _)| popup.wl_surface().clone())
                .collect();
            for popup_wl in popups {
                self.sync_surface_outputs_exact_with_scale(&popup_wl, &desired, pose_scale);
            }
        }
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` membership and preferred fractional
    /// scale for every managed window, its subsurfaces, popups, override-redirect X11 windows,
    /// `kylver_shell_v1` panels, active client cursor surface, and any active DnD preview icon.
    pub fn sync_all_window_output_memberships(&self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.sync_window_output_membership(id);
        }
        for or_win in &self.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface() {
                let bounds = self.x11_surface_logical_rect(or_win);
                self.sync_surface_outputs_by_bounds(&wl, bounds, None);
            }
        }
        self.sync_cursor_output_membership();
        self.sync_dnd_icon_output_membership();
        self.sync_panel_output_memberships();
    }

    /// Synchronizes `wl_output::enter` / `wl_output::leave` membership and preferred fractional
    /// scale / buffer scale / buffer transform for the active client cursor surface (and any
    /// subsurfaces) based on the output under [`Self::pointer_location`].
    pub fn sync_cursor_output_membership(&self) {
        let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status else {
            return;
        };
        if !cursor_surface.is_alive() {
            return;
        }
        let target = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.focused_output())
            .or_else(|| self.primary_output());
        if let Some(out) = target {
            self.sync_surface_outputs_exact(cursor_surface, &[out.id]);
        } else {
            self.leave_surface_tree_all_outputs(cursor_surface);
        }
    }

    fn leave_replaced_cursor_surface(&self, prev: &CursorImageStatus) {
        let CursorImageStatus::Surface(old_surface) = prev else {
            return;
        };
        let kept_same = matches!(
            &self.cursor_status,
            CursorImageStatus::Surface(new_surface) if new_surface == old_surface
        );
        if !kept_same {
            self.leave_surface_tree_all_outputs(old_surface);
        }
    }

    /// Updates [`Self::cursor_status`], leaving all entered outputs on any replaced client cursor
    /// surface and synchronizing output membership and preferred scale for a newly active cursor
    /// surface.
    pub(crate) fn set_cursor_status(&mut self, image: CursorImageStatus) {
        let image = match image {
            CursorImageStatus::Surface(surf) if !surf.is_alive() => {
                CursorImageStatus::default_named()
            }
            other => other,
        };
        let prev = std::mem::replace(&mut self.cursor_status, image);
        self.leave_replaced_cursor_surface(&prev);
        self.sync_cursor_output_membership();
    }

    pub(super) fn leave_surface_tree_all_outputs(&self, surface: &WlSurface) {
        with_surface_tree_downward(
            surface,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |surf, states, &()| {
                let entered: Vec<OutputId> = states
                    .data_map
                    .get::<Mutex<SurfaceOutputState>>()
                    .map(|lock| {
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        std::mem::take(&mut guard.entered)
                    })
                    .unwrap_or_default();
                for oid in entered {
                    if let Some(out) = self.outputs.get(oid) {
                        out.wl_output.leave(surf);
                    }
                }
            },
            |_, _, &()| true,
        );
    }

    pub(super) fn sync_panel_output_memberships(&self) {
        for panel in self.shell.panels() {
            let target = panel
                .effective_output_id()
                .and_then(|oid| self.outputs.get(oid))
                .filter(|out| out.is_independent())
                .or_else(|| self.focused_output())
                .or_else(|| self.primary_output());
            if let Some(out) = target {
                self.sync_surface_outputs_exact(&panel.surface, &[out.id]);
            }
        }
    }

    pub(super) fn sync_dnd_icon_output_membership(&self) {
        let Some(ref icon) = self.dnd_icon else {
            return;
        };
        let target_id = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.focused_output())
            .map(|out| out.id);
        let bounds = Rect::new(
            self.pointer_location.x as f32 + icon.offset.x as f32,
            self.pointer_location.y as f32 + icon.offset.y as f32,
            1.0,
            1.0,
        );
        self.sync_surface_outputs_by_bounds(&icon.surface, bounds, target_id);
    }

    pub(super) fn leave_all_surfaces_on_output(&self, output_id: OutputId, wl_output: &Output) {
        for window in self.windows.values() {
            leave_window_surfaces_on_output(window, output_id, wl_output);
        }
        for or_win in &self.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface() {
                leave_surface_tree_on_output(&wl, output_id, wl_output);
            }
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status {
            leave_surface_tree_on_output(cursor_surface, output_id, wl_output);
        }
        if let Some(ref icon) = self.dnd_icon {
            leave_surface_tree_on_output(&icon.surface, output_id, wl_output);
        }
        for panel in self.shell.panels() {
            leave_surface_tree_on_output(&panel.surface, output_id, wl_output);
        }
        if let Some(lock_entry) = self.session_lock.active_surface_for_output(output_id) {
            leave_surface_tree_on_output(
                lock_entry.lock_surface.wl_surface(),
                output_id,
                wl_output,
            );
        }
    }

    fn can_hover_focus_output(&self) -> bool {
        !self.core.is_overview_active()
            && self.core.active_grab().is_none()
            && !self.pointer.is_grabbed()
            && self.shell.exclusive_keyboard_surface().is_none()
    }

    pub(super) fn sync_pointer_output_focus(&mut self, pos: Point<f64, Logical>) {
        if self.core.is_locked() {
            return;
        }
        if self.dnd_icon.is_some() {
            self.sync_dnd_icon_output_membership();
        }
        if !self.can_hover_focus_output() {
            return;
        }
        if let Some(hovered_id) = self.outputs.output_at_point(pos).map(|out| out.id)
            && hovered_id != self.core.focused_output()
        {
            self.dispatch(Action::FocusOutput { id: hovered_id });
        }
    }
}
