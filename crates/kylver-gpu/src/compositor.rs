//! Single-pass `wgpu` scene compositor (`SceneCompositor`), Smithay-free scene IR, analytical
//! rounded-rectangle SDF clipping, full 2D [`WindowPose`] transforms, and integrated in-compositor
//! Rune SSD rendering.
//!
//! This module is 100% safe Rust (zero `unsafe` blocks) and strictly free of Smithay and
//! `kylver-ssd` dependencies so crate layering invariants hold cleanly. Callers supply pure
//! [`kylver_core`] poses, [`crate::client_import`] texture caches, [`crate::MemfdPanelHost`]
//! panels, and optional `&[rune::render::Instance]` + `&mut rune::text::Atlas` streams for
//! in-compositor SSD overlays.
//!
//! All passes (dirty SSD rasterization + base/overlay scene compositing) encode into a
//! caller-provided `&mut wgpu::CommandEncoder` without submitting, enabling `WP-B6` backdrop blur
//! and `WP-B9`/`WP-B10` presentation backends to batch an entire output VSync into **one**
//! `wgpu::Queue::submit`.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::sync::mpsc;

use bytemuck::{Pod, Zeroable};
use kylver_core::{Rect, WindowId, WindowPose};
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use rune::text::{ATLAS_SIZE, Atlas};
use tracing::trace;

use crate::backdrop_blur::{BackdropBlurPipeline, BackdropCacheKey};
use crate::client_import::{
    ClientBufferId, DmabufImportCache, ImportedClientTexture, ShmTextureCache,
    SinglePixelTextureCache,
};
use crate::device::VulkanHostContext;
use crate::direct_scanout::OutputTransform;
use crate::error::GpuError;
use crate::format_table::ClientFormatInfo;
use crate::panel_host::{MemfdPanelHost, PanelId};

/// WGSL source for the unified textured + solid-fill scene compositor shader.
pub const SCENE_WGSL: &str = include_str!("shaders/scene.wgsl");

/// WGSL source for the lightweight fullscreen post-composite 3×3 RGB [`ColorMatrixPass`] shader
/// (Night Light / color-temperature fallback when hardware DRM CRTC `CTM` is unavailable).
pub const COLOR_MATRIX_WGSL: &str = r#"
struct ColorMatrixUniforms {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> cm: ColorMatrixUniforms;

@group(1) @binding(0)
var src_tex: texture_2d<f32>;

@group(1) @binding(1)
var src_sampler: sampler;

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_color_matrix(@builtin(vertex_index) vid: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let pos = positions[vid];
    var out: VertexOut;
    out.clip_pos = vec4<f32>(pos, 0.0, 1.0);
    out.uv = vec2<f32>((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return out;
}

@fragment
fn fs_color_matrix(in: VertexOut) -> @location(0) vec4<f32> {
    let sampled = textureSample(src_tex, src_sampler, in.uv);
    let limit = clamp(sampled.a, 0.0, 1.0);
    let mapped = vec3<f32>(
        dot(cm.row0.xyz, sampled.rgb),
        dot(cm.row1.xyz, sampled.rgb),
        dot(cm.row2.xyz, sampled.rgb),
    );
    return vec4<f32>(clamp(mapped, vec3<f32>(0.0), vec3<f32>(limit)), limit);
}
"#;

/// Tolerance used by [`is_identity_color_matrix`] to skip redundant color-matrix passes.
const COLOR_MATRIX_IDENTITY_EPSILON: f32 = 1e-6;

/// Exact 3×3 row-major RGB identity matrix.
const IDENTITY_COLOR_MATRIX: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// Returns `true` when `matrix` is finite and matches the 3×3 identity matrix within `1e-6` on
/// every element (allowing [`SceneCompositor`] and [`ColorMatrixPass`] to execute zero extra
/// passes).
#[must_use]
pub fn is_identity_color_matrix(matrix: [f32; 9]) -> bool {
    matrix
        .iter()
        .zip(IDENTITY_COLOR_MATRIX.iter())
        .all(|(&val, &id)| val.is_finite() && (val - id).abs() <= COLOR_MATRIX_IDENTITY_EPSILON)
}

/// Uniform payload for [`ColorMatrixPass`] storing a 3×3 row-major RGB matrix padded to three
/// 16-byte `vec4<f32>` rows (48 bytes total, strict 16-byte WGSL uniform alignment).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct ColorMatrixUniforms {
    /// Matrix row 0: `[m00, m01, m02, 0.0]` (`R_out = dot(row0.xyz, rgb)`).
    pub row0: [f32; 4],
    /// Matrix row 1: `[m10, m11, m12, 0.0]` (`G_out = dot(row1.xyz, rgb)`).
    pub row1: [f32; 4],
    /// Matrix row 2: `[m20, m21, m22, 0.0]` (`B_out = dot(row2.xyz, rgb)`).
    pub row2: [f32; 4],
}

const _: () = {
    assert!(size_of::<ColorMatrixUniforms>() == 48);
    assert!(size_of::<ColorMatrixUniforms>().is_multiple_of(16));
};

impl ColorMatrixUniforms {
    /// Packs a row-major 3×3 RGB matrix `[r_r, r_g, r_b, g_r, g_g, g_b, b_r, b_g, b_b]` into
    /// 16-byte aligned uniform rows. Falls back to the exact identity matrix if any element is
    /// non-finite (`NaN` or `±Inf`).
    #[must_use]
    pub fn from_row_major(matrix: [f32; 9]) -> Self {
        let m = if matrix.iter().all(|v| v.is_finite()) {
            matrix
        } else {
            IDENTITY_COLOR_MATRIX
        };
        Self {
            row0: [m[0], m[1], m[2], 0.0],
            row1: [m[3], m[4], m[5], 0.0],
            row2: [m[6], m[7], m[8], 0.0],
        }
    }
}

/// Precomputed logical-to-physical NDC projection basis for [`SceneCompositor`].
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
}

/// Computes the [`OutputNdcBasis`] mapping output-local logical coordinates (`0..logical_size`)
/// onto the physical `(output_width, output_height)` framebuffer under `output_scale` and all 8
/// Wayland `wl_output::Transform` (counter-clockwise) [`OutputTransform`] orientations.
///
/// When either component of `logical_size` is non-positive or non-finite, derives logical
/// dimensions from `(output_width, output_height)` divided by `output_scale` (swapping axes for
/// `90°`/`270°` transforms).
#[must_use]
pub fn compute_output_ndc_basis(
    output_width: u32,
    output_height: u32,
    logical_size: [f32; 2],
    output_scale: f32,
    transform: OutputTransform,
) -> OutputNdcBasis {
    let effective_output_scale = if output_scale.is_finite() && output_scale > 0.0 {
        output_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };

    let (lw, lh) = if logical_size[0].is_finite()
        && logical_size[0] > 0.0
        && logical_size[1].is_finite()
        && logical_size[1] > 0.0
    {
        (logical_size[0], logical_size[1])
    } else {
        let pw = (output_width.max(1) as f32) / effective_output_scale;
        let ph = (output_height.max(1) as f32) / effective_output_scale;
        if transform.swaps_axes() {
            (ph.max(1.0), pw.max(1.0))
        } else {
            (pw.max(1.0), ph.max(1.0))
        }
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
        effective_output_scale,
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
        if self.is_empty() || max_width == 0 || max_height == 0 {
            return None;
        }
        let x0 = self.x.min(max_width);
        let y0 = self.y.min(max_height);
        let x1 = self.right().min(max_width);
        let y1 = self.bottom().min(max_height);
        let w = x1.saturating_sub(x0);
        let h = y1.saturating_sub(y0);
        (w > 0 && h > 0).then_some(Self::new(x0, y0, w, h))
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
        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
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
        if self.is_empty() || max_width == 0 || max_height == 0 {
            return None;
        }
        let x0 = self.x.saturating_sub(pad).min(max_width);
        let y0 = self.y.saturating_sub(pad).min(max_height);
        let x1 = self.right().saturating_add(pad).min(max_width);
        let y1 = self.bottom().saturating_add(pad).min(max_height);
        let w = x1.saturating_sub(x0);
        let h = y1.saturating_sub(y0);
        (w > 0 && h > 0).then_some(Self::new(x0, y0, w, h))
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
    if output_width == 0 || output_height == 0 || rects.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<PhysicalRect> = Vec::with_capacity(rects.len());
    for rect in rects {
        let Some(clamped) = rect.clamp_to(output_width, output_height) else {
            continue;
        };
        if clamped.covers_output(output_width, output_height) {
            return vec![PhysicalRect::full(output_width, output_height)];
        }
        out.push(clamped);
    }
    merge_overlapping_physical_rects(&mut out, output_width, output_height);
    out
}

/// Iteratively merges any overlapping (or edge-adjacent matching-span) rectangles in `rects`
/// until all remaining entries are pairwise disjoint.
fn merge_overlapping_physical_rects(
    rects: &mut Vec<PhysicalRect>,
    output_width: u32,
    output_height: u32,
) {
    loop {
        let mut merged_any = false;
        'outer: for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let a = rects[i];
                let b = rects[j];
                let touching_x =
                    (a.right() == b.x || b.right() == a.x) && a.y == b.y && a.height == b.height;
                let touching_y =
                    (a.bottom() == b.y || b.bottom() == a.y) && a.x == b.x && a.width == b.width;
                if a.intersects(b) || touching_x || touching_y {
                    let combined = a.union(b);
                    if combined.covers_output(output_width, output_height) {
                        rects.clear();
                        rects.push(PhysicalRect::full(output_width, output_height));
                        return;
                    }
                    rects[i] = combined;
                    let _ = rects.swap_remove(j);
                    merged_any = true;
                    break 'outer;
                }
            }
        }
        if !merged_any {
            break;
        }
    }
}

/// Computes the conservative physical pixel bounding box of a transformed [`WindowPose`] under
/// `basis`, inflated by 1 physical pixel for anti-aliasing / rasterizer boundary safety and
/// clamped to `[0..output_width) × [0..output_height)`.
fn compute_pose_physical_bounds(
    pose: &WindowPose,
    basis: &OutputNdcBasis,
    output_width: u32,
    output_height: u32,
) -> Option<PhysicalRect> {
    if output_width == 0 || output_height == 0 {
        return None;
    }
    let anchor_x = pose.rect.width * pose.anchor.x;
    let anchor_y = pose.rect.height * pose.anchor.y;
    let (sin_r, cos_r) = pose.rotation.sin_cos();
    let pw = output_width as f32;
    let ph = output_height as f32;

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for (ux, uy) in [(0.0_f32, 0.0_f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        let local_x = ux * pose.rect.width;
        let local_y = uy * pose.rect.height;
        let rel_x = (local_x - anchor_x) * pose.scale;
        let rel_y = (local_y - anchor_y) * pose.scale;
        let rot_x = rel_x * cos_r - rel_y * sin_r;
        let rot_y = rel_x * sin_r + rel_y * cos_r;
        let logical_x = pose.rect.x + anchor_x + rot_x;
        let logical_y = pose.rect.y + anchor_y + rot_y;
        let ndc = basis.project_logical_point(logical_x, logical_y);
        let px = (ndc[0] + 1.0) * 0.5 * pw;
        let py = (1.0 - ndc[1]) * 0.5 * ph;
        if !px.is_finite() || !py.is_finite() {
            return Some(PhysicalRect::full(output_width, output_height));
        }
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }

    let x0 = (min_x.floor() - 1.0).clamp(0.0, pw) as u32;
    let y0 = (min_y.floor() - 1.0).clamp(0.0, ph) as u32;
    let x1 = (max_x.ceil() + 1.0).clamp(0.0, pw) as u32;
    let y1 = (max_y.ceil() + 1.0).clamp(0.0, ph) as u32;
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    (w > 0 && h > 0).then_some(PhysicalRect::new(x0, y0, w, h))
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
    let scale = if output_scale.is_finite() && output_scale > 0.0 {
        output_scale.clamp(0.5, 4.0)
    } else {
        1.0
    };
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

/// Shader flag: draw `solid_color` (straight RGBA premultiplied in fragment shader) instead of
/// sampling the bound texture.
const FLAG_SOLID_COLOR: u32 = 1;
/// Shader flag: ignore sampled alpha and force `alpha = 1.0` (`XRGB*` / `XBGR*` formats).
const FLAG_FORCE_OPAQUE: u32 = 2;
/// Shader flag: swap red and blue channels (`AR30` / `XR30` formats where
/// `ClientFormatInfo::swaps_red_blue()` is `true`).
const FLAG_SWAP_RB: u32 = 4;
/// Shader flag: sampled texture holds straight (un-premultiplied) alpha and must be premultiplied.
const FLAG_TEXTURE_IS_STRAIGHT_ALPHA: u32 = 8;
/// Shader flag: clip fragments against `clip_rect` with corner radius `clip_corner_radius_px`.
const FLAG_CLIP_RECT: u32 = 16;

/// Initial number of draw slots pre-allocated in the dynamic uniform slab buffer.
const INITIAL_UNIFORM_SLAB_CAPACITY: usize = 64;

/// Uniform payload matching `QuadUniforms` in `crates/kylver-gpu/src/shaders/scene.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct QuadUniforms {
    ndc_x_axis: [f32; 2],
    ndc_y_axis: [f32; 2],
    ndc_origin: [f32; 2],
    rect_origin: [f32; 2],
    rect_size: [f32; 2],
    anchor_px: [f32; 2],
    scale: f32,
    rotation: f32,
    corner_radius_px: f32,
    opacity: f32,
    uv_origin: [f32; 2],
    uv_size: [f32; 2],
    solid_color: [f32; 4],
    output_scale: f32,
    flags: u32,
    clip_corner_radius_px: f32,
    _pad0: u32,
    clip_rect: [f32; 4],
}

const _: () = {
    assert!(size_of::<QuadUniforms>() == 128);
    assert!(size_of::<QuadUniforms>().is_multiple_of(16));
};

/// Sampling and pixel-format conversion flags for a [`SceneQuad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SceneQuadFlags {
    /// Ignore the sampled alpha channel and force `alpha = 1.0` (for `XRGB*` / `XBGR*` formats).
    pub force_opaque: bool,
    /// Swap the red and blue channels in the fragment shader (for `AR30` / `XR30` formats where
    /// [`ClientFormatInfo::swaps_red_blue`] returns `true`).
    pub swap_rb: bool,
    /// Premultiply `rgb` by `a` after sampling (set for straight-alpha textures; leave `false`
    /// for premultiplied Wayland surfaces and Rune panel/SSD textures).
    pub straight_alpha: bool,
}

impl SceneQuadFlags {
    /// Derives [`SceneQuadFlags`] from a [`ClientFormatInfo`] (setting `force_opaque` for `XRGB*`
    /// / `XBGR*` and `swap_rb` for `AR30` / `XR30`, assuming Wayland premultiplied alpha).
    #[must_use]
    pub const fn from_client_format(info: ClientFormatInfo) -> Self {
        Self {
            force_opaque: info.is_opaque,
            swap_rb: info.swaps_red_blue(),
            straight_alpha: false,
        }
    }

    const fn to_bitmask(self) -> u32 {
        let mut bits = 0_u32;
        if self.force_opaque {
            bits |= FLAG_FORCE_OPAQUE;
        }
        if self.swap_rb {
            bits |= FLAG_SWAP_RB;
        }
        if self.straight_alpha {
            bits |= FLAG_TEXTURE_IS_STRAIGHT_ALPHA;
        }
        bits
    }
}

/// Axis-aligned rounded-rectangle clip mask in a [`SceneQuad`]'s unscaled, unrotated logical
/// coordinate space (before `pose.scale` and `pose.rotation` around `pose.anchor`).
///
/// Allows child surfaces (such as Wayland subsurfaces or partially cropped root surfaces) to be
/// clipped cleanly against their parent window's rounded content rectangle without rounding the
/// child quad's own interior corners.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedClipRect {
    /// Unscaled logical bounding rectangle to clip against.
    pub rect: Rect,
    /// Corner radius in unscaled logical pixels (`0.0` = sharp rectangular clip).
    pub corner_radius_px: f32,
}

impl RoundedClipRect {
    /// Creates a [`RoundedClipRect`] from an unscaled logical rectangle and corner radius.
    #[must_use]
    pub const fn new(rect: Rect, corner_radius_px: f32) -> Self {
        Self {
            rect,
            corner_radius_px,
        }
    }
}

/// Geometry, UV crop, rounded-corner SDF radius, optional rounded clip mask, opacity, and
/// sampling flags for a textured compositor quad.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneQuad {
    /// Full 2D visual pose (`rect`, `scale`, `anchor`, `rotation`, `z_index`, `opacity`).
    pub pose: WindowPose,
    /// Rounded-rectangle SDF corner radius in window-local pixels (`0.0` = sharp corners).
    pub corner_radius_px: f32,
    /// Optional rounded-rectangle clip mask in the quad's unscaled logical space (separate from
    /// `pose.rect`), evaluated with analytical SDF anti-aliasing in the fragment shader.
    pub clip_rect: Option<RoundedClipRect>,
    /// Normalized `[0.0, 1.0]` UV source crop rectangle (defaults to full texture `0, 0, 1, 1`).
    pub uv_rect: Rect,
    /// Optional explicit opacity override in `[0.0, 1.0]` replacing `pose.opacity` when `Some`
    /// (for example `Some(pose.opacity * crossfade_alpha)` during resize crossfades).
    pub opacity_override: Option<f32>,
    /// Sampling and pixel-format conversion flags.
    pub flags: SceneQuadFlags,
}

impl SceneQuad {
    /// Creates a [`SceneQuad`] covering the full texture (`uv_rect = [0, 0, 1, 1]`) with sharp
    /// corners, no separate clip rect, and default premultiplied sampling flags.
    #[must_use]
    pub const fn new(pose: WindowPose) -> Self {
        Self {
            pose,
            corner_radius_px: 0.0,
            clip_rect: None,
            uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            opacity_override: None,
            flags: SceneQuadFlags {
                force_opaque: false,
                swap_rb: false,
                straight_alpha: false,
            },
        }
    }

    /// Returns the effective quad opacity clamped to `[0.0, 1.0]`.
    #[must_use]
    pub fn effective_opacity(&self) -> f32 {
        let raw = self.opacity_override.unwrap_or(self.pose.opacity);
        if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Texture lookup key identifying the backing GPU texture for a [`SceneItem::TexturedQuad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneTextureKey {
    /// Zero-copy imported client DMA-BUF in [`DmabufImportCache`].
    ClientBuffer(ClientBufferId),
    /// Uploaded `wl_shm` client buffer in [`ShmTextureCache`].
    ShmBuffer(ClientBufferId),
    /// Cached 1×1 single-pixel texture in [`SinglePixelTextureCache`]
    /// (`wp_single_pixel_buffer_v1`).
    SinglePixel([u8; 4]),
    /// Out-of-process Rune shell panel texture in [`MemfdPanelHost`].
    ShellPanel(PanelId),
    /// Caller-supplied external `wgpu::TextureView` registered in
    /// [`SceneResources::external_views`].
    ExternalView(u64),
    /// Per-panel cached frosted-glass backdrop (and optional drop shadow) texture owned by
    /// [`BackdropBlurPipeline`] and looked up via [`SceneResources::backdrop_blur`].
    CachedBackdrop(BackdropCacheKey),
}

/// In-compositor Server-Side Decoration (SSD) draw request backed by CPU-compiled Rune instances.
#[derive(Clone)]
pub struct SsdDrawItem<'a> {
    /// Owning managed window identifier (used to pool and dirty-cache per-window SSD textures).
    pub window_id: WindowId,
    /// Full 2D visual pose (`rect`, `scale`, `anchor`, `rotation`, `opacity`) applied when
    /// compositing the SSD chrome onto the output target.
    pub pose: WindowPose,
    /// Compiled 128-byte Rune draw instances in window-local coordinates (e.g. from `kylver-ssd`).
    pub instances: &'a [Instance],
    /// Optional monotonic content revision (e.g. from `SsdSceneBuilder::sync_window_with_revision`).
    ///
    /// When `Some(rev)`, skips per-frame `bytemuck::cast_slice` / `memcmp` instance comparisons in
    /// `O(1)` whenever `rev` matches the surface's last rendered revision.
    pub content_revision: Option<u64>,
}

impl fmt::Debug for SsdDrawItem<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SsdDrawItem")
            .field("window_id", &self.window_id)
            .field("pose", &self.pose)
            .field("instance_count", &self.instances.len())
            .field("content_revision", &self.content_revision)
            .finish()
    }
}

/// A single back-to-front ordered draw item inside a [`SceneFrame`].
#[derive(Debug, Clone)]
pub enum SceneItem<'a> {
    /// Solid-color rounded rectangle (backdrop scrims, grow-pad strips, fallback placeholders).
    ///
    /// `color` is straight RGBA `[r, g, b, a]` in `[0.0, 1.0]` and is premultiplied in the shader
    /// before blending with `pose.opacity` and SDF corner coverage.
    SolidRect {
        /// Full 2D visual pose (`rect`, `scale`, `anchor`, `rotation`, `opacity`).
        pose: WindowPose,
        /// Corner radius in window-local pixels (`0.0` = sharp corners).
        corner_radius_px: f32,
        /// Straight RGBA fill color `[r, g, b, a]` in `[0.0, 1.0]`.
        color: [f32; 4],
    },
    /// Textured quad (client windows, resize crossfades, popups, panels, software cursor).
    TexturedQuad {
        /// Backing GPU texture lookup key.
        texture: SceneTextureKey,
        /// Quad pose, SDF corner radius, UV crop, opacity, and pixel-format flags.
        quad: SceneQuad,
    },
    /// In-compositor Rune SSD chrome rendered into a pooled per-window offscreen texture and
    /// composited with full [`WindowPose`] transforms in the same `CommandEncoder`.
    SsdOverlay(SsdDrawItem<'a>),
    /// Physical-pixel-aligned textured quad rendered directly in framebuffer coordinates
    /// (`[x, y, width, height]` inside `[0..output_width, 0..output_height]`), bypassing
    /// `frame.output_transform` and `frame.output_scale`.
    ///
    /// Used to composite cached per-panel frosted-glass backdrop textures from
    /// [`BackdropBlurPipeline`] 1:1 with framebuffer texel centers inside the single
    /// [`SceneCompositor`] render pass across all 8 [`OutputTransform`] orientations and
    /// fractional scales.
    PhysicalTexturedQuad {
        /// Backing GPU texture lookup key (typically [`SceneTextureKey::CachedBackdrop`]).
        texture: SceneTextureKey,
        /// Destination rectangle `[x, y, width, height]` in physical framebuffer pixels.
        phys_rect: [u32; 4],
    },
}

/// Complete back-to-front scene description for one compositor render pass.
#[derive(Debug, Clone, Copy)]
pub struct SceneFrame<'a> {
    /// Physical output render target width in pixels.
    pub output_width: u32,
    /// Physical output render target height in pixels.
    pub output_height: u32,
    /// Output logical dimensions `[width, height]` after output transform (e.g. `[1280.0, 720.0]`
    /// for a `1920×1080` target at `1.5×` scale). When either component is `<= 0.0` or non-finite,
    /// derived automatically from `(output_width, output_height)`, `output_scale`, and
    /// `output_transform`.
    pub logical_size: [f32; 2],
    /// Fractional or integer output scale factor (`scale_120 / 120.0`, e.g. `1.0`, `1.25`, `1.5`,
    /// `2.0`). Clamped to `0.5..=4.0` (defaults to `1.0` when non-positive or non-finite).
    pub output_scale: f32,
    /// Active physical output orientation transform covering all 8 `wl_output::Transform` variants.
    pub output_transform: OutputTransform,
    /// Optional 3×3 row-major RGB color transformation matrix applied as a post-composite
    /// [`ColorMatrixPass`] when hardware CRTC `CTM` is unavailable. `None` or an identity matrix
    /// executes `0` extra passes and `0` extra shader work.
    pub color_matrix: Option<[f32; 9]>,
    /// Output clear color in straight RGBA `[r, g, b, a]` (used when opening the render pass with
    /// [`SceneLoadOp::Clear`]).
    pub clear_color: [f32; 4],
    /// Back-to-front ordered scene items to composite.
    pub items: &'a [SceneItem<'a>],
}

impl Default for SceneFrame<'_> {
    fn default() -> Self {
        Self {
            output_width: 0,
            output_height: 0,
            logical_size: [0.0, 0.0],
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &[],
        }
    }
}

impl<'a> SceneFrame<'a> {
    /// Creates an unscaled, unrotated [`SceneFrame`] with `logical_size = [output_width,
    /// output_height]`, `output_scale = 1.0`, `output_transform = OutputTransform::Normal`, and
    /// `color_matrix = None`.
    #[must_use]
    pub const fn new(
        output_width: u32,
        output_height: u32,
        clear_color: [f32; 4],
        items: &'a [SceneItem<'a>],
    ) -> Self {
        Self {
            output_width,
            output_height,
            logical_size: [output_width as f32, output_height as f32],
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color,
            items,
        }
    }
}

/// Load operation for a [`SceneCompositor::encode_pass`] render pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneLoadOp {
    /// Clear the target view to `frame.clear_color` before drawing `frame.items`.
    Clear,
    /// Preserve existing target contents (e.g. when compositing translucent shell panels on top of
    /// a `WP-B6` backdrop-blurred base pass inside the same `CommandEncoder`).
    Load,
}

/// Borrowed external `wgpu::TextureView` plus a monotonic allocation generation used to key
/// [`SceneCompositor`]'s bind-group cache for [`SceneTextureKey::ExternalView`].
#[derive(Clone, Copy)]
pub struct ExternalTextureRef<'a> {
    /// Borrowed texture view (`wgpu::TextureUsages::TEXTURE_BINDING` required).
    pub view: &'a wgpu::TextureView,
    /// Monotonic generation number; advance whenever `view` references a newly allocated texture.
    pub generation: u64,
}

