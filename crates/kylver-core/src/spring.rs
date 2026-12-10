//! Critically damped analytical spring reconciler driving `current_visual_state` toward
//! `DesiredState` while snapping 1:1 during active pointer drags and resizes.

use std::collections::{BTreeMap, BTreeSet};

use crate::{ActiveGrab, CompositorState, Rect, WindowId, WindowPose};

/// Configuration for critically damped motion springs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringConfig {
    /// Angular frequency `omega` in rad/s for position & size springs (`2π / response_secs`).
    /// Higher values feel snappier; `28.0` rad/s corresponds to ~220 ms response time.
    pub geometry_omega: f32,
    /// Angular frequency `omega` in rad/s for scale, rotation, and opacity springs.
    pub visual_omega: f32,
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
            position_epsilon: 0.25,
            velocity_epsilon: 1.0,
            scalar_epsilon: 0.001,
            scalar_velocity_epsilon: 0.01,
        }
    }
}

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

#[derive(Debug, Clone)]
struct AnimatedWindow {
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
    fn spawn(target: WindowPose) -> Self {
        let mut initial_pose = target;
        initial_pose.scale = (target.scale * 0.94).max(0.1);
        initial_pose.opacity = 0.0;

        Self {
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

    fn snap(&mut self, target: WindowPose) {
        self.x.snap(target.rect.x);
        self.y.snap(target.rect.y);
        self.width.snap(target.rect.width);
        self.height.snap(target.rect.height);
        self.scale.snap(target.scale);
        self.rotation.snap(target.rotation);
        self.opacity.snap(target.opacity);
        self.pose = target;
    }

    fn step(&mut self, target: WindowPose, cfg: SpringConfig, dt_secs: f32) -> bool {
        let mut active = false;
        active |= self.x.step(
            target.rect.x,
            cfg.geometry_omega,
            dt_secs,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        active |= self.y.step(
            target.rect.y,
            cfg.geometry_omega,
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
        active |= self.scale.step(
            target.scale,
            cfg.visual_omega,
            dt_secs,
            cfg.scalar_epsilon,
            cfg.scalar_velocity_epsilon,
        );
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
        };

        active
    }
}

/// Continuously reconciles `current_visual_state` toward [`CompositorState`]'s `desired_pose`s
/// using critically damped springs, snapping 1:1 for windows under active direct pointer grabs.
#[derive(Debug, Clone, Default)]
pub struct SpringReconciler {
    config: SpringConfig,
    windows: BTreeMap<WindowId, AnimatedWindow>,
    animating: bool,
}

impl SpringReconciler {
    /// Creates a new reconciler with the given [`SpringConfig`].
    #[must_use]
    pub const fn new(config: SpringConfig) -> Self {
        Self {
            config,
            windows: BTreeMap::new(),
            animating: false,
        }
    }

    /// Returns `true` if any window still has active unsettled spring motion.
    #[must_use]
    pub const fn is_animating(&self) -> bool {
        self.animating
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

    /// Returns the current reconciled visual [`WindowPose`] for `id`, if tracked.
    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        self.windows.get(&id).map(|w| w.pose)
    }

    /// Advances all window springs by `dt_secs` toward `state`'s desired poses.
    ///
    /// Windows currently under direct pointer manipulation snap 1:1 with zero spring lag:
    /// - During [`ActiveGrab::Move`], the grabbed window snaps 1:1 while other windows still spring.
    /// - During [`ActiveGrab::Resize`] in floating mode, the resized window snaps 1:1.
    /// - During [`ActiveGrab::Resize`] in tiled mode, all tiled windows snap 1:1 so dividers stay
    ///   locked to the cursor.
    ///
    /// Returns `true` if any spring remains in motion after this step.
    pub fn reconcile(&mut self, state: &CompositorState, dt_secs: f32) -> bool {
        let clamped_dt = dt_secs.clamp(0.0, 0.05);
        let visible_order = state.active_workspace_window_order();
        let live_ids: BTreeSet<WindowId> = visible_order.iter().copied().collect();
        self.windows.retain(|id, _| live_ids.contains(id));

        let mut any_active = false;
        for &id in &visible_order {
            let Some(win) = state.window(id) else {
                continue;
            };
            let target = win.desired_pose;
            let snap_now = should_snap_window(state.active_grab(), id, win.floating);

            let entry = self
                .windows
                .entry(id)
                .or_insert_with(|| AnimatedWindow::spawn(target));

            if snap_now {
                entry.snap(target);
            } else if entry.step(target, self.config, clamped_dt) {
                any_active = true;
            }
        }

        self.animating = any_active;
        any_active
    }

    /// Hit-tests reconciled visual poses front-to-back against a logical pointer coordinate.
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let mut list: Vec<(WindowId, WindowPose)> =
            self.windows.iter().map(|(&id, w)| (id, w.pose)).collect();
        list.sort_by_key(|(id, pose)| (pose.z_index, *id));
        for (id, pose) in list.into_iter().rev() {
            if let Some((lx, ly)) = pose.hit_test_local(px, py) {
                return Some((id, lx, ly));
            }
        }
        None
    }
}

fn should_snap_window(grab: Option<&ActiveGrab>, id: WindowId, is_floating: bool) -> bool {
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
}
