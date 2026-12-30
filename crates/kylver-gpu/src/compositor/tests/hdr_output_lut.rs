// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::fmt::Write as _;

use kylver_core::hdr::{
    CubeLut, CubeOutputBounds, identity_mat3, linear_to_pq, night_light_bt2020_matrix, parse_cube,
    parse_cube_with_bounds,
};
use kylver_protocol::ipc::CalibrationPatchEncoding;
use kylver_tokens::hdr::{DEFAULT_SDR_WHITE_NITS, SdrEotfMode};

use super::hdr::create_rgba16f_texture;
use super::*;
use crate::compositor::{
    CalibrationPatchParams, FLAG_CALIBRATION_LUT_ACTIVE, FLAG_LUT_OUTPUT_IS_ENCODED,
    FLAG_LUT_TETRAHEDRAL, FLAG_RAW_PATCH_BYPASS, HdrOutputCalibration, HdrOutputEncodeOptions,
    HdrOutputEncodeParams, HdrOutputEncodePass, HdrOutputEncodeTarget, HdrOutputUniforms,
    LUT_SHAPER_MODE_MASK, LUT_SHAPER_MODE_SHIFT, LutShaperMode, OutputLutDescriptor,
    OutputLutUpload, OutputTargetEncoding, PhysicalRect, compute_calibration_patch_rect,
    readback_texture_rgb10a2, readback_texture_rgba,
};

const LUT_SIZE: usize = 17;
const SMALL_DAMAGE: [PhysicalRect; 1] = [PhysicalRect {
    x: 0,
    y: 0,
    width: 2,
    height: 2,
}];
const MARKER_RGBA: [u8; 4] = [10, 20, 30, 255];

struct EncodeRequest<'a> {
    src_view: &'a wgpu::TextureView,
    format: wgpu::TextureFormat,
    params: &'a HdrOutputEncodeParams,
    calibration: Option<&'a HdrOutputCalibration>,
}

struct ScissorState {
    ctx: VulkanHostContext,
    pass: HdrOutputEncodePass,
    src_view: wgpu::TextureView,
    _src_tex: wgpu::Texture,
    target: wgpu::Texture,
    target_view: wgpu::TextureView,
    params: HdrOutputEncodeParams,
}

fn new_scissor_state() -> ScissorState {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let (src_tex, src_view) = create_rgba16f_texture(&ctx, (8, 8), &[[0.25, 0.25, 0.25, 1.0]; 64]);
    let target = render_target(
        &ctx,
        "scissor-test",
        (8, 8),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::SdrSrgb,
        output_size: (8, 8),
        sdr_oetf: SdrEotfMode::SrgbPiecewise,
        ..HdrOutputEncodeParams::default()
    };
    ScissorState {
        ctx,
        pass,
        src_view,
        _src_tex: src_tex,
        target,
        target_view,
        params,
    }
}

fn scissor_upload(state: &mut ScissorState, generation: u64, lut: &CubeLut) {
    upload_lut(
        &mut state.pass,
        &state.ctx,
        OutputLutUpload {
            output_id: 9,
            generation,
            lut,
            shaper_mode: LutShaperMode::SdrElectrical,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
}

fn scissor_step(
    state: &mut ScissorState,
    damage: Option<&[PhysicalRect]>,
    cal: &HdrOutputCalibration,
) -> (bool, [u8; 4]) {
    fill_target_rgba8(&state.ctx, &state.target, MARKER_RGBA);
    let mut enc = state
        .ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("scissor-step"),
        });
    let target = HdrOutputEncodeTarget {
        encoder: &mut enc,
        source_view: &state.src_view,
        source_key: None,
        target_view: &state.target_view,
        target_format: wgpu::TextureFormat::Rgba8Unorm,
    };
    let options = HdrOutputEncodeOptions {
        params: &state.params,
        damage_rects: damage,
        calibration: Some(cal),
    };
    let drawn = state
        .pass
        .encode_calibrated(&state.ctx, target, options)
        .expect("encode step");
    let _ = state.ctx.queue().submit([enc.finish()]);
    let rgba = readback_texture_rgba(&state.ctx, &state.target, 8, 8).expect("rgba");
    (drawn, pixel_at(&rgba, 8, 7, 7))
}

