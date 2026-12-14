//! Scissor-clipped frosted-glass backdrop blur, rounded-SDF glass composite, and analytical
//! rounded-rectangle drop shadows (`BackdropBlurPipeline`).
//!
//! Implements PoC optimization P1 #2: each visible frosted-glass panel restricts its 2-pass
//! separable Gaussian blur (`scene_source -> scratch_a -> scratch_b`) via `set_scissor_rect` to
//! `rect + halo_px`, touching only ~2% of screen pixels for a floating panel on a 4K display, and
//! executes zero blur passes with zero ping-pong texture allocations whenever `blur_px == 0`.
//!
//! All passes are encoded directly into the caller's `&mut wgpu::CommandEncoder` (zero extra
//! `queue.submit` calls). This module is 100% safe Rust (zero `unsafe`).

use std::collections::HashMap;
use std::fmt;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use kylver_core::Rect;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_tokens::{Rgba, SurfaceEffectsTokens, TransparencyTokens};

use crate::device::VulkanHostContext;
use crate::direct_scanout::OutputTransform;
use crate::error::GpuError;

/// Maximum Gaussian blur radius in output pixels supported by [`BackdropBlurPipeline`].
pub const MAX_BLUR_RADIUS_PX: u32 = 64;

/// Maximum analytical drop-shadow blur radius in output pixels supported by
/// [`BackdropBlurPipeline`].
pub const MAX_SHADOW_RADIUS_PX: f32 = 128.0;

/// Initial number of pre-allocated dynamic uniform slots in the shared uniform buffer.
///
/// Each blurred+shadowed region consumes up to 4 slots (horizontal blur, vertical blur, shadow,
/// composite), so 512 slots comfortably cover 128 simultaneous frosted panels in a single frame
/// without per-frame buffer allocation. If a single `CommandEncoder` exceeds this capacity, the
/// buffer grows automatically without wrapping or clobbering earlier passes.
const UNIFORM_RING_SLOTS: u32 = 512;

/// Maximum number of cached scene-source `wgpu::BindGroup`s retained by [`BackdropBlurPipeline`].
const MAX_CACHED_SOURCE_BIND_GROUPS: usize = 16;

/// WGSL source for separable Gaussian blur, rounded-SDF composite, and analytical drop shadow.
const BLUR_SHADER_WGSL: &str = include_str!("shaders/blur.wgsl");

/// Descriptor for a single frosted-glass backdrop blur and/or drop-shadow region in output pixel
/// coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackdropBlurRegion {
    /// Logical or physical panel bounds in output pixel coordinates.
    pub rect: Rect,
    /// Rounded-rectangle corner radius in output pixels (`0.0` for square corners).
    pub corner_radius_px: f32,
    /// Separable Gaussian blur radius in output pixels (`0` disables backdrop blur completely).
    pub blur_px: u32,
    /// Panel opacity in `0..=255`.
    ///
    /// When `blur_px > 0`, the blurred backdrop always composites at full rounded-SDF coverage
    /// (preventing sharp-behind-blur ghosting) and `opacity_u8` scales `tint_rgba` strength, so
    /// `blur_px > 0 && opacity_u8 == 0` renders clear untinted frosted glass (matching
    /// [`crate::direct_scanout`] visibility rules). When `blur_px == 0`, `opacity_u8` scales
    /// drop-shadow opacity (with `0` disabling the shadow completely).
    pub opacity_u8: u8,
    /// Subtle frosted-glass straight sRGB RGBA tint `[r, g, b, a]` (typically derived from
    /// [`TransparencyTokens`] and theme surface color). Automatically sanitized and linearized
    /// when rendering into sRGB target formats.
    pub tint_rgba: [f32; 4],
    /// Analytical drop-shadow blur radius in output pixels (`0.0` disables drop shadow).
    pub shadow_radius_px: f32,
    /// Drop-shadow `[dx, dy]` offset in output pixels relative to [`Self::rect`].
    pub shadow_offset: [f32; 2],
    /// Drop-shadow straight sRGB RGBA color `[r, g, b, a]` (derived from [`SurfaceEffectsTokens`]).
    /// Automatically sanitized and linearized when rendering into sRGB target formats.
    pub shadow_color: [f32; 4],
}

impl Default for BackdropBlurRegion {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            corner_radius_px: 0.0,
            blur_px: 0,
            opacity_u8: u8::MAX,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        }
    }
}

impl BackdropBlurRegion {
    /// Builds a [`BackdropBlurRegion`] from panel glass metadata and semantic theme tokens.
    ///
    /// When `transparency.frosted_glass` is `false`, `blur_px` is forced to `0` so zero blur
    /// passes execute.
    #[must_use]
    pub fn from_tokens(
        rect: Rect,
        corner_radius_px: f32,
        glass: PanelGlassSpec,
        transparency: &TransparencyTokens,
        effects: &SurfaceEffectsTokens,
        tint: Rgba,
        shadow_color: Rgba,
    ) -> Self {
        let blur_px = if transparency.frosted_glass {
            glass.blur_px.min(MAX_BLUR_RADIUS_PX)
        } else {
            0
        };
        let shadow_radius_px = if effects.shadow_blur.is_finite() {
            effects.shadow_blur.clamp(0.0, MAX_SHADOW_RADIUS_PX)
        } else {
            0.0
        };
        let shadow_offset_y = if effects.shadow_offset_y.is_finite() {
            effects.shadow_offset_y
        } else {
            0.0
        };
        Self {
            rect,
            corner_radius_px: if corner_radius_px.is_finite() {
                corner_radius_px.max(0.0)
            } else {
                0.0
            },
            blur_px,
            opacity_u8: glass.opacity_u8,
            tint_rgba: [tint.r, tint.g, tint.b, tint.a],
            shadow_radius_px,
            shadow_offset: [0.0, shadow_offset_y],
            shadow_color: [
                shadow_color.r,
                shadow_color.g,
                shadow_color.b,
                shadow_color.a,
            ],
        }
    }

    /// Maps a logical-space [`BackdropBlurRegion`] into physical render-target coordinates for an
    /// output with logical dimensions `logical_size`, physical pixel target `phys_size`,
    /// fractional scale `output_scale`, and orientation `transform`.
    ///
    /// Transforms [`Self::rect`] via [`logical_rect_to_physical_transformed`], scales
    /// [`Self::corner_radius_px`], [`Self::blur_px`], and [`Self::shadow_radius_px`] by
    /// `output_scale`, and rotates/flips [`Self::shadow_offset`] into physical target space so
    /// frosted-glass panels and drop shadows align pixel-for-pixel with [`crate::SceneCompositor`]
    /// across all 8 [`OutputTransform`] orientations and fractional scales.
    #[must_use]
    pub fn to_physical_transformed(
        self,
        logical_size: [f32; 2],
        phys_size: (u32, u32),
        output_scale: f32,
        transform: OutputTransform,
    ) -> Self {
        let scale = sanitize_output_scale(output_scale);
        let rect = logical_rect_to_physical_transformed(
            self.rect,
            logical_size,
            phys_size,
            scale,
            transform,
        );
        let corner_radius_px = if self.corner_radius_px.is_finite() && self.corner_radius_px > 0.0 {
            self.corner_radius_px * scale
        } else {
            0.0
        };
        let blur_px = if self.blur_px == 0 {
            0
        } else {
            ((self.blur_px as f32) * scale)
                .round()
                .clamp(1.0, MAX_BLUR_RADIUS_PX as f32) as u32
        };
        let shadow_radius_px = if self.shadow_radius_px.is_finite() && self.shadow_radius_px > 0.0 {
            (self.shadow_radius_px * scale).clamp(0.0, MAX_SHADOW_RADIUS_PX)
        } else {
            0.0
        };
        let shadow_offset = transform_logical_offset_to_physical(
            self.shadow_offset,
            logical_size,
            phys_size,
            scale,
            transform,
        );
        Self {
            rect,
            corner_radius_px,
            blur_px,
            opacity_u8: self.opacity_u8,
            tint_rgba: self.tint_rgba,
            shadow_radius_px,
            shadow_offset,
            shadow_color: self.shadow_color,
        }
    }
}

/// Stable cache key identifying a frosted-glass shell panel's cached blurred backdrop texture
/// inside [`BackdropBlurPipeline`] and [`crate::SceneTextureKey::CachedBackdrop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BackdropCacheKey {
    /// Output identifier (`OutputId::0`, or `0` for single-output callers).
    pub output_id: u32,
    /// Panel identifier (`PanelId::0` or caller-assigned unique panel key).
    pub panel_id: u64,
}

impl BackdropCacheKey {
    /// Creates a [`BackdropCacheKey`] for `(output_id, panel_id)`.
    #[must_use]
    pub const fn new(output_id: u32, panel_id: u64) -> Self {
        Self {
            output_id,
            panel_id,
        }
    }
}

/// Deterministic 128-bit content fingerprint covering all below-panel scene items and texture
/// revisions intersecting a frosted panel's expanded blur halo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BackdropContentFingerprint(pub u128);

/// Metadata for a valid cached per-panel backdrop texture ready to be composited directly inside
/// a single [`crate::SceneCompositor`] pass via [`crate::SceneItem::PhysicalTexturedQuad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedBackdropQuad {
    /// Cache key matching [`crate::SceneTextureKey::CachedBackdrop`].
    pub key: BackdropCacheKey,
    /// Physical destination rectangle `[x, y, width, height]` inside `[0..output_w, 0..output_h]`.
    pub phys_rect: [u32; 4],
    /// Globally unique monotonic texture allocation generation (for bind-group cache invalidation).
    pub generation: u64,
}

/// Returns the conservative physical-pixel blur halo margin around a physical
/// [`BackdropBlurRegion::rect`] covering every texel sampled by the 2-pass half-resolution
/// separable Gaussian blur (including linear-filter taps, bilinear footprint, and half-res
/// rounding).
///
/// Returns `0` when `blur_px == 0`.
#[must_use]
pub fn backdrop_blur_halo_px(blur_px: u32) -> u32 {
    if blur_px == 0 {
        return 0;
    }
    let clamped = blur_px.min(MAX_BLUR_RADIUS_PX);
    let half_radius = clamped.div_ceil(2).clamp(1, 32);
    half_radius.saturating_mul(2).saturating_add(6)
}

/// Telemetry and pixel-coverage statistics returned by [`BackdropBlurPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlurPassStats {
    /// Number of separable Gaussian blur passes executed (`2` per active blurred region; `0` when
    /// `blur_px == 0` or served from cache).
    pub blur_passes_executed: usize,
    /// Number of analytical drop-shadow passes executed (`0` when served from cache).
    pub shadow_passes_executed: usize,
    /// Number of frosted/shadowed panels served from the per-panel cached backdrop texture pool
    /// with zero blur/shadow GPU passes.
    pub backdrop_cache_hits: usize,
    /// Number of frosted/shadowed panels that missed the cache and executed GPU blur/shadow
    /// passes to populate their cached backdrop texture.
    pub backdrop_cache_misses: usize,
    /// Total scissor-clipped blur region pixels touched (`scissor_w * scissor_h` summed across
    /// active blurred regions).
    pub total_blur_pixels: u64,
    /// Total output framebuffer pixels (`output_w * output_h`).
    pub output_pixels: u64,
}

impl BlurPassStats {
    /// Returns the fraction of output pixels covered by scissor-clipped blur passes in `[0.0, ∞)`.
    #[must_use]
    pub fn blur_coverage_ratio(&self) -> f64 {
        if self.output_pixels == 0 {
            0.0
        } else {
            (self.total_blur_pixels as f64) / (self.output_pixels as f64)
        }
    }

    /// Accumulates counts from `other` into `self` (keeping `self.output_pixels` or adopting
    /// `other.output_pixels` if `self.output_pixels == 0`).
    pub fn accumulate(&mut self, other: Self) {
        self.blur_passes_executed = self
            .blur_passes_executed
            .saturating_add(other.blur_passes_executed);
        self.shadow_passes_executed = self
            .shadow_passes_executed
            .saturating_add(other.shadow_passes_executed);
        self.backdrop_cache_hits = self
            .backdrop_cache_hits
            .saturating_add(other.backdrop_cache_hits);
        self.backdrop_cache_misses = self
            .backdrop_cache_misses
            .saturating_add(other.backdrop_cache_misses);
        self.total_blur_pixels = self
            .total_blur_pixels
            .saturating_add(other.total_blur_pixels);
        if self.output_pixels == 0 {
            self.output_pixels = other.output_pixels;
        }
    }
}

/// Computes the output-clamped scissor rectangle `[x, y, width, height]` covering `region`
/// expanded by `halo_px` on all four sides.
///
/// Returns `None` if the output dimensions are zero, if `region` has non-finite or non-positive
/// dimensions, or if the expanded rectangle does not intersect `[0..output_w, 0..output_h]`.
#[must_use]
pub fn compute_scissor_rect(
    region: Rect,
    halo_px: u32,
    output_w: u32,
    output_h: u32,
) -> Option<[u32; 4]> {
    if output_w == 0 || output_h == 0 {
        return None;
    }
    if !region.x.is_finite()
        || !region.y.is_finite()
        || !region.width.is_finite()
        || !region.height.is_finite()
        || region.width <= 0.0
        || region.height <= 0.0
    {
        return None;
    }

    let halo = f64::from(halo_px);
    let out_w = f64::from(output_w);
    let out_h = f64::from(output_h);

    let min_x = (f64::from(region.x) - halo).floor().clamp(0.0, out_w);
    let min_y = (f64::from(region.y) - halo).floor().clamp(0.0, out_h);
    let max_x = (f64::from(region.x) + f64::from(region.width) + halo)
        .ceil()
        .clamp(0.0, out_w);
    let max_y = (f64::from(region.y) + f64::from(region.height) + halo)
        .ceil()
        .clamp(0.0, out_h);

    let x0 = min_x as u32;
    let y0 = min_y as u32;
    let x1 = max_x as u32;
    let y1 = max_y as u32;

    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some([x0, y0, x1 - x0, y1 - y0])
}

