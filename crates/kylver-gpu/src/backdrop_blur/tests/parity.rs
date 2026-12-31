// SPDX-License-Identifier: MIT

use super::*;
use crate::compositor::{
    SceneCompositor, SceneFrame, SceneItem, SceneLoadOp, SceneResources, SceneTextureKey,
    readback_texture_rgba,
};
use crate::wgpu;
use kylver_core::WindowPose;
struct Case {
    label: &'static str,
    phys_size: (u32, u32),
    logical_size: [f32; 2],
    scale: f32,
    transform: OutputTransform,
    format: wgpu::TextureFormat,
    region: BackdropBlurRegion,
}

const CASES: [Case; 6] = [
    Case {
        label: "scale_1x_normal_rect_bar",
        phys_size: (240, 160),
        logical_size: [240.0, 160.0],
        scale: 1.0,
        transform: OutputTransform::Normal,
        format: wgpu::TextureFormat::Rgba8Unorm,
        region: BackdropBlurRegion {
            rect: Rect::new(0.0, 0.0, 240.0, 30.0),
            corner_radii_px: [0.0; 4],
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
            corner_radii_px: [12.0; 4],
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
            corner_radii_px: [10.0; 4],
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
            corner_radii_px: [14.0; 4],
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
            corner_radii_px: [0.0; 4],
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
            corner_radii_px: [8.0; 4],
            blur_px: 10,
            opacity_u8: 200,
            tint_rgba: [0.15, 0.25, 0.18, 0.26],
            shadow_radius_px: 6.0,
            shadow_offset: [0.0, 3.0],
            shadow_color: [0.0, 0.0, 0.0, 0.35],
        },
    },
];
impl Case {
    fn base_items(&self) -> [SceneItem<'static>; 4] {
        let [lw, lh] = self.logical_size;

        // High-contrast multi-colored logical base scene so any misalignment, UV flip, or
        // blending error stands out immediately.
        [
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(0.0, 0.0, lw * 0.5, lh * 0.5),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.95, 0.15, 0.20, 1.0],
                clip_rect: None,
                color_uniforms: None,
            },
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(lw * 0.5, 0.0, lw * 0.5, lh * 0.5),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.10, 0.85, 0.30, 1.0],
                clip_rect: None,
                color_uniforms: None,
            },
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(0.0, lh * 0.5, lw * 0.5, lh * 0.5),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.15, 0.30, 0.95, 1.0],
                clip_rect: None,
                color_uniforms: None,
            },
            SceneItem::SolidRect {
                pose: WindowPose {
                    rect: Rect::new(lw * 0.5, lh * 0.5, lw * 0.5, lh * 0.5),
                    ..WindowPose::default()
                },
                corner_radius_px: 0.0,
                color: [0.95, 0.80, 0.10, 1.0],
                clip_rect: None,
                color_uniforms: None,
            },
        ]
    }
    fn target(&self, ctx: &VulkanHostContext, label: &str) -> (wgpu::Texture, wgpu::TextureView) {
        let (out_w, out_h) = self.phys_size;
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
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    }
    fn frame<'a>(&self, items: &'a [SceneItem<'a>]) -> SceneFrame<'a> {
        let (out_w, out_h) = self.phys_size;
        SceneFrame {
            output_width: out_w,
            output_height: out_h,
            logical_size: self.logical_size,
            output_scale: self.scale,
            output_transform: self.transform,
            color_matrix: None,
            clear_color: [0.1, 0.1, 0.1, 1.0],
            hdr_chrome: None,
            items,
        }
    }
}
struct Frame<'a> {
    ctx: &'a VulkanHostContext,
    case: &'a Case,
    items: &'a [SceneItem<'a>],
    view: &'a wgpu::TextureView,
}
impl Frame<'_> {
    fn reference(&self, ref_comp: &mut SceneCompositor, ref_blur: &mut BackdropBlurPipeline) {
        let Self {
            ctx,
            case,
            items,
            view: ref_view,
        } = *self;
        ref_comp.begin_frame();
        ref_blur.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-ref-enc"),
            });
        let frame = case.frame(items);
        let mut res = SceneResources::default();
        ref_comp
            .encode_pass(
                ctx,
                &mut enc,
                ref_view,
                case.format,
                &frame,
                &mut res,
                SceneLoadOp::Clear,
            )
            .expect("encode ref base");
        let _ = ref_blur
            .encode_region_backdrop_transformed(
                ctx,
                &mut enc,
                ref_view,
                None,
                ref_view,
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

    fn update(
        &self,
        cached_blur: &mut BackdropBlurPipeline,
        enc: &mut wgpu::CommandEncoder,
        identity: (BackdropCacheKey, BackdropContentFingerprint),
    ) -> CachedBackdropQuad {
        let (cache_key, fp) = identity;
        let case = self.case;
        let (maybe_quad, stats) = cached_blur
            .update_cached_backdrop_transformed(
                self.ctx,
                enc,
                cache_key,
                self.view,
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
        maybe_quad.expect("cold miss must return CachedBackdropQuad")
    }
    fn populate(
        &self,
        cached_comp: &mut SceneCompositor,
        cached_blur: &mut BackdropBlurPipeline,
        identity: (BackdropCacheKey, BackdropContentFingerprint),
    ) -> CachedBackdropQuad {
        let Self {
            ctx,
            case,
            items,
            view: cold_view,
        } = *self;

        cached_comp.begin_frame();
        cached_blur.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-cold-enc"),
            });
        let frame = case.frame(items);
        let mut res = SceneResources::default();
        cached_comp
            .encode_pass(
                ctx,
                &mut enc,
                cold_view,
                case.format,
                &frame,
                &mut res,
                SceneLoadOp::Clear,
            )
            .expect("encode cold base");
        let quad = self.update(cached_blur, &mut enc, identity);
        let overlay_items = [SceneItem::PhysicalTexturedQuad {
            texture: SceneTextureKey::CachedBackdrop(quad.key),
            phys_rect: quad.phys_rect,
            color_uniforms: None,
        }];
        let overlay_frame = SceneFrame {
            items: &overlay_items,
            ..frame
        };
        let mut overlay_res = SceneResources {
            backdrop_blur: Some(cached_blur),
            ..SceneResources::default()
        };
        cached_comp
            .encode_pass(
                ctx,
                &mut enc,
                cold_view,
                case.format,
                &overlay_frame,
                &mut overlay_res,
                SceneLoadOp::Load,
            )
            .expect("encode cold overlay");
        ctx.queue().submit(Some(enc.finish()));
        quad
    }
    fn warm(
        &self,
        cached_comp: &mut SceneCompositor,
        cached_blur: &BackdropBlurPipeline,
        hit_quad: CachedBackdropQuad,
    ) {
        let Self {
            ctx,
            case,
            items: base_items,
            view: hit_view,
        } = *self;
        let mut single_pass_items = base_items.to_vec();
        single_pass_items.push(SceneItem::PhysicalTexturedQuad {
            texture: SceneTextureKey::CachedBackdrop(hit_quad.key),
            phys_rect: hit_quad.phys_rect,
            color_uniforms: None,
        });
        let frame = case.frame(&single_pass_items);
        let mut res = SceneResources {
            backdrop_blur: Some(cached_blur),
            ..SceneResources::default()
        };
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-hit-enc"),
            });
        cached_comp
            .encode_scene_pass(ctx, &mut enc, hit_view, case.format, &frame, &mut res)
            .expect("encode single-pass cached frame");
        assert_eq!(
            cached_comp.stats().render_passes_last_frame,
            1,
            "{}: warm cache hit must execute strictly 1 SceneCompositor pass",
            case.label
        );
        ctx.queue().submit(Some(enc.finish()));
    }
}
fn compare_pixels(case: &Case, ref_rgba: &[u8], hit_rgba: &[u8]) {
    let (out_w, out_h) = case.phys_size;
    // Compare EVERY pixel against the uncached split-pass reference (allowing <= 1 LSB
    // for intermediate 8-bit quantization on anti-aliased edges / sRGB blending).
    let mut max_diff = 0_u8;
    let mut mismatch_pixel = (0_u32, 0_u32, [0_u8; 4], [0_u8; 4]);
    for y in 0..out_h {
        for x in 0..out_w {
            let r_px = pixel_at(ref_rgba, out_w, x, y);
            let h_px = pixel_at(hit_rgba, out_w, x, y);
            let d = (0..4)
                .map(|c| r_px[c].abs_diff(h_px[c]))
                .max()
                .expect("RGBA has four channels");
            if d > max_diff {
                max_diff = d;
                mismatch_pixel = (x, y, r_px, h_px);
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
pub(super) fn compare_frames(ctx: &VulkanHostContext) {
    for (case_idx, case) in CASES.iter().enumerate() {
        let (out_w, out_h) = case.phys_size;
        let base_items = case.base_items();
        let make_target = |label| case.target(ctx, label);
        // 1. Reference uncached split-pass rendering.
        let mut ref_comp = SceneCompositor::new(ctx).expect("ref compositor");
        let mut ref_blur = BackdropBlurPipeline::new();
        let (ref_tex, ref_view) = make_target("kylver-test-ref-blur");
        Frame {
            ctx,
            case,
            items: &base_items,
            view: &ref_view,
        }
        .reference(&mut ref_comp, &mut ref_blur);
        let ref_rgba = readback_texture_rgba(ctx, &ref_tex, out_w, out_h).expect("readback ref");

        // 2. Cached path — Frame 1 (cold miss) populates the per-panel cached texture.
        let mut cached_comp = SceneCompositor::new(ctx).expect("cached compositor");
        let mut cached_blur = BackdropBlurPipeline::new();
        let cache_key = BackdropCacheKey::new(1, (case_idx as u64) + 1);
        let fp = BackdropContentFingerprint(0x1234_5678_9abc_def0);
        let (cold_tex, cold_view) = make_target("kylver-test-cold-blur");
        let cached_quad = Frame {
            ctx,
            case,
            items: &base_items,
            view: &cold_view,
        }
        .populate(&mut cached_comp, &mut cached_blur, (cache_key, fp));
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
        Frame {
            ctx,
            case,
            items: &base_items,
            view: &hit_view,
        }
        .warm(&mut cached_comp, &cached_blur, hit_quad);
        let hit_rgba = readback_texture_rgba(ctx, &hit_tex, out_w, out_h).expect("readback hit");
        let cold_rgba = readback_texture_rgba(ctx, &cold_tex, out_w, out_h).expect("readback cold");

        assert_eq!(
            cold_rgba, hit_rgba,
            "{}: warm cache hit pixels must be bit-exact with cold cached frame",
            case.label
        );

        compare_pixels(case, &ref_rgba, &hit_rgba);
    }
}
