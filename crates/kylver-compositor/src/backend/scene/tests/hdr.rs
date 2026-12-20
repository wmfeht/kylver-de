//! Unit and GPU integration tests for the Stage B linear optical BT.2020 HDR pipeline.

use kylver_core::hdr::identity_mat3;
use kylver_gpu::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, CaptureCropRect, DRM_FORMAT_XBGR2101010,
    INPUT_KIND_DESKTOP_CHROME_SDR, INPUT_KIND_PQ, OutputTargetEncoding, QuadColorUniforms,
    ScenePipelineMode,
};
use kylver_tokens::hdr::SdrEotfMode;

use super::{
    super::{
        damage::build_surface_damage_element,
        hdr_helpers::{
            build_surface_scene_item, compute_hdr_global_hash, hash_quad_color_uniforms,
            hdr_single_pixel_solid_item,
        },
        hdr_resolve::{OutputHdrFrameState, output_uses_hdr_scene},
        panels::build_panel_draw_spec,
        targets::{PooledRenderTarget, RenderTargetDesc},
        types::OutputRenderTargetSpec,
    },
    *,
};
use crate::color_management::{
    SurfaceAlphaMode, SurfaceColorDescription, SurfaceColorRange, SurfaceColorRepresentation,
    SurfacePrimaries, SurfaceTransferFunction,
};

fn pq_test_desc(max_cll: u32) -> SurfaceColorDescription {
    SurfaceColorDescription {
        transfer: SurfaceTransferFunction::St2084Pq,
        primaries: SurfacePrimaries::Bt2020,
        max_cll_nits: Some(max_cll),
        target_max_lum_nits: max_cll as f32,
        max_lum_nits: max_cll as f32,
        ..SurfaceColorDescription::default()
    }
}

fn make_output_spec(
    output_id: kylver_core::OutputId,
    encoding: OutputTargetEncoding,
) -> OutputRenderTargetSpec {
    OutputRenderTargetSpec {
        output_id,
        logical_rect: Rect::new(0.0, 0.0, 64.0, 64.0),
        physical_size: (64, 64),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: encoding,
        hdr_swap_rb: false,
    }
}

fn make_hdr_test_state(width: i32, height: i32) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-scene-hdr-test".to_owned(),
        Size::new(width, height),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    (display, state)
}

fn init_hdr_host_pair() -> Option<(MemfdPanelHost, StageBSceneHost)> {
    let ctx = VulkanHostContext::new_headless_fallback().ok()?;
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    Some((panel_host, scene))
}

#[test]
fn hdr_offscreen_capture_excludes_dimmer_and_night_light() {
    let (_display, mut state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let out_name = state
        .outputs
        .get(out_id)
        .map(|o| o.info.name.clone())
        .expect("output name");
    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &kylver_tokens::hdr::OutputHdrPatch {
                global_hdr_luminance_scale: Some(0.55),
                ..Default::default()
            },
            false,
        )
        .expect("patch dimmer");
    state.night_light.apply_shell_set(true, 3400, "manual");
    let _ = state
        .night_light
        .tick_at(Instant::now() + Duration::from_secs(5), 0, 0);
    assert_eq!(state.night_light.effective_kelvin(), 3400);
    let spec = make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout);

    let live = OutputHdrFrameState::resolve(&state, spec, false);
    assert!(live.uses_hdr_scene);
    assert!((live.global_hdr_luminance_scale - 0.55).abs() < 1e-4);
    assert_ne!(live.night_light_matrix, identity_mat3());

    let offscreen = OutputHdrFrameState::resolve(&state, spec, true);
    assert!(offscreen.uses_hdr_scene);
    assert_eq!(offscreen.global_hdr_luminance_scale, 1.0);
    assert_eq!(offscreen.night_light_matrix, identity_mat3());
    assert_ne!(live.hdr_global_hash, offscreen.hdr_global_hash);
}

#[test]
fn sdr_output_keeps_sdr_fast_and_upgrades_non_trivial_cm_cr() {
    let (_display, state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    let spec = make_output_spec(out_id, OutputTargetEncoding::SdrSrgb);
    assert!(!output_uses_hdr_scene(&state, spec));

    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
    let default_repr = SurfaceColorRepresentation::default();

    // Plain untagged SDR stays on SdrFast (`None`).
    assert!(
        hdr_ctx
            .resolve_color_uniforms_from_meta(None, None, default_repr, false)
            .is_none()
    );

    // Limited range upgrades to `scene_hdr.wgsl` with `output_is_sdr`.
    let limited_repr = SurfaceColorRepresentation {
        range: SurfaceColorRange::Limited,
        alpha_mode: SurfaceAlphaMode::PremultipliedElectrical,
        ..SurfaceColorRepresentation::default()
    };
    let lim = hdr_ctx
        .resolve_color_uniforms_from_meta(None, None, limited_repr, false)
        .expect("limited range must upgrade");
    assert_eq!(
        lim.color_flags & kylver_gpu::COLOR_FLAG_OUTPUT_IS_SDR,
        kylver_gpu::COLOR_FLAG_OUTPUT_IS_SDR
    );

    // PQ HDR content on SDR output upgrades to Path B with `output_is_sdr`.
    let pq = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(pq_test_desc(1000)), default_repr, false)
        .expect("PQ must upgrade");
    assert_eq!(pq.input_kind, INPUT_KIND_PQ);
    assert_eq!(
        pq.color_flags & kylver_gpu::COLOR_FLAG_OUTPUT_IS_SDR,
        kylver_gpu::COLOR_FLAG_OUTPUT_IS_SDR
    );
}

