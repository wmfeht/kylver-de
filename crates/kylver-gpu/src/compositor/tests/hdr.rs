// SPDX-License-Identifier: MIT

//! Headless `llvmpipe` tests for `scene_hdr.wgsl`, `hdr_output.wgsl`, `blur.wgsl` HDR clamp,
//! uniform ABI sizes, WGSL `vec4<f32>` compliance, SDR/HDR shadow round-trips, and SSD seams.

use super::*;
use crate::backdrop_blur::{
    BackdropBlurPipeline, BackdropBlurRegion, BackdropCacheKey, BackdropContentFingerprint,
    BlurColorTarget,
};
use crate::capture_readback::CAPTURE_BLIT_WGSL;
use crate::compositor::hdr_uniforms::{COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020, SDR_EOTF_BT1886};
use crate::compositor::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_STRAIGHT, COLOR_FLAG_OUTPUT_IS_SDR,
    HDR_OUTPUT_WGSL, HdrOutputEncodeParams, HdrOutputEncodePass, HdrOutputUniforms,
    HdrQuadUniforms, INPUT_KIND_PQ, OutputTargetEncoding, PhysicalRect, QuadColorUniforms,
    SCENE_HDR_WGSL, ScenePipelineMode, readback_texture_rgb10a2, readback_texture_rgba_f32,
};
use kylver_core::hdr::{
    LuminanceRange, PQ_MAX_NITS, bt1886_k, bt2020_to_rec709_matrix, decode_bt1886_scalar,
    identity_mat3, linear_to_pq, rec709_to_bt2020_matrix,
};
use kylver_tokens::hdr::{
    DEFAULT_SDR_WHITE_NITS, HdrContentConfig, SdrEotfMode, SdrToHdrConfig, ToneMapOperator,
};

const BLUR_WGSL: &str = include_str!("../../shaders/blur.wgsl");
const HDR_COMMON_WGSL: &str = include_str!("../../shaders/hdr_common.wgsl");

fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = (bits >> 16) & 0x8000;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x007f_ffff;
    if exp >= 31 {
        return (sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 }) as u16;
    }
    if exp <= 0 {
        return sign as u16;
    }
    (sign | ((exp as u32) << 10) | (mant >> 13)) as u16
}

pub(super) fn create_rgba16f_texture(
    ctx: &VulkanHostContext,
    (width, height): (u32, u32),
    pixels: &[[f32; 4]],
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-test-src-f16"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut raw = Vec::with_capacity(pixels.len() * 8);
    for px in pixels {
        for &c in px {
            raw.extend_from_slice(&f32_to_f16_bits(c).to_le_bytes());
        }
    }
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &raw,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 8),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

pub(super) fn encode_scene_to_f16(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    frame: &SceneFrame<'_>,
    resources: &mut SceneResources<'_>,
) -> (wgpu::Texture, wgpu::TextureView) {
    let target = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-test-scene-f16"),
        size: wgpu::Extent3d {
            width: frame.output_width,
            height: frame.output_height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-test-scene-enc"),
        });
    compositor
        .encode_scene_pass(
            ctx,
            &mut enc,
            &view,
            wgpu::TextureFormat::Rgba16Float,
            frame,
            resources,
        )
        .expect("encode HDR scene pass");
    let _ = ctx.queue().submit([enc.finish()]);
    (target, view)
}

pub(super) fn run_hdr_output(
    ctx: &VulkanHostContext,
    pass: &mut HdrOutputEncodePass,
    src_view: &wgpu::TextureView,
    dst_format: wgpu::TextureFormat,
    params: &HdrOutputEncodeParams,
    damage: Option<&[PhysicalRect]>,
) -> wgpu::Texture {
    let target = render_target(ctx, "hdr-test-output", params.output_size, dst_format);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-test-output-enc"),
        });
    pass.begin_frame();
    let _ = pass
        .encode(ctx, &mut enc, src_view, &view, dst_format, params, damage)
        .expect("encode HdrOutputEncodePass");
    let _ = ctx.queue().submit([enc.finish()]);
    target
}

