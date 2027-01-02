// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::{ActiveGrab, CompositorState, OutputId, Rect, WindowId, WindowPose};

mod frame;
mod slide;
mod window;
use window::Motion;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringConfig {
    pub geometry_omega: f32,
    pub visual_omega: f32,
    pub overview_omega: f32,
    pub workspace_slide_omega: f32,
    pub workspace_slide_gap: f32,
    pub position_epsilon: f32,
    pub velocity_epsilon: f32,
    pub scalar_epsilon: f32,
    pub scalar_velocity_epsilon: f32,
}

impl Default for SpringConfig {
    fn default() -> Self {
        Self {
            geometry_omega: 28.0,
            visual_omega: 32.0,
            overview_omega: 30.0,
            workspace_slide_omega: 26.0,
            workspace_slide_gap: 24.0,
            position_epsilon: 0.25,
            velocity_epsilon: 1.0,
            scalar_epsilon: 0.001,
            scalar_velocity_epsilon: 0.01,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReconciledWindow {
    pub id: WindowId,
    pub workspace: u32,
    pub pose: WindowPose,
    pub outgoing: bool,
    pub in_overview: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransitionSlot {
    workspace: u32,
    slot_index: i32,
    in_overview: bool,
}

#[derive(Debug, Clone)]
struct WorkspaceSlide {
    slots: Vec<TransitionSlot>,
    active_slot_index: i32,
    camera_y: SpringScalar,
    stride: f32,
}

const MAX_TRANSITION_SLOTS: usize = 4;
const SLOT_OFFSCREEN_CULL_MARGIN: f32 = 64.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpringScalar {
    pub value: f32,
    pub velocity: f32,
}

impl SpringScalar {
    #[must_use]
    pub const fn new(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
        }
    }

    pub fn snap(&mut self, target: f32) {
        self.value = target;
        self.velocity = 0.0;
    }

    pub fn step(
        &mut self,
        target: f32,
        omega: f32,
        dt_secs: f32,
        pos_eps: f32,
        vel_eps: f32,
    ) -> bool {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return (self.value - target).abs() > pos_eps || self.velocity.abs() > vel_eps;
        }

        let d0 = self.value - target;
        let v0 = self.velocity;

        if d0.abs() <= pos_eps && v0.abs() <= vel_eps {
            self.value = target;
            self.velocity = 0.0;
            return false;
        }

        let decay = (-omega * dt_secs).exp();
        let c1 = d0;
        let c2 = v0 + omega * d0;

        let disp = (c1 + c2 * dt_secs) * decay;
        let vel = (c2 - omega * (c1 + c2 * dt_secs)) * decay;

        self.value = target + disp;
        self.velocity = vel;

        if disp.abs() <= pos_eps && vel.abs() <= vel_eps {
            self.value = target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct StepStatus {
    any_active: bool,
    scale_active: bool,
    changed: bool,
}

#[derive(Debug, Clone)]
struct AnimatedWindow {
    workspace: u32,
    x: SpringScalar,
    y: SpringScalar,
    width: SpringScalar,
    height: SpringScalar,
    scale: SpringScalar,
    scale_x: SpringScalar,
    scale_y: SpringScalar,
    rotation: SpringScalar,
    rotate_x: SpringScalar,
    rotate_y: SpringScalar,
    inv_perspective: SpringScalar,
    opacity: SpringScalar,
    geometry_animating: bool,
    pose: WindowPose,
}

#[derive(Debug, Clone, Default)]
pub struct SpringReconciler {
    config: SpringConfig,
    windows: BTreeMap<WindowId, AnimatedWindow>,
    animating: bool,
    last_focused_output: Option<OutputId>,
    last_active_workspace: Option<u32>,
    last_overview_active: bool,
    last_output_height: i32,
    workspace_slide: Option<WorkspaceSlide>,
    overview_scroll_x: SpringScalar,
    overview_scroll_y: SpringScalar,
    scale_animating: bool,
    geometry_revision: u64,
}

impl SpringReconciler {
    #[must_use]
    pub const fn new(config: SpringConfig) -> Self {
        Self {
            config,
            windows: BTreeMap::new(),
            animating: false,
            last_focused_output: None,
            last_active_workspace: None,
            last_overview_active: false,
            last_output_height: 0,
            workspace_slide: None,
            overview_scroll_x: SpringScalar::new(0.0),
            overview_scroll_y: SpringScalar::new(0.0),
            scale_animating: false,
            geometry_revision: 0,
        }
    }

    #[must_use]
    pub const fn overview_scroll_offset(&self) -> (f32, f32) {
        (self.overview_scroll_x.value, self.overview_scroll_y.value)
    }

    #[must_use]
    pub const fn geometry_revision(&self) -> u64 {
        self.geometry_revision
    }

    #[must_use]
    pub const fn is_animating(&self) -> bool {
        self.animating
    }

    #[must_use]
    pub const fn is_workspace_sliding(&self) -> bool {
        self.workspace_slide.is_some()
    }

    #[must_use]
    pub const fn is_scale_animating(&self) -> bool {
        self.scale_animating
    }

    #[must_use]
    pub fn is_window_geometry_animating(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.geometry_animating)
    }

    #[must_use]
    pub const fn config(&self) -> SpringConfig {
        self.config
    }

    pub fn set_config(&mut self, config: SpringConfig) {
        self.config = config;
    }

    fn showing_overview(&self) -> bool {
        self.last_overview_active && self.workspace_slide.is_none()
    }

    fn slot_offset_y(&self, workspace: u32) -> f32 {
        let Some(slide) = &self.workspace_slide else {
            return 0.0;
        };
        slide
            .slots
            .iter()
            .find(|s| s.workspace == workspace)
            .map_or(0.0, |slot| slide.offset(slot))
    }

    #[must_use]
    pub fn visual_pose_ref(&self, id: WindowId) -> Option<(&WindowPose, f32, f32)> {
        let anim = self.windows.get(&id)?;
        if self.showing_overview() {
            Some((
                &anim.pose,
                -self.overview_scroll_x.value,
                -self.overview_scroll_y.value,
            ))
        } else {
            Some((&anim.pose, 0.0, self.slot_offset_y(anim.workspace)))
        }
    }

    #[must_use]
    pub fn active_workspace_offset_y(&self) -> f32 {
        self.last_active_workspace
            .map_or(0.0, |ws| self.slot_offset_y(ws))
    }

    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        let (pose_ref, offset_x, offset_y) = self.visual_pose_ref(id)?;
        let mut pose = pose_ref.clone();
        pose.rect.x += offset_x;
        pose.rect.y += offset_y;
        Some(pose)
    }

    #[must_use]
    pub fn visual_scale(&self, id: WindowId) -> Option<f32> {
        self.windows.get(&id).map(|w| w.pose.scale)
    }

    #[must_use]
    pub fn visible_windows(&self, state: &CompositorState) -> Vec<ReconciledWindow> {
        let active_ws = state.active_workspace();
        let mut out = Vec::with_capacity(self.windows.len());

        if state.is_overview_active() {
            self.collect_overview(state, &mut out);
        } else if let Some(slide) = &self.workspace_slide {
            self.collect_slide(state, slide, &mut out);
        } else {
            self.collect_desktop(state, active_ws, &mut out);
        }

        out.sort_by_key(|w| (!w.outgoing, w.pose.z_index, w.id));
        out
    }

    fn collect_overview(&self, state: &CompositorState, out: &mut Vec<ReconciledWindow>) {
        let overview_all = &state.overview().all_items;
        let scroll_x = self.overview_scroll_x.value;
        let scroll_y = self.overview_scroll_y.value;
        for (&id, anim) in &self.windows {
            if !overview_all.contains(&id) {
                continue;
            }
            let Some(win) = state.window(id) else {
                continue;
            };
            let mut pose = anim.pose.clone();
            pose.rect.x -= scroll_x;
            pose.rect.y -= scroll_y;
            out.push(ReconciledWindow {
                id,
                workspace: win.workspace,
                pose,
                outgoing: false,
                in_overview: true,
            });
        }
    }

    fn collect_slide(
        &self,
        state: &CompositorState,
        slide: &WorkspaceSlide,
        out: &mut Vec<ReconciledWindow>,
    ) {
        let active_output = state.focused_output();
        let active_ws = state.active_workspace();
        let cull_limit = slide.stride + SLOT_OFFSCREEN_CULL_MARGIN;
        for (&id, anim) in &self.windows {
            let Some(win) = state.window(id) else {
                continue;
            };
            if win.is_hidden() || win.output != active_output {
                continue;
            }
            let Some(slot) = slide.slots.iter().find(|s| s.workspace == anim.workspace) else {
                continue;
            };
            let offset_y = slide.offset(slot);
            if offset_y.abs() >= cull_limit {
                continue;
            }
            let mut pose = anim.pose.clone();
            pose.rect.y += offset_y;
            out.push(ReconciledWindow {
                id,
                workspace: anim.workspace,
                pose,
                outgoing: anim.workspace != active_ws,
                in_overview: slot.in_overview,
            });
        }
    }

    fn collect_desktop(
        &self,
        state: &CompositorState,
        active_ws: u32,
        out: &mut Vec<ReconciledWindow>,
    ) {
        let active_output = state.focused_output();
        for (&id, anim) in &self.windows {
            if anim.workspace != active_ws {
                continue;
            }
            if state.window(id).is_some_and(|w| {
                !w.is_hidden() && w.output == active_output && w.workspace == active_ws
            }) {
                out.push(ReconciledWindow {
                    id,
                    workspace: active_ws,
                    pose: anim.pose.clone(),
                    outgoing: false,
                    in_overview: false,
                });
            }
        }
    }

    pub fn reconcile(&mut self, state: &CompositorState, dt_secs: f32) -> bool {
        self.reconcile_with_animations(state, dt_secs, true)
    }

    pub fn reconcile_with_animations(
        &mut self,
        state: &CompositorState,
        dt_secs: f32,
        animations_enabled: bool,
    ) -> bool {
        self.advance_frame(state, dt_secs, animations_enabled)
    }

    pub fn snap_window_rect(&mut self, id: WindowId, target: &WindowPose) -> bool {
        let Some(anim) = self.windows.get_mut(&id) else {
            return false;
        };
        let changed = anim.snap_rect_to(target);
        if changed {
            self.geometry_revision = self.geometry_revision.wrapping_add(1);
        }
        changed
    }

    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let in_overview = self.showing_overview();
        let active_ws = self.last_active_workspace;
        let (local_query_x, local_query_y) = if in_overview {
            (
                px + self.overview_scroll_x.value,
                py + self.overview_scroll_y.value,
            )
        } else {
            (px, py - self.active_workspace_offset_y())
        };

        let mut best: Option<((i32, WindowId), f32, f32)> = None;
        for (&id, anim) in &self.windows {
            if !in_overview && !active_ws.is_none_or(|ws| anim.workspace == ws) {
                continue;
            }
            if anim.ignores_pointer() {
                continue;
            }
            let key = (anim.pose.z_index, id);
            if best.is_some_and(|(best_key, _, _)| best_key >= key) {
                continue;
            }
            if let Some((lx, ly)) = anim.pose.hit_test_local(local_query_x, local_query_y) {
                best = Some((key, lx, ly));
            }
        }
        best.map(|((_, id), lx, ly)| (id, lx, ly))
    }
}

fn should_snap_window(
    grab: Option<&ActiveGrab>,
    id: WindowId,
    is_floating: bool,
    snap_tiled_springs: bool,
) -> bool {
    if snap_tiled_springs && !is_floating {
        return true;
    }
    match grab {
        Some(ActiveGrab::Move { window, .. }) => *window == id,
        Some(ActiveGrab::Resize {
            window,
            floating_mode: true,
            ..
        }) => *window == id,
        Some(ActiveGrab::Resize {
            floating_mode: false,
            ..
        }) => !is_floating,
        None => false,
    }
}

#[cfg(test)]
mod tests;
