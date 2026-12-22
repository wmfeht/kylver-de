// SPDX-License-Identifier: MIT

//! Unit and GPU integration tests for the Stage B linear optical BT.2020 HDR pipeline.

use kylver_core::hdr::{LuminanceRange, bt1886_k, hlg_black_lift_beta, identity_mat3};
use kylver_gpu::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, COLOR_FLAG_GAMUT_INTENT_RELATIVE, CaptureCropRect,
    INPUT_KIND_DESKTOP_CHROME_SDR, INPUT_KIND_EXT_LINEAR, INPUT_KIND_HLG, INPUT_KIND_PQ,
    OutputTargetEncoding, PhysicalRect, QuadColorUniforms, SDR_EOTF_BT1886, SDR_EOTF_GAMMA22,
    SDR_EOTF_POWER, SDR_EOTF_SRGB_PIECEWISE,
};
use kylver_tokens::{
    SemanticTokens,
    hdr::{ClearableF32, HdrMetadataMode, SdrEotfMode},
};

use super::{
    super::{
        backdrop::BackdropFingerprintHasher,
        hdr_helpers::{
            build_surface_scene_item, compute_scene_hdr_peak_nits, hash_quad_color_uniforms,
            hdr_single_pixel_solid_item, mix_backdrop_color_uniforms, window_is_native_hdr,
        },
        hdr_resolve::{OutputHdrFrameState, output_uses_hdr_scene},
        panels::build_panel_draw_spec_with_custom_blur_for_test,
        targets::{PooledRenderTarget, RenderTargetDesc},
        types::{BLUR_HDR_SCENE_SOURCE_ID, OutputRenderTargetSpec},
    },
    *,
};
use crate::color_management::{
    BT2020_PRIMARIES, DISPLAY_P3_PRIMARIES, REC709_PRIMARIES, SurfaceAlphaMode,
    SurfaceColorDescription, SurfaceColorRange, SurfaceColorRenderIntent,
    SurfaceColorRepresentation, SurfacePrimaries, SurfaceTransferFunction,
    edid_chromaticity_to_coords,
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
    assert!(
        hdr_ctx
            .resolve_color_uniforms_from_meta(None, None, default_repr, false)
            .is_none()
    );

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

    // Straight-alpha ForceSdr fallback when 8-bit cache slot was skipped.
    let mut fallback_quad = SceneQuad::new(pose.clone());
    fallback_quad.color_uniforms = None;
    let fallback_resolved = ResolvedSurfaceBuffer {
        single_pixel_u32: Some([u32::MAX / 4, 0, 0, u32::MAX / 2]),
        is_opaque: false,
        ..resolved_a
    };
    match build_surface_scene_item(&fallback_resolved, fallback_quad, true) {
        SceneItem::SolidRect {
            color,
            color_uniforms: None,
            ..
        } => {
            assert!((color[0] - 0.5).abs() < 1e-3);
            assert!((color[3] - 0.5).abs() < 1e-3);
        }
        _ => panic!("expected straight-alpha SolidRect fallback"),
    }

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
}

#[test]
fn panel_custom_blur_rect_clamps_preserves_radius_and_shadow() {
    let (mut display, mut state) = make_hdr_test_state(1280, 720);
    let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
    let qh = queue.handle();
    let comp = client.compositor.as_ref().expect("wl_compositor");
    let mgr = client.manager.as_ref().expect("shell_manager");
    let surf = comp.create_surface(&qh, ());
    let panel_proxy = mgr.create_panel(
        &surf,
        None,
        PanelRole::Panel,
        PanelLayer::Overlay,
        "hdr-popover".to_owned(),
        &qh,
        (),
    );
    panel_proxy.set_geometry(100, 50, 1280, 720);
    conn.flush().expect("flush panel");
    display
        .dispatch_clients(&mut state)
        .expect("dispatch panel");
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == "hdr-popover")
        .expect("hdr-popover panel");
    let tokens = SemanticTokens::dark_default();
    let glass = PanelGlassSpec {
        blur_px: 16,
        opacity_u8: 200,
    };
    let draw = build_panel_draw_spec_with_custom_blur_for_test(
        rec,
        glass,
        &tokens,
        (1280, 720),
        (-20, 10, 300, 400, 14),
    );
    assert_eq!(draw.blur_regions.len(), 1);
    assert_eq!(
        draw.blur_regions[0].rect,
        Rect::new(100.0, 60.0, 280.0, 400.0)
    );
    assert_eq!(draw.blur_regions[0].corner_radius_px, 14.0);
    assert!(
        draw.blur_regions[0].shadow_radius_px > 0.0,
        "card blur_rect on fullscreen overlay panel must keep drop shadow"
    );
    assert_ne!(draw.blur_regions[0].rect, draw.rect);
}