fn write_cube_domain(text: &mut String, domain: Option<([f32; 3], [f32; 3])>) {
    let Some((dmin, dmax)) = domain else {
        return;
    };
    writeln!(text, "DOMAIN_MIN {} {} {}", dmin[0], dmin[1], dmin[2]).expect("write");
    writeln!(text, "DOMAIN_MAX {} {} {}", dmax[0], dmax[1], dmax[2]).expect("write");
}

fn write_cube_shaper(text: &mut String, shaper: Option<&[[f32; 3]]>) {
    let Some(entries) = shaper else {
        return;
    };
    writeln!(text, "LUT_1D_SIZE {}", entries.len()).expect("write");
    for &[r, g, b] in entries {
        writeln!(text, "{r:.6} {g:.6} {b:.6}").expect("write");
    }
}

fn write_cube_3d(text: &mut String, eval: impl Fn(usize, usize, usize) -> [f32; 3]) {
    writeln!(text, "LUT_3D_SIZE {LUT_SIZE}").expect("write");
    for b in 0..LUT_SIZE {
        for g in 0..LUT_SIZE {
            for r in 0..LUT_SIZE {
                let [or, og, ob] = eval(r, g, b);
                writeln!(text, "{or:.6} {og:.6} {ob:.6}").expect("write");
            }
        }
    }
}

fn build_cube_lut(
    domain: Option<([f32; 3], [f32; 3])>,
    shaper: Option<&[[f32; 3]]>,
    eval: impl Fn(usize, usize, usize) -> [f32; 3],
) -> CubeLut {
    let mut text = String::new();
    write_cube_domain(&mut text, domain);
    write_cube_shaper(&mut text, shaper);
    write_cube_3d(&mut text, eval);
    parse_cube_with_bounds(&text, CubeOutputBounds::DisplayEncoded).expect("valid .cube LUT")
}

fn identity_cube_lut() -> CubeLut {
    let last = (LUT_SIZE - 1) as f32;
    build_cube_lut(None, None, |r, g, b| {
        [r as f32 / last, g as f32 / last, b as f32 / last]
    })
}

fn inverting_cube_lut() -> CubeLut {
    let last = (LUT_SIZE - 1) as f32;
    build_cube_lut(None, None, |r, g, b| {
        [
            1.0 - r as f32 / last,
            1.0 - g as f32 / last,
            1.0 - b as f32 / last,
        ]
    })
}

fn flat_gray_cube_lut(value: f32) -> CubeLut {
    let entries = (0..LUT_SIZE.pow(3))
        .map(|_| format!("{value} {value} {value}\n"))
        .collect::<String>();
    parse_cube(&format!("LUT_3D_SIZE {LUT_SIZE}\n{entries}")).expect("parse flat LUT")
}

fn upload_lut(
    pass: &mut HdrOutputEncodePass,
    ctx: &VulkanHostContext,
    upload: OutputLutUpload<'_>,
) {
    pass.upload_cube_lut(ctx, upload).expect("upload LUT");
}

fn run_calibrated(
    ctx: &VulkanHostContext,
    pass: &mut HdrOutputEncodePass,
    req: EncodeRequest<'_>,
) -> wgpu::Texture {
    let target = render_target(ctx, "hdr-lut-target", req.params.output_size, req.format);
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-lut-enc"),
        });
    let enc_target = HdrOutputEncodeTarget {
        encoder: &mut enc,
        source_view: req.src_view,
        source_key: None,
        target_view: &target_view,
        target_format: req.format,
    };
    let options = HdrOutputEncodeOptions {
        params: req.params,
        damage_rects: None,
        calibration: req.calibration,
    };
    assert!(
        pass.encode_calibrated(ctx, enc_target, options)
            .expect("encode")
    );
    let _ = ctx.queue().submit([enc.finish()]);
    target
}