#[test]
fn uniform_sizes_and_wgsl_uniform_layout_have_no_array_f32_4() {
    const {
        assert!(size_of::<QuadColorUniforms>() == 128);
        assert!(size_of::<HdrQuadUniforms>() == 256);
        assert!(size_of::<HdrOutputUniforms>() == 112);
    }
    for (name, wgsl) in [
        ("hdr_common.wgsl", HDR_COMMON_WGSL),
        ("scene_hdr.wgsl", SCENE_HDR_WGSL),
        ("hdr_output.wgsl", HDR_OUTPUT_WGSL),
        ("capture_blit.wgsl", CAPTURE_BLIT_WGSL),
        ("blur.wgsl", BLUR_WGSL),
    ] {
        let code_has_array_f32_4 = wgsl
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .any(|line| line.contains("array<f32, 4>"));
        assert!(
            !code_has_array_f32_4,
            "{name} must never declare array<f32, 4> in uniform address space"
        );
    }
    let mat = bt2020_to_rec709_matrix();
    assert!((mat[0][0] - 1.660_491).abs() < 1e-5);
    assert!((mat[1][1] - 1.132_899_9).abs() < 1e-5);
    assert!((mat[2][2] - 1.118_729_7).abs() < 1e-5);

    // Compile all HDR shaders through wgpu/naga validation.
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    for (label, src) in [
        ("validate-scene-hdr", SCENE_HDR_WGSL),
        ("validate-hdr-output", HDR_OUTPUT_WGSL),
        ("validate-capture-blit", CAPTURE_BLIT_WGSL),
        ("validate-blur", BLUR_WGSL),
    ] {
        let _module = ctx
            .device()
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(src.into()),
            });
    }
}

#[test]
fn sdr_white_203_nits_maps_to_pq_594_and_true_black_is_zero() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let mut encode_pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let chrome = QuadColorUniforms::desktop_chrome_sdr(
        DEFAULT_SDR_WHITE_NITS,
        SdrEotfMode::Gamma22,
        ALPHA_MODE_STRAIGHT,
    );
    let items = [
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 8.0, 8.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [1.0, 1.0, 1.0, 1.0],
            clip_rect: None,
            color_uniforms: Some(chrome),
        },
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(8.0, 0.0, 8.0, 8.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [0.0, 0.0, 0.0, 1.0],
            clip_rect: None,
            color_uniforms: Some(chrome),
        },
    ];
    let frame = SceneFrame {
        output_width: 16,
        output_height: 8,
        clear_color: [0.0, 0.0, 0.0, 1.0],
        hdr_chrome: Some(chrome),
        items: &items,
        ..SceneFrame::default()
    };
    let mut res = SceneResources::default();
    let (_scene_tex, scene_view) = encode_scene_to_f16(&ctx, &mut compositor, &frame, &mut res);
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (16, 8),
        dither_scale: 0.0,
        effective_peak_nits: 1000.0,
        ..HdrOutputEncodeParams::default()
    };
    let pq_tex = run_hdr_output(
        &ctx,
        &mut encode_pass,
        &scene_view,
        wgpu::TextureFormat::Rgb10a2Unorm,
        &params,
        None,
    );
    let pq_px = readback_texture_rgb10a2(&ctx, &pq_tex, 16, 8).expect("readback pq10");
    let white = pq_px[4 * 16 + 4];
    let black = pq_px[4 * 16 + 12];
    for ch in 0..3 {
        assert!(
            white[ch].abs_diff(594) <= 1,
            "203 nits white channel {ch} must be 594/1023 +-1, got {white:?}"
        );
        assert_eq!(black[ch], 0, "true black must stay strictly 0/1023");
    }
}

