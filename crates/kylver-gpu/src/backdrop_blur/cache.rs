// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::sync::atomic::{AtomicU64, Ordering};

use super::passes::Destination;
use super::plan::RegionPlan;
use super::{
    BackdropBlurPipeline, BackdropBlurRegion, BackdropCacheKey, BackdropContentFingerprint,
    BlurColorTarget, BlurPassStats, CachedBackdropQuad, GpuError, MAX_BLUR_RADIUS_PX, RenderInput,
};
use crate::compositor::QuadColorUniforms;

pub const MAX_CACHED_BACKDROP_PANELS: usize = 128;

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
pub(super) struct CachedRegionSignature {
    output_size: (u32, u32),
    target_format: wgpu::TextureFormat,
    rect_bits: [u32; 4],
    corner_radii_bits: [u32; 4],
    blur_px: u32,
    opacity_u8: u8,
    tint_bits: [u32; 4],
    shadow_radius_bits: u32,
    shadow_offset_bits: [u32; 2],
    shadow_color_bits: [u32; 4],
    hdr_white_nits_bits: u32,
    hdr_eotf_key: (u32, u32),
    content_fingerprint: BackdropContentFingerprint,
}

impl CachedRegionSignature {
    pub(super) fn from_region(
        output_size: (u32, u32),
        target_format: wgpu::TextureFormat,
        region: &BackdropBlurRegion,
        content_fingerprint: BackdropContentFingerprint,
        color_target: BlurColorTarget,
    ) -> Self {
        let (hdr_white_nits_bits, hdr_eotf_key) = match color_target {
            BlurColorTarget::AutoFromFormat => (0, (0, 0)),
            BlurColorTarget::HdrLinearBt2020 {
                white_nits,
                sdr_eotf,
            } => {
                let (mode, gamma) = QuadColorUniforms::sdr_eotf_params(sdr_eotf);
                (
                    canonical_f32_bits(white_nits),
                    (mode.saturating_add(1), canonical_f32_bits(gamma)),
                )
            }
        };
        Self {
            output_size,
            target_format,
            rect_bits: [
                canonical_f32_bits(region.rect.x),
                canonical_f32_bits(region.rect.y),
                canonical_f32_bits(region.rect.width),
                canonical_f32_bits(region.rect.height),
            ],
            corner_radii_bits: region.corner_radii_px.map(canonical_f32_bits),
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
            hdr_white_nits_bits,
            hdr_eotf_key,
            content_fingerprint,
        }
    }

    fn without_fingerprint(self) -> Self {
        Self {
            content_fingerprint: BackdropContentFingerprint::default(),
            ..self
        }
    }

    pub(super) fn matches_without_fingerprint(&self, other: &Self) -> bool {
        self.without_fingerprint() == other.without_fingerprint()
    }
}

pub(super) struct CachedPanelBackdrop {
    // Field order is load-bearing: `view` MUST drop before `_texture`.
    pub(super) view: wgpu::TextureView,
    _texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    phys_rect: [u32; 4],
    pub(super) generation: u64,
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

struct PanelUpdate {
    key: BackdropCacheKey,
    signature: CachedRegionSignature,
}

impl CachedPanelBackdrop {
    pub(super) fn quad(&self, key: BackdropCacheKey) -> CachedBackdropQuad {
        CachedBackdropQuad {
            key,
            phys_rect: self.phys_rect,
            generation: self.generation,
        }
    }
}

impl BackdropBlurPipeline {
    pub(super) fn matching_quad(
        &self,
        key: BackdropCacheKey,
        signature: CachedRegionSignature,
    ) -> Option<CachedBackdropQuad> {
        let entry = self.cached_panels.get(&key)?;
        (entry.signature == signature).then(|| entry.quad(key))
    }

    pub(super) fn matching_quad_without_fingerprint(
        &self,
        key: BackdropCacheKey,
        signature: CachedRegionSignature,
    ) -> Option<CachedBackdropQuad> {
        let entry = self.cached_panels.get(&key)?;
        entry
            .signature
            .matches_without_fingerprint(&signature)
            .then(|| entry.quad(key))
    }

    pub(super) fn refresh_panel_fingerprint(
        &mut self,
        key: BackdropCacheKey,
        fingerprint: BackdropContentFingerprint,
    ) {
        if let Some(entry) = self.cached_panels.get_mut(&key) {
            entry.signature.content_fingerprint = fingerprint;
        }
    }

    fn ensure_panel(
        &mut self,
        device: &wgpu::Device,
        PanelUpdate { key, signature }: PanelUpdate,
        cached_rect: [u32; 4],
    ) -> bool {
        let target_format = signature.target_format;
        // Reuse existing per-panel texture in-place when dimensions and format match; reallocate
        // only on first populate or size/format change.
        let cached_w = cached_rect[2].max(1);
        let cached_h = cached_rect[3].max(1);
        if !self.cached_panels.contains_key(&key)
            && self.cached_panels.len() >= MAX_CACHED_BACKDROP_PANELS
        {
            return false;
        }
        let needs_alloc = self
            .cached_panels
            .get(&key)
            .is_none_or(|e| !e.matches_backing(cached_w, cached_h, target_format));
        if needs_alloc {
            let entry = CachedPanelBackdrop::new(device, cached_rect, target_format, signature);
            self.cached_panels.insert(key, entry);
            self.cached_backdrop_allocation_count =
                self.cached_backdrop_allocation_count.saturating_add(1);
        } else if let Some(entry) = self.cached_panels.get_mut(&key) {
            entry.phys_rect = cached_rect;
            entry.signature = signature;
        }
        true
    }

    pub(super) fn update_panel(
        &mut self,
        input: &mut RenderInput<'_>,
        (key, content_fingerprint): (BackdropCacheKey, BackdropContentFingerprint),
        phys_region: &BackdropBlurRegion,
    ) -> Result<(Option<CachedBackdropQuad>, BlurPassStats), GpuError> {
        let mut stats = input.validate()?;
        let output_size = input.output_size;
        let target_format = input.target_format;
        let signature = CachedRegionSignature::from_region(
            output_size,
            target_format,
            phys_region,
            content_fingerprint,
            self.color_target,
        );
        if let Some(quad) = self.matching_quad(key, signature) {
            stats.backdrop_cache_hits = 1;
            return Ok((Some(quad), stats));
        }

        let Some((effects, crop)) = phys_region
            .visible_effects(output_size)
            .and_then(|effects| {
                let crop = effects.crop(phys_region, output_size)?;
                Some((effects, crop))
            })
        else {
            self.cached_panels.remove(&key);
            return Ok((None, stats));
        };
        let batch = self.prepare(
            input,
            RegionPlan {
                region: phys_region,
                effects,
                crop: Some(crop),
            },
            &mut stats,
        );
        if batch.uniforms().is_empty() {
            self.cached_panels.remove(&key);
            return Ok((None, stats));
        }
        if !self.ensure_panel(
            input.ctx.device(),
            PanelUpdate { key, signature },
            crop.rect,
        ) {
            return Ok((None, stats));
        }
        let (shadows, quad) = self.render(input, &batch, Destination::Panel(key, crop))?;
        stats.shadow_passes_executed = shadows;
        stats.backdrop_cache_misses = 1;
        Ok((quad, stats))
    }
}