fn pq10_to_f32(px: [u16; 4]) -> [f32; 3] {
    [
        f32::from(px[0]) / 1023.0,
        f32::from(px[1]) / 1023.0,
        f32::from(px[2]) / 1023.0,
    ]
}

fn fill_target_rgba8(ctx: &VulkanHostContext, tex: &wgpu::Texture, color: [u8; 4]) {
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-lut-clear"),
        });
    let clear = wgpu::Color {
        r: f64::from(color[0]) / 255.0,
        g: f64::from(color[1]) / 255.0,
        b: f64::from(color[2]) / 255.0,
        a: f64::from(color[3]) / 255.0,
    };
    drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("hdr-lut-clear-pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    }));
    let _ = ctx.queue().submit([enc.finish()]);
}

fn sample_patch_params() -> HdrOutputEncodeParams {
    HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (8, 8),
        global_hdr_luminance_scale: 0.25,
        night_light_matrix: night_light_bt2020_matrix(3400),
        effective_peak_nits: 100.0,
        dither_scale: 1.0 / 1023.0,
        swap_rb: false,
        ..HdrOutputEncodeParams::default()
    }
}

fn sample_pq_patch(apply_calibration_lut: bool) -> CalibrationPatchParams {
    CalibrationPatchParams {
        rect_px: [2.0, 2.0, 4.0, 4.0],
        rgb: [0.8, 0.2, 0.4],
        surround_rgb: [0.1, 0.1, 0.1],
        encoding: CalibrationPatchEncoding::PqBt2020,
        apply_calibration_lut,
    }
}

fn sample_sdr_patch_cal() -> HdrOutputCalibration {
    HdrOutputCalibration {
        output_id: 9,
        apply_lut: false,
        patch: Some(CalibrationPatchParams {
            rect_px: [2.0, 2.0, 4.0, 4.0],
            rgb: [1.0, 0.0, 0.0],
            surround_rgb: [0.0, 1.0, 0.0],
            encoding: CalibrationPatchEncoding::SdrRgb,
            apply_calibration_lut: false,
        }),
    }
}

fn assert_flag_bits_disjoint() {
    const {
        assert!(size_of::<HdrOutputUniforms>() == 192);
        assert!(size_of::<HdrOutputUniforms>().is_multiple_of(16));
    }
    let flags = [
        FLAG_CALIBRATION_LUT_ACTIVE,
        FLAG_LUT_OUTPUT_IS_ENCODED,
        FLAG_LUT_TETRAHEDRAL,
        FLAG_RAW_PATCH_BYPASS,
    ];
    for (i, &flag) in flags.iter().enumerate() {
        assert!(flag >= 8 && (flag & 0b111) == 0 && (flag & LUT_SHAPER_MODE_MASK) == 0);
        for &other in &flags[i + 1..] {
            assert_eq!(flag & other, 0);
        }
    }
    assert_eq!(LUT_SHAPER_MODE_MASK, 0b11 << LUT_SHAPER_MODE_SHIFT);
}