#[test]
fn near_black_round_trips_across_hdr_output_and_stage_6b_matches_sdr_fast() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let mut encode_pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let codes = [10_u8, 20, 30, 255];

    for eotf in [SdrEotfMode::Gamma22, SdrEotfMode::SrgbPiecewise] {
        let chrome = QuadColorUniforms::desktop_chrome_sdr(
            DEFAULT_SDR_WHITE_NITS,
            eotf,
            ALPHA_MODE_STRAIGHT,
        );
        let items: Vec<SceneItem<'_>> = codes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let v = f32::from(c) / 255.0;
                SceneItem::SolidRect {
                    pose: WindowPose {
                        rect: Rect::new((i * 4) as f32, 0.0, 4.0, 4.0),
                        ..WindowPose::default()
                    },
                    corner_radius_px: 0.0,
                    color: [v, v, v, 1.0],
                    clip_rect: None,
                    color_uniforms: Some(chrome),
                }
            })
            .collect();
        let frame = SceneFrame {
            output_width: 16,
            output_height: 4,
            hdr_chrome: Some(chrome),
            items: &items,
            ..SceneFrame::default()
        };
        let mut res = SceneResources::default();
        let (_tex, view) = encode_scene_to_f16(&ctx, &mut compositor, &frame, &mut res);
        for dst_format in [
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        ] {
            let params = HdrOutputEncodeParams {
                encoding: OutputTargetEncoding::SdrSrgb,
                output_size: (16, 4),
                capture_sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
                source_max_nits: DEFAULT_SDR_WHITE_NITS,
                sdr_oetf: eotf,
                ..HdrOutputEncodeParams::default()
            };
            let out = run_hdr_output(&ctx, &mut encode_pass, &view, dst_format, &params, None);
            let rgba = readback_texture_rgba(&ctx, &out, 16, 4).expect("readback sdr");
            for (i, &expected) in codes.iter().enumerate() {
                let got = pixel_at(&rgba, 16, (i * 4 + 2) as u32, 2)[0];
                assert!(
                    got.abs_diff(expected) <= 1,
                    "{eotf:?} {dst_format:?}: expected {expected}, got {got}"
                );
            }
        }
    }

    // Verify scene_hdr.wgsl Stage 6b `output_is_sdr` matches SdrFast (10/255 -> 10/255).
    let sdr_cfg = SdrToHdrConfig {
        eotf: SdrEotfMode::SrgbPiecewise,
        ..SdrToHdrConfig::default()
    };
    let sdr_color = QuadColorUniforms::from_sdr_config(
        &sdr_cfg,
        rec709_to_bt2020_matrix(),
        ALPHA_MODE_STRAIGHT,
    )
    .with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS);
    assert_eq!(
        sdr_color.color_flags & COLOR_FLAG_OUTPUT_IS_SDR,
        COLOR_FLAG_OUTPUT_IS_SDR
    );
    let v10 = 10.0 / 255.0;
    let items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 8.0, 8.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color: [v10, v10, v10, 1.0],
        clip_rect: None,
        color_uniforms: Some(sdr_color),
    }];
    let frame = unscaled((8, 8), [0.0, 0.0, 0.0, 1.0], &items);
    let mut res = SceneResources::default();
    let rgba = compositor
        .render_offscreen_rgba(&ctx, &frame, &mut res)
        .expect("render Stage 6b");
    let got = pixel_at(&rgba, 8, 4, 4)[0];
    assert!(got.abs_diff(10) <= 1, "Stage 6b 10/255 got {got}");
    assert!(compositor.gpu.pipelines.contains_key(&(
        wgpu::TextureFormat::Rgba8Unorm,
        ScenePipelineMode::SdrWithHdrTonemap
    )));
}

