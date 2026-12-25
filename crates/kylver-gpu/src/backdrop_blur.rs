// SPDX-License-Identifier: MIT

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

use kylver_core::Rect;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_tokens::hdr::SdrEotfMode;
use kylver_tokens::{Rgba, SurfaceEffectsTokens, TransparencyTokens};

use crate::device::VulkanHostContext;
use crate::direct_scanout::OutputTransform;
use crate::error::GpuError;

mod cache;
mod geometry;
mod passes;
mod plan;
mod resources;
mod wallpaper;

use cache::{CachedPanelBackdrop, CachedRegionSignature};
pub use geometry::compute_scissor_rect;
use geometry::{OutputGeometry, sanitize_output_scale};
use resources::{ScratchTargets, SharedResources};
pub use wallpaper::CachedBlurredTexture;

/// Color-space encoding contract used by [`BackdropBlurPipeline`] when linearizing glass tints,
/// shadow colors, and clamping bright background taps.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BlurColorTarget {
    /// Legacy SDR path: linearize sRGB tints/shadows only when `target_format.is_srgb()`, with no
    /// HDR tap luminance ceiling.
    #[default]
    AutoFromFormat,
    /// Linear optical BT.2020 `Rgba16Float` path (`1.0 = 1.0 cd/m²`): linearize tints/shadows
    /// through `sdr_eotf` -> BT.2020 × `white_nits` without `[0, 1]` clamping, and clamp horizontal
    /// blur taps to `1.5 * white_nits` so frosted glass stays legible over HDR highlights.
    HdrLinearBt2020 {
        /// Desktop chrome SDR reference white luminance in cd/m².
        white_nits: f32,
        /// Output default SDR decode curve matching desktop chrome.
        sdr_eotf: SdrEotfMode,
    },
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
    OutputGeometry {
        logical_size,
        phys_size,
        output_scale,
        transform,
    }
    .physical_rect(rect)
}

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

fn sanitize_shadow_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.clamp(0.0, MAX_SHADOW_RADIUS_PX)
    } else {
        0.0
    }
}

fn sanitize_corner_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.max(0.0)
    } else {
        0.0
    }
}

fn finite_offset(offset: f32) -> f32 {
    if offset.is_finite() { offset } else { 0.0 }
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
        let blur_px = if transparency.is_enabled() && transparency.frosted_glass {
            glass.blur_px.min(MAX_BLUR_RADIUS_PX)
        } else {
            0
        };
        let shadow_radius_px = sanitize_shadow_radius(effects.shadow_blur);
        let shadow_offset_y = finite_offset(effects.shadow_offset_y);
        Self {
            rect,
            corner_radius_px: sanitize_corner_radius(corner_radius_px),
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
        let geometry = OutputGeometry {
            logical_size,
            phys_size,
            output_scale: scale,
            transform,
        };
        let rect = geometry.physical_rect(self.rect);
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
        let shadow_offset = geometry.physical_offset(self.shadow_offset);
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
    pub output_id: u32,
    pub panel_id: u64,
    pub region_index: u32,
}

impl BackdropCacheKey {
    #[must_use]
    pub const fn new(output_id: u32, panel_id: u64) -> Self {
        Self::with_region(output_id, panel_id, 0)
    }

    #[must_use]
    pub const fn with_region(output_id: u32, panel_id: u64, region_index: u32) -> Self {
        Self {
            output_id,
            panel_id,
            region_index,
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
    color_target: BlurColorTarget,
    scratch_allocation_count: u64,
    cached_backdrop_allocation_count: u64,
}

impl fmt::Debug for BackdropBlurPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackdropBlurPipeline")
            .field("has_shared_resources", &self.shared.is_some())
            .field("has_scratch_textures", &self.scratch.is_some())
            .field("scratch_dimensions", &self.scratch_dimensions())
            .field("color_target", &self.color_target)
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
            color_target: BlurColorTarget::AutoFromFormat,
            scratch_allocation_count: 0,
            cached_backdrop_allocation_count: 0,
        }
    }

    /// Configures the [`BlurColorTarget`] applied to subsequent blur/shadow renders and cache
    /// signature checks.
    ///
    /// # Multi-Output Invariant
    /// Callers that share a single [`BackdropBlurPipeline`] instance across multiple outputs
    /// (such as `StageBSceneHost`) **must** call `set_color_target(...)` before rendering or
    /// looking up cached backdrops for each output so HDR outputs never inherit SDR tint/tap
    /// settings (or vice versa).
    pub fn set_color_target(&mut self, target: BlurColorTarget) {
        self.color_target = target;
    }

    /// Returns the currently configured [`BlurColorTarget`].
    #[must_use]
    pub const fn color_target(&self) -> BlurColorTarget {
        self.color_target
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
            self.color_target,
        );
        self.matching_quad(key, sig)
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
        RenderInput {
            ctx,
            encoder,
            scene_source_view,
            scene_source_key,
            target_format,
            output_size,
        }
        .encode(self, target_view, region)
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
        RenderInput {
            ctx,
            encoder,
            scene_source_view,
            scene_source_key,
            target_format,
            output_size,
        }
        .encode_all(self, target_view, regions.iter().copied())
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
        let physical = region.to_physical_transformed(
            logical_size,
            output_size,
            output_scale,
            output_transform,
        );
        RenderInput {
            ctx,
            encoder,
            scene_source_view,
            scene_source_key,
            target_format,
            output_size,
        }
        .encode(self, target_view, &physical)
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
        RenderInput {
            ctx,
            encoder,
            scene_source_view,
            scene_source_key,
            target_format,
            output_size,
        }
        .encode_all(
            self,
            target_view,
            regions.iter().map(|region| {
                region.to_physical_transformed(
                    logical_size,
                    output_size,
                    output_scale,
                    output_transform,
                )
            }),
        )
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
        let mut input = RenderInput {
            ctx,
            encoder,
            scene_source_view,
            scene_source_key,
            target_format,
            output_size,
        };
        self.update_panel(&mut input, (key, content_fingerprint), phys_region)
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

struct RenderInput<'a> {
    ctx: &'a VulkanHostContext,
    encoder: &'a mut wgpu::CommandEncoder,
    scene_source_view: &'a wgpu::TextureView,
    scene_source_key: Option<(u64, u64)>,
    target_format: wgpu::TextureFormat,
    output_size: (u32, u32),
}

#[cfg(test)]
mod tests;
