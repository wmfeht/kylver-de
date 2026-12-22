// SPDX-License-Identifier: MIT

//! Logical projection, conservative damage bounds, and physical scissor regions.

use kylver_core::{Rect, WindowPose};

use super::{SceneFrame, SceneItem, SceneLoadOp, SsdDrawItem};
use crate::direct_scanout::OutputTransform;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PhysicalSize {
    pub(super) width: u32,
    pub(super) height: u32,
}

impl PhysicalSize {
    pub(super) fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub(super) fn validate(self, ctx: &crate::VulkanHostContext) -> Result<(), crate::GpuError> {
        if ctx.gpu_lost() {
            return Err(crate::GpuError::DeviceLost);
        }
        if self.is_empty() {
            return Err(crate::GpuError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        Ok(())
    }

    fn full_rect(self) -> PhysicalRect {
        PhysicalRect::full(self.width, self.height)
    }

    fn clamp(self, rect: PhysicalRect) -> Option<PhysicalRect> {
        rect.clamp_to(self.width, self.height)
    }

    fn partial_scissors(self, raw: &[PhysicalRect]) -> Option<Vec<PhysicalRect>> {
        let sanitized = sanitize_scissor_rects(raw, self.width, self.height);
        match sanitized.as_slice() {
            [only] if *only == self.full_rect() => None,
            _ => Some(sanitized),
        }
    }

    fn logical_size(self, scale: OutputScale, transform: OutputTransform) -> (f32, f32) {
        let pw = (self.width.max(1) as f32) / scale.0;
        let ph = (self.height.max(1) as f32) / scale.0;
        if transform.swaps_axes() {
            (ph.max(1.0), pw.max(1.0))
        } else {
            (pw.max(1.0), ph.max(1.0))
        }
    }
}

impl SceneFrame<'_> {
    pub(super) fn physical_size(&self) -> PhysicalSize {
        PhysicalSize {
            width: self.output_width,
            height: self.output_height,
        }
    }
}

/// Validated output scale shared by scene projection and SSD allocation.
#[derive(Clone, Copy)]
pub(super) struct OutputScale(f32);

impl From<f32> for OutputScale {
    fn from(scale: f32) -> Self {
        if scale.is_finite() && scale > 0.0 {
            Self(scale.clamp(0.5, 4.0))
        } else {
            Self(1.0)
        }
    }
}

/// Precomputed logical-to-physical NDC projection basis for [`super::SceneCompositor`].
///
/// Maps any output-local logical coordinate `(lx, ly)` into physical `wgpu` NDC via two fused
/// multiply-adds: `ndc = ndc_origin + lx * ndc_x_axis + ly * ndc_y_axis`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputNdcBasis {
    /// NDC delta per +1 logical X unit.
    pub ndc_x_axis: [f32; 2],
    /// NDC delta per +1 logical Y unit.
    pub ndc_y_axis: [f32; 2],
    /// Physical NDC coordinate corresponding to logical origin `(0, 0)`.
    pub ndc_origin: [f32; 2],
    /// Sanitized logical output dimensions `[width, height]` used to construct this basis.
    pub effective_logical_size: [f32; 2],
    /// Sanitized fractional output scale factor clamped to `[0.5, 4.0]` (or `1.0` when the
    /// supplied scale is non-finite or non-positive).
    pub effective_output_scale: f32,
}

impl OutputNdcBasis {
    /// Evaluates the physical `wgpu` NDC coordinate `[ndc_x, ndc_y]` for output-local logical
    /// point `(lx, ly)`.
    #[must_use]
    pub fn project_logical_point(&self, lx: f32, ly: f32) -> [f32; 2] {
        [
            self.ndc_origin[0] + lx * self.ndc_x_axis[0] + ly * self.ndc_y_axis[0],
            self.ndc_origin[1] + lx * self.ndc_x_axis[1] + ly * self.ndc_y_axis[1],
        ]
    }