impl fmt::Debug for ExternalTextureRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalTextureRef")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Borrowed GPU texture caches, panel host, external views, and optional SSD glyph atlas consumed
/// by [`SceneCompositor::encode_scene_pass`].
#[derive(Default)]
pub struct SceneResources<'a> {
    /// Imported client DMA-BUF texture cache.
    pub dmabufs: Option<&'a DmabufImportCache>,
    /// Uploaded `wl_shm` client texture cache.
    pub shm: Option<&'a ShmTextureCache>,
    /// Cached 1×1 single-pixel texture cache.
    pub single_pixel: Option<&'a SinglePixelTextureCache>,
    /// Out-of-process Rune panel host (for [`SceneTextureKey::ShellPanel`]).
    pub panels: Option<&'a MemfdPanelHost>,
    /// Optional caller-provided external views keyed by [`SceneTextureKey::ExternalView`].
    pub external_views: &'a [(u64, ExternalTextureRef<'a>)],
    /// Optional [`BackdropBlurPipeline`] supplying cached per-panel backdrop textures keyed by
    /// [`SceneTextureKey::CachedBackdrop`].
    pub backdrop_blur: Option<&'a BackdropBlurPipeline>,
    /// Shared CPU-rasterized `R8` Rune glyph/icon atlas for [`SceneItem::SsdOverlay`] items.
    pub ssd_atlas: Option<&'a mut Atlas>,
}

impl fmt::Debug for SceneResources<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneResources")
            .field("has_dmabufs", &self.dmabufs.is_some())
            .field("has_shm", &self.shm.is_some())
            .field("has_single_pixel", &self.single_pixel.is_some())
            .field("has_panels", &self.panels.is_some())
            .field("external_view_count", &self.external_views.len())
            .field("has_backdrop_blur", &self.backdrop_blur.is_some())
            .field("has_ssd_atlas", &self.ssd_atlas.is_some())
            .finish()
    }
}

/// Per-frame and cache diagnostics for [`SceneCompositor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SceneCompositorStats {
    /// Number of quads drawn in the current/last frame.
    pub draws_last_frame: usize,
    /// Number of [`SceneCompositor`] main scene render passes encoded in the current/last frame
    /// (`1` on the single-pass fast path).
    pub render_passes_last_frame: usize,
    /// Number of new texture `wgpu::BindGroup`s allocated in the current/last frame (`0` in steady
    /// state).
    pub bind_groups_created_last_frame: usize,
    /// Number of uniform slab buffer reallocations in the current/last frame (`0` in steady state).
    pub uniform_slab_grows_last_frame: usize,
    /// Number of Rune SSD offscreen passes rasterized in the current/last frame (`0` when SSD
    /// instances and sizes are unchanged).
    pub ssd_renders_last_frame: usize,
    /// Number of post-composite [`ColorMatrixPass`] passes executed in the current/last frame
    /// (`0` whenever `color_matrix` is `None` or identity).
    pub color_matrix_passes_last_frame: usize,
    /// Number of scissor-clipped partial compositing passes executed in the current/last frame
    /// (`0` when full-frame rendering is used).
    pub partial_passes_last_frame: usize,
    /// Total number of scissor rectangles drawn across partial passes in the current/last frame.
    pub scissor_rects_last_frame: usize,
    /// Total number of cached texture bind groups currently resident.
    pub cached_bind_groups: usize,
    /// Current dynamic uniform slab capacity in draw slots.
    pub uniform_slab_capacity: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BindGroupKey {
    SceneTexture(SceneTextureKey),
    SsdSurface(WindowId),
}

struct CachedBindGroupEntry {
    key: BindGroupKey,
    generation: u64,
    bind_group: wgpu::BindGroup,
    last_used_frame: u64,
}

/// Indexed texture bind-group cache enabling O(1) slice indexing during Phase 3 draw encoding
/// with zero `HashMap` lookups inside the render-pass loop.
struct BindGroupCache {
    entries: Vec<CachedBindGroupEntry>,
    index_by_key: HashMap<BindGroupKey, usize>,
}

impl BindGroupCache {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index_by_key: HashMap::new(),
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn get_by_index(&self, idx: usize) -> Option<&wgpu::BindGroup> {
        self.entries.get(idx).map(|entry| &entry.bind_group)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.index_by_key.clear();
    }

    fn remove(&mut self, key: &BindGroupKey) -> bool {
        let Some(idx) = self.index_by_key.remove(key) else {
            return false;
        };
        let _removed = self.entries.swap_remove(idx);
        if let Some(moved) = self.entries.get(idx) {
            self.index_by_key.insert(moved.key, idx);
        }
        true
    }

    fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&BindGroupKey, &CachedBindGroupEntry) -> bool,
    {
        let mut idx = 0_usize;
        while idx < self.entries.len() {
            if keep(&self.entries[idx].key, &self.entries[idx]) {
                idx += 1;
            } else {
                let removed = self.entries.swap_remove(idx);
                self.index_by_key.remove(&removed.key);
                if let Some(moved) = self.entries.get(idx) {
                    self.index_by_key.insert(moved.key, idx);
                }
            }
        }
    }
}

struct SsdSurfaceTarget {
    // Field order is load-bearing: `view` MUST drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    renderer: Renderer,
    width: u32,
    height: u32,
    generation: u64,
    last_content_revision: Option<u64>,
    last_instances_bytes: Vec<u8>,
    needs_render: bool,
    // Per-surface pending dirty row bands per glyph atlas page (`0` = primary page, `1..` = overflow).
    pending_atlas_dirty: Vec<Option<(u32, u32)>>,
    // When true (newly created renderer or after atlas reset), upload all populated CPU atlas rows
    // even if `atlas.dirty` is `None`.
    needs_full_atlas_upload: bool,
}

impl SsdSurfaceTarget {
    fn create_target_texture(
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> (wgpu::TextureView, wgpu::Texture) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-ssd-surface-tex"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (view, texture)
    }

    fn new(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        generation: u64,
    ) -> Result<Self, GpuError> {
        let renderer =
            Renderer::try_new(device, OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        let (view, texture) = Self::create_target_texture(device, width, height);
        Ok(Self {
            view,
            _texture: texture,
            renderer,
            width,
            height,
            generation,
            last_content_revision: None,
            last_instances_bytes: Vec::new(),
            needs_render: true,
            pending_atlas_dirty: Vec::new(),
            needs_full_atlas_upload: true,
        })
    }

    fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32, generation: u64) {
        let (view, texture) = Self::create_target_texture(device, width, height);
        self.view = view;
        self._texture = texture;
        self.width = width;
        self.height = height;
        self.generation = generation;
        self.last_content_revision = None;
        self.needs_render = true;
    }

    fn record_dirty_rows(&mut self, page: usize, rows: (u32, u32)) {
        if self.needs_full_atlas_upload || rows.0 >= rows.1 {
            return;
        }
        if self.pending_atlas_dirty.len() <= page {
            self.pending_atlas_dirty.resize(page + 1, None);
        }
        self.pending_atlas_dirty[page] = union_row_range(self.pending_atlas_dirty[page], rows);
    }

    fn mark_full_atlas_upload(&mut self) {
        self.needs_full_atlas_upload = true;
        self.pending_atlas_dirty.clear();
        self.last_content_revision = None;
        self.needs_render = true;
    }
}

fn union_row_range(existing: Option<(u32, u32)>, incoming: (u32, u32)) -> Option<(u32, u32)> {
    if incoming.0 >= incoming.1 {
        return existing;
    }
    Some(match existing {
        Some((a0, a1)) => (a0.min(incoming.0), a1.max(incoming.1)),
        None => incoming,
    })
}

fn populated_page_rows(data: &[u8], shelf_rows: u32) -> u32 {
    let data_rows = u32::try_from(data.len() / (ATLAS_SIZE as usize)).unwrap_or(ATLAS_SIZE);
    shelf_rows.max(data_rows).min(ATLAS_SIZE)
}

/// Integrated per-window Rune renderers and pooled offscreen textures for [`SceneItem::SsdOverlay`].
///
/// Each window owns an independent [`Renderer`] (matching [`crate::MemfdPanelSurface`]) so multiple
/// dirty SSD overlays can safely encode into a single shared `wgpu::CommandEncoder` without
/// clobbering uniform or instance buffers. Incoming CPU `Atlas` dirty row bands and reset events
/// are fanned out to every tracked surface so no surface misses newly rasterized glyphs.
struct SsdGpuHost {
    surfaces: HashMap<WindowId, SsdSurfaceTarget>,
    next_generation: u64,
    last_atlas_resets: Option<u64>,
    rendered_this_frame: HashSet<WindowId>,
}

impl SsdGpuHost {
    fn new() -> Self {
        Self {
            surfaces: HashMap::new(),
            next_generation: 1,
            last_atlas_resets: None,
            rendered_this_frame: HashSet::new(),
        }
    }

    fn begin_frame(&mut self) {
        self.rendered_this_frame.clear();
    }

    fn reset(&mut self) {
        self.surfaces.clear();
        self.last_atlas_resets = None;
        self.rendered_this_frame.clear();
    }

    fn evict(&mut self, window_id: WindowId) -> bool {
        self.surfaces.remove(&window_id).is_some()
    }

    fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(WindowId) -> bool,
    {
        self.surfaces.retain(|&id, _| predicate(id));
    }

    /// Consumes pending dirty row bands and reset counters from the shared CPU `atlas` and fans
    /// them out to every existing per-window `SsdSurfaceTarget` so each surface's `Renderer`
    /// uploads all newly rasterized glyphs when it next renders.
    fn sync_shared_atlas_dirty(&mut self, atlas: &mut Atlas) {
        let current_resets = atlas.resets();
        let atlas_was_reset = self
            .last_atlas_resets
            .is_some_and(|prev| prev != current_resets);
        self.last_atlas_resets = Some(current_resets);

        if atlas_was_reset {
            for slot in self.surfaces.values_mut() {
                slot.mark_full_atlas_upload();
            }
        }

        if atlas.dirty.is_none() && atlas.pages.iter().all(|page| page.dirty.is_none()) {
            return;
        }

        let page_count = atlas.page_count();
        for page in 0..page_count {
            if let Some((_x0, y0, _x1, y1)) = atlas.take_dirty_rect(page)
                && y0 < y1
            {
                for slot in self.surfaces.values_mut() {
                    slot.record_dirty_rows(page, (y0, y1));
                }
            }
        }
    }

    /// Ensures the offscreen SSD texture for `item` is up to date, encoding a Rune render pass
    /// into `encoder` only when the window's dimensions, instance stream, or glyph atlas reset
    /// state changed. Guards against rendering the same `WindowId` twice in one `CommandEncoder`.
    /// Returns `(generation, did_render)`.
    fn prepare_and_encode(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        item: &SsdDrawItem<'_>,
        output_scale: f32,
        atlas: &mut Atlas,
    ) -> Result<(u64, bool), GpuError> {
        // Guard against duplicate `WindowId` entries in the same `CommandEncoder`: calling
        // `prepare_lists` twice on the same `Renderer` before submit would overwrite its buffers.
        if self.rendered_this_frame.contains(&item.window_id)
            && let Some(slot) = self.surfaces.get(&item.window_id)
        {
            return Ok((slot.generation, false));
        }

        let max_dim = ctx.device().limits().max_texture_dimension_2d.max(1);
        let (width, height) = hidpi_ssd_surface_size(
            item.pose.rect.width,
            item.pose.rect.height,
            output_scale,
            max_dim,
        );

        let slot = match self.surfaces.entry(item.window_id) {
            Entry::Occupied(mut occupied) => {
                let existing = occupied.get_mut();
                if existing.width != width || existing.height != height {
                    let generation = self.next_generation;
                    self.next_generation = self.next_generation.wrapping_add(1).max(1);
                    existing.resize(ctx.device(), width, height, generation);
                }
                occupied.into_mut()
            }
            Entry::Vacant(vacant) => {
                let generation = self.next_generation;
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                let created = SsdSurfaceTarget::new(ctx.device(), width, height, generation)?;
                vacant.insert(created)
            }
        };

        // O(1) revision fast path: skip `bytemuck::cast_slice` + `memcmp` when caller provides a
        // monotonic content revision matching the last rendered revision.
        if !slot.needs_render
            && item.content_revision.is_some()
            && slot.last_content_revision == item.content_revision
        {
            return Ok((slot.generation, false));
        }

        let fallback_raw_bytes: Option<&[u8]> = if item.content_revision.is_none() {
            let raw_bytes: &[u8] = bytemuck::cast_slice(item.instances);
            if !slot.needs_render && slot.last_instances_bytes.as_slice() == raw_bytes {
                return Ok((slot.generation, false));
            }
            Some(raw_bytes)
        } else {
            None
        };

        // Stage ONLY this surface's required glyph atlas uploads onto `atlas` right before
        // `slot.renderer.prepare_lists` consumes them.
        if slot.needs_full_atlas_upload {
            atlas.invalidate();
            let p0_rows = populated_page_rows(&atlas.data, atlas.page_rows(0));
            if p0_rows > 0 {
                atlas.dirty = union_row_range(atlas.dirty, (0, p0_rows));
            }
            for page_idx in 0..atlas.pages.len() {
                let shelf_rows = atlas.page_rows(page_idx + 1);
                let rows = populated_page_rows(&atlas.pages[page_idx].data, shelf_rows);
                if rows > 0 {
                    atlas.pages[page_idx].dirty =
                        union_row_range(atlas.pages[page_idx].dirty, (0, rows));
                }
            }
            slot.pending_atlas_dirty.clear();
            slot.needs_full_atlas_upload = false;
        } else {
            if let Some(dirty_p0) = slot.pending_atlas_dirty.first_mut().and_then(Option::take) {
                atlas.dirty = union_row_range(atlas.dirty, dirty_p0);
            }
            for (page_idx, pending) in slot.pending_atlas_dirty.iter_mut().skip(1).enumerate() {
                if let Some(dirty_rows) = pending.take()
                    && let Some(page) = atlas.pages.get_mut(page_idx)
                {
                    page.dirty = union_row_range(page.dirty, dirty_rows);
                }
            }
            slot.pending_atlas_dirty.clear();
        }

        let _ranges = slot.renderer.prepare_lists(
            ctx.device(),
            ctx.queue(),
            atlas,
            &[item.instances],
            (width, height),
        );
        slot.renderer
            .draw(encoder, &slot.view, [0.0, 0.0, 0.0, 0.0]);

        if let Some(rev) = item.content_revision {
            slot.last_content_revision = Some(rev);
            if !slot.last_instances_bytes.is_empty() {
                slot.last_instances_bytes.clear();
                slot.last_instances_bytes.shrink_to_fit();
            }
        } else if let Some(raw_bytes) = fallback_raw_bytes {
            slot.last_content_revision = None;
            slot.last_instances_bytes.clear();
            slot.last_instances_bytes.extend_from_slice(raw_bytes);
        }
        slot.needs_render = false;
        self.rendered_this_frame.insert(item.window_id);
        Ok((slot.generation, true))
    }

    fn view(&self, window_id: WindowId) -> Option<(&wgpu::TextureView, u64)> {
        self.surfaces
            .get(&window_id)
            .map(|slot| (&slot.view, slot.generation))
    }
}

/// Resolved per-draw command queued for emission inside the single render pass.
struct PreparedDraw {
    slot_index: usize,
    bind_group_index: Option<usize>,
    bounds: Option<PhysicalRect>,
}

/// Owned GPU state rebuilt cleanly on initialization and `GPU_LOST` recovery.
struct GpuState {
    // Field order keeps views/bind groups/pipelines dropped ahead of underlying textures/buffers.
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    clear_pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    uniform_bind_layout: wgpu::BindGroupLayout,
    texture_bind_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_bind_group: wgpu::BindGroup,
    uniform_buffer: wgpu::Buffer,
    uniform_stride: u64,
    uniform_capacity: usize,
    solid_bind_group: wgpu::BindGroup,
    _dummy_view: wgpu::TextureView,
    _dummy_texture: wgpu::Texture,
    cached_bind_groups: BindGroupCache,
}

impl GpuState {
    fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = ctx.device();
        let queue = ctx.queue();

        let min_align = u64::from(device.limits().min_uniform_buffer_offset_alignment.max(1));
        let uniform_stride = align_up(size_of::<QuadUniforms>() as u64, min_align);
        let uniform_capacity = INITIAL_UNIFORM_SLAB_CAPACITY;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-scene-wgsl"),
            source: wgpu::ShaderSource::Wgsl(SCENE_WGSL.into()),
        });

        let uniform_bind_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kylver-scene-uniform-bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(size_of::<QuadUniforms>() as u64),
                    },
                    count: None,
                }],
            });

        let texture_bind_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kylver-scene-texture-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-scene-pipeline-layout"),
            bind_group_layouts: &[Some(&uniform_bind_layout), Some(&texture_bind_layout)],
            immediate_size: 0,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kylver-scene-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let (uniform_buffer, uniform_bind_group) = create_uniform_slab(
            device,
            &uniform_bind_layout,
            uniform_stride,
            uniform_capacity,
        );

        // 1x1 opaque white dummy texture bound for `SceneItem::SolidRect` draws so solid and
        // textured items share one pipeline & bind-group layout.
        let dummy_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-scene-dummy-1x1-white"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[255_u8, 255, 255, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_view = dummy_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let solid_bind_group =
            create_texture_bind_group(device, &texture_bind_layout, &dummy_view, &sampler);

        Ok(Self {
            pipelines: HashMap::new(),
            clear_pipelines: HashMap::new(),
            pipeline_layout,
            shader,
            uniform_bind_layout,
            texture_bind_layout,
            sampler,
            uniform_bind_group,
            uniform_buffer,
            uniform_stride,
            uniform_capacity,
            solid_bind_group,
            _dummy_view: dummy_view,
            _dummy_texture: dummy_texture,
            cached_bind_groups: BindGroupCache::new(),
        })
    }

    fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.contains_key(&format) {
            return;
        }
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-scene-compositor-pipeline"),
            layout: Some(&self.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.insert(format, pipeline);
    }

    /// Lazily creates a `BlendState::REPLACE` variant of the scene pipeline used solely to clear
    /// damaged scissor rectangles to `frame.clear_color` inside a `LoadOp::Load` partial pass
    /// with exact parity to `LoadOp::Clear` (even for transparent clear colors).
    fn ensure_clear_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.clear_pipelines.contains_key(&format) {
            return;
        }
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-scene-compositor-clear-pipeline"),
            layout: Some(&self.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.clear_pipelines.insert(format, pipeline);
    }

    /// Ensures the uniform slab holds at least `required_slots`. Returns `true` if the slab buffer
    /// was reallocated (grown).
    fn ensure_uniform_capacity(&mut self, device: &wgpu::Device, required_slots: usize) -> bool {
        if required_slots <= self.uniform_capacity {
            return false;
        }
        let next_cap = required_slots
            .next_power_of_two()
            .max(INITIAL_UNIFORM_SLAB_CAPACITY);
        let (buffer, bind_group) = create_uniform_slab(
            device,
            &self.uniform_bind_layout,
            self.uniform_stride,
            next_cap,
        );
        self.uniform_buffer = buffer;
        self.uniform_bind_group = bind_group;
        self.uniform_capacity = next_cap;
        true
    }

    /// Ensures a cached `wgpu::BindGroup` exists for `(key, generation)`, returning
    /// `(slot_index, created)` so Phase 3 can index directly into `entries` with zero hashing.
    fn ensure_texture_bind_group(
        &mut self,
        device: &wgpu::Device,
        key: BindGroupKey,
        generation: u64,
        view: &wgpu::TextureView,
        frame_index: u64,
    ) -> (usize, bool) {
        if let Some(&idx) = self.cached_bind_groups.index_by_key.get(&key) {
            let entry = &mut self.cached_bind_groups.entries[idx];
            if entry.generation == generation {
                entry.last_used_frame = frame_index;
                return (idx, false);
            }
            let bind_group =
                create_texture_bind_group(device, &self.texture_bind_layout, view, &self.sampler);
            entry.generation = generation;
            entry.bind_group = bind_group;
            entry.last_used_frame = frame_index;
            return (idx, true);
        }

        let bind_group =
            create_texture_bind_group(device, &self.texture_bind_layout, view, &self.sampler);
        let idx = self.cached_bind_groups.entries.len();
        self.cached_bind_groups.entries.push(CachedBindGroupEntry {
            key,
            generation,
            bind_group,
            last_used_frame: frame_index,
        });
        self.cached_bind_groups.index_by_key.insert(key, idx);
        (idx, true)
    }
}

