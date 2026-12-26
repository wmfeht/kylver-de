// SPDX-License-Identifier: MIT

use super::{AnimatedWindow, Rect, SpringConfig, SpringScalar, StepStatus, WindowPose};

/// Frequencies and thresholds shared by all windows in a frame.
#[derive(Clone, Copy)]
pub(super) struct Motion {
    pub(super) cfg: SpringConfig,
    pub(super) dt: f32,
}

impl Motion {
    pub(super) fn pixels(self, spring: &mut SpringScalar, target: f32, omega: f32) -> bool {
        spring.step(
            target,
            omega,
            self.dt,
            self.cfg.position_epsilon,
            self.cfg.velocity_epsilon,
        )
    }

    fn scalar(self, spring: &mut SpringScalar, target: f32, omega: f32) -> bool {
        spring.step(
            target,
            omega,
            self.dt,
            self.cfg.scalar_epsilon,
            self.cfg.scalar_velocity_epsilon,
        )
    }
}

const MIN_INV_PERSPECTIVE: f32 = 1e-6;

fn target_inv_perspective(pose: &WindowPose) -> f32 {
    if pose.perspective.is_finite() && pose.perspective > 0.0 {
        let inv = 1.0 / pose.perspective;
        if inv.is_finite() { inv } else { 0.0 }
    } else {
        0.0
    }
}

impl AnimatedWindow {
    /// Initializes a newly opened window at its target rect with a subtle pop-in spring
    /// (scale `0.94 -> target`, opacity `0.0 -> target`) so it never flies in from `(0, 0)`.
    pub(super) fn spawn(workspace: u32, target: &WindowPose) -> Self {
        let mut initial_pose = target.clone();
        initial_pose.scale = (target.scale * 0.94).max(0.1);
        initial_pose.opacity = 0.0;
        let mut window = Self::from_pose(workspace, initial_pose);
        window.geometry_animating = (target.scale - window.scale.value).abs() > f32::EPSILON;
        window
    }

    /// Initializes a window already snapped to `target` at full target scale and opacity (used
    /// for incoming workspaces sliding in as a rigid plane and reduced-motion mode).
    pub(super) fn snapped(workspace: u32, target: &WindowPose) -> Self {
        Self::from_pose(workspace, target.clone())
    }

    /// Initializes an off-workspace or stashed window directly at its target overview square
    /// `(rect, scale)` with `opacity = 0.0` so it fades in smoothly without flying across screen.
    pub(super) fn spawn_fade_in(workspace: u32, target: &WindowPose) -> Self {
        let mut initial_pose = target.clone();
        initial_pose.opacity = 0.0;
        Self::from_pose(workspace, initial_pose)
    }

    fn from_pose(workspace: u32, pose: WindowPose) -> Self {
        Self {
            workspace,
            x: SpringScalar::new(pose.rect.x),
            y: SpringScalar::new(pose.rect.y),
            width: SpringScalar::new(pose.rect.width),
            height: SpringScalar::new(pose.rect.height),
            scale: SpringScalar::new(pose.scale),
            scale_x: SpringScalar::new(pose.scale_x),
            scale_y: SpringScalar::new(pose.scale_y),
            rotation: SpringScalar::new(pose.rotation),
            rotate_x: SpringScalar::new(pose.rotate_x),
            rotate_y: SpringScalar::new(pose.rotate_y),
            inv_perspective: SpringScalar::new(target_inv_perspective(&pose)),
            opacity: SpringScalar::new(pose.opacity),
            geometry_animating: false,
            pose,
        }
    }

    pub(super) fn snap(&mut self, target: &WindowPose) -> bool {
        self.x.snap(target.rect.x);
        self.y.snap(target.rect.y);
        self.width.snap(target.rect.width);
        self.height.snap(target.rect.height);
        self.scale.snap(target.scale);
        self.scale_x.snap(target.scale_x);
        self.scale_y.snap(target.scale_y);
        self.rotation.snap(target.rotation);
        self.rotate_x.snap(target.rotate_x);
        self.rotate_y.snap(target.rotate_y);
        self.inv_perspective.snap(target_inv_perspective(target));
        self.opacity.snap(target.opacity);
        self.geometry_animating = false;
        if self.pose != *target {
            self.pose = target.clone();
            true
        } else {
            false
        }
    }