#[test]
fn hdr_pq_scanout_partial_damage_lock_frozen_and_gpu_lost_reset() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_hdr_host_pair() else {
        return;
    };
    let (_display, mut state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }

    let ctx = panel_host.context();
    let pq_target = PooledRenderTarget::new(
        ctx.device(),
        RenderTargetDesc {
            label: "test-hdr-pq10-target",
            width: 64,
            height: 64,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            generation: 1,
        },
    );
    let mut slot_hdr = None;
    let spec = make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout);

    // Caller passing reserved BLUR_HDR_SCENE_SOURCE_ID is safely filtered out.
    let mut opts = StageBRenderOptions::display();
    opts.target_source_key = Some((BLUR_HDR_SCENE_SOURCE_ID, 999));
    let req = FrameRenderTarget::from(&pq_target)
        .output(spec, opts)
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

    // Capture frozen HDR + SDR companion and verify source_max_nits is stored.
    host.capture_frozen_frames_for_state(&mut state, &mut panel_host)
        .expect("capture frozen hdr frames");
    let frozen_hdr = host
        .frozen_hdr_outputs
        .get(&out_id)
        .expect("frozen hdr frame");
    assert!(frozen_hdr.source_max_nits >= 203.0);
    assert!(host.frozen_outputs.contains_key(&out_id));

    // Render frozen output back through SpecialFrameTarget HDR resolve.
    state.capture.request_frozen_overlay();
    let sdr_target = PooledRenderTarget::new(
        panel_host.context().device(),
        RenderTargetDesc {
            label: "test-frozen-sdr-out",
            width: 64,
            height: 64,
            format: wgpu::TextureFormat::Rgba8Unorm,
            generation: 4,
        },
    );
    let frozen_report = host
        .render_frozen_output_frame_into_view_inner(
            &mut state,
            &mut panel_host,
            FrameRenderTarget::from(&sdr_target)
                .output(
                    make_output_spec(out_id, OutputTargetEncoding::SdrSrgb),
                    StageBRenderOptions::display(),
                )
                .with_hdr_scene_target(&mut slot_hdr)
                .into_special_target(),
        )
        .expect("render frozen HDR frame");
    assert!(frozen_report.scene_passes_encoded >= 2);
    // SDR-source -> HDR-mirror fallback path: clear frozen_hdr_outputs leaving frozen_outputs.
    host.frozen_hdr_outputs.clear();
    let fallback_report = host
        .render_frozen_output_frame_into_view_inner(
            &mut state,
            &mut panel_host,
            FrameRenderTarget::from(&sdr_target)
                .output(
                    make_output_spec(out_id, OutputTargetEncoding::SdrSrgb),
                    StageBRenderOptions::display(),
                )
                .with_hdr_scene_target(&mut slot_hdr)
                .into_special_target(),
        )
        .expect("render SDR frozen fallback on HDR output");
    assert!(fallback_report.scene_passes_encoded >= 2);
    let _ = host.clear_frozen_frames();

    // Verify HDR locked frame routes through SpecialFrameTarget + HdrOutputEncodePass.
    let lock_report = host
        .render_locked_output_frame_into_view_inner(
            &mut state,
            &mut panel_host,
            FrameRenderTarget::from(&pq_target)
                .output(spec, StageBRenderOptions::display())
                .with_hdr_scene_target(&mut slot_hdr)
                .into_special_target(),
        )
        .expect("render locked HDR frame");
    assert!(lock_report.scene_passes_encoded >= 2);

    // White chrome quad -> HdrPqScanout (full-screen vs partial-damage parity == PQ 594 ± 1 LSB).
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
    assert!(
        pass.encode(
            ctx,
            &mut encoder,
            &f16_tex.view,
            &pq_out.view,
            wgpu::TextureFormat::Rgb10a2Unorm,
            &params,
            None,
        )
        .expect("encode full pq10")
    );
    // Partial-damage pass over [0..8, 0..8] must preserve identical PQ output inside scissor.
    pass.begin_frame();
    assert!(
        pass.encode(
            ctx,
            &mut encoder,
            &f16_tex.view,
            &pq_out.view,
            wgpu::TextureFormat::Rgb10a2Unorm,
            &params,
            Some(&[PhysicalRect::new(0, 0, 8, 8)]),
        )
        .expect("encode partial pq10")
    );
    let mut readback = kylver_gpu::AsyncCaptureReadback::new();
    let ticket = readback
        .encode_copy_raw_pq10(
            ctx,
            &mut encoder,
            &pq_out.texture,
            wgpu::TextureFormat::Rgb10a2Unorm,
            (16, 16),
            CaptureCropRect::full(16, 16),
        )
        .expect("copy pq10");
    let sub = ctx.queue().submit([encoder.finish()]);
    readback.begin_map(ticket);
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: Some(sub),
        timeout: None,
    });
    let res = readback.try_poll_ready(ctx).expect("poll").expect("ready");
    for px_idx in [0_usize, 10] {
        let word = u32::from_le_bytes(res.rgba[px_idx * 4..px_idx * 4 + 4].try_into().expect("4B"));
        let r10 = word & 0x3ff;
        let g10 = (word >> 10) & 0x3ff;
        let b10 = (word >> 20) & 0x3ff;
        assert!(r10.abs_diff(594) <= 1, "px {px_idx} r10={r10}");
        assert!(g10.abs_diff(594) <= 1, "px {px_idx} g10={g10}");
        assert!(b10.abs_diff(594) <= 1, "px {px_idx} b10={b10}");
    }

    // Window A/B bypass and GPU_LOST teardown.
    assert!(!window_is_native_hdr(
        &state,
        kylver_core::WindowId(999),
        out_id
    ));
    assert_eq!(
        QuadColorUniforms::desktop_chrome_sdr(
            203.0,
            SdrEotfMode::Gamma22,
            ALPHA_MODE_PREMULTIPLIED_ELECTRICAL
        )
        .input_kind,
        INPUT_KIND_DESKTOP_CHROME_SDR
    );
    drop(slot_hdr);
    host.reset_for_gpu_lost(&mut panel_host)
        .expect("reset_for_gpu_lost");
    assert!(host.hdr_output_pass.is_none());
    assert!(host.capture_hdr_target.is_none());
    assert!(host.capture_pq10_target.is_none());
    assert!(host.frozen_hdr_outputs.is_empty());
}

