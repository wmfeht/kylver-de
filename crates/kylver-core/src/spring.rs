//! Critically damped analytical spring reconciler driving `current_visual_state` toward
//! `DesiredState` while snapping 1:1 during active pointer drags and resizes.

use std::collections::BTreeMap;

use crate::{ActiveGrab, CompositorState, Rect, WindowId, WindowPose};

/// Configuration for critically damped motion springs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringConfig {
    /// Angular frequency `omega` in rad/s for position & size springs (`2π / response_secs`).
    /// Higher values feel snappier; `28.0` rad/s corresponds to ~220 ms response time.
    pub geometry_omega: f32,
    /// Angular frequency `omega` in rad/s for scale, rotation, and opacity springs.
    pub visual_omega: f32,
    /// Unified angular frequency `omega` in rad/s used for `x`, `y`, and `scale` during
    /// overview zoom-in / zoom-out transitions so trajectories stay straight without curved wobble.
    pub overview_omega: f32,
    /// Angular frequency `omega` in rad/s for vertical workspace slide transitions.
    /// Default `26.0` rad/s (~240 ms critically damped settle, zero overshoot).
    pub workspace_slide_omega: f32,
    /// Vertical gap in logical pixels inserted between adjacent workspaces during slide
    /// transitions (`stride = output_size.height + workspace_slide_gap`).
    pub workspace_slide_gap: f32,
    /// Position/size settling threshold in logical pixels.
    pub position_epsilon: f32,
    /// Position/size velocity settling threshold in logical pixels/sec.
    pub velocity_epsilon: f32,
    /// Unitless (scale/opacity/rotation) settling threshold.
    pub scalar_epsilon: f32,
    /// Unitless velocity settling threshold.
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

/// Composed render-ready window pose returned by [`SpringReconciler::visible_windows`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReconciledWindow {
    /// Managed window identifier.
    pub id: WindowId,
    /// 1-based workspace ID owning this window.
    pub workspace: u32,
    /// Live visual pose with the workspace slot's vertical slide `offset_y` already applied.
    pub pose: WindowPose,
    /// `true` when this window belongs to an outgoing workspace sliding off-screen.
    pub outgoing: bool,
    /// `true` when this window's workspace slot is rendered in overview presentation
    /// (controls overview label pill rendering per slot).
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

/// Scalar critically damped spring state `(value, velocity)` stepped with exact closed-form math.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpringScalar {
    /// Current animated value.
    pub value: f32,
    /// Current velocity in units per second.
    pub velocity: f32,
}

impl SpringScalar {
    /// Creates a spring resting at `value` with zero velocity.
    #[must_use]
    pub const fn new(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
        }
    }

    /// Snaps immediately to `target` with zero velocity (used for 1:1 live drags/resizes).
    pub fn snap(&mut self, target: f32) {
        self.value = target;
        self.velocity = 0.0;
    }

    /// Advances the critically damped spring toward `target` over `dt_secs` using the exact
    /// closed-form solution (unconditionally stable for any `dt_secs >= 0`, zero overshoot).
    ///
    /// Returns `true` if the spring is still animating, or `false` once snapped to rest.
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
}

#[derive(Debug, Clone)]
struct AnimatedWindow {
    workspace: u32,
    x: SpringScalar,
    y: SpringScalar,
    width: SpringScalar,
    height: SpringScalar,
    scale: SpringScalar,
    rotation: SpringScalar,
    opacity: SpringScalar,
    pose: WindowPose,
}

impl AnimatedWindow {
    /// Initializes a newly opened window at its target rect with a subtle pop-in spring
    /// (scale `0.94 -> target`, opacity `0.0 -> target`) so it never flies in from `(0, 0)`.
    fn spawn(workspace: u32, target: &WindowPose) -> Self {
        let mut initial_pose = target.clone();
        initial_pose.scale = (target.scale * 0.94).max(0.1);
        initial_pose.opacity = 0.0;

        Self {
            workspace,
            x: SpringScalar::new(target.rect.x),
            y: SpringScalar::new(target.rect.y),
            width: SpringScalar::new(target.rect.width),
            height: SpringScalar::new(target.rect.height),
            scale: SpringScalar::new(initial_pose.scale),
            rotation: SpringScalar::new(target.rotation),
            opacity: SpringScalar::new(0.0),
            pose: initial_pose,
        }
    }

    /// Initializes a window already snapped to `target` at full target scale and opacity (used
    /// for incoming workspaces sliding in as a rigid plane and reduced-motion mode).
    fn snapped(workspace: u32, target: &WindowPose) -> Self {
        Self {
            workspace,
            x: SpringScalar::new(target.rect.x),
            y: SpringScalar::new(target.rect.y),
            width: SpringScalar::new(target.rect.width),
            height: SpringScalar::new(target.rect.height),
            scale: SpringScalar::new(target.scale),
            rotation: SpringScalar::new(target.rotation),
            opacity: SpringScalar::new(target.opacity),
            pose: target.clone(),
        }
    }

    fn snap(&mut self, target: &WindowPose) {
        self.x.snap(target.rect.x);
        self.y.snap(target.rect.y);
        self.width.snap(target.rect.width);
        self.height.snap(target.rect.height);
        self.scale.snap(target.scale);
        self.rotation.snap(target.rotation);
        self.opacity.snap(target.opacity);
        self.pose = target.clone();
    }