    pub(super) fn snap_rect_to(&mut self, target: &WindowPose) -> bool {
        let rect = target.rect;
        self.x.snap(rect.x);
        self.y.snap(rect.y);
        self.width.snap(rect.width);
        self.height.snap(rect.height);
        let target_inv_p = target_inv_perspective(target);
        self.geometry_animating = [
            (&self.scale, target.scale),
            (&self.scale_x, target.scale_x),
            (&self.scale_y, target.scale_y),
            (&self.rotation, target.rotation),
            (&self.rotate_x, target.rotate_x),
            (&self.rotate_y, target.rotate_y),
            (&self.inv_perspective, target_inv_p),
        ]
        .into_iter()
        .any(|(spring, goal)| spring.velocity != 0.0 || (spring.value - goal).abs() > f32::EPSILON);
        if self.pose.rect != rect {
            self.pose.rect = rect;
            true
        } else {
            false
        }
    }

    pub(super) fn step(
        &mut self,
        target: &WindowPose,
        motion: Motion,
        use_overview_omega: bool,
    ) -> StepStatus {
        let cfg = motion.cfg;
        let (pos_omega, scale_omega) = if use_overview_omega {
            (cfg.overview_omega, cfg.overview_omega)
        } else {
            (cfg.geometry_omega, cfg.visual_omega)
        };
        let target_inv_p = target_inv_perspective(target);
        // Every spring advances, even if an earlier one is still active.
        let mut geom_active = motion.pixels(&mut self.x, target.rect.x, pos_omega);
        geom_active |= motion.pixels(&mut self.y, target.rect.y, pos_omega);
        geom_active |= motion.pixels(&mut self.width, target.rect.width, cfg.geometry_omega);
        geom_active |= motion.pixels(&mut self.height, target.rect.height, cfg.geometry_omega);
        let mut scale_active = motion.scalar(&mut self.scale, target.scale, scale_omega);
        scale_active |= motion.scalar(&mut self.scale_x, target.scale_x, scale_omega);
        scale_active |= motion.scalar(&mut self.scale_y, target.scale_y, scale_omega);
        geom_active |= scale_active;
        geom_active |= motion.scalar(&mut self.rotation, target.rotation, cfg.visual_omega);
        geom_active |= motion.scalar(&mut self.rotate_x, target.rotate_x, cfg.visual_omega);
        geom_active |= motion.scalar(&mut self.rotate_y, target.rotate_y, cfg.visual_omega);
        geom_active |= motion.scalar(&mut self.inv_perspective, target_inv_p, cfg.visual_omega);
        self.geometry_animating = geom_active;
        let opacity_active = motion.scalar(&mut self.opacity, target.opacity, cfg.visual_omega);
        StepStatus {
            any_active: geom_active || opacity_active,
            scale_active,
            changed: self.update_pose(target),
        }
    }

    pub(super) fn ignores_pointer(&self) -> bool {
        self.pose.hidden || self.pose.opacity <= 0.01
    }

    fn resolve_perspective(&self, target: &WindowPose) -> f32 {
        let inv = self.inv_perspective.value;
        if inv == target_inv_perspective(target) {
            return target.perspective;
        }
        if inv <= MIN_INV_PERSPECTIVE {
            0.0
        } else {
            1.0 / inv
        }
    }

    fn sample_pose(&self, target: &WindowPose) -> WindowPose {
        WindowPose {
            rect: Rect::new(
                self.x.value,
                self.y.value,
                self.width.value.max(1.0),
                self.height.value.max(1.0),
            ),
            scale: self.scale.value.max(0.05),
            scale_x: self.scale_x.value.max(0.05),
            scale_y: self.scale_y.value.max(0.05),
            anchor: target.anchor,
            rotation: self.rotation.value,
            rotate_x: self.rotate_x.value,
            rotate_y: self.rotate_y.value,
            perspective: self.resolve_perspective(target),
            z_index: target.z_index,
            opacity: self.opacity.value.clamp(0.0, 1.0),
            decorations: target.decorations,
            hidden: target.hidden,
            hover_focusable: target.hover_focusable,
            tab_strip: target.tab_strip.clone(),
        }
    }

    fn update_pose(&mut self, target: &WindowPose) -> bool {
        let next = self.sample_pose(target);
        if self.pose != next {
            self.pose = next;
            true
        } else {
            false
        }
    }
}