#[test]
fn ssd_and_app_30_255_share_exact_gamma22_luminance_with_zero_seam() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let v30 = 30.0 / 255.0;
    let cfg = SdrToHdrConfig {
        eotf: SdrEotfMode::Gamma22,
        ..SdrToHdrConfig::default()
    };
    let app_u =
        QuadColorUniforms::from_sdr_config(&cfg, rec709_to_bt2020_matrix(), ALPHA_MODE_STRAIGHT);
    let chrome_u = QuadColorUniforms::desktop_chrome_sdr(
        DEFAULT_SDR_WHITE_NITS,
        SdrEotfMode::Gamma22,
        ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
    );
    let (ssd_tex, ssd_view) = create_rgba_texture_solid(&ctx, (8, 8), [30, 30, 30, 255]);
    let _keep = ssd_tex;
    let ext = [external(42, &ssd_view)];
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            el().w_full()
                .h_full()
                .fill(Color::srgba_u8(30, 30, 30, 255))
        },
        (8.0, 8.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);
    let ssd_instances = rt.instances.clone();
    let items = [
        SceneItem::SolidRect {
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 8.0, 8.0),
                ..WindowPose::default()
            },
            corner_radius_px: 0.0,
            color: [v30, v30, v30, 1.0],
            clip_rect: None,
            color_uniforms: Some(app_u),
        },
        SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(42),
            quad: SceneQuad {
                color_uniforms: Some(chrome_u),
                ..SceneQuad::new(WindowPose {
                    rect: Rect::new(8.0, 0.0, 8.0, 8.0),
                    ..WindowPose::default()
                })
            },
        },
        SceneItem::SsdOverlay(SsdDrawItem {
            window_id: WindowId(77),
            pose: WindowPose {
                rect: Rect::new(16.0, 0.0, 8.0, 8.0),
                ..WindowPose::default()
            },
            instances: &ssd_instances,
            content_revision: Some(1),
            color_uniforms: Some(chrome_u),
        }),
    ];
    let frame = SceneFrame {
        output_width: 24,
        output_height: 8,
        hdr_chrome: Some(chrome_u),
        items: &items,
        ..SceneFrame::default()
    };
    let mut res = SceneResources {
        external_views: &ext,
        ssd_atlas: Some(&mut rt.text.atlas),
        ..SceneResources::default()
    };
    let (tex, _) = encode_scene_to_f16(&ctx, &mut compositor, &frame, &mut res);
    let px = readback_texture_rgba_f32(&ctx, &tex, 24, 8).expect("readback f32");
    let app_px = px[4 * 24 + 4];
    let tex_px = px[4 * 24 + 12];
    let ssd_px = px[4 * 24 + 20];
    for ch in 0..3 {
        assert!(
            (app_px[ch] - tex_px[ch]).abs() <= 1e-3,
            "30/255 textured seam detected on ch {ch}: app={app_px:?} tex={tex_px:?}"
        );
        assert!(
            (app_px[ch] - ssd_px[ch]).abs() <= 1e-3,
            "30/255 SsdOverlay seam detected on ch {ch}: app={app_px:?} ssd={ssd_px:?}"
        );
    }
}

fn create_rgba_texture_solid(
    ctx: &VulkanHostContext,
    (w, h): (u32, u32),
    rgba: [u8; 4],
) -> (wgpu::Texture, wgpu::TextureView) {
    let pixels: Vec<u8> = rgba
        .iter()
        .copied()
        .cycle()
        .take((w * h * 4) as usize)
        .collect();
    let (view, tex) = create_rgba_texture(ctx, w, h, &pixels);
    (tex, view)
}