fn sanitize_output_scale(output_scale: f32) -> f32 {
    if output_scale.is_finite() && output_scale > 0.0 {
        output_scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

fn resolve_logical_size(
    logical_size: [f32; 2],
    phys_size: (u32, u32),
    output_scale: f32,
    transform: OutputTransform,
) -> (f32, f32) {
    if logical_size[0].is_finite()
        && logical_size[0] > 0.0
        && logical_size[1].is_finite()
        && logical_size[1] > 0.0
    {
        return (logical_size[0], logical_size[1]);
    }
    let scale = sanitize_output_scale(output_scale);
    let pw = (phys_size.0.max(1) as f32) / scale;
    let ph = (phys_size.1.max(1) as f32) / scale;
    if transform.swaps_axes() {
        (ph.max(1.0), pw.max(1.0))
    } else {
        (pw.max(1.0), ph.max(1.0))
    }
}

/// Maps an axis-aligned rectangle `rect` from output-local logical coordinates (`0..logical_size`)
/// into physical framebuffer coordinates (`0..phys_size`) under `output_scale` and `transform`.
///
/// Uses the exact same orientation convention as [`crate::SceneCompositor`] and Wayland
/// `wl_output::Transform` (counter-clockwise) across all 8 [`OutputTransform`] variants (`Normal`,
/// `Rotate90`, `Rotate180`, `Rotate270`, `Flipped*`) so [`BackdropBlurPipeline`] scissor bounds
/// and SDF regions align subpixel-accurately with composited panels at any fractional scale.
///
/// Returns an empty zero-sized [`Rect`] if `phys_size` has a zero dimension or `rect` is
/// non-finite or non-positive.
#[must_use]
pub fn logical_rect_to_physical_transformed(
    rect: Rect,
    logical_size: [f32; 2],
    phys_size: (u32, u32),
    output_scale: f32,
    transform: OutputTransform,
) -> Rect {
    if phys_size.0 == 0
        || phys_size.1 == 0
        || !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return Rect::default();
    }

    let (lw, lh) = resolve_logical_size(logical_size, phys_size, output_scale, transform);
    let pw = phys_size.0 as f32;
    let ph = phys_size.1 as f32;

    let sx0 = rect.x / lw;
    let sx1 = (rect.x + rect.width) / lw;
    let sy0 = rect.y / lh;
    let sy1 = (rect.y + rect.height) / lh;

    let (px0, px1, py0, py1) = match transform {
        OutputTransform::Normal => (sx0 * pw, sx1 * pw, sy0 * ph, sy1 * ph),
        OutputTransform::Rotate90 => (sy0 * pw, sy1 * pw, (1.0 - sx1) * ph, (1.0 - sx0) * ph),
        OutputTransform::Rotate180 => (
            (1.0 - sx1) * pw,
            (1.0 - sx0) * pw,
            (1.0 - sy1) * ph,
            (1.0 - sy0) * ph,
        ),
        OutputTransform::Rotate270 => ((1.0 - sy1) * pw, (1.0 - sy0) * pw, sx0 * ph, sx1 * ph),
        OutputTransform::Flipped => ((1.0 - sx1) * pw, (1.0 - sx0) * pw, sy0 * ph, sy1 * ph),
        OutputTransform::Flipped90 => (sy0 * pw, sy1 * pw, sx0 * ph, sx1 * ph),
        OutputTransform::Flipped180 => (sx0 * pw, sx1 * pw, (1.0 - sy1) * ph, (1.0 - sy0) * ph),
        OutputTransform::Flipped270 => (
            (1.0 - sy1) * pw,
            (1.0 - sy0) * pw,
            (1.0 - sx1) * ph,
            (1.0 - sx0) * ph,
        ),
    };

    Rect::new(px0, py0, (px1 - px0).max(0.0), (py1 - py0).max(0.0))
}

fn transform_logical_offset_to_physical(
    offset: [f32; 2],
    logical_size: [f32; 2],
    phys_size: (u32, u32),
    output_scale: f32,
    transform: OutputTransform,
) -> [f32; 2] {
    if phys_size.0 == 0 || phys_size.1 == 0 {
        return [0.0, 0.0];
    }
    let dx = if offset[0].is_finite() {
        offset[0]
    } else {
        0.0
    };
    let dy = if offset[1].is_finite() {
        offset[1]
    } else {
        0.0
    };
    let (lw, lh) = resolve_logical_size(logical_size, phys_size, output_scale, transform);
    let pw = phys_size.0 as f32;
    let ph = phys_size.1 as f32;

    match transform {
        OutputTransform::Normal => [dx * (pw / lw), dy * (ph / lh)],
        OutputTransform::Rotate90 => [dy * (pw / lh), -dx * (ph / lw)],
        OutputTransform::Rotate180 => [-dx * (pw / lw), -dy * (ph / lh)],
        OutputTransform::Rotate270 => [-dy * (pw / lh), dx * (ph / lw)],
        OutputTransform::Flipped => [-dx * (pw / lw), dy * (ph / lh)],
        OutputTransform::Flipped90 => [dy * (pw / lh), dx * (ph / lw)],
        OutputTransform::Flipped180 => [dx * (pw / lw), -dy * (ph / lh)],
        OutputTransform::Flipped270 => [-dy * (pw / lh), -dx * (ph / lw)],
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct BlurUniforms {
    rect: [f32; 4],
    output_and_style: [f32; 4],
    blur_params: [f32; 4],
    uv_bounds: [f32; 4],
    tint_rgba: [f32; 4],
    shadow_params: [f32; 4],
    shadow_color: [f32; 4],
    taps: [[f32; 4]; 8],
}

const _: () = {
    assert!(size_of::<BlurUniforms>() == 240);
    assert!(size_of::<BlurUniforms>() <= 256);
};

/// Precomputes normalized linear-filter paired Gaussian tap offsets and weights on CPU so
/// `fs_blur` executes zero `exp()` or division instructions per fragment.
///
/// Supports `radius` in `1..=32` (up to `16` paired taps packed 2 per `vec4<f32>`).
/// Returns `(center_weight, tap_count, packed_taps)`.
fn compute_gaussian_taps(radius: u32, sigma: f32) -> (f32, u32, [[f32; 4]; 8]) {
    let clamped_radius = radius.clamp(1, 32);
    let safe_sigma = f64::from(sigma.max(0.5));
    let inv_two_sigma_sq = 0.5 / (safe_sigma * safe_sigma);

    let mut raw_taps = [(0.0_f64, 0.0_f64); 16];
    let mut tap_count = 0_usize;
    let mut weight_sum = 1.0_f64;

    let mut i = 1_u32;
    while i <= clamped_radius && tap_count < 16 {
        let fi = f64::from(i);
        let w1 = (-(fi * fi) * inv_two_sigma_sq).exp();
        if i < clamped_radius {
            let fi2 = f64::from(i + 1);
            let w2 = (-(fi2 * fi2) * inv_two_sigma_sq).exp();
            let w_pair = w1 + w2;
            let offset = (fi * w1 + fi2 * w2) / w_pair.max(1e-12);
            raw_taps[tap_count] = (offset, w_pair);
            weight_sum += 2.0 * w_pair;
        } else {
            raw_taps[tap_count] = (fi, w1);
            weight_sum += 2.0 * w1;
        }
        tap_count += 1;
        i += 2;
    }

    let inv_sum = 1.0 / weight_sum.max(1e-12);
    let center_weight = inv_sum as f32;
    let mut packed = [[0.0_f32; 4]; 8];
    for (idx, &(offset, weight)) in raw_taps[..tap_count].iter().enumerate() {
        let slot = idx / 2;
        if idx % 2 == 0 {
            packed[slot][0] = offset as f32;
            packed[slot][1] = (weight * inv_sum) as f32;
        } else {
            packed[slot][2] = offset as f32;
            packed[slot][3] = (weight * inv_sum) as f32;
        }
    }

    (center_weight, tap_count as u32, packed)
}

struct FormatPipelines {
    blur_pipeline: wgpu::RenderPipeline,
    composite_pipeline: wgpu::RenderPipeline,
    shadow_pipeline: wgpu::RenderPipeline,
}

struct CachedSourceBindGroup {
    source_id: u64,
    generation: u64,
    bind_group: wgpu::BindGroup,
}

struct SharedResources {
    shader: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    uniform_bgl: wgpu::BindGroupLayout,
    min_uniform_binding_size: Option<wgpu::BufferSize>,
    texture_bgl: wgpu::BindGroupLayout,
    textured_pipeline_layout: wgpu::PipelineLayout,
    shadow_pipeline_layout: wgpu::PipelineLayout,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    uniform_stride: u32,
    uniform_slot_count: u32,
    next_uniform_slot: u32,
    uniform_buffer_allocations: u64,
    uniform_staging: Vec<u8>,
    source_bind_groups: Vec<CachedSourceBindGroup>,
    source_bind_group_allocations: u64,
    pipelines: HashMap<wgpu::TextureFormat, FormatPipelines>,
}

impl SharedResources {
    fn new(ctx: &VulkanHostContext) -> Self {
        let device = ctx.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-backdrop-blur-wgsl"),
            source: wgpu::ShaderSource::Wgsl(BLUR_SHADER_WGSL.into()),
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kylver-backdrop-blur-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let uniform_size =
            u64::try_from(size_of::<BlurUniforms>()).expect("BlurUniforms size fits in u64");
        let min_binding_size = wgpu::BufferSize::new(uniform_size);

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size,
                },
                count: None,
            }],
        });

        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-backdrop-blur-texture-bgl"),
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

        let textured_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kylver-backdrop-blur-textured-layout"),
                bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bgl)],
                immediate_size: 0,
            });

        let shadow_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kylver-backdrop-blur-shadow-layout"),
                bind_group_layouts: &[Some(&uniform_bgl)],
                immediate_size: 0,
            });

        let alignment = device.limits().min_uniform_buffer_offset_alignment.max(64);
        let raw_size = u32::try_from(size_of::<BlurUniforms>()).expect("uniform size fits u32");
        let uniform_stride = raw_size.div_ceil(alignment) * alignment;
        let buffer_bytes = u64::from(uniform_stride) * u64::from(UNIFORM_RING_SLOTS);

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-backdrop-blur-uniform-ring"),
            size: buffer_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: min_binding_size,
                }),
            }],
        });

        Self {
            shader,
            sampler,
            uniform_bgl,
            min_uniform_binding_size: min_binding_size,
            texture_bgl,
            textured_pipeline_layout,
            shadow_pipeline_layout,
            uniform_buffer,
            uniform_bind_group,
            uniform_stride,
            uniform_slot_count: UNIFORM_RING_SLOTS,
            next_uniform_slot: 0,
            uniform_buffer_allocations: 1,
            uniform_staging: Vec::with_capacity((uniform_stride as usize) * 4),
            source_bind_groups: Vec::new(),
            source_bind_group_allocations: 0,
            pipelines: HashMap::new(),
        }
    }

    fn ensure_format_pipelines(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.contains_key(&format) {
            return;
        }

        let blur_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-backdrop-blur-separable"),
            layout: Some(&self.textured_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_blur"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-backdrop-blur-composite"),
            layout: Some(&self.textured_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_composite"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-backdrop-blur-shadow"),
            layout: Some(&self.shadow_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_shadow"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        self.pipelines.insert(
            format,
            FormatPipelines {
                blur_pipeline,
                composite_pipeline,
                shadow_pipeline,
            },
        );
    }

    fn begin_frame(&mut self) {
        self.next_uniform_slot = 0;
    }

    fn grow_uniform_buffer(&mut self, device: &wgpu::Device, min_slots: u32) {
        let new_slot_count = self
            .uniform_slot_count
            .saturating_mul(2)
            .max(min_slots)
            .max(UNIFORM_RING_SLOTS);
        let buffer_bytes = u64::from(self.uniform_stride) * u64::from(new_slot_count);

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-backdrop-blur-uniform-ring"),
            size: buffer_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bg"),
            layout: &self.uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: self.min_uniform_binding_size,
                }),
            }],
        });

        self.uniform_buffer = uniform_buffer;
        self.uniform_bind_group = uniform_bind_group;
        self.uniform_slot_count = new_slot_count;
        self.next_uniform_slot = 0;
        self.uniform_buffer_allocations = self.uniform_buffer_allocations.saturating_add(1);
    }

    /// Writes `uniforms` into contiguous dynamic uniform slots in **one** `queue.write_buffer`
    /// call, growing the uniform ring buffer cleanly if needed without clobbering earlier passes.
    /// Returns the byte offset of `uniforms[0]`; slot `k` lives at `base_offset + k * stride`.
    fn write_uniform_batch(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        uniforms: &[BlurUniforms],
    ) -> u32 {
        let count = u32::try_from(uniforms.len()).expect("uniform batch fits u32");
        if self.next_uniform_slot.saturating_add(count) > self.uniform_slot_count {
            self.grow_uniform_buffer(device, count);
        }
        let base_slot = self.next_uniform_slot;
        self.next_uniform_slot = base_slot.saturating_add(count);

        let stride = self.uniform_stride as usize;
        self.uniform_staging.clear();
        for u in uniforms {
            let start = self.uniform_staging.len();
            self.uniform_staging
                .extend_from_slice(bytemuck::bytes_of(u));
            self.uniform_staging.resize(start + stride, 0);
        }

        let base_offset = base_slot * self.uniform_stride;
        queue.write_buffer(
            &self.uniform_buffer,
            u64::from(base_offset),
            &self.uniform_staging,
        );
        base_offset
    }

    fn create_texture_bind_group(
        &self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
        label: &'static str,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    /// Returns the index into [`Self::source_bind_groups`] for `(source_id, generation)`,
    /// creating or refreshing the cached `wgpu::BindGroup` only on miss or generation change.
    fn get_or_create_cached_source_bind_group(
        &mut self,
        device: &wgpu::Device,
        source_id: u64,
        generation: u64,
        view: &wgpu::TextureView,
    ) -> usize {
        if let Some(idx) = self
            .source_bind_groups
            .iter()
            .position(|entry| entry.source_id == source_id)
        {
            if self.source_bind_groups[idx].generation != generation {
                let bg =
                    self.create_texture_bind_group(device, view, "kylver-backdrop-blur-scene-bg");
                self.source_bind_groups[idx].generation = generation;
                self.source_bind_groups[idx].bind_group = bg;
                self.source_bind_group_allocations =
                    self.source_bind_group_allocations.saturating_add(1);
            }
            return idx;
        }

        if self.source_bind_groups.len() >= MAX_CACHED_SOURCE_BIND_GROUPS {
            self.source_bind_groups.remove(0);
        }
        let bg = self.create_texture_bind_group(device, view, "kylver-backdrop-blur-scene-bg");
        self.source_bind_group_allocations = self.source_bind_group_allocations.saturating_add(1);
        let idx = self.source_bind_groups.len();
        self.source_bind_groups.push(CachedSourceBindGroup {
            source_id,
            generation,
            bind_group: bg,
        });
        idx
    }
}

struct ScratchTargets {
    // Declare bind groups and views before their backing textures so dependent resources drop first.
    bind_group_a: wgpu::BindGroup,
    bind_group_b: wgpu::BindGroup,
    view_a: wgpu::TextureView,
    view_b: wgpu::TextureView,
    _tex_a: wgpu::Texture,
    _tex_b: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl ScratchTargets {
    fn new(
        device: &wgpu::Device,
        shared: &SharedResources,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Self {
        let desc_a = wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-scratch-a"),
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
        };
        let desc_b = wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-scratch-b"),
            ..desc_a
        };

        let tex_a = device.create_texture(&desc_a);
        let tex_b = device.create_texture(&desc_b);
        let view_a = tex_a.create_view(&wgpu::TextureViewDescriptor::default());
        let view_b = tex_b.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group_a =
            shared.create_texture_bind_group(device, &view_a, "kylver-backdrop-blur-scratch-a-bg");
        let bind_group_b =
            shared.create_texture_bind_group(device, &view_b, "kylver-backdrop-blur-scratch-b-bg");

        Self {
            bind_group_a,
            bind_group_b,
            view_a,
            view_b,
            _tex_a: tex_a,
            _tex_b: tex_b,
            width,
            height,
            format,
        }
    }

    fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

static NEXT_CACHED_BACKDROP_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_cached_backdrop_generation() -> u64 {
    let generation = NEXT_CACHED_BACKDROP_GENERATION.fetch_add(1, Ordering::Relaxed);
    if generation == 0 {
        NEXT_CACHED_BACKDROP_GENERATION
            .fetch_add(1, Ordering::Relaxed)
            .max(1)
    } else {
        generation
    }
}

fn canonical_f32_bits(value: f32) -> u32 {
    if !value.is_finite() || value == 0.0 {
        0.0_f32.to_bits()
    } else {
        value.to_bits()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CachedRegionSignature {
    output_size: (u32, u32),
    target_format: wgpu::TextureFormat,
    rect_bits: [u32; 4],
    corner_radius_bits: u32,
    blur_px: u32,
    opacity_u8: u8,
    tint_bits: [u32; 4],
    shadow_radius_bits: u32,
    shadow_offset_bits: [u32; 2],
    shadow_color_bits: [u32; 4],
    content_fingerprint: BackdropContentFingerprint,
}

impl CachedRegionSignature {
    fn from_region(
        output_size: (u32, u32),
        target_format: wgpu::TextureFormat,
        region: &BackdropBlurRegion,
        content_fingerprint: BackdropContentFingerprint,
    ) -> Self {
        Self {
            output_size,
            target_format,
            rect_bits: [
                canonical_f32_bits(region.rect.x),
                canonical_f32_bits(region.rect.y),
                canonical_f32_bits(region.rect.width),
                canonical_f32_bits(region.rect.height),
            ],
            corner_radius_bits: canonical_f32_bits(region.corner_radius_px),
            blur_px: region.blur_px.min(MAX_BLUR_RADIUS_PX),
            opacity_u8: region.opacity_u8,
            tint_bits: [
                canonical_f32_bits(region.tint_rgba[0]),
                canonical_f32_bits(region.tint_rgba[1]),
                canonical_f32_bits(region.tint_rgba[2]),
                canonical_f32_bits(region.tint_rgba[3]),
            ],
            shadow_radius_bits: canonical_f32_bits(region.shadow_radius_px),
            shadow_offset_bits: [
                canonical_f32_bits(region.shadow_offset[0]),
                canonical_f32_bits(region.shadow_offset[1]),
            ],
            shadow_color_bits: [
                canonical_f32_bits(region.shadow_color[0]),
                canonical_f32_bits(region.shadow_color[1]),
                canonical_f32_bits(region.shadow_color[2]),
                canonical_f32_bits(region.shadow_color[3]),
            ],
            content_fingerprint,
        }
    }
}

struct CachedPanelBackdrop {
    // Field order is load-bearing: `view` MUST drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    phys_rect: [u32; 4],
    generation: u64,
    signature: CachedRegionSignature,
}

impl CachedPanelBackdrop {
    fn create_texture(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> (wgpu::TextureView, wgpu::Texture) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-cached-panel"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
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
        phys_rect: [u32; 4],
        format: wgpu::TextureFormat,
        signature: CachedRegionSignature,
    ) -> Self {
        let width = phys_rect[2].max(1);
        let height = phys_rect[3].max(1);
        let (view, texture) = Self::create_texture(device, width, height, format);
        Self {
            view,
            _texture: texture,
            width,
            height,
            format,
            phys_rect,
            generation: next_cached_backdrop_generation(),
            signature,
        }
    }

    fn matches_backing(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

/// Lazily initialized, scissor-clipped frosted-glass backdrop blur and drop-shadow pipeline with
/// per-panel dirty-region cached backdrop textures.
///
/// Owns per-output ping-pong scratch textures (allocated only on first `blur_px > 0` draw),
/// per-panel cached pre-composited frosted-glass/shadow textures, and per-format compiled WGSL
/// render pipelines. Call [`Self::invalidate`] on `GPU_LOST` or output teardown.
pub struct BackdropBlurPipeline {
    scratch: Option<ScratchTargets>,
    shared: Option<SharedResources>,
    cached_panels: HashMap<BackdropCacheKey, CachedPanelBackdrop>,
    scratch_allocation_count: u64,
    cached_backdrop_allocation_count: u64,
}

impl fmt::Debug for BackdropBlurPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackdropBlurPipeline")
            .field("has_shared_resources", &self.shared.is_some())
            .field("has_scratch_textures", &self.scratch.is_some())
            .field("scratch_dimensions", &self.scratch_dimensions())
            .field("scratch_allocation_count", &self.scratch_allocation_count)
            .field("cached_panels", &self.cached_panels.len())
            .field(
                "cached_backdrop_allocation_count",
                &self.cached_backdrop_allocation_count,
            )
            .finish()
    }
}

impl Default for BackdropBlurPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl BackdropBlurPipeline {
    /// Creates an idle [`BackdropBlurPipeline`] with zero GPU allocations until first use.
    #[must_use]
    pub fn new() -> Self {
        Self {
            scratch: None,
            shared: None,
            cached_panels: HashMap::new(),
            scratch_allocation_count: 0,
            cached_backdrop_allocation_count: 0,
        }
    }

    /// Returns `true` if ping-pong scratch textures are currently allocated.
    #[must_use]
    pub const fn has_scratch_textures(&self) -> bool {
        self.scratch.is_some()
    }

    /// Returns the dimensions of the currently allocated ping-pong scratch textures, if any.
    #[must_use]
    pub fn scratch_dimensions(&self) -> Option<(u32, u32)> {
        self.scratch.as_ref().map(|s| (s.width, s.height))
    }

    /// Returns the total number of ping-pong scratch texture pair allocations performed.
    #[must_use]
    pub const fn scratch_allocation_count(&self) -> u64 {
        self.scratch_allocation_count
    }

    /// Returns the number of per-panel cached backdrop textures currently resident in VRAM.
    #[must_use]
    pub fn cached_backdrop_count(&self) -> usize {
        self.cached_panels.len()
    }

    /// Returns the total number of per-panel cached backdrop texture allocations performed.
    #[must_use]
    pub const fn cached_backdrop_allocation_count(&self) -> u64 {
        self.cached_backdrop_allocation_count
    }

    /// Looks up the sampleable `wgpu::TextureView` and globally unique allocation generation for a
    /// cached panel backdrop texture (used by [`crate::SceneCompositor`] when resolving
    /// [`crate::SceneTextureKey::CachedBackdrop`]).
    #[must_use]
    pub fn cached_backdrop_view(&self, key: BackdropCacheKey) -> Option<(&wgpu::TextureView, u64)> {
        self.cached_panels
            .get(&key)
            .map(|entry| (&entry.view, entry.generation))
    }

    /// Returns `Some(CachedBackdropQuad)` when `key` already holds a valid cached backdrop texture
    /// matching `(target_format, output_size, phys_region, content_fingerprint)`.
    #[must_use]
    pub fn lookup_cached_backdrop(
        &self,
        key: BackdropCacheKey,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        phys_region: &BackdropBlurRegion,
        content_fingerprint: BackdropContentFingerprint,
    ) -> Option<CachedBackdropQuad> {
        let sig = CachedRegionSignature::from_region(
            output_size,
            target_format,
            phys_region,
            content_fingerprint,
        );
        let entry = self.cached_panels.get(&key)?;
        if entry.signature == sig {
            Some(CachedBackdropQuad {
                key,
                phys_rect: entry.phys_rect,
                generation: entry.generation,
            })
        } else {
            None
        }
    }

    /// Convenience wrapper around [`Self::lookup_cached_backdrop`] transforming a logical-space
    /// `region` via [`BackdropBlurRegion::to_physical_transformed`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors encode_region_backdrop_transformed output geometry parameters for cache lookup"
    )]
    #[must_use]
    pub fn lookup_cached_backdrop_transformed(
        &self,
        key: BackdropCacheKey,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        logical_size: [f32; 2],
        output_scale: f32,
        output_transform: OutputTransform,
        region: &BackdropBlurRegion,
        content_fingerprint: BackdropContentFingerprint,
    ) -> Option<CachedBackdropQuad> {
        let phys_region = region.to_physical_transformed(
            logical_size,
            output_size,
            output_scale,
            output_transform,
        );
        self.lookup_cached_backdrop(
            key,
            target_format,
            output_size,
            &phys_region,
            content_fingerprint,
        )
    }

    /// Evicts a single cached panel backdrop texture by `key`, returning `true` if one was present.
    pub fn evict_cached_panel(&mut self, key: BackdropCacheKey) -> bool {
        self.cached_panels.remove(&key).is_some()
    }

    /// Retains only cached panel backdrop textures for which `keep(key)` returns `true`, returning
    /// all evicted keys so callers can evict matching [`crate::SceneCompositor`] bind groups.
    pub fn retain_cached_panels<F>(&mut self, mut keep: F) -> Vec<BackdropCacheKey>
    where
        F: FnMut(BackdropCacheKey) -> bool,
    {
        let mut evicted = Vec::new();
        self.cached_panels.retain(|&key, _| {
            if keep(key) {
                true
            } else {
                evicted.push(key);
                false
            }
        });
        evicted
    }

    /// Returns the total number of dynamic uniform buffer allocations performed since creation or
    /// the last [`Self::invalidate`].
    #[must_use]
    pub fn uniform_buffer_allocation_count(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(0, |s| s.uniform_buffer_allocations)
    }

    /// Returns the total number of scene-source `wgpu::BindGroup` allocations performed since
    /// creation or the last [`Self::invalidate`].
    #[must_use]
    pub fn source_bind_group_allocation_count(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(0, |s| s.source_bind_group_allocations)
    }

    /// Resets the dynamic uniform slot cursor at the start of a new frame (after the previous
    /// frame's `CommandEncoder` has been submitted) so steady-state frames reuse slot `0..N` with
    /// zero GPU buffer allocations.
    pub fn begin_frame(&mut self) {
        if let Some(shared) = self.shared.as_mut() {
            shared.begin_frame();
        }
    }

    /// Drops all cached ping-pong scratch textures, per-panel cached backdrop textures, bind
    /// groups, uniform buffers, and compiled pipelines (required on `GPU_LOST` recovery or output
    /// teardown).
    pub fn invalidate(&mut self) {
        self.scratch = None;
        self.shared = None;
        self.cached_panels.clear();
    }

    /// Encodes scissor-clipped frosted-glass backdrop blur and/or soft drop shadow for `region`
    /// directly into the caller's `encoder` (zero extra `queue.submit` calls).
    ///
    /// Allocates ping-pong scratch textures lazily at half output resolution
    /// (`out_w.div_ceil(2) × out_h.div_ceil(2)`) and executes `0` blur passes with `0` scratch
    /// allocations whenever `region.blur_px == 0` or `region.rect` does not intersect the output.
    ///
    /// For zero steady-state source `BindGroup` allocations when reusing a stable scene source
    /// texture across frames, prefer [`Self::encode_region_backdrop_cached`].
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `output_size.0 == 0 || output_size.1 == 0`.
    #[expect(
        clippy::too_many_arguments,
        reason = "matches single-pass CommandEncoder backdrop blur contract threading context, encoder, views, format, size, and region"
    )]
    pub fn encode_region_backdrop(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        region: &BackdropBlurRegion,
    ) -> Result<BlurPassStats, GpuError> {
        self.encode_region_backdrop_cached(
            ctx,
            encoder,
            scene_source_view,
            None,
            target_view,
            target_format,
            output_size,
            region,
        )
    }

    /// Encodes scissor-clipped frosted-glass backdrop blur and/or soft drop shadow for `region`
    /// directly into `encoder`, caching the `scene_source_view` `wgpu::BindGroup` when
    /// `scene_source_key` is `Some((source_id, generation))`.
    ///
    /// Callers must bump `generation` whenever the underlying `wgpu::TextureView` for `source_id`
    /// is recreated. Passing `None` falls back to creating a transient per-call `BindGroup`.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `output_size.0 == 0 || output_size.1 == 0`.
    #[expect(
        clippy::too_many_arguments,
        reason = "matches single-pass CommandEncoder backdrop blur contract with optional cached source key"
    )]
    pub fn encode_region_backdrop_cached(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        scene_source_key: Option<(u64, u64)>,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        region: &BackdropBlurRegion,
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let mut stats = BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        };

        let panel_visible = compute_scissor_rect(region.rect, 0, out_w, out_h).is_some();
        let wants_blur = region.blur_px > 0 && panel_visible;

        // Clear frosted glass (`blur_px > 0 && opacity_u8 == 0`) is still a visible glass pane
        // (matching `direct_scanout`), whereas `blur_px == 0 && opacity_u8 == 0` is invisible.
        let has_visible_surface = region.blur_px > 0 || region.opacity_u8 > 0;
        let shadow_scissor = if has_visible_surface {
            compute_shadow_scissor(region, out_w, out_h)
        } else {
            None
        };
        let wants_shadow = shadow_scissor.is_some();

        if !wants_blur && !wants_shadow {
            return Ok(stats);
        }

        let shared = self.shared.get_or_insert_with(|| SharedResources::new(ctx));
        shared.ensure_format_pipelines(ctx.device(), target_format);

        let opacity = f32::from(region.opacity_u8) / 255.0;
        let shadow_opacity = if region.blur_px > 0 { 1.0 } else { opacity };
        let corner_radius = if region.corner_radius_px.is_finite() {
            region.corner_radius_px.max(0.0)
        } else {
            0.0
        };
        let shadow_offset = [
            if region.shadow_offset[0].is_finite() {
                region.shadow_offset[0]
            } else {
                0.0
            },
            if region.shadow_offset[1].is_finite() {
                region.shadow_offset[1]
            } else {
                0.0
            },
        ];
        let shadow_radius = if region.shadow_radius_px.is_finite() {
            region.shadow_radius_px.clamp(0.0, MAX_SHADOW_RADIUS_PX)
        } else {
            0.0
        };

        let target_is_srgb = target_format.is_srgb();
        let sanitized_tint = sanitize_color_for_target(region.tint_rgba, target_is_srgb);
        let sanitized_shadow = sanitize_color_for_target(region.shadow_color, target_is_srgb);

        let base_uniforms = BlurUniforms {
            rect: [
                region.rect.x,
                region.rect.y,
                region.rect.width,
                region.rect.height,
            ],
            output_and_style: [out_w as f32, out_h as f32, corner_radius, opacity],
            blur_params: [0.0, 0.0, 0.0, 1.0],
            uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
            tint_rgba: sanitized_tint,
            shadow_params: [
                shadow_offset[0],
                shadow_offset[1],
                shadow_radius,
                shadow_opacity,
            ],
            shadow_color: sanitized_shadow,
            taps: [[0.0; 4]; 8],
        };

        // Plan all passes and assemble 1..=4 uniforms into a single stack batch so the entire
        // region uploads with ONE `queue.write_buffer` call and never swaps uniform buffers mid-region.
        struct BlurPlan {
            scissor_h_half: [u32; 4],
            scissor_v_half: [u32; 4],
            scissor_c_full: [u32; 4],
            h_slot: u32,
            v_slot: u32,
            c_slot: u32,
            cached_source_idx: Option<usize>,
            transient_source_bg: Option<wgpu::BindGroup>,
        }

        let mut batch = [BlurUniforms::zeroed(); 4];
        let mut batch_len = 0_usize;
        let mut blur_plan: Option<BlurPlan> = None;

        if wants_blur {
            let blur_radius = region.blur_px.min(MAX_BLUR_RADIUS_PX);
            let blur_sigma = (blur_radius as f32 * 0.5).max(0.75);
            let scratch_w = out_w.div_ceil(2).max(1);
            let scratch_h = out_h.div_ceil(2).max(1);
            let half_radius = blur_radius.div_ceil(2).clamp(1, 32);
            let half_sigma = (blur_sigma * 0.5).max(0.5);

            // Map full-res rect into half-res scratch coordinates using exact `scratch / out`
            // ratio (exact 0.5 for even dims, edge-aligned for odd dims like 255×191).
            let scale_x = (scratch_w as f32) / (out_w as f32);
            let scale_y = (scratch_h as f32) / (out_h as f32);
            let half_rect = Rect::new(
                region.rect.x * scale_x,
                region.rect.y * scale_y,
                region.rect.width * scale_x,
                region.rect.height * scale_y,
            );

            if let (Some(scissor_h_half), Some(scissor_v_half), Some(scissor_c_full)) = (
                compute_scissor_rect(
                    half_rect,
                    half_radius.saturating_add(1),
                    scratch_w,
                    scratch_h,
                ),
                compute_scissor_rect(half_rect, 1, scratch_w, scratch_h),
                compute_scissor_rect(region.rect, 1, out_w, out_h),
            ) {
                let need_scratch = self
                    .scratch
                    .as_ref()
                    .is_none_or(|s| !s.matches(scratch_w, scratch_h, target_format));
                if need_scratch {
                    self.scratch = Some(ScratchTargets::new(
                        ctx.device(),
                        shared,
                        scratch_w,
                        scratch_h,
                        target_format,
                    ));
                    self.scratch_allocation_count = self.scratch_allocation_count.saturating_add(1);
                }

                let (cached_source_idx, transient_source_bg) =
                    if let Some((source_id, generation)) = scene_source_key {
                        let idx = shared.get_or_create_cached_source_bind_group(
                            ctx.device(),
                            source_id,
                            generation,
                            scene_source_view,
                        );
                        (Some(idx), None)
                    } else {
                        let bg = shared.create_texture_bind_group(
                            ctx.device(),
                            scene_source_view,
                            "kylver-backdrop-blur-scene-bg",
                        );
                        shared.source_bind_group_allocations =
                            shared.source_bind_group_allocations.saturating_add(1);
                        (None, Some(bg))
                    };

                let (center_weight, tap_count, packed_taps) =
                    compute_gaussian_taps(half_radius, half_sigma);
                let step_uv_x = 1.0 / (scratch_w as f32);
                let step_uv_y = 1.0 / (scratch_h as f32);

                // Horizontal pass: scene_source_view -> scratch_a (half-res).
                let h_slot = batch_len as u32;
                batch[batch_len] = BlurUniforms {
                    output_and_style: [scratch_w as f32, scratch_h as f32, corner_radius, opacity],
                    blur_params: [step_uv_x, 0.0, tap_count as f32, center_weight],
                    uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
                    taps: packed_taps,
                    ..base_uniforms
                };
                batch_len += 1;

                // Vertical pass: scratch_a -> scratch_b (clamped strictly to Pass 1's half-res scissor).
                let v_slot = batch_len as u32;
                batch[batch_len] = BlurUniforms {
                    output_and_style: [scratch_w as f32, scratch_h as f32, corner_radius, opacity],
                    blur_params: [0.0, step_uv_y, tap_count as f32, center_weight],
                    uv_bounds: scissor_to_uv_bounds(scissor_h_half, scratch_w, scratch_h),
                    taps: packed_taps,
                    ..base_uniforms
                };
                batch_len += 1;

                // Composite pass: scratch_b -> target_view (full-res SDF clip, clamped to Pass 2's
                // written half-res scissor).
                let c_slot = batch_len as u32;
                batch[batch_len] = BlurUniforms {
                    uv_bounds: scissor_to_uv_bounds(scissor_v_half, scratch_w, scratch_h),
                    ..base_uniforms
                };
                batch_len += 1;

                stats.blur_passes_executed = 2;
                stats.total_blur_pixels =
                    u64::from(scissor_h_half[2]) * u64::from(scissor_h_half[3]);
                blur_plan = Some(BlurPlan {
                    scissor_h_half,
                    scissor_v_half,
                    scissor_c_full,
                    h_slot,
                    v_slot,
                    c_slot,
                    cached_source_idx,
                    transient_source_bg,
                });
            }
        }

        let shadow_slot = if shadow_scissor.is_some() {
            let s_slot = batch_len as u32;
            batch[batch_len] = base_uniforms;
            batch_len += 1;
            Some(s_slot)
        } else {
            None
        };

        if batch_len == 0 {
            return Ok(stats);
        }

        // Single batched `queue.write_buffer` upload for all passes in this region.
        let base_offset =
            shared.write_uniform_batch(ctx.device(), ctx.queue(), &batch[..batch_len]);
        let stride = shared.uniform_stride;
        let Some(pipes) = shared.pipelines.get(&target_format) else {
            return Err(GpuError::ShaderCompile(format!(
                "backdrop blur pipelines missing for format {target_format:?}"
            )));
        };

        // 1. Separable 2-pass half-res Gaussian blur (`scene_source` -> `scratch_a` -> `scratch_b`).
        if let Some(ref plan) = blur_plan {
            let Some(scratch) = self.scratch.as_ref() else {
                return Err(GpuError::ShaderCompile(
                    "backdrop blur scratch targets missing after allocation".to_owned(),
                ));
            };
            let scene_bg = match (plan.cached_source_idx, plan.transient_source_bg.as_ref()) {
                (Some(idx), _) => &shared.source_bind_groups[idx].bind_group,
                (None, Some(bg)) => bg,
                (None, None) => {
                    return Err(GpuError::ShaderCompile(
                        "backdrop blur scene source bind group missing".to_owned(),
                    ));
                }
            };
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-blur-h",
                &scratch.view_a,
                &pipes.blur_pipeline,
                &shared.uniform_bind_group,
                base_offset + plan.h_slot * stride,
                Some(scene_bg),
                plan.scissor_h_half,
            );
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-blur-v",
                &scratch.view_b,
                &pipes.blur_pipeline,
                &shared.uniform_bind_group,
                base_offset + plan.v_slot * stride,
                Some(&scratch.bind_group_a),
                plan.scissor_v_half,
            );
        }

        // 2. Analytical full-res soft drop shadow pass onto `target_view`.
        if let (Some(scissor_s), Some(s_slot)) = (shadow_scissor, shadow_slot) {
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-drop-shadow",
                target_view,
                &pipes.shadow_pipeline,
                &shared.uniform_bind_group,
                base_offset + s_slot * stride,
                None,
                scissor_s,
            );
            stats.shadow_passes_executed = 1;
        }

        // 3. Full-res rounded-SDF frosted-glass composite pass (`scratch_b` -> `target_view`).
        if let Some(ref plan) = blur_plan {
            let Some(scratch) = self.scratch.as_ref() else {
                return Err(GpuError::ShaderCompile(
                    "backdrop blur scratch targets missing during composite".to_owned(),
                ));
            };
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-blur-composite",
                target_view,
                &pipes.composite_pipeline,
                &shared.uniform_bind_group,
                base_offset + plan.c_slot * stride,
                Some(&scratch.bind_group_b),
                plan.scissor_c_full,
            );
        }

        Ok(stats)
    }

    /// Encodes backdrop blur and/or drop shadows for all `regions` in order into `encoder`,
    /// returning aggregated [`BlurPassStats`].
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::InvalidDimensions`] under the same
    /// conditions as [`Self::encode_region_backdrop`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors encode_region_backdrop signature for batched single-pass CommandEncoder encoding"
    )]
    pub fn encode_regions_backdrop(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        regions: &[BackdropBlurRegion],
    ) -> Result<BlurPassStats, GpuError> {
        self.encode_regions_backdrop_cached(
            ctx,
            encoder,
            scene_source_view,
            None,
            target_view,
            target_format,
            output_size,
            regions,
        )
    }

    /// Encodes backdrop blur and/or drop shadows for all `regions` in order into `encoder`,
    /// caching the `scene_source_view` `wgpu::BindGroup` when `scene_source_key` is
    /// `Some((source_id, generation))`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::InvalidDimensions`] under the same
    /// conditions as [`Self::encode_region_backdrop_cached`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors encode_region_backdrop_cached signature for batched multi-region encoding"
    )]
    pub fn encode_regions_backdrop_cached(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        scene_source_key: Option<(u64, u64)>,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        regions: &[BackdropBlurRegion],
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let mut total = BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        };
        for region in regions {
            let region_stats = self.encode_region_backdrop_cached(
                ctx,
                encoder,
                scene_source_view,
                scene_source_key,
                target_view,
                target_format,
                output_size,
                region,
            )?;
            total.accumulate(region_stats);
        }
        Ok(total)
    }

    /// Encodes scissor-clipped frosted-glass backdrop blur and/or drop shadow for a logical-space
    /// `region` on an output with logical dimensions `logical_size`, physical pixel target
    /// `output_size`, fractional `output_scale`, and orientation `output_transform`.
    ///
    /// Transforms region bounds, corner radius, blur halo radius, drop-shadow offset/spread, and
    /// `set_scissor_rect` clamping into physical rotated/scaled target space via
    /// [`BackdropBlurRegion::to_physical_transformed`].
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::InvalidDimensions`] under the same
    /// conditions as [`Self::encode_region_backdrop_cached`].
    #[expect(
        clippy::too_many_arguments,
        reason = "extends encode_region_backdrop_cached with output logical size, fractional scale, and orientation transform"
    )]
    pub fn encode_region_backdrop_transformed(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        scene_source_key: Option<(u64, u64)>,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        logical_size: [f32; 2],
        output_scale: f32,
        output_transform: OutputTransform,
        region: &BackdropBlurRegion,
    ) -> Result<BlurPassStats, GpuError> {
        let phys_region = region.to_physical_transformed(
            logical_size,
            output_size,
            output_scale,
            output_transform,
        );
        self.encode_region_backdrop_cached(
            ctx,
            encoder,
            scene_source_view,
            scene_source_key,
            target_view,
            target_format,
            output_size,
            &phys_region,
        )
    }

    /// Encodes backdrop blur and/or drop shadows for all logical-space `regions` in order under
    /// `logical_size`, `output_scale`, and `output_transform`, returning aggregated
    /// [`BlurPassStats`].
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::InvalidDimensions`] under the same
    /// conditions as [`Self::encode_regions_backdrop_cached`].
    #[expect(
        clippy::too_many_arguments,
        reason = "extends encode_regions_backdrop_cached with output logical size, fractional scale, and orientation transform"
    )]
    pub fn encode_regions_backdrop_transformed(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        scene_source_key: Option<(u64, u64)>,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        logical_size: [f32; 2],
        output_scale: f32,
        output_transform: OutputTransform,
        regions: &[BackdropBlurRegion],
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let mut total = BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        };
        for region in regions {
            let region_stats = self.encode_region_backdrop_transformed(
                ctx,
                encoder,
                scene_source_view,
                scene_source_key,
                target_view,
                target_format,
                output_size,
                logical_size,
                output_scale,
                output_transform,
                region,
            )?;
            total.accumulate(region_stats);
        }
        Ok(total)
    }

    /// Ensures a per-panel cached blurred backdrop (and optional analytical drop shadow) texture
    /// is up to date for `key` under `(target_format, output_size, phys_region, content_fingerprint)`.
    ///
    /// - **Cache hit**: executes **zero** GPU blur/shadow passes and returns
    ///   `Ok((Some(quad), stats))` with `stats.backdrop_cache_hits == 1`.
    /// - **Cache miss**: encodes the scissor-clipped separable Gaussian blur (`scene_source_view ->
    ///   scratch_a -> scratch_b`, only when `phys_region.blur_px > 0`) and renders the rounded-SDF
    ///   tinted glass and/or analytical drop shadow into a cropped per-panel `wgpu::Texture` sized
    ///   tightly to the panel's physical composite/shadow bounds, reusing the existing texture in
    ///   place whenever dimensions and format match. Returns `Ok((Some(quad), stats))` with
    ///   `stats.backdrop_cache_misses == 1` so the caller can composite `quad` via
    ///   [`crate::SceneItem::PhysicalTexturedQuad`] inside [`crate::SceneCompositor`].
    /// - If `phys_region` needs neither blur nor shadow (or is completely off-screen), evicts any
    ///   stale cached entry for `key` and returns `Ok((None, stats))`.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `output_size.0 == 0 || output_size.1 == 0`.
    #[expect(
        clippy::too_many_arguments,
        reason = "per-panel cached backdrop update threads host context, encoder, cache key, scene source, format, size, physical region, and fingerprint"
    )]
    pub fn update_cached_backdrop(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        key: BackdropCacheKey,
        scene_source_view: &wgpu::TextureView,
        scene_source_key: Option<(u64, u64)>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        phys_region: &BackdropBlurRegion,
        content_fingerprint: BackdropContentFingerprint,
    ) -> Result<(Option<CachedBackdropQuad>, BlurPassStats), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let mut stats = BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        };

        let signature = CachedRegionSignature::from_region(
            output_size,
            target_format,
            phys_region,
            content_fingerprint,
        );
        if let Some(entry) = self.cached_panels.get(&key)
            && entry.signature == signature
        {
            stats.backdrop_cache_hits = 1;
            return Ok((
                Some(CachedBackdropQuad {
                    key,
                    phys_rect: entry.phys_rect,
                    generation: entry.generation,
                }),
                stats,
            ));
        }

        let panel_visible = compute_scissor_rect(phys_region.rect, 0, out_w, out_h).is_some();
        let wants_blur = phys_region.blur_px > 0 && panel_visible;
        let has_visible_surface = phys_region.blur_px > 0 || phys_region.opacity_u8 > 0;
        let shadow_scissor = if has_visible_surface {
            compute_shadow_scissor(phys_region, out_w, out_h)
        } else {
            None
        };
        let wants_shadow = shadow_scissor.is_some();

        if !wants_blur && !wants_shadow {
            self.cached_panels.remove(&key);
            return Ok((None, stats));
        }

        let blur_scissor_c = if wants_blur {
            compute_scissor_rect(phys_region.rect, 1, out_w, out_h)
        } else {
            None
        };

        let Some(cached_rect) = union_optional_scissors(blur_scissor_c, shadow_scissor) else {
            self.cached_panels.remove(&key);
            return Ok((None, stats));
        };

        let shared = self.shared.get_or_insert_with(|| SharedResources::new(ctx));
        shared.ensure_format_pipelines(ctx.device(), target_format);

        let opacity = f32::from(phys_region.opacity_u8) / 255.0;
        let shadow_opacity = if phys_region.blur_px > 0 {
            1.0
        } else {
            opacity
        };
        let corner_radius = if phys_region.corner_radius_px.is_finite() {
            phys_region.corner_radius_px.max(0.0)
        } else {
            0.0
        };
        let shadow_offset = [
            if phys_region.shadow_offset[0].is_finite() {
                phys_region.shadow_offset[0]
            } else {
                0.0
            },
            if phys_region.shadow_offset[1].is_finite() {
                phys_region.shadow_offset[1]
            } else {
                0.0
            },
        ];
        let shadow_radius = if phys_region.shadow_radius_px.is_finite() {
            phys_region
                .shadow_radius_px
                .clamp(0.0, MAX_SHADOW_RADIUS_PX)
        } else {
            0.0
        };

        let target_is_srgb = target_format.is_srgb();
        let sanitized_tint = sanitize_color_for_target(phys_region.tint_rgba, target_is_srgb);
        let sanitized_shadow = sanitize_color_for_target(phys_region.shadow_color, target_is_srgb);

        let origin_x = cached_rect[0] as f32;
        let origin_y = cached_rect[1] as f32;

        // Uniforms for passes targeting the cropped `cached_tex` (shifted so `(0, 0)` corresponds
        // to physical framebuffer pixel `(cached_rect[0], cached_rect[1])`).
        let cached_base_uniforms = BlurUniforms {
            rect: [
                phys_region.rect.x - origin_x,
                phys_region.rect.y - origin_y,
                phys_region.rect.width,
                phys_region.rect.height,
            ],
            output_and_style: [out_w as f32, out_h as f32, corner_radius, opacity],
            blur_params: [origin_x, origin_y, 0.0, 1.0],
            uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
            tint_rgba: sanitized_tint,
            shadow_params: [
                shadow_offset[0],
                shadow_offset[1],
                shadow_radius,
                shadow_opacity,
            ],
            shadow_color: sanitized_shadow,
            taps: [[0.0; 4]; 8],
        };

        struct CachedBlurPlan {
            scissor_h_half: [u32; 4],
            scissor_v_half: [u32; 4],
            local_scissor_c: [u32; 4],
            h_slot: u32,
            v_slot: u32,
            c_slot: u32,
            cached_source_idx: Option<usize>,
            transient_source_bg: Option<wgpu::BindGroup>,
        }

        let mut batch = [BlurUniforms::zeroed(); 4];
        let mut batch_len = 0_usize;
        let mut blur_plan: Option<CachedBlurPlan> = None;

        if wants_blur && let Some(scissor_c_full) = blur_scissor_c {
            let blur_radius = phys_region.blur_px.min(MAX_BLUR_RADIUS_PX);
            let blur_sigma = (blur_radius as f32 * 0.5).max(0.75);
            let scratch_w = out_w.div_ceil(2).max(1);
            let scratch_h = out_h.div_ceil(2).max(1);
            let half_radius = blur_radius.div_ceil(2).clamp(1, 32);
            let half_sigma = (blur_sigma * 0.5).max(0.5);

            let scale_x = (scratch_w as f32) / (out_w as f32);
            let scale_y = (scratch_h as f32) / (out_h as f32);
            let half_rect = Rect::new(
                phys_region.rect.x * scale_x,
                phys_region.rect.y * scale_y,
                phys_region.rect.width * scale_x,
                phys_region.rect.height * scale_y,
            );

            if let (Some(scissor_h_half), Some(scissor_v_half)) = (
                compute_scissor_rect(
                    half_rect,
                    half_radius.saturating_add(1),
                    scratch_w,
                    scratch_h,
                ),
                compute_scissor_rect(half_rect, 1, scratch_w, scratch_h),
            ) {
                let need_scratch = self
                    .scratch
                    .as_ref()
                    .is_none_or(|s| !s.matches(scratch_w, scratch_h, target_format));
                if need_scratch {
                    self.scratch = Some(ScratchTargets::new(
                        ctx.device(),
                        shared,
                        scratch_w,
                        scratch_h,
                        target_format,
                    ));
                    self.scratch_allocation_count = self.scratch_allocation_count.saturating_add(1);
                }

                let (cached_source_idx, transient_source_bg) =
                    if let Some((source_id, generation)) = scene_source_key {
                        let idx = shared.get_or_create_cached_source_bind_group(
                            ctx.device(),
                            source_id,
                            generation,
                            scene_source_view,
                        );
                        (Some(idx), None)
                    } else {
                        let bg = shared.create_texture_bind_group(
                            ctx.device(),
                            scene_source_view,
                            "kylver-backdrop-blur-scene-bg",
                        );
                        shared.source_bind_group_allocations =
                            shared.source_bind_group_allocations.saturating_add(1);
                        (None, Some(bg))
                    };

                let (center_weight, tap_count, packed_taps) =
                    compute_gaussian_taps(half_radius, half_sigma);
                let step_uv_x = 1.0 / (scratch_w as f32);
                let step_uv_y = 1.0 / (scratch_h as f32);

                let h_slot = batch_len as u32;
                batch[batch_len] = BlurUniforms {
                    rect: [
                        phys_region.rect.x,
                        phys_region.rect.y,
                        phys_region.rect.width,
                        phys_region.rect.height,
                    ],
                    output_and_style: [scratch_w as f32, scratch_h as f32, corner_radius, opacity],
                    blur_params: [step_uv_x, 0.0, tap_count as f32, center_weight],
                    uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
                    taps: packed_taps,
                    ..cached_base_uniforms
                };
                batch_len += 1;

                let v_slot = batch_len as u32;
                batch[batch_len] = BlurUniforms {
                    rect: [
                        phys_region.rect.x,
                        phys_region.rect.y,
                        phys_region.rect.width,
                        phys_region.rect.height,
                    ],
                    output_and_style: [scratch_w as f32, scratch_h as f32, corner_radius, opacity],
                    blur_params: [0.0, step_uv_y, tap_count as f32, center_weight],
                    uv_bounds: scissor_to_uv_bounds(scissor_h_half, scratch_w, scratch_h),
                    taps: packed_taps,
                    ..cached_base_uniforms
                };
                batch_len += 1;

                let c_slot = batch_len as u32;
                batch[batch_len] = BlurUniforms {
                    uv_bounds: scissor_to_uv_bounds(scissor_v_half, scratch_w, scratch_h),
                    ..cached_base_uniforms
                };
                batch_len += 1;

                stats.blur_passes_executed = 2;
                stats.total_blur_pixels =
                    u64::from(scissor_h_half[2]) * u64::from(scissor_h_half[3]);
                blur_plan = Some(CachedBlurPlan {
                    scissor_h_half,
                    scissor_v_half,
                    local_scissor_c: [
                        scissor_c_full[0].saturating_sub(cached_rect[0]),
                        scissor_c_full[1].saturating_sub(cached_rect[1]),
                        scissor_c_full[2],
                        scissor_c_full[3],
                    ],
                    h_slot,
                    v_slot,
                    c_slot,
                    cached_source_idx,
                    transient_source_bg,
                });
            }
        }

        let shadow_slot = if shadow_scissor.is_some() {
            let s_slot = batch_len as u32;
            batch[batch_len] = cached_base_uniforms;
            batch_len += 1;
            Some(s_slot)
        } else {
            None
        };

        if batch_len == 0 {
            self.cached_panels.remove(&key);
            return Ok((None, stats));
        }

        // Reuse existing per-panel texture in-place when dimensions and format match; reallocate
        // only on first populate or size/format change.
        let cached_w = cached_rect[2].max(1);
        let cached_h = cached_rect[3].max(1);
        let needs_alloc = self
            .cached_panels
            .get(&key)
            .is_none_or(|e| !e.matches_backing(cached_w, cached_h, target_format));
        if needs_alloc {
            let entry =
                CachedPanelBackdrop::new(ctx.device(), cached_rect, target_format, signature);
            self.cached_panels.insert(key, entry);
            self.cached_backdrop_allocation_count =
                self.cached_backdrop_allocation_count.saturating_add(1);
        } else if let Some(entry) = self.cached_panels.get_mut(&key) {
            entry.phys_rect = cached_rect;
            entry.signature = signature;
        }

        let base_offset =
            shared.write_uniform_batch(ctx.device(), ctx.queue(), &batch[..batch_len]);
        let stride = shared.uniform_stride;
        let Some(pipes) = shared.pipelines.get(&target_format) else {
            return Err(GpuError::ShaderCompile(format!(
                "backdrop blur pipelines missing for format {target_format:?}"
            )));
        };

        // 1. Separable 2-pass half-res Gaussian blur (`scene_source` -> `scratch_a` -> `scratch_b`).
        if let Some(ref plan) = blur_plan {
            let Some(scratch) = self.scratch.as_ref() else {
                return Err(GpuError::ShaderCompile(
                    "backdrop blur scratch targets missing after allocation".to_owned(),
                ));
            };
            let scene_bg = match (plan.cached_source_idx, plan.transient_source_bg.as_ref()) {
                (Some(idx), _) => &shared.source_bind_groups[idx].bind_group,
                (None, Some(bg)) => bg,
                (None, None) => {
                    return Err(GpuError::ShaderCompile(
                        "backdrop blur scene source bind group missing".to_owned(),
                    ));
                }
            };
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-blur-h",
                &scratch.view_a,
                &pipes.blur_pipeline,
                &shared.uniform_bind_group,
                base_offset + plan.h_slot * stride,
                Some(scene_bg),
                plan.scissor_h_half,
            );
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-blur-v",
                &scratch.view_b,
                &pipes.blur_pipeline,
                &shared.uniform_bind_group,
                base_offset + plan.v_slot * stride,
                Some(&scratch.bind_group_a),
                plan.scissor_v_half,
            );
        }

        let Some(cached_entry) = self.cached_panels.get(&key) else {
            return Err(GpuError::ShaderCompile(
                "cached panel backdrop entry missing after allocation".to_owned(),
            ));
        };

        let mut cleared_cached_target = false;

        // 2. Analytical soft drop shadow pass into `cached_entry.view` (clearing to transparent).
        if let (Some(scissor_s), Some(s_slot)) = (shadow_scissor, shadow_slot) {
            let local_scissor_s = [
                scissor_s[0].saturating_sub(cached_rect[0]),
                scissor_s[1].saturating_sub(cached_rect[1]),
                scissor_s[2],
                scissor_s[3],
            ];
            encode_fullscreen_pass_with_load(
                encoder,
                "kylver-backdrop-cached-shadow",
                &cached_entry.view,
                &pipes.shadow_pipeline,
                &shared.uniform_bind_group,
                base_offset + s_slot * stride,
                None,
                local_scissor_s,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            cleared_cached_target = true;
            stats.shadow_passes_executed = 1;
        }

        // 3. Rounded-SDF frosted-glass composite pass (`scratch_b` -> `cached_entry.view`).
        if let Some(ref plan) = blur_plan {
            let Some(scratch) = self.scratch.as_ref() else {
                return Err(GpuError::ShaderCompile(
                    "backdrop blur scratch targets missing during cached composite".to_owned(),
                ));
            };
            let load_op = if cleared_cached_target {
                wgpu::LoadOp::Load
            } else {
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
            };
            encode_fullscreen_pass_with_load(
                encoder,
                "kylver-backdrop-cached-composite",
                &cached_entry.view,
                &pipes.composite_pipeline,
                &shared.uniform_bind_group,
                base_offset + plan.c_slot * stride,
                Some(&scratch.bind_group_b),
                plan.local_scissor_c,
                load_op,
            );
        }

        stats.backdrop_cache_misses = 1;
        Ok((
            Some(CachedBackdropQuad {
                key,
                phys_rect: cached_entry.phys_rect,
                generation: cached_entry.generation,
            }),
            stats,
        ))
    }

    /// Convenience wrapper around [`Self::update_cached_backdrop`] transforming a logical-space
    /// `region` via [`BackdropBlurRegion::to_physical_transformed`].
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::InvalidDimensions`] under the same
    /// conditions as [`Self::update_cached_backdrop`].
    #[expect(
        clippy::too_many_arguments,
        reason = "extends update_cached_backdrop with output logical size, fractional scale, and orientation transform"
    )]
    pub fn update_cached_backdrop_transformed(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        key: BackdropCacheKey,
        scene_source_view: &wgpu::TextureView,
        scene_source_key: Option<(u64, u64)>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        logical_size: [f32; 2],
        output_scale: f32,
        output_transform: OutputTransform,
        region: &BackdropBlurRegion,
        content_fingerprint: BackdropContentFingerprint,
    ) -> Result<(Option<CachedBackdropQuad>, BlurPassStats), GpuError> {
        let phys_region = region.to_physical_transformed(
            logical_size,
            output_size,
            output_scale,
            output_transform,
        );
        self.update_cached_backdrop(
            ctx,
            encoder,
            key,
            scene_source_view,
            scene_source_key,
            target_format,
            output_size,
            &phys_region,
            content_fingerprint,
        )
    }
}

fn sanitize_unit_f32(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn srgb_channel_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn sanitize_color_for_target(rgba: [f32; 4], target_is_srgb: bool) -> [f32; 4] {
    let r = sanitize_unit_f32(rgba[0]);
    let g = sanitize_unit_f32(rgba[1]);
    let b = sanitize_unit_f32(rgba[2]);
    let a = sanitize_unit_f32(rgba[3]);
    if target_is_srgb {
        [
            srgb_channel_to_linear(r),
            srgb_channel_to_linear(g),
            srgb_channel_to_linear(b),
            a,
        ]
    } else {
        [r, g, b, a]
    }
}

fn compute_shadow_scissor(
    region: &BackdropBlurRegion,
    output_w: u32,
    output_h: u32,
) -> Option<[u32; 4]> {
    if !region.shadow_radius_px.is_finite()
        || region.shadow_radius_px <= 0.0
        || sanitize_unit_f32(region.shadow_color[3]) <= 0.0
        || !region.shadow_offset[0].is_finite()
        || !region.shadow_offset[1].is_finite()
    {
        return None;
    }

    let clamped_radius = region.shadow_radius_px.min(MAX_SHADOW_RADIUS_PX);
    let shadow_halo = (3.0 * clamped_radius).ceil() as u32;
    let shadow_rect = Rect::new(
        region.rect.x + region.shadow_offset[0],
        region.rect.y + region.shadow_offset[1],
        region.rect.width,
        region.rect.height,
    );
    compute_scissor_rect(shadow_rect, shadow_halo, output_w, output_h)
}

fn scissor_to_uv_bounds(scissor: [u32; 4], out_w: u32, out_h: u32) -> [f32; 4] {
    let w = out_w as f32;
    let h = out_h as f32;
    let min_x = (scissor[0] as f32 + 0.5) / w;
    let min_y = (scissor[1] as f32 + 0.5) / h;
    let max_x = ((scissor[0] + scissor[2]) as f32 - 0.5).max(scissor[0] as f32 + 0.5) / w;
    let max_y = ((scissor[1] + scissor[3]) as f32 - 0.5).max(scissor[1] as f32 + 0.5) / h;
    [min_x, min_y, max_x, max_y]
}

fn union_optional_scissors(a: Option<[u32; 4]>, b: Option<[u32; 4]>) -> Option<[u32; 4]> {
    match (a, b) {
        (Some(sa), Some(sb)) => {
            let x0 = sa[0].min(sb[0]);
            let y0 = sa[1].min(sb[1]);
            let x1 = sa[0].saturating_add(sa[2]).max(sb[0].saturating_add(sb[2]));
            let y1 = sa[1].saturating_add(sa[3]).max(sb[1].saturating_add(sb[3]));
            (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
        }
        (Some(s), None) | (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper factoring out scissor-clipped fullscreen render pass encoding"
)]
fn encode_fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &'static str,
    color_view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    uniform_bind_group: &wgpu::BindGroup,
    uniform_offset: u32,
    texture_bind_group: Option<&wgpu::BindGroup>,
    scissor: [u32; 4],
) {
    encode_fullscreen_pass_with_load(
        encoder,
        label,
        color_view,
        pipeline,
        uniform_bind_group,
        uniform_offset,
        texture_bind_group,
        scissor,
        wgpu::LoadOp::Load,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper factoring out scissor-clipped fullscreen render pass encoding with explicit load op"
)]
fn encode_fullscreen_pass_with_load(
    encoder: &mut wgpu::CommandEncoder,
    label: &'static str,
    color_view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    uniform_bind_group: &wgpu::BindGroup,
    uniform_offset: u32,
    texture_bind_group: Option<&wgpu::BindGroup>,
    scissor: [u32; 4],
    load: wgpu::LoadOp<wgpu::Color>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        occlusion_query_set: None,
        timestamp_writes: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
    pass.set_bind_group(0, uniform_bind_group, &[uniform_offset]);
    if let Some(tex_bg) = texture_bind_group {
        pass.set_bind_group(1, tex_bg, &[]);
    }
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use kylver_core::Rect;
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_tokens::{Rgba, SurfaceEffectsTokens, TransparencyTokens};

    use super::{BackdropBlurPipeline, BackdropBlurRegion, BlurPassStats, compute_scissor_rect};
    use crate::capture_readback::{AsyncCaptureReadback, CaptureCropRect};
    use crate::device::VulkanHostContext;
    use crate::error::GpuError;

    fn create_scene_texture(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-blur-scene"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba_pixels,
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
        (texture, view)
    }

    /// Generates a crisp high-contrast vertical stripe / checkerboard RGBA8 pattern (`0` and `255`).
    fn make_vertical_stripe_rgba(width: u32, height: u32, stripe_width: u32) -> Vec<u8> {
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let v = if (x / stripe_width).is_multiple_of(2) {
                    255_u8
                } else {
                    0_u8
                };
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = v;
                rgba[idx + 1] = v;
                rgba[idx + 2] = v;
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    fn make_solid_rgba(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            rgba.extend_from_slice(&color);
        }
        rgba
    }

    fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    #[test]
    fn compute_scissor_rect_clamps_handles_offscreen_and_degenerate_inputs() {
        // Basic centered rect with halo
        assert_eq!(
            compute_scissor_rect(Rect::new(64.0, 64.0, 128.0, 128.0), 12, 256, 256),
            Some([52, 52, 152, 152])
        );

        // Edge clamping at (0, 0) and (output_w, output_h)
        assert_eq!(
            compute_scissor_rect(Rect::new(4.0, 4.0, 40.0, 30.0), 16, 256, 256),
            Some([0, 0, 60, 50])
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(230.0, 220.0, 50.0, 50.0), 16, 256, 256),
            Some([214, 204, 42, 52])
        );

        // PoC P1 #2: 360x456 Control Center card at 4K touches ~2% of screen pixels
        let scissor_4k = compute_scissor_rect(Rect::new(100.0, 40.0, 360.0, 456.0), 16, 3840, 2160)
            .expect("4K scissor");
        let stats = BlurPassStats {
            blur_passes_executed: 2,
            shadow_passes_executed: 0,
            total_blur_pixels: u64::from(scissor_4k[2]) * u64::from(scissor_4k[3]),
            output_pixels: 3840 * 2160,
            ..BlurPassStats::default()
        };
        assert!(
            stats.blur_coverage_ratio() < 0.03,
            "4K floating card scissor coverage should stay under 3%, got {:.4}",
            stats.blur_coverage_ratio()
        );

        // Off-screen and degenerate cases return None
        assert_eq!(
            compute_scissor_rect(Rect::new(300.0, 300.0, 40.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(-100.0, 0.0, 40.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(10.0, 10.0, 0.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(10.0, 10.0, 40.0, -5.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(f32::NAN, 10.0, 40.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(10.0, 10.0, 40.0, 40.0), 12, 0, 256),
            None
        );
    }

    #[test]
    fn region_from_tokens_respects_frosted_glass_toggle() {
        let rect = Rect::new(10.0, 20.0, 300.0, 200.0);
        let glass = PanelGlassSpec {
            blur_px: 16,
            opacity_u8: 220,
        };
        let mut transparency = TransparencyTokens::dark_default();
        let effects = SurfaceEffectsTokens::dark_default();

        let enabled = BackdropBlurRegion::from_tokens(
            rect,
            12.0,
            glass,
            &transparency,
            &effects,
            Rgba::from_rgba8(20, 24, 32, 80),
            Rgba::from_rgba8(0, 0, 0, 140),
        );
        assert_eq!(enabled.blur_px, 16);
        assert_eq!(enabled.opacity_u8, 220);
        assert!((enabled.shadow_radius_px - effects.shadow_blur).abs() < f32::EPSILON);

        transparency.frosted_glass = false;
        let disabled = BackdropBlurRegion::from_tokens(
            rect,
            12.0,
            glass,
            &transparency,
            &effects,
            Rgba::from_rgba8(20, 24, 32, 80),
            Rgba::from_rgba8(0, 0, 0, 140),
        );
        assert_eq!(disabled.blur_px, 0);
    }

    #[test]
    fn blur_px_zero_executes_zero_passes_and_allocates_zero_scratch_textures() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();
        assert!(!pipeline.has_scratch_textures());
        assert_eq!(pipeline.scratch_allocation_count(), 0);

        let w = 128_u32;
        let h = 128_u32;
        let pixels = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &pixels);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &pixels);

        let region = BackdropBlurRegion {
            rect: Rect::new(32.0, 32.0, 64.0, 64.0),
            corner_radius_px: 12.0,
            blur_px: 0,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-zero-blur"),
            });
        let stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode zero blur");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 0);
        assert_eq!(stats.shadow_passes_executed, 0);
        assert_eq!(stats.total_blur_pixels, 0);
        assert_eq!(stats.output_pixels, u64::from(w) * u64::from(h));
        assert!(
            !pipeline.has_scratch_textures(),
            "blur_px == 0 must allocate zero scratch textures"
        );
        assert_eq!(pipeline.scratch_allocation_count(), 0);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback zero-blur target");
        assert_eq!(
            captured.rgba, pixels,
            "zero-blur pass must leave target pixels untouched"
        );
    }

    #[test]
    fn scissor_clipped_backdrop_blur_blurs_inside_rounded_rect_and_leaves_outside_crisp() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 256_u32;
        // 4px alternating pure white (255) and pure black (0) vertical stripes.
        let original = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        let region = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 16.0,
            blur_px: 12,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-backdrop-blur"),
            });
        let stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode backdrop blur");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 2);
        assert_eq!(stats.shadow_passes_executed, 0);
        assert_eq!(stats.output_pixels, 256 * 256);
        // Half-res scratch (128×128): half_rect=(32,32,64,64), half_radius=6, pad=7 -> 78×78 (~3.8× fewer pixels than 152×152).
        assert_eq!(stats.total_blur_pixels, 78 * 78);
        assert!(pipeline.has_scratch_textures());
        assert_eq!(
            pipeline.scratch_dimensions(),
            Some((w.div_ceil(2), h.div_ceil(2)))
        );
        assert_eq!(pipeline.scratch_allocation_count(), 1);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback blurred target");

        // 1. Every pixel strictly OUTSIDE the bounding rect [64..192, 64..192] must remain 100%
        //    crisp & identical to the original high-contrast stripes (proving scissor clipping &
        //    SDF masking).
        for y in 0..h {
            for x in 0..w {
                if !(64..192).contains(&x) || !(64..192).contains(&y) {
                    assert_eq!(
                        pixel_at(&captured.rgba, w, x, y),
                        pixel_at(&original, w, x, y),
                        "pixel ({x}, {y}) outside panel rect must remain 100% crisp and untouched"
                    );
                }
            }
        }

        // 2. Pixels in the cut-off rounded corner triangles (inside [64..192]^2 bounding box but
        //    outside the 16px rounded corner arc, e.g. (65, 65), (190, 65), (65, 190), (190, 190))
        //    must remain untouched crisp stripes!
        for &(cx, cy) in &[(65, 65), (190, 65), (65, 190), (190, 190)] {
            assert_eq!(
                pixel_at(&captured.rgba, w, cx, cy),
                pixel_at(&original, w, cx, cy),
                "rounded-corner exterior pixel ({cx}, {cy}) must be clipped cleanly by SDF"
            );
        }

        // 3. Pixels strictly INSIDE the panel rect must be measurably blurred into mid-gray
        //    intermediate values (far from pure 0 or pure 255 stripes).
        let mut interior_checked = 0_usize;
        for y in 84..172 {
            for x in 84..172 {
                let px = pixel_at(&captured.rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && (85..=170).contains(&px[1])
                        && (85..=170).contains(&px[2]),
                    "expected mid-gray blurred pixel inside panel at ({x}, {y}), got {px:?}"
                );
                interior_checked += 1;
            }
        }
        assert!(interior_checked > 5000);

        // 4. Re-encoding another frame at the same output size/format reuses scratch textures with
        //    zero additional allocations.
        let mut enc_2 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-backdrop-blur-reuse"),
            });
        let _ = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut enc_2,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("second encode reuses scratch");
        ctx.queue().submit(Some(enc_2.finish()));
        assert_eq!(
            pipeline.scratch_allocation_count(),
            1,
            "steady-state frame must reuse ping-pong scratch textures without reallocating"
        );

        // 5. Invalidate drops scratch textures cleanly.
        pipeline.invalidate();
        assert!(!pipeline.has_scratch_textures());
        assert_eq!(pipeline.scratch_dimensions(), None);
    }

    #[test]
    fn analytical_drop_shadow_darkens_outer_perimeter_smoothly_without_allocating_blur_scratch() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 256_u32;
        // Bright uniform gray backdrop so drop-shadow darkening is crystal clear.
        let base_color = [220_u8, 220, 220, 255];
        let original = make_solid_rgba(w, h, base_color);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        let region = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 12.0,
            blur_px: 0, // shadow-only: must NOT allocate blur scratch textures!
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 16.0,
            shadow_offset: [0.0, 4.0],
            shadow_color: [0.0, 0.0, 0.0, 0.75],
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-drop-shadow"),
            });
        let stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode drop shadow");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 0);
        assert_eq!(stats.shadow_passes_executed, 1);
        assert!(
            !pipeline.has_scratch_textures(),
            "shadow-only pass with blur_px == 0 must not allocate blur scratch textures"
        );

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback shadow target");

        // Interior of the panel rect is masked cleanly (unchanged from base_color).
        assert_eq!(
            pixel_at(&captured.rgba, w, 128, 128),
            base_color,
            "drop shadow must be masked cleanly outside the panel interior"
        );

        // Far outside the shadow scissor box remains completely untouched.
        assert_eq!(
            pixel_at(&captured.rgba, w, 4, 4),
            base_color,
            "far background outside shadow scissor must remain untouched"
        );

        // Just outside the bottom perimeter (offset +4px downward) must be smoothly darkened,
        // monotonically brightening as distance from the panel edge increases.
        let near = pixel_at(&captured.rgba, w, 128, 194)[0];
        let mid = pixel_at(&captured.rgba, w, 128, 202)[0];
        let far = pixel_at(&captured.rgba, w, 128, 214)[0];
        assert!(
            near < base_color[0] - 40,
            "near outer perimeter must be noticeably darkened (base={}, near={near})",
            base_color[0]
        );
        assert!(
            near < mid && mid < far && far <= base_color[0],
            "drop shadow must fall off smoothly with distance: near={near}, mid={mid}, far={far}"
        );

        // DeviceLost check
        ctx.mark_lost();
        let mut lost_enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-blur-lost"),
            });
        assert!(matches!(
            pipeline.encode_region_backdrop(
                &ctx,
                &mut lost_enc,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            ),
            Err(GpuError::DeviceLost)
        ));
    }

    #[test]
    fn multi_region_single_encoder_with_tint_and_bgra_format_switch() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 192_u32;
        let original = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        // Two distinct panels encoded into ONE CommandEncoder with different tints and blur radii:
        // verifies dynamic uniform ring offsets keep each panel's uniforms independent.
        let regions = [
            BackdropBlurRegion {
                rect: Rect::new(16.0, 24.0, 96.0, 96.0),
                corner_radius_px: 10.0,
                blur_px: 10,
                opacity_u8: 255,
                tint_rgba: [0.0, 0.2, 0.9, 0.5], // cool blue tint
                shadow_radius_px: 8.0,
                shadow_offset: [0.0, 3.0],
                shadow_color: [0.0, 0.0, 0.0, 0.5],
            },
            BackdropBlurRegion {
                rect: Rect::new(144.0, 24.0, 96.0, 96.0),
                corner_radius_px: 10.0,
                blur_px: 10,
                opacity_u8: 255,
                tint_rgba: [0.9, 0.2, 0.0, 0.5], // warm red tint
                shadow_radius_px: 8.0,
                shadow_offset: [0.0, 3.0],
                shadow_color: [0.0, 0.0, 0.0, 0.5],
            },
        ];

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-multi-region"),
            });
        let stats = pipeline
            .encode_regions_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &regions,
            )
            .expect("encode multiple regions into single encoder");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 4);
        assert_eq!(stats.shadow_passes_executed, 2);
        assert_eq!(pipeline.scratch_allocation_count(), 1);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback multi-region target");

        // Left panel interior must be blue-tinted (B significantly greater than R).
        let left_px = pixel_at(&captured.rgba, w, 64, 72);
        assert!(
            left_px[2] > left_px[0].saturating_add(60),
            "left panel must preserve blue tint in shared encoder, got {left_px:?}"
        );

        // Right panel interior must be red-tinted (R significantly greater than B).
        let right_px = pixel_at(&captured.rgba, w, 192, 72);
        assert!(
            right_px[0] > right_px[2].saturating_add(60),
            "right panel must preserve red tint in shared encoder, got {right_px:?}"
        );

        // Switching target format to Bgra8Unorm lazily compiles Bgra8Unorm pipelines and
        // reallocates scratch targets for the new format cleanly.
        let bgra_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-blur-bgra"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bgra_view = bgra_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut bgra_enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-blur-bgra-enc"),
            });
        let bgra_stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut bgra_enc,
                &bgra_view,
                &bgra_view,
                wgpu::TextureFormat::Bgra8Unorm,
                (w, h),
                &regions[0],
            )
            .expect("encode Bgra8Unorm region");
        ctx.queue().submit(Some(bgra_enc.finish()));
        assert_eq!(bgra_stats.blur_passes_executed, 2);
        assert_eq!(pipeline.scratch_allocation_count(), 2);
    }

    #[test]
    fn clear_frosted_glass_zero_opacity_and_partial_opacity_avoid_sharp_ghosting() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 256_u32;
        let original = make_vertical_stripe_rgba(w, h, 4);

        // 1. Clear frosted glass: blur_px > 0 && opacity_u8 == 0 with a strong red tint_rgba.
        //    Must still run blur (full SDF coverage) with ZERO tint applied, and still cast its
        //    drop shadow around the visible glass silhouette.
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);
        let clear_glass = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 12.0,
            blur_px: 12,
            opacity_u8: 0,
            tint_rgba: [1.0, 0.0, 0.0, 1.0],
            shadow_radius_px: 12.0,
            shadow_offset: [0.0, 4.0],
            shadow_color: [0.0, 0.0, 0.0, 0.75],
        };

        let mut enc_1 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-clear-frosted-glass"),
            });
        let stats_1 = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut enc_1,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &clear_glass,
            )
            .expect("encode clear frosted glass");
        ctx.queue().submit(Some(enc_1.finish()));

        assert_eq!(stats_1.blur_passes_executed, 2);
        assert_eq!(stats_1.shadow_passes_executed, 1);

        let mut readback = AsyncCaptureReadback::new();
        let cap_1 = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback clear frosted glass");

        // Interior must be neutral mid-gray (blurred stripes with ZERO red tint!).
        for y in 90..166 {
            for x in 90..166 {
                let px = pixel_at(&cap_1.rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && px[0].abs_diff(px[1]) <= 2
                        && px[1].abs_diff(px[2]) <= 2,
                    "clear frosted glass at ({x}, {y}) must be neutral blurred gray with zero tint, got {px:?}"
                );
            }
        }
        // Far exterior remains crisp untouched stripes.
        assert_eq!(pixel_at(&cap_1.rgba, w, 4, 4), pixel_at(&original, w, 4, 4));
        // Outer perimeter on a white stripe right below the glass must be darkened by the shadow.
        let white_x = 128_u32; // 128 / 4 = 32 (even => white 255)
        assert_eq!(pixel_at(&original, w, white_x, 194)[0], 255);
        let shadowed_px = pixel_at(&cap_1.rgba, w, white_x, 194);
        assert!(
            shadowed_px[0] < 210,
            "clear frosted glass drop shadow must darken outer perimeter, got {shadowed_px:?}"
        );

        // 2. Partial opacity (opacity_u8 = 128) must composite blurred backdrop at full SDF
        //    coverage with NO sharp-behind-blur ghosting!
        let (target_tex_2, target_view_2) = create_scene_texture(&ctx, w, h, &original);
        let partial_glass = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 12.0,
            blur_px: 12,
            opacity_u8: 128,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };
        pipeline.begin_frame();
        let mut enc_2 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-partial-opacity-no-ghost"),
            });
        let _ = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut enc_2,
                &scene_view,
                &target_view_2,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &partial_glass,
            )
            .expect("encode partial opacity glass");
        ctx.queue().submit(Some(enc_2.finish()));
        let cap_2 = readback
            .read_region_sync(
                &ctx,
                &target_tex_2,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback partial opacity glass");

        // Compare an interior pixel over a black stripe vs adjacent white stripe: if sharp
        // background were ghosting through at 50%, they'd differ by ~127! At full SDF coverage
        // they stay smoothly blurred near 128.
        let over_white = pixel_at(&cap_2.rgba, w, 128, 128)[0];
        let over_black = pixel_at(&cap_2.rgba, w, 132, 128)[0];
        assert!(
            over_white.abs_diff(over_black) <= 10,
            "partial opacity_u8 must not ghost sharp stripes behind blur: white_col={over_white}, black_col={over_black}"
        );

        // 3. Invisible non-blurred region (blur_px == 0 && opacity_u8 == 0) executes 0 passes.
        let mut fresh = BackdropBlurPipeline::new();
        let invisible = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 12.0,
            blur_px: 0,
            opacity_u8: 0,
            tint_rgba: [1.0, 0.0, 0.0, 1.0],
            shadow_radius_px: 12.0,
            shadow_offset: [0.0, 4.0],
            shadow_color: [0.0, 0.0, 0.0, 0.75],
        };
        let mut enc_3 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-invisible-region"),
            });
        let stats_3 = fresh
            .encode_region_backdrop(
                &ctx,
                &mut enc_3,
                &scene_view,
                &target_view_2,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &invisible,
            )
            .expect("encode invisible region");
        ctx.queue().submit(Some(enc_3.finish()));
        assert_eq!(stats_3.blur_passes_executed, 0);
        assert_eq!(stats_3.shadow_passes_executed, 0);
        assert!(!fresh.has_scratch_textures());
    }

    #[test]
    fn uniform_buffer_grows_without_clobbering_over_128_regions_and_begin_frame_reuses_slots() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 192_u32;
        let h = 64_u32;
        let original = make_solid_rgba(w, h, [128, 128, 128, 255]);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        // 140 blurred + shadowed regions consume 140 * 4 = 560 uniform slots (> 512 initial
        // UNIFORM_RING_SLOTS) inside a SINGLE CommandEncoder!
        let mut regions = Vec::with_capacity(140);
        // Region 0 (first slot in initial buffer): strong blue panel at x = 8..56
        regions.push(BackdropBlurRegion {
            rect: Rect::new(8.0, 8.0, 48.0, 48.0),
            corner_radius_px: 4.0,
            blur_px: 2,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.1, 1.0, 0.9],
            shadow_radius_px: 4.0,
            shadow_offset: [0.0, 1.0],
            shadow_color: [0.0, 0.0, 0.0, 0.4],
        });
        // Regions 1..139: small green panels in the middle at x = 72..104
        for _ in 1..139 {
            regions.push(BackdropBlurRegion {
                rect: Rect::new(72.0, 8.0, 32.0, 32.0),
                corner_radius_px: 4.0,
                blur_px: 2,
                opacity_u8: 255,
                tint_rgba: [0.0, 0.9, 0.0, 0.9],
                shadow_radius_px: 4.0,
                shadow_offset: [0.0, 1.0],
                shadow_color: [0.0, 0.0, 0.0, 0.4],
            });
        }
        // Region 139 (allocated after uniform buffer growth): strong red panel at x = 128..176
        regions.push(BackdropBlurRegion {
            rect: Rect::new(128.0, 8.0, 48.0, 48.0),
            corner_radius_px: 4.0,
            blur_px: 2,
            opacity_u8: 255,
            tint_rgba: [1.0, 0.1, 0.0, 0.9],
            shadow_radius_px: 4.0,
            shadow_offset: [0.0, 1.0],
            shadow_color: [0.0, 0.0, 0.0, 0.4],
        });

        let mut enc_1 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-uniform-growth"),
            });
        let stats = pipeline
            .encode_regions_backdrop(
                &ctx,
                &mut enc_1,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &regions,
            )
            .expect("encode 140 regions into single encoder");
        ctx.queue().submit(Some(enc_1.finish()));

        assert_eq!(stats.blur_passes_executed, 280);
        assert_eq!(stats.shadow_passes_executed, 140);
        assert_eq!(
            pipeline.uniform_buffer_allocation_count(),
            2,
            "exceeding 512 uniform slots in one encoder must grow the uniform buffer cleanly"
        );

        let mut readback = AsyncCaptureReadback::new();
        let cap = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback grown-uniform frame");

        // Region 0 (first buffer) must still be strongly blue (not clobbered by growth or later passes!).
        let first_px = pixel_at(&cap.rgba, w, 32, 32);
        assert!(
            first_px[2] > 200 && first_px[0] < 40,
            "first region in initial uniform buffer must remain blue, got {first_px:?}"
        );
        // Region 139 (grown buffer) must be strongly red.
        let last_px = pixel_at(&cap.rgba, w, 152, 32);
        assert!(
            last_px[0] > 200 && last_px[2] < 40,
            "last region in grown uniform buffer must be red, got {last_px:?}"
        );

        // Calling begin_frame() resets the uniform cursor cleanly so subsequent steady-state
        // frames perform ZERO additional uniform buffer allocations.
        for _ in 0..3 {
            pipeline.begin_frame();
            let mut enc = ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-begin-frame-reuse"),
                });
            let _ = pipeline
                .encode_regions_backdrop(
                    &ctx,
                    &mut enc,
                    &scene_view,
                    &target_view,
                    wgpu::TextureFormat::Rgba8Unorm,
                    (w, h),
                    &regions[..10],
                )
                .expect("steady-state frame after begin_frame");
            ctx.queue().submit(Some(enc.finish()));
        }
        assert_eq!(
            pipeline.uniform_buffer_allocation_count(),
            2,
            "begin_frame() must reuse the uniform buffer across frames with zero extra allocations"
        );
    }

    #[test]
    fn srgb_targets_avoid_double_gamma_and_sanitize_non_finite_colors() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();
        let mut readback = AsyncCaptureReadback::new();

        let w = 64_u32;
        let h = 64_u32;
        let base_pixels = make_solid_rgba(w, h, [20, 20, 20, 255]);

        // Mid-tone sRGB tint `[0.5, 0.25, 0.75, 1.0]` -> expected encoded sRGB bytes `[128, 64, 191]`.
        // Without sRGB->linear conversion, hardware sRGB encoding would double-gamma to `[187, 137, 223]`!
        let tint_region = BackdropBlurRegion {
            rect: Rect::new(8.0, 8.0, 48.0, 48.0),
            corner_radius_px: 0.0,
            blur_px: 4,
            opacity_u8: 255,
            tint_rgba: [0.5, 0.25, 0.75, 1.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        for format in [
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ] {
            let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-test-blur-srgb"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            ctx.queue().write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &base_pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());

            pipeline.begin_frame();
            let mut enc = ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-srgb-enc"),
                });
            let _ = pipeline
                .encode_region_backdrop(&ctx, &mut enc, &view, &view, format, (w, h), &tint_region)
                .expect("encode sRGB backdrop blur");
            ctx.queue().submit(Some(enc.finish()));

            let cap = readback
                .read_region_sync(&ctx, &tex, format, (w, h), CaptureCropRect::full(w, h))
                .expect("readback sRGB target");
            let px = pixel_at(&cap.rgba, w, 32, 32);
            assert!(
                px[0].abs_diff(128) <= 2 && px[1].abs_diff(64) <= 2 && px[2].abs_diff(191) <= 2,
                "sRGB target {format:?} must avoid double-gamma encoding (expected ~[128, 64, 191, 255], got {px:?})"
            );
        }

        // Non-finite channels in tint_rgba & shadow_color must sanitize cleanly to 0.0 (never NaN).
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &base_pixels);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &base_pixels);
        let nan_region = BackdropBlurRegion {
            rect: Rect::new(8.0, 8.0, 48.0, 48.0),
            corner_radius_px: f32::NAN,
            blur_px: 4,
            opacity_u8: 255,
            tint_rgba: [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0],
            shadow_radius_px: 6.0,
            shadow_offset: [0.0, 2.0],
            shadow_color: [f32::NAN, 0.0, 0.0, f32::NAN],
        };
        pipeline.begin_frame();
        let mut enc_nan = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-nan-sanitize"),
            });
        let nan_stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut enc_nan,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &nan_region,
            )
            .expect("encode sanitized non-finite region");
        ctx.queue().submit(Some(enc_nan.finish()));
        assert_eq!(nan_stats.shadow_passes_executed, 0);

        let cap_nan = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback sanitized target");
        assert_eq!(
            pixel_at(&cap_nan.rgba, w, 32, 32),
            [0, 0, 0, 255],
            "non-finite tint channels must sanitize cleanly to 0.0"
        );
    }

    #[test]
    fn cached_source_bind_group_reuses_in_steady_state_rebuilds_on_generation_and_resets_on_invalidate()
     {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 128_u32;
        let h = 128_u32;
        let original = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_a, view_a) = create_scene_texture(&ctx, w, h, &original);
        let (_scene_b, view_b) = create_scene_texture(&ctx, w, h, &original);
        let (_target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        let region = BackdropBlurRegion {
            rect: Rect::new(16.0, 16.0, 96.0, 96.0),
            corner_radius_px: 8.0,
            blur_px: 12,
            opacity_u8: 220,
            tint_rgba: [0.1, 0.1, 0.15, 0.25],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        // 5 steady-state frames with the same (source_id=7, gen=1) allocate exactly 1 bind group.
        for _ in 0..5 {
            pipeline.begin_frame();
            let mut enc = ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-cached-src-bg"),
                });
            let _ = pipeline
                .encode_region_backdrop_cached(
                    &ctx,
                    &mut enc,
                    &view_a,
                    Some((7, 1)),
                    &target_view,
                    wgpu::TextureFormat::Rgba8Unorm,
                    (w, h),
                    &region,
                )
                .expect("encode cached blur");
            ctx.queue().submit(Some(enc.finish()));
        }
        assert_eq!(pipeline.source_bind_group_allocation_count(), 1);

        // Bumping generation to (7, 2) with a new view rebuilds the cached bind group once.
        pipeline.begin_frame();
        let mut enc_bump = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-cached-src-bump"),
            });
        let _ = pipeline
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc_bump,
                &view_b,
                Some((7, 2)),
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode bumped gen blur");
        ctx.queue().submit(Some(enc_bump.finish()));
        assert_eq!(pipeline.source_bind_group_allocation_count(), 2);

        // invalidate() drops cached source bind groups and resets allocation counter to 0.
        pipeline.invalidate();
        assert_eq!(pipeline.source_bind_group_allocation_count(), 0);
    }

    #[test]
    fn half_res_backdrop_blur_handles_odd_output_dimensions_cleanly() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 255_u32;
        let h = 191_u32;
        let original = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        let region = BackdropBlurRegion {
            rect: Rect::new(47.0, 35.0, 161.0, 121.0),
            corner_radius_px: 12.0,
            blur_px: 12,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-odd-dims-blur"),
            });
        let stats = pipeline
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &scene_view,
                Some((1, 1)),
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode odd-dimension blur");
        ctx.queue().submit(Some(enc.finish()));

        assert_eq!(stats.blur_passes_executed, 2);
        assert_eq!(
            pipeline.scratch_dimensions(),
            Some((w.div_ceil(2), h.div_ceil(2)))
        );

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback odd-dims target");

        // Outside the rect must remain crisp and untouched.
        assert_eq!(
            pixel_at(&captured.rgba, w, 10, 10),
            pixel_at(&original, w, 10, 10)
        );
        assert_eq!(
            pixel_at(&captured.rgba, w, 250, 185),
            pixel_at(&original, w, 250, 185)
        );

        // Interior of blurred rect must be smoothly blurred mid-gray.
        for y in 65..125 {
            for x in 75..180 {
                let px = pixel_at(&captured.rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && (85..=170).contains(&px[1])
                        && (85..=170).contains(&px[2]),
                    "expected mid-gray blurred pixel at odd-dim ({x}, {y}), got {px:?}"
                );
            }
        }
    }

    #[test]
    fn compute_gaussian_taps_normalizes_and_is_monotonic_for_all_supported_radii() {
        for radius in 1..=32_u32 {
            let sigma = ((radius as f32) * 0.5).max(0.5);
            let (center_weight, tap_count, packed) = super::compute_gaussian_taps(radius, sigma);
            assert!(
                (1..=16).contains(&tap_count),
                "radius={radius} produced invalid tap_count={tap_count}"
            );
            assert!(
                center_weight.is_finite() && center_weight > 0.0,
                "radius={radius} produced invalid center_weight={center_weight}"
            );

            let mut weight_sum = f64::from(center_weight);
            let mut prev_offset = 0.0_f32;
            for t in 0..(tap_count as usize) {
                let slot = t / 2;
                let (offset, weight) = if t % 2 == 0 {
                    (packed[slot][0], packed[slot][1])
                } else {
                    (packed[slot][2], packed[slot][3])
                };
                assert!(
                    offset.is_finite() && offset > prev_offset && offset <= (radius as f32) + 1e-4,
                    "radius={radius} tap={t} non-monotonic or out-of-range offset={offset} (prev={prev_offset})"
                );
                assert!(
                    weight.is_finite() && weight >= 0.0,
                    "radius={radius} tap={t} invalid weight={weight}"
                );
                prev_offset = offset;
                weight_sum += 2.0 * f64::from(weight);
            }

            assert!(
                (weight_sum - 1.0).abs() < 1e-5,
                "radius={radius} total normalized weight sum drifted from 1.0: {weight_sum}"
            );
        }
    }

    #[test]
    fn cached_source_bind_group_evicts_cleanly_beyond_capacity_without_stale_entries() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 64_u32;
        let h = 64_u32;
        let total_sources = super::MAX_CACHED_SOURCE_BIND_GROUPS + 4;
        let mut sources = Vec::with_capacity(total_sources);
        for idx in 0..total_sources {
            let color = [
                if idx == 0 { 240 } else { 20 },
                if idx + 1 == total_sources { 240 } else { 20 },
                120,
                255,
            ];
            let pixels = make_solid_rgba(w, h, color);
            sources.push(create_scene_texture(&ctx, w, h, &pixels));
        }

        let target_pixels = make_solid_rgba(w, h, [0, 0, 0, 255]);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &target_pixels);
        let region = BackdropBlurRegion {
            rect: Rect::new(8.0, 8.0, 48.0, 48.0),
            corner_radius_px: 4.0,
            blur_px: 8,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        // Insert `MAX_CACHED_SOURCE_BIND_GROUPS + 4` distinct sources, triggering FIFO eviction of
        // the oldest 4 entries cleanly.
        for (idx, (_tex, view)) in sources.iter().enumerate() {
            pipeline.begin_frame();
            let mut enc = ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-source-bg-evict"),
                });
            let _ = pipeline
                .encode_region_backdrop_cached(
                    &ctx,
                    &mut enc,
                    view,
                    Some(((idx as u64) + 1, 1)),
                    &target_view,
                    wgpu::TextureFormat::Rgba8Unorm,
                    (w, h),
                    &region,
                )
                .expect("encode cached source");
            ctx.queue().submit(Some(enc.finish()));
        }
        assert_eq!(
            pipeline.source_bind_group_allocation_count(),
            total_sources as u64
        );

        // Most recently inserted source is still resident in cache (0 new allocations).
        pipeline.begin_frame();
        let mut enc_hit = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-source-bg-hit"),
            });
        let _ = pipeline
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc_hit,
                &sources[total_sources - 1].1,
                Some((total_sources as u64, 1)),
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode resident source hit");
        ctx.queue().submit(Some(enc_hit.finish()));
        assert_eq!(
            pipeline.source_bind_group_allocation_count(),
            total_sources as u64
        );

        // Oldest source (id=1, bright red) was evicted and must re-allocate cleanly (+1) and
        // render bright red pixels into target_tex.
        pipeline.begin_frame();
        let mut enc_reinsert =
            ctx.device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-source-bg-reinsert"),
                });
        let _ = pipeline
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc_reinsert,
                &sources[0].1,
                Some((1, 1)),
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("re-encode evicted source 1");
        ctx.queue().submit(Some(enc_reinsert.finish()));
        assert_eq!(
            pipeline.source_bind_group_allocation_count(),
            (total_sources as u64) + 1
        );

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback re-inserted source 1");
        let center = pixel_at(&captured.rgba, w, 32, 32);
        assert!(
            center[0] > 200 && center[1] < 60,
            "re-inserted source 1 must render bright red backdrop, got {center:?}"
        );
    }

    #[test]
    fn logical_rect_to_physical_transformed_maps_all_eight_orientations_and_fractional_scales() {
        use super::logical_rect_to_physical_transformed;
        use crate::direct_scanout::OutputTransform;

        let phys = (1920_u32, 1080_u32);
        let scale = 1.5_f32;
        // Unswapped logical: 1280 x 720; swapped (90/270): 720 x 1280.
        let unswapped_logical = [1280.0_f32, 720.0_f32];
        let swapped_logical = [720.0_f32, 1280.0_f32];

        // Non-symmetric panel in logical space so every rotation/flip produces a unique physical rect.
        let rect_unswapped = Rect::new(40.0, 20.0, 200.0, 60.0);
        let rect_swapped = Rect::new(40.0, 20.0, 200.0, 60.0);

        let assert_rect_close = |actual: Rect, expected: Rect, label: &str| {
            assert!(
                (actual.x - expected.x).abs() < 1e-3
                    && (actual.y - expected.y).abs() < 1e-3
                    && (actual.width - expected.width).abs() < 1e-3
                    && (actual.height - expected.height).abs() < 1e-3,
                "{label}: expected {expected:?}, got {actual:?}"
            );
        };

        // Normal: (40*1.5, 20*1.5, 200*1.5, 60*1.5) = (60, 30, 300, 90)
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_unswapped,
                unswapped_logical,
                phys,
                scale,
                OutputTransform::Normal,
            ),
            Rect::new(60.0, 30.0, 300.0, 90.0),
            "Normal",
        );

        // Rotate90 (CCW): px = y*1.5 -> [30, 120], py = 1080 - x*1.5 -> [720, 1020]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_swapped,
                swapped_logical,
                phys,
                scale,
                OutputTransform::Rotate90,
            ),
            Rect::new(30.0, 720.0, 90.0, 300.0),
            "Rotate90",
        );

        // Rotate180: px = 1920 - x*1.5 -> [1560, 1860], py = 1080 - y*1.5 -> [960, 1050]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_unswapped,
                unswapped_logical,
                phys,
                scale,
                OutputTransform::Rotate180,
            ),
            Rect::new(1560.0, 960.0, 300.0, 90.0),
            "Rotate180",
        );

        // Rotate270 (CCW): px = 1920 - y*1.5 -> [1800, 1890], py = x*1.5 -> [60, 360]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_swapped,
                swapped_logical,
                phys,
                scale,
                OutputTransform::Rotate270,
            ),
            Rect::new(1800.0, 60.0, 90.0, 300.0),
            "Rotate270",
        );

        // Flipped: px = 1920 - x*1.5 -> [1560, 1860], py = y*1.5 -> [30, 120]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_unswapped,
                unswapped_logical,
                phys,
                scale,
                OutputTransform::Flipped,
            ),
            Rect::new(1560.0, 30.0, 300.0, 90.0),
            "Flipped",
        );

        // Flipped90 (CCW): px = y*1.5 -> [30, 120], py = x*1.5 -> [60, 360]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_swapped,
                swapped_logical,
                phys,
                scale,
                OutputTransform::Flipped90,
            ),
            Rect::new(30.0, 60.0, 90.0, 300.0),
            "Flipped90",
        );

        // Flipped180: px = x*1.5 -> [60, 360], py = 1080 - y*1.5 -> [960, 1050]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_unswapped,
                unswapped_logical,
                phys,
                scale,
                OutputTransform::Flipped180,
            ),
            Rect::new(60.0, 960.0, 300.0, 90.0),
            "Flipped180",
        );

        // Flipped270 (CCW): px = 1920 - y*1.5 -> [1800, 1890], py = 1080 - x*1.5 -> [720, 1020]
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_swapped,
                swapped_logical,
                phys,
                scale,
                OutputTransform::Flipped270,
            ),
            Rect::new(1800.0, 720.0, 90.0, 300.0),
            "Flipped270",
        );

        // Non-exact fractional rounding (2560x1440 @ 1.5x -> logical 1707x960): fullscreen panel
        // covers exact physical [0..2560, 0..1440] with zero gap.
        assert_rect_close(
            logical_rect_to_physical_transformed(
                Rect::new(0.0, 0.0, 1707.0, 960.0),
                [1707.0, 960.0],
                (2560, 1440),
                1.5,
                OutputTransform::Normal,
            ),
            Rect::new(0.0, 0.0, 2560.0, 1440.0),
            "2560x1440@1.5x fullscreen",
        );

        // Zero logical_size fallback derives logical size from phys_size / scale / transform.
        assert_rect_close(
            logical_rect_to_physical_transformed(
                rect_swapped,
                [0.0, 0.0],
                phys,
                scale,
                OutputTransform::Rotate90,
            ),
            Rect::new(30.0, 720.0, 90.0, 300.0),
            "Rotate90 derived logical_size",
        );

        // Out-of-range scales clamp to [0.5, 4.0] matching compute_output_ndc_basis.
        assert_rect_close(
            logical_rect_to_physical_transformed(
                Rect::new(10.0, 20.0, 30.0, 40.0),
                [0.0, 0.0],
                (1920, 1080),
                0.25,
                OutputTransform::Normal,
            ),
            Rect::new(5.0, 10.0, 15.0, 20.0),
            "scale clamped to 0.5",
        );
        assert_rect_close(
            logical_rect_to_physical_transformed(
                Rect::new(10.0, 20.0, 30.0, 40.0),
                [0.0, 0.0],
                (1920, 1080),
                8.0,
                OutputTransform::Normal,
            ),
            Rect::new(40.0, 80.0, 120.0, 160.0),
            "scale clamped to 4.0",
        );

        // Shadow offset, corner radius, blur radius, and shadow spread transform consistently.
        let logical_region = BackdropBlurRegion {
            rect: rect_swapped,
            corner_radius_px: 8.0,
            blur_px: 10,
            opacity_u8: 200,
            tint_rgba: [0.1, 0.2, 0.3, 0.25],
            shadow_radius_px: 12.0,
            shadow_offset: [2.0, 6.0],
            shadow_color: [0.0, 0.0, 0.0, 0.4],
        };
        let phys_region = logical_region.to_physical_transformed(
            swapped_logical,
            phys,
            scale,
            OutputTransform::Rotate90,
        );
        assert_rect_close(
            phys_region.rect,
            Rect::new(30.0, 720.0, 90.0, 300.0),
            "region rect",
        );
        assert!((phys_region.corner_radius_px - 12.0).abs() < 1e-3);
        assert_eq!(phys_region.blur_px, 15);
        assert!((phys_region.shadow_radius_px - 18.0).abs() < 1e-3);
        assert!((phys_region.shadow_offset[0] - 9.0).abs() < 1e-3);
        assert!((phys_region.shadow_offset[1] - (-3.0)).abs() < 1e-3);
    }

    #[test]
    fn backdrop_blur_transformed_blurs_strictly_inside_rotated_scaled_panel_region() {
        use crate::direct_scanout::OutputTransform;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };

        // Physical target: 192 x 120 @ scale 1.5, Rotate90 (CCW) -> logical portrait 80 x 128.
        let phys_w = 192_u32;
        let phys_h = 120_u32;
        let logical_size = [80.0_f32, 128.0_f32];
        let scale = 1.5_f32;

        // High-contrast 4px vertical stripes in physical framebuffer space (alternating 0 and 255).
        let stripes = make_vertical_stripe_rgba(phys_w, phys_h, 4);
        let (scene_tex, scene_view) = create_scene_texture(&ctx, phys_w, phys_h, &stripes);

        // Logical panel at top-left of portrait space: (8, 8, 40, 32).
        // Under Wayland CCW Rotate90 @ 1.5x:
        //   px in [8*1.5, 40*1.5] = [12, 60] (width 48)
        //   py in [120 - 48*1.5, 120 - 8*1.5] = [48, 108] (height 60)
        let logical_panel = BackdropBlurRegion {
            rect: Rect::new(8.0, 8.0, 40.0, 32.0),
            corner_radius_px: 0.0,
            blur_px: 10,
            opacity_u8: 0,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        let mut pipeline = BackdropBlurPipeline::new();
        pipeline.begin_frame();
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-rotated-scaled-blur"),
            });
        let stats = pipeline
            .encode_region_backdrop_transformed(
                &ctx,
                &mut encoder,
                &scene_view,
                None,
                &scene_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (phys_w, phys_h),
                logical_size,
                scale,
                OutputTransform::Rotate90,
                &logical_panel,
            )
            .expect("encode rotated/scaled backdrop blur");
        ctx.queue().submit(Some(encoder.finish()));
        assert_eq!(stats.blur_passes_executed, 2);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &scene_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (phys_w, phys_h),
                CaptureCropRect::full(phys_w, phys_h),
            )
            .expect("readback rotated/scaled blur");

        // Inside the physical transformed region [12..60, 48..108], high-contrast 0/255 stripes
        // must be blurred to intermediate gray values.
        let inside = pixel_at(&captured.rgba, phys_w, 36, 78);
        assert!(
            inside[0] > 40 && inside[0] < 215,
            "pixel inside CCW Rotate90@1.5x panel must be blurred gray, got {inside:?}"
        );

        // Outside the physical transformed region (including logical (8, 8) unrotated area [12, 12]
        // and the opposite clockwise-rotated area [156, 42]), pixels must remain bit-exact stripes.
        for &(ox, oy) in &[(12_u32, 12_u32), (156, 42), (100, 78), (36, 20)] {
            let outside = pixel_at(&captured.rgba, phys_w, ox, oy);
            let orig = pixel_at(&stripes, phys_w, ox, oy);
            assert_eq!(
                outside, orig,
                "pixel ({ox}, {oy}) outside transformed CCW Rotate90@1.5x region must stay untouched"
            );
        }
    }

    #[test]
    fn cached_backdrop_matches_uncached_pixels_across_transforms_scales_corners_and_shadows() {
        use kylver_core::WindowPose;

        use super::{BackdropCacheKey, BackdropContentFingerprint, backdrop_blur_halo_px};
        use crate::compositor::{
            SceneCompositor, SceneFrame, SceneItem, SceneLoadOp, SceneResources, SceneTextureKey,
            readback_texture_rgba,
        };
        use crate::direct_scanout::OutputTransform;

        assert_eq!(backdrop_blur_halo_px(0), 0);
        assert!(backdrop_blur_halo_px(16) >= 22);
        assert!(backdrop_blur_halo_px(32) > backdrop_blur_halo_px(16));

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");

        struct Case {
            label: &'static str,
            phys_size: (u32, u32),
            logical_size: [f32; 2],
            scale: f32,
            transform: OutputTransform,
            format: wgpu::TextureFormat,
            region: BackdropBlurRegion,
        }

        let cases = [
            Case {
                label: "scale_1x_normal_rect_bar",
                phys_size: (240, 160),
                logical_size: [240.0, 160.0],
                scale: 1.0,
                transform: OutputTransform::Normal,
                format: wgpu::TextureFormat::Rgba8Unorm,
                region: BackdropBlurRegion {
                    rect: Rect::new(0.0, 0.0, 240.0, 30.0),
                    corner_radius_px: 0.0,
                    blur_px: 14,
                    opacity_u8: 210,
                    tint_rgba: [0.12, 0.16, 0.24, 0.25],
                    shadow_radius_px: 0.0,
                    shadow_offset: [0.0, 0.0],
                    shadow_color: [0.0; 4],
                },
            },
            Case {
                label: "scale_1_25x_normal_rounded_with_shadow",
                phys_size: (250, 200),
                logical_size: [200.0, 160.0],
                scale: 1.25,
                transform: OutputTransform::Normal,
                format: wgpu::TextureFormat::Rgba8Unorm,
                region: BackdropBlurRegion {
                    rect: Rect::new(32.0, 28.0, 120.0, 80.0),
                    corner_radius_px: 12.0,
                    blur_px: 12,
                    opacity_u8: 220,
                    tint_rgba: [0.10, 0.22, 0.30, 0.30],
                    shadow_radius_px: 12.0,
                    shadow_offset: [0.0, 6.0],
                    shadow_color: [0.0, 0.0, 0.0, 0.42],
                },
            },
            Case {
                label: "scale_1_5x_rotate90_rounded_with_shadow",
                phys_size: (180, 240),
                logical_size: [160.0, 120.0],
                scale: 1.5,
                transform: OutputTransform::Rotate90,
                format: wgpu::TextureFormat::Rgba8Unorm,
                region: BackdropBlurRegion {
                    rect: Rect::new(16.0, 12.0, 96.0, 56.0),
                    corner_radius_px: 10.0,
                    blur_px: 10,
                    opacity_u8: 200,
                    tint_rgba: [0.18, 0.12, 0.28, 0.24],
                    shadow_radius_px: 8.0,
                    shadow_offset: [0.0, 4.0],
                    shadow_color: [0.0, 0.0, 0.0, 0.38],
                },
            },
            Case {
                label: "scale_1x_rotate180_srgb_rounded",
                phys_size: (200, 160),
                logical_size: [200.0, 160.0],
                scale: 1.0,
                transform: OutputTransform::Rotate180,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                region: BackdropBlurRegion {
                    rect: Rect::new(24.0, 20.0, 120.0, 64.0),
                    corner_radius_px: 14.0,
                    blur_px: 12,
                    opacity_u8: 190,
                    tint_rgba: [0.20, 0.28, 0.40, 0.28],
                    shadow_radius_px: 10.0,
                    shadow_offset: [2.0, 5.0],
                    shadow_color: [0.0, 0.0, 0.0, 0.40],
                },
            },
            Case {
                label: "scale_1x_rotate270_rect",
                phys_size: (160, 220),
                logical_size: [220.0, 160.0],
                scale: 1.0,
                transform: OutputTransform::Rotate270,
                format: wgpu::TextureFormat::Rgba8Unorm,
                region: BackdropBlurRegion {
                    rect: Rect::new(0.0, 0.0, 220.0, 32.0),
                    corner_radius_px: 0.0,
                    blur_px: 16,
                    opacity_u8: 230,
                    tint_rgba: [0.08, 0.14, 0.20, 0.22],
                    shadow_radius_px: 0.0,
                    shadow_offset: [0.0, 0.0],
                    shadow_color: [0.0; 4],
                },
            },
            Case {
                label: "scale_1x_flipped90_rounded",
                phys_size: (160, 220),
                logical_size: [220.0, 160.0],
                scale: 1.0,
                transform: OutputTransform::Flipped90,
                format: wgpu::TextureFormat::Rgba8Unorm,
                region: BackdropBlurRegion {
                    rect: Rect::new(30.0, 20.0, 110.0, 60.0),
                    corner_radius_px: 8.0,
                    blur_px: 10,
                    opacity_u8: 200,
                    tint_rgba: [0.15, 0.25, 0.18, 0.26],
                    shadow_radius_px: 6.0,
                    shadow_offset: [0.0, 3.0],
                    shadow_color: [0.0, 0.0, 0.0, 0.35],
                },
            },
        ];

        for (case_idx, case) in cases.iter().enumerate() {
            let (out_w, out_h) = case.phys_size;
            let [lw, lh] = case.logical_size;

            // High-contrast multi-colored logical base scene so any misalignment, UV flip, or
            // blending error stands out immediately.
            let base_items = [
                SceneItem::SolidRect {
                    pose: WindowPose {
                        rect: Rect::new(0.0, 0.0, lw * 0.5, lh * 0.5),
                        ..WindowPose::default()
                    },
                    corner_radius_px: 0.0,
                    color: [0.95, 0.15, 0.20, 1.0],
                },
                SceneItem::SolidRect {
                    pose: WindowPose {
                        rect: Rect::new(lw * 0.5, 0.0, lw * 0.5, lh * 0.5),
                        ..WindowPose::default()
                    },
                    corner_radius_px: 0.0,
                    color: [0.10, 0.85, 0.30, 1.0],
                },
                SceneItem::SolidRect {
                    pose: WindowPose {
                        rect: Rect::new(0.0, lh * 0.5, lw * 0.5, lh * 0.5),
                        ..WindowPose::default()
                    },
                    corner_radius_px: 0.0,
                    color: [0.15, 0.30, 0.95, 1.0],
                },
                SceneItem::SolidRect {
                    pose: WindowPose {
                        rect: Rect::new(lw * 0.5, lh * 0.5, lw * 0.5, lh * 0.5),
                        ..WindowPose::default()
                    },
                    corner_radius_px: 0.0,
                    color: [0.95, 0.80, 0.10, 1.0],
                },
            ];

            let make_target = |label: &'static str| {
                let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: out_w,
                        height: out_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: case.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                (tex, view)
            };

            // 1. Reference uncached split-pass rendering.
            let mut ref_comp = SceneCompositor::new(&ctx).expect("ref compositor");
            let mut ref_blur = BackdropBlurPipeline::new();
            let (ref_tex, ref_view) = make_target("kylver-test-ref-blur");
            {
                ref_comp.begin_frame();
                ref_blur.begin_frame();
                let mut enc =
                    ctx.device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("kylver-test-ref-enc"),
                        });
                let frame = SceneFrame {
                    output_width: out_w,
                    output_height: out_h,
                    logical_size: case.logical_size,
                    output_scale: case.scale,
                    output_transform: case.transform,
                    color_matrix: None,
                    clear_color: [0.1, 0.1, 0.1, 1.0],
                    items: &base_items,
                };
                let mut res = SceneResources::default();
                ref_comp
                    .encode_pass(
                        &ctx,
                        &mut enc,
                        &ref_view,
                        case.format,
                        &frame,
                        &mut res,
                        SceneLoadOp::Clear,
                    )
                    .expect("encode ref base");
                let _ = ref_blur
                    .encode_region_backdrop_transformed(
                        &ctx,
                        &mut enc,
                        &ref_view,
                        None,
                        &ref_view,
                        case.format,
                        case.phys_size,
                        case.logical_size,
                        case.scale,
                        case.transform,
                        &case.region,
                    )
                    .expect("encode ref blur");
                ctx.queue().submit(Some(enc.finish()));
            }
            let ref_rgba =
                readback_texture_rgba(&ctx, &ref_tex, out_w, out_h).expect("readback ref");

            // 2. Cached path — Frame 1 (cold miss) populates the per-panel cached texture.
            let mut cached_comp = SceneCompositor::new(&ctx).expect("cached compositor");
            let mut cached_blur = BackdropBlurPipeline::new();
            let cache_key = BackdropCacheKey::new(1, (case_idx as u64) + 1);
            let fp = BackdropContentFingerprint(0x1234_5678_9abc_def0);
            let (cold_tex, cold_view) = make_target("kylver-test-cold-blur");
            let cached_quad = {
                cached_comp.begin_frame();
                cached_blur.begin_frame();
                let mut enc =
                    ctx.device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("kylver-test-cold-enc"),
                        });
                let frame = SceneFrame {
                    output_width: out_w,
                    output_height: out_h,
                    logical_size: case.logical_size,
                    output_scale: case.scale,
                    output_transform: case.transform,
                    color_matrix: None,
                    clear_color: [0.1, 0.1, 0.1, 1.0],
                    items: &base_items,
                };
                let mut res = SceneResources::default();
                cached_comp
                    .encode_pass(
                        &ctx,
                        &mut enc,
                        &cold_view,
                        case.format,
                        &frame,
                        &mut res,
                        SceneLoadOp::Clear,
                    )
                    .expect("encode cold base");
                let (maybe_quad, stats) = cached_blur
                    .update_cached_backdrop_transformed(
                        &ctx,
                        &mut enc,
                        cache_key,
                        &cold_view,
                        None,
                        case.format,
                        case.phys_size,
                        case.logical_size,
                        case.scale,
                        case.transform,
                        &case.region,
                        fp,
                    )
                    .expect("populate cached backdrop");
                assert_eq!(stats.blur_passes_executed, 2, "{}", case.label);
                assert_eq!(stats.backdrop_cache_misses, 1, "{}", case.label);
                assert_eq!(stats.backdrop_cache_hits, 0, "{}", case.label);
                let quad = maybe_quad.expect("cold miss must return CachedBackdropQuad");
                let overlay_items = [SceneItem::PhysicalTexturedQuad {
                    texture: SceneTextureKey::CachedBackdrop(quad.key),
                    phys_rect: quad.phys_rect,
                }];
                let overlay_frame = SceneFrame {
                    items: &overlay_items,
                    ..frame
                };
                let mut overlay_res = SceneResources {
                    backdrop_blur: Some(&cached_blur),
                    ..SceneResources::default()
                };
                cached_comp
                    .encode_pass(
                        &ctx,
                        &mut enc,
                        &cold_view,
                        case.format,
                        &overlay_frame,
                        &mut overlay_res,
                        SceneLoadOp::Load,
                    )
                    .expect("encode cold overlay");
                ctx.queue().submit(Some(enc.finish()));
                quad
            };

            // 3. Cached path — Frame 2 (warm HIT): ZERO BackdropBlurPipeline passes, SINGLE
            //    SceneCompositor pass!
            let hit_quad = cached_blur
                .lookup_cached_backdrop_transformed(
                    cache_key,
                    case.format,
                    case.phys_size,
                    case.logical_size,
                    case.scale,
                    case.transform,
                    &case.region,
                    fp,
                )
                .expect("warm lookup must hit cache");
            assert_eq!(hit_quad, cached_quad, "{}", case.label);

            let (hit_tex, hit_view) = make_target("kylver-test-hit-blur");
            {
                let mut single_pass_items = base_items.to_vec();
                single_pass_items.push(SceneItem::PhysicalTexturedQuad {
                    texture: SceneTextureKey::CachedBackdrop(hit_quad.key),
                    phys_rect: hit_quad.phys_rect,
                });
                let frame = SceneFrame {
                    output_width: out_w,
                    output_height: out_h,
                    logical_size: case.logical_size,
                    output_scale: case.scale,
                    output_transform: case.transform,
                    color_matrix: None,
                    clear_color: [0.1, 0.1, 0.1, 1.0],
                    items: &single_pass_items,
                };
                let mut res = SceneResources {
                    backdrop_blur: Some(&cached_blur),
                    ..SceneResources::default()
                };
                let mut enc =
                    ctx.device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("kylver-test-hit-enc"),
                        });
                cached_comp
                    .encode_scene_pass(&ctx, &mut enc, &hit_view, case.format, &frame, &mut res)
                    .expect("encode single-pass cached frame");
                assert_eq!(
                    cached_comp.stats().render_passes_last_frame,
                    1,
                    "{}: warm cache hit must execute strictly 1 SceneCompositor pass",
                    case.label
                );
                ctx.queue().submit(Some(enc.finish()));
            }
            let hit_rgba =
                readback_texture_rgba(&ctx, &hit_tex, out_w, out_h).expect("readback hit");
            let cold_rgba =
                readback_texture_rgba(&ctx, &cold_tex, out_w, out_h).expect("readback cold");

            assert_eq!(
                cold_rgba, hit_rgba,
                "{}: warm cache hit pixels must be bit-exact with cold cached frame",
                case.label
            );

            // Compare EVERY pixel against the uncached split-pass reference (allowing <= 1 LSB
            // for intermediate 8-bit quantization on anti-aliased edges / sRGB blending).
            let mut max_diff = 0_u8;
            let mut mismatch_pixel = (0_u32, 0_u32, [0_u8; 4], [0_u8; 4]);
            for y in 0..out_h {
                for x in 0..out_w {
                    let r_px = pixel_at(&ref_rgba, out_w, x, y);
                    let h_px = pixel_at(&hit_rgba, out_w, x, y);
                    for c in 0..4 {
                        let d = r_px[c].abs_diff(h_px[c]);
                        if d > max_diff {
                            max_diff = d;
                            mismatch_pixel = (x, y, r_px, h_px);
                        }
                    }
                }
            }
            assert!(
                max_diff <= 1,
                "{}: cached single-pass backdrop diverged from uncached reference by {max_diff} LSB at ({}, {}): ref={:?} vs cached={:?}",
                case.label,
                mismatch_pixel.0,
                mismatch_pixel.1,
                mismatch_pixel.2,
                mismatch_pixel.3,
            );
        }
    }

    #[test]
    fn cached_backdrop_invalidates_on_fingerprint_region_format_size_and_eviction() {
        use super::{BackdropCacheKey, BackdropContentFingerprint};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();
        let w = 128_u32;
        let h = 96_u32;
        let pixels = make_vertical_stripe_rgba(w, h, 4);
        let (_src_tex, src_view) = create_scene_texture(&ctx, w, h, &pixels);

        let key_a = BackdropCacheKey::new(1, 10);
        let key_b = BackdropCacheKey::new(1, 20);
        let fp_1 = BackdropContentFingerprint(1);
        let fp_2 = BackdropContentFingerprint(2);
        let base_region = BackdropBlurRegion {
            rect: Rect::new(8.0, 8.0, 96.0, 32.0),
            corner_radius_px: 6.0,
            blur_px: 10,
            opacity_u8: 210,
            tint_rgba: [0.1, 0.2, 0.3, 0.2],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0; 4],
        };

        let run_update = |pipe: &mut BackdropBlurPipeline,
                          key: BackdropCacheKey,
                          region: &BackdropBlurRegion,
                          fp: BackdropContentFingerprint,
                          fmt: wgpu::TextureFormat| {
            pipe.begin_frame();
            let mut enc = ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-cache-inv"),
                });
            let res = pipe
                .update_cached_backdrop(
                    &ctx,
                    &mut enc,
                    key,
                    &src_view,
                    None,
                    fmt,
                    (w, h),
                    region,
                    fp,
                )
                .expect("update_cached_backdrop");
            ctx.queue().submit(Some(enc.finish()));
            res
        };

        // 1. Cold miss allocates 1 cached backdrop texture.
        let (q1, s1) = run_update(
            &mut pipeline,
            key_a,
            &base_region,
            fp_1,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert!(q1.is_some());
        assert_eq!(s1.backdrop_cache_misses, 1);
        assert_eq!(s1.blur_passes_executed, 2);
        assert_eq!(pipeline.cached_backdrop_count(), 1);
        assert_eq!(pipeline.cached_backdrop_allocation_count(), 1);

        // 2. Identical signature hits cache with 0 blur passes and 0 allocations.
        let (q2, s2) = run_update(
            &mut pipeline,
            key_a,
            &base_region,
            fp_1,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(q2, q1);
        assert_eq!(s2.backdrop_cache_hits, 1);
        assert_eq!(s2.backdrop_cache_misses, 0);
        assert_eq!(s2.blur_passes_executed, 0);
        assert_eq!(pipeline.cached_backdrop_allocation_count(), 1);

        // 3. Fingerprint change re-blurs IN PLACE without reallocating the panel's texture!
        let (q3, s3) = run_update(
            &mut pipeline,
            key_a,
            &base_region,
            fp_2,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(
            q3, q1,
            "same-size miss must reuse backing texture & generation"
        );
        assert_eq!(s3.backdrop_cache_misses, 1);
        assert_eq!(s3.blur_passes_executed, 2);
        assert_eq!(pipeline.cached_backdrop_allocation_count(), 1);

        // 4. Region parameter changes (blur_px, corner_radius, tint, opacity) all miss cleanly.
        let mut diff_blur = base_region;
        diff_blur.blur_px = 16;
        let (_, s_blur) = run_update(
            &mut pipeline,
            key_a,
            &diff_blur,
            fp_2,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(s_blur.backdrop_cache_misses, 1);

        let mut diff_tint = diff_blur;
        diff_tint.tint_rgba[0] = 0.5;
        let (_, s_tint) = run_update(
            &mut pipeline,
            key_a,
            &diff_tint,
            fp_2,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(s_tint.backdrop_cache_misses, 1);

        // 5. Panel resize reallocates texture & advances generation.
        let mut resized = diff_tint;
        resized.rect.height = 48.0;
        let (q_res, s_res) = run_update(
            &mut pipeline,
            key_a,
            &resized,
            fp_2,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(s_res.backdrop_cache_misses, 1);
        assert_eq!(pipeline.cached_backdrop_allocation_count(), 2);
        assert_ne!(
            q_res.expect("resized quad").generation,
            q1.expect("orig quad").generation
        );

        // 6. Second panel + retention / eviction frees VRAM cleanly.
        let _ = run_update(
            &mut pipeline,
            key_b,
            &base_region,
            fp_1,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        assert_eq!(pipeline.cached_backdrop_count(), 2);
        let evicted = pipeline.retain_cached_panels(|k| k == key_a);
        assert_eq!(evicted, vec![key_b]);
        assert_eq!(pipeline.cached_backdrop_count(), 1);
        assert!(pipeline.cached_backdrop_view(key_b).is_none());

        pipeline.invalidate();
        assert_eq!(pipeline.cached_backdrop_count(), 0);
        assert!(pipeline.cached_backdrop_view(key_a).is_none());
    }
}