fn spawn_mapped_window_with_subsurface(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (
    Connection,
    EventQueue<BasicXdgShmClient>,
    BasicXdgShmClient,
    smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) {
    use std::os::fd::AsFd as _;

    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::reexports::wayland_server::Resource as _;
    use wayland_client::protocol::wl_shm::Format as ShmFormat;

    let (conn, mut eq, mut cstate) = connect_basic_xdg_client(display, state);
    let qh = eq.handle();
    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let subcompositor = cstate.subcompositor.clone().expect("wl_subcompositor");
    let shm = cstate.shm.clone().expect("wl_shm");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

    let memfd = memfd_create(c"kylver-hdr-peak-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let pool_file = std::fs::File::from(memfd);
    let pool_bytes = 64_i32 * 64 * 4;
    pool_file.set_len(pool_bytes as u64).expect("set_len");
    let pool = shm.create_pool(pool_file.as_fd(), pool_bytes, &qh, ());
    let buf = pool.create_buffer(0, 64, 64, 64 * 4, ShmFormat::Argb8888, &qh, ());

    let root_wl = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&root_wl, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    root_wl.commit();
    pump_wayland_client((display, state), (&conn, &mut eq, &mut cstate), 4);

    let child_wl = compositor.create_surface(&qh, ());
    let child_sub = subcompositor.get_subsurface(&child_wl, &root_wl, &qh, ());
    child_sub.set_desync();
    child_wl.attach(Some(&buf), 0, 0);
    child_wl.commit();
    root_wl.attach(Some(&buf), 0, 0);
    root_wl.commit();
    pump_wayland_client((display, state), (&conn, &mut eq, &mut cstate), 4);
    settle_springs(state, 120);

    let root_server = state
        .windows
        .values()
        .next()
        .and_then(ManagedWindow::wl_surface)
        .expect("mapped root wl_surface");
    let child_server = collect_surface_tree_back_to_front(&root_server, (0, 0))
        .into_iter()
        .map(|(s, _)| s)
        .find(|s| s.id() != root_server.id())
        .expect("mapped child subsurface");
    (conn, eq, cstate, child_server)
}

#[test]
fn compute_scene_hdr_peak_nits_traverses_mapped_window_and_subsurface_without_deadlock() {
    let (mut display, mut state) = make_hdr_test_state(1280, 720);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let (_conn, _eq, _cstate, child_server) =
        spawn_mapped_window_with_subsurface(&mut display, &mut state);

    let spec = OutputRenderTargetSpec {
        logical_rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
        physical_size: (1280, 720),
        ..make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout)
    };
    let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);

    // Pure SDR window + subsurface must not self-deadlock on PrivateSurfaceData's mutex.
    let sdr_peak = compute_scene_hdr_peak_nits(&state, &hdr_ctx, None);
    assert!((sdr_peak - hdr_ctx.capture_sdr_white_nits).abs() < 1e-3);

    // Tag the subsurface with an HDR PQ color description and verify its peak is picked up.
    with_states(&child_server, |states| {
        let mut cm = states
            .cached_state
            .get::<crate::color_management::ColorManagementSurfaceCachedState>();
        cm.current().description = Some(pq_test_desc(800));
    });

    let hdr_peak = compute_scene_hdr_peak_nits(&state, &hdr_ctx, None);
    let expected = 800.0_f32.min(hdr_ctx.effective_peak_nits);
    assert!(expected > hdr_ctx.capture_sdr_white_nits + 100.0);
    assert!(
        (hdr_peak - expected).abs() < 1e-3,
        "expected {expected}, got {hdr_peak}"
    );
}

