// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::sync::atomic::{AtomicU64, Ordering};

use kylver_core::hdr::{
    display_p3_to_bt2020_matrix, f32_to_f16_bits, mul_mat3_vec3, rec709_to_bt2020_matrix,
};
use kylver_tokens::hdr::DEFAULT_SDR_WHITE_NITS;

use super::hdr::{create_rgba16f_texture, encode_scene_to_f16};
use super::*;
use crate::compositor::{
    ALPHA_MODE_STRAIGHT, ICC_CACHE_CAPACITY, ICC_LUT_3D_SIZE, ICC_TRC_TABLE_LEN, IccProfilePayload,
    IccProfileUpload, QuadColorUniforms, readback_texture_rgba_f32,
};

const F16_ONE_BITS: u16 = 0x3c00;

struct TexRenderSpec {
    src_size: (u32, u32),
    dst_size: (u32, u32),
    pixel: [f32; 4],
    uniforms: QuadColorUniforms,
    icc_digest: Option<[u8; 32]>,
}

fn digest_from_u8(seed: u8) -> [u8; 32] {
    let mut d = [seed; 32];
    for (i, b) in d.iter_mut().enumerate() {
        *b = seed.wrapping_add(i as u8);
    }
    d
}

fn pack_rgba16f_trc(gamma: f32) -> Vec<u8> {
    let len = ICC_TRC_TABLE_LEN as usize;
    let denom = (len - 1) as f32;
    let mut bytes = Vec::with_capacity(len * 8);
    for i in 0..len {
        let bits = f32_to_f16_bits((i as f32 / denom).powf(gamma));
        for _ in 0..3 {
            bytes.extend_from_slice(&bits.to_le_bytes());
        }
        bytes.extend_from_slice(&F16_ONE_BITS.to_le_bytes());
    }
    bytes
}

fn pack_rgba16f_lut3d(size: u32, eval: impl Fn([f32; 3]) -> [f32; 3]) -> Vec<u8> {
    let n = size as usize;
    let denom = (n - 1) as f32;
    let mut bytes = Vec::with_capacity(n * n * n * 8);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let out = eval([r as f32 / denom, g as f32 / denom, b as f32 / denom]);
                bytes.extend_from_slice(&f32_to_f16_bits(out[0]).to_le_bytes());
                bytes.extend_from_slice(&f32_to_f16_bits(out[1]).to_le_bytes());
                bytes.extend_from_slice(&f32_to_f16_bits(out[2]).to_le_bytes());
                bytes.extend_from_slice(&F16_ONE_BITS.to_le_bytes());
            }
        }
    }
    bytes
}

fn upload_icc(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    digest: [u8; 32],
    payload: IccProfilePayload<'_>,
) -> bool {
    compositor
        .upload_icc_profile(ctx, IccProfileUpload { digest, payload })
        .expect("upload ICC profile")
}

fn upload_trc(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    digest: [u8; 32],
    bytes: &[u8],
) -> bool {
    upload_icc(
        ctx,
        compositor,
        digest,
        IccProfilePayload::MatrixTrc {
            trc_len: ICC_TRC_TABLE_LEN,
            trc_rgba16f_bytes: bytes,
        },
    )
}

fn render_tex_f16(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    spec: TexRenderSpec,
) -> [f32; 4] {
    static NEXT_TEX_ID: AtomicU64 = AtomicU64::new(9_000);
    let tex_id = NEXT_TEX_ID.fetch_add(1, Ordering::Relaxed);
    let pixels = vec![spec.pixel; (spec.src_size.0 * spec.src_size.1) as usize];
    let (_src_tex, src_view) = create_rgba16f_texture(ctx, spec.src_size, &pixels);
    let ext = [external(tex_id, &src_view)];
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(tex_id),
        quad: SceneQuad {
            color_uniforms: Some(spec.uniforms),
            icc_digest: spec.icc_digest,
            ..SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, spec.dst_size.0 as f32, spec.dst_size.1 as f32),
                ..WindowPose::default()
            })
        },
    }];
    let (out, _) = encode_scene_to_f16(
        ctx,
        compositor,
        &unscaled(spec.dst_size, [0.0; 4], &items),
        &mut SceneResources {
            external_views: &ext,
            ..SceneResources::default()
        },
    );
    readback_texture_rgba_f32(ctx, &out, spec.dst_size.0, spec.dst_size.1).expect("readback")[0]
}