#[test]
fn crossfade_metadata_resolves_independently_per_output() {
    let (_display, mut state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    let sdr_spec = make_output_spec(out_id, OutputTargetEncoding::SdrDirectBypass);
    let sdr_ctx = OutputHdrFrameState::resolve(&state, sdr_spec, false);
    let repr = SurfaceColorRepresentation::default();
    assert!(
        sdr_ctx
            .resolve_color_uniforms_from_meta(None, None, repr, false)
            .is_none()
    );

    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let hdr_spec = make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout);
    let hdr_ctx = OutputHdrFrameState::resolve(&state, hdr_spec, false);
    let hdr_u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, None, repr, false)
        .expect("HDR output resolves uniforms");
    assert_eq!(hdr_u.input_kind, 0);
    assert_eq!(hdr_u.color_flags & kylver_gpu::COLOR_FLAG_OUTPUT_IS_SDR, 0);
}

#[test]
fn hdr_single_pixel_bypasses_8bit_and_hashes_full_u32_precision() {
    let u = QuadColorUniforms::desktop_chrome_sdr(
        203.0,
        SdrEotfMode::Gamma22,
        ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
    );
    let pose = screen_pose(Rect::new(0.0, 0.0, 10.0, 10.0), 1.0);
    let raw_a = [0x8000_0000_u32, 0x8000_0000, 0x8000_0000, u32::MAX];
    let raw_b = [0x8080_0000_u32, 0x8000_0000, 0x8000_0000, u32::MAX];

    let resolved_a = ResolvedSurfaceBuffer {
        texture_key: SceneTextureKey::SinglePixel([128, 128, 128, 255]),
        buffer_id: None,
        buffer_size: (1, 1),
        surface_size: (10, 10),
        src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
        commit: None,
        is_dmabuf: false,
        dmabuf_format: None,
        buffer_transform: OutputTransform::Normal,
        is_opaque: true,
        single_pixel_u32: Some(raw_a),
        held_buffer: None,
    };
    let mut quad = SceneQuad::new(pose.clone());
    quad.color_uniforms = Some(u);
    let item = build_surface_scene_item(&resolved_a, quad, true);
    assert!(matches!(
        item,
        SceneItem::SolidRect {
            color_uniforms: Some(_),
            ..
        }
    ));

    let direct = hdr_single_pixel_solid_item(pose, raw_b, None, u);
    match direct {
        SceneItem::SolidRect { color, .. } => {
            let exp_a = (f64::from(raw_a[0]) / f64::from(u32::MAX)) as f32;
            assert!(
                color[0] > exp_a,
                "full u32 precision must distinguish same 8-bit bucket"
            );
        }
        _ => panic!("expected SolidRect"),
    }

    let mut hash_a = 0xcbf2_9ce4_8422_2325_u64;
    let mut hash_b = 0xcbf2_9ce4_8422_2325_u64;
    hash_quad_color_uniforms(&mut hash_a, Some(u));
    hash_quad_color_uniforms(&mut hash_b, None);
    assert_ne!(hash_a, hash_b);

    let mut h_raw_a = 0_u64;
    let mut h_raw_b = 0_u64;
    for c in raw_a {
        crate::backend::scene::ghost_icons::fnv1a_mix_u64(&mut h_raw_a, u64::from(c));
    }
    for c in raw_b {
        crate::backend::scene::ghost_icons::fnv1a_mix_u64(&mut h_raw_b, u64::from(c));
    }
    assert_ne!(h_raw_a, h_raw_b);
}