    fn step(
        &mut self,
        target: &WindowPose,
        cfg: SpringConfig,
        dt_secs: f32,
        use_overview_omega: bool,
    ) -> StepStatus {
        let pos_omega = if use_overview_omega {
            cfg.overview_omega
        } else {
            cfg.geometry_omega
        };
        let scale_omega = if use_overview_omega {
            cfg.overview_omega
        } else {
            cfg.visual_omega
        };

        let mut active = false;
        active |= self.x.step(
            target.rect.x,
            pos_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        active |= self.y.step(
            target.rect.y,
            pos_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        active |= self.width.step(
            target.rect.width,
            cfg.geometry_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        active |= self.height.step(
            target.rect.height,
            cfg.geometry_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        let scale_active = self.scale.step(
            target.scale,
            scale_omega,
            dt_secs,
            cfg.scalar_epsilon,
            cfg.scalar_velocity_epsilon,
        );
        active |= scale_active;
        active |= self.rotation.step(
            target.rotation,
            cfg.visual_omega,
            dt_secs,
            cfg.scalar_epsilon,
            cfg.scalar_velocity_epsilon,
        );
        active |= self.opacity.step(
            target.opacity,
            cfg.visual_omega,
            dt_secs,
            cfg.scalar_epsilon,
            cfg.scalar_velocity_epsilon,
        );

        self.pose = WindowPose {
            rect: Rect::new(
                self.x.value,
                self.y.value,
                self.width.value.max(1.0),
                self.height.value.max(1.0),
            ),
            scale: self.scale.value.max(0.05),
            anchor: target.anchor,
            rotation: self.rotation.value,
            z_index: target.z_index,
            opacity: self.opacity.value.clamp(0.0, 1.0),
            decorations: target.decorations,
            hidden: target.hidden,
            hover_focusable: target.hover_focusable,
            tab_strip: target.tab_strip.clone(),
        };

        StepStatus {
            any_active: active,
            scale_active,
        }
    }
}

/// Continuously reconciles `current_visual_state` toward [`CompositorState`]'s `desired_pose`s
/// using critically damped springs, snapping 1:1 for windows under active direct pointer grabs
/// and driving smooth vertical slide transitions across workspace switches.
#[derive(Debug, Clone, Default)]
pub struct SpringReconciler {
    config: SpringConfig,
    windows: BTreeMap<WindowId, AnimatedWindow>,
    animating: bool,
    last_active_workspace: Option<u32>,
    last_overview_active: bool,
    last_output_height: i32,
    workspace_slide: Option<WorkspaceSlide>,
    scale_animating: bool,
}

impl SpringReconciler {
    /// Creates a new reconciler with the given [`SpringConfig`].
    #[must_use]
    pub const fn new(config: SpringConfig) -> Self {
        Self {
            config,
            windows: BTreeMap::new(),
            animating: false,
            last_active_workspace: None,
            last_overview_active: false,
            last_output_height: 0,
            workspace_slide: None,
            scale_animating: false,
        }
    }

    /// Returns `true` if any window or workspace slide still has active unsettled spring motion.
    #[must_use]
    pub const fn is_animating(&self) -> bool {
        self.animating
    }

    /// Returns `true` while a vertical workspace slide transition is actively in flight.
    #[must_use]
    pub const fn is_workspace_sliding(&self) -> bool {
        self.workspace_slide.is_some()
    }

    /// Returns `true` if any window still has an active unsettled `scale` spring.
    #[must_use]
    pub const fn is_scale_animating(&self) -> bool {
        self.scale_animating
    }

    /// Returns the active [`SpringConfig`].
    #[must_use]
    pub const fn config(&self) -> SpringConfig {
        self.config
    }

    /// Updates the [`SpringConfig`] (e.g. from semantic `motion.*` token reloads).
    pub fn set_config(&mut self, config: SpringConfig) {
        self.config = config;
    }

    fn slot_offset_y(&self, workspace: u32) -> f32 {
        let Some(slide) = &self.workspace_slide else {
            return 0.0;
        };
        slide
            .slots
            .iter()
            .find(|s| s.workspace == workspace)
            .map_or(0.0, |slot| {
                slot.slot_index as f32 * slide.stride - slide.camera_y.value
            })
    }

    /// Returns the current reconciled visual [`WindowPose`] for `id`, including any active
    /// workspace slide vertical offset, if tracked.
    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        let anim = self.windows.get(&id)?;
        let mut pose = anim.pose.clone();
        pose.rect.y += self.slot_offset_y(anim.workspace);
        Some(pose)
    }

    /// Returns the current reconciled visual `scale` for `id` without cloning its [`WindowPose`].
    #[must_use]
    pub fn visual_scale(&self, id: WindowId) -> Option<f32> {
        self.windows.get(&id).map(|w| w.pose.scale)
    }

    /// Returns all on-screen windows across the active workspace and any transitioning outgoing
    /// workspace slots, with each slot's vertical slide `offset_y` already applied to `pose.rect.y`.
    ///
    /// Slots completely off-screen (`|offset_y| >= stride + 64.0`) are skipped. Returned entries
    /// are sorted back-to-front with outgoing slots ordered before the active slot
    /// (`(!outgoing, pose.z_index, id)`).
    #[must_use]
    pub fn visible_windows(&self, state: &CompositorState) -> Vec<ReconciledWindow> {
        let active_ws = state.active_workspace();
        let mut out = Vec::with_capacity(self.windows.len());

        if let Some(slide) = &self.workspace_slide {
            let cull_limit = slide.stride + SLOT_OFFSCREEN_CULL_MARGIN;
            for (&id, anim) in &self.windows {
                if state.window(id).is_none() {
                    continue;
                }
                let Some(slot) = slide.slots.iter().find(|s| s.workspace == anim.workspace) else {
                    continue;
                };
                let offset_y = slot.slot_index as f32 * slide.stride - slide.camera_y.value;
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
        } else {
            let in_overview = state.is_overview_active();
            for (&id, anim) in &self.windows {
                if anim.workspace == active_ws
                    && state.window(id).is_some_and(|w| w.workspace == active_ws)
                {
                    out.push(ReconciledWindow {
                        id,
                        workspace: active_ws,
                        pose: anim.pose.clone(),
                        outgoing: false,
                        in_overview,
                    });
                }
            }
        }

        out.sort_by_key(|w| (!w.outgoing, w.pose.z_index, w.id));
        out
    }

    /// Advances all window springs and any active workspace slide by `dt_secs` toward `state`'s
    /// desired poses with animations enabled.
    ///
    /// See [`Self::reconcile_with_animations`] for full snapping and workspace slide semantics.
    ///
    /// Returns `true` if any spring remains in motion after this step.
    pub fn reconcile(&mut self, state: &CompositorState, dt_secs: f32) -> bool {
        self.reconcile_with_animations(state, dt_secs, true)
    }

    /// Advances all window springs and any active workspace slide by `dt_secs` toward `state`'s
    /// desired poses.
    ///
    /// When `animations_enabled` is `false` (reduced motion), workspace slides and window springs
    /// snap immediately to their target poses.
    ///
    /// Windows currently under direct pointer manipulation or layout-requested 1:1 snap
    /// (`state.snap_tiled_springs()`) snap immediately with zero spring lag:
    /// - During [`ActiveGrab::Move`], the grabbed window snaps 1:1 while other windows still spring.
    /// - During [`ActiveGrab::Resize`] in floating mode, the resized window snaps 1:1.
    /// - During [`ActiveGrab::Resize`] in tiled mode, all tiled windows snap 1:1 so dividers stay
    ///   locked to the cursor.
    /// - When `state.snap_tiled_springs()` is `true` (e.g. during live touchpad swipe or
    ///   plugin-driven live resize), all tiled windows snap 1:1.
    /// - When `state.is_overview_active()` or any active-workspace window's scale differs from
    ///   `1.0`, `x`, `y`, and `scale` all advance with [`SpringConfig::overview_omega`] uniformly
    ///   so zoom transitions follow straight, wobble-free paths.
    ///
    /// Returns `true` if any spring remains in motion after this step.
    pub fn reconcile_with_animations(
        &mut self,
        state: &CompositorState,
        dt_secs: f32,
        animations_enabled: bool,
    ) -> bool {
        let clamped_dt = dt_secs.clamp(0.0, 0.05);
        let active_ws = state.active_workspace();
        let now_overview = state.is_overview_active();
        let out_h = state.output_size().height.max(1);
        let stride = out_h as f32 + self.config.workspace_slide_gap.max(0.0);

        // Output height change mid-slide snaps cleanly to avoid stale pixel strides.
        if self.last_output_height != 0 && self.last_output_height != out_h {
            self.workspace_slide = None;
        }
        self.last_output_height = out_h;

        if !animations_enabled {
            self.workspace_slide = None;
        }

        let ws_changed = self
            .last_active_workspace
            .is_some_and(|old_ws| old_ws != active_ws);

        if let Some(old_ws) = self.last_active_workspace
            && old_ws != active_ws
            && animations_enabled
        {
            let step: i32 = if active_ws > old_ws { 1 } else { -1 };
            match &mut self.workspace_slide {
                None => {
                    self.workspace_slide = Some(WorkspaceSlide {
                        slots: vec![
                            TransitionSlot {
                                workspace: old_ws,
                                slot_index: 0,
                                in_overview: self.last_overview_active,
                            },
                            TransitionSlot {
                                workspace: active_ws,
                                slot_index: step,
                                in_overview: now_overview,
                            },
                        ],
                        active_slot_index: step,
                        camera_y: SpringScalar::new(0.0),
                        stride,
                    });
                }
                Some(slide) => {
                    if let Some(old_slot) = slide.slots.iter_mut().find(|s| s.workspace == old_ws) {
                        old_slot.in_overview = self.last_overview_active;
                    }

                    if let Some(existing_pos) =
                        slide.slots.iter().position(|s| s.workspace == active_ws)
                    {
                        let existing_idx = slide.slots[existing_pos].slot_index;
                        let offset_y = existing_idx as f32 * slide.stride - slide.camera_y.value;
                        if offset_y.abs() < slide.stride {
                            // Mid-flight reversal or still on-screen: retarget existing slot.
                            slide.slots[existing_pos].in_overview = now_overview;
                            slide.active_slot_index = existing_idx;
                        } else {
                            // Previously slid completely off-screen: relocate strictly off-screen
                            // relative to `camera_y` so it never collides with an on-screen slot.
                            let new_idx =
                                offscreen_entry_slot(slide.camera_y.value, slide.stride, step);
                            slide
                                .slots
                                .retain(|s| s.workspace == active_ws || s.slot_index != new_idx);
                            if let Some(slot) =
                                slide.slots.iter_mut().find(|s| s.workspace == active_ws)
                            {
                                slot.slot_index = new_idx;
                                slot.in_overview = now_overview;
                            }
                            slide.active_slot_index = new_idx;
                        }
                    } else {
                        let new_idx =
                            offscreen_entry_slot(slide.camera_y.value, slide.stride, step);
                        slide.slots.retain(|s| s.slot_index != new_idx);
                        slide.slots.push(TransitionSlot {
                            workspace: active_ws,
                            slot_index: new_idx,
                            in_overview: now_overview,
                        });
                        slide.active_slot_index = new_idx;
                    }

                    // Keep at most `MAX_TRANSITION_SLOTS` slots, pruning furthest non-active slots.
                    while slide.slots.len() > MAX_TRANSITION_SLOTS {
                        let furthest = slide
                            .slots
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| s.workspace != active_ws)
                            .max_by(|(_, a), (_, b)| {
                                let da = (a.slot_index as f32 * slide.stride
                                    - slide.camera_y.value)
                                    .abs();
                                let db = (b.slot_index as f32 * slide.stride
                                    - slide.camera_y.value)
                                    .abs();
                                da.total_cmp(&db)
                            })
                            .map(|(idx, _)| idx);
                        if let Some(remove_idx) = furthest {
                            slide.slots.remove(remove_idx);
                        } else {
                            break;
                        }
                    }
                }
            }
        } else if let Some(slide) = &mut self.workspace_slide
            && let Some(slot) = slide.slots.iter_mut().find(|s| s.workspace == active_ws)
        {
            slot.in_overview = now_overview;
        }

        // Advance virtual strip camera spring.
        let mut slide_active = false;
        if let Some(slide) = &mut self.workspace_slide {
            let target_y = slide.active_slot_index as f32 * slide.stride;
            slide_active = slide.camera_y.step(
                target_y,
                self.config.workspace_slide_omega,
                clamped_dt,
                self.config.position_epsilon,
                self.config.velocity_epsilon,
            );
            if !slide_active {
                self.workspace_slide = None;
            }
        }

        // Prune closed windows and windows belonging to slots no longer on the strip.
        if let Some(slide) = &self.workspace_slide {
            self.windows.retain(|&id, anim| {
                state.window(id).is_some_and(|w| {
                    w.workspace == active_ws
                        || (w.workspace == anim.workspace
                            && slide.slots.iter().any(|s| s.workspace == w.workspace))
                })
            });
        } else {
            self.windows
                .retain(|&id, _| state.window(id).is_some_and(|w| w.workspace == active_ws));
        }

        let visible_order = state.active_workspace_window_order();
        let use_overview_omega = now_overview
            || visible_order.iter().any(|id| {
                state
                    .window(*id)
                    .is_some_and(|w| (w.desired_pose.scale - 1.0).abs() > 0.005)
            })
            || self
                .windows
                .values()
                .any(|w| w.workspace == active_ws && (w.pose.scale - 1.0).abs() > 0.005);

        let snap_tiled = state.snap_tiled_springs();
        let mut any_active = slide_active;
        let mut any_scale_active = false;
        for &id in &visible_order {
            let Some(win) = state.window(id) else {
                continue;
            };
            let target = &win.desired_pose;
            let snap_now = !animations_enabled
                || should_snap_window(state.active_grab(), id, win.floating, snap_tiled);

            let entry = self.windows.entry(id).or_insert_with(|| {
                if ws_changed || !animations_enabled {
                    AnimatedWindow::snapped(active_ws, target)
                } else {
                    AnimatedWindow::spawn(active_ws, target)
                }
            });

            if entry.workspace != active_ws {
                entry.workspace = active_ws;
                if ws_changed || !animations_enabled {
                    entry.snap(target);
                    continue;
                }
            }

            if snap_now {
                entry.snap(target);
            } else {
                let status = entry.step(target, self.config, clamped_dt, use_overview_omega);
                any_active |= status.any_active;
                any_scale_active |= status.scale_active;
            }
        }

        self.last_active_workspace = Some(active_ws);
        self.last_overview_active = now_overview;
        self.animating = any_active;
        self.scale_animating = any_scale_active;
        any_active
    }

    /// Hit-tests active-workspace reconciled visual poses front-to-back against a logical pointer
    /// coordinate, strictly ignoring outgoing workspace windows, hidden windows (e.g. inactive
    /// tabs), and faded-out windows (`opacity <= 0.01`).
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let active_ws = self.last_active_workspace;
        let offset_y = active_ws.map_or(0.0, |ws| self.slot_offset_y(ws));
        let mut list: Vec<(WindowId, WindowPose)> = self
            .windows
            .iter()
            .filter(|(_, w)| {
                active_ws.is_none_or(|ws| w.workspace == ws)
                    && !w.pose.hidden
                    && w.pose.opacity > 0.01
            })
            .map(|(&id, w)| {
                let mut pose = w.pose.clone();
                pose.rect.y += offset_y;
                (id, pose)
            })
            .collect();
        list.sort_by_key(|(id, pose)| (pose.z_index, *id));
        for (id, pose) in list.into_iter().rev() {
            if let Some((lx, ly)) = pose.hit_test_local(px, py) {
                return Some((id, lx, ly));
            }
        }
        None
    }
}

fn offscreen_entry_slot(camera_y: f32, stride: f32, step: i32) -> i32 {
    let cam_slots = camera_y / stride.max(1.0);
    if step > 0 {
        cam_slots.ceil() as i32 + 1
    } else {
        cam_slots.floor() as i32 - 1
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
mod tests {
    use super::*;
    use crate::{Action, Size, reduce};

    #[test]
    fn critically_damped_spring_converges_monotonically_without_overshoot() {
        let mut spring = SpringScalar::new(0.0);
        let target = 200.0;
        let cfg = SpringConfig::default();

        let mut prev = spring.value;
        for _ in 0..120 {
            let still_going = spring.step(
                target,
                cfg.geometry_omega,
                1.0 / 120.0,
                cfg.position_epsilon,
                cfg.velocity_epsilon,
            );
            assert!(
                spring.value >= prev - 1e-4,
                "spring moved backward: {} -> {}",
                prev,
                spring.value
            );
            assert!(
                spring.value <= target + 1e-3,
                "critically damped spring overshot target: {}",
                spring.value
            );
            prev = spring.value;
            if !still_going {
                break;
            }
        }
        assert_eq!(spring.value, target);
        assert_eq!(spring.velocity, 0.0);
    }

    #[test]
    fn keyboard_resize_springs_smoothly_and_settles_to_idle() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        // Settle initial spawn pop-in.
        for _ in 0..100 {
            if !reconciler.reconcile(&state, 1.0 / 60.0) {
                break;
            }
        }
        assert!(!reconciler.is_animating());
        let before_w = reconciler.visual_pose(w1).expect("w1").rect.width;

        // Keyboard resize (+100px) should spring smoothly rather than teleporting on frame 1.
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 100.0, dy: 0.0 });
        let target_w = state.window(w1).expect("w1").desired_pose.rect.width;

        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let mid_w = reconciler.visual_pose(w1).expect("w1").rect.width;
        assert!(mid_w > before_w && mid_w < target_w);

        // Advances cleanly to settled idle state.
        for _ in 0..120 {
            if !reconciler.reconcile(&state, 1.0 / 60.0) {
                break;
            }
        }
        assert!(!reconciler.is_animating());
        assert_eq!(reconciler.visual_pose(w1).expect("w1").rect.width, target_w);
    }

    #[test]
    fn direct_drag_snaps_one_to_one_then_springs_into_swapped_slot_on_drop() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        for _ in 0..100 {
            reconciler.reconcile(&state, 1.0 / 60.0);
        }

        // Start dragging w2 onto w1: w2 snaps 1:1 with zero spring lag!
        let _ = reduce(
            &mut state,
            Action::BeginMove {
                window: w2,
                pointer: (700.0, 300.0),
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (200.0, 300.0),
            },
        );
        reconciler.reconcile(&state, 1.0 / 60.0);
        let desired_drag = state.window(w2).expect("w2").desired_pose.rect;
        let visual_drag = reconciler.visual_pose(w2).expect("w2").rect;
        assert_eq!(visual_drag, desired_drag);

        // Release drag to swap w2 <-> w1: both windows now spring smoothly to swapped slots!
        let _ = reduce(&mut state, Action::EndGrab);
        let active = reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(active);
        let visual_after_drop = reconciler.visual_pose(w2).expect("w2").rect;
        let desired_after_drop = state.window(w2).expect("w2").desired_pose.rect;
        assert_ne!(visual_after_drop.x, desired_after_drop.x);

        for _ in 0..120 {
            if !reconciler.reconcile(&state, 1.0 / 60.0) {
                break;
            }
        }
        assert!(!reconciler.is_animating());
        assert_eq!(
            reconciler.visual_pose(w2).expect("w2").rect,
            desired_after_drop
        );
    }