#[test]
fn hdr_backdrop_blur_clamps_1000_nit_taps_and_keys_cache_on_white_nits() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut blur = BackdropBlurPipeline::new();
    let white_nits = 200.0;
    blur.set_color_target(BlurColorTarget::HdrLinearBt2020 {
        white_nits,
        sdr_eotf: SdrEotfMode::Gamma22,
    });
    let bright = vec![[1000.0_f32, 1000.0, 1000.0, 1.0]; 64 * 64];
    let (_src_tex, src_view) = create_rgba16f_texture(&ctx, (64, 64), &bright);
    let dst_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-blur-dst"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let dst_view = dst_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let region = BackdropBlurRegion {
        rect: Rect::new(8.0, 8.0, 48.0, 48.0),
        corner_radius_px: 0.0,
        blur_px: 8,
        opacity_u8: 0,
        tint_rgba: [0.0; 4],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0; 4],
    };
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-blur-enc"),
        });
    let _ = blur
        .encode_region_backdrop(
            &ctx,
            &mut enc,
            &src_view,
            &dst_view,
            wgpu::TextureFormat::Rgba16Float,
            (64, 64),
            &region,
        )
        .expect("encode HDR blur");
    let _ = ctx.queue().submit([enc.finish()]);
    let px = readback_texture_rgba_f32(&ctx, &dst_tex, 64, 64).expect("readback blur");
    let center = px[32 * 64 + 32];
    let ceiling = 1.5 * white_nits;
    assert!(
        center[0] <= ceiling + 2.0 && center[0] >= ceiling - 2.0,
        "1000-nit backdrop behind HDR blur must clamp to 1.5x white ({ceiling}), got {center:?}"
    );

    // Cache signature must distinguish white_nits and SDR EOTF.
    let key = BackdropCacheKey::new(1, 7);
    let fp = BackdropContentFingerprint(123);
    let mut enc2 = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-blur-cache"),
        });
    let (quad, _) = blur
        .update_cached_backdrop(
            &ctx,
            &mut enc2,
            key,
            &src_view,
            None,
            wgpu::TextureFormat::Rgba16Float,
            (64, 64),
            &region,
            fp,
        )
        .expect("populate cached HDR backdrop");
    let _ = ctx.queue().submit([enc2.finish()]);
    assert!(quad.is_some());
    assert!(
        blur.lookup_cached_backdrop(key, wgpu::TextureFormat::Rgba16Float, (64, 64), &region, fp)
            .is_some()
    );
    blur.set_color_target(BlurColorTarget::HdrLinearBt2020 {
        white_nits: 300.0,
        sdr_eotf: SdrEotfMode::Gamma22,
    });
    assert!(
        blur.lookup_cached_backdrop(key, wgpu::TextureFormat::Rgba16Float, (64, 64), &region, fp)
            .is_none(),
        "changing chrome white_nits must invalidate cached backdrop lookup"
    );
    blur.set_color_target(BlurColorTarget::HdrLinearBt2020 {
        white_nits,
        sdr_eotf: SdrEotfMode::SrgbPiecewise,
    });
    assert!(
        blur.lookup_cached_backdrop(key, wgpu::TextureFormat::Rgba16Float, (64, 64), &region, fp)
            .is_none(),
        "changing output SDR EOTF must invalidate cached backdrop lookup"
    );
}

#[test]
fn hdr_scissored_transparent_clear_overwrites_damaged_pixels_to_zero() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-clear-target"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut res = SceneResources::default();
    let white_frame = SceneFrame {
        output_width: 16,
        output_height: 16,
        clear_color: [1.0, 1.0, 1.0, 1.0],
        items: &[],
        ..SceneFrame::default()
    };
    let clear_frame = SceneFrame {
        output_width: 16,
        output_height: 16,
        clear_color: [0.0, 0.0, 0.0, 0.0],
        items: &[],
        ..SceneFrame::default()
    };
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-scissored-clear"),
        });
    compositor.begin_frame();
    compositor
        .encode_pass(
            &ctx,
            &mut enc,
            &view,
            wgpu::TextureFormat::Rgba16Float,
            &white_frame,
            &mut res,
            SceneLoadOp::Clear,
        )
        .expect("fill white");
    compositor
        .encode_pass_with_damage(
            &ctx,
            &mut enc,
            &view,
            wgpu::TextureFormat::Rgba16Float,
            &clear_frame,
            &mut res,
            SceneLoadOp::Clear,
            Some(&[PhysicalRect::new(4, 4, 8, 8)]),
        )
        .expect("scissored transparent clear");
    let _ = ctx.queue().submit([enc.finish()]);
    let px = readback_texture_rgba_f32(&ctx, &tex, 16, 16).expect("readback f32");
    assert!(px[0][0] > 100.0, "outside scissor must remain ~203 nits");
    assert_eq!(
        px[8 * 16 + 8],
        [0.0, 0.0, 0.0, 0.0],
        "transparent scissored clear must overwrite damaged pixel to 0"
    );
}