fn render_tex_rgba8(
    ctx: &VulkanHostContext,
    compositor: &mut SceneCompositor,
    spec: TexRenderSpec,
) -> [u8; 4] {
    static NEXT_TEX_ID: AtomicU64 = AtomicU64::new(19_000);
    let tex_id = NEXT_TEX_ID.fetch_add(1, Ordering::Relaxed);
    let (_src_tex, src_view) = create_rgba16f_texture(ctx, (2, 2), &[spec.pixel; 4]);
    let ext = [external(tex_id, &src_view)];
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(tex_id),
        quad: SceneQuad {
            color_uniforms: Some(spec.uniforms),
            icc_digest: spec.icc_digest,
            ..SceneQuad::new(WindowPose {
                rect: Rect::new(0.0, 0.0, 2.0, 2.0),
                ..WindowPose::default()
            })
        },
    }];
    let target = render_target(ctx, "icc-sdr-out", (2, 2), wgpu::TextureFormat::Rgba8Unorm);
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    compositor
        .encode_scene_pass(
            ctx,
            &mut encoder,
            &view,
            wgpu::TextureFormat::Rgba8Unorm,
            &unscaled((2, 2), [0.0; 4], &items),
            &mut SceneResources {
                external_views: &ext,
                ..SceneResources::default()
            },
        )
        .expect("encode sdr icc pass");
    let _ = ctx.queue().submit([encoder.finish()]);
    let rgba = readback_texture_rgba(ctx, &target, 2, 2).expect("readback rgba8");
    pixel_at(&rgba, 2, 0, 0)
}

fn assert_rgb_close(actual: [f32; 4], expected: [f32; 3], tol: f32) {
    for i in 0..3 {
        assert!(
            (actual[i] - expected[i]).abs() <= tol,
            "channel {i}: actual={} expected={} (tol={tol})",
            actual[i],
            expected[i]
        );
    }
}

fn is_pure_green_corner(rgb: [f32; 3]) -> bool {
    rgb[0] < 0.01 && rgb[1] > 0.99 && rgb[2] < 0.01
}

#[test]
fn icc_cache_distinguishes_digests_sharing_first_16_bytes() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless vulkan");
    let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
    let digest_a = digest_from_u8(0x20);
    let mut digest_b = digest_a;
    digest_b[31] ^= 0x01;
    assert_eq!(digest_a[..16], digest_b[..16]);

    let trc_linear = pack_rgba16f_trc(1.0);
    let trc_dark = pack_rgba16f_trc(3.0);
    assert!(!upload_trc(&ctx, &mut compositor, digest_a, &trc_linear));
    assert!(!upload_trc(&ctx, &mut compositor, digest_b, &trc_dark));
    assert_eq!(compositor.icc_cache_stats().len, 2);

    let p3_mat = display_p3_to_bt2020_matrix();
    let uniforms =
        QuadColorUniforms::from_icc_matrix_trc(p3_mat, DEFAULT_SDR_WHITE_NITS, ALPHA_MODE_STRAIGHT);
    let out_a = render_tex_f16(
        &ctx,
        &mut compositor,
        TexRenderSpec {
            src_size: (2, 2),
            dst_size: (2, 2),
            pixel: [0.5, 0.5, 0.5, 1.0],
            uniforms,
            icc_digest: Some(digest_a),
        },
    );
    let out_b = render_tex_f16(
        &ctx,
        &mut compositor,
        TexRenderSpec {
            src_size: (2, 2),
            dst_size: (2, 2),
            pixel: [0.5, 0.5, 0.5, 1.0],
            uniforms,
            icc_digest: Some(digest_b),
        },
    );
    assert_rgb_close(out_a, [0.5 * DEFAULT_SDR_WHITE_NITS; 3], 1.5);
    assert_rgb_close(out_b, [0.5_f32.powf(3.0) * DEFAULT_SDR_WHITE_NITS; 3], 1.5);
    assert!(out_a[0] > out_b[0] + 50.0);

    // Fill cache to capacity, touch digest_a via render, then evict once: digest_b must drop first.
    for seed in 0..(ICC_CACHE_CAPACITY - 2) as u8 {
        assert!(!upload_trc(
            &ctx,
            &mut compositor,
            digest_from_u8(0x80 + seed),
            &trc_linear
        ));
    }
    let _ = render_tex_f16(
        &ctx,
        &mut compositor,
        TexRenderSpec {
            src_size: (2, 2),
            dst_size: (2, 2),
            pixel: [0.5, 0.5, 0.5, 1.0],
            uniforms,
            icc_digest: Some(digest_a),
        },
    );
    let extra = digest_from_u8(0xF0);
    assert!(!upload_trc(&ctx, &mut compositor, extra, &trc_linear));
    assert!(compositor.has_icc_profile(digest_a));
    assert!(!compositor.has_icc_profile(digest_b));
    assert!(compositor.has_icc_profile(extra));
}