    #[test]
    fn direct_tiled_resize_snaps_one_to_one_without_lag() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        for _ in 0..100 {
            reconciler.reconcile(&state, 1.0 / 60.0);
        }

        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (400.0, 300.0),
                edges: None,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (520.0, 300.0),
            },
        );
        reconciler.reconcile(&state, 1.0 / 60.0);

        assert_eq!(
            reconciler.visual_pose(w1).expect("w1").rect,
            state.window(w1).expect("w1").desired_pose.rect
        );
        assert_eq!(
            reconciler.visual_pose(w2).expect("w2").rect,
            state.window(w2).expect("w2").desired_pose.rect
        );
    }

    #[test]
    fn overview_transition_uses_unified_overview_omega_without_curved_wobble() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        // Choose distinct geometry_omega and visual_omega so unified overview_omega is verifiable.
        let cfg = SpringConfig {
            geometry_omega: 16.0,
            visual_omega: 48.0,
            overview_omega: 30.0,
            ..SpringConfig::default()
        };
        let mut reconciler = SpringReconciler::new(cfg);
        for _ in 0..200 {
            if !reconciler.reconcile(&state, 1.0 / 60.0) {
                break;
            }
        }
        assert!(!reconciler.is_animating());

        let start_pose = reconciler.visual_pose(w1).expect("w1");
        let _ = reduce(&mut state, Action::OpenOverview);
        let target_pose = state.window(w1).expect("w1").desired_pose.clone();

        // Advance one frame: x, y, and scale must all cover the exact same normalized progress!
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let mid_pose = reconciler.visual_pose(w1).expect("w1");

        let dx = target_pose.rect.x - start_pose.rect.x;
        let ds = target_pose.scale - start_pose.scale;
        assert!(dx.abs() > 1.0 && ds.abs() > 0.05);
        let progress_x = (mid_pose.rect.x - start_pose.rect.x) / dx;
        let progress_s = (mid_pose.scale - start_pose.scale) / ds;
        assert!(
            (progress_x - progress_s).abs() < 1e-4,
            "x progress ({progress_x}) and scale progress ({progress_s}) must match under unified overview_omega"
        );
    }

    #[test]
    fn reconciler_skips_hidden_windows_in_window_at_and_honors_snap_tiled_springs() {
        use crate::{LayoutEffects, LayoutEngine, LayoutEvent, LayoutInput, LayoutOutput};

        struct HiddenAndSnapLayout {
            hidden_w2: bool,
            offset_x: f32,
        }

        impl LayoutEngine for HiddenAndSnapLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                let mut out = LayoutOutput::new();
                for w in &input.windows {
                    out.insert(
                        w.id,
                        WindowPose {
                            rect: Rect::new(self.offset_x, 0.0, 500.0, 500.0),
                            z_index: if w.id == WindowId(2) { 10 } else { 1 },
                            hidden: self.hidden_w2 && w.id == WindowId(2),
                            ..WindowPose::default()
                        },
                    );
                }
                Ok(out)
            }

            fn on_event(
                &mut self,
                _workspace: u32,
                event: &LayoutEvent,
                _input: &LayoutInput,
            ) -> Result<LayoutEffects, String> {
                if let LayoutEvent::GestureSwipe { dx, .. } = event {
                    self.offset_x += dx;
                    return Ok(LayoutEffects {
                        handled: true,
                        snap_springs: true,
                        ..LayoutEffects::default()
                    });
                }
                Ok(LayoutEffects::default())
            }
        }

        let mut state = CompositorState::new(Size::new(1000, 600));
        let mut engine = HiddenAndSnapLayout {
            hidden_w2: true,
            offset_x: 20.0,
        };
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = crate::reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = crate::reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        for _ in 0..120 {
            if !reconciler.reconcile(&state, 1.0 / 60.0) {
                break;
            }
        }
        // w2 has higher z_index (10 > 1) but is hidden -> window_at must hit w1!
        assert_eq!(
            reconciler.window_at(100.0, 100.0).map(|(id, _, _)| id),
            Some(w1)
        );

        // Live gesture swipe requests snap_springs -> tiled window snaps 1:1 immediately.
        let _ = crate::reduce_with_layout(
            &mut state,
            Action::LayoutGesture {
                phase: crate::GesturePhase::Update,
                fingers: 3,
                dx: 140.0,
                dy: 0.0,
                vx: 0.0,
                vy: 0.0,
            },
            Some(&mut engine),
        );
        assert!(state.snap_tiled_springs());
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert_eq!(reconciler.visual_pose(w1).expect("w1").rect.x, 160.0);
    }

    fn settle(reconciler: &mut SpringReconciler, state: &CompositorState) {
        for _ in 0..240 {
            if !reconciler.reconcile(state, 1.0 / 60.0) {
                break;
            }
        }
    }

    #[test]
    fn workspace_slide_direction_single_stride_and_incoming_snap() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(5));
        let w5 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let cfg = SpringConfig::default();
        let stride = 600.0 + cfg.workspace_slide_gap;
        let mut reconciler = SpringReconciler::new(cfg);
        settle(&mut reconciler, &state);
        assert!(!reconciler.is_workspace_sliding());

        let w1_base_y = state.window(w1).expect("w1").desired_pose.rect.y;
        let w2_base_y = state.window(w2).expect("w2").desired_pose.rect.y;

        // 1 -> 2: WS 1 slides UP (0 -> -stride), WS 2 enters from BOTTOM (+stride -> 0) snapped!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert!(reconciler.reconcile(&state, 0.0));
        assert!(reconciler.is_workspace_sliding());

        let vis_t0 = reconciler.visible_windows(&state);
        assert_eq!(vis_t0.len(), 2);
        // Outgoing slot sorted BEFORE active slot.
        assert_eq!(vis_t0[0].id, w1);
        assert!(vis_t0[0].outgoing);
        assert_eq!(vis_t0[1].id, w2);
        assert!(!vis_t0[1].outgoing);
        // Incoming workspace windows spawn SNAPPED at full scale & opacity!
        assert_eq!(vis_t0[1].pose.scale, 1.0);
        assert_eq!(vis_t0[1].pose.opacity, 1.0);
        assert!((vis_t0[1].pose.rect.y - (w2_base_y + stride)).abs() < 1e-3);

        // Advance one frame: w1 moves UP (< w1_base_y), w2 moves UP (< w2_base_y + stride).
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let p1_mid = reconciler.visual_pose(w1).expect("w1 mid");
        let p2_mid = reconciler.visual_pose(w2).expect("w2 mid");
        assert!(p1_mid.rect.y < w1_base_y);
        assert!(p2_mid.rect.y < w2_base_y + stride && p2_mid.rect.y > w2_base_y);

        // Settle completely -> outgoing WS 1 pruned, idle resumed.
        settle(&mut reconciler, &state);
        assert!(!reconciler.is_workspace_sliding());
        assert!(!reconciler.is_animating());
        assert!(reconciler.visual_pose(w1).is_none());
        let vis_done = reconciler.visible_windows(&state);
        assert_eq!(vis_done.len(), 1);
        assert_eq!(vis_done[0].id, w2);
        assert_eq!(vis_done[0].pose.rect.y, w2_base_y);

        // 2 -> 1: WS 2 slides DOWN (0 -> +stride), WS 1 enters from TOP (-stride -> 0).
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(reconciler.visual_pose(w2).expect("w2 down").rect.y > w2_base_y);
        assert!(reconciler.visual_pose(w1).expect("w1 from top").rect.y < w1_base_y);
        settle(&mut reconciler, &state);

        // Direct jump 1 -> 5 uses a single viewport stride (NOT 4 * stride)!
        let w5_base_y = state.window(w5).expect("w5").desired_pose.rect.y;
        let _ = reduce(&mut state, Action::SwitchWorkspace(5));
        assert!(reconciler.reconcile(&state, 0.0));
        let w5_t0 = reconciler.visual_pose(w5).expect("w5 t0");
        assert!(
            (w5_t0.rect.y - (w5_base_y + stride)).abs() < 1e-3,
            "direct jump 1->5 must start exactly 1 stride away, got {}",
            w5_t0.rect.y - w5_base_y
        );
    }

    #[test]
    fn workspace_slide_mid_flight_continuation_reversal_and_slot_cap() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let mut ids = Vec::new();
        for ws in 1..=5u32 {
            let _ = reduce(&mut state, Action::SwitchWorkspace(ws));
            let id = state.allocate_window_id();
            let _ = reduce(&mut state, Action::WindowAdded { id });
            ids.push(id);
        }
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);

        // Mid-flight continuation: 1 -> 2, advance 3 frames, then 2 -> 3 preserves momentum!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        for _ in 0..3 {
            reconciler.reconcile(&state, 1.0 / 60.0);
        }
        let cam_before = reconciler
            .workspace_slide
            .as_ref()
            .expect("sliding")
            .camera_y;
        assert!(cam_before.value > 0.0 && cam_before.velocity > 0.0);

        let _ = reduce(&mut state, Action::SwitchWorkspace(3));
        reconciler.reconcile(&state, 0.0);
        let cam_after = reconciler
            .workspace_slide
            .as_ref()
            .expect("still sliding")
            .camera_y;
        assert_eq!(cam_after.value, cam_before.value);
        assert_eq!(cam_after.velocity, cam_before.velocity);

        // Mid-flight reversal: 3 -> 2 while still sliding retargets slot 1 smoothly.
        reconciler.reconcile(&state, 1.0 / 60.0);
        let cam_pre_rev = reconciler.workspace_slide.as_ref().expect("slide").camera_y;
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        reconciler.reconcile(&state, 0.0);
        let cam_post_rev = reconciler.workspace_slide.as_ref().expect("slide").camera_y;
        assert_eq!(cam_post_rev.value, cam_pre_rev.value);
        assert_eq!(cam_post_rev.velocity, cam_pre_rev.velocity);
        settle(&mut reconciler, &state);
        assert!(!reconciler.is_workspace_sliding());
        assert_eq!(reconciler.visible_windows(&state)[0].id, ids[1]);

        // Rapid burst across 5 workspaces enforces max 4 transition slots and settles cleanly.
        for ws in [1, 2, 3, 4, 5] {
            let _ = reduce(&mut state, Action::SwitchWorkspace(ws));
            reconciler.reconcile(&state, 1.0 / 60.0);
            if let Some(slide) = &reconciler.workspace_slide {
                assert!(
                    slide.slots.len() <= MAX_TRANSITION_SLOTS,
                    "slot count {} exceeded cap {}",
                    slide.slots.len(),
                    MAX_TRANSITION_SLOTS
                );
            }
        }
        settle(&mut reconciler, &state);
        assert!(!reconciler.is_workspace_sliding());
        assert_eq!(reconciler.visible_windows(&state).len(), 1);
        assert_eq!(reconciler.visible_windows(&state)[0].id, ids[4]);
    }

    #[test]
    fn workspace_slide_overview_parity_and_cancel_across_workspaces() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);

        // Open overview on WS 1 and settle zoom.
        let _ = reduce(&mut state, Action::OpenOverview);
        settle(&mut reconciler, &state);

        // Switch WS 1 -> WS 2 while staying in overview: BOTH slots must have `in_overview == true`.
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let vis_ov = reconciler.visible_windows(&state);
        assert_eq!(vis_ov.len(), 2);
        assert!(vis_ov[0].outgoing && vis_ov[0].in_overview);
        assert!(!vis_ov[1].outgoing && vis_ov[1].in_overview);
        assert!(vis_ov[1].pose.scale < 0.7);
        assert_eq!(vis_ov[1].pose.opacity, 1.0);
        settle(&mut reconciler, &state);

        // Cancel overview on WS 2 -> returns to origin WS 1 (normal desktop):
        // Outgoing WS 2 keeps `in_overview = true`, incoming WS 1 has `in_overview = false`!
        let _ = reduce(&mut state, Action::CloseOverview { confirm: false });
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let vis_cancel = reconciler.visible_windows(&state);
        assert_eq!(vis_cancel.len(), 2);
        assert_eq!(vis_cancel[0].id, w2);
        assert!(vis_cancel[0].outgoing && vis_cancel[0].in_overview);
        assert_eq!(vis_cancel[1].id, w1);
        assert!(!vis_cancel[1].outgoing && !vis_cancel[1].in_overview);
        assert_eq!(vis_cancel[1].pose.scale, 1.0);
    }

    #[test]
    fn workspace_slide_excludes_outgoing_from_hit_test_and_handles_reduced_motion_and_resize() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);

        // Switch 1 -> 2 and advance slightly so w1 occupies top half and w2 occupies bottom half.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        reconciler.reconcile(&state, 1.0 / 60.0);
        reconciler.reconcile(&state, 1.0 / 60.0);

        let p1 = reconciler.visual_pose(w1).expect("w1");
        let p2 = reconciler.visual_pose(w2).expect("w2");

        // Clicking inside outgoing w1 (above w2) must NEVER hit w1!
        let probe_w1_y = (p1.rect.y + 40.0).max(5.0);
        if probe_w1_y < p2.rect.y {
            assert_ne!(
                reconciler.window_at(500.0, probe_w1_y).map(|(id, _, _)| id),
                Some(w1),
                "outgoing workspace window must never be hit-testable"
            );
        }
        // Clicking inside incoming active w2 hits w2 at its live composed coordinates!
        let probe_w2_y = p2.rect.y + 40.0;
        assert_eq!(
            reconciler.window_at(500.0, probe_w2_y).map(|(id, _, _)| id),
            Some(w2)
        );

        // Removing an outgoing window mid-slide prunes it immediately on next reconcile.
        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(reconciler.visual_pose(w1).is_none());
        assert!(
            reconciler
                .visible_windows(&state)
                .iter()
                .all(|w| w.id != w1)
        );

        // Output height change mid-slide snaps cleanly.
        assert!(reconciler.is_workspace_sliding());
        let _ = reduce(&mut state, Action::OutputResized(Size::new(1000, 720)));
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(!reconciler.is_workspace_sliding());

        // Reduced motion (`animations_enabled = false`) snaps workspace switch immediately.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        let animating = reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false);
        assert!(!animating);
        assert!(!reconciler.is_workspace_sliding());
        assert_eq!(reconciler.visible_windows(&state).len(), 1);
        assert_eq!(reconciler.visible_windows(&state)[0].id, w3);
    }

    #[test]
    fn workspace_slide_mid_flight_direction_reversal_never_evicts_visible_slot() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let mut ids = Vec::new();
        for ws in 1..=4u32 {
            let _ = reduce(&mut state, Action::SwitchWorkspace(ws));
            let id = state.allocate_window_id();
            let _ = reduce(&mut state, Action::WindowAdded { id });
            ids.push(id);
        }
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let cfg = SpringConfig::default();
        let stride = 600.0 + cfg.workspace_slide_gap;
        let mut reconciler = SpringReconciler::new(cfg);
        settle(&mut reconciler, &state);

        // Case A: `1 -> 2 -> 3` until `camera_y > stride` (WS 1 is off-screen, WS 2 is visible),
        // then `3 -> 1` (reversal): visible WS 2 must NOT be evicted and WS 1 starts off-screen!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        reconciler.reconcile(&state, 1.0 / 60.0);
        let _ = reduce(&mut state, Action::SwitchWorkspace(3));
        for _ in 0..60 {
            reconciler.reconcile(&state, 1.0 / 60.0);
            if reconciler
                .workspace_slide
                .as_ref()
                .is_some_and(|s| s.camera_y.value > stride + 20.0)
            {
                break;
            }
        }
        let cam_y_a = reconciler
            .workspace_slide
            .as_ref()
            .expect("sliding in case A")
            .camera_y
            .value;
        assert!(
            cam_y_a > stride && cam_y_a < 2.0 * stride,
            "expected camera_y in (stride, 2*stride), got {cam_y_a}"
        );

        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        reconciler.reconcile(&state, 0.0);
        let slide_a = reconciler
            .workspace_slide
            .as_ref()
            .expect("still sliding in case A");
        assert!(
            slide_a.slots.iter().any(|s| s.workspace == 2),
            "visible WS 2 must NOT be evicted on 1 -> 2 -> 3 -> 1"
        );
        let ws1_offset_a = reconciler.slot_offset_y(1);
        assert!(
            ws1_offset_a <= -stride + 1e-3,
            "relocated WS 1 must start strictly off-screen above (<= -{stride}), got {ws1_offset_a}"
        );
        settle(&mut reconciler, &state);

        // Case B: `1 -> 2 -> 4` until `0.5 * stride < camera_y < stride` (WS 2 visible),
        // then `4 -> 3` (new workspace entering from above): visible WS 2 must NOT be evicted
        // and WS 3 must start strictly off-screen (`offset_y <= -stride`)!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        reconciler.reconcile(&state, 1.0 / 60.0);
        let _ = reduce(&mut state, Action::SwitchWorkspace(4));
        for _ in 0..60 {
            reconciler.reconcile(&state, 1.0 / 60.0);
            if reconciler
                .workspace_slide
                .as_ref()
                .is_some_and(|s| s.camera_y.value > 0.6 * stride && s.camera_y.value < stride)
            {
                break;
            }
        }
        let cam_y_b = reconciler
            .workspace_slide
            .as_ref()
            .expect("sliding in case B")
            .camera_y
            .value;
        assert!(
            cam_y_b > 0.5 * stride && cam_y_b < stride,
            "expected camera_y in (0.5*stride, stride), got {cam_y_b}"
        );

        let _ = reduce(&mut state, Action::SwitchWorkspace(3));
        reconciler.reconcile(&state, 0.0);
        let slide_b = reconciler
            .workspace_slide
            .as_ref()
            .expect("still sliding in case B");
        assert!(
            slide_b.slots.iter().any(|s| s.workspace == 2),
            "visible WS 2 must NOT be evicted on 1 -> 2 -> 4 -> 3"
        );
        let ws3_offset_b = reconciler.slot_offset_y(3);
        assert!(
            ws3_offset_b <= -stride + 1e-3,
            "incoming WS 3 must start strictly off-screen above (<= -{stride}), got {ws3_offset_b}"
        );
        settle(&mut reconciler, &state);
        assert_eq!(reconciler.visible_windows(&state)[0].id, ids[2]);
    }

    #[test]
    fn visual_scale_and_is_scale_animating_track_scale_and_settling_frame() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        assert_eq!(reconciler.visual_scale(w1), None);
        assert!(!reconciler.is_scale_animating());

        // Spawn starts at 0.94 -> scale spring is active.
        assert!(reconciler.reconcile(&state, 0.0));
        assert!(reconciler.is_scale_animating());
        assert_eq!(
            reconciler.visual_scale(w1),
            reconciler.visual_pose(w1).map(|p| p.scale)
        );

        // Advance until settled.
        let mut saw_settling_transition = false;
        for _ in 0..200 {
            let was_scale_anim = reconciler.is_scale_animating();
            let active = reconciler.reconcile(&state, 1.0 / 60.0);
            if was_scale_anim && !reconciler.is_scale_animating() {
                saw_settling_transition = true;
                assert_eq!(reconciler.visual_scale(w1), Some(1.0));
            }
            if !active {
                break;
            }
        }
        assert!(saw_settling_transition);
        assert!(!reconciler.is_scale_animating());
        assert_eq!(reconciler.visual_scale(w1), Some(1.0));

        // Pure geometry resize must animate pose WITHOUT marking scale as animating.
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 120.0, dy: 0.0 });
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(reconciler.is_animating());
        assert!(!reconciler.is_scale_animating());

        // Overview zoom-in animates scale and transitions cleanly through its settling frame.
        let _ = reduce(&mut state, Action::OpenOverview);
        let overview_target_scale = state.window(w1).expect("w1").desired_pose.scale;
        assert!(overview_target_scale < 0.95);
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(reconciler.is_scale_animating());
        assert_eq!(
            reconciler.visual_scale(w1),
            reconciler.visual_pose(w1).map(|p| p.scale)
        );

        let mut settled_overview = false;
        for _ in 0..200 {
            let was_scale_anim = reconciler.is_scale_animating();
            reconciler.reconcile(&state, 1.0 / 60.0);
            if was_scale_anim && !reconciler.is_scale_animating() {
                settled_overview = true;
                assert_eq!(reconciler.visual_scale(w1), Some(overview_target_scale));
                break;
            }
        }
        assert!(settled_overview);
        assert!(!reconciler.is_scale_animating());
    }
}