pub(super) fn render_solid_f16_pixel(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    color: [f32; 4],
    uniforms: QuadColorUniforms,
) -> [f32; 4] {
    let items = [SceneItem::SolidRect {
        pose: WindowPose {
            rect: Rect::new(0.0, 0.0, 2.0, 2.0),
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color,
        clip_rect: None,
        color_uniforms: Some(uniforms),
    }];
    let (out, _) = encode_scene_to_f16(
        ctx,
        compositor,
        &unscaled((2, 2), [0.0; 4], &items),
        &mut SceneResources::default(),
    );
    readback_texture_rgba_f32(ctx, &out, 2, 2).expect("f32")[0]
}

pub(super) fn sdr_u(eotf: SdrEotfMode) -> QuadColorUniforms {
    let cfg = SdrToHdrConfig {
        sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
        eotf,
        ..SdrToHdrConfig::default()
    };
    QuadColorUniforms::from_sdr_config(&cfg, rec709_to_bt2020_matrix(), ALPHA_MODE_STRAIGHT)
}

#[test]
fn explicit_srgb_and_bt1886_decode_differ_from_untagged_gamma22() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let v10 = 10.0 / 255.0;
    let srgb_px = render_solid_f16_pixel(
        &ctx,
        &mut compositor,
        [v10, v10, v10, 1.0],
        sdr_u(SdrEotfMode::SrgbPiecewise),
    );
    let g22_px = render_solid_f16_pixel(
        &ctx,
        &mut compositor,
        [v10, v10, v10, 1.0],
        sdr_u(SdrEotfMode::Gamma22),
    );
    assert!(
        srgb_px[0] > g22_px[0] * 3.0,
        "srgb={srgb_px:?} g22={g22_px:?}"
    );

    let range = LuminanceRange {
        min_nits: 0.5,
        max_nits: 100.0,
    };
    let bt_u = sdr_u(SdrEotfMode::Bt1886 {
        min_lum: range.min_nits,
        max_lum: range.max_nits,
    });
    assert_eq!(bt_u.sdr_eotf_mode, SDR_EOTF_BT1886);
    assert!((bt_u.params_c[3] - bt1886_k(range)).abs() < 1e-6);

    let bt_black = render_solid_f16_pixel(&ctx, &mut compositor, [0.0, 0.0, 0.0, 1.0], bt_u);
    let want_black = decode_bt1886_scalar(0.0, range) * DEFAULT_SDR_WHITE_NITS;
    assert!(
        (bt_black[0] - want_black).abs() < 0.05,
        "bt1886 black={bt_black:?} want={want_black}"
    );
    let bt_mid = render_solid_f16_pixel(&ctx, &mut compositor, [0.5, 0.5, 0.5, 1.0], bt_u);
    let want_mid = decode_bt1886_scalar(0.5, range) * DEFAULT_SDR_WHITE_NITS;
    assert!(
        (bt_mid[0] - want_mid).abs() < 0.5,
        "bt1886 mid={bt_mid:?} want={want_mid}"
    );

    let bt_zero_u = sdr_u(SdrEotfMode::Bt1886 {
        min_lum: 0.0,
        max_lum: 100.0,
    });
    let g24_mid = render_solid_f16_pixel(
        &ctx,
        &mut compositor,
        [0.5, 0.5, 0.5, 1.0],
        sdr_u(SdrEotfMode::Gamma24),
    );
    let bt_zero_mid =
        render_solid_f16_pixel(&ctx, &mut compositor, [0.5, 0.5, 0.5, 1.0], bt_zero_u);
    assert!((bt_zero_mid[0] - g24_mid[0]).abs() < 1e-2);
}