#[test]
fn hdr_pq_scanout_round_trips_sdr_white_203_nits_and_gpu_lost_resets() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_hdr_host_pair() else {
        return;
    };
    let (_display, mut state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }

    let device = panel_host.context().device();
    let pq_target = PooledRenderTarget::new(
        device,
        RenderTargetDesc {
            label: "test-hdr-pq10-target",
            width: 64,
            height: 64,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            generation: 1,
        },
    );
    let mut slot_hdr = None;
    let mut spec = make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout);
    spec.target_encoding = OutputTargetEncoding::HdrPqScanout;

    let req = FrameRenderTarget::from(&pq_target)
        .output(spec, StageBRenderOptions::display())
        .with_hdr_scene_target(&mut slot_hdr)
        .with_offscreen_capture(true);
    let report = host
        .render_frame(&mut state, &mut panel_host, req)
        .expect("HDR PQ10 render");
    assert!(
        report.scene_passes_encoded >= 2,
        "expected HDR scene + encode pass"
    );
    assert!(slot_hdr.is_some());
    assert!(host.hdr_output_pass.is_some());

    // Render white chrome quad into Rgba16Float -> HdrPqScanout and check PQ code 594 ± 1 LSB.
    let mut readback = kylver_gpu::AsyncCaptureReadback::new();
    let ctx = panel_host.context();
    let f16_tex = PooledRenderTarget::new(
        ctx.device(),
        RenderTargetDesc {
            label: "test-hdr-f16-white",
            width: 16,
            height: 16,
            format: wgpu::TextureFormat::Rgba16Float,
            generation: 2,
        },
    );
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-white-test"),
        });
    let white_frame = SceneFrame {
        output_width: 16,
        output_height: 16,
        logical_size: [16.0, 16.0],
        output_scale: 1.0,
        output_transform: OutputTransform::Normal,
        color_matrix: None,
        clear_color: [1.0, 1.0, 1.0, 1.0],
        hdr_chrome: Some(QuadColorUniforms::desktop_chrome_sdr(
            203.0,
            SdrEotfMode::Gamma22,
            ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
        )),
        items: &[],
    };
    let mut resources = SceneResources::default();
    host.compositor
        .encode_pass(
            ctx,
            &mut encoder,
            &f16_tex.view,
            wgpu::TextureFormat::Rgba16Float,
            &white_frame,
            &mut resources,
            kylver_gpu::SceneLoadOp::Clear,
        )
        .expect("white clear");
    let pq_out = PooledRenderTarget::new(
        ctx.device(),
        RenderTargetDesc {
            label: "test-hdr-pq-white-out",
            width: 16,
            height: 16,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            generation: 3,
        },
    );
    let hdr_ctx = OutputHdrFrameState::resolve(
        &state,
        make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout),
        true,
    );
    let params = hdr_ctx.encode_params(
        OutputRenderTargetSpec {
            physical_size: (16, 16),
            logical_rect: Rect::new(0.0, 0.0, 16.0, 16.0),
            ..make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout)
        },
        None,
        OutputTransform::Normal,
        203.0,
    );
    let pass = host.hdr_output_pass.as_mut().expect("hdr_output_pass");
    pass.begin_frame();
    let encoded = pass
        .encode(
            ctx,
            &mut encoder,
            &f16_tex.view,
            &pq_out.view,
            wgpu::TextureFormat::Rgb10a2Unorm,
            &params,
            None,
        )
        .expect("encode pq10");
    assert!(encoded);
    let sub = ctx.queue().submit([encoder.finish()]);
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: Some(sub),
        timeout: None,
    });
    let mut enc2 = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-pq-readback"),
        });
    let ticket = readback
        .encode_copy_raw_pq10(
            ctx,
            &mut enc2,
            &pq_out.texture,
            wgpu::TextureFormat::Rgb10a2Unorm,
            (16, 16),
            CaptureCropRect::full(16, 16),
        )
        .expect("copy pq10");
    let sub2 = ctx.queue().submit([enc2.finish()]);
    readback.begin_map(ticket);
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: Some(sub2),
        timeout: None,
    });
    let res = readback.try_poll_ready(ctx).expect("poll").expect("ready");
    let word = u32::from_le_bytes(res.rgba[0..4].try_into().expect("4B"));
    let r10 = word & 0x3ff;
    let g10 = (word >> 10) & 0x3ff;
    let b10 = (word >> 20) & 0x3ff;
    assert!(r10.abs_diff(594) <= 1, "expected r10 ~594, got {r10}");
    assert!(g10.abs_diff(594) <= 1, "expected g10 ~594, got {g10}");
    assert!(b10.abs_diff(594) <= 1, "expected b10 ~594, got {b10}");

    // GPU_LOST teardown must clear HDR caches strictly before panel_host reset.
    slot_hdr = None;
    host.reset_for_gpu_lost(&mut panel_host)
        .expect("reset_for_gpu_lost");
    assert!(host.hdr_output_pass.is_none());
    assert!(host.capture_hdr_target.is_none());
    assert!(host.capture_pq10_target.is_none());
    assert!(host.frozen_hdr_outputs.is_empty());
    let _ = (
        DRM_FORMAT_XBGR2101010,
        INPUT_KIND_DESKTOP_CHROME_SDR,
        ScenePipelineMode::HdrScene,
        compute_hdr_global_hash,
        build_surface_damage_element,
        build_panel_draw_spec,
        slot_hdr,
    );
}