fn make_hdr_output_ctx(
    patch: &kylver_tokens::hdr::OutputHdrPatch,
) -> (
    Display<KylverState>,
    KylverState,
    kylver_core::OutputId,
    OutputHdrFrameState,
) {
    let (display, mut state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let name = state.outputs.get(out_id).expect("output").info.name.clone();
    state
        .hdr_store
        .upsert_output_patch(&name, None, patch, false)
        .expect("patch output");
    let ctx = OutputHdrFrameState::resolve(
        &state,
        make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout),
        false,
    );
    (display, state, out_id, ctx)
}

#[test]
fn explicit_srgb_and_compound_power24_preserve_piecewise_and_bt1886_packs_k() {
    let (_d, mut state, out_id, hdr_ctx) = make_hdr_output_ctx(&Default::default());
    let repr = SurfaceColorRepresentation::default();
    let untagged = hdr_ctx
        .resolve_color_uniforms_from_meta(None, None, repr, false)
        .expect("untagged");
    assert_eq!(
        (
            hdr_ctx.default_sdr_eotf,
            hdr_ctx.chrome_premul.sdr_eotf_mode,
            untagged.sdr_eotf_mode
        ),
        (SdrEotfMode::Gamma22, SDR_EOTF_GAMMA22, SDR_EOTF_GAMMA22)
    );

    for tf in [
        SurfaceTransferFunction::SrgbPiecewise,
        SurfaceTransferFunction::CompoundPower24,
    ] {
        let desc = SurfaceColorDescription {
            transfer: tf,
            ..SurfaceColorDescription::default()
        };
        let u = hdr_ctx
            .resolve_color_uniforms_from_meta(None, Some(desc), repr, false)
            .expect("srgb");
        assert_eq!(u.sdr_eotf_mode, SDR_EOTF_SRGB_PIECEWISE, "{tf:?}");
    }
    let power_u = hdr_ctx
        .resolve_color_uniforms_from_meta(
            None,
            Some(SurfaceColorDescription {
                transfer: SurfaceTransferFunction::Power(3.2),
                ..Default::default()
            }),
            repr,
            false,
        )
        .expect("power");
    assert_eq!(power_u.sdr_eotf_mode, SDR_EOTF_POWER);
    assert!((power_u.params_a[1] - 3.2).abs() < 1e-4);

    let bt1886_desc = SurfaceColorDescription {
        transfer: SurfaceTransferFunction::Bt1886,
        min_lum_nits: 0.1,
        max_lum_nits: 100.0,
        reference_lum_nits: 200.0,
        ..Default::default()
    };
    let u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(bt1886_desc), repr, false)
        .expect("bt1886");
    let expected_k = bt1886_k(LuminanceRange {
        min_nits: 0.1,
        max_nits: 100.0,
    });
    assert_eq!(u.sdr_eotf_mode, SDR_EOTF_BT1886);
    assert!((u.params_c[3] - expected_k).abs() < 1e-5);

    let fb_u = hdr_ctx
        .resolve_color_uniforms_from_meta(
            None,
            Some(SurfaceColorDescription {
                max_lum_nits: 0.0,
                ..bt1886_desc
            }),
            repr,
            false,
        )
        .expect("bt1886 fallback");
    assert!(
        (fb_u.params_c[3]
            - bt1886_k(LuminanceRange {
                min_nits: 0.1,
                max_nits: 200.0
            }))
        .abs()
            < 1e-5
    );

    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    let sdr_u = OutputHdrFrameState::resolve(
        &state,
        make_output_spec(out_id, OutputTargetEncoding::SdrDirectBypass),
        false,
    )
    .resolve_color_uniforms_from_meta(None, Some(bt1886_desc), repr, false)
    .expect("sdr bt1886");
    assert_eq!(sdr_u.sdr_eotf_mode, SDR_EOTF_BT1886);
}

