// SPDX-License-Identifier: MIT

use crate::layout_contract::TabStripSpec;
use crate::{MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};

pub const MIN_WORKSPACE_COUNT: u32 = 1;
pub const MAX_WORKSPACE_COUNT: u32 = 10;
pub const DEFAULT_WORKSPACE_COUNT: u32 = 5;

#[must_use]
pub const fn clamp_workspace_count(count: u32) -> u32 {
    if count < MIN_WORKSPACE_COUNT {
        MIN_WORKSPACE_COUNT
    } else if count > MAX_WORKSPACE_COUNT {
        MAX_WORKSPACE_COUNT
    } else {
        count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        let in_x = px >= self.x && px < self.x + self.width;
        let in_y = py >= self.y && py < self.y + self.height;
        in_x && in_y
    }

    #[must_use]
    fn contains_local(&self, local_x: f32, local_y: f32) -> bool {
        let in_x = local_x >= 0.0 && local_x < self.width;
        let in_y = local_y >= 0.0 && local_y < self.height;
        in_x && in_y
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

impl Size {
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    pub x: f32,
    pub y: f32,
}

impl Default for Anchor {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowChrome {
    #[default]
    None,
    Titlebar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChromeMode {
    #[default]
    None,
    Titlebar,
    TabStrip,
}

pub const MIN_PERSPECTIVE_W: f32 = 0.05;
const IDENTITY_TRANSFORM_EPS: f32 = 1e-4;
const DEGENERATE_COS_EPS: f32 = 1e-4;

#[derive(Debug, Clone, PartialEq)]
pub struct WindowPose {
    pub rect: Rect,
    pub scale: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub anchor: Anchor,
    pub rotation: f32,
    pub rotate_x: f32,
    pub rotate_y: f32,
    pub perspective: f32,
    pub z_index: i32,
    pub opacity: f32,
    pub chrome: WindowChrome,
    pub hidden: bool,
    pub hover_focusable: bool,
    pub tab_strip: Option<TabStripSpec>,
}

impl WindowPose {
    #[must_use]
    pub const fn chrome_mode(&self) -> ChromeMode {
        if self.tab_strip.is_some() {
            ChromeMode::TabStrip
        } else if matches!(self.chrome, WindowChrome::Titlebar) {
            ChromeMode::Titlebar
        } else {
            ChromeMode::None
        }
    }
}

impl Default for WindowPose {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            scale: 1.0,
            scale_x: 1.0,
            scale_y: 1.0,
            anchor: Anchor::default(),
            rotation: 0.0,
            rotate_x: 0.0,
            rotate_y: 0.0,
            perspective: 0.0,
            z_index: 0,
            opacity: 1.0,
            chrome: WindowChrome::None,
            hidden: false,
            hover_focusable: true,
            tab_strip: None,
        }
    }
}

struct PoseBasis {
    origin_x: f64,
    origin_y: f64,
    anchor_local_x: f64,
    anchor_local_y: f64,
    sx: f64,
    sy: f64,
    u: [f64; 3],
    v: [f64; 3],
    inv_d: f64,
}

fn pose_is_opaque(pose: &WindowPose) -> bool {
    pose.opacity.is_finite() && pose.opacity > 0.0
}

fn pose_inputs_finite(pose: &WindowPose, offset: (f32, f32)) -> bool {
    let inputs = [
        f64::from(pose.rect.x),
        f64::from(pose.rect.y),
        f64::from(offset.0),
        f64::from(offset.1),
        f64::from(pose.rect.width),
        f64::from(pose.rect.height),
        f64::from(pose.anchor.x),
        f64::from(pose.anchor.y),
        f64::from(pose.scale),
        f64::from(pose.scale_x),
        f64::from(pose.scale_y),
        f64::from(pose.rotation),
        f64::from(pose.rotate_x),
        f64::from(pose.rotate_y),
        f64::from(pose.perspective),
    ];
    inputs.into_iter().all(f64::is_finite)
}

fn effective_scale_f64(pose: &WindowPose) -> Option<(f64, f64)> {
    let sx = f64::from(pose.scale) * f64::from(pose.scale_x);
    let sy = f64::from(pose.scale) * f64::from(pose.scale_y);
    let eps = f64::from(f32::EPSILON);
    let sx_ok = sx.is_finite() && sx > eps;
    let sy_ok = sy.is_finite() && sy > eps;
    (sx_ok && sy_ok).then_some((sx, sy))
}

fn inv_perspective_f64(perspective: f32) -> Option<f64> {
    if perspective < 0.0 {
        return None;
    }
    if perspective == 0.0 {
        return Some(0.0);
    }
    let inv = 1.0 / f64::from(perspective);
    inv.is_finite().then_some(inv)
}

fn rotation_columns(pose: &WindowPose) -> Option<([f64; 3], [f64; 3])> {
    let (sin_z, cos_z) = f64::from(pose.rotation).sin_cos();
    let (sin_x, cos_x) = f64::from(pose.rotate_x).sin_cos();
    let (sin_y, cos_y) = f64::from(pose.rotate_y).sin_cos();
    if (cos_x * cos_y).abs() < f64::from(DEGENERATE_COS_EPS) {
        return None;
    }
    // Columns 0 and 1 of R = R_z(rotation) * R_y(rotate_y) * R_x(rotate_x).
    let u = [cos_z * cos_y, sin_z * cos_y, -sin_y];
    let v = [
        cos_z * sin_y * sin_x - sin_z * cos_x,
        sin_z * sin_y * sin_x + cos_z * cos_x,
        cos_y * sin_x,
    ];
    Some((u, v))
}

impl PoseBasis {
    fn from_pose(pose: &WindowPose, offset: (f32, f32)) -> Option<Self> {
        if !pose_inputs_finite(pose, offset) {
            return None;
        }
        if pose.rect.width <= 0.0 || pose.rect.height <= 0.0 {
            return None;
        }
        let (sx, sy) = effective_scale_f64(pose)?;
        let (u, v) = rotation_columns(pose)?;
        let inv_d = inv_perspective_f64(pose.perspective)?;
        let anchor_local_x = f64::from(pose.rect.width) * f64::from(pose.anchor.x);
        let anchor_local_y = f64::from(pose.rect.height) * f64::from(pose.anchor.y);
        Some(Self {
            origin_x: f64::from(pose.rect.x) + f64::from(offset.0) + anchor_local_x,
            origin_y: f64::from(pose.rect.y) + f64::from(offset.1) + anchor_local_y,
            anchor_local_x,
            anchor_local_y,
            sx,
            sy,
            u,
            v,
            inv_d,
        })
    }

    fn project_f64(&self, local_x: f64, local_y: f64) -> Option<(f64, f64)> {
        if !local_x.is_finite() || !local_y.is_finite() {
            return None;
        }
        let rx = (local_x - self.anchor_local_x) * self.sx;
        let ry = (local_y - self.anchor_local_y) * self.sy;
        let px = rx * self.u[0] + ry * self.v[0];
        let py = rx * self.u[1] + ry * self.v[1];
        let pz = rx * self.u[2] + ry * self.v[2];
        let w = 1.0 - pz * self.inv_d;
        if !w.is_finite() || w <= f64::from(MIN_PERSPECTIVE_W) {
            return None;
        }
        let sx = self.origin_x + px / w;
        let sy = self.origin_y + py / w;
        (sx.is_finite() && sy.is_finite()).then_some((sx, sy))
    }

    fn unproject_f64(&self, screen_x: f64, screen_y: f64) -> Option<(f64, f64)> {
        if !screen_x.is_finite() || !screen_y.is_finite() {
            return None;
        }
        let dx = screen_x - self.origin_x;
        let dy = screen_y - self.origin_y;
        // Eliminating w = 1 - inv_d * z yields a 2x2 linear system equivalent to ray-plane
        // intersection / inverse 2D homography; det equals dot(normal, ray_to_camera).
        let a00 = self.u[0] + self.inv_d * dx * self.u[2];
        let a01 = self.v[0] + self.inv_d * dx * self.v[2];
        let a10 = self.u[1] + self.inv_d * dy * self.u[2];
        let a11 = self.v[1] + self.inv_d * dy * self.v[2];
        let det = a00 * a11 - a01 * a10;
        if !det.is_finite() || det.abs() < f64::from(DEGENERATE_COS_EPS) {
            return None;
        }
        let rx = (dx * a11 - dy * a01) / det;
        let ry = (a00 * dy - a10 * dx) / det;
        let pz = rx * self.u[2] + ry * self.v[2];
        let w = 1.0 - pz * self.inv_d;
        if !w.is_finite() || w <= f64::from(MIN_PERSPECTIVE_W) {
            return None;
        }
        let lx = rx / self.sx + self.anchor_local_x;
        let ly = ry / self.sy + self.anchor_local_y;
        (lx.is_finite() && ly.is_finite()).then_some((lx, ly))
    }
}

impl WindowPose {
    #[must_use]
    pub const fn effective_scale(&self) -> (f32, f32) {
        (self.scale * self.scale_x, self.scale * self.scale_y)
    }

    #[must_use]
    pub fn has_non_uniform_or_3d_transform(&self) -> bool {
        let non_unit = [self.scale_x, self.scale_y]
            .into_iter()
            .any(|v| !v.is_finite() || (v - 1.0).abs() > IDENTITY_TRANSFORM_EPS);
        let non_zero = [self.rotate_x, self.rotate_y]
            .into_iter()
            .any(|v| !v.is_finite() || v.abs() > IDENTITY_TRANSFORM_EPS);
        non_unit || non_zero || !self.perspective.is_finite()
    }

    #[must_use]
    pub fn is_identity_transform(&self) -> bool {
        (self.scale - 1.0).abs() <= IDENTITY_TRANSFORM_EPS
            && (self.rotation).abs() <= IDENTITY_TRANSFORM_EPS
            && !self.has_non_uniform_or_3d_transform()
    }

    #[must_use]
    fn is_hittable(&self) -> bool {
        !self.hidden && pose_is_opaque(self)
    }

    #[must_use]
    pub fn project_point(&self, local_x: f32, local_y: f32) -> Option<(f32, f32)> {
        self.project_point_with_offset((0.0, 0.0), (local_x, local_y))
    }

    #[must_use]
    pub fn project_point_with_offset(
        &self,
        offset: (f32, f32),
        local: (f32, f32),
    ) -> Option<(f32, f32)> {
        let (sx, sy) =
            self.project_point_with_offset_f64(offset, (f64::from(local.0), f64::from(local.1)))?;
        let (sx32, sy32) = (sx as f32, sy as f32);
        (sx32.is_finite() && sy32.is_finite()).then_some((sx32, sy32))
    }

    #[must_use]
    pub fn project_point_with_offset_f64(
        &self,
        offset: (f32, f32),
        local: (f64, f64),
    ) -> Option<(f64, f64)> {
        let basis = PoseBasis::from_pose(self, offset)?;
        basis.project_f64(local.0, local.1)
    }

    #[must_use]
    pub fn unproject_point(&self, screen_x: f32, screen_y: f32) -> Option<(f32, f32)> {
        self.unproject_point_with_offset((0.0, 0.0), (screen_x, screen_y))
    }

    #[must_use]
    pub fn unproject_point_with_offset(
        &self,
        offset: (f32, f32),
        screen: (f32, f32),
    ) -> Option<(f32, f32)> {
        let (lx, ly) =
            self.unproject_point_f64(offset, (f64::from(screen.0), f64::from(screen.1)))?;
        let (lx32, ly32) = (lx as f32, ly as f32);
        (lx32.is_finite() && ly32.is_finite()).then_some((lx32, ly32))
    }

    #[must_use]
    pub fn unproject_point_f64(
        &self,
        offset: (f32, f32),
        screen: (f64, f64),
    ) -> Option<(f64, f64)> {
        let basis = PoseBasis::from_pose(self, offset)?;
        basis.unproject_f64(screen.0, screen.1)
    }

    #[must_use]
    pub fn projected_corners(&self) -> Option<[(f32, f32); 4]> {
        let basis = PoseBasis::from_pose(self, (0.0, 0.0))?;
        let w = f64::from(self.rect.width);
        let h = f64::from(self.rect.height);
        let mut out = [(0.0_f32, 0.0_f32); 4];
        for (slot, (lx, ly)) in out.iter_mut().zip([(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)]) {
            let (sx, sy) = basis.project_f64(lx, ly)?;
            let (sx32, sy32) = (sx as f32, sy as f32);
            if !sx32.is_finite() || !sy32.is_finite() {
                return None;
            }
            *slot = (sx32, sy32);
        }
        Some(out)
    }

    #[must_use]
    pub fn projected_aabb(&self) -> Option<Rect> {
        let corners = self.projected_corners()?;
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for (cx, cy) in corners {
            min_x = min_x.min(cx);
            min_y = min_y.min(cy);
            max_x = max_x.max(cx);
            max_y = max_y.max(cy);
        }
        Some(Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        ))
    }

    #[must_use]
    pub fn hit_test_local(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if !self.is_hittable() || self.projected_corners().is_none() {
            return None;
        }
        let (local_x, local_y) = self.unproject_point(px, py)?;
        self.rect
            .contains_local(local_x, local_y)
            .then_some((local_x, local_y))
    }

    #[must_use]
    pub fn projection_basis_rows(&self) -> Option<[[f32; 3]; 3]> {
        self.projected_corners()?;
        let basis = PoseBasis::from_pose(self, (0.0, 0.0))?;
        let ax = basis.anchor_local_x;
        let ay = basis.anchor_local_y;
        let ux = basis.u[0] * basis.sx;
        let uy = basis.u[1] * basis.sx;
        let uz = basis.u[2] * basis.sx;
        let vx = basis.v[0] * basis.sy;
        let vy = basis.v[1] * basis.sy;
        let vz = basis.v[2] * basis.sy;
        let w_dx = -basis.inv_d * uz;
        let w_dy = -basis.inv_d * vz;
        let w_0 = 1.0 - ax * w_dx - ay * w_dy;
        let ox = basis.origin_x;
        let oy = basis.origin_y;
        Some([
            [
                (ux + ox * w_dx) as f32,
                (vx + ox * w_dy) as f32,
                (ox * w_0 - ax * ux - ay * vx) as f32,
            ],
            [
                (uy + oy * w_dx) as f32,
                (vy + oy * w_dy) as f32,
                (oy * w_0 - ax * uy - ay * vy) as f32,
            ],
            [w_dx as f32, w_dy as f32, w_0 as f32],
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowSizeHints {
    pub min_width: i32,
    pub min_height: i32,
    pub max_width: i32,
    pub max_height: i32,
}

const fn normalize_axis_bounds(raw_min: i32, raw_max: i32) -> (i32, i32) {
    let min_v = if raw_min > 0 { raw_min } else { 0 };
    let max_v = if raw_max > 0 { raw_max } else { 0 };
    if max_v > 0 && min_v > max_v {
        (min_v, min_v)
    } else {
        (min_v, max_v)
    }
}

impl WindowSizeHints {
    pub const UNCONSTRAINED: Self = Self {
        min_width: 0,
        min_height: 0,
        max_width: 0,
        max_height: 0,
    };

    #[must_use]
    pub const fn normalized(self) -> Self {
        let (min_width, max_width) = normalize_axis_bounds(self.min_width, self.max_width);
        let (min_height, max_height) = normalize_axis_bounds(self.min_height, self.max_height);
        Self {
            min_width,
            min_height,
            max_width,
            max_height,
        }
    }

    #[must_use]
    pub const fn is_fixed_width(self) -> bool {
        let h = self.normalized();
        h.min_width > 0 && h.min_width == h.max_width
    }

    #[must_use]
    pub const fn is_fixed_height(self) -> bool {
        let h = self.normalized();
        h.min_height > 0 && h.min_height == h.max_height
    }

    #[must_use]
    pub const fn is_fixed_size(self) -> bool {
        self.is_fixed_width() && self.is_fixed_height()
    }

    #[must_use]
    pub fn clamp_floating_width(self, candidate: f32) -> f32 {
        let h = self.normalized();
        clamp_axis_floating(candidate, h.min_width, h.max_width, MIN_WINDOW_WIDTH)
    }

    #[must_use]
    pub fn clamp_floating_height(self, candidate: f32) -> f32 {
        let h = self.normalized();
        clamp_axis_floating(candidate, h.min_height, h.max_height, MIN_WINDOW_HEIGHT)
    }
}

fn clamp_axis_floating(candidate: f32, min_px: i32, max_px: i32, core_min: f32) -> f32 {
    if min_px > 0 && min_px == max_px {
        return min_px as f32;
    }
    if max_px <= 0 {
        let lo = if min_px > 0 {
            (min_px as f32).max(core_min)
        } else {
            core_min
        };
        return candidate.max(lo);
    }
    let hi = (max_px as f32).max(1.0);
    let lo = compute_bounded_axis_min(min_px, hi, core_min);
    candidate.clamp(lo, hi)
}

fn compute_bounded_axis_min(min_px: i32, hi: f32, core_min: f32) -> f32 {
    if min_px <= 0 {
        return core_min.min(hi);
    }
    if hi < core_min {
        (min_px as f32).min(hi)
    } else {
        (min_px as f32).max(core_min).min(hi)
    }
}