#[test]
fn step_b4_denominator_guard_and_maxrgb_midtone_gamma_preserve_hue() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let target_peak = 1000.0;
    let target_peak_pq = linear_to_pq(target_peak / PQ_MAX_NITS);

    let clamped_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        black_level_offset: -5.0,
        ..HdrContentConfig::default()
    };
    let clamped_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &clamped_cfg,
        identity_mat3(),
        target_peak,
        target_peak,
        ALPHA_MODE_STRAIGHT,
    );
    assert!((clamped_u.params_b[0] - (-0.5 * target_peak_pq)).abs() < 1e-5);

    let mut raw_u = clamped_u;
    raw_u.params_b[0] = -target_peak_pq;
    let pq_500 = linear_to_pq(500.0 / PQ_MAX_NITS);
    let guarded_px =
        render_solid_f16_pixel(&ctx, &mut compositor, [pq_500, pq_500, pq_500, 1.0], raw_u);
    assert!(guarded_px.iter().all(|c| c.is_finite() && *c >= 0.0));

    let gamma_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        midtone_gamma: 1.6,
        ..HdrContentConfig::default()
    };
    let gamma_u = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &gamma_cfg,
        identity_mat3(),
        4000.0,
        target_peak,
        ALPHA_MODE_STRAIGHT,
    );
    let straddle = [
        linear_to_pq(2000.0 / PQ_MAX_NITS),
        linear_to_pq(600.0 / PQ_MAX_NITS),
        linear_to_pq(200.0 / PQ_MAX_NITS),
        1.0,
    ];
    let px = render_solid_f16_pixel(&ctx, &mut compositor, straddle, gamma_u);
    assert!((px[0] - 2000.0).abs() < 20.0);
    assert!((px[1] - 600.0).abs() < 10.0);
    assert!((px[2] - 200.0).abs() < 5.0);
}

#[test]
fn calibrated_sdr_linear_bt2020_skips_rec709_and_oetf_tail() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");
    let [r0, r1, r2] = QuadColorUniforms::mat3_to_rows(identity_mat3());

    let mut path_a = sdr_u(SdrEotfMode::Gamma22)
        .with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS)
        .with_calibrated_sdr_linear_bt2020(true);
    assert_eq!(
        path_a.color_flags & COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020,
        COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020
    );
    path_a.primaries_row0 = r0;
    path_a.primaries_row1 = r1;
    path_a.primaries_row2 = r2;
    let red_a = render_solid_f16_pixel(&ctx, &mut compositor, [1.0, 0.0, 0.0, 1.0], path_a);
    assert!((red_a[0] - 1.0).abs() < 1e-3 && red_a[1].abs() < 1e-3 && red_a[2].abs() < 1e-3);
    let mid_a = render_solid_f16_pixel(&ctx, &mut compositor, [0.5, 0.5, 0.5, 1.0], path_a);
    assert!(
        (mid_a[0] - 0.5_f32.powf(2.2)).abs() < 1e-2,
        "must remain linear, got {mid_a:?}"
    );

    let pq_cfg = HdrContentConfig {
        tone_map: ToneMapOperator::Passthrough,
        ..HdrContentConfig::default()
    };
    let path_b = QuadColorUniforms::from_hdr_config(
        INPUT_KIND_PQ,
        &pq_cfg,
        identity_mat3(),
        203.0,
        203.0,
        ALPHA_MODE_STRAIGHT,
    )
    .with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS)
    .with_calibrated_sdr_linear_bt2020(true);
    let pq_white = linear_to_pq(DEFAULT_SDR_WHITE_NITS / PQ_MAX_NITS);
    let red_b = render_solid_f16_pixel(&ctx, &mut compositor, [pq_white, 0.0, 0.0, 1.0], path_b);
    assert!((red_b[0] - 1.0).abs() < 1e-2 && red_b[1].abs() < 1e-3 && red_b[2].abs() < 1e-3);
}