#[test]
fn hdr_output_uniforms_pack_patch_encodings_and_rect() {
    assert_flag_bits_disjoint();
    let lut = OutputLutDescriptor {
        domain_min: [0.1, 0.2, 0.0],
        domain_span: [0.8, 0.6, 1.0],
        lut_size: 33,
        shaper_size: 16,
        shaper_mode: LutShaperMode::SdrElectrical,
        tetrahedral: true,
        output_is_encoded: true,
    };
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::SdrSrgb,
        output_size: (1920, 1080),
        swap_rb: true,
        dither_scale: 1.0 / 255.0,
        ..HdrOutputEncodeParams::default()
    };
    for (encoding, code) in [
        (CalibrationPatchEncoding::PqBt2020, 0.0_f32),
        (CalibrationPatchEncoding::LinearBt2020Nits, 1.0_f32),
        (CalibrationPatchEncoding::SdrRgb, 2.0_f32),
    ] {
        let patch = CalibrationPatchParams {
            rect_px: compute_calibration_patch_rect((1920, 1080), 0.10),
            rgb: [0.5, 0.25, 0.75],
            surround_rgb: [0.1, 0.2, 0.3],
            encoding,
            apply_calibration_lut: true,
        };
        let u = params.to_uniforms_with_calibration(
            wgpu::TextureFormat::Rgb10a2Unorm,
            Some(&lut),
            Some(&patch),
        );
        assert_eq!(u.sdr_and_dither[3], 0.0);
        assert_eq!(u.lut_domain_min, [0.1, 0.2, 0.0, 33.0]);
        assert_eq!(u.lut_domain_span, [0.8, 0.6, 1.0, 16.0]);
        assert_eq!(u.patch_rgb, [0.5, 0.25, 0.75, 0.1]);
        assert_eq!(u.patch_surround, [0.2, 0.3, code, 0.0]);
        assert_eq!(
            (u.params_u[1] & LUT_SHAPER_MODE_MASK) >> LUT_SHAPER_MODE_SHIFT,
            LutShaperMode::SdrElectrical as u32
        );
        assert_ne!(u.params_u[1] & 2, 0);
        assert_ne!(u.params_u[1] & FLAG_RAW_PATCH_BYPASS, 0);
        assert_ne!(u.params_u[1] & FLAG_CALIBRATION_LUT_ACTIVE, 0);
    }
    assert_eq!(
        compute_calibration_patch_rect((1920, 1080), 0.10),
        [733.0, 313.0, 455.0, 455.0]
    );
    let tiny = compute_calibration_patch_rect((16, 16), 0.10);
    assert!(tiny[2] == tiny[3] && tiny[2] <= 16.0 && tiny[2] > 0.0);
}

#[test]
fn lut_boundary_texel_centers_hit_zero_and_last() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let zero_sentinel = [0.12_f32, 0.24, 0.36];
    let one_sentinel = [0.91_f32, 0.77, 0.55];
    let last = LUT_SIZE - 1;
    let lut = build_cube_lut(None, None, |r, g, b| match (r, g, b) {
        (0, 0, 0) => zero_sentinel,
        (x, y, z) if x == last && y == last && z == last => one_sentinel,
        _ => [0.5, 0.5, 0.5],
    });
    let (_src, src_view) = create_rgba16f_texture(
        &ctx,
        (2, 2),
        &[
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    );
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (2, 2),
        effective_peak_nits: 100.0,
        ..HdrOutputEncodeParams::default()
    };
    let cal = HdrOutputCalibration {
        output_id: 1,
        apply_lut: true,
        patch: None,
    };
    for (generation, tetrahedral) in [(1_u64, false), (2_u64, true)] {
        upload_lut(
            &mut pass,
            &ctx,
            OutputLutUpload {
                output_id: 1,
                generation,
                lut: &lut,
                shaper_mode: LutShaperMode::Linear,
                tetrahedral,
                output_is_encoded: true,
            },
        );
        let out = run_calibrated(
            &ctx,
            &mut pass,
            EncodeRequest {
                src_view: &src_view,
                format: wgpu::TextureFormat::Rgb10a2Unorm,
                params: &params,
                calibration: Some(&cal),
            },
        );
        let px = readback_texture_rgb10a2(&ctx, &out, 2, 2).expect("pq10");
        assert_rgb_close(pq10_to_f32(px[0]), zero_sentinel, 2.0 / 1023.0);
        assert_rgb_close(pq10_to_f32(px[1]), one_sentinel, 2.0 / 1023.0);
    }
}

fn assert_rgb_close(got: [f32; 3], want: [f32; 3], tol: f32) {
    for ch in 0..3 {
        assert!(
            (got[ch] - want[ch]).abs() <= tol,
            "ch={ch} got={} want={}",
            got[ch],
            want[ch]
        );
    }
}