#[test]
fn render_intent_controls_gamut_flag_bpc_scrgb_scale_pq_and_hlg_black() {
    let patch = kylver_tokens::hdr::OutputHdrPatch {
        min_luminance_nits: Some(ClearableF32::Value(0.05)),
        desktop_sdr_white_nits: Some(300.0),
        link_desktop_to_sdr_default: Some(false),
        ..Default::default()
    };
    let (_d, _s, _out, hdr_ctx) = make_hdr_output_ctx(&patch);
    let repr = SurfaceColorRepresentation::default();
    let scrgb = |render_intent| SurfaceColorDescription {
        transfer: SurfaceTransferFunction::ExtLinear,
        min_lum_nits: 0.0,
        max_lum_nits: 80.0,
        reference_lum_nits: 200.0,
        target_min_lum_nits: 0.002,
        target_max_lum_nits: 1000.0,
        render_intent,
        is_windows_scrgb: true,
        ..Default::default()
    };

    let cases = [
        (SurfaceColorRenderIntent::Perceptual, 0, 120.0, 0.002, 0.05),
        (
            SurfaceColorRenderIntent::Relative,
            COLOR_FLAG_GAMUT_INTENT_RELATIVE,
            80.0,
            0.0,
            0.0,
        ),
        (
            SurfaceColorRenderIntent::RelativeBpc,
            COLOR_FLAG_GAMUT_INTENT_RELATIVE,
            80.0,
            0.002,
            0.05,
        ),
    ];
    for (intent, flag, ext_max, src_min, tgt_min) in cases {
        let u = hdr_ctx
            .resolve_color_uniforms_from_meta(None, Some(scrgb(intent)), repr, false)
            .expect("scrgb");
        assert_eq!(
            (
                u.input_kind,
                u.color_flags & COLOR_FLAG_GAMUT_INTENT_RELATIVE
            ),
            (INPUT_KIND_EXT_LINEAR, flag),
            "{intent:?}"
        );
        assert!(
            (u.params_b[3] - ext_max).abs() < 1e-3
                && (u.black_params[0] - src_min).abs() < 1e-5
                && (u.black_params[1] - tgt_min).abs() < 1e-5
        );
    }

    let pq = SurfaceColorDescription {
        reference_lum_nits: 100.0,
        target_min_lum_nits: 0.005,
        ..pq_test_desc(1000)
    };
    let pq_u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(pq), repr, false)
        .expect("pq");
    assert_eq!(
        (pq_u.input_kind, pq_u.params_a[0].to_bits()),
        (INPUT_KIND_PQ, 1.0_f32.to_bits())
    );
    assert!(
        (pq_u.black_params[0] - 0.005).abs() < 1e-5 && (pq_u.black_params[1] - 0.05).abs() < 1e-5
    );

    let hlg = SurfaceColorDescription {
        transfer: SurfaceTransferFunction::Hlg,
        primaries: SurfacePrimaries::Bt2020,
        target_min_lum_nits: 0.25,
        ..Default::default()
    };
    let hlg_u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(hlg), repr, false)
        .expect("hlg");
    let expected_beta = hlg_black_lift_beta(kylver_core::hdr::HlgDisplayRange {
        min_lum_nits: 0.05,
        peak_nits: hdr_ctx.effective_peak_nits,
    });
    assert_eq!(
        (
            hlg_u.input_kind,
            hlg_u.black_params[0].to_bits(),
            hlg_u.black_params[1].to_bits()
        ),
        (INPUT_KIND_HLG, 0, 0)
    );
    assert!((hlg_u.black_params[2] - expected_beta).abs() < 1e-5 && expected_beta > 0.0);

    let p3_hint = SurfaceColorDescription {
        target_primaries: DISPLAY_P3_PRIMARIES,
        ..pq_test_desc(1000)
    };
    assert_eq!(p3_hint.source_gamut_hint(), DISPLAY_P3_PRIMARIES);
    assert_eq!(pq_test_desc(1000).source_gamut_hint(), REC709_PRIMARIES);
    let bt2020_full = SurfaceColorDescription {
        target_primaries: BT2020_PRIMARIES,
        ..pq_test_desc(1000)
    };
    assert_eq!(bt2020_full.source_gamut_hint(), BT2020_PRIMARIES);

    let with_floor = pq_u.with_black_floor(0.005, 0.05);
    let with_beta = pq_u.with_hlg_display_black(0.1);
    let qh = |val| {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        hash_quad_color_uniforms(&mut h, Some(val));
        h
    };
    let bh = |val| {
        let mut h = BackdropFingerprintHasher::new();
        mix_backdrop_color_uniforms(&mut h, Some(val));
        h.finish()
    };
    assert_ne!(
        (qh(pq_u), qh(pq_u), qh(with_floor)),
        (qh(with_floor), qh(with_beta), qh(with_beta))
    );
    assert_ne!(
        (bh(pq_u), bh(pq_u), bh(with_floor)),
        (bh(with_floor), bh(with_beta), bh(with_beta))
    );
}

