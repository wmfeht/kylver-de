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
            rotation: SpringScalar::new(pose.rotation),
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
        // Every spring advances, even if an earlier one is still active.
        let mut geom_active = motion.pixels(&mut self.x, target.rect.x, pos_omega);
        geom_active |= motion.pixels(&mut self.y, target.rect.y, pos_omega);
        geom_active |= motion.pixels(&mut self.width, target.rect.width, cfg.geometry_omega);
        geom_active |= motion.pixels(&mut self.height, target.rect.height, cfg.geometry_omega);
        let scale_active = motion.scalar(&mut self.scale, target.scale, scale_omega);
        geom_active |= scale_active;
        geom_active |= motion.scalar(&mut self.rotation, target.rotation, cfg.visual_omega);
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

    fn attributes_changed(&self, target: &WindowPose, opacity: f32) -> bool {
        self.pose.z_index != target.z_index
            || self.pose.opacity != opacity
            || self.pose.decorations != target.decorations
            || self.pose.hidden != target.hidden
            || self.pose.hover_focusable != target.hover_focusable
    }

    fn update_pose(&mut self, target: &WindowPose) -> bool {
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
            || self.attributes_changed(target, new_opacity)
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
        changed
    }
}