    pub(super) fn for_output(
        size: PhysicalSize,
        logical_size: [f32; 2],
        output_scale: OutputScale,
        transform: OutputTransform,
    ) -> Self {
        let (lw, lh) = if logical_size.iter().all(|&v| v.is_finite() && v > 0.0) {
            (logical_size[0], logical_size[1])
        } else {
            size.logical_size(output_scale, transform)
        };
        let dx = 2.0 / lw.max(1.0);
        let dy = 2.0 / lh.max(1.0);

        let (ndc_origin, ndc_x_axis, ndc_y_axis) = match transform {
            OutputTransform::Normal => ([-1.0, 1.0], [dx, 0.0], [0.0, -dy]),
            OutputTransform::Rotate90 => ([-1.0, -1.0], [0.0, dx], [dy, 0.0]),
            OutputTransform::Rotate180 => ([1.0, -1.0], [-dx, 0.0], [0.0, dy]),
            OutputTransform::Rotate270 => ([1.0, 1.0], [0.0, -dx], [-dy, 0.0]),
            OutputTransform::Flipped => ([1.0, 1.0], [-dx, 0.0], [0.0, -dy]),
            OutputTransform::Flipped90 => ([-1.0, 1.0], [0.0, -dx], [dy, 0.0]),
            OutputTransform::Flipped180 => ([-1.0, -1.0], [dx, 0.0], [0.0, dy]),
            OutputTransform::Flipped270 => ([1.0, -1.0], [0.0, dx], [-dy, 0.0]),
        };

        OutputNdcBasis {
            ndc_x_axis,
            ndc_y_axis,
            ndc_origin,
            effective_logical_size: [lw, lh],
            effective_output_scale: output_scale.0,
        }
    }
}

/// Axis-aligned integer rectangle in physical framebuffer pixel coordinates
/// (`[x, x + width) × [y, y + height)`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct PhysicalRect {
    /// Left edge X coordinate in physical framebuffer pixels.
    pub x: u32,
    /// Top edge Y coordinate in physical framebuffer pixels.
    pub y: u32,
    /// Width in physical framebuffer pixels (`0` represents an empty rectangle).
    pub width: u32,
    /// Height in physical framebuffer pixels (`0` represents an empty rectangle).
    pub height: u32,
}

impl PhysicalRect {
    fn from_edges([x0, y0]: [u32; 2], [x1, y1]: [u32; 2]) -> Self {
        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }

    /// Creates a new [`PhysicalRect`] from origin `(x, y)` and extent `(width, height)`.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a full-output [`PhysicalRect`] covering `(0, 0, width, height)`.
    #[must_use]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Returns `true` when either dimension is zero.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns the exclusive right edge `x + width` (saturating on overflow).
    #[must_use]
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Returns the exclusive bottom edge `y + height` (saturating on overflow).
    #[must_use]
    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Returns the pixel area `width * height` in `u64` without overflow.
    #[must_use]
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Clamps this rectangle strictly inside `[0..max_width) × [0..max_height)`.
    ///
    /// Returns `None` if the clamped rectangle has zero width or zero height.
    #[must_use]
    pub fn clamp_to(self, max_width: u32, max_height: u32) -> Option<Self> {
        self.inflate(0, max_width, max_height)
    }

    /// Returns the intersection of `self` and `other`, or `None` when empty.
    #[must_use]
    pub(super) fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        (x1 > x0 && y1 > y0).then(|| Self::from_edges([x0, y0], [x1, y1]))
    }

    /// Returns `true` when `self` and `other` share at least one physical pixel.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Returns `true` when `self` completely contains `other`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        if other.is_empty() {
            return true;
        }
        if self.is_empty() {
            return false;
        }
        self.x <= other.x
            && self.y <= other.y
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }

    /// Returns the smallest bounding [`PhysicalRect`] enclosing both `self` and `other`.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::from_edges([x0, y0], [x1, y1])
    }

    /// Returns `true` when this rectangle covers the entire `[0..output_width) × [0..output_height)`
    /// framebuffer.
    #[must_use]
    pub const fn covers_output(self, output_width: u32, output_height: u32) -> bool {
        output_width > 0
            && output_height > 0
            && self.x == 0
            && self.y == 0
            && self.width >= output_width
            && self.height >= output_height
    }

    /// Expands this rectangle outward by `pad` pixels on all four sides and clamps it to
    /// `[0..max_width) × [0..max_height)`.
    #[must_use]
    pub fn inflate(self, pad: u32, max_width: u32, max_height: u32) -> Option<Self> {
        if self.is_empty() {
            return None;
        }
        let x0 = self.x.saturating_sub(pad).min(max_width);
        let y0 = self.y.saturating_sub(pad).min(max_height);
        let x1 = self.right().saturating_add(pad).min(max_width);
        let y1 = self.bottom().saturating_add(pad).min(max_height);

        let rect = Self::from_edges([x0, y0], [x1, y1]);
        (!rect.is_empty()).then_some(rect)
    }

    fn merges_with(self, other: Self) -> bool {
        if self.intersects(other) {
            return true;
        }
        let same_rows = (self.y, self.height) == (other.y, other.height);
        let same_columns = (self.x, self.width) == (other.x, other.width);
        let touching_x = self.right() == other.x || other.right() == self.x;
        let touching_y = self.bottom() == other.y || other.bottom() == self.y;
        (same_rows && touching_x) || (same_columns && touching_y)
    }
}