/// Initial number of dynamic uniform slots pre-allocated by [`ColorMatrixPass`].
const INITIAL_COLOR_MATRIX_SLOTS: usize = 16;

/// Lightweight fullscreen post-composite 3×3 RGB color transformation pass used when hardware DRM
/// CRTC `CTM` is unavailable (Night Light / color-temperature shader fallback).
///
/// Applying the 3×3 matrix as a final post-composite pass guarantees that windows, decorations,
/// shell panels, and frosted-glass blurred backdrops are color-corrected identically to hardware
/// CRTC `CTM`. When `matrix` is identity (checked via [`is_identity_color_matrix`]), [`Self::encode`]
/// executes **zero** render passes.
pub struct ColorMatrixPass {
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    uniform_bgl: wgpu::BindGroupLayout,
    texture_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    uniform_stride: u64,
    uniform_capacity: usize,
    slot_cursor: usize,
}

impl fmt::Debug for ColorMatrixPass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColorMatrixPass")
            .field("pipelines", &self.pipelines.len())
            .field("uniform_capacity", &self.uniform_capacity)
            .field("slot_cursor", &self.slot_cursor)
            .finish()
    }
}

impl ColorMatrixPass {
    /// Creates a new [`ColorMatrixPass`] on `ctx`'s shared Vulkan/`wgpu` device.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = ctx.device();
        let min_align = u64::from(device.limits().min_uniform_buffer_offset_alignment.max(1));
        let uniform_stride = align_up(size_of::<ColorMatrixUniforms>() as u64, min_align);
        let uniform_capacity = INITIAL_COLOR_MATRIX_SLOTS;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-color-matrix-wgsl"),
            source: wgpu::ShaderSource::Wgsl(COLOR_MATRIX_WGSL.into()),
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-color-matrix-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size_of::<ColorMatrixUniforms>() as u64),
                },
                count: None,
            }],
        });

        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-color-matrix-texture-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-color-matrix-pipeline-layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bgl)],
            immediate_size: 0,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kylver-color-matrix-nearest-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let (uniform_buffer, uniform_bind_group) =
            Self::create_uniform_slab(device, &uniform_bgl, uniform_stride, uniform_capacity);

        Ok(Self {
            pipelines: HashMap::new(),
            pipeline_layout,
            shader,
            uniform_bgl,
            texture_bgl,
            sampler,
            uniform_buffer,
            uniform_bind_group,
            uniform_stride,
            uniform_capacity,
            slot_cursor: 0,
        })
    }

    fn create_uniform_slab(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        stride: u64,
        capacity: usize,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let total_bytes = stride.saturating_mul((capacity as u64).max(1));
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-color-matrix-uniform-slab"),
            size: total_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-color-matrix-uniform-bg"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(size_of::<ColorMatrixUniforms>() as u64),
                }),
            }],
        });
        (buffer, bind_group)
    }

    fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.contains_key(&format) {
            return;
        }
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-color-matrix-pipeline"),
            layout: Some(&self.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_color_matrix"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_color_matrix"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.insert(format, pipeline);
    }

    /// Resets the dynamic uniform slot cursor at the start of a new frame.
    pub fn begin_frame(&mut self) {
        self.slot_cursor = 0;
    }

    /// Encodes a fullscreen post-composite 3×3 RGB color-matrix pass from `source_view` into
    /// `target_view`.
    ///
    /// Returns `Ok(false)` and records **zero** GPU passes when `is_identity_color_matrix(matrix)`
    /// is `true`; otherwise records one fullscreen render pass and returns `Ok(true)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`, or
    /// [`GpuError::ShaderCompile`] if dynamic uniform offsets overflow `u32`.
    pub fn encode(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        matrix: [f32; 9],
    ) -> Result<bool, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if is_identity_color_matrix(matrix) {
            return Ok(false);
        }

        let device = ctx.device();
        let queue = ctx.queue();
        self.ensure_pipeline(device, target_format);

        if self.slot_cursor >= self.uniform_capacity {
            let next_cap = self
                .uniform_capacity
                .saturating_mul(2)
                .max(INITIAL_COLOR_MATRIX_SLOTS);
            let (buf, bg) =
                Self::create_uniform_slab(device, &self.uniform_bgl, self.uniform_stride, next_cap);
            self.uniform_buffer = buf;
            self.uniform_bind_group = bg;
            self.uniform_capacity = next_cap;
            self.slot_cursor = 0;
        }

        let slot = self.slot_cursor;
        self.slot_cursor = self.slot_cursor.saturating_add(1);
        let byte_offset = (slot as u64).saturating_mul(self.uniform_stride);
        let dynamic_offset = u32::try_from(byte_offset).map_err(|_| {
            GpuError::ShaderCompile("color matrix uniform buffer offset overflowed u32".to_owned())
        })?;

        let uniforms = ColorMatrixUniforms::from_row_major(matrix);
        queue.write_buffer(
            &self.uniform_buffer,
            byte_offset,
            bytemuck::bytes_of(&uniforms),
        );

        let tex_bg =
            create_texture_bind_group(device, &self.texture_bgl, source_view, &self.sampler);
        let Some(pipeline) = self.pipelines.get(&target_format) else {
            return Err(GpuError::ShaderCompile(format!(
                "color matrix pipeline missing for format {target_format:?}"
            )));
        };

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-color-matrix-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[dynamic_offset]);
        pass.set_bind_group(1, &tex_bg, &[]);
        pass.draw(0..3, 0..1);
        Ok(true)
    }

    /// Rebuilds all GPU resources for [`ColorMatrixPass`] after `GPU_LOST`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        *self = Self::new(ctx)?;
        Ok(())
    }
}

/// Lazily allocated offscreen render target used by [`SceneCompositor`] only when a single-pass
/// [`SceneFrame`] requests a non-identity `color_matrix`.
struct ColorMatrixScratch {
    // Field order is load-bearing: `view` MUST drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl ColorMatrixScratch {
    fn new(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-scene-color-matrix-scratch"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            _texture: texture,
            width,
            height,
            format,
        }
    }

    fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

/// Single-pass `wgpu` scene compositor with pre-allocated dynamic uniform slab, cached texture
/// bind groups, lazy per-format pipeline cache, integrated Rune SSD rendering, and optional
/// post-composite [`ColorMatrixPass`].
pub struct SceneCompositor {
    gpu: GpuState,
    ssd: SsdGpuHost,
    color_matrix_pass: Option<ColorMatrixPass>,
    color_matrix_scratch: Option<ColorMatrixScratch>,
    uniform_staging: Vec<u8>,
    prepared_draws: Vec<PreparedDraw>,
    slot_cursor: usize,
    frame_index: u64,
    stats: SceneCompositorStats,
}

impl fmt::Debug for SceneCompositor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneCompositor")
            .field("pipelines", &self.gpu.pipelines.len())
            .field("uniform_capacity", &self.gpu.uniform_capacity)
            .field("cached_bind_groups", &self.gpu.cached_bind_groups.len())
            .field("ssd_surfaces", &self.ssd.surfaces.len())
            .field("has_color_matrix_pass", &self.color_matrix_pass.is_some())
            .field("frame_index", &self.frame_index)
            .field("stats", &self.stats)
            .finish()
    }
}

