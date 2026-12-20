// SPDX-License-Identifier: MIT

use super::*;
pub(super) fn create_scene_texture(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    rgba_pixels: &[u8],
) -> (wgpu::Texture, wgpu::TextureView) {
    scene_texture(
        ctx,
        (width, height),
        rgba_pixels,
        ("kylver-test-blur-scene", wgpu::TextureFormat::Rgba8Unorm),
    )
}

pub(super) fn scene_texture(
    ctx: &VulkanHostContext,
    (width, height): (u32, u32),
    rgba_pixels: &[u8],
    (label, format): (&str, wgpu::TextureFormat),
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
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
pub(super) fn make_vertical_stripe_rgba(width: u32, height: u32, stripe_width: u32) -> Vec<u8> {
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

pub(super) fn make_solid_rgba(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        rgba.extend_from_slice(&color);
    }
    rgba
}

pub(super) fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

use crate::capture_readback::CaptureReadbackResult;

pub(super) struct Scene<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) source: &'a wgpu::TextureView,
    pub(super) target: &'a wgpu::TextureView,
    pub(super) size: (u32, u32),
}

pub(super) enum Panels<'a> {
    Single(&'a BackdropBlurRegion),
    Batch(&'a [BackdropBlurRegion]),
    Cached(&'a BackdropBlurRegion, (u64, u64)),
}
impl<'a> Scene<'a> {
    pub(super) fn new(
        ctx: &'a VulkanHostContext,
        source: &'a wgpu::TextureView,
        target: &'a wgpu::TextureView,
        size: (u32, u32),
    ) -> Self {
        Self {
            ctx,
            source,
            target,
            size,
        }
    }

    fn submit(
        &self,
        label: &str,
        encode: impl FnOnce(&mut wgpu::CommandEncoder) -> Result<BlurPassStats, GpuError>,
        message: &str,
    ) -> BlurPassStats {
        let mut enc = self
            .ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let stats = encode(&mut enc).expect(message);
        self.ctx.queue().submit(Some(enc.finish()));
        stats
    }

    pub(super) fn draw(
        &self,
        pipeline: &mut BackdropBlurPipeline,
        panels: Panels<'_>,
        labels: (&str, &str),
    ) -> BlurPassStats {
        self.submit(
            labels.0,
            |enc| match panels {
                Panels::Cached(region, key) => pipeline.encode_region_backdrop_cached(
                    self.ctx,
                    enc,
                    self.source,
                    Some(key),
                    self.target,
                    wgpu::TextureFormat::Rgba8Unorm,
                    self.size,
                    region,
                ),
                Panels::Single(region) => pipeline.encode_region_backdrop(
                    self.ctx,
                    enc,
                    self.source,
                    self.target,
                    wgpu::TextureFormat::Rgba8Unorm,
                    self.size,
                    region,
                ),
                Panels::Batch(regions) => pipeline.encode_regions_backdrop(
                    self.ctx,
                    enc,
                    self.source,
                    self.target,
                    wgpu::TextureFormat::Rgba8Unorm,
                    self.size,
                    regions,
                ),
            },
            labels.1,
        )
    }

    pub(super) fn capture(
        &self,
        readback: &mut AsyncCaptureReadback,
        tex: &wgpu::Texture,
        message: &str,
    ) -> CaptureReadbackResult {
        let (w, h) = self.size;
        readback
            .read_region_sync(
                self.ctx,
                tex,
                wgpu::TextureFormat::Rgba8Unorm,
                self.size,
                CaptureCropRect::full(w, h),
            )
            .expect(message)
    }
}

pub(super) fn tinted_panels() -> [BackdropBlurRegion; 2] {
    // Two distinct panels encoded into ONE CommandEncoder with different tints and blur radii:
    // verifies dynamic uniform ring offsets keep each panel's uniforms independent.
    [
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
    ]
}

pub(super) fn growth_regions() -> Vec<BackdropBlurRegion> {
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

    regions
}

pub(super) fn bgra_target(
    ctx: &VulkanHostContext,
    (w, h): (u32, u32),
) -> (wgpu::Texture, wgpu::TextureView) {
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
    (bgra_tex, bgra_view)
}

pub(super) fn colored_sources(
    ctx: &VulkanHostContext,
    (w, h): (u32, u32),
    total_sources: usize,
) -> Vec<(wgpu::Texture, wgpu::TextureView)> {
    let mut sources = Vec::with_capacity(total_sources);
    for idx in 0..total_sources {
        let color = [
            if idx == 0 { 240 } else { 20 },
            if idx + 1 == total_sources { 240 } else { 20 },
            120,
            255,
        ];
        let pixels = make_solid_rgba(w, h, color);
        sources.push(create_scene_texture(ctx, w, h, &pixels));
    }
    sources
}

pub(super) struct SourceFrames<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) sources: &'a [(wgpu::Texture, wgpu::TextureView)],
    pub(super) target: &'a wgpu::TextureView,
    pub(super) size: (u32, u32),
    pub(super) region: &'a BackdropBlurRegion,
}

impl SourceFrames<'_> {
    pub(super) fn assert_reinserted(&self, target_tex: &wgpu::Texture) {
        let (w, h) = self.size;
        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                self.ctx,
                target_tex,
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

    pub(super) fn draw(
        &self,
        pipeline: &mut BackdropBlurPipeline,
        index: usize,
        labels: (&str, &str),
    ) {
        let (label, message) = labels;
        pipeline.begin_frame();
        let scene = Scene {
            ctx: self.ctx,
            source: &self.sources[index].1,
            target: self.target,
            size: self.size,
        };
        scene.draw(
            pipeline,
            Panels::Cached(self.region, (index as u64 + 1, 1)),
            (label, message),
        );
    }
}

pub(super) struct PanelScene<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) src_view: &'a wgpu::TextureView,
    pub(super) size: (u32, u32),
}

impl PanelScene<'_> {
    pub(super) fn update(
        &self,
        pipe: &mut BackdropBlurPipeline,
        key: BackdropCacheKey,
        content: (&BackdropBlurRegion, BackdropContentFingerprint),
    ) -> (Option<CachedBackdropQuad>, BlurPassStats) {
        let (region, fp) = content;
        let ctx = self.ctx;
        pipe.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-cache-inv"),
            });
        let res = pipe
            .update_cached_backdrop(
                ctx,
                &mut enc,
                key,
                self.src_view,
                None,
                wgpu::TextureFormat::Rgba8Unorm,
                self.size,
                region,
                fp,
            )
            .expect("update_cached_backdrop");
        ctx.queue().submit(Some(enc.finish()));
        res
    }
}