#[test]
fn icc_cache_hits_on_identical_digest() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless vulkan");
    let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
    let trc_bytes = pack_rgba16f_trc(2.2);
    let d0 = digest_from_u8(0);
    assert!(!upload_trc(&ctx, &mut compositor, d0, &trc_bytes));
    assert!(upload_trc(&ctx, &mut compositor, d0, &trc_bytes));
    let stats = compositor.icc_cache_stats();
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.misses, 1);
    assert_eq!(stats.len, 1);
}

#[test]
fn icc_cache_evicts_lru_at_capacity_and_resets() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless vulkan");
    let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
    let trc_bytes = pack_rgba16f_trc(2.2);
    for seed in 0..ICC_CACHE_CAPACITY as u8 {
        assert!(!upload_trc(
            &ctx,
            &mut compositor,
            digest_from_u8(seed),
            &trc_bytes
        ));
    }
    assert_eq!(compositor.icc_cache_stats().evictions, 0);

    // Touch entry 0 so entry 1 becomes least recently used.
    let d0 = digest_from_u8(0);
    assert!(upload_trc(&ctx, &mut compositor, d0, &trc_bytes));

    let d16 = digest_from_u8(ICC_CACHE_CAPACITY as u8);
    assert!(!upload_trc(&ctx, &mut compositor, d16, &trc_bytes));
    let stats = compositor.icc_cache_stats();
    assert_eq!(stats.len, ICC_CACHE_CAPACITY);
    assert_eq!(stats.evictions, 1);
    assert!(compositor.has_icc_profile(d0));
    assert!(!compositor.has_icc_profile(digest_from_u8(1)));
    assert!(compositor.has_icc_profile(d16));

    compositor.reset_for_gpu_lost(&ctx).expect("reset");
    assert_eq!(compositor.icc_cache_stats().len, 0);
}

#[test]
fn icc_matrix_trc_renders_accurately_on_hdr_and_sdr_targets() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless vulkan");
    let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
    let digest = digest_from_u8(42);
    let trc_bytes = pack_rgba16f_trc(2.2);
    upload_trc(&ctx, &mut compositor, digest, &trc_bytes);

    let p3_mat = display_p3_to_bt2020_matrix();
    let uniforms =
        QuadColorUniforms::from_icc_matrix_trc(p3_mat, DEFAULT_SDR_WHITE_NITS, ALPHA_MODE_STRAIGHT);
    let spec_for = |src_size, pixel| TexRenderSpec {
        src_size,
        dst_size: (2, 2),
        pixel,
        uniforms,
        icc_digest: Some(digest),
    };

    let white = render_tex_f16(&ctx, &mut compositor, spec_for((2, 2), [1.0; 4]));
    assert_rgb_close(white, [DEFAULT_SDR_WHITE_NITS; 3], 1.5);

    let mid_expected = 0.5_f32.powf(2.2) * DEFAULT_SDR_WHITE_NITS;
    let mid = render_tex_f16(
        &ctx,
        &mut compositor,
        spec_for((2, 2), [0.5, 0.5, 0.5, 1.0]),
    );
    assert_rgb_close(mid, [mid_expected; 3], 1.5);

    let red = render_tex_f16(
        &ctx,
        &mut compositor,
        spec_for((2, 2), [1.0, 0.0, 0.0, 1.0]),
    );
    let red_expected = mul_mat3_vec3(p3_mat, [1.0, 0.0, 0.0]).map(|c| c * DEFAULT_SDR_WHITE_NITS);
    assert_rgb_close(red, red_expected, 2.0);

    let downscaled = render_tex_f16(
        &ctx,
        &mut compositor,
        spec_for((8, 8), [0.5, 0.5, 0.5, 1.0]),
    );
    assert_rgb_close(downscaled, [mid_expected; 3], 1.5);

    let sdr_white = render_tex_rgba8(&ctx, &mut compositor, spec_for((2, 2), [1.0; 4]));
    assert!(sdr_white[0] >= 253 && sdr_white[1] >= 253 && sdr_white[2] >= 253);
}