impl SceneCompositor {
    /// Creates a new [`SceneCompositor`] on the shared [`VulkanHostContext`] device, pre-allocating
    /// its dynamic uniform slab, shader module, bind-group layouts, sampler, and 1×1 solid-fill
    /// dummy texture.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        let gpu = GpuState::new(ctx)?;
        let initial_cap = gpu.uniform_capacity;
        let initial_stride = gpu.uniform_stride as usize;
        Ok(Self {
            gpu,
            ssd: SsdGpuHost::new(),
            color_matrix_pass: None,
            color_matrix_scratch: None,
            uniform_staging: Vec::with_capacity(initial_cap * initial_stride),
            prepared_draws: Vec::with_capacity(initial_cap),
            slot_cursor: 0,
            frame_index: 0,
            stats: SceneCompositorStats {
                uniform_slab_capacity: initial_cap,
                ..SceneCompositorStats::default()
            },
        })
    }

    /// Returns per-frame and cache diagnostics from the most recent frame.
    #[must_use]
    pub const fn stats(&self) -> SceneCompositorStats {
        self.stats
    }

    /// Resets per-frame uniform slab cursor and frame counters before recording one or more
    /// [`Self::encode_pass`] calls into a single `wgpu::CommandEncoder`.
    ///
    /// Calling [`Self::encode_scene_pass`] calls `begin_frame()` automatically; multi-pass
    /// callers (e.g. base scene → `WP-B6` backdrop blur → overlay scene) should call
    /// `begin_frame()` once at the start of the frame and then call [`Self::encode_pass`] for each
    /// pass so later passes advance the uniform slab offset without clobbering earlier passes in
    /// the same `CommandEncoder`.
    pub fn begin_frame(&mut self) {
        self.frame_index = self.frame_index.wrapping_add(1);
        self.slot_cursor = 0;
        self.ssd.begin_frame();
        if let Some(cm) = self.color_matrix_pass.as_mut() {
            cm.begin_frame();
        }
        self.stats = SceneCompositorStats {
            cached_bind_groups: self.gpu.cached_bind_groups.len(),
            uniform_slab_capacity: self.gpu.uniform_capacity,
            ..SceneCompositorStats::default()
        };
    }

    /// Encodes an optional post-composite 3×3 RGB [`ColorMatrixPass`] from `source_view` onto
    /// `target_view` inside `encoder`, lazily initializing [`ColorMatrixPass`] only when `matrix`
    /// is non-identity.
    ///
    /// Returns `Ok(false)` with **zero** GPU passes and **zero** shader allocations when
    /// `is_identity_color_matrix(matrix)` is `true`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::ShaderCompile`].
    pub fn encode_color_matrix_pass(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        matrix: [f32; 9],
    ) -> Result<bool, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if is_identity_color_matrix(matrix) {
            return Ok(false);
        }
        let pass = match self.color_matrix_pass.as_mut() {
            Some(existing) => existing,
            None => self.color_matrix_pass.insert(ColorMatrixPass::new(ctx)?),
        };
        let encoded = pass.encode(
            ctx,
            encoder,
            source_view,
            target_view,
            target_format,
            matrix,
        )?;
        if encoded {
            self.stats.color_matrix_passes_last_frame =
                self.stats.color_matrix_passes_last_frame.saturating_add(1);
        }
        Ok(encoded)
    }

    /// Encodes a complete single-pass scene (including any dirty [`SceneItem::SsdOverlay`] Rune
    /// passes and optional post-composite [`ColorMatrixPass`] when `frame.color_matrix` is
    /// non-identity) into `encoder`, clearing `target_view` to `frame.clear_color`.
    ///
    /// Does **not** submit `encoder` to the GPU queue so callers can combine dirty
    /// [`MemfdPanelHost`] updates, capture copies, and explicit-sync barriers into **one**
    /// `wgpu::Queue::submit`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()`, [`GpuError::InvalidDimensions`] if
    /// `frame.output_width == 0 || frame.output_height == 0`, or [`GpuError::RendererInit`] if
    /// lazily initializing the Rune SSD renderer fails.
    pub fn encode_scene_pass(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
    ) -> Result<(), GpuError> {
        self.begin_frame();
        self.encode_pass(
            ctx,
            encoder,
            target_view,
            target_format,
            frame,
            resources,
            SceneLoadOp::Clear,
        )
    }

    /// Encodes a scene pass into `encoder` using the requested [`SceneLoadOp`], appending uniforms
    /// starting at the current frame's dynamic-offset cursor so multiple passes in one
    /// `CommandEncoder` (e.g. before and after `WP-B6` backdrop blur) never overwrite each other's
    /// uniforms.
    ///
    /// When `load_op == SceneLoadOp::Clear` and `frame.color_matrix` is `Some(m)` with
    /// `!is_identity_color_matrix(m)`, renders into an internal pooled scratch texture and appends
    /// a post-composite [`ColorMatrixPass`] onto `target_view` in the same `CommandEncoder`.
    /// Multi-pass callers (with backdrop blur between passes) should pass `color_matrix: None` to
    /// intermediate passes and call [`Self::encode_color_matrix_pass`] once at the end of the frame.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()`, [`GpuError::InvalidDimensions`] if
    /// `frame.output_width == 0 || frame.output_height == 0`, or [`GpuError::RendererInit`] if
    /// lazily initializing the Rune SSD renderer fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "encode_pass explicitly takes the host context, shared encoder, target view/format, scene frame, resources, and load op without hidden state"
    )]
    pub fn encode_pass(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
        load_op: SceneLoadOp,
    ) -> Result<(), GpuError> {
        self.encode_pass_with_damage(
            ctx,
            encoder,
            target_view,
            target_format,
            frame,
            resources,
            load_op,
            None,
        )
    }

    /// Encodes a scene pass into `encoder` with optional physical-pixel scissor-clipped partial
    /// compositing (`damage_rects`).
    ///
    /// - When `damage_rects` is `None` (or when `damage_rects` covers the entire output, or when a
    ///   non-identity `frame.color_matrix` post-composite pass is active), falls back transparently
    ///   to full-frame compositing identical to [`Self::encode_pass`].
    /// - When `damage_rects` is `Some(rects)` and strictly smaller than the full framebuffer:
    ///   - Opens the render pass with `wgpu::LoadOp::Load` so untouched swapchain pixels are
    ///     preserved.
    ///   - Sanitizes `rects` into pairwise-disjoint, framebuffer-clamped scissor regions so
    ///     `wgpu::RenderPass::set_scissor_rect` never panics and semi-transparent draws never
    ///     double-blend.
    ///   - Inside each scissor rect, emits a `BlendState::REPLACE` background clear quad when
    ///     `load_op == SceneLoadOp::Clear`, then draws only scene items whose conservative
    ///     physical bounding box intersects that scissor rect.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()`, [`GpuError::InvalidDimensions`] if
    /// `frame.output_width == 0 || frame.output_height == 0`, or [`GpuError::RendererInit`] if
    /// lazily initializing the Rune SSD renderer fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "encode_pass_with_damage extends encode_pass with optional physical damage scissor rects"
    )]
    pub fn encode_pass_with_damage(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
        load_op: SceneLoadOp,
        damage_rects: Option<&[PhysicalRect]>,
    ) -> Result<(), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if frame.output_width == 0 || frame.output_height == 0 {
            return Err(GpuError::InvalidDimensions {
                width: frame.output_width,
                height: frame.output_height,
            });
        }

        let active_ctm = match (load_op, frame.color_matrix) {
            (SceneLoadOp::Clear, Some(matrix)) if !is_identity_color_matrix(matrix) => Some(matrix),
            _ => None,
        };

        if let Some(matrix) = active_ctm {
            let scratch = self.take_or_create_color_scratch(
                ctx.device(),
                frame.output_width,
                frame.output_height,
                target_format,
            );
            let scene_res = self.encode_pass_direct(
                ctx,
                encoder,
                &scratch.view,
                target_format,
                frame,
                resources,
                SceneLoadOp::Clear,
                None,
            );
            let ctm_res = match scene_res {
                Ok(()) => self.encode_color_matrix_pass(
                    ctx,
                    encoder,
                    &scratch.view,
                    target_view,
                    target_format,
                    matrix,
                ),
                Err(err) => Err(err),
            };
            // Always restore the pooled scratch texture before propagating errors.
            self.color_matrix_scratch = Some(scratch);
            let _ = ctm_res?;
            return Ok(());
        }

        self.encode_pass_direct(
            ctx,
            encoder,
            target_view,
            target_format,
            frame,
            resources,
            load_op,
            damage_rects,
        )
    }

    fn take_or_create_color_scratch(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> ColorMatrixScratch {
        if let Some(existing) = self.color_matrix_scratch.take()
            && existing.matches(width, height, format)
        {
            return existing;
        }
        ColorMatrixScratch::new(device, width, height, format)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal direct render-pass encoder mirroring encode_pass_with_damage parameters"
    )]
    fn encode_pass_direct(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
        load_op: SceneLoadOp,
        damage_rects: Option<&[PhysicalRect]>,
    ) -> Result<(), GpuError> {
        let device = ctx.device();
        let queue = ctx.queue();
        let basis = compute_output_ndc_basis(
            frame.output_width,
            frame.output_height,
            frame.logical_size,
            frame.output_scale,
            frame.output_transform,
        );

        let partial_scissors = damage_rects.and_then(|raw| {
            let sanitized = sanitize_scissor_rects(raw, frame.output_width, frame.output_height);
            if sanitized.len() == 1
                && sanitized[0].covers_output(frame.output_width, frame.output_height)
            {
                None
            } else {
                Some(sanitized)
            }
        });

        self.gpu.ensure_pipeline(device, target_format);
        if partial_scissors.as_ref().is_some_and(|s| !s.is_empty()) && load_op == SceneLoadOp::Clear
        {
            self.gpu.ensure_clear_pipeline(device, target_format);
        }

        // Phase 1: Fan out shared CPU atlas dirty rows to per-window SSD surfaces, then rasterize
        // any dirty in-compositor Rune SSD overlays BEFORE opening the main scene render pass
        // (sharing the exact same `CommandEncoder`).
        if let Some(atlas) = resources.ssd_atlas.as_deref_mut() {
            self.ssd.sync_shared_atlas_dirty(atlas);
        }
        for item in frame.items {
            let SceneItem::SsdOverlay(ssd_item) = item else {
                continue;
            };
            if ssd_item.instances.is_empty() || !pose_is_drawable(&ssd_item.pose, None) {
                continue;
            }
            if let Some(atlas) = resources.ssd_atlas.as_deref_mut() {
                let (_gen, rendered) = self.ssd.prepare_and_encode(
                    ctx,
                    encoder,
                    ssd_item,
                    basis.effective_output_scale,
                    atlas,
                )?;
                if rendered {
                    self.stats.ssd_renders_last_frame += 1;
                }
            } else {
                trace!(
                    window = ?ssd_item.window_id,
                    "skipping SsdOverlay item: no ssd_atlas provided in SceneResources"
                );
            }
        }

        // Fast-path: partial compositing with 0 damaged pixels preserves existing framebuffer
        // pixels untouched without issuing any fragment work.
        if let Some(ref scissors) = partial_scissors
            && scissors.is_empty()
        {
            self.stats.partial_passes_last_frame =
                self.stats.partial_passes_last_frame.saturating_add(1);
            self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
            self.stats.uniform_slab_capacity = self.gpu.uniform_capacity;
            return Ok(());
        }

        // Phase 2: Build uniform records & ensure cached texture bind groups (0 per-frame
        // allocations in steady state).
        let stride = self.gpu.uniform_stride as usize;
        self.uniform_staging.clear();
        self.prepared_draws.clear();
        let compute_bounds = partial_scissors.is_some();

        for item in frame.items {
            match item {
                SceneItem::SolidRect {
                    pose,
                    corner_radius_px,
                    color,
                } => {
                    if !pose_is_drawable(pose, None) {
                        continue;
                    }
                    let bounds = if compute_bounds {
                        let Some(b) = compute_pose_physical_bounds(
                            pose,
                            &basis,
                            frame.output_width,
                            frame.output_height,
                        ) else {
                            continue;
                        };
                        Some(b)
                    } else {
                        None
                    };
                    let uniforms = QuadUniforms {
                        ndc_x_axis: basis.ndc_x_axis,
                        ndc_y_axis: basis.ndc_y_axis,
                        ndc_origin: basis.ndc_origin,
                        rect_origin: [pose.rect.x, pose.rect.y],
                        rect_size: [pose.rect.width, pose.rect.height],
                        anchor_px: [
                            pose.rect.width * pose.anchor.x,
                            pose.rect.height * pose.anchor.y,
                        ],
                        scale: pose.scale,
                        rotation: pose.rotation,
                        corner_radius_px: sanitize_radius(*corner_radius_px),
                        opacity: clamp_opacity(pose.opacity),
                        uv_origin: [0.0, 0.0],
                        uv_size: [1.0, 1.0],
                        solid_color: *color,
                        output_scale: basis.effective_output_scale,
                        flags: FLAG_SOLID_COLOR,
                        clip_corner_radius_px: 0.0,
                        _pad0: 0,
                        clip_rect: [0.0; 4],
                    };
                    let slot_index = self.prepared_draws.len();
                    push_aligned_uniform(&mut self.uniform_staging, &uniforms, stride);
                    self.prepared_draws.push(PreparedDraw {
                        slot_index,
                        bind_group_index: None,
                        bounds,
                    });
                }
                SceneItem::TexturedQuad { texture, quad } => {
                    if !pose_is_drawable(&quad.pose, quad.opacity_override) {
                        continue;
                    }
                    let bounds = if compute_bounds {
                        let Some(b) = compute_pose_physical_bounds(
                            &quad.pose,
                            &basis,
                            frame.output_width,
                            frame.output_height,
                        ) else {
                            continue;
                        };
                        Some(b)
                    } else {
                        None
                    };
                    let (clip_flag, clip_rect_local, clip_radius) = match quad.clip_rect {
                        Some(clip) => {
                            if !clip.rect.x.is_finite()
                                || !clip.rect.y.is_finite()
                                || !clip.rect.width.is_finite()
                                || !clip.rect.height.is_finite()
                                || clip.rect.width <= 0.0
                                || clip.rect.height <= 0.0
                            {
                                continue;
                            }
                            (
                                FLAG_CLIP_RECT,
                                [
                                    clip.rect.x - quad.pose.rect.x,
                                    clip.rect.y - quad.pose.rect.y,
                                    clip.rect.width,
                                    clip.rect.height,
                                ],
                                sanitize_radius(clip.corner_radius_px),
                            )
                        }
                        None => (0_u32, [0.0; 4], 0.0),
                    };
                    let Some((view, generation, fmt_flags)) =
                        resolve_scene_texture(*texture, resources)
                    else {
                        trace!(
                            ?texture,
                            "skipping TexturedQuad: texture not found in caches"
                        );
                        continue;
                    };

                    let key = BindGroupKey::SceneTexture(*texture);
                    let (bg_idx, created) = self.gpu.ensure_texture_bind_group(
                        device,
                        key,
                        generation,
                        view,
                        self.frame_index,
                    );
                    if created {
                        self.stats.bind_groups_created_last_frame += 1;
                    }

                    let combined_flags =
                        quad.flags.to_bitmask() | fmt_flags.to_bitmask() | clip_flag;
                    let uniforms = QuadUniforms {
                        ndc_x_axis: basis.ndc_x_axis,
                        ndc_y_axis: basis.ndc_y_axis,
                        ndc_origin: basis.ndc_origin,
                        rect_origin: [quad.pose.rect.x, quad.pose.rect.y],
                        rect_size: [quad.pose.rect.width, quad.pose.rect.height],
                        anchor_px: [
                            quad.pose.rect.width * quad.pose.anchor.x,
                            quad.pose.rect.height * quad.pose.anchor.y,
                        ],
                        scale: quad.pose.scale,
                        rotation: quad.pose.rotation,
                        corner_radius_px: sanitize_radius(quad.corner_radius_px),
                        opacity: quad.effective_opacity(),
                        uv_origin: [quad.uv_rect.x, quad.uv_rect.y],
                        uv_size: [quad.uv_rect.width, quad.uv_rect.height],
                        solid_color: [0.0; 4],
                        output_scale: basis.effective_output_scale,
                        flags: combined_flags,
                        clip_corner_radius_px: clip_radius,
                        _pad0: 0,
                        clip_rect: clip_rect_local,
                    };
                    let slot_index = self.prepared_draws.len();
                    push_aligned_uniform(&mut self.uniform_staging, &uniforms, stride);
                    self.prepared_draws.push(PreparedDraw {
                        slot_index,
                        bind_group_index: Some(bg_idx),
                        bounds,
                    });
                }
                SceneItem::SsdOverlay(ssd_item) => {
                    if ssd_item.instances.is_empty() || !pose_is_drawable(&ssd_item.pose, None) {
                        continue;
                    }
                    let bounds = if compute_bounds {
                        let Some(b) = compute_pose_physical_bounds(
                            &ssd_item.pose,
                            &basis,
                            frame.output_width,
                            frame.output_height,
                        ) else {
                            continue;
                        };
                        Some(b)
                    } else {
                        None
                    };
                    let Some((view, generation)) = self.ssd.view(ssd_item.window_id) else {
                        continue;
                    };
                    let key = BindGroupKey::SsdSurface(ssd_item.window_id);
                    let (bg_idx, created) = self.gpu.ensure_texture_bind_group(
                        device,
                        key,
                        generation,
                        view,
                        self.frame_index,
                    );
                    if created {
                        self.stats.bind_groups_created_last_frame += 1;
                    }
                    let uniforms = QuadUniforms {
                        ndc_x_axis: basis.ndc_x_axis,
                        ndc_y_axis: basis.ndc_y_axis,
                        ndc_origin: basis.ndc_origin,
                        rect_origin: [ssd_item.pose.rect.x, ssd_item.pose.rect.y],
                        rect_size: [ssd_item.pose.rect.width, ssd_item.pose.rect.height],
                        anchor_px: [
                            ssd_item.pose.rect.width * ssd_item.pose.anchor.x,
                            ssd_item.pose.rect.height * ssd_item.pose.anchor.y,
                        ],
                        scale: ssd_item.pose.scale,
                        rotation: ssd_item.pose.rotation,
                        corner_radius_px: 0.0,
                        opacity: clamp_opacity(ssd_item.pose.opacity),
                        uv_origin: [0.0, 0.0],
                        uv_size: [1.0, 1.0],
                        solid_color: [0.0; 4],
                        output_scale: basis.effective_output_scale,
                        flags: 0,
                        clip_corner_radius_px: 0.0,
                        _pad0: 0,
                        clip_rect: [0.0; 4],
                    };
                    let slot_index = self.prepared_draws.len();
                    push_aligned_uniform(&mut self.uniform_staging, &uniforms, stride);
                    self.prepared_draws.push(PreparedDraw {
                        slot_index,
                        bind_group_index: Some(bg_idx),
                        bounds,
                    });
                }
                SceneItem::PhysicalTexturedQuad { texture, phys_rect } => {
                    let [px, py, pw, ph] = *phys_rect;
                    if pw == 0 || ph == 0 {
                        continue;
                    }
                    let bounds = if compute_bounds {
                        let Some(b) = PhysicalRect::new(px, py, pw, ph)
                            .clamp_to(frame.output_width, frame.output_height)
                        else {
                            continue;
                        };
                        Some(b)
                    } else {
                        None
                    };
                    let Some((view, generation, fmt_flags)) =
                        resolve_scene_texture(*texture, resources)
                    else {
                        trace!(
                            ?texture,
                            "skipping PhysicalTexturedQuad: texture not found in caches"
                        );
                        continue;
                    };
                    let key = BindGroupKey::SceneTexture(*texture);
                    let (bg_idx, created) = self.gpu.ensure_texture_bind_group(
                        device,
                        key,
                        generation,
                        view,
                        self.frame_index,
                    );
                    if created {
                        self.stats.bind_groups_created_last_frame += 1;
                    }
                    let phys_dx = 2.0 / (frame.output_width.max(1) as f32);
                    let phys_dy = 2.0 / (frame.output_height.max(1) as f32);
                    let uniforms = QuadUniforms {
                        ndc_x_axis: [phys_dx, 0.0],
                        ndc_y_axis: [0.0, -phys_dy],
                        ndc_origin: [-1.0, 1.0],
                        rect_origin: [px as f32, py as f32],
                        rect_size: [pw as f32, ph as f32],
                        anchor_px: [0.0, 0.0],
                        scale: 1.0,
                        rotation: 0.0,
                        corner_radius_px: 0.0,
                        opacity: 1.0,
                        uv_origin: [0.0, 0.0],
                        uv_size: [1.0, 1.0],
                        solid_color: [0.0; 4],
                        output_scale: 1.0,
                        flags: fmt_flags.to_bitmask(),
                        clip_corner_radius_px: 0.0,
                        _pad0: 0,
                        clip_rect: [0.0; 4],
                    };
                    let slot_index = self.prepared_draws.len();
                    push_aligned_uniform(&mut self.uniform_staging, &uniforms, stride);
                    self.prepared_draws.push(PreparedDraw {
                        slot_index,
                        bind_group_index: Some(bg_idx),
                        bounds,
                    });
                }
            }
        }

        // For partial scissor-clipped `SceneLoadOp::Clear` passes, append one full-output solid
        // clear quad uniform so each scissor rect is cleared with `BlendState::REPLACE` inside a
        // `wgpu::LoadOp::Load` render pass.
        let clear_slot_index = if partial_scissors.is_some() && load_op == SceneLoadOp::Clear {
            let slot_index = self.prepared_draws.len();
            let clear_uniforms = QuadUniforms {
                ndc_x_axis: basis.ndc_x_axis,
                ndc_y_axis: basis.ndc_y_axis,
                ndc_origin: basis.ndc_origin,
                rect_origin: [0.0, 0.0],
                rect_size: basis.effective_logical_size,
                anchor_px: [0.0, 0.0],
                scale: 1.0,
                rotation: 0.0,
                corner_radius_px: 0.0,
                opacity: 1.0,
                uv_origin: [0.0, 0.0],
                uv_size: [1.0, 1.0],
                solid_color: frame.clear_color,
                output_scale: basis.effective_output_scale,
                flags: FLAG_SOLID_COLOR,
                clip_corner_radius_px: 0.0,
                _pad0: 0,
                clip_rect: [0.0; 4],
            };
            push_aligned_uniform(&mut self.uniform_staging, &clear_uniforms, stride);
            Some(slot_index)
        } else {
            None
        };

        let staged_slot_count = self
            .prepared_draws
            .len()
            .saturating_add(usize::from(clear_slot_index.is_some()));
        let mut base_slot = self.slot_cursor;
        if staged_slot_count > 0 {
            let needed = base_slot.saturating_add(staged_slot_count);
            if self.gpu.ensure_uniform_capacity(device, needed) {
                // Reallocating the uniform buffer gives a brand-new `wgpu::Buffer`; earlier passes
                // already bound the previous buffer in the encoder, so start writing at offset 0.
                base_slot = 0;
                self.stats.uniform_slab_grows_last_frame += 1;
            }
            let byte_offset = (base_slot as u64).saturating_mul(self.gpu.uniform_stride);
            queue.write_buffer(&self.gpu.uniform_buffer, byte_offset, &self.uniform_staging);
            self.slot_cursor = base_slot.saturating_add(staged_slot_count);
        }

        // Phase 3: Encode the single render pass into `encoder`.
        // Partial compositing always uses `wgpu::LoadOp::Load` so untouched pixels remain intact.
        let load = if partial_scissors.is_some() {
            wgpu::LoadOp::Load
        } else {
            match load_op {
                SceneLoadOp::Clear => {
                    // `frame.clear_color` is documented as straight RGBA; premultiply RGB by alpha
                    // to match the premultiplied-alpha target and `PREMULTIPLIED_ALPHA_BLENDING`.
                    let a = clamp_opacity(frame.clear_color[3]);
                    wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(frame.clear_color[0] * a),
                        g: f64::from(frame.clear_color[1] * a),
                        b: f64::from(frame.clear_color[2] * a),
                        a: f64::from(a),
                    })
                }
                SceneLoadOp::Load => wgpu::LoadOp::Load,
            }
        };

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-scene-compositor-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        let mut draws_emitted = 0_usize;
        if let Some(ref scissors) = partial_scissors {
            let clear_dyn_offset = match clear_slot_index {
                Some(idx) => {
                    let slot = base_slot.saturating_add(idx);
                    Some(
                        u32::try_from((slot as u64) * self.gpu.uniform_stride).map_err(|_| {
                            GpuError::ShaderCompile(
                                "dynamic uniform buffer offset overflowed u32".to_owned(),
                            )
                        })?,
                    )
                }
                None => None,
            };
            let pipeline = self.gpu.pipelines.get(&target_format);
            let clear_pipeline = self.gpu.clear_pipelines.get(&target_format);

            for scissor in scissors {
                pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);

                if let (Some(cp), Some(clear_off)) = (clear_pipeline, clear_dyn_offset) {
                    pass.set_pipeline(cp);
                    pass.set_bind_group(0, &self.gpu.uniform_bind_group, &[clear_off]);
                    pass.set_bind_group(1, &self.gpu.solid_bind_group, &[]);
                    pass.draw(0..4, 0..1);
                }

                if let Some(p) = pipeline
                    && !self.prepared_draws.is_empty()
                {
                    pass.set_pipeline(p);
                    let mut last_bound_tex: Option<Option<usize>> = None;
                    for draw in &self.prepared_draws {
                        if draw.bounds.is_some_and(|b| !b.intersects(*scissor)) {
                            continue;
                        }
                        let slot = base_slot.saturating_add(draw.slot_index);
                        let dynamic_offset = u32::try_from((slot as u64) * self.gpu.uniform_stride)
                            .map_err(|_| {
                                GpuError::ShaderCompile(
                                    "dynamic uniform buffer offset overflowed u32".to_owned(),
                                )
                            })?;
                        pass.set_bind_group(0, &self.gpu.uniform_bind_group, &[dynamic_offset]);
                        if last_bound_tex != Some(draw.bind_group_index) {
                            let tex_bg = match draw.bind_group_index {
                                Some(idx) => self
                                    .gpu
                                    .cached_bind_groups
                                    .get_by_index(idx)
                                    .unwrap_or(&self.gpu.solid_bind_group),
                                None => &self.gpu.solid_bind_group,
                            };
                            pass.set_bind_group(1, tex_bg, &[]);
                            last_bound_tex = Some(draw.bind_group_index);
                        }
                        pass.draw(0..4, 0..1);
                        draws_emitted = draws_emitted.saturating_add(1);
                    }
                }
            }
            self.stats.partial_passes_last_frame =
                self.stats.partial_passes_last_frame.saturating_add(1);
            self.stats.scissor_rects_last_frame = self
                .stats
                .scissor_rects_last_frame
                .saturating_add(scissors.len());
        } else if let Some(pipeline) = self.gpu.pipelines.get(&target_format)
            && !self.prepared_draws.is_empty()
        {
            pass.set_pipeline(pipeline);
            let mut last_bound_tex: Option<Option<usize>> = None;
            for draw in &self.prepared_draws {
                let slot = base_slot.saturating_add(draw.slot_index);
                let dynamic_offset = u32::try_from((slot as u64) * self.gpu.uniform_stride)
                    .map_err(|_| {
                        GpuError::ShaderCompile(
                            "dynamic uniform buffer offset overflowed u32".to_owned(),
                        )
                    })?;
                pass.set_bind_group(0, &self.gpu.uniform_bind_group, &[dynamic_offset]);
                if last_bound_tex != Some(draw.bind_group_index) {
                    let tex_bg = match draw.bind_group_index {
                        Some(idx) => self
                            .gpu
                            .cached_bind_groups
                            .get_by_index(idx)
                            .unwrap_or(&self.gpu.solid_bind_group),
                        None => &self.gpu.solid_bind_group,
                    };
                    pass.set_bind_group(1, tex_bg, &[]);
                    last_bound_tex = Some(draw.bind_group_index);
                }
                pass.draw(0..4, 0..1);
                draws_emitted = draws_emitted.saturating_add(1);
            }
        }
        drop(pass);

        self.stats.draws_last_frame = self.stats.draws_last_frame.saturating_add(draws_emitted);
        self.stats.render_passes_last_frame = self.stats.render_passes_last_frame.saturating_add(1);
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        self.stats.uniform_slab_capacity = self.gpu.uniform_capacity;
        Ok(())
    }

    /// Evicts a cached texture `wgpu::BindGroup` for `key` (for example when a client destroys a
    /// `wl_buffer` or a panel is unregistered).
    pub fn evict_texture(&mut self, key: SceneTextureKey) -> bool {
        let removed = self
            .gpu
            .cached_bind_groups
            .remove(&BindGroupKey::SceneTexture(key));
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        removed
    }

    /// Evicts all cached [`SceneTextureKey::CachedBackdrop`] bind groups belonging to `output_id`
    /// (for example when a DRM output disconnects or invalidates its [`BackdropBlurPipeline`]).
    pub fn evict_cached_backdrops_for_output(&mut self, output_id: u32) -> usize {
        let before = self.gpu.cached_bind_groups.len();
        self.gpu.cached_bind_groups.retain(|key, _| {
            !matches!(
                key,
                BindGroupKey::SceneTexture(SceneTextureKey::CachedBackdrop(bk))
                    if bk.output_id == output_id
            )
        });
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        before.saturating_sub(self.stats.cached_bind_groups)
    }

    /// Evicts cached SSD offscreen texture and bind group for a closed window `window_id`.
    pub fn evict_ssd_window(&mut self, window_id: WindowId) -> bool {
        let tex_removed = self.ssd.evict(window_id);
        let bg_removed = self
            .gpu
            .cached_bind_groups
            .remove(&BindGroupKey::SsdSurface(window_id));
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        tex_removed || bg_removed
    }

    /// Retains only cached SSD surfaces for live windows satisfying `predicate`.
    pub fn retain_ssd_windows<F>(&mut self, mut predicate: F)
    where
        F: FnMut(WindowId) -> bool,
    {
        self.ssd.retain(&mut predicate);
        self.gpu.cached_bind_groups.retain(|key, _| match *key {
            BindGroupKey::SsdSurface(id) => predicate(id),
            BindGroupKey::SceneTexture(_) => true,
        });
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
    }

    /// Drops all cached texture bind groups (for example when external textures are recreated).
    pub fn invalidate_bind_groups(&mut self) {
        self.gpu.cached_bind_groups.clear();
        self.stats.cached_bind_groups = 0;
    }

    /// Drops cached texture bind groups not referenced within the last `max_age_frames` frames.
    pub fn prune_stale_bind_groups(&mut self, max_age_frames: u64) -> usize {
        let before = self.gpu.cached_bind_groups.len();
        let current = self.frame_index;
        self.gpu
            .cached_bind_groups
            .retain(|_, entry| current.wrapping_sub(entry.last_used_frame) <= max_age_frames);
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        before.saturating_sub(self.stats.cached_bind_groups)
    }

    /// Rebuilds all GPU resources (pipelines, shader module, uniform slab, sampler, dummy texture,
    /// cached bind groups, SSD surfaces, and optional [`ColorMatrixPass`]) against a freshly
    /// recreated [`VulkanHostContext`] after `GPU_LOST`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        let next_gpu = GpuState::new(ctx)?;
        self.gpu = next_gpu;
        self.ssd.reset();
        self.color_matrix_scratch = None;
        if let Some(cm) = self.color_matrix_pass.as_mut() {
            cm.reset_for_gpu_lost(ctx)?;
        }
        self.slot_cursor = 0;
        self.stats = SceneCompositorStats {
            uniform_slab_capacity: self.gpu.uniform_capacity,
            ..SceneCompositorStats::default()
        };
        Ok(())
    }

    /// Convenience offscreen helper that renders `frame` into a temporary `Rgba8Unorm` texture in
    /// **one** `CommandEncoder` / `queue.submit`, reads back tightly packed RGBA8 pixels, and
    /// returns them (`output_width * output_height * 4` bytes).
    ///
    /// Intended for headless `llvmpipe` pixel verification tests and deterministic software
    /// rendering checks.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`],
    /// [`GpuError::RendererInit`], or [`GpuError::Poll`].
    pub fn render_offscreen_rgba(
        &mut self,
        ctx: &VulkanHostContext,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
    ) -> Result<Vec<u8>, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if frame.output_width == 0 || frame.output_height == 0 {
            return Err(GpuError::InvalidDimensions {
                width: frame.output_width,
                height: frame.output_height,
            });
        }

        let target = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-scene-offscreen-target"),
            size: wgpu::Extent3d {
                width: frame.output_width,
                height: frame.output_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-scene-offscreen-encoder"),
            });
        self.encode_scene_pass(
            ctx,
            &mut encoder,
            &view,
            wgpu::TextureFormat::Rgba8Unorm,
            frame,
            resources,
        )?;
        let (staging, padded_row) = encode_readback_copy(
            ctx.device(),
            &mut encoder,
            &target,
            frame.output_width,
            frame.output_height,
        );
        let submission = ctx.queue().submit([encoder.finish()]);
        drop(view);
        drop(target);

        finish_readback(
            ctx,
            &staging,
            submission,
            frame.output_width,
            frame.output_height,
            padded_row,
        )
    }
}

/// Reads back an `Rgba8Unorm` / `Bgra8Unorm` (4 bytes/pixel) `wgpu::Texture` created with
/// `COPY_SRC` into tightly packed bytes (`width * height * 4`).
///
/// # Errors
/// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or [`GpuError::Poll`].
pub fn readback_texture_rgba(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, GpuError> {
    if ctx.gpu_lost() {
        return Err(GpuError::DeviceLost);
    }
    if width == 0 || height == 0 {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scene-readback-encoder"),
        });
    let (staging, padded_row) =
        encode_readback_copy(ctx.device(), &mut encoder, texture, width, height);
    let submission = ctx.queue().submit([encoder.finish()]);
    finish_readback(ctx, &staging, submission, width, height, padded_row)
}

fn encode_readback_copy(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> (wgpu::Buffer, u32) {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let unpadded_row = width.saturating_mul(4);
    let padded_row = unpadded_row.div_ceil(align).saturating_mul(align);
    let buffer_size = u64::from(padded_row).saturating_mul(u64::from(height));

    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kylver-scene-readback-staging"),
        size: buffer_size.max(4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    (staging, padded_row)
}

fn finish_readback(
    ctx: &VulkanHostContext,
    staging: &wgpu::Buffer,
    submission: wgpu::SubmissionIndex,
    width: u32,
    height: u32,
    padded_row: u32,
) -> Result<Vec<u8>, GpuError> {
    let slice = staging.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        })
        .map_err(|err| GpuError::Poll(err.to_string()))?;

    let map_result = rx
        .recv()
        .map_err(|err| GpuError::Poll(format!("staging buffer map channel failed: {err}")))?;
    map_result.map_err(|err| GpuError::Poll(format!("staging buffer map failed: {err}")))?;

    let unpadded_row = (width as usize).saturating_mul(4);
    let padded_stride = padded_row as usize;
    let mapped = slice
        .get_mapped_range()
        .map_err(|err| GpuError::Poll(format!("staging buffer map range failed: {err}")))?;
    let mut out = Vec::with_capacity(unpadded_row.saturating_mul(height as usize));
    for row in 0..(height as usize) {
        let start = row.saturating_mul(padded_stride);
        out.extend_from_slice(&mapped[start..start + unpadded_row]);
    }
    drop(mapped);
    staging.unmap();
    Ok(out)
}