/// Sanitizes physical scissor rectangles into pairwise-disjoint, non-empty rectangles strictly
/// clamped inside `[0..output_width) × [0..output_height)` so `wgpu::RenderPass::set_scissor_rect`
/// never panics and semi-transparent draws are never double-blended in overlapping regions.
#[must_use]
pub fn sanitize_scissor_rects(
    rects: &[PhysicalRect],
    output_width: u32,
    output_height: u32,
) -> Vec<PhysicalRect> {
    let output = PhysicalSize {
        width: output_width,
        height: output_height,
    };
    if output.is_empty() || rects.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<PhysicalRect> = Vec::with_capacity(rects.len());
    for rect in rects {
        let Some(clamped) = output.clamp(*rect) else {
            continue;
        };
        if clamped == output.full_rect() {
            return vec![clamped];
        }
        out.push(clamped);
    }
    merge_overlapping_physical_rects(&mut out, output);
    out
}

/// Iteratively merges any overlapping (or edge-adjacent matching-span) rectangles in `rects`
/// until all remaining entries are pairwise disjoint.
fn merge_overlapping_physical_rects(rects: &mut Vec<PhysicalRect>, size: PhysicalSize) {
    while let Some((i, j)) = first_mergeable_pair(rects) {
        let combined = rects[i].union(rects[j]);
        if combined == size.full_rect() {
            rects.clear();
            rects.push(combined);
            return;
        }
        rects[i] = combined;
        let _ = rects.swap_remove(j);
    }
}

fn first_mergeable_pair(rects: &[PhysicalRect]) -> Option<(usize, usize)> {
    for (i, rect) in rects.iter().enumerate() {
        if let Some(j) = (i + 1..rects.len()).find(|&j| rect.merges_with(rects[j])) {
            return Some((i, j));
        }
    }
    None
}

/// Floating-point extent of projected corners, before rasterizer padding.
struct ProjectedBounds {
    min: [f32; 2],
    max: [f32; 2],
}

impl ProjectedBounds {
    fn empty() -> Self {
        Self {
            min: [f32::INFINITY; 2],
            max: [f32::NEG_INFINITY; 2],
        }
    }

    fn include(&mut self, [x, y]: [f32; 2]) {
        self.min = [self.min[0].min(x), self.min[1].min(y)];
        self.max = [self.max[0].max(x), self.max[1].max(y)];
    }

    /// Inflate by one physical pixel for anti-aliasing and clamp to the framebuffer.
    fn rasterized(self, size: PhysicalSize) -> Option<PhysicalRect> {
        let pw = size.width as f32;
        let ph = size.height as f32;
        let x0 = (self.min[0].floor() - 1.0).clamp(0.0, pw) as u32;
        let y0 = (self.min[1].floor() - 1.0).clamp(0.0, ph) as u32;
        let x1 = (self.max[0].ceil() + 1.0).clamp(0.0, pw) as u32;
        let y1 = (self.max[1].ceil() + 1.0).clamp(0.0, ph) as u32;
        let rect = PhysicalRect::from_edges([x0, y0], [x1, y1]);
        (!rect.is_empty()).then_some(rect)
    }
}

/// Computes the HiDPI physical pixel dimensions `ceil(logical_dim * output_scale)` for an
/// offscreen SSD or decoration texture, clamped cleanly to `1..=max_texture_dim`.
#[must_use]
pub fn hidpi_ssd_surface_size(
    logical_width: f32,
    logical_height: f32,
    output_scale: f32,
    max_texture_dim: u32,
) -> (u32, u32) {
    let OutputScale(scale) = output_scale.into();
    let cap = max_texture_dim.max(1);
    let clamp_dim = |logical: f32| -> u32 {
        let scaled = logical * scale;
        if !scaled.is_finite() || scaled <= 1.0 {
            return 1;
        }
        let rounded = scaled.ceil();
        if rounded >= cap as f32 {
            cap
        } else {
            (rounded as u32).max(1)
        }
    };
    (clamp_dim(logical_width), clamp_dim(logical_height))
}

pub(super) fn drawable_rect(rect: &Rect) -> bool {
    [rect.x, rect.y, rect.width, rect.height]
        .iter()
        .all(|v| v.is_finite())
        && rect.width > 0.0
        && rect.height > 0.0
}