#[test]
fn icc_lut_3d_renders_accurately_and_handles_negative_wide_gamut() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless vulkan");
    let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
    let digest = digest_from_u8(77);
    let srgb_to_bt2020 = rec709_to_bt2020_matrix();
    let lut_bytes = pack_rgba16f_lut3d(ICC_LUT_3D_SIZE, |rgb| {
        if is_pure_green_corner(rgb) {
            [-0.25, 0.9, 0.05]
        } else {
            mul_mat3_vec3(srgb_to_bt2020, rgb.map(|c| c.powf(2.2)))
        }
    });
    upload_icc(
        &ctx,
        &mut compositor,
        digest,
        IccProfilePayload::Lut3d {
            lut_size: ICC_LUT_3D_SIZE,
            lut_rgba16f_bytes: &lut_bytes,
        },
    );

    let uniforms = QuadColorUniforms::from_icc_lut_3d(DEFAULT_SDR_WHITE_NITS, ALPHA_MODE_STRAIGHT);
    let spec_for = |src_size, pixel| TexRenderSpec {
        src_size,
        dst_size: (2, 2),
        pixel,
        uniforms,
        icc_digest: Some(digest),
    };

    let mid_expected = 0.5_f32.powf(2.2) * DEFAULT_SDR_WHITE_NITS;
    let mid = render_tex_f16(
        &ctx,
        &mut compositor,
        spec_for((2, 2), [0.5, 0.5, 0.5, 1.0]),
    );
    assert_rgb_close(mid, [mid_expected; 3], 2.0);

    let neg = render_tex_f16(
        &ctx,
        &mut compositor,
        spec_for((2, 2), [0.0, 1.0, 0.0, 1.0]),
    );
    assert!(neg.iter().all(|c| c.is_finite() && *c >= 0.0));
    assert!(neg[1] > 100.0);

    let sdr_neg = render_tex_rgba8(
        &ctx,
        &mut compositor,
        spec_for((2, 2), [0.0, 1.0, 0.0, 1.0]),
    );
    assert!(
        sdr_neg[1] > sdr_neg[0] && sdr_neg[1] > sdr_neg[2],
        "expected green-dominant chromaticity on SDR target, got {sdr_neg:?}"
    );

    let downscaled = render_tex_f16(
        &ctx,
        &mut compositor,
        spec_for((8, 8), [0.5, 0.5, 0.5, 1.0]),
    );
    assert_rgb_close(downscaled, [mid_expected; 3], 2.0);

    let sdr_mid = render_tex_rgba8(
        &ctx,
        &mut compositor,
        spec_for((2, 2), [0.5, 0.5, 0.5, 1.0]),
    );
    assert!(sdr_mid[0] > 100 && sdr_mid[0] < 155);
}

#[test]
fn icc_upload_rejects_mismatched_byte_lengths() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless vulkan");
    let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
    let err = compositor.upload_icc_profile(
        &ctx,
        IccProfileUpload {
            digest: digest_from_u8(99),
            payload: IccProfilePayload::Lut3d {
                lut_size: ICC_LUT_3D_SIZE,
                lut_rgba16f_bytes: &[0_u8; 16],
            },
        },
    );
    assert!(err.is_err());
}