fn resolve_scene_texture<'a>(
    key: SceneTextureKey,
    resources: &'a SceneResources<'_>,
) -> Option<(&'a wgpu::TextureView, u64, SceneQuadFlags)> {
    match key {
        SceneTextureKey::ClientBuffer(id) => {
            let tex: &ImportedClientTexture = resources.dmabufs?.get(id)?;
            Some((
                tex.view(),
                tex.generation(),
                SceneQuadFlags::from_client_format(tex.format()),
            ))
        }
        SceneTextureKey::ShmBuffer(id) => {
            let tex: &ImportedClientTexture = resources.shm?.get(id)?;
            Some((
                tex.view(),
                tex.generation(),
                SceneQuadFlags::from_client_format(tex.format()),
            ))
        }
        SceneTextureKey::SinglePixel(rgba) => {
            let tex: &ImportedClientTexture = resources.single_pixel?.get(rgba)?;
            Some((
                tex.view(),
                tex.generation(),
                SceneQuadFlags::from_client_format(tex.format()),
            ))
        }
        SceneTextureKey::ShellPanel(panel_id) => {
            let panel = resources.panels?.panel(panel_id)?;
            let view = panel.texture_view()?;
            Some((view, panel.target_generation(), SceneQuadFlags::default()))
        }
        SceneTextureKey::ExternalView(ext_id) => resources
            .external_views
            .iter()
            .find(|(id, _)| *id == ext_id)
            .map(|(_, ext)| (ext.view, ext.generation, SceneQuadFlags::default())),
        SceneTextureKey::CachedBackdrop(cache_key) => {
            let blur = resources.backdrop_blur?;
            let (view, generation) = blur.cached_backdrop_view(cache_key)?;
            Some((view, generation, SceneQuadFlags::default()))
        }
    }
}

fn create_uniform_slab(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    stride: u64,
    capacity: usize,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let total_bytes = stride.saturating_mul((capacity as u64).max(1));
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("kylver-scene-uniform-slab"),
        size: total_bytes,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kylver-scene-uniform-bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<QuadUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

fn create_texture_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kylver-scene-texture-bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

const fn align_up(value: u64, alignment: u64) -> u64 {
    let rem = value % alignment;
    if rem == 0 {
        value
    } else {
        value + (alignment - rem)
    }
}

fn push_aligned_uniform(dst: &mut Vec<u8>, uniforms: &QuadUniforms, stride: usize) {
    let start = dst.len();
    dst.resize(start + stride, 0);
    let bytes = bytemuck::bytes_of(uniforms);
    dst[start..start + bytes.len()].copy_from_slice(bytes);
}

fn clamp_opacity(opacity: f32) -> f32 {
    if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn sanitize_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.max(0.0)
    } else {
        0.0
    }
}

