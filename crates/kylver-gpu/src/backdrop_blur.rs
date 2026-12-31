// SPDX-License-Identifier: MIT

use crate::wgpu;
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

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BlurColorTarget {
    #[default]
    AutoFromFormat,
    HdrLinearBt2020 {
        white_nits: f32,
        sdr_eotf: SdrEotfMode,
    },
}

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

pub const MAX_BLUR_RADIUS_PX: u32 = 64;

pub const MAX_SHADOW_RADIUS_PX: f32 = 128.0;

const UNIFORM_RING_SLOTS: u32 = 512;

const MAX_CACHED_SOURCE_BIND_GROUPS: usize = 16;

const BLUR_SHADER_WGSL: &str = include_str!("shaders/blur.wgsl");

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackdropBlurRegion {
    pub rect: Rect,
    pub corner_radii_px: [f32; 4],
    pub blur_px: u32,
    pub opacity_u8: u8,
    pub tint_rgba: [f32; 4],
    pub shadow_radius_px: f32,
    pub shadow_offset: [f32; 2],
    pub shadow_color: [f32; 4],
}

impl Default for BackdropBlurRegion {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            corner_radii_px: [0.0; 4],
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

const fn transform_corner_radii(radii: [f32; 4], transform: OutputTransform) -> [f32; 4] {
    let [tl, tr, br, bl] = radii;
    match transform {
        OutputTransform::Normal => [tl, tr, br, bl],
        OutputTransform::Rotate90 => [tr, br, bl, tl],
        OutputTransform::Rotate180 => [br, bl, tl, tr],
        OutputTransform::Rotate270 => [bl, tl, tr, br],
        OutputTransform::Flipped => [tr, tl, bl, br],
        OutputTransform::Flipped90 => [tl, bl, br, tr],
        OutputTransform::Flipped180 => [bl, br, tr, tl],
        OutputTransform::Flipped270 => [br, tr, tl, bl],
    }
}

fn finite_offset(offset: f32) -> f32 {
    if offset.is_finite() { offset } else { 0.0 }
}

impl BackdropBlurRegion {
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
            corner_radii_px: [sanitize_corner_radius(corner_radius_px); 4],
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

    #[must_use]
    pub const fn with_corner_radii(mut self, corner_radii_px: [f32; 4]) -> Self {
        self.corner_radii_px = corner_radii_px;
        self
    }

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
        let scaled_radii = self.corner_radii_px.map(|r| {
            if r.is_finite() && r > 0.0 {
                r * scale
            } else {
                0.0
            }
        });
        let corner_radii_px = transform_corner_radii(scaled_radii, transform);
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
            corner_radii_px,
            blur_px,
            opacity_u8: self.opacity_u8,
            tint_rgba: self.tint_rgba,
            shadow_radius_px,
            shadow_offset,
            shadow_color: self.shadow_color,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BackdropCacheKey {
    pub output_id: u32,
    pub panel_id: u64,
    pub region_index: u32,
}

impl BackdropCacheKey {
    pub const OFFSCREEN_OUTPUT_BIT: u32 = 1_u32 << 31;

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

    #[must_use]
    pub const fn base_output_id(self) -> u32 {
        self.output_id & !Self::OFFSCREEN_OUTPUT_BIT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BackdropContentFingerprint(pub u128);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachedBackdropQuad {
    pub key: BackdropCacheKey,
    pub phys_rect: [u32; 4],
    pub generation: u64,
}

#[must_use]
pub fn backdrop_blur_halo_px(blur_px: u32) -> u32 {
    if blur_px == 0 {
        return 0;
    }
    let clamped = blur_px.min(MAX_BLUR_RADIUS_PX);
    let half_radius = clamped.div_ceil(2).clamp(1, 32);
    half_radius.saturating_mul(2).saturating_add(6)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlurPassStats {
    pub blur_passes_executed: usize,
    pub shadow_passes_executed: usize,
    pub backdrop_cache_hits: usize,
    pub backdrop_cache_misses: usize,
    pub total_blur_pixels: u64,
    pub output_pixels: u64,
}

impl BlurPassStats {
    #[must_use]
    pub fn blur_coverage_ratio(&self) -> f64 {
        if self.output_pixels == 0 {
            0.0
        } else {
            (self.total_blur_pixels as f64) / (self.output_pixels as f64)
        }
    }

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

    pub fn set_color_target(&mut self, target: BlurColorTarget) {
        self.color_target = target;
    }

    #[must_use]
    pub const fn color_target(&self) -> BlurColorTarget {
        self.color_target
    }

    #[must_use]
    pub const fn has_scratch_textures(&self) -> bool {
        self.scratch.is_some()
    }

    #[must_use]
    pub fn scratch_dimensions(&self) -> Option<(u32, u32)> {
        self.scratch.as_ref().map(|s| (s.width, s.height))
    }

    #[must_use]
    pub const fn scratch_allocation_count(&self) -> u64 {
        self.scratch_allocation_count
    }

    #[must_use]
    pub fn cached_backdrop_count(&self) -> usize {
        self.cached_panels.len()
    }

    #[must_use]
    pub const fn cached_backdrop_allocation_count(&self) -> u64 {
        self.cached_backdrop_allocation_count
    }

    #[must_use]
    pub fn cached_backdrop_view(&self, key: BackdropCacheKey) -> Option<(&wgpu::TextureView, u64)> {
        self.cached_panels
            .get(&key)
            .map(|entry| (&entry.view, entry.generation))
    }

    #[must_use]
    pub fn lookup_cached_backdrop(
        &self,
        key: BackdropCacheKey,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        phys_region: &BackdropBlurRegion,
        content_fingerprint: impl Into<Option<BackdropContentFingerprint>>,
    ) -> Option<CachedBackdropQuad> {
        let fp = content_fingerprint.into();
        let sig = CachedRegionSignature::from_region(
            output_size,
            target_format,
            phys_region,
            fp.unwrap_or_default(),
            self.color_target,
        );
        if fp.is_some() {
            self.matching_quad(key, sig)
        } else {
            self.matching_quad_without_fingerprint(key, sig)
        }
    }

    pub fn refresh_cached_backdrop_fingerprint(
        &mut self,
        key: BackdropCacheKey,
        content_fingerprint: BackdropContentFingerprint,
    ) {
        self.refresh_panel_fingerprint(key, content_fingerprint);
    }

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

    pub fn evict_cached_panel(&mut self, key: BackdropCacheKey) -> bool {
        self.cached_panels.remove(&key).is_some()
    }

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

    #[must_use]
    pub fn uniform_buffer_allocation_count(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(0, |s| s.uniform_buffer_allocations)
    }

    #[must_use]
    pub fn source_bind_group_allocation_count(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(0, |s| s.source_bind_group_allocations)
    }

    pub fn begin_frame(&mut self) {
        if let Some(shared) = self.shared.as_mut() {
            shared.begin_frame();
        }
    }

    pub fn invalidate(&mut self) {
        self.scratch = None;
        self.shared = None;
        self.cached_panels.clear();
    }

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