fn nonlinear_ramp_lut() -> CubeLut {
    let last = (LUT_SIZE - 1) as f32;
    build_cube_lut(None, None, |r, g, b| {
        let (rf, gf, bf) = (r as f32 / last, g as f32 / last, b as f32 / last);
        [
            rf.powf(1.3).clamp(0.0, 1.0),
            (0.6 * gf + 0.4 * rf * gf).clamp(0.0, 1.0),
            (0.8 * bf + 0.2 * gf).clamp(0.0, 1.0),
        ]
    })
}

fn render_neutral_ramp(
    ctx: &VulkanHostContext,
    pass: &mut HdrOutputEncodePass,
    lut: &CubeLut,
    tetrahedral: bool,
) -> Vec<[u16; 4]> {
    let ramp_w = 33_u32;
    let pixels: Vec<[f32; 4]> = (0..ramp_w)
        .map(|x| {
            let v = x as f32 / (ramp_w - 1) as f32;
            [v, v, v, 1.0]
        })
        .collect();
    let (_src, src_view) = create_rgba16f_texture(ctx, (ramp_w, 1), &pixels);
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (ramp_w, 1),
        effective_peak_nits: 100.0,
        ..HdrOutputEncodeParams::default()
    };
    upload_lut(
        pass,
        ctx,
        OutputLutUpload {
            output_id: 2,
            generation: 1,
            lut,
            shaper_mode: LutShaperMode::Linear,
            tetrahedral,
            output_is_encoded: true,
        },
    );
    let cal = HdrOutputCalibration {
        output_id: 2,
        apply_lut: true,
        patch: None,
    };
    let tex = run_calibrated(
        ctx,
        pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &params,
            calibration: Some(&cal),
        },
    );
    readback_texture_rgb10a2(ctx, &tex, ramp_w, 1).expect("ramp")
}

#[test]
fn tetrahedral_matches_trilinear_at_vertices_and_stays_monotonic() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let lut = nonlinear_ramp_lut();
    let tri = render_neutral_ramp(&ctx, &mut pass, &lut, false);
    let tet = render_neutral_ramp(&ctx, &mut pass, &lut, true);
    let mut prev = [0_u16; 3];
    for (x, (t, r)) in tet.iter().zip(tri.iter()).enumerate() {
        for ch in 0..3 {
            assert!(t[ch] >= prev[ch], "ramp non-monotonic at x={x}");
            prev[ch] = t[ch];
            if x % 2 == 0 {
                assert!(t[ch].abs_diff(r[ch]) <= 1, "vertex mismatch x={x} ch={ch}");
            }
        }
    }
    assert!(
        tet[tet.len() - 1][0] > 1000,
        "u_1==1.0 must not read OOB zero"
    );
}

#[test]
fn shaper_1d_and_non_unit_domain_mapping_transform_inputs() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let shaper: Vec<[f32; 3]> = (0..16)
        .map(|i| {
            let t = i as f32 / 15.0;
            [t * t, t * t, t * t]
        })
        .collect();
    let last = (LUT_SIZE - 1) as f32;
    let lut = build_cube_lut(Some(([0.2; 3], [0.8; 3])), Some(&shaper), |r, g, b| {
        [r as f32 / last, g as f32 / last, b as f32 / last]
    });
    let (_src, src_view) = create_rgba16f_texture(
        &ctx,
        (3, 1),
        &[
            [0.2, 0.2, 0.2, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [0.8, 0.8, 0.8, 1.0],
        ],
    );
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (3, 1),
        effective_peak_nits: 100.0,
        ..HdrOutputEncodeParams::default()
    };
    upload_lut(
        &mut pass,
        &ctx,
        OutputLutUpload {
            output_id: 3,
            generation: 1,
            lut: &lut,
            shaper_mode: LutShaperMode::Linear,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
    let cal = HdrOutputCalibration {
        output_id: 3,
        apply_lut: true,
        patch: None,
    };
    let out = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &params,
            calibration: Some(&cal),
        },
    );
    let px = readback_texture_rgb10a2(&ctx, &out, 3, 1).expect("pq10");
    assert!(pq10_to_f32(px[0])[0] < 0.01);
    assert!((pq10_to_f32(px[1])[0] - 0.25).abs() < 0.02);
    assert!(pq10_to_f32(px[2])[0] > 0.99);
}