fn pose_is_drawable(pose: &WindowPose, opacity_override: Option<f32>) -> bool {
    let opacity = opacity_override.unwrap_or(pose.opacity);
    pose.rect.x.is_finite()
        && pose.rect.y.is_finite()
        && pose.rect.width.is_finite()
        && pose.rect.height.is_finite()
        && pose.anchor.x.is_finite()
        && pose.anchor.y.is_finite()
        && pose.scale.is_finite()
        && pose.rotation.is_finite()
        && opacity.is_finite()
        && pose.rect.width > 0.0
        && pose.rect.height > 0.0
        && pose.scale > f32::EPSILON
        && opacity > 0.0
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use kylver_core::{Anchor, Rect, WindowId, WindowPose};
    use kylver_protocol::shm_ring::{
        FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
    };
    use rune::text::ATLAS_SIZE;
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};

    use super::{
        ExternalTextureRef, SceneCompositor, SceneFrame, SceneItem, SceneLoadOp, SceneQuad,
        SceneResources, SceneTextureKey, SsdDrawItem, readback_texture_rgba,
    };
    use crate::client_import::{ClientBufferId, ShmTextureCache};
    use crate::device::VulkanHostContext;
    use crate::format_table::ShmPixelFormat;
    use crate::panel_host::{MemfdPanelHost, PanelId, PanelTargetMode};

    fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    fn create_rgba_texture(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> (wgpu::TextureView, wgpu::Texture) {
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-rgba-tex"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (view, texture)
    }

    #[test]
    fn rotated_anchored_scaled_textured_quad_matches_window_pose_math() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let tex_w = 40_u32;
        let tex_h = 20_u32;
        let mut tex_pixels = Vec::with_capacity((tex_w * tex_h * 4) as usize);
        for _ in 0..(tex_w * tex_h) {
            tex_pixels.extend_from_slice(&[240, 50, 30, 255]);
        }
        let (view, _tex) = create_rgba_texture(&ctx, tex_w, tex_h, &tex_pixels);

        // Pose: 40x20 rect at (80, 60), anchor (0.25, 0.5) => anchor_local = (10, 10),
        // screen anchor origin = (90, 70). Scale = 2.0, rotation = +90 deg clockwise (+Y down):
        // local (0..40, 0..20) relative to (10, 10) is ([-10..30], [-10..10])
        // scaled by 2.0 => ([-20..60], [-20..20])
        // rotated +90 deg CW: x' = -y, y' = +x => x' in [-20..20], y' in [-20..60]
        // screen rect => x in [70..110], y in [50..130]!
        let pose = WindowPose {
            rect: Rect::new(80.0, 60.0, 40.0, 20.0),
            scale: 2.0,
            anchor: Anchor { x: 0.25, y: 0.5 },
            rotation: FRAC_PI_2,
            z_index: 0,
            opacity: 1.0,
            ..WindowPose::default()
        };

        // Cross-check our analytical screen bounds against WindowPose::hit_test_local!
        assert!(pose.hit_test_local(90.0, 115.0).is_some());
        assert!(pose.hit_test_local(105.0, 55.0).is_some());
        assert!(pose.hit_test_local(65.0, 70.0).is_none());
        assert!(pose.hit_test_local(115.0, 70.0).is_none());
        assert!(pose.hit_test_local(90.0, 45.0).is_none());
        assert!(pose.hit_test_local(90.0, 135.0).is_none());

        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: SceneQuad::new(pose),
        }];
        let frame = SceneFrame {
            output_width: 200,
            output_height: 200,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &items,
            ..SceneFrame::default()
        };
        let ext = [(
            1_u64,
            ExternalTextureRef {
                view: &view,
                generation: 1,
            },
        )];
        let mut resources = SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        };

        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render rotated quad");

        // Interior points inside [70..110] x [50..130] must be bright red-orange.
        for &(x, y) in &[(90, 70), (75, 55), (105, 55), (90, 125), (105, 125)] {
            let p = pixel_at(&rgba, 200, x, y);
            assert!(
                p[0] >= 235 && p[1] >= 45 && p[1] <= 55 && p[2] >= 25 && p[2] <= 35 && p[3] == 255,
                "expected lit rotated pixel at ({x}, {y}), got {p:?}"
            );
        }

        // Exterior points outside the rotated/scaled footprint must remain transparent black.
        for &(x, y) in &[
            (65, 70),
            (115, 70),
            (90, 45),
            (90, 135),
            (140, 70),
            (10, 10),
        ] {
            let p = pixel_at(&rgba, 200, x, y);
            assert_eq!(
                p,
                [0, 0, 0, 0],
                "expected transparent background outside rotated quad at ({x}, {y}), got {p:?}"
            );
        }
    }

    #[test]
    fn sdf_corner_clipping_sharp_vs_rounded_with_smooth_aa_and_clamping() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let pose = WindowPose {
            rect: Rect::new(10.0, 10.0, 100.0, 100.0),
            ..WindowPose::default()
        };
        let mut resources = SceneResources::default();

        // 1. Sharp corners (`corner_radius_px = 0.0`): corner pixel (10, 10) must be fully lit.
        let sharp_items = [SceneItem::SolidRect {
            pose: pose.clone(),
            corner_radius_px: 0.0,
            color: [1.0, 1.0, 1.0, 1.0],
        }];
        let sharp_frame = SceneFrame {
            output_width: 120,
            output_height: 120,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &sharp_items,
            ..SceneFrame::default()
        };
        let sharp_rgba = compositor
            .render_offscreen_rgba(&ctx, &sharp_frame, &mut resources)
            .expect("render sharp rect");
        assert_eq!(pixel_at(&sharp_rgba, 120, 10, 10), [255, 255, 255, 255]);
        assert_eq!(pixel_at(&sharp_rgba, 120, 109, 109), [255, 255, 255, 255]);

        // 2. Rounded corners (`corner_radius_px = 24.0`):
        //    - Outer corner (10, 10) clipped to background [0, 0, 0, 0]
        //    - Interior center (60, 60) fully lit [255, 255, 255, 255]
        //    - Diagonal traversal from (10, 10) toward circle center (34, 34) is monotonically
        //      non-decreasing and exhibits an anti-aliased transition pixel (0 < alpha < 255).
        let rounded_items = [SceneItem::SolidRect {
            pose: pose.clone(),
            corner_radius_px: 24.0,
            color: [1.0, 1.0, 1.0, 1.0],
        }];
        let rounded_frame = SceneFrame {
            output_width: 120,
            output_height: 120,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &rounded_items,
            ..SceneFrame::default()
        };
        let rounded_rgba = compositor
            .render_offscreen_rgba(&ctx, &rounded_frame, &mut resources)
            .expect("render rounded rect");

        assert_eq!(
            pixel_at(&rounded_rgba, 120, 10, 10),
            [0, 0, 0, 0],
            "outer top-left corner must be clipped to transparent"
        );
        assert_eq!(
            pixel_at(&rounded_rgba, 120, 109, 10),
            [0, 0, 0, 0],
            "outer top-right corner must be clipped to transparent"
        );
        assert_eq!(
            pixel_at(&rounded_rgba, 120, 60, 60),
            [255, 255, 255, 255],
            "interior center must be fully lit"
        );

        let mut prev_alpha = 0_u8;
        for step in 0..=24_u32 {
            let p = pixel_at(&rounded_rgba, 120, 10 + step, 10 + step);
            assert!(
                p[3] >= prev_alpha,
                "SDF AA alpha must increase monotonically along diagonal at step {step}: prev={prev_alpha}, cur={}",
                p[3]
            );
            prev_alpha = p[3];
        }
        assert_eq!(prev_alpha, 255, "circle center must reach full opacity");

        // Scan the 24x24 top-left corner quadrant for the 1px analytical AA band along the arc
        // (along a single 45-degree diagonal, step size sqrt(2) > 1.0 can hop over a 1px band).
        let mut aa_pixels = 0_usize;
        for y in 10..34_u32 {
            let mut row_prev = 0_u8;
            for x in 10..34_u32 {
                let alpha = pixel_at(&rounded_rgba, 120, x, y)[3];
                assert!(
                    alpha >= row_prev,
                    "SDF AA alpha must increase monotonically across row y={y} at x={x}: prev={row_prev}, cur={alpha}"
                );
                if alpha > 0 && alpha < 255 {
                    aa_pixels += 1;
                }
                row_prev = alpha;
            }
        }
        assert!(
            aa_pixels >= 10,
            "expected smooth intermediate AA band pixels along the rounded corner arc, got {aa_pixels}"
        );

        // 3. Oversized radius (200% roundness, `corner_radius_px = 200.0` > half-size 50.0)
        //    must clamp cleanly to a 50px circle without inverting the SDF.
        let pill_items = [SceneItem::SolidRect {
            pose,
            corner_radius_px: 200.0,
            color: [1.0, 1.0, 1.0, 1.0],
        }];
        let pill_frame = SceneFrame {
            output_width: 120,
            output_height: 120,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &pill_items,
            ..SceneFrame::default()
        };
        let pill_rgba = compositor
            .render_offscreen_rgba(&ctx, &pill_frame, &mut resources)
            .expect("render clamped pill");
        assert_eq!(pixel_at(&pill_rgba, 120, 60, 60), [255, 255, 255, 255]);
        assert_eq!(pixel_at(&pill_rgba, 120, 15, 15), [0, 0, 0, 0]);
    }

    #[test]
    fn force_opaque_and_swap_rb_and_uv_crop_and_straight_alpha_flags_work() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        // 1. XBGR8888 texture with alpha = 0 bytes uploaded through ShmTextureCache must render
        //    fully opaque (alpha = 255) automatically via `ClientFormatInfo::is_opaque`.
        let mut shm = ShmTextureCache::new();
        let xbgr_pixels = [200_u8, 100, 50, 0].repeat(16 * 16);
        let buf_id = ClientBufferId(10);
        let _ = shm
            .upload_full(
                &ctx,
                buf_id,
                16,
                16,
                16 * 4,
                ShmPixelFormat::Xbgr8888,
                &xbgr_pixels,
            )
            .expect("upload xbgr8888");

        // 2. Swap RB texture (R=230, G=40, B=20, A=255) with `swap_rb = true` -> (20, 40, 230, 255).
        let rb_pixels = [230_u8, 40, 20, 255].repeat(16 * 16);
        let (rb_view, _rb_tex) = create_rgba_texture(&ctx, 16, 16, &rb_pixels);

        // 3. 16x16 quadrant texture (8x8 texels per quadrant) for UV crop verification:
        //    TL=(255,0,0,255), TR=(0,255,0,255), BL=(0,0,255,255), BR=(255,255,255,255)
        let mut quad_pixels = Vec::with_capacity(16 * 16 * 4);
        for y in 0..16_u32 {
            for x in 0..16_u32 {
                let px: [u8; 4] = match (x >= 8, y >= 8) {
                    (false, false) => [255, 0, 0, 255],
                    (true, false) => [0, 255, 0, 255],
                    (false, true) => [0, 0, 255, 255],
                    (true, true) => [255, 255, 255, 255],
                };
                quad_pixels.extend_from_slice(&px);
            }
        }
        let (crop_view, _crop_tex) = create_rgba_texture(&ctx, 16, 16, &quad_pixels);

        // 4. Straight-alpha texture [200, 100, 0, 128] over opaque black -> premultiplied [~100, ~50, 0, 255]
        let straight_pixels = [200_u8, 100, 0, 128].repeat(16 * 16);
        let (straight_view, _straight_tex) = create_rgba_texture(&ctx, 16, 16, &straight_pixels);

        let mut crop_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(40.0, 0.0, 16.0, 16.0),
            ..WindowPose::default()
        });
        crop_quad.uv_rect = Rect::new(0.5, 0.0, 0.5, 0.5);

        let mut rb_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(20.0, 0.0, 16.0, 16.0),
            ..WindowPose::default()
        });
        rb_quad.flags.swap_rb = true;

        let mut straight_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(60.0, 0.0, 16.0, 16.0),
            ..WindowPose::default()
        });
        straight_quad.flags.straight_alpha = true;

        let items = [
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ShmBuffer(buf_id),
                quad: SceneQuad::new(WindowPose {
                    rect: Rect::new(0.0, 0.0, 16.0, 16.0),
                    ..WindowPose::default()
                }),
            },
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(1),
                quad: rb_quad,
            },
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(2),
                quad: crop_quad,
            },
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(3),
                quad: straight_quad,
            },
        ];
        let frame = SceneFrame {
            output_width: 80,
            output_height: 20,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
            ..SceneFrame::default()
        };
        let ext = [
            (
                1_u64,
                ExternalTextureRef {
                    view: &rb_view,
                    generation: 1,
                },
            ),
            (
                2_u64,
                ExternalTextureRef {
                    view: &crop_view,
                    generation: 1,
                },
            ),
            (
                3_u64,
                ExternalTextureRef {
                    view: &straight_view,
                    generation: 1,
                },
            ),
        ];
        let mut resources = SceneResources {
            shm: Some(&shm),
            external_views: &ext,
            ..SceneResources::default()
        };

        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render flag tests");

        // XBGR8888 with zero alpha bytes rendered fully opaque
        assert_eq!(pixel_at(&rgba, 80, 8, 8), [200, 100, 50, 255]);

        // Swap RB
        assert_eq!(pixel_at(&rgba, 80, 28, 8), [20, 40, 230, 255]);

        // UV crop top-right green quadrant
        assert_eq!(pixel_at(&rgba, 80, 48, 8), [0, 255, 0, 255]);

        // Straight alpha [200, 100, 0, 128] premultiplied over opaque black
        let sp = pixel_at(&rgba, 80, 68, 8);
        assert!(
            sp[0].abs_diff(100) <= 2 && sp[1].abs_diff(50) <= 2 && sp[2] == 0 && sp[3] == 255,
            "expected premultiplied straight-alpha pixel (~100, ~50, 0, 255), got {sp:?}"
        );
    }

    #[test]
    fn resize_crossfade_blends_overlapping_quads_with_premultiplied_alpha() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let new_pixels = [0_u8, 0, 200, 255].repeat(32 * 32);
        let old_pixels = [200_u8, 0, 0, 255].repeat(32 * 32);
        let (new_view, _new_tex) = create_rgba_texture(&ctx, 32, 32, &new_pixels);
        let (old_view, _old_tex) = create_rgba_texture(&ctx, 32, 32, &old_pixels);

        let pose = WindowPose {
            rect: Rect::new(4.0, 4.0, 32.0, 32.0),
            ..WindowPose::default()
        };
        let mut old_quad = SceneQuad::new(pose.clone());
        old_quad.opacity_override = Some(0.4);

        let items = [
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(1),
                quad: SceneQuad::new(pose),
            },
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(2),
                quad: old_quad,
            },
        ];
        let frame = SceneFrame {
            output_width: 40,
            output_height: 40,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
            ..SceneFrame::default()
        };
        let ext = [
            (
                1_u64,
                ExternalTextureRef {
                    view: &new_view,
                    generation: 1,
                },
            ),
            (
                2_u64,
                ExternalTextureRef {
                    view: &old_view,
                    generation: 1,
                },
            ),
        ];
        let mut resources = SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        };

        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render crossfade");

        // Premultiplied blend: 0.4 * (200, 0, 0, 255) + 0.6 * (0, 0, 200, 255) = (80, 0, 120, 255)
        let blended = pixel_at(&rgba, 40, 20, 20);
        assert!(
            blended[0].abs_diff(80) <= 2
                && blended[1] == 0
                && blended[2].abs_diff(120) <= 2
                && blended[3] == 255,
            "expected crossfaded pixel (~80, 0, ~120, 255), got {blended:?}"
        );
    }

    #[derive(Clone)]
    struct TestPanelModel {
        label: &'static str,
    }

    fn test_panel_view(state: &TestPanelModel, _: &mut Cx<TestPanelModel>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.06,
                g: 0.08,
                b: 0.12,
                a: 1.0,
            })
            .child(el().w_full().h(20.0).fill(Color {
                r: 0.10,
                g: 0.55,
                b: 0.95,
                a: 1.0,
            }))
            .child(
                el().w_full().h(40.0).child(
                    text(state.label)
                        .font(TextStyle::new(22.0, 600.0))
                        .color(Color::WHITE),
                ),
            )
    }

    fn write_panel_to_ring<S: 'static>(
        rt: &mut Runtime<S>,
        writer: &ShmRingWriter,
        slot_idx: usize,
        frame_seq: u32,
    ) -> FrameCommitMeta {
        let instance_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
        let instance_count = writer
            .write_slot_instances(slot_idx, instance_bytes)
            .expect("write instances");
        let atlas_height = u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize))
            .expect("atlas height fits u32");
        let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
            let y1 = y1.min(atlas_height);
            if y0 < y1 {
                let start = (y0 as usize) * (ATLAS_SIZE as usize);
                let end = (y1 as usize) * (ATLAS_SIZE as usize);
                writer
                    .write_slot_atlas_rows(slot_idx, y0, y1, &rt.text.atlas.data[start..end])
                    .expect("write dirty atlas rows");
                (y0, y1)
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };
        FrameCommitMeta {
            slot_idx: u32::try_from(slot_idx).expect("slot fits u32"),
            frame_seq,
            instance_count,
            atlas_dirty_y_start: dirty_y0,
            atlas_dirty_y_end: dirty_y1,
            atlas_width: ATLAS_SIZE,
            atlas_height,
            glass: PanelGlassSpec::default(),
            wants_next_frame: false,
        }
    }

    #[test]
    fn internal_texture_panel_host_composites_in_single_encoder_and_reuses_bind_groups() {
        let panel_w = 240_u32;
        let panel_h = 64_u32;
        let out_w = 300_u32;
        let out_h = 120_u32;

        // CPU-only Rune runtime (`FontSmoothing::Off`, 0 GPU memory).
        let mut rt = Runtime::new(
            TestPanelModel {
                label: "KYLVER STAGE B",
            },
            test_panel_view,
            (panel_w as f32, panel_h as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(4096, ATLAS_SIZE, ATLAS_SIZE).expect("valid ring layout");
        let writer = ShmRingWriter::create("kylver-internal-tex-e2e", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
                .expect("reader");

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        assert_eq!(panel_host.target_mode(), PanelTargetMode::InternalTexture);

        let panel_id = PanelId(11);
        panel_host
            .register_panel(panel_id, "top-bar", panel_w, panel_h)
            .expect("register panel");
        panel_host
            .attach_ring(panel_id, reader)
            .expect("attach ring");
        assert!(
            panel_host
                .panel(panel_id)
                .expect("panel")
                .is_internal_texture()
        );
        assert!(
            panel_host
                .panel(panel_id)
                .expect("panel")
                .texture_view()
                .is_some()
        );

        let mut compositor =
            SceneCompositor::new(panel_host.context()).expect("init SceneCompositor");

        let target = panel_host
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-single-encoder-output"),
                size: wgpu::Extent3d {
                    width: out_w,
                    height: out_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        // --- Frame 1: dirty panel + scene composite in ONE CommandEncoder / ONE queue.submit ---
        let commit_1 = write_panel_to_ring(&mut rt, &writer, 0, 1);
        panel_host
            .queue_commit(panel_id, commit_1)
            .expect("queue commit 1");

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-single-submit-frame-1"),
                });
        let encoded_count = panel_host
            .encode_dirty_panels(&mut encoder)
            .expect("encode dirty panels");
        assert_eq!(encoded_count, 1, "frame 1 must rasterize dirty panel");

        let panel_pose = WindowPose {
            rect: Rect::new(20.0, 24.0, panel_w as f32, panel_h as f32),
            ..WindowPose::default()
        };
        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShellPanel(panel_id),
            quad: SceneQuad::new(panel_pose),
        }];
        let frame = SceneFrame {
            output_width: out_w,
            output_height: out_h,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
            ..SceneFrame::default()
        };
        let mut resources = SceneResources {
            panels: Some(&panel_host),
            ..SceneResources::default()
        };
        compositor
            .encode_scene_pass(
                panel_host.context(),
                &mut encoder,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                &frame,
                &mut resources,
            )
            .expect("encode scene pass 1");
        let _sub = panel_host.context().queue().submit([encoder.finish()]);

        assert_eq!(compositor.stats().draws_last_frame, 1);
        assert_eq!(compositor.stats().bind_groups_created_last_frame, 1);
        assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 0);
        assert_eq!(panel_host.panel(panel_id).expect("panel").render_count(), 1);

        let rgba_1 = readback_texture_rgba(panel_host.context(), &target, out_w, out_h)
            .expect("readback frame 1");

        // Top blue banner of the panel at screen (30, 30) (panel local (10, 6))
        let banner_px = pixel_at(&rgba_1, out_w, 30, 30);
        assert!(
            banner_px[2] > 180 && banner_px[3] == 255,
            "expected bright blue panel banner composited at (30, 30), got {banner_px:?}"
        );
        // White text glyphs inside panel band y = 44..84 (panel local y = 20..60)
        let mut bright_glyph_pixels = 0_usize;
        for y in 44..84 {
            for x in 20..(20 + panel_w) {
                let p = pixel_at(&rgba_1, out_w, x, y);
                if p[0] > 180 && p[1] > 180 && p[2] > 180 && p[3] == 255 {
                    bright_glyph_pixels += 1;
                }
            }
        }
        assert!(
            bright_glyph_pixels > 40,
            "expected visible white Rune text glyphs composited onto scene, got {bright_glyph_pixels}"
        );
        // Outside panel stays opaque black clear color
        assert_eq!(pixel_at(&rgba_1, out_w, 5, 5), [0, 0, 0, 255]);

        // --- Frame 2: unchanged frame_seq -> 0 panel GPU work AND 0 bind-group allocations ---
        panel_host
            .queue_commit(panel_id, commit_1)
            .expect("queue duplicate commit");
        let mut encoder_2 =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-single-submit-frame-2"),
                });
        let encoded_count_2 = panel_host
            .encode_dirty_panels(&mut encoder_2)
            .expect("encode unchanged panel");
        assert_eq!(
            encoded_count_2, 0,
            "unchanged frame_seq must skip all panel GPU work"
        );
        assert_eq!(panel_host.panel(panel_id).expect("panel").render_count(), 1);

        let mut resources_2 = SceneResources {
            panels: Some(&panel_host),
            ..SceneResources::default()
        };
        compositor
            .encode_scene_pass(
                panel_host.context(),
                &mut encoder_2,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                &frame,
                &mut resources_2,
            )
            .expect("encode scene pass 2");
        let _sub2 = panel_host.context().queue().submit([encoder_2.finish()]);

        assert_eq!(
            compositor.stats().bind_groups_created_last_frame,
            0,
            "steady-state frame must create zero new bind groups"
        );
        assert_eq!(
            compositor.stats().uniform_slab_grows_last_frame,
            0,
            "steady-state frame must not reallocate uniform slab"
        );

        let rgba_2 = readback_texture_rgba(panel_host.context(), &target, out_w, out_h)
            .expect("readback frame 2");
        assert_eq!(
            rgba_1, rgba_2,
            "cached panel texture must composite identically on steady-state frame 2"
        );
    }

    #[derive(Clone)]
    struct SsdBannerModel {
        label: &'static str,
        banner: Color,
    }

    fn ssd_banner_view(state: &SsdBannerModel, _: &mut Cx<SsdBannerModel>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.05,
                g: 0.06,
                b: 0.08,
                a: 1.0,
            })
            .child(el().w_full().h(20.0).fill(state.banner))
            .child(
                el().w_full().h(36.0).child(
                    text(state.label)
                        .font(TextStyle::new(22.0, 600.0))
                        .color(Color::WHITE),
                ),
            )
    }

    fn count_white_glyph_pixels(
        rgba: &[u8],
        stride_w: u32,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
    ) -> usize {
        let mut count = 0_usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = pixel_at(rgba, stride_w, x, y);
                if p[0] > 180 && p[1] > 180 && p[2] > 180 && p[3] == 255 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn ssd_overlays_render_multi_window_in_single_encoder_cache_and_recover_gpu_lost() {
        let mut ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let red = Color {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let green = Color {
            r: 0.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        };

        // Build two distinct CPU-only Rune SSD instance streams sharing ONE atlas:
        // Window A: 140x56, bright red banner + "ALPHA"
        // Window B: 110x56, bright green banner + "OMEGA"
        let mut rt = Runtime::new(
            SsdBannerModel {
                label: "ALPHA",
                banner: red,
            },
            ssd_banner_view,
            (140.0, 56.0),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        let instances_a = rt.instances.clone();

        let _ = rt.update_if(|s, tx| {
            s.label = "OMEGA";
            s.banner = green;
            tx.settle();
            true
        });
        rt.set_viewport((110.0, 56.0), 1.0);
        let _ = rt.frame(0.016);
        let instances_b = rt.instances.clone();

        let items = [
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(1),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_a,
                content_revision: None,
            }),
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(2),
                pose: WindowPose {
                    rect: Rect::new(160.0, 10.0, 110.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_b,
                content_revision: None,
            }),
        ];
        let frame = SceneFrame {
            output_width: 280,
            output_height: 80,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
            ..SceneFrame::default()
        };

        // Frame 1: both distinct SSD overlays rasterize in ONE CommandEncoder with zero
        // cross-contamination of colors, viewports, or text glyphs.
        let mut resources = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let rgba_1 = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render multi-window SSD frame 1");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 2);
        assert_eq!(compositor.stats().bind_groups_created_last_frame, 2);

        // Window A banner at (25, 18) must be bright RED (no green bleed from Window B).
        let win_a_px = pixel_at(&rgba_1, 280, 25, 18);
        assert!(
            win_a_px[0] > 200 && win_a_px[1] < 60 && win_a_px[2] < 60 && win_a_px[3] == 255,
            "window A SSD must have distinct bright red banner, got {win_a_px:?}"
        );
        // Window B banner at (175, 18) must be bright GREEN (no red bleed from Window A).
        let win_b_px = pixel_at(&rgba_1, 280, 175, 18);
        assert!(
            win_b_px[1] > 190 && win_b_px[0] < 60 && win_b_px[2] < 80 && win_b_px[3] == 255,
            "window B SSD must have distinct bright green banner, got {win_b_px:?}"
        );
        // Both "ALPHA" (Window A) and "OMEGA" (Window B) glyphs must render cleanly.
        let glyphs_a = count_white_glyph_pixels(&rgba_1, 280, 10, 30, 150, 66);
        let glyphs_b = count_white_glyph_pixels(&rgba_1, 280, 160, 30, 270, 66);
        assert!(
            glyphs_a > 25,
            "expected visible 'ALPHA' glyphs in window A, got {glyphs_a}"
        );
        assert!(
            glyphs_b > 25,
            "expected visible 'OMEGA' glyphs in window B, got {glyphs_b}"
        );

        // Frame 2: unchanged SSD instances -> 0 Rune SSD passes and 0 bind-group allocations.
        let mut resources_2 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let rgba_2 = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources_2)
            .expect("render cached SSD frame 2");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 0);
        assert_eq!(compositor.stats().bind_groups_created_last_frame, 0);
        assert_eq!(rgba_1, rgba_2);

        // Frame 3 & 4: verify incremental atlas dirty fan-out across windows!
        // Rasterize brand-new glyphs "QUARTZ" while ONLY Window A changes on Frame 3;
        // then switch Window B to "QUARTZ" on Frame 4 when `atlas.dirty` is already `None`.
        let _ = rt.update_if(|s, tx| {
            s.label = "QUARTZ";
            s.banner = red;
            tx.settle();
            true
        });
        rt.set_viewport((140.0, 56.0), 1.0);
        let _ = rt.frame(0.032);
        let instances_a_quartz = rt.instances.clone();
        assert!(
            rt.text.atlas.dirty.is_some(),
            "new glyphs 'QUARTZ' must mark shared CPU atlas dirty"
        );

        let items_frame3 = [
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(1),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_a_quartz,
                content_revision: None,
            }),
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(2),
                pose: WindowPose {
                    rect: Rect::new(160.0, 10.0, 110.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_b,
                content_revision: None,
            }),
        ];
        let frame_3 = SceneFrame {
            items: &items_frame3,
            ..frame
        };
        let mut resources_3 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let _rgba_3 = compositor
            .render_offscreen_rgba(&ctx, &frame_3, &mut resources_3)
            .expect("render frame 3 (window A dirty)");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 1);

        // Now build Window B using "QUARTZ" (already in CPU atlas -> atlas.dirty == None!).
        let _ = rt.update_if(|s, tx| {
            s.label = "QUARTZ";
            s.banner = green;
            tx.settle();
            true
        });
        rt.set_viewport((110.0, 56.0), 1.0);
        let _ = rt.frame(0.048);
        let instances_b_quartz = rt.instances.clone();
        assert_eq!(
            rt.text.atlas.dirty, None,
            "reusing already-rasterized 'QUARTZ' glyphs leaves atlas.dirty == None"
        );

        let items_frame4 = [
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(1),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_a_quartz,
                content_revision: None,
            }),
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(2),
                pose: WindowPose {
                    rect: Rect::new(160.0, 10.0, 110.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_b_quartz,
                content_revision: None,
            }),
        ];
        let frame_4 = SceneFrame {
            items: &items_frame4,
            ..frame
        };
        let mut resources_4 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let rgba_4 = compositor
            .render_offscreen_rgba(&ctx, &frame_4, &mut resources_4)
            .expect("render frame 4 (window B picks up fanned-out QUARTZ glyphs)");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
        let glyphs_b_quartz = count_white_glyph_pixels(&rgba_4, 280, 160, 30, 270, 66);
        assert!(
            glyphs_b_quartz > 25,
            "window B must render fanned-out 'QUARTZ' glyphs even when atlas.dirty == None, got {glyphs_b_quartz}"
        );

        // Simulate GPU_LOST and recover cleanly with ZERO manual `atlas.dirty` workaround!
        assert_eq!(
            rt.text.atlas.dirty, None,
            "atlas.dirty must be None before GPU_LOST recovery test"
        );
        ctx.mark_lost();
        assert!(ctx.gpu_lost());
        ctx.recreate().expect("recreate VulkanHostContext");
        compositor
            .reset_for_gpu_lost(&ctx)
            .expect("reset SceneCompositor after GPU_LOST");

        let mut resources_5 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let rgba_5 = compositor
            .render_offscreen_rgba(&ctx, &frame_4, &mut resources_5)
            .expect("render after GPU_LOST recovery with atlas.dirty == None");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 2);
        assert_eq!(
            rgba_4, rgba_5,
            "SSD surfaces (including all glyphs) must recover identically after GPU_LOST without manual atlas.dirty intervention"
        );

        // Duplicate `WindowId` in the same CommandEncoder must only encode one Rune SSD pass.
        let dup_items = [
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(9),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_a,
                content_revision: None,
            }),
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(9),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: &instances_a_quartz,
                content_revision: None,
            }),
        ];
        let dup_frame = SceneFrame {
            items: &dup_items,
            ..frame
        };
        let mut resources_dup = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let _ = compositor
            .render_offscreen_rgba(&ctx, &dup_frame, &mut resources_dup)
            .expect("render duplicate WindowId safely");
        assert_eq!(
            compositor.stats().ssd_renders_last_frame,
            1,
            "duplicate WindowId in one CommandEncoder must not overwrite its Renderer twice"
        );
    }

    #[test]
    fn multi_pass_single_encoder_preserves_distinct_uniform_slots() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let target = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-multipass-target"),
            size: wgpu::Extent3d {
                width: 64,
                height: 32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let base_items = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 32.0, 32.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
        }];
        let overlay_items = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(32.0, 0.0, 32.0, 32.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.0, 0.0, 1.0, 1.0],
        }];

        let base_frame = SceneFrame {
            output_width: 64,
            output_height: 32,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &base_items,
            ..SceneFrame::default()
        };
        let overlay_frame = SceneFrame {
            output_width: 64,
            output_height: 32,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &overlay_items,
            ..SceneFrame::default()
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-multipass-encoder"),
            });
        let mut resources = SceneResources::default();
        compositor.begin_frame();
        compositor
            .encode_pass(
                &ctx,
                &mut encoder,
                &view,
                wgpu::TextureFormat::Rgba8Unorm,
                &base_frame,
                &mut resources,
                SceneLoadOp::Clear,
            )
            .expect("base pass");
        compositor
            .encode_pass(
                &ctx,
                &mut encoder,
                &view,
                wgpu::TextureFormat::Rgba8Unorm,
                &overlay_frame,
                &mut resources,
                SceneLoadOp::Load,
            )
            .expect("overlay pass");
        let _sub = ctx.queue().submit([encoder.finish()]);

        let rgba = readback_texture_rgba(&ctx, &target, 64, 32).expect("readback multipass");
        assert_eq!(
            pixel_at(&rgba, 64, 16, 16),
            [255, 0, 0, 255],
            "left half must retain base pass red"
        );
        assert_eq!(
            pixel_at(&rgba, 64, 48, 16),
            [0, 0, 255, 255],
            "right half must show overlay pass blue"
        );
    }

    #[test]
    fn uniform_slab_grows_once_and_caches_multiple_target_formats() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        // Create 80 solid rects (> initial 64-slot slab) so the slab grows once, then verify
        // steady-state frames perform zero grows.
        let mut items = Vec::with_capacity(80);
        for i in 0..80_u32 {
            let x = (i % 10) as f32 * 4.0;
            let y = (i / 10) as f32 * 4.0;
            items.push(SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(x, y, 4.0, 4.0),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.2, 0.8, 0.4, 1.0],
            });
        }
        let frame = SceneFrame {
            output_width: 40,
            output_height: 32,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
            ..SceneFrame::default()
        };
        let mut resources = SceneResources::default();
        let _ = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render 80 quads frame 1");
        assert_eq!(compositor.stats().draws_last_frame, 80);
        assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 1);
        assert!(compositor.stats().uniform_slab_capacity >= 80);

        // Second 80-quad frame: zero slab reallocations!
        let _ = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render 80 quads frame 2");
        assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 0);

        // Verify lazy pipeline creation for Bgra8Unorm, Rgba8UnormSrgb, Bgra8UnormSrgb targets.
        for format in [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            let target = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-multiformat-target"),
                size: wgpu::Extent3d {
                    width: 16,
                    height: 16,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = target.create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-multiformat-enc"),
                    });
            let single_item = [items[0].clone()];
            let small_frame = SceneFrame {
                output_width: 16,
                output_height: 16,
                clear_color: [0.0, 0.0, 0.0, 1.0],
                items: &single_item,
                ..SceneFrame::default()
            };
            compositor
                .encode_scene_pass(
                    &ctx,
                    &mut encoder,
                    &view,
                    format,
                    &small_frame,
                    &mut resources,
                )
                .expect("encode multi-format pass");
            let _sub = ctx.queue().submit([encoder.finish()]);
        }
    }

    #[test]
    fn scene_quad_flags_from_client_format_matches_table_invariants() {
        for info in crate::format_table::CLIENT_FORMAT_TABLE {
            let flags = super::SceneQuadFlags::from_client_format(*info);
            assert_eq!(flags.force_opaque, info.is_opaque);
            assert_eq!(flags.swap_rb, info.swaps_red_blue());
            assert!(!flags.straight_alpha);
        }
    }

    #[test]
    fn internal_texture_ingest_commit_into_encoder_and_gpu_reset_preserve_mode() {
        let mut rt = Runtime::new(
            TestPanelModel { label: "DIRECT" },
            test_panel_view,
            (120.0, 48.0),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(2048, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
        let writer = ShmRingWriter::create("kylver-direct-ingest", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
                .expect("reader");

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = MemfdPanelHost::new_internal_texture(ctx);
        let panel_id = PanelId(77);
        host.register_panel(panel_id, "direct-panel", 120, 48)
            .expect("register");
        host.attach_ring(panel_id, reader).expect("attach");
        let gen_before = host.panel(panel_id).expect("panel").target_generation();

        let commit = write_panel_to_ring(&mut rt, &writer, 0, 1);
        let mut enc =
            host.context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("direct-ingest-enc"),
                });
        assert!(
            host.ingest_commit_into_encoder(panel_id, &commit, &mut enc)
                .expect("first direct ingest must encode")
        );
        assert!(
            !host
                .ingest_commit_into_encoder(panel_id, &commit, &mut enc)
                .expect("duplicate frame_seq must skip")
        );
        let _sub = host.context().queue().submit([enc.finish()]);

        // GPU reset must preserve PanelTargetMode::InternalTexture and advance target_generation.
        host.context().mark_lost();
        host.handle_gpu_reset().expect("gpu reset");
        assert_eq!(host.target_mode(), PanelTargetMode::InternalTexture);
        let panel_after = host.panel(panel_id).expect("panel after reset");
        assert!(panel_after.is_internal_texture());
        assert!(panel_after.texture_view().is_some());
        assert_eq!(panel_after.texture_format(), rune::render::OFFSCREEN_FORMAT);
        assert!(panel_after.target_generation() > gen_before);
    }

    #[test]
    fn coalesced_queue_commit_preserves_superseded_dirty_atlas_rows() {
        let panel_w = 220_u32;
        let panel_h = 64_u32;

        let mut rt = Runtime::new(
            TestPanelModel {
                label: "COALESCED GLYPHS",
            },
            test_panel_view,
            (panel_w as f32, panel_h as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(4096, ATLAS_SIZE, ATLAS_SIZE).expect("ring layout");
        let writer = ShmRingWriter::create("kylver-coalesced-atlas", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
                .expect("reader");

        // Commit 1 (slot 0): carries newly rasterized dirty R8 glyph rows.
        let commit_1 = write_panel_to_ring(&mut rt, &writer, 0, 1);
        assert!(
            commit_1.atlas_dirty_y_end > commit_1.atlas_dirty_y_start,
            "commit_1 must carry dirty atlas rows"
        );

        // Commit 2 (slot 1): references the exact same glyphs with 0..0 dirty rows!
        let _ = rt.frame(0.016);
        let commit_2 = write_panel_to_ring(&mut rt, &writer, 1, 2);
        assert_eq!(
            (commit_2.atlas_dirty_y_start, commit_2.atlas_dirty_y_end),
            (0, 0),
            "commit_2 must have zero new dirty atlas rows"
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let panel_id = PanelId(55);
        panel_host
            .register_panel(panel_id, "coalesced-panel", panel_w, panel_h)
            .expect("register");
        panel_host
            .attach_ring(panel_id, reader)
            .expect("attach ring");

        // Queue commit_1 and immediately supersede it with commit_2 BEFORE encode_dirty_panels.
        panel_host
            .queue_commit(panel_id, commit_1)
            .expect("queue commit 1");
        panel_host
            .queue_commit(panel_id, commit_2)
            .expect("queue commit 2 superseding commit 1");

        let mut compositor =
            SceneCompositor::new(panel_host.context()).expect("init SceneCompositor");
        let target = panel_host
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-coalesced-out"),
                size: wgpu::Extent3d {
                    width: panel_w,
                    height: panel_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-coalesced-enc"),
                });
        let encoded = panel_host
            .encode_dirty_panels(&mut encoder)
            .expect("encode coalesced commit");
        assert_eq!(
            encoded, 1,
            "coalesced commits must execute 1 GPU panel pass"
        );

        let items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShellPanel(panel_id),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, panel_w as f32, panel_h as f32),
                ..WindowPose::default()
            }),
        }];
        let frame = SceneFrame {
            output_width: panel_w,
            output_height: panel_h,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
            ..SceneFrame::default()
        };
        let mut resources = SceneResources {
            panels: Some(&panel_host),
            ..SceneResources::default()
        };
        compositor
            .encode_scene_pass(
                panel_host.context(),
                &mut encoder,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                &frame,
                &mut resources,
            )
            .expect("encode scene pass");
        let _sub = panel_host.context().queue().submit([encoder.finish()]);

        let rgba = readback_texture_rgba(panel_host.context(), &target, panel_w, panel_h)
            .expect("readback coalesced panel");
        let lit = count_white_glyph_pixels(&rgba, panel_w, 0, 20, panel_w, panel_h);
        assert!(
            lit > 40,
            "glyphs rasterized in superseded commit_1 must survive coalescing into commit_2, got {lit}"
        );
    }

    #[test]
    fn multi_pass_mid_frame_slab_growth_and_premultiplied_clear_color() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        // 1. Verify straight-RGBA `SceneFrame::clear_color` is premultiplied on Clear.
        let clear_frame = SceneFrame {
            output_width: 16,
            output_height: 16,
            clear_color: [1.0, 0.5, 0.0, 0.5],
            items: &[],
            ..SceneFrame::default()
        };
        let mut empty_res = SceneResources::default();
        let cleared = compositor
            .render_offscreen_rgba(&ctx, &clear_frame, &mut empty_res)
            .expect("render premultiplied clear");
        let cp = pixel_at(&cleared, 16, 8, 8);
        assert!(
            cp[0].abs_diff(128) <= 2
                && cp[1].abs_diff(64) <= 2
                && cp[2] == 0
                && cp[3].abs_diff(128) <= 2,
            "straight clear_color [1.0, 0.5, 0.0, 0.5] must clear to premultiplied (~128, ~64, 0, ~128), got {cp:?}"
        );

        // 2. Multi-pass single-encoder mid-frame uniform slab growth:
        //    Pass 1 draws 50 red quads (fits inside initial 64-slot slab).
        //    Pass 2 draws 30 blue quads in the SAME CommandEncoder (50 + 30 = 80 > 64 -> slab
        //    grows mid-encoder!). Both Pass 1 and Pass 2 must render intact.
        let mut pass1_items = Vec::with_capacity(50);
        for i in 0..50_u32 {
            let x = (i % 10) as f32 * 4.0;
            let y = (i / 10) as f32 * 4.0;
            pass1_items.push(SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(x, y, 4.0, 4.0),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [1.0, 0.0, 0.0, 1.0],
            });
        }
        let mut pass2_items = Vec::with_capacity(30);
        for i in 0..30_u32 {
            let x = (i % 10) as f32 * 4.0;
            let y = 20.0 + (i / 10) as f32 * 4.0;
            pass2_items.push(SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(x, y, 4.0, 4.0),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.0, 0.0, 1.0, 1.0],
            });
        }

        let target = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-midframe-grow-target"),
            size: wgpu::Extent3d {
                width: 40,
                height: 32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let pass1_frame = SceneFrame {
            output_width: 40,
            output_height: 32,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &pass1_items,
            ..SceneFrame::default()
        };
        let pass2_frame = SceneFrame {
            output_width: 40,
            output_height: 32,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &pass2_items,
            ..SceneFrame::default()
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-midframe-grow-enc"),
            });
        compositor.begin_frame();
        compositor
            .encode_pass(
                &ctx,
                &mut encoder,
                &view,
                wgpu::TextureFormat::Rgba8Unorm,
                &pass1_frame,
                &mut empty_res,
                SceneLoadOp::Clear,
            )
            .expect("pass 1");
        assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 0);

        compositor
            .encode_pass(
                &ctx,
                &mut encoder,
                &view,
                wgpu::TextureFormat::Rgba8Unorm,
                &pass2_frame,
                &mut empty_res,
                SceneLoadOp::Load,
            )
            .expect("pass 2 triggering mid-frame slab growth");
        assert_eq!(compositor.stats().uniform_slab_grows_last_frame, 1);
        assert_eq!(compositor.stats().draws_last_frame, 80);

        let _sub = ctx.queue().submit([encoder.finish()]);
        let rgba = readback_texture_rgba(&ctx, &target, 40, 32).expect("readback mid-frame grow");

        // Verify Pass 1 red quads (y in 0..20) and Pass 2 blue quads (y in 20..32) both rendered intact.
        for &(x, y) in &[(2, 2), (38, 2), (18, 10), (38, 18)] {
            assert_eq!(
                pixel_at(&rgba, 40, x, y),
                [255, 0, 0, 255],
                "pass 1 red quad at ({x}, {y}) must survive mid-frame slab growth"
            );
        }
        for &(x, y) in &[(2, 22), (38, 22), (18, 26), (38, 30)] {
            assert_eq!(
                pixel_at(&rgba, 40, x, y),
                [0, 0, 255, 255],
                "pass 2 blue quad at ({x}, {y}) must render cleanly after mid-frame slab growth"
            );
        }
    }

    #[test]
    fn ssd_content_revision_skips_rerender_and_rebuilds_on_bump_or_resize() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        #[derive(Clone)]
        struct RevSsd {
            color: rune::Color,
        }
        fn rev_ssd_view(state: &RevSsd, _: &mut rune::Cx<RevSsd>) -> rune::El {
            rune::el().w_full().h_full().fill(state.color)
        }

        let red = rune::Color {
            r: 0.92,
            g: 0.02,
            b: 0.02,
            a: 1.0,
        };
        let blue = rune::Color {
            r: 0.02,
            g: 0.02,
            b: 0.94,
            a: 1.0,
        };
        let mut rt = rune::Runtime::new(
            RevSsd { color: red },
            rev_ssd_view,
            (80.0, 40.0),
            rune::Env::new(true, 1.0),
        );
        rt.set_font_smoothing(rune::FontSmoothing::Off);
        rt.set_transparent(true);
        let _ = rt.frame(0.0);
        let inst_red = rt.instances.clone();

        let _ = rt.update_if(|s, tx| {
            s.color = blue;
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);
        let inst_blue = rt.instances.clone();

        // Frame 1: initial render at revision 1 -> renders red.
        let items_1 = [SceneItem::SsdOverlay(SsdDrawItem {
            window_id: WindowId(77),
            pose: WindowPose {
                rect: Rect::new(4.0, 4.0, 80.0, 40.0),
                ..WindowPose::default()
            },
            instances: &inst_red,
            content_revision: Some(1),
        })];
        let frame_1 = SceneFrame {
            output_width: 96,
            output_height: 64,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items_1,
            ..SceneFrame::default()
        };
        let mut res = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let rgba_1 = compositor
            .render_offscreen_rgba(&ctx, &frame_1, &mut res)
            .expect("frame 1");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
        let px_1 = pixel_at(&rgba_1, 96, 20, 20);
        assert!(px_1[0] > 200 && px_1[2] < 60, "expected red, got {px_1:?}");

        // Frame 2: same revision 1 -> skips SSD re-render even without memcmp.
        let mut res_2 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let _ = compositor
            .render_offscreen_rgba(&ctx, &frame_1, &mut res_2)
            .expect("frame 2");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 0);

        // Frame 3: bump revision to 2 with blue instances -> re-renders blue.
        let items_3 = [SceneItem::SsdOverlay(SsdDrawItem {
            window_id: WindowId(77),
            pose: WindowPose {
                rect: Rect::new(4.0, 4.0, 80.0, 40.0),
                ..WindowPose::default()
            },
            instances: &inst_blue,
            content_revision: Some(2),
        })];
        let frame_3 = SceneFrame {
            items: &items_3,
            ..frame_1
        };
        let mut res_3 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let rgba_3 = compositor
            .render_offscreen_rgba(&ctx, &frame_3, &mut res_3)
            .expect("frame 3");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
        let px_3 = pixel_at(&rgba_3, 96, 20, 20);
        assert!(px_3[2] > 200 && px_3[0] < 60, "expected blue, got {px_3:?}");

        // Frame 4: resize at same revision 2 -> forces rebuild cleanly.
        let items_4 = [SceneItem::SsdOverlay(SsdDrawItem {
            window_id: WindowId(77),
            pose: WindowPose {
                rect: Rect::new(4.0, 4.0, 88.0, 48.0),
                ..WindowPose::default()
            },
            instances: &inst_blue,
            content_revision: Some(2),
        })];
        let frame_4 = SceneFrame {
            items: &items_4,
            ..frame_1
        };
        let mut res_4 = SceneResources {
            ssd_atlas: Some(&mut rt.text.atlas),
            ..SceneResources::default()
        };
        let _ = compositor
            .render_offscreen_rgba(&ctx, &frame_4, &mut res_4)
            .expect("frame 4 resize");
        assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
    }

    #[test]
    fn indexed_bind_group_cache_eviction_and_retention_stay_consistent() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
        let mut single_pixel = crate::SinglePixelTextureCache::new();

        let c1 = [240_u8, 40, 40, 255];
        let c2 = [40_u8, 240, 40, 255];
        let c3 = [40_u8, 40, 240, 255];
        let _ = single_pixel.get_or_create(&ctx, c1).expect("sp c1");
        let _ = single_pixel.get_or_create(&ctx, c2).expect("sp c2");
        let _ = single_pixel.get_or_create(&ctx, c3).expect("sp c3");

        let make_quad = |c: [u8; 4], x: f32| SceneItem::TexturedQuad {
            texture: SceneTextureKey::SinglePixel(c),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(x, 0.0, 16.0, 16.0),
                ..WindowPose::default()
            }),
        };

        let items_all = [
            make_quad(c1, 0.0),
            make_quad(c2, 16.0),
            make_quad(c3, 32.0),
            // Consecutive same-texture draw exercises bind-group deduplication in Phase 3.
            make_quad(c3, 48.0),
        ];
        let frame_all = SceneFrame {
            output_width: 64,
            output_height: 16,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items_all,
            ..SceneFrame::default()
        };
        let mut res = SceneResources {
            single_pixel: Some(&single_pixel),
            ..SceneResources::default()
        };
        let rgba_1 = compositor
            .render_offscreen_rgba(&ctx, &frame_all, &mut res)
            .expect("render 3 textures");
        assert_eq!(compositor.stats().cached_bind_groups, 3);
        assert_eq!(pixel_at(&rgba_1, 64, 4, 8), c1);
        assert_eq!(pixel_at(&rgba_1, 64, 20, 8), c2);
        assert_eq!(pixel_at(&rgba_1, 64, 36, 8), c3);
        assert_eq!(pixel_at(&rgba_1, 64, 52, 8), c3);

        // Evict middle entry (swap-remove moves c3 into index 0/1) and verify remaining entries
        // still map to the exact right textures without corruption.
        assert!(compositor.evict_texture(SceneTextureKey::SinglePixel(c1)));
        assert_eq!(compositor.stats().cached_bind_groups, 2);

        let items_rem = [make_quad(c2, 16.0), make_quad(c3, 32.0)];
        let frame_rem = SceneFrame {
            items: &items_rem,
            ..frame_all
        };
        let rgba_2 = compositor
            .render_offscreen_rgba(&ctx, &frame_rem, &mut res)
            .expect("render after swap-remove");
        assert_eq!(compositor.stats().bind_groups_created_last_frame, 0);
        assert_eq!(pixel_at(&rgba_2, 64, 20, 8), c2);
        assert_eq!(pixel_at(&rgba_2, 64, 36, 8), c3);

        // Advance one frame using only c3, then prune entries older than 0 frames (removes c2).
        let items_c3 = [make_quad(c3, 32.0)];
        let frame_c3 = SceneFrame {
            items: &items_c3,
            ..frame_all
        };
        let _ = compositor
            .render_offscreen_rgba(&ctx, &frame_c3, &mut res)
            .expect("render c3 only");
        let pruned = compositor.prune_stale_bind_groups(0);
        assert_eq!(pruned, 1);
        assert_eq!(compositor.stats().cached_bind_groups, 1);

        let rgba_3 = compositor
            .render_offscreen_rgba(&ctx, &frame_c3, &mut res)
            .expect("render c3 after prune");
        assert_eq!(compositor.stats().bind_groups_created_last_frame, 0);
        assert_eq!(pixel_at(&rgba_3, 64, 36, 8), c3);
    }

    #[test]
    fn output_ndc_basis_maps_all_eight_orientations_and_fractional_scales() {
        use super::compute_output_ndc_basis;
        use crate::direct_scanout::OutputTransform;

        // Converts wgpu NDC `[nx, ny]` back to normalized physical `[px/pw, py/ph]` in `[0, 1]`.
        let ndc_to_phys_norm =
            |ndc: [f32; 2]| -> (f32, f32) { ((ndc[0] + 1.0) * 0.5, (1.0 - ndc[1]) * 0.5) };
        let assert_close = |actual: (f32, f32), expected: (f32, f32), label: &str| {
            assert!(
                (actual.0 - expected.0).abs() < 1e-5 && (actual.1 - expected.1).abs() < 1e-5,
                "{label}: expected {expected:?}, got {actual:?}"
            );
        };

        // Check corner mapping of logical top-left (0, 0), top-right (lw, 0), bottom-left (0, lh)
        // for all 8 Wayland CCW wl_output::Transform orientations at fractional scale 1.5 on a
        // 1920x1080 physical target.
        let cases = &[
            (
                OutputTransform::Normal,
                [1280.0, 720.0],
                (0.0, 0.0),
                (1.0, 0.0),
                (0.0, 1.0),
            ),
            (
                OutputTransform::Rotate90,
                [720.0, 1280.0],
                (0.0, 1.0),
                (0.0, 0.0),
                (1.0, 1.0),
            ),
            (
                OutputTransform::Rotate180,
                [1280.0, 720.0],
                (1.0, 1.0),
                (0.0, 1.0),
                (1.0, 0.0),
            ),
            (
                OutputTransform::Rotate270,
                [720.0, 1280.0],
                (1.0, 0.0),
                (1.0, 1.0),
                (0.0, 0.0),
            ),
            (
                OutputTransform::Flipped,
                [1280.0, 720.0],
                (1.0, 0.0),
                (0.0, 0.0),
                (1.0, 1.0),
            ),
            (
                OutputTransform::Flipped90,
                [720.0, 1280.0],
                (0.0, 0.0),
                (0.0, 1.0),
                (1.0, 0.0),
            ),
            (
                OutputTransform::Flipped180,
                [1280.0, 720.0],
                (0.0, 1.0),
                (1.0, 1.0),
                (0.0, 0.0),
            ),
            (
                OutputTransform::Flipped270,
                [720.0, 1280.0],
                (1.0, 1.0),
                (1.0, 0.0),
                (0.0, 1.0),
            ),
        ];

        for &(transform, logical, exp_tl, exp_tr, exp_bl) in cases {
            let basis = compute_output_ndc_basis(1920, 1080, logical, 1.5, transform);
            assert!((basis.effective_output_scale - 1.5).abs() < 1e-6);
            assert_close(
                ndc_to_phys_norm(basis.project_logical_point(0.0, 0.0)),
                exp_tl,
                &format!("{transform:?} TL"),
            );
            assert_close(
                ndc_to_phys_norm(basis.project_logical_point(logical[0], 0.0)),
                exp_tr,
                &format!("{transform:?} TR"),
            );
            assert_close(
                ndc_to_phys_norm(basis.project_logical_point(0.0, logical[1])),
                exp_bl,
                &format!("{transform:?} BL"),
            );

            // Derived logical_size when [0.0, 0.0] matches explicit logical dimensions.
            let derived = compute_output_ndc_basis(1920, 1080, [0.0, 0.0], 1.5, transform);
            assert_close(
                (
                    derived.effective_logical_size[0],
                    derived.effective_logical_size[1],
                ),
                (logical[0], logical[1]),
                &format!("{transform:?} derived logical size"),
            );
        }

        // Clamping of fractional scales into 0.5..=4.0 and invalid scale fallback to 1.0.
        assert!(
            (compute_output_ndc_basis(1920, 1080, [0.0, 0.0], 0.25, OutputTransform::Normal)
                .effective_output_scale
                - 0.5)
                .abs()
                < 1e-6
        );
        assert!(
            (compute_output_ndc_basis(1920, 1080, [0.0, 0.0], 8.0, OutputTransform::Normal)
                .effective_output_scale
                - 4.0)
                .abs()
                < 1e-6
        );
        assert!(
            (compute_output_ndc_basis(1920, 1080, [0.0, 0.0], f32::NAN, OutputTransform::Normal)
                .effective_output_scale
                - 1.0)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn color_matrix_uniforms_packing_identity_and_hidpi_ssd_surface_size() {
        use std::mem::size_of;

        use super::{
            ColorMatrixUniforms, IDENTITY_COLOR_MATRIX, hidpi_ssd_surface_size,
            is_identity_color_matrix,
        };

        assert_eq!(size_of::<ColorMatrixUniforms>(), 48);
        assert!(is_identity_color_matrix(IDENTITY_COLOR_MATRIX));
        assert!(!is_identity_color_matrix([
            1.0, 0.0, 0.0, 0.0, 0.85, 0.0, 0.0, 0.0, 0.62,
        ]));
        assert!(!is_identity_color_matrix([
            f32::NAN,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ]));

        let packed =
            ColorMatrixUniforms::from_row_major([1.0, 0.1, 0.2, 0.3, 0.8, 0.4, 0.5, 0.6, 0.7]);
        assert_eq!(packed.row0, [1.0, 0.1, 0.2, 0.0]);
        assert_eq!(packed.row1, [0.3, 0.8, 0.4, 0.0]);
        assert_eq!(packed.row2, [0.5, 0.6, 0.7, 0.0]);

        // Non-finite input sanitizes cleanly to exact identity rows.
        let sanitized = ColorMatrixUniforms::from_row_major([
            1.0,
            0.0,
            f32::INFINITY,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ]);
        assert_eq!(sanitized.row0, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(sanitized.row1, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(sanitized.row2, [0.0, 0.0, 1.0, 0.0]);

        // HiDPI SSD surface sizing rounds up via ceil(logical_dim * scale).
        assert_eq!(hidpi_ssd_surface_size(100.0, 35.0, 1.5, 8192), (150, 53));
        assert_eq!(hidpi_ssd_surface_size(101.0, 33.0, 1.25, 8192), (127, 42));
        assert_eq!(
            hidpi_ssd_surface_size(5000.0, 100.0, 2.0, 4096),
            (4096, 200)
        );
        assert_eq!(hidpi_ssd_surface_size(0.0, -5.0, 2.0, 4096), (1, 1));
    }

    #[test]
    fn fractional_scale_1_5x_composites_quads_and_crisp_sdf_corners_at_exact_physical_coords() {
        use crate::direct_scanout::OutputTransform;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        // 1920x1080 physical target at 1.5x fractional scale -> 1280x720 logical space.
        let phys_w = 1920_u32;
        let phys_h = 1080_u32;
        let logical_size = [1280.0_f32, 720.0_f32];
        let scale = 1.5_f32;

        // Logical quad at (100, 80, 200, 120) with 20px logical corner radius (= 30px physical):
        // Physical bounds: x in [150, 450), y in [120, 300).
        let items = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(100.0, 80.0, 200.0, 120.0),
                ..WindowPose::default()
            },
            corner_radius_px: 20.0,
            color: [0.0, 1.0, 0.0, 1.0],
        }];
        let frame = SceneFrame {
            output_width: phys_w,
            output_height: phys_h,
            logical_size,
            output_scale: scale,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &items,
        };
        let mut res = SceneResources::default();
        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut res)
            .expect("render 1920x1080 @ 1.5x");

        assert_eq!(compositor.stats().color_matrix_passes_last_frame, 0);

        // Center of physical rect (300, 210) must be solid green.
        assert_eq!(pixel_at(&rgba, phys_w, 300, 210), [0, 255, 0, 255]);
        // Just inside left/top straight edges away from corner arc: (152, 210), (300, 122).
        assert_eq!(pixel_at(&rgba, phys_w, 152, 210), [0, 255, 0, 255]);
        assert_eq!(pixel_at(&rgba, phys_w, 300, 122), [0, 255, 0, 255]);
        // Just outside left/right/top/bottom edges: (148, 210), (452, 210), (300, 118), (300, 302).
        assert_eq!(pixel_at(&rgba, phys_w, 148, 210), [0, 0, 0, 255]);
        assert_eq!(pixel_at(&rgba, phys_w, 452, 210), [0, 0, 0, 255]);
        assert_eq!(pixel_at(&rgba, phys_w, 300, 118), [0, 0, 0, 255]);
        assert_eq!(pixel_at(&rgba, phys_w, 300, 302), [0, 0, 0, 255]);

        // Rounded corner check: top-left bounding corner (151, 121) is outside the 30px physical
        // corner radius arc (distance from arc center (180, 150) is ~41px > 30px) -> black!
        assert_eq!(pixel_at(&rgba, phys_w, 151, 121), [0, 0, 0, 255]);
        // Arc interior (165, 135): distance from (180, 150) is ~21.2px < 30px -> solid green!
        assert_eq!(pixel_at(&rgba, phys_w, 165, 135), [0, 255, 0, 255]);
    }

    #[test]
    fn output_transforms_rotate_90_180_270_and_flipped_map_top_left_quadrant_to_expected_corners() {
        use crate::direct_scanout::OutputTransform;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        // 96 x 64 physical framebuffer at 1.0x scale.
        // Draw a bright red marker in the top-left logical quadrant `[0..24, 0..16]`.
        let phys_w = 96_u32;
        let phys_h = 64_u32;
        let items = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 24.0, 16.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
        }];

        // Expected physical sample inside the red 24x16 marker (chosen near the long 24px edge so
        // axis-swapped vs unswapped orientations at the same corner are uniquely distinguished)
        // and an opposite corner sample (black) for all 8 Wayland CCW OutputTransform orientations.
        let cases = &[
            // Normal: px in [0, 24], py in [0, 16]
            (OutputTransform::Normal, [96.0, 64.0], (20, 8), (8, 20)),
            // Rotate90 (CCW): px in [0, 16], py in [40, 64]
            (OutputTransform::Rotate90, [64.0, 96.0], (8, 44), (20, 56)),
            // Rotate180: px in [72, 96], py in [48, 64]
            (OutputTransform::Rotate180, [96.0, 64.0], (76, 56), (88, 44)),
            // Rotate270 (CCW): px in [80, 96], py in [0, 24]
            (OutputTransform::Rotate270, [64.0, 96.0], (88, 20), (76, 8)),
            // Flipped: px in [72, 96], py in [0, 16]
            (OutputTransform::Flipped, [96.0, 64.0], (76, 8), (88, 20)),
            // Flipped90 (CCW): px in [0, 16], py in [0, 24]
            (OutputTransform::Flipped90, [64.0, 96.0], (8, 20), (20, 8)),
            // Flipped180: px in [0, 24], py in [48, 64]
            (OutputTransform::Flipped180, [96.0, 64.0], (20, 56), (8, 44)),
            // Flipped270 (CCW): px in [80, 96], py in [40, 64]
            (
                OutputTransform::Flipped270,
                [64.0, 96.0],
                (88, 44),
                (76, 56),
            ),
        ];

        for &(transform, logical_size, red_px, black_px) in cases {
            let frame = SceneFrame {
                output_width: phys_w,
                output_height: phys_h,
                logical_size,
                output_scale: 1.0,
                output_transform: transform,
                color_matrix: None,
                clear_color: [0.0, 0.0, 0.0, 1.0],
                items: &items,
            };
            let mut res = SceneResources::default();
            let rgba = compositor
                .render_offscreen_rgba(&ctx, &frame, &mut res)
                .expect("render transformed orientation");
            assert_eq!(
                pixel_at(&rgba, phys_w, red_px.0, red_px.1),
                [255, 0, 0, 255],
                "{transform:?}: expected red marker at {red_px:?}"
            );
            assert_eq!(
                pixel_at(&rgba, phys_w, black_px.0, black_px.1),
                [0, 0, 0, 255],
                "{transform:?}: expected black background at {black_px:?}"
            );
        }
    }

    #[test]
    fn color_matrix_pass_attenuates_3400k_identically_and_none_or_identity_is_zero_pass_bit_exact()
    {
        use super::IDENTITY_COLOR_MATRIX;
        use crate::direct_scanout::OutputTransform;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let items = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(4.0, 4.0, 24.0, 24.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 1.0, 1.0, 1.0],
        }];

        // 1. Baseline with color_matrix = None: 0 extra passes.
        let base_frame = SceneFrame {
            output_width: 32,
            output_height: 32,
            logical_size: [32.0, 32.0],
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.2, 0.4, 0.8, 1.0],
            items: &items,
        };
        let mut res = SceneResources::default();
        let baseline = compositor
            .render_offscreen_rgba(&ctx, &base_frame, &mut res)
            .expect("render baseline");
        assert_eq!(compositor.stats().color_matrix_passes_last_frame, 0);
        assert_eq!(pixel_at(&baseline, 32, 16, 16), [255, 255, 255, 255]);

        // 2. Identity color_matrix = Some(IDENTITY): 0 extra passes and bit-exact pixels.
        let id_frame = SceneFrame {
            color_matrix: Some(IDENTITY_COLOR_MATRIX),
            ..base_frame
        };
        let identity_out = compositor
            .render_offscreen_rgba(&ctx, &id_frame, &mut res)
            .expect("render identity matrix");
        assert_eq!(compositor.stats().color_matrix_passes_last_frame, 0);
        assert_eq!(
            identity_out, baseline,
            "identity color_matrix must leave pixels bit-exact"
        );

        // 3. Warm Night Light (~3400K Tanner Helland blackbody gains: R=1.0, G≈0.752, B≈0.486).
        let g_gain = 0.752_f32;
        let b_gain = 0.486_f32;
        let warm_3400k = [1.0, 0.0, 0.0, 0.0, g_gain, 0.0, 0.0, 0.0, b_gain];
        let warm_frame = SceneFrame {
            color_matrix: Some(warm_3400k),
            ..base_frame
        };
        let warm_out = compositor
            .render_offscreen_rgba(&ctx, &warm_frame, &mut res)
            .expect("render warm 3400K");
        assert_eq!(compositor.stats().color_matrix_passes_last_frame, 1);

        let white_warm = pixel_at(&warm_out, 32, 16, 16);
        let exp_g = (255.0 * g_gain).round() as i32;
        let exp_b = (255.0 * b_gain).round() as i32;
        assert_eq!(white_warm[0], 255);
        assert!(
            (i32::from(white_warm[1]) - exp_g).abs() <= 1,
            "expected warm green ~{exp_g}, got {}",
            white_warm[1]
        );
        assert!(
            (i32::from(white_warm[2]) - exp_b).abs() <= 1,
            "expected warm blue ~{exp_b}, got {}",
            white_warm[2]
        );
        assert_eq!(white_warm[3], 255);

        // Background clear color (0.2, 0.4, 0.8) must ALSO be color-corrected by the post-composite
        // pass, matching hardware DRM CRTC CTM behavior.
        let bg_warm = pixel_at(&warm_out, 32, 1, 1);
        let exp_bg_b = (0.8 * b_gain * 255.0).round() as i32;
        assert!(
            (i32::from(bg_warm[2]) - exp_bg_b).abs() <= 2,
            "expected warm background blue ~{exp_bg_b}, got {}",
            bg_warm[2]
        );
    }

    #[test]
    fn rounded_clip_rect_clips_corner_subsurface_without_rounding_interior_edges_and_respects_transforms()
     {
        use super::RoundedClipRect;

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        let solid_red = [240_u8, 20, 20, 255].repeat(16 * 16);
        let solid_green = [20_u8, 235, 20, 255].repeat(16 * 16);
        let (red_view, _red_tex) = create_rgba_texture(&ctx, 16, 16, &solid_red);
        let (green_view, _green_tex) = create_rgba_texture(&ctx, 16, 16, &solid_green);

        let window_rect = Rect::new(10.0, 10.0, 100.0, 100.0);
        let window_clip = RoundedClipRect::new(window_rect, 20.0);

        // 1. Top-half subsurface `[10..110, 10..60]` clipped to the rounded window `[10..110, 10..110]`:
        //    - Top-left `(10, 10)` and top-right `(109, 10)` touch the window's rounded corners -> clipped!
        //    - Bottom-left `(10, 59)` and bottom-right `(109, 59)` are in the window interior -> SHARP!
        // 2. Interior green subsurface `[30..90, 30..80]` clipped to the same rounded window:
        //    - All 4 of its corners `(30, 30)`, `(89, 30)`, `(30, 79)`, `(89, 79)` -> SHARP!
        // 3. Degenerate zero-width clip rect must discard cleanly (not draw anything).
        let mut top_half_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(10.0, 10.0, 100.0, 50.0),
            ..WindowPose::default()
        });
        top_half_quad.clip_rect = Some(window_clip);

        let mut interior_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(30.0, 30.0, 60.0, 50.0),
            ..WindowPose::default()
        });
        interior_quad.clip_rect = Some(window_clip);

        let mut degenerate_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(0.0, 0.0, 120.0, 120.0),
            ..WindowPose::default()
        });
        degenerate_quad.clip_rect = Some(RoundedClipRect::new(Rect::new(0.0, 0.0, 0.0, 50.0), 8.0));

        let items = [
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(1),
                quad: top_half_quad,
            },
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(2),
                quad: interior_quad,
            },
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(1),
                quad: degenerate_quad,
            },
        ];
        let ext = [
            (
                1_u64,
                ExternalTextureRef {
                    view: &red_view,
                    generation: 1,
                },
            ),
            (
                2_u64,
                ExternalTextureRef {
                    view: &green_view,
                    generation: 1,
                },
            ),
        ];
        let frame = SceneFrame {
            output_width: 120,
            output_height: 120,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &items,
            ..SceneFrame::default()
        };
        let mut resources = SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        };
        let rgba = compositor
            .render_offscreen_rgba(&ctx, &frame, &mut resources)
            .expect("render clipped subsurfaces");

        // Top corners of top-half subsurface are outside the window's 20px rounded curve.
        assert_eq!(pixel_at(&rgba, 120, 10, 10), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&rgba, 120, 109, 10), [0, 0, 0, 0]);
        // Bottom corners of top-half subsurface are on the straight side edges of the window -> SHARP red!
        assert_eq!(pixel_at(&rgba, 120, 10, 59), [240, 20, 20, 255]);
        assert_eq!(pixel_at(&rgba, 120, 109, 59), [240, 20, 20, 255]);
        // All 4 corners of interior green subsurface remain completely SHARP green!
        for &(x, y) in &[(30, 30), (89, 30), (30, 79), (89, 79)] {
            assert_eq!(
                pixel_at(&rgba, 120, x, y),
                [20, 235, 20, 255],
                "interior subsurface corner ({x}, {y}) must stay sharp"
            );
        }
        // Outside the window remains transparent (degenerate clip drew nothing).
        assert_eq!(pixel_at(&rgba, 120, 2, 2), [0, 0, 0, 0]);

        // 4. Verify RoundedClipRect follows a scaled + 90°-rotated child pose sharing parent pivot:
        //    Parent `[40..120, 40..120]` (80x80) centered at `(80, 80)`, scale = 0.5 -> screen `[60..100, 60..100]`,
        //    rotated 90° CW with radius 20 logical px (= 10 screen px).
        let mut transformed_quad = SceneQuad::new(WindowPose {
            rect: Rect::new(40.0, 40.0, 80.0, 80.0),
            scale: 0.5,
            anchor: Anchor { x: 0.5, y: 0.5 },
            rotation: FRAC_PI_2,
            ..WindowPose::default()
        });
        transformed_quad.clip_rect = Some(RoundedClipRect::new(
            Rect::new(40.0, 40.0, 80.0, 80.0),
            20.0,
        ));
        let tf_items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: transformed_quad,
        }];
        let tf_frame = SceneFrame {
            output_width: 160,
            output_height: 160,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            items: &tf_items,
            ..SceneFrame::default()
        };
        let tf_rgba = compositor
            .render_offscreen_rgba(&ctx, &tf_frame, &mut resources)
            .expect("render transformed clipped subsurface");
        assert_eq!(
            pixel_at(&tf_rgba, 160, 60, 60),
            [0, 0, 0, 0],
            "outer corner of scaled/rotated clipped quad must be discarded"
        );
        assert_eq!(
            pixel_at(&tf_rgba, 160, 80, 80),
            [240, 20, 20, 255],
            "center of scaled/rotated clipped quad must be lit"
        );
    }

    #[test]
    fn pixel_snapped_fractional_scale_quad_renders_crisp_1px_stripes_without_linear_blur() {
        use crate::direct_scanout::OutputTransform;

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

        // 1px alternating black/white vertical stripes (40x20 texels).
        let tex_w = 40_u32;
        let tex_h = 20_u32;
        let mut stripes = Vec::with_capacity((tex_w * tex_h * 4) as usize);
        for _y in 0..tex_h {
            for x in 0..tex_w {
                let v = if x % 2 == 0 { 255_u8 } else { 0_u8 };
                stripes.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (view, _tex) = create_rgba_texture(&ctx, tex_w, tex_h, &stripes);
        let ext = [(
            1_u64,
            ExternalTextureRef {
                view: &view,
                generation: 1,
            },
        )];
        let mut resources = SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        };

        // Output: 160x100 physical at 1.25x fractional scale -> 128x80 logical.
        // 1. Unsnapped logical origin x = 10.0 lands at physical x = 12.5 -> linear sampler
        //    averages adjacent 0 and 255 columns into ~127 grey!
        let unsnapped_items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(10.0, 10.0, tex_w as f32 / 1.25, tex_h as f32 / 1.25),
                ..WindowPose::default()
            }),
        }];
        let unsnapped_frame = SceneFrame {
            output_width: 160,
            output_height: 100,
            logical_size: [128.0, 80.0],
            output_scale: 1.25,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items: &unsnapped_items,
        };
        let unsnapped_rgba = compositor
            .render_offscreen_rgba(&ctx, &unsnapped_frame, &mut resources)
            .expect("render unsnapped");
        let blurry_px = pixel_at(&unsnapped_rgba, 160, 20, 20);
        assert!(
            blurry_px[0] > 60 && blurry_px[0] < 195,
            "control: unsnapped fractional physical origin 12.5 must blur 1px stripes into grey, got {blurry_px:?}"
        );

        // 2. Snapped logical origin `(10.0 * 1.25).round() / 1.25 = 10.4` (`13.0` physical) with
        //    1:1 buffer logical extent `(tex_w / 1.25, tex_h / 1.25)` renders exact 0/255 stripes!
        let snapped_x = (10.0_f32 * 1.25).round() / 1.25;
        let snapped_y = (10.0_f32 * 1.25).round() / 1.25;
        let snapped_items = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(1),
            quad: SceneQuad::new(WindowPose {
                rect: Rect::new(
                    snapped_x,
                    snapped_y,
                    tex_w as f32 / 1.25,
                    tex_h as f32 / 1.25,
                ),
                ..WindowPose::default()
            }),
        }];
        let snapped_frame = SceneFrame {
            items: &snapped_items,
            ..unsnapped_frame
        };
        let snapped_rgba = compositor
            .render_offscreen_rgba(&ctx, &snapped_frame, &mut resources)
            .expect("render snapped");
        for i in 0..tex_w {
            let px = pixel_at(&snapped_rgba, 160, 13 + i, 20);
            let expected = if i % 2 == 0 { 255_u8 } else { 0_u8 };
            assert_eq!(
                px[0], expected,
                "snapped physical column {i} at 1.25x scale must be exact {expected} without blur, got {px:?}"
            );
        }
    }

    #[test]
    fn sanitize_scissor_rects_clamps_merges_overlaps_and_collapses_full_screen() {
        use super::{PhysicalRect, sanitize_scissor_rects};

        // Out-of-bounds and empty rects are dropped cleanly.
        let empty = sanitize_scissor_rects(
            &[
                PhysicalRect::new(0, 0, 0, 10),
                PhysicalRect::new(100, 100, 20, 20),
                PhysicalRect::new(200, 0, 50, 50),
            ],
            100,
            100,
        );
        assert!(empty.is_empty());

        // Overlapping + partially out-of-bounds rects clamp and merge into pairwise-disjoint rects.
        let merged = sanitize_scissor_rects(
            &[
                PhysicalRect::new(10, 10, 30, 30),
                PhysicalRect::new(25, 20, 30, 30),
                PhysicalRect::new(90, 90, 50, 50),
            ],
            100,
            100,
        );
        assert_eq!(merged.len(), 2);
        assert!(merged.contains(&PhysicalRect::new(10, 10, 45, 40)));
        assert!(merged.contains(&PhysicalRect::new(90, 90, 10, 10)));
        assert!(!merged[0].intersects(merged[1]));

        // Full-output coverage collapses to a single full-output rect.
        let full = sanitize_scissor_rects(
            &[
                PhysicalRect::new(0, 0, 60, 100),
                PhysicalRect::new(60, 0, 40, 100),
            ],
            100,
            100,
        );
        assert_eq!(full, vec![PhysicalRect::full(100, 100)]);
    }

    #[test]
    fn partial_scissor_compositing_matches_full_frame_across_buffer_ages_1_and_2() {
        use super::{PhysicalRect, SceneLoadOp};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
        let (w, h) = (160_u32, 120_u32);
        let format = wgpu::TextureFormat::Rgba8Unorm;

        let make_target = |label: &str| {
            let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };

        // 2-buffer swapchain (slot_a, slot_b) + reference full-frame target.
        let (slot_a_tex, slot_a_view) = make_target("partial-slot-a");
        let (slot_b_tex, slot_b_view) = make_target("partial-slot-b");
        let (ref_tex, ref_view) = make_target("partial-ref");

        let render_into = |comp: &mut SceneCompositor,
                           view: &wgpu::TextureView,
                           frame: &SceneFrame<'_>,
                           damage: Option<&[PhysicalRect]>| {
            let mut resources = SceneResources::default();
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("partial-test-encoder"),
                    });
            comp.begin_frame();
            comp.encode_pass_with_damage(
                &ctx,
                &mut encoder,
                view,
                format,
                frame,
                &mut resources,
                SceneLoadOp::Clear,
                damage,
            )
            .expect("encode_pass_with_damage");
            let _ = ctx.queue().submit([encoder.finish()]);
        };

        let clear = [0.12, 0.18, 0.28, 1.0];

        // Frame 1 (slot A, buffer_age = 0 -> full render):
        // Static left window + movable window at (50, 20) + translucent overlay badge.
        let static_win = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(8.0, 10.0, 32.0, 90.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.85, 0.20, 0.20, 1.0],
        };
        let movable_f1 = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(50.0, 20.0, 40.0, 30.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.15, 0.75, 0.30, 1.0],
        };
        let overlay_f1 = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(70.0, 30.0, 40.0, 40.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.20, 0.40, 0.95, 0.5],
        };
        let items_f1 = [static_win.clone(), movable_f1, overlay_f1.clone()];
        let frame1 = SceneFrame::new(w, h, clear, &items_f1);
        render_into(&mut compositor, &slot_a_view, &frame1, None);
        assert_eq!(compositor.stats().partial_passes_last_frame, 0);

        // Frame 2 (slot B, buffer_age = 0 -> full render):
        // Movable window moves from (50, 20, 40, 30) to (64, 24, 40, 30).
        // D2 = old (50,20,40,30) ∪ new (64,24,40,30).
        let movable_f2 = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(64.0, 24.0, 40.0, 30.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.15, 0.75, 0.30, 1.0],
        };
        let items_f2 = [static_win.clone(), movable_f2, overlay_f1.clone()];
        let frame2 = SceneFrame::new(w, h, clear, &items_f2);
        render_into(&mut compositor, &slot_b_view, &frame2, None);
        let d2 = [
            PhysicalRect::new(50, 20, 40, 30),
            PhysicalRect::new(64, 24, 40, 30),
        ];

        // Frame 3 (slot A, buffer_age = 2 -> partial scissor render with D2 ∪ D3):
        // Movable window disappears (restoring background + translucent overlay!) AND a new yellow
        // quad appears at bottom-right (120, 80, 30, 25).
        // D3 = old (64,24,40,30) ∪ new (120,80,30,25).
        let yellow_f3 = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(120.0, 80.0, 30.0, 25.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.95, 0.85, 0.10, 1.0],
        };
        let items_f3 = [static_win.clone(), overlay_f1.clone(), yellow_f3.clone()];
        let frame3 = SceneFrame::new(w, h, clear, &items_f3);
        // Union of D2 and D3 (deliberately passing overlapping rects to verify sanitize merges them
        // so the 50%-alpha overlay is NEVER double-blended!).
        let render_damage_age2 = [
            d2[0],
            d2[1],
            PhysicalRect::new(64, 24, 40, 30),
            PhysicalRect::new(120, 80, 30, 25),
        ];
        render_into(
            &mut compositor,
            &slot_a_view,
            &frame3,
            Some(&render_damage_age2),
        );
        assert_eq!(compositor.stats().partial_passes_last_frame, 1);
        assert_eq!(compositor.stats().scissor_rects_last_frame, 2);
        // Full-frame reference render of Frame 3:
        render_into(&mut compositor, &ref_view, &frame3, None);

        let partial_f3_rgba = readback_texture_rgba(&ctx, &slot_a_tex, w, h).expect("readback f3");
        let ref_f3_rgba = readback_texture_rgba(&ctx, &ref_tex, w, h).expect("readback ref f3");
        assert_eq!(
            partial_f3_rgba, ref_f3_rgba,
            "age-2 partial scissor compositing must match full-frame LoadOp::Clear bit-for-bit"
        );

        // Frame 4 (slot A reused directly, buffer_age = 1 -> partial render with D4 only):
        // Yellow quad changes color to cyan in place at (120, 80, 30, 25).
        let cyan_f4 = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(120.0, 80.0, 30.0, 25.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.10, 0.90, 0.90, 1.0],
        };
        let items_f4 = [static_win.clone(), overlay_f1.clone(), cyan_f4];
        let frame4 = SceneFrame::new(w, h, clear, &items_f4);
        let d4 = [PhysicalRect::new(120, 80, 30, 25)];
        render_into(&mut compositor, &slot_a_view, &frame4, Some(&d4));
        assert_eq!(compositor.stats().partial_passes_last_frame, 1);
        assert_eq!(compositor.stats().scissor_rects_last_frame, 1);
        // Per-draw culling must skip static_win and overlay_f1 outside (120, 80, 30, 25), drawing only cyan_f4!
        assert_eq!(compositor.stats().draws_last_frame, 1);
        render_into(&mut compositor, &ref_view, &frame4, None);

        let partial_f4_rgba = readback_texture_rgba(&ctx, &slot_a_tex, w, h).expect("readback f4");
        let ref_f4_rgba = readback_texture_rgba(&ctx, &ref_tex, w, h).expect("readback ref f4");
        assert_eq!(
            partial_f4_rgba, ref_f4_rgba,
            "age-1 partial scissor compositing must match full-frame LoadOp::Clear bit-for-bit"
        );

        // Frame 5 (empty damage slice -> 0 draws, preserves existing pixels bit-for-bit).
        render_into(&mut compositor, &slot_a_view, &frame4, Some(&[]));
        assert_eq!(compositor.stats().partial_passes_last_frame, 1);
        assert_eq!(compositor.stats().draws_last_frame, 0);
        let unchanged_rgba = readback_texture_rgba(&ctx, &slot_a_tex, w, h).expect("readback f5");
        assert_eq!(unchanged_rgba, ref_f4_rgba);

        // Transparent clear_color [0, 0, 0, 0] must also clear restored regions bit-for-bit via
        // BlendState::REPLACE (never blending over stale opaque pixels!).
        let clear_transparent = [0.0, 0.0, 0.0, 0.0];
        let items_trans_1 = [SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(20.0, 20.0, 40.0, 40.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 0.0, 0.0, 1.0],
        }];
        let frame_t1 = SceneFrame::new(w, h, clear_transparent, &items_trans_1);
        render_into(&mut compositor, &slot_b_view, &frame_t1, None);
        let frame_t2 = SceneFrame::new(w, h, clear_transparent, &[]);
        render_into(
            &mut compositor,
            &slot_b_view,
            &frame_t2,
            Some(&[PhysicalRect::new(20, 20, 40, 40)]),
        );
        render_into(&mut compositor, &ref_view, &frame_t2, None);
        let trans_partial = readback_texture_rgba(&ctx, &slot_b_tex, w, h).expect("readback t2");
        let trans_ref = readback_texture_rgba(&ctx, &ref_tex, w, h).expect("readback ref t2");
        assert_eq!(
            trans_partial, trans_ref,
            "transparent clear_color inside partial scissor must replace pixels to exact zero"
        );
    }

    #[test]
    fn partial_scissor_compositing_matches_full_frame_under_rotate90_and_fractional_scale() {
        use super::{PhysicalRect, SceneLoadOp};
        use crate::backdrop_blur::logical_rect_to_physical_transformed;
        use crate::direct_scanout::OutputTransform;

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
        let (pw, ph) = (120_u32, 180_u32);
        let scale = 1.5_f32;
        let transform = OutputTransform::Rotate90;
        let logical_size = [ph as f32 / scale, pw as f32 / scale]; // [120.0, 80.0]
        let format = wgpu::TextureFormat::Rgba8Unorm;

        let make_target = |label: &str| {
            let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: pw,
                    height: ph,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };

        let (partial_tex, partial_view) = make_target("rot90-partial");
        let (ref_tex, ref_view) = make_target("rot90-ref");

        let base_quad = SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(4.0, 4.0, 40.0, 30.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.9, 0.3, 0.1, 1.0],
        };
        let moved_logical_old = Rect::new(60.0, 10.0, 30.0, 24.0);
        let moved_logical_new = Rect::new(68.0, 36.0, 30.0, 24.0);

        let items_f1 = [
            base_quad.clone(),
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: moved_logical_old,
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.1, 0.8, 0.5, 1.0],
            },
        ];
        let items_f2 = [
            base_quad,
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: moved_logical_new,
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.2, 0.5, 0.95, 1.0],
            },
        ];
        let frame1 = SceneFrame {
            output_width: pw,
            output_height: ph,
            logical_size,
            output_scale: scale,
            output_transform: transform,
            color_matrix: None,
            clear_color: [0.08, 0.10, 0.14, 1.0],
            items: &items_f1,
        };
        let frame2 = SceneFrame {
            items: &items_f2,
            ..frame1
        };

        let project = |r: Rect| {
            let p =
                logical_rect_to_physical_transformed(r, logical_size, (pw, ph), scale, transform);
            let x0 = (p.x.floor() - 1.0).clamp(0.0, pw as f32) as u32;
            let y0 = (p.y.floor() - 1.0).clamp(0.0, ph as f32) as u32;
            let x1 = ((p.x + p.width).ceil() + 1.0).clamp(0.0, pw as f32) as u32;
            let y1 = ((p.y + p.height).ceil() + 1.0).clamp(0.0, ph as f32) as u32;
            PhysicalRect::new(x0, y0, x1 - x0, y1 - y0)
        };
        let damage = [project(moved_logical_old), project(moved_logical_new)];

        let encode = |comp: &mut SceneCompositor,
                      view: &wgpu::TextureView,
                      frame: &SceneFrame<'_>,
                      dmg: Option<&[PhysicalRect]>| {
            let mut resources = SceneResources::default();
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("rot90-test-encoder"),
                    });
            comp.begin_frame();
            comp.encode_pass_with_damage(
                &ctx,
                &mut encoder,
                view,
                format,
                frame,
                &mut resources,
                SceneLoadOp::Clear,
                dmg,
            )
            .expect("encode_pass_with_damage");
            let _ = ctx.queue().submit([encoder.finish()]);
        };

        // Frame 1 full -> Frame 2 partial on Rotate90 + 1.5x scale.
        encode(&mut compositor, &partial_view, &frame1, None);
        encode(&mut compositor, &partial_view, &frame2, Some(&damage));
        assert_eq!(compositor.stats().partial_passes_last_frame, 1);

        // Full-frame reference render of Frame 2.
        encode(&mut compositor, &ref_view, &frame2, None);

        let partial_rgba = readback_texture_rgba(&ctx, &partial_tex, pw, ph).expect("readback");
        let ref_rgba = readback_texture_rgba(&ctx, &ref_tex, pw, ph).expect("readback ref");
        assert_eq!(
            partial_rgba, ref_rgba,
            "Rotate90 + 1.5x partial scissor compositing must match full-frame bit-for-bit"
        );
    }
}