#[test]
fn output_color_description_prioritizes_measured_then_edid_and_keeps_pq_container_bt2020() {
    use crate::edid::{EdidChromaticity, EdidCieXy10};

    let (_d, mut state, out_id, _) = make_hdr_output_ctx(&Default::default());
    let out_name = state.outputs.get(out_id).expect("output").info.name.clone();
    let xy = |x_1024, y_1024| EdidCieXy10 { x_1024, y_1024 };
    let edid_chrom = EdidChromaticity {
        red: xy(696, 328),
        green: xy(271, 707),
        blue: xy(154, 61),
        white: xy(320, 337),
    };
    let measured = [
        [0.675, 0.322],
        [0.268, 0.688],
        [0.151, 0.062],
        [0.3127, 0.3290],
    ];

    state
        .color_management
        .set_output_edid_primaries(out_id, Some(edid_chrom));
    let hdr_edid = state.output_color_description(out_id, 2, None);
    assert_eq!(
        (hdr_edid.primaries, hdr_edid.target_primaries),
        (
            SurfacePrimaries::Bt2020,
            edid_chromaticity_to_coords(edid_chrom)
        )
    );

    let patch = |hdr_metadata_mode, calibration_enabled| kylver_tokens::hdr::OutputHdrPatch {
        hdr_metadata_mode: Some(hdr_metadata_mode),
        calibration_enabled: Some(calibration_enabled),
        calibration_min_nits: Some(ClearableF32::Value(0.02)),
        calibration_peak_nits: Some(ClearableF32::Value(140.0)),
        ..Default::default()
    };
    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &patch(HdrMetadataMode::Manual, false),
            false,
        )
        .expect("manual");
    state
        .color_management
        .set_output_measured_primaries(out_id, Some(measured));
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        BT2020_PRIMARIES
    );

    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &patch(HdrMetadataMode::AutoEdid, true),
            false,
        )
        .expect("cal");
    let hdr_cal = state.output_color_description(out_id, 2, None);
    assert_eq!(
        (hdr_cal.primaries, hdr_cal.target_primaries),
        (SurfacePrimaries::Bt2020, measured)
    );

    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    let sdr_cal = state.output_color_description(out_id, 2, None);
    assert_eq!(
        (sdr_cal.primaries, sdr_cal.target_primaries),
        (SurfacePrimaries::Rec709, measured)
    );
    assert!(
        (sdr_cal.target_min_lum_nits - 0.02).abs() < 1e-5
            && (sdr_cal.target_max_lum_nits - 140.0).abs() < 1e-3
    );

    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &patch(HdrMetadataMode::AutoEdid, false),
            false,
        )
        .expect("uncal");
    let degenerate = EdidChromaticity {
        red: xy(300, 300),
        green: xy(400, 400),
        blue: xy(500, 500),
        white: xy(320, 337),
    };
    state
        .color_management
        .set_output_edid_primaries(out_id, Some(degenerate));
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        REC709_PRIMARIES
    );
}