#[test]
fn calibrated_sdr_skips_bt2390_applies_night_light_and_srgb_comp() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let lut = identity_cube_lut();
    upload_lut(
        &mut pass,
        &ctx,
        OutputLutUpload {
            output_id: 4,
            generation: 1,
            lut: &lut,
            shaper_mode: LutShaperMode::SdrElectrical,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
    let cal = HdrOutputCalibration {
        output_id: 4,
        apply_lut: true,
        patch: None,
    };
    let (_src, src_view) = create_rgba16f_texture(&ctx, (8, 8), &[[0.5, 0.5, 0.5, 1.0]; 64]);
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::SdrSrgb,
        output_size: (8, 8),
        capture_sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
        source_max_nits: 1000.0,
        sdr_oetf: SdrEotfMode::SrgbPiecewise,
        night_light_matrix: night_light_bt2020_matrix(3400),
        ..HdrOutputEncodeParams::default()
    };
    let unorm = readback_texture_rgba(
        &ctx,
        &run_calibrated(
            &ctx,
            &mut pass,
            EncodeRequest {
                src_view: &src_view,
                format: wgpu::TextureFormat::Rgba8Unorm,
                params: &params,
                calibration: Some(&cal),
            },
        ),
        8,
        8,
    )
    .expect("rgba");
    let srgb = readback_texture_rgba(
        &ctx,
        &run_calibrated(
            &ctx,
            &mut pass,
            EncodeRequest {
                src_view: &src_view,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                params: &params,
                calibration: Some(&cal),
            },
        ),
        8,
        8,
    )
    .expect("srgba");
    assert!(unorm[0] > 150 && unorm[0] > unorm[1] && unorm[1] > unorm[2]);
    for ch in 0..3 {
        assert!(srgb[ch].abs_diff(unorm[ch]) <= 1);
    }
}

#[test]
fn calibrated_sdr_dither_preserves_endpoints() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let lut = identity_cube_lut();
    upload_lut(
        &mut pass,
        &ctx,
        OutputLutUpload {
            output_id: 4,
            generation: 1,
            lut: &lut,
            shaper_mode: LutShaperMode::SdrElectrical,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
    let (_src, src_view) = create_rgba16f_texture(
        &ctx,
        (4, 1),
        &[
            [0.0, 0.0, 0.0, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    );
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::SdrSrgb,
        output_size: (4, 1),
        sdr_oetf: SdrEotfMode::SrgbPiecewise,
        night_light_matrix: identity_mat3(),
        dither_scale: 1.0 / 255.0,
        ..HdrOutputEncodeParams::default()
    };
    let cal = HdrOutputCalibration {
        output_id: 4,
        apply_lut: true,
        patch: None,
    };
    let out = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgba8Unorm,
            params: &params,
            calibration: Some(&cal),
        },
    );
    let px = readback_texture_rgba(&ctx, &out, 4, 1).expect("dither");
    assert_eq!(&px[0..3], &[0, 0, 0]);
    assert_eq!(&px[12..15], &[255, 255, 255]);
}

#[test]
fn raw_patch_pq_bypasses_controls_and_dither() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let lut = inverting_cube_lut();
    upload_lut(
        &mut pass,
        &ctx,
        OutputLutUpload {
            output_id: 5,
            generation: 1,
            lut: &lut,
            shaper_mode: LutShaperMode::Pq,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
    let (_src, src_view) = create_rgba16f_texture(&ctx, (8, 8), &[[10.0, 10.0, 10.0, 1.0]; 64]);
    let cal = HdrOutputCalibration {
        output_id: 5,
        apply_lut: true,
        patch: Some(sample_pq_patch(false)),
    };
    let out = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &sample_patch_params(),
            calibration: Some(&cal),
        },
    );
    let px = readback_texture_rgb10a2(&ctx, &out, 8, 8).expect("pq10");
    assert_eq!(px[4 * 8 + 4], px[4 * 8 + 5]);
    assert_rgb_close(pq10_to_f32(px[4 * 8 + 4]), [0.8, 0.2, 0.4], 1.0 / 1023.0);
    assert_rgb_close(pq10_to_f32(px[0]), [0.1, 0.1, 0.1], 1.0 / 1023.0);
}

