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
    rotation: SpringScalar,
    opacity: SpringScalar,
    geometry_animating: bool,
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
            geometry_animating: (target.scale - initial_pose.scale).abs() > f32::EPSILON,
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
            geometry_animating: false,
            pose: target.clone(),
        }
    }

    /// Initializes an off-workspace or stashed window directly at its target overview square
    /// `(rect, scale)` with `opacity = 0.0` so it fades in smoothly without flying across screen.
    fn spawn_fade_in(workspace: u32, target: &WindowPose) -> Self {
        let mut initial_pose = target.clone();
        initial_pose.opacity = 0.0;
        Self {
            workspace,
            x: SpringScalar::new(target.rect.x),
            y: SpringScalar::new(target.rect.y),
            width: SpringScalar::new(target.rect.width),
            height: SpringScalar::new(target.rect.height),
            scale: SpringScalar::new(target.scale),
            rotation: SpringScalar::new(target.rotation),
            opacity: SpringScalar::new(0.0),
            geometry_animating: false,
            pose: initial_pose,
        }
    }

    fn snap(&mut self, target: &WindowPose) -> bool {
        self.x.snap(target.rect.x);
        self.y.snap(target.rect.y);
        self.width.snap(target.rect.width);
        self.height.snap(target.rect.height);
        self.scale.snap(target.scale);
        self.rotation.snap(target.rotation);
        self.opacity.snap(target.opacity);
        self.geometry_animating = false;
        if self.pose != *target {
            self.pose = target.clone();
            true
        } else {
            false
        }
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

        let mut geom_active = false;
        geom_active |= self.x.step(
            target.rect.x,
            pos_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        geom_active |= self.y.step(
            target.rect.y,
            pos_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        geom_active |= self.width.step(
            target.rect.width,
            cfg.geometry_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        geom_active |= self.height.step(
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
        geom_active |= scale_active;
        geom_active |= self.rotation.step(
            target.rotation,
            cfg.visual_omega,
            dt_secs,
            cfg.scalar_epsilon,
            cfg.scalar_velocity_epsilon,
        );
        self.geometry_animating = geom_active;
        let opacity_active = self.opacity.step(
            target.opacity,
            cfg.visual_omega,
            dt_secs,
            cfg.scalar_epsilon,
            cfg.scalar_velocity_epsilon,
        );
        let active = geom_active || opacity_active;

        let new_rect = Rect::new(
            self.x.value,
            self.y.value,
            self.width.value.max(1.0),
            self.height.value.max(1.0),
        );
        let new_scale = self.scale.value.max(0.05);
        let new_rotation = self.rotation.value;
        let new_opacity = self.opacity.value.clamp(0.0, 1.0);
        let tab_strip_changed = self.pose.tab_strip != target.tab_strip;
        let changed = self.pose.rect != new_rect
            || self.pose.scale != new_scale
            || self.pose.anchor != target.anchor
            || self.pose.rotation != new_rotation
            || self.pose.z_index != target.z_index
            || self.pose.opacity != new_opacity
            || self.pose.decorations != target.decorations
            || self.pose.hidden != target.hidden
            || self.pose.hover_focusable != target.hover_focusable
            || tab_strip_changed;

        if changed {
            self.pose.rect = new_rect;
            self.pose.scale = new_scale;
            self.pose.anchor = target.anchor;
            self.pose.rotation = new_rotation;
            self.pose.z_index = target.z_index;
            self.pose.opacity = new_opacity;
            self.pose.decorations = target.decorations;
            self.pose.hidden = target.hidden;
            self.pose.hover_focusable = target.hover_focusable;
            if tab_strip_changed {
                self.pose.tab_strip = target.tab_strip.clone();
            }
        }

        StepStatus {
            any_active: active,
            scale_active,
            changed,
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
    overview_scroll_x: SpringScalar,
    overview_scroll_y: SpringScalar,
    scale_animating: bool,
    geometry_revision: u64,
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
            overview_scroll_x: SpringScalar::new(0.0),
            overview_scroll_y: SpringScalar::new(0.0),
            scale_animating: false,
            geometry_revision: 0,
        }
    }

    /// Returns the live spring-reconciled overview scroll offset `(scroll_x, scroll_y)` in
    /// logical pixels (`(0.0, 0.0)` when overview is inactive).
    #[must_use]
    pub const fn overview_scroll_offset(&self) -> (f32, f32) {
        (self.overview_scroll_x.value, self.overview_scroll_y.value)
    }

    /// Returns a monotonically increasing revision counter that bumps whenever any reconciled
    /// visual window geometry, pose attribute, visibility set, or workspace slide offset changes.
    ///
    /// Remains strictly unchanged across idle calls when all springs are settled and the
    /// desired state has not changed.
    #[must_use]
    pub const fn geometry_revision(&self) -> u64 {
        self.geometry_revision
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

    /// Returns `true` if window `id` currently has an active unsettled geometry or transform
    /// spring (`x`, `y`, `width`, `height`, `scale`, or `rotation`).
    ///
    /// Pure opacity fades return `false` so resting window content stays locked to the physical
    /// pixel grid while actively moving/resizing/scaling windows interpolate smoothly.
    #[must_use]
    pub fn is_window_geometry_animating(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.geometry_animating)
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

    /// Returns a borrowed reference to the current reconciled visual [`WindowPose`] for `id` along
    /// with its live `(offset_x, offset_y)` translation in logical pixels, without cloning the
    /// pose.
    ///
    /// When overview is active, `(offset_x, offset_y)` is `(-overview_scroll_x, -overview_scroll_y)`;
    /// otherwise it is `(0.0, workspace_slide_offset_y)`. To obtain screen-space coordinates, add
    /// `(offset_x, offset_y)` to `(pose.rect.x, pose.rect.y)`.
    #[must_use]
    pub fn visual_pose_ref(&self, id: WindowId) -> Option<(&WindowPose, f32, f32)> {
        let anim = self.windows.get(&id)?;
        if self.last_overview_active && self.workspace_slide.is_none() {
            Some((
                &anim.pose,
                -self.overview_scroll_x.value,
                -self.overview_scroll_y.value,
            ))
        } else {
            Some((&anim.pose, 0.0, self.slot_offset_y(anim.workspace)))
        }
    }

    /// Returns the vertical workspace slide offset in logical pixels for the currently active
    /// workspace, or `0.0` when idle or before the first reconciliation.
    #[must_use]
    pub fn active_workspace_offset_y(&self) -> f32 {
        self.last_active_workspace
            .map_or(0.0, |ws| self.slot_offset_y(ws))
    }

    /// Returns the current reconciled visual [`WindowPose`] for `id`, including any active
    /// overview scroll offset or workspace slide vertical offset, if tracked.
    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        let (pose_ref, offset_x, offset_y) = self.visual_pose_ref(id)?;
        let mut pose = pose_ref.clone();
        pose.rect.x += offset_x;
        pose.rect.y += offset_y;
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

        if state.is_overview_active() {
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
        } else if let Some(slide) = &self.workspace_slide {
            let cull_limit = slide.stride + SLOT_OFFSCREEN_CULL_MARGIN;
            for (&id, anim) in &self.windows {
                let Some(win) = state.window(id) else {
                    continue;
                };
                if win.stashed {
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
            for (&id, anim) in &self.windows {
                if anim.workspace == active_ws
                    && state
                        .window(id)
                        .is_some_and(|w| !w.stashed && w.workspace == active_ws)
                {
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
        let prev_overview = self.last_overview_active;
        let entering_overview = now_overview && !prev_overview;
        let exiting_overview = prev_overview && !now_overview;
        let slide_was_active = self.workspace_slide.is_some();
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
        let mut geometry_changed = ws_changed || now_overview != prev_overview || slide_was_active;

        if now_overview {
            let origin_ws = state.overview().origin_workspace;
            // Capture any active vertical workspace slide offset BEFORE clearing `workspace_slide`
            // so opening overview mid-slide stays visually continuous on frame 0 with zero jump.
            let prev_slide_y = if entering_overview {
                self.slot_offset_y(origin_ws)
            } else {
                0.0
            };
            // Global overview renders all workspaces + Stash in one scrollable canvas driven by
            // `overview_scroll_x` & `overview_scroll_y` instead of vertical workspace slide slots.
            self.workspace_slide = None;

            let target_sx = state.overview().camera_x;
            let target_sy = state.overview().camera_y;
            let mut scroll_active = false;

            if entering_overview {
                self.overview_scroll_x.snap(target_sx);
                self.overview_scroll_y.snap(target_sy);
                // Keep only `origin_workspace` non-stashed windows so they zoom smoothly from
                // their live desktop pose; shift them into content space at `(target_sx, target_sy)`
                // (folding in any mid-slide `prev_slide_y`) so frame-0 screen position is exact.
                self.windows.retain(|&id, anim| {
                    state
                        .window(id)
                        .is_some_and(|w| !w.stashed && w.workspace == origin_ws)
                        && anim.workspace == origin_ws
                });
                let shift_y = target_sy + prev_slide_y;
                if target_sx != 0.0 || shift_y != 0.0 {
                    for anim in self.windows.values_mut() {
                        anim.x.value += target_sx;
                        anim.y.value += shift_y;
                        anim.pose.rect.x += target_sx;
                        anim.pose.rect.y += shift_y;
                    }
                }
                geometry_changed = true;
            } else if !animations_enabled {
                let sx_changed = (self.overview_scroll_x.value - target_sx).abs() > 1e-5
                    || self.overview_scroll_x.velocity != 0.0;
                let sy_changed = (self.overview_scroll_y.value - target_sy).abs() > 1e-5
                    || self.overview_scroll_y.velocity != 0.0;
                self.overview_scroll_x.snap(target_sx);
                self.overview_scroll_y.snap(target_sy);
                geometry_changed |= sx_changed || sy_changed;
            } else {
                let prev_sx = self.overview_scroll_x.value;
                let prev_sy = self.overview_scroll_y.value;
                scroll_active |= self.overview_scroll_x.step(
                    target_sx,
                    self.config.overview_omega,
                    clamped_dt,
                    self.config.position_epsilon,
                    self.config.velocity_epsilon,
                );
                scroll_active |= self.overview_scroll_y.step(
                    target_sy,
                    self.config.overview_omega,
                    clamped_dt,
                    self.config.position_epsilon,
                    self.config.velocity_epsilon,
                );
                geometry_changed |= scroll_active
                    || self.overview_scroll_x.value != prev_sx
                    || self.overview_scroll_y.value != prev_sy;
            }

            let prev_window_count = self.windows.len();
            let overview_all = &state.overview().all_items;
            self.windows
                .retain(|&id, _| overview_all.contains(&id) && state.window(id).is_some());
            if self.windows.len() != prev_window_count {
                geometry_changed = true;
            }

            let mut any_active = scroll_active;
            let mut any_scale_active = false;
            for &id in overview_all {
                let Some(win) = state.window(id) else {
                    continue;
                };
                let target = &win.desired_pose;
                let mut inserted = false;
                let entry = self.windows.entry(id).or_insert_with(|| {
                    inserted = true;
                    if !animations_enabled {
                        AnimatedWindow::snapped(win.workspace, target)
                    } else if entering_overview || win.stashed || win.workspace != origin_ws {
                        AnimatedWindow::spawn_fade_in(win.workspace, target)
                    } else {
                        AnimatedWindow::spawn(win.workspace, target)
                    }
                });
                if inserted {
                    geometry_changed = true;
                }
                if entry.workspace != win.workspace {
                    entry.workspace = win.workspace;
                    geometry_changed = true;
                }

                if !animations_enabled {
                    geometry_changed |= entry.snap(target);
                } else {
                    let status = entry.step(target, self.config, clamped_dt, true);
                    any_active |= status.any_active;
                    any_scale_active |= status.scale_active;
                    geometry_changed |= status.any_active || status.changed;
                }
            }

            if geometry_changed {
                self.geometry_revision = self.geometry_revision.wrapping_add(1);
            }

            self.last_active_workspace = Some(active_ws);
            self.last_overview_active = true;
            self.animating = any_active;
            self.scale_animating = any_scale_active;
            return any_active;
        }

        // Convert tracked windows from overview content space back into screen space (preserving
        // both position and C¹ screen-space velocity) before resetting overview scroll springs so
        // closing overview mid-scroll never teleports or kinks trajectories.
        if exiting_overview {
            let prev_sx = self.overview_scroll_x.value;
            let prev_sy = self.overview_scroll_y.value;
            let prev_vx = self.overview_scroll_x.velocity;
            let prev_vy = self.overview_scroll_y.velocity;
            if prev_sx != 0.0 || prev_sy != 0.0 || prev_vx != 0.0 || prev_vy != 0.0 {
                for anim in self.windows.values_mut() {
                    anim.x.value -= prev_sx;
                    anim.y.value -= prev_sy;
                    anim.x.velocity -= prev_vx;
                    anim.y.velocity -= prev_vy;
                    anim.pose.rect.x -= prev_sx;
                    anim.pose.rect.y -= prev_sy;
                }
            }
            self.overview_scroll_x.snap(0.0);
            self.overview_scroll_y.snap(0.0);
        }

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
                                in_overview: false,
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
                            slide.slots[existing_pos].in_overview = false;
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
                                slot.in_overview = false;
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
                            in_overview: false,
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
            slot.in_overview = false;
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
        geometry_changed |= slide_active || self.workspace_slide.is_some();

        // Prune closed windows, stashed windows, and windows belonging to slots no longer on the
        // strip.
        let prev_window_count = self.windows.len();
        if let Some(slide) = &self.workspace_slide {
            self.windows.retain(|&id, anim| {
                state.window(id).is_some_and(|w| {
                    !w.stashed
                        && (w.workspace == active_ws
                            || (w.workspace == anim.workspace
                                && slide.slots.iter().any(|s| s.workspace == w.workspace)))
                })
            });
        } else {
            self.windows.retain(|&id, _| {
                state
                    .window(id)
                    .is_some_and(|w| !w.stashed && w.workspace == active_ws)
            });
        }
        if self.windows.len() != prev_window_count {
            geometry_changed = true;
        }

        let visible_order = state.active_workspace_window_order();
        let use_overview_omega = visible_order.iter().any(|id| {
            state
                .window(*id)
                .is_some_and(|w| (w.desired_pose.scale - 1.0).abs() > 0.005)
        }) || self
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
                || (exiting_overview && ws_changed)
                || should_snap_window(state.active_grab(), id, win.floating, snap_tiled);

            let mut inserted = false;
            let entry = self.windows.entry(id).or_insert_with(|| {
                inserted = true;
                if ws_changed || !animations_enabled {
                    AnimatedWindow::snapped(active_ws, target)
                } else {
                    AnimatedWindow::spawn(active_ws, target)
                }
            });
            if inserted {
                geometry_changed = true;
            }

            if entry.workspace != active_ws {
                entry.workspace = active_ws;
                geometry_changed = true;
                if ws_changed || !animations_enabled {
                    entry.snap(target);
                    continue;
                }
            }

            if snap_now {
                geometry_changed |= entry.snap(target);
            } else {
                let status = entry.step(target, self.config, clamped_dt, use_overview_omega);
                any_active |= status.any_active;
                any_scale_active |= status.scale_active;
                geometry_changed |= status.any_active || status.changed;
            }
        }

        if geometry_changed {
            self.geometry_revision = self.geometry_revision.wrapping_add(1);
        }

        self.last_active_workspace = Some(active_ws);
        self.last_overview_active = false;
        self.animating = any_active;
        self.scale_animating = any_scale_active;
        any_active
    }

    /// Hit-tests reconciled visual poses front-to-back against a logical pointer coordinate,
    /// strictly ignoring outgoing workspace windows, hidden windows (e.g. inactive tabs), and
    /// faded-out windows (`opacity <= 0.01`).
    ///
    /// When overview is active, tests all overview-visible windows across all workspaces and Stash
    /// after applying the live [`Self::overview_scroll_offset`].
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let in_overview = self.last_overview_active && self.workspace_slide.is_none();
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
            if (!in_overview && !active_ws.is_none_or(|ws| anim.workspace == ws))
                || anim.pose.hidden
                || anim.pose.opacity <= 0.01
            {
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
    use crate::{Action, CloseOverviewMode, Size, reduce};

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
    fn global_overview_scroll_and_cross_workspace_exit_slide() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);

        // Open overview on WS 1: BOTH w1 (WS 1) and w2 (WS 2) are visible simultaneously in global
        // overview, with scroll snapped to center WS 1!
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let (_, scroll_y_ws1) = reconciler.overview_scroll_offset();
        assert!((scroll_y_ws1 - state.overview().camera_y).abs() < 1e-3);
        let vis_open = reconciler.visible_windows(&state);
        assert_eq!(vis_open.len(), 2);
        assert!(vis_open.iter().all(|w| !w.outgoing && w.in_overview));
        settle(&mut reconciler, &state);

        // Jump selection to WS 2 section: `overview_scroll_y` glides smoothly downward toward
        // WS 2's centered camera target (without starting a workspace slide inside overview).
        let _ = reduce(&mut state, Action::OverviewJumpSection(1));
        assert_eq!(state.overview().selected, Some(w2));
        let target_y_ws2 = state.overview().camera_y;
        assert!(target_y_ws2 > scroll_y_ws1 + 50.0);
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(!reconciler.is_workspace_sliding());
        let (_, mid_scroll_y) = reconciler.overview_scroll_offset();
        assert!(mid_scroll_y > scroll_y_ws1 && mid_scroll_y < target_y_ws2);
        settle(&mut reconciler, &state);
        assert!((reconciler.overview_scroll_offset().1 - target_y_ws2).abs() < 1e-3);

        // Confirm w2 (on WS 2 while origin was WS 1) -> exits overview with a workspace slide from
        // WS 1 (`in_overview = true`) to WS 2 (`in_overview = false`, full scale `1.0`)!
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(reconciler.is_workspace_sliding());
        let vis_confirm = reconciler.visible_windows(&state);
        assert_eq!(vis_confirm.len(), 2);
        assert_eq!(vis_confirm[0].id, w1);
        assert!(vis_confirm[0].outgoing && vis_confirm[0].in_overview);
        assert_eq!(vis_confirm[1].id, w2);
        assert!(!vis_confirm[1].outgoing && !vis_confirm[1].in_overview);
        assert_eq!(vis_confirm[1].pose.scale, 1.0);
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

    #[test]
    fn window_at_z_order_id_tiebreak_rotation_scale_slide_and_filters() {
        use crate::{Anchor, LayoutEngine, LayoutInput, LayoutOutput};

        struct CustomPoseLayout {
            poses: BTreeMap<WindowId, WindowPose>,
        }

        impl LayoutEngine for CustomPoseLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                let mut out = LayoutOutput::new();
                for w in &input.windows {
                    if let Some(pose) = self.poses.get(&w.id) {
                        out.insert(w.id, pose.clone());
                    }
                }
                Ok(out)
            }
        }

        let mut state = CompositorState::new(Size::new(1000, 600));
        // Workspace 1: outgoing window with very high z_index to verify outgoing exclusion.
        let w_out = state.allocate_window_id();
        // Workspace 2: overlapping active windows covering z-order, ID tie-breaking,
        // hidden, faded, and rotated+scaled+anchored hit-testing.
        let w_high_z_low_id = state.allocate_window_id();
        let w_tie_low_id = state.allocate_window_id();
        let w_tie_high_id = state.allocate_window_id();
        let w_hidden = state.allocate_window_id();
        let w_faded = state.allocate_window_id();
        let w_transformed = state.allocate_window_id();

        let mut poses = BTreeMap::new();
        poses.insert(
            w_out,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 1000.0, 600.0),
                z_index: 999,
                ..WindowPose::default()
            },
        );
        // Smaller high-z window with LOWER WindowId than the tie windows beneath it
        // (exercises skipping lower-key candidates once a higher-key hit is recorded).
        poses.insert(
            w_high_z_low_id,
            WindowPose {
                rect: Rect::new(100.0, 100.0, 100.0, 100.0),
                z_index: 20,
                ..WindowPose::default()
            },
        );
        // Two overlapping windows with identical z_index = 5: higher WindowId wins.
        poses.insert(
            w_tie_low_id,
            WindowPose {
                rect: Rect::new(50.0, 50.0, 300.0, 200.0),
                z_index: 5,
                ..WindowPose::default()
            },
        );
        poses.insert(
            w_tie_high_id,
            WindowPose {
                rect: Rect::new(150.0, 50.0, 200.0, 200.0),
                z_index: 5,
                ..WindowPose::default()
            },
        );
        // Hidden window on top (z = 50): must be ignored.
        poses.insert(
            w_hidden,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 500.0, 500.0),
                z_index: 50,
                hidden: true,
                ..WindowPose::default()
            },
        );
        // Faded-out window on top (z = 60, opacity = 0.01): must be ignored.
        poses.insert(
            w_faded,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 500.0, 500.0),
                z_index: 60,
                opacity: 0.01,
                ..WindowPose::default()
            },
        );
        // Rotated, scaled, custom-anchored window in right half.
        poses.insert(
            w_transformed,
            WindowPose {
                rect: Rect::new(560.0, 120.0, 240.0, 160.0),
                scale: 0.85,
                anchor: Anchor { x: 0.25, y: 0.75 },
                rotation: 0.35,
                z_index: 10,
                ..WindowPose::default()
            },
        );

        let mut engine = CustomPoseLayout { poses };
        let _ = crate::reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w_out },
            Some(&mut engine),
        );
        let _ =
            crate::reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        for id in [
            w_high_z_low_id,
            w_tie_low_id,
            w_tie_high_id,
            w_hidden,
            w_faded,
            w_transformed,
        ] {
            let _ = crate::reduce_with_layout(
                &mut state,
                Action::WindowAdded { id },
                Some(&mut engine),
            );
        }

        // Start settled on WS 1 so switching 1 -> 2 initiates a live slide.
        let _ =
            crate::reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);

        // Switch 1 -> 2 and advance 3 frames so WS 2 has a non-zero vertical slide offset_y.
        let _ =
            crate::reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        for _ in 0..3 {
            reconciler.reconcile(&state, 1.0 / 60.0);
        }
        assert!(reconciler.is_workspace_sliding());
        let slide_offset_y = reconciler.active_workspace_offset_y();
        assert!(
            slide_offset_y > 10.0,
            "expected positive active slide offset, got {slide_offset_y}"
        );

        // 1. Inside w_high_z_low_id (overlaps both tie windows, hidden, faded, outgoing):
        //    w_high_z_low_id (z=20) wins despite having a lower WindowId than w_tie_high_id.
        let hit_high = reconciler
            .window_at(160.0, 140.0 + slide_offset_y)
            .expect("should hit w_high_z_low_id");
        assert_eq!(hit_high.0, w_high_z_low_id);
        assert!((hit_high.1 - 60.0).abs() < 1e-3);
        assert!((hit_high.2 - 40.0).abs() < 1e-3);

        // 2. Overlap of w_tie_low_id and w_tie_high_id (both z=5), outside w_high_z_low_id:
        //    higher WindowId (w_tie_high_id) wins!
        let hit_tie_high = reconciler
            .window_at(250.0, 150.0 + slide_offset_y)
            .expect("should hit w_tie_high_id");
        assert_eq!(hit_tie_high.0, w_tie_high_id);
        assert!((hit_tie_high.1 - 100.0).abs() < 1e-3);
        assert!((hit_tie_high.2 - 100.0).abs() < 1e-3);

        // 3. Region covered ONLY by w_tie_low_id: falls through to w_tie_low_id.
        let hit_tie_low = reconciler
            .window_at(75.0, 150.0 + slide_offset_y)
            .expect("should hit w_tie_low_id");
        assert_eq!(hit_tie_low.0, w_tie_low_id);
        assert!((hit_tie_low.1 - 25.0).abs() < 1e-3);
        assert!((hit_tie_low.2 - 100.0).abs() < 1e-3);

        // 4. Region covered by outgoing w_out (near top of screen, above slid WS 2): must miss!
        assert_eq!(reconciler.window_at(20.0, 20.0), None);

        // 5. Rotated + scaled + anchored window under active workspace slide offset_y:
        //    must match shifted `visual_pose(w_transformed).hit_test_local(px, py)` exactly!
        let shifted_pose = reconciler
            .visual_pose(w_transformed)
            .expect("transformed pose");
        for &(px, py) in &[
            (640.0, 200.0 + slide_offset_y),
            (600.0, 230.0 + slide_offset_y),
            (740.0, 160.0 + slide_offset_y),
            (565.0, 125.0 + slide_offset_y),
            (850.0, 125.0 + slide_offset_y),
        ] {
            let expected = shifted_pose
                .hit_test_local(px, py)
                .map(|(lx, ly)| (w_transformed, lx, ly));
            let actual = reconciler.window_at(px, py);
            match (actual, expected) {
                (Some((aid, alx, aly)), Some((eid, elx, ely))) => {
                    assert_eq!(aid, eid);
                    assert!(
                        (alx - elx).abs() < 1e-4 && (aly - ely).abs() < 1e-4,
                        "mismatch at ({px}, {py}): actual=({alx}, {aly}), expected=({elx}, {ely})"
                    );
                }
                (None, None) => {}
                (a, e) => panic!("hit mismatch at ({px}, {py}): actual={a:?}, expected={e:?}"),
            }
        }
    }

    #[test]
    fn visual_pose_ref_and_active_offset_match_visual_pose_idle_and_sliding() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        assert_eq!(reconciler.visual_pose_ref(w1), None);
        assert_eq!(reconciler.active_workspace_offset_y(), 0.0);

        // Idle on WS 1: offset is (0, 0) and borrowed pose matches owned pose exactly.
        settle(&mut reconciler, &state);
        assert_eq!(reconciler.active_workspace_offset_y(), 0.0);
        let (pose_ref_idle, off_x_idle, off_y_idle) =
            reconciler.visual_pose_ref(w1).expect("w1 ref");
        assert_eq!((off_x_idle, off_y_idle), (0.0, 0.0));
        assert_eq!(
            *pose_ref_idle,
            reconciler.visual_pose(w1).expect("w1 owned")
        );

        // Mid-slide 1 -> 2: both outgoing (w1) and active (w2) offsets match `visual_pose`.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        reconciler.reconcile(&state, 1.0 / 60.0);
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(reconciler.is_workspace_sliding());

        let active_off = reconciler.active_workspace_offset_y();
        assert!(active_off > 0.0);

        let (p2_ref, p2_off_x, p2_off_y) = reconciler.visual_pose_ref(w2).expect("w2 ref");
        let p2_owned = reconciler.visual_pose(w2).expect("w2 owned");
        assert_eq!((p2_off_x, p2_off_y), (0.0, active_off));
        let mut p2_composed = p2_ref.clone();
        p2_composed.rect.x += p2_off_x;
        p2_composed.rect.y += p2_off_y;
        assert_eq!(p2_composed, p2_owned);

        let (p1_ref, p1_off_x, p1_off_y) = reconciler.visual_pose_ref(w1).expect("w1 ref");
        let p1_owned = reconciler.visual_pose(w1).expect("w1 owned");
        assert_eq!(p1_off_x, 0.0);
        assert!(p1_off_y < 0.0);
        let mut p1_composed = p1_ref.clone();
        p1_composed.rect.x += p1_off_x;
        p1_composed.rect.y += p1_off_y;
        assert_eq!(p1_composed, p1_owned);

        // After settling: outgoing pruned, active offset back to 0.
        settle(&mut reconciler, &state);
        assert_eq!(reconciler.active_workspace_offset_y(), 0.0);
        assert_eq!(reconciler.visual_pose_ref(w1), None);
        let (p2_final_ref, p2_final_off_x, p2_final_off_y) =
            reconciler.visual_pose_ref(w2).expect("w2 final ref");
        assert_eq!((p2_final_off_x, p2_final_off_y), (0.0, 0.0));
        assert_eq!(
            *p2_final_ref,
            reconciler.visual_pose(w2).expect("w2 final owned")
        );
    }

    #[test]
    fn geometry_revision_tracks_all_changes_and_stays_constant_when_idle() {
        let mut state = CompositorState::new(Size::new(1200, 700));
        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        assert_eq!(reconciler.geometry_revision(), 0);

        // Repeated idle calls on empty state never bump geometry_revision.
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), 0);

        // 1. Spawn bumps on frame 1, every animation step, AND the final settling frame.
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let mut saw_spawn_settle = false;
        let mut prev_rev = reconciler.geometry_revision();
        for _ in 0..200 {
            let was_anim = reconciler.is_animating();
            let active = reconciler.reconcile(&state, 1.0 / 60.0);
            let rev = reconciler.geometry_revision();
            assert!(
                rev > prev_rev,
                "geometry_revision must bump on every active/settling frame (was_anim={was_anim}, active={active})"
            );
            prev_rev = rev;
            if was_anim && !active {
                saw_spawn_settle = true;
                break;
            }
        }
        assert!(saw_spawn_settle);

        // Repeated idle calls MUST keep geometry_revision strictly constant.
        let idle_rev = reconciler.geometry_revision();
        for _ in 0..10 {
            assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
            assert_eq!(reconciler.geometry_revision(), idle_rev);
        }
        assert!(!reconciler.reconcile(&state, 0.0));
        assert_eq!(reconciler.geometry_revision(), idle_rev);
        assert!(!reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false));
        assert_eq!(reconciler.geometry_revision(), idle_rev);

        // 2. Resize bumps during motion and on final settling step, then stops while idle.
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 90.0, dy: 0.0 });
        let mut saw_resize_settle = false;
        prev_rev = reconciler.geometry_revision();
        for _ in 0..200 {
            let was_anim = reconciler.is_animating();
            let active = reconciler.reconcile(&state, 1.0 / 60.0);
            let rev = reconciler.geometry_revision();
            assert!(
                rev > prev_rev,
                "resize step and final settling frame must bump geometry_revision"
            );
            prev_rev = rev;
            if was_anim && !active {
                saw_resize_settle = true;
                break;
            }
        }
        assert!(saw_resize_settle);
        let after_resize_rev = reconciler.geometry_revision();
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), after_resize_rev);

        // 3. Overview toggle open & close bumps geometry_revision and returns to constant idle.
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(reconciler.geometry_revision() > after_resize_rev);
        settle(&mut reconciler, &state);
        let ov_idle_rev = reconciler.geometry_revision();
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), ov_idle_rev);

        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        assert!(reconciler.geometry_revision() > ov_idle_rev);
        settle(&mut reconciler, &state);
        let closed_ov_rev = reconciler.geometry_revision();
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), closed_ov_rev);

        // 4. Window close bumps geometry_revision and settles to constant idle.
        let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
        let rev_before_close = reconciler.geometry_revision();
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(reconciler.geometry_revision() > rev_before_close);
        settle(&mut reconciler, &state);
        let after_close_rev = reconciler.geometry_revision();
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), after_close_rev);

        // 5. Workspace slide start, every slide step, AND slide settling frame (Some -> None)
        //    must bump geometry_revision, followed by strictly constant idle.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

        let mut saw_slide_settle = false;
        prev_rev = reconciler.geometry_revision();
        for _ in 0..240 {
            let was_sliding = reconciler.is_workspace_sliding();
            let active = reconciler.reconcile(&state, 1.0 / 60.0);
            let now_sliding = reconciler.is_workspace_sliding();
            let rev = reconciler.geometry_revision();
            assert!(
                rev > prev_rev,
                "workspace slide start/step/settle must bump geometry_revision (was_sliding={was_sliding}, now_sliding={now_sliding})"
            );
            prev_rev = rev;
            if was_sliding && !now_sliding {
                saw_slide_settle = true;
            }
            if !active {
                break;
            }
        }
        assert!(saw_slide_settle);
        let after_slide_rev = reconciler.geometry_revision();
        for _ in 0..5 {
            assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
            assert_eq!(reconciler.geometry_revision(), after_slide_rev);
        }

        // 6. Reduced-motion snap (`animations_enabled = false`) bumps on change and stays constant when idle.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert!(!reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false));
        let after_rm_switch = reconciler.geometry_revision();
        assert!(after_rm_switch > after_slide_rev);
        assert!(!reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false));
        assert_eq!(reconciler.geometry_revision(), after_rm_switch);

        // 7. Empty-desktop overview toggle still bumps geometry_revision once without animating.
        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(3));
        settle(&mut reconciler, &state);
        let empty_ws_rev = reconciler.geometry_revision();
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), empty_ws_rev + 1);
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), empty_ws_rev + 1);
    }

    #[test]
    fn geometry_revision_bumps_on_non_animated_pose_attribute_changes() {
        use crate::{
            LayoutEngine, LayoutInput, LayoutOutput, TabEntrySpec, TabPosition, TabStripSpec,
        };

        struct TabUpdateLayout {
            active_tab: usize,
            z_index: i32,
        }

        impl LayoutEngine for TabUpdateLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                let mut out = LayoutOutput::new();
                for w in &input.windows {
                    out.insert(
                        w.id,
                        WindowPose {
                            rect: Rect::new(0.0, 0.0, 800.0, 600.0),
                            z_index: self.z_index,
                            tab_strip: Some(TabStripSpec {
                                position: TabPosition::Top,
                                place_within_column: false,
                                tabs: vec![
                                    TabEntrySpec {
                                        id: w.id,
                                        active: self.active_tab == 0,
                                        urgent: false,
                                    },
                                    TabEntrySpec {
                                        id: WindowId(99),
                                        active: self.active_tab == 1,
                                        urgent: false,
                                    },
                                ],
                            }),
                            ..WindowPose::default()
                        },
                    );
                }
                Ok(out)
            }
        }

        let mut state = CompositorState::new(Size::new(800, 600));
        let mut engine = TabUpdateLayout {
            active_tab: 0,
            z_index: 1,
        };
        let w1 = state.allocate_window_id();
        let _ = crate::reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);
        let settled_rev = reconciler.geometry_revision();
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), settled_rev);

        // Update only `tab_strip` without moving rect: geometry_revision must bump once!
        engine.active_tab = 1;
        let _ = crate::reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), settled_rev + 1);
        assert!(
            reconciler
                .visual_pose_ref(w1)
                .expect("w1")
                .0
                .tab_strip
                .as_ref()
                .expect("tab strip")
                .tabs[1]
                .active
        );
        // Subsequent idle call does not bump.
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), settled_rev + 1);

        // Update only `z_index` without moving rect: geometry_revision must bump once!
        engine.z_index = 10;
        let _ = crate::reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), settled_rev + 2);
        assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
        assert_eq!(reconciler.geometry_revision(), settled_rev + 2);
    }

    #[test]
    fn stashed_window_pruned_from_desktop_and_reconciled_in_overview() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut reconciler = SpringReconciler::default();

        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reconciler.reconcile_with_animations(&state, 0.0, false);

        let w2_rect = state.window(w2).expect("w2").desired_pose.rect;
        let w2_cx = w2_rect.x + w2_rect.width * 0.5;
        let w2_cy = w2_rect.y + w2_rect.height * 0.5;
        assert_eq!(
            reconciler.window_at(w2_cx, w2_cy).map(|(id, _, _)| id),
            Some(w2)
        );
        assert!(
            reconciler
                .visible_windows(&state)
                .iter()
                .any(|w| w.id == w2)
        );

        // Stash w2: immediately excluded from visible_windows and pruned from window_at on the
        // very next reconcile (both non-slide and mid-workspace-slide!).
        let _ = reduce(&mut state, Action::StashWindow(w2));
        assert!(
            !reconciler
                .visible_windows(&state)
                .iter()
                .any(|w| w.id == w2),
            "stashed window must never appear in desktop visible_windows"
        );
        let _ = reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(
            !reconciler
                .visible_windows(&state)
                .iter()
                .any(|w| w.id == w2)
        );
        assert_ne!(
            reconciler.window_at(w2_cx, w2_cy).map(|(id, _, _)| id),
            Some(w2),
            "stashed window must never hit-test on normal desktop"
        );

        // Trigger a workspace slide (ws 1 -> ws 2) and ensure stashed w2 never leaks into slides.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(reconciler.is_workspace_sliding());
        assert!(
            !reconciler
                .visible_windows(&state)
                .iter()
                .any(|w| w.id == w2),
            "stashed window must never appear during workspace slides"
        );

        // Open overview: stashed w2 MUST reconcile into visible_windows with its overview pose
        // and hit-test cleanly at its overview card center!
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        let _ = reconciler.reconcile_with_animations(&state, 0.0, false);
        let _ = reduce(&mut state, Action::OpenOverview);
        for _ in 0..120 {
            if !reconciler.reconcile(&state, 1.0 / 60.0) {
                break;
            }
        }
        let ov_visible = reconciler.visible_windows(&state);
        let w2_ov = ov_visible
            .iter()
            .find(|w| w.id == w2)
            .expect("stashed window must appear in overview visible_windows");
        assert!(w2_ov.in_overview);
        assert!(w2_ov.pose.opacity > 0.5);
        let (scroll_x, scroll_y) = reconciler.overview_scroll_offset();
        let w2_target = &state.window(w2).expect("w2").desired_pose;
        assert!((w2_ov.pose.rect.x - (w2_target.rect.x - scroll_x)).abs() < 1.0);
        assert!((w2_ov.pose.rect.y - (w2_target.rect.y - scroll_y)).abs() < 1.0);
        let card = state
            .overview()
            .cards
            .iter()
            .find(|c| c.window_id() == Some(w2))
            .expect("w2 overview card");
        let card_cx = card.visual_rect.x + card.visual_rect.width * 0.5 - scroll_x;
        let card_cy = card.visual_rect.y + card.visual_rect.height * 0.5 - scroll_y;
        assert_eq!(
            reconciler.window_at(card_cx, card_cy).map(|(id, _, _)| id),
            Some(w2),
            "stashed window must hit-test at its scrolled overview card center while overview is active"
        );

        // Cancel overview -> stashed w2 is immediately pruned from desktop again.
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        let _ = reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(
            !reconciler
                .visible_windows(&state)
                .iter()
                .any(|w| w.id == w2)
        );
        assert_ne!(
            reconciler.window_at(card_cx, card_cy).map(|(id, _, _)| id),
            Some(w2)
        );
    }

    #[test]
    fn global_overview_reconciler_fades_in_off_workspace_and_stash_and_tracks_dual_scroll_springs()
    {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "foot".to_owned(),
                title: "Term 1".to_owned(),
            },
        );
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w2,
                app_id: "foot".to_owned(),
                title: "Term 2".to_owned(),
            },
        );
        let w_stash = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w_stash });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w_stash,
                app_id: "foot".to_owned(),
                title: "Term Stash".to_owned(),
            },
        );
        let _ = reduce(&mut state, Action::StashWindow(w_stash));

        // Settle desktop on origin WS 2 (w2 live at desktop pose, w1/w_stash not tracked).
        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);
        let w2_desktop_before = reconciler.visual_pose(w2).expect("w2 desktop");
        assert!(reconciler.visual_pose(w1).is_none());
        assert!(reconciler.visual_pose(w_stash).is_none());

        // Open overview on WS 2: scroll_y snaps immediately to WS 2's camera_y (non-zero!),
        // w2 starts continuously at its desktop screen position (zero frame-0 jump!), while
        // off-workspace w1 and stashed w_stash spawn ALREADY at target (rect, scale) fading in!
        let _ = reduce(&mut state, Action::OpenOverview);
        let initial_cam_y = state.overview().camera_y;
        assert!(initial_cam_y.abs() > 10.0);
        assert!(reconciler.reconcile(&state, 0.0));
        assert_eq!(reconciler.overview_scroll_offset(), (0.0, initial_cam_y));

        let w2_t0 = reconciler.visual_pose(w2).expect("w2 t0");
        assert!(
            (w2_t0.rect.x - w2_desktop_before.rect.x).abs() < 1e-3
                && (w2_t0.rect.y - w2_desktop_before.rect.y).abs() < 1e-3
                && (w2_t0.scale - 1.0).abs() < 1e-3,
            "origin_workspace window must start continuously from desktop pose without jump"
        );

        let w1_target = &state.window(w1).expect("w1").desired_pose;
        let w1_t0 = reconciler.visual_pose(w1).expect("w1 t0");
        assert!(
            (w1_t0.rect.x - w1_target.rect.x).abs() < 1e-3
                && (w1_t0.rect.y - (w1_target.rect.y - initial_cam_y)).abs() < 1e-3
                && (w1_t0.scale - w1_target.scale).abs() < 1e-4,
            "off-workspace window must spawn directly at its target square (rect, scale)"
        );
        assert_eq!(w1_t0.opacity, 0.0);

        let ws_target = &state.window(w_stash).expect("w_stash").desired_pose;
        let ws_t0 = reconciler.visual_pose(w_stash).expect("w_stash t0");
        assert!((ws_t0.scale - ws_target.scale).abs() < 1e-4);
        assert_eq!(ws_t0.opacity, 0.0);

        // Settle overview: all 3 windows visible across WS 1, WS 2, and STASH.
        settle(&mut reconciler, &state);
        assert_eq!(reconciler.visible_windows(&state).len(), 3);
        assert!(reconciler.visual_pose(w1).expect("w1").opacity > 0.9);
        assert!(reconciler.visual_pose(w_stash).expect("ws").opacity > 0.9);

        // Filter to "foot": camera_x changes (centered row) and camera_y -> 0.0; both scroll
        // springs glide smoothly when animations_enabled == true!
        let _ = reduce(&mut state, Action::OverviewSetFilter("foot".to_owned()));
        let target_fx = state.overview().camera_x;
        let prev_sx = reconciler.overview_scroll_offset().0;
        let prev_sy = reconciler.overview_scroll_offset().1;
        assert!(reconciler.reconcile(&state, 1.0 / 60.0));
        let (mid_sx, mid_sy) = reconciler.overview_scroll_offset();
        assert!(
            (mid_sx - prev_sx).abs() > 1.0 && (mid_sx - target_fx).abs() > 1.0,
            "overview_scroll_x must spring smoothly toward filtered camera_x"
        );
        assert!(
            (mid_sy - prev_sy).abs() > 1.0 && mid_sy.abs() > 1.0,
            "overview_scroll_y must spring smoothly back toward 0.0"
        );

        // Reduced motion snaps both scroll springs immediately.
        assert!(!reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false));
        assert_eq!(reconciler.overview_scroll_offset(), (target_fx, 0.0));

        // PullToCurrent on w1 (from WS 1 into origin WS 2) keeps w1 springing smoothly from its
        // overview screen position into WS 2 slot 0 (no teleport!).
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w1));
        let w1_ov_screen = reconciler.visual_pose(w1).expect("w1 ov screen");
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert!(reconciler.reconcile(&state, 0.0));
        assert_eq!(reconciler.overview_scroll_offset(), (0.0, 0.0));
        let w1_exit_t0 = reconciler.visual_pose(w1).expect("w1 exit t0");
        assert!(
            (w1_exit_t0.rect.x - w1_ov_screen.rect.x).abs() < 1e-3
                && (w1_exit_t0.rect.y - w1_ov_screen.rect.y).abs() < 1e-3,
            "closing overview via PullToCurrent must keep pulled window continuous on frame 0"
        );
        settle(&mut reconciler, &state);
        assert_eq!(reconciler.visible_windows(&state).len(), 2);
    }

    #[test]
    fn overview_visual_pose_ref_mid_slide_entry_and_mid_scroll_exit_velocity_continuity() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, &state);

        // 1. Mid-WorkspaceSlide entry into overview must fold `slot_offset_y(origin_ws)` so w2 has
        //    zero 1-frame position jump on overview open!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        reconciler.reconcile(&state, 1.0 / 60.0);
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(reconciler.is_workspace_sliding());
        let pre_slide_offset = reconciler.active_workspace_offset_y();
        assert!(pre_slide_offset > 50.0);
        let w2_pre_open = reconciler.visual_pose(w2).expect("w2 mid-slide");

        let _ = reduce(&mut state, Action::OpenOverview);
        reconciler.reconcile(&state, 0.0);
        assert!(!reconciler.is_workspace_sliding());
        let w2_post_open = reconciler.visual_pose(w2).expect("w2 open frame 0");
        assert!(
            (w2_post_open.rect.x - w2_pre_open.rect.x).abs() < 1e-3
                && (w2_post_open.rect.y - w2_pre_open.rect.y).abs() < 1e-3,
            "opening overview mid-WorkspaceSlide must preserve exact frame-0 screen position ({:?} vs {:?})",
            w2_pre_open.rect,
            w2_post_open.rect
        );

        // 2. `visual_pose_ref` returns `(-overview_scroll_x, -overview_scroll_y)` matching
        //    `visual_pose` identically!
        settle(&mut reconciler, &state);
        let (sx, sy) = reconciler.overview_scroll_offset();
        assert!(sy.abs() > 10.0);
        let (w2_ref, off_x, off_y) = reconciler.visual_pose_ref(w2).expect("w2 ref in ov");
        let w2_owned = reconciler.visual_pose(w2).expect("w2 owned in ov");
        assert_eq!((off_x, off_y), (-sx, -sy));
        assert!((w2_ref.rect.x + off_x - w2_owned.rect.x).abs() < 1e-4);
        assert!((w2_ref.rect.y + off_y - w2_owned.rect.y).abs() < 1e-4);

        // 3. C¹ velocity continuity when exiting overview mid-scroll: subtracting
        //    `overview_scroll_{x,y}.velocity` preserves screen-space velocity on frame 0 of exit!
        let _ = reduce(&mut state, Action::OverviewJumpSection(-1));
        reconciler.reconcile(&state, 1.0 / 60.0);
        reconciler.reconcile(&state, 1.0 / 60.0);
        let scroll_vy = reconciler.overview_scroll_y.velocity;
        assert!(
            scroll_vy.abs() > 100.0,
            "expected substantial scroll velocity mid-glide, got {scroll_vy}"
        );
        let w2_anim_vy_before = reconciler.windows.get(&w2).expect("w2 anim").y.velocity;
        let expected_screen_vy = w2_anim_vy_before - scroll_vy;

        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        reconciler.reconcile(&state, 0.0);
        let w2_anim_vy_after = reconciler
            .windows
            .get(&w2)
            .expect("w2 anim after")
            .y
            .velocity;
        assert!(
            (w2_anim_vy_after - expected_screen_vy).abs() < 1e-3,
            "exiting overview mid-scroll must preserve C¹ screen velocity ({w2_anim_vy_after} vs {expected_screen_vy})"
        );
    }

    #[test]
    fn is_window_geometry_animating_tracks_geometry_separately_from_opacity_and_rest() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        // First step spawns w1 with scale 0.94 -> 1.0, so geometry is animating.
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(
            reconciler.is_window_geometry_animating(w1),
            "spawning window with scale spring must report geometry animating"
        );

        // Once settled, geometry_animating clears to false.
        settle(&mut reconciler, &state);
        assert!(
            !reconciler.is_window_geometry_animating(w1),
            "settled window must not report geometry animating"
        );

        // Adding a second window animates w1's geometry toward its new tiled slot while both settle.
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(reconciler.is_window_geometry_animating(w1));
        assert!(reconciler.is_window_geometry_animating(w2));

        // Direct pointer move snap clears geometry_animating on the dragged window immediately.
        let _ = reduce(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (100.0, 100.0),
            },
        );
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(
            !reconciler.is_window_geometry_animating(w1),
            "snapped 1:1 grabbed window must not report spring geometry animation"
        );
        let _ = reduce(&mut state, Action::EndGrab);

        // Pure opacity change with stationary rect/scale/rotation must NOT set geometry_animating.
        settle(&mut reconciler, &state);
        assert!(!reconciler.is_window_geometry_animating(w1));
        if let Some(anim) = reconciler.windows.get_mut(&w1) {
            anim.opacity.snap(0.2);
            anim.pose.opacity = 0.2;
        }
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert!(
            reconciler.is_animating(),
            "opacity fade must still keep global reconciler animating"
        );
        assert!(
            !reconciler.is_window_geometry_animating(w1),
            "pure opacity fade without motion must keep geometry_animating == false"
        );
    }
}