#[test]
fn frog_set_render_intent_updates_committed_surface_description() {
    use kylver_protocol::wayland::frog_color_management::{
        frog_color_managed_surface::FrogColorManagedSurface,
        frog_color_management_factory_v1::FrogColorManagementFactoryV1,
    };
    use std::sync::Arc;
    use wayland_client::{
        Dispatch, Proxy, QueueHandle,
        backend::{
            ObjectData, ObjectId as Cid,
            protocol::{Argument, Message},
        },
        protocol::{wl_compositor::WlCompositor, wl_registry, wl_surface},
    };

    #[derive(Default)]
    struct FrogClient {
        compositor: Option<WlCompositor>,
        frog: Option<u32>,
    }
    struct Noop;
    impl ObjectData for Noop {
        fn event(
            self: Arc<Self>,
            _: &wayland_client::backend::Backend,
            _: Message<Cid, std::os::unix::io::OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }
        fn destroyed(&self, _: Cid) {}
    }
    impl Dispatch<wl_registry::WlRegistry, ()> for FrogClient {
        fn event(
            s: &mut Self,
            r: &wl_registry::WlRegistry,
            e: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = e
            {
                if interface == "wl_compositor" {
                    s.compositor = Some(r.bind(name, version.min(6), qh, ()));
                } else if interface == "frog_color_management_factory_v1" {
                    s.frog = Some(name);
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for FrogClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wayland_client::protocol::wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for FrogClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let (mut display, mut state) = make_hdr_test_state(64, 64);
    let (srv, cli) = std::os::unix::net::UnixStream::pair().expect("pair");
    display
        .handle()
        .insert_client(srv, Arc::new(crate::state::ClientState::default()))
        .expect("insert");
    let conn = Connection::from_socket(cli).expect("socket");
    let mut eq = conn.new_event_queue::<FrogClient>();
    let mut cl = FrogClient::default();
    let reg = conn.display().get_registry(&eq.handle(), ());
    let pump = |d: &mut Display<KylverState>,
                s: &mut KylverState,
                q: &mut EventQueue<FrogClient>,
                c: &mut FrogClient| {
        let _ = conn.flush();
        let _ = d.dispatch_clients(s);
        let _ = d.flush_clients();
        let _ = q.dispatch_pending(c);
        if let Some(g) = conn.prepare_read() {
            let _ = g.read();
        }
        let _ = q.dispatch_pending(c);
    };
    pump(&mut display, &mut state, &mut eq, &mut cl);
    pump(&mut display, &mut state, &mut eq, &mut cl);

    let surf = cl
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&eq.handle(), ());
    let b = conn.backend();
    let factory = b
        .send_request(
            Message {
                sender_id: reg.id(),
                opcode: 0,
                args: [
                    Argument::Uint(cl.frog.expect("frog")),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("frog_color_management_factory_v1").expect("c"),
                    ))),
                    Argument::Uint(1),
                    Argument::NewId(Cid::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(Noop)),
            Some((FrogColorManagementFactoryV1::interface(), 1)),
        )
        .expect("bind");
    let fs = b
        .send_request(
            Message {
                sender_id: factory,
                opcode: 1,
                args: [Argument::Object(surf.id()), Argument::NewId(Cid::null())]
                    .into_iter()
                    .collect(),
            },
            Some(Arc::new(Noop)),
            Some((FrogColorManagedSurface::interface(), 1)),
        )
        .expect("get");
    let _ = b
        .send_request(
            Message {
                sender_id: fs.clone(),
                opcode: 1,
                args: [Argument::Uint(3)].into_iter().collect(),
            },
            None,
            None,
        )
        .expect("tf");

    for (code, expected) in [
        (1_u32, SurfaceColorRenderIntent::Relative),
        (2, SurfaceColorRenderIntent::RelativeBpc),
        (0, SurfaceColorRenderIntent::Perceptual),
    ] {
        let _ = b
            .send_request(
                Message {
                    sender_id: fs.clone(),
                    opcode: 3,
                    args: [Argument::Uint(code)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("intent");
        surf.commit();
        pump(&mut display, &mut state, &mut eq, &mut cl);
        assert_eq!(
            state
                .color_management
                .first_frog_surface_description()
                .map(|d| d.render_intent),
            Some(expected)
        );
    }
}