#[test]
fn raw_patch_pq_verification_applies_lut_without_double_pq() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let lut = inverting_cube_lut();
    upload_lut(
        &mut pass,
        &ctx,
        OutputLutUpload {
            output_id: 5,
            generation: 1,
            lut: &lut,
            shaper_mode: LutShaperMode::Pq,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
    let (_src, src_view) = create_rgba16f_texture(&ctx, (8, 8), &[[10.0, 10.0, 10.0, 1.0]; 64]);
    let cal = HdrOutputCalibration {
        output_id: 5,
        apply_lut: true,
        patch: Some(sample_pq_patch(true)),
    };
    let out = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &sample_patch_params(),
            calibration: Some(&cal),
        },
    );
    let inside = pq10_to_f32(readback_texture_rgb10a2(&ctx, &out, 8, 8).expect("pq")[4 * 8 + 4]);
    assert_rgb_close(inside, [0.2, 0.8, 0.6], 0.01);
}

#[test]
fn raw_patch_linear_nits_ignores_peak_clamp_and_xr30_swaps_rb() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let (_src, src_view) = create_rgba16f_texture(&ctx, (8, 8), &[[10.0, 10.0, 10.0, 1.0]; 64]);
    let lin_cal = HdrOutputCalibration {
        output_id: 5,
        apply_lut: false,
        patch: Some(CalibrationPatchParams {
            encoding: CalibrationPatchEncoding::LinearBt2020Nits,
            rgb: [500.0, 500.0, 500.0],
            ..sample_pq_patch(false)
        }),
    };
    let lin_out = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &sample_patch_params(),
            calibration: Some(&lin_cal),
        },
    );
    let want_500 = linear_to_pq(500.0 / 10_000.0);
    assert_rgb_close(
        pq10_to_f32(readback_texture_rgb10a2(&ctx, &lin_out, 8, 8).expect("lin")[4 * 8 + 4]),
        [want_500; 3],
        2.0 / 1023.0,
    );

    let swap_params = HdrOutputEncodeParams {
        swap_rb: true,
        encoding: OutputTargetEncoding::SdrSrgb,
        ..sample_patch_params()
    };
    for encoding in [
        CalibrationPatchEncoding::PqBt2020,
        CalibrationPatchEncoding::SdrRgb,
    ] {
        let cal = HdrOutputCalibration {
            output_id: 5,
            apply_lut: false,
            patch: Some(CalibrationPatchParams {
                encoding,
                rgb: [0.9, 0.2, 0.1],
                ..sample_pq_patch(false)
            }),
        };
        let out = run_calibrated(
            &ctx,
            &mut pass,
            EncodeRequest {
                src_view: &src_view,
                format: wgpu::TextureFormat::Rgb10a2Unorm,
                params: &swap_params,
                calibration: Some(&cal),
            },
        );
        let swapped =
            pq10_to_f32(readback_texture_rgb10a2(&ctx, &out, 8, 8).expect("swap")[4 * 8 + 4]);
        assert_rgb_close(swapped, [0.1, 0.2, 0.9], 2.0 / 1023.0);
    }
}