fn pose_is_drawable(pose: &WindowPose, opacity_override: Option<f32>) -> bool {
    let opacity = opacity_override.unwrap_or(pose.opacity);
    drawable_rect(&pose.rect)
        && opacity.is_finite()
        && opacity > 0.0
        && pose.projected_corners().is_some()
}

impl SsdDrawItem<'_> {
    pub(super) fn is_drawable(&self) -> bool {
        !self.instances.is_empty() && pose_is_drawable(&self.pose, None)
    }
}

impl SceneItem<'_> {
    pub(super) fn is_drawable(&self) -> bool {
        match self {
            Self::SolidRect { pose, .. } => pose_is_drawable(pose, None),
            Self::TexturedQuad { quad, .. } => pose_is_drawable(&quad.pose, quad.opacity_override),
            Self::SsdOverlay(item) => item.is_drawable(),
            Self::PhysicalTexturedQuad {
                phys_rect: [_, _, width, height],
                ..
            } => *width != 0 && *height != 0,
            Self::SetScreenClip(_) => false,
        }
    }
}

/// `None` damage means full output; `Some([])` preserves all framebuffer pixels.
pub(super) struct PassGeometry {
    pub(super) basis: OutputNdcBasis,
    pub(super) size: PhysicalSize,
    pub(super) transform: OutputTransform,
    pub(super) scissors: Option<Vec<PhysicalRect>>,
}

impl PassGeometry {
    pub(super) fn new(frame: &SceneFrame<'_>, damage: Option<&[PhysicalRect]>) -> Self {
        let size = frame.physical_size();
        let basis = OutputNdcBasis::for_output(
            size,
            frame.logical_size,
            frame.output_scale.into(),
            frame.output_transform,
        );
        let scissors = damage.and_then(|raw| size.partial_scissors(raw));
        Self {
            basis,
            size,
            transform: frame.output_transform,
            scissors,
        }
    }

    pub(super) fn logical_rect_to_physical(&self, rect: Rect) -> Option<PhysicalRect> {
        if self.size.is_empty() || !drawable_rect(&rect) {
            return None;
        }
        let pw = self.size.width as f32;
        let ph = self.size.height as f32;
        let p0 = self.basis.project_logical_point(rect.x, rect.y);
        let p1 = self
            .basis
            .project_logical_point(rect.x + rect.width, rect.y + rect.height);
        let to_px =
            |ndc: [f32; 2]| -> [f32; 2] { [(ndc[0] + 1.0) * 0.5 * pw, (1.0 - ndc[1]) * 0.5 * ph] };
        let a = to_px(p0);
        let b = to_px(p1);
        let x0 = a[0].min(b[0]).round().clamp(0.0, pw) as u32;
        let y0 = a[1].min(b[1]).round().clamp(0.0, ph) as u32;
        let x1 = a[0].max(b[0]).round().clamp(0.0, pw) as u32;
        let y1 = a[1].max(b[1]).round().clamp(0.0, ph) as u32;
        let phys = PhysicalRect::from_edges([x0, y0], [x1, y1]);
        (!phys.is_empty()).then_some(phys)
    }

    pub(super) fn clear_scissors(&self, op: SceneLoadOp) -> bool {
        self.scissors.as_ref().is_some_and(|s| !s.is_empty()) && op == SceneLoadOp::Clear
    }

    pub(super) fn bounds(&self, item: &SceneItem<'_>) -> Option<PhysicalRect> {
        let pose = match item {
            SceneItem::SolidRect { pose, .. } => pose,
            SceneItem::TexturedQuad { quad, .. } => &quad.pose,
            SceneItem::SsdOverlay(ssd) => &ssd.pose,
            SceneItem::PhysicalTexturedQuad { phys_rect, .. } => {
                let [x, y, width, height] = *phys_rect;
                return self.size.clamp(PhysicalRect::new(x, y, width, height));
            }
            SceneItem::SetScreenClip(_) => return None,
        };
        self.pose_bounds(pose)
    }

    fn pose_bounds(&self, pose: &WindowPose) -> Option<PhysicalRect> {
        if self.size.is_empty() {
            return None;
        }
        let corners = pose.projected_corners()?;
        let mut bounds = ProjectedBounds::empty();
        for (logical_x, logical_y) in corners {
            let ndc = self.basis.project_logical_point(logical_x, logical_y);
            let px = (ndc[0] + 1.0) * 0.5 * self.size.width as f32;
            let py = (1.0 - ndc[1]) * 0.5 * self.size.height as f32;
            if !px.is_finite() || !py.is_finite() {
                return Some(self.size.full_rect());
            }
            bounds.include([px, py]);
        }
        bounds.rasterized(self.size)
    }
}