#[test]
fn resolve_scissors_invalidates_on_lut_generation_change() {
    let mut h = new_scissor_state();
    let cal = HdrOutputCalibration {
        output_id: 9,
        apply_lut: true,
        patch: None,
    };
    scissor_upload(&mut h, 1, &identity_cube_lut());
    assert!(scissor_step(&mut h, Some(&SMALL_DAMAGE), &cal).1 != MARKER_RGBA);
    assert_eq!(
        scissor_step(&mut h, Some(&SMALL_DAMAGE), &cal).1,
        MARKER_RGBA
    );
    scissor_upload(&mut h, 2, &flat_gray_cube_lut(0.5));
    let (drawn, corner) = scissor_step(&mut h, Some(&[]), &cal);
    assert!(drawn && corner != MARKER_RGBA);
}

#[test]
fn resolve_scissors_invalidates_on_patch_transitions() {
    let mut h = new_scissor_state();
    let cal = HdrOutputCalibration {
        output_id: 9,
        apply_lut: true,
        patch: None,
    };
    let patch_cal = sample_sdr_patch_cal();
    scissor_upload(&mut h, 1, &identity_cube_lut());
    let _ = scissor_step(&mut h, Some(&SMALL_DAMAGE), &cal);
    assert_eq!(
        scissor_step(&mut h, Some(&SMALL_DAMAGE), &patch_cal).1,
        [0, 255, 0, 255]
    );
    assert_eq!(
        scissor_step(&mut h, Some(&SMALL_DAMAGE), &patch_cal).1,
        MARKER_RGBA
    );
    let patch_rgb = HdrOutputCalibration {
        patch: Some(CalibrationPatchParams {
            rgb: [0.0, 0.0, 1.0],
            ..patch_cal.patch.expect("patch")
        }),
        ..patch_cal
    };
    assert_eq!(
        scissor_step(&mut h, Some(&SMALL_DAMAGE), &patch_rgb).1,
        [0, 255, 0, 255]
    );
    let patch_surround = HdrOutputCalibration {
        patch: Some(CalibrationPatchParams {
            surround_rgb: [0.0, 0.0, 1.0],
            ..patch_rgb.patch.expect("patch")
        }),
        ..patch_rgb
    };
    assert_eq!(
        scissor_step(&mut h, Some(&SMALL_DAMAGE), &patch_surround).1,
        [0, 0, 255, 255]
    );
    assert!(scissor_step(&mut h, Some(&SMALL_DAMAGE), &cal).1 != MARKER_RGBA);
}

#[test]
fn offscreen_capture_without_calibration_ignores_cached_lut() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pass = HdrOutputEncodePass::new(&ctx).expect("init HdrOutputEncodePass");
    let lut = inverting_cube_lut();
    upload_lut(
        &mut pass,
        &ctx,
        OutputLutUpload {
            output_id: 7,
            generation: 1,
            lut: &lut,
            shaper_mode: LutShaperMode::Pq,
            tetrahedral: false,
            output_is_encoded: true,
        },
    );
    let (_src, src_view) = create_rgba16f_texture(&ctx, (4, 4), &[[100.0, 100.0, 100.0, 1.0]; 16]);
    let params = HdrOutputEncodeParams {
        encoding: OutputTargetEncoding::HdrPqScanout,
        output_size: (4, 4),
        effective_peak_nits: 1000.0,
        ..HdrOutputEncodeParams::default()
    };
    let uncal = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &params,
            calibration: None,
        },
    );
    let cal = HdrOutputCalibration {
        output_id: 7,
        apply_lut: true,
        patch: None,
    };
    let calibrated = run_calibrated(
        &ctx,
        &mut pass,
        EncodeRequest {
            src_view: &src_view,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            params: &params,
            calibration: Some(&cal),
        },
    );
    let want_pq = linear_to_pq(100.0 / 10_000.0);
    assert_rgb_close(
        pq10_to_f32(readback_texture_rgb10a2(&ctx, &uncal, 4, 4).expect("pq")[0]),
        [want_pq; 3],
        2.0 / 1023.0,
    );
    assert_rgb_close(
        pq10_to_f32(readback_texture_rgb10a2(&ctx, &calibrated, 4, 4).expect("pq")[0]),
        [1.0 - want_pq; 3],
        0.01,
    );
}
