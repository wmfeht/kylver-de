// SPDX-License-Identifier: MIT

use kylver_core::hdr::identity_mat3;
use kylver_gpu::wgpu;
use kylver_gpu::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, CaptureCropRect, INPUT_KIND_DESKTOP_CHROME_SDR,
    INPUT_KIND_PQ, OutputTargetEncoding, PhysicalRect, QuadColorUniforms,
};
use kylver_tokens::{SemanticTokens, hdr::SdrEotfMode};

use super::{
    super::{
        hdr_helpers::{
            build_surface_scene_item, compute_scene_hdr_peak_nits, hash_quad_color_uniforms,
            hdr_single_pixel_solid_item, window_is_native_hdr,
        },
        hdr_resolve::{OutputHdrFrameState, output_uses_hdr_scene},
        panels::build_panel_draw_spec_with_custom_blur_for_test,
        targets::{PooledRenderTarget, RenderTargetDesc},
        types::{BLUR_HDR_SCENE_SOURCE_ID, OutputRenderTargetSpec},
    },
    *,
};
use crate::color_management::{
    SurfaceAlphaMode, SurfaceColorDescription, SurfaceColorRange, SurfaceColorRepresentation,
    SurfacePrimaries, SurfaceTransferFunction,
};

pub(super) fn pq_test_desc(max_cll: u32) -> SurfaceColorDescription {
    SurfaceColorDescription {
        transfer: SurfaceTransferFunction::St2084Pq,
        primaries: SurfacePrimaries::Bt2020,
        max_cll_nits: Some(max_cll),
        target_max_lum_nits: max_cll as f32,
        max_lum_nits: max_cll as f32,
        ..SurfaceColorDescription::default()
    }
}

pub(in crate::backend::scene) fn make_output_spec(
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

pub(in crate::backend::scene) fn make_hdr_test_state(
    width: i32,
    height: i32,
) -> (Display<KylverState>, KylverState) {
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
    assert_eq!(draw.blur_regions[0].corner_radii_px, [14.0; 4]);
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
    assert_hdr_ring_clear_evicts_bind_groups(&mut host, &mut slot_hdr);
    host.reset_for_gpu_lost(&mut panel_host)
        .expect("reset_for_gpu_lost");
    assert!(host.hdr_output_pass.is_none());
    assert!(host.capture_hdr_target.is_none());
    assert!(host.capture_pq10_target.is_none());
    assert!(host.frozen_hdr_outputs.is_empty());
}

fn assert_hdr_ring_clear_evicts_bind_groups(
    host: &mut StageBSceneHost,
    slot_hdr: &mut Option<crate::backend::scene::HdrSceneRing>,
) {
    let ring_gens: Vec<u64> = slot_hdr
        .as_ref()
        .expect("hdr ring populated")
        .slot_generations()
        .collect();
    assert!(!ring_gens.is_empty());
    host.clear_hdr_scene_ring(slot_hdr);
    assert!(slot_hdr.is_none());
    let pass = host.hdr_output_pass.as_mut().expect("hdr_output_pass");
    for gen_id in ring_gens {
        assert!(
            !pass.evict_source_bind_group(gen_id),
            "clear_hdr_scene_ring must have already evicted slot generation {gen_id}"
        );
    }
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

#[test]
fn hdr_scene_ring_rotates_slots_tracks_contents_defined_and_preserves_pins_on_clear() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, _host)) = init_hdr_host_pair() else {
        return;
    };
    let ctx = panel_host.context();
    let mut ring = super::super::targets::HdrSceneRing::new();
    let mut next_gen = 1u64;

    let (slot1, alloc1, evicted1) = ring.acquire_or_create(ctx, &mut next_gen, 64, 64);
    assert!(alloc1 && evicted1.is_empty());
    assert_eq!(ring.len(), 1);
    assert!(slot1.matches(64, 64));
    assert!(!slot1.has_defined_contents());
    slot1.mark_contents_defined();
    assert!(slot1.has_defined_contents());
    slot1.rollback_contents_defined(false);
    assert!(!slot1.has_defined_contents());
    slot1.mark_contents_defined();

    let (slot2, alloc2, _) = ring.acquire_or_create(ctx, &mut next_gen, 64, 64);
    assert!(alloc2);
    assert_eq!(ring.len(), 2);
    assert_ne!(slot1.slot_key(), slot2.slot_key());

    let (slot3, alloc3, _) = ring.acquire_or_create(ctx, &mut next_gen, 64, 64);
    assert!(alloc3);
    assert_eq!(ring.len(), 3);
    assert_ne!(slot2.slot_key(), slot3.slot_key());

    // Keep slot1 externally pinned while dropping slot2 so acquire_or_create skips slot1.
    let slot2_key = slot2.slot_key();
    drop(slot2);
    drop(slot3);
    let (reused, alloc4, _) = ring.acquire_or_create(ctx, &mut next_gen, 64, 64);
    assert!(!alloc4);
    assert_eq!(reused.slot_key(), slot2_key);
    assert_ne!(reused.slot_key(), slot1.slot_key());

    let (resized, alloc_resized, evicted_on_resize) =
        ring.acquire_or_create(ctx, &mut next_gen, 96, 48);
    assert!(alloc_resized);
    assert_eq!(evicted_on_resize.len(), 3);
    assert_eq!(ring.len(), 1);
    assert!(resized.matches(96, 48));
    assert!(!resized.matches(64, 64));

    let strong_before = slot1.strong_count();
    ring.clear();
    assert_eq!(ring.len(), 0);
    assert_eq!(slot1.strong_count(), strong_before);
    assert!(slot1.has_defined_contents());
    assert!(slot1.matches(64, 64));
}

#[test]
fn evict_client_buffers_clears_capture_context_and_fused_cursor_reuse_policy_works() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_hdr_host_pair() else {
        return;
    };
    let ctx = panel_host.context();
    let (_display, state) = make_hdr_test_state(64, 64);

    if let Ok(capture_ctx) = kylver_gpu::VulkanCaptureContext::from_host_lazy(ctx) {
        host.set_capture_context_for_test(Some(capture_ctx));
        assert!(host.has_capture_context());
        assert_eq!(host.capture_context_cache_counts(), Some((0, 0)));
    }
    host.evict_client_buffers(&[kylver_gpu::ClientBufferId(42)]);
    assert_eq!(host.dmabuf_capture_blitter.cache_stats().len, 0);
    if host.has_capture_context() {
        assert_eq!(host.capture_context_cache_counts(), Some((0, 0)));
    }

    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("test-fused-cursor-reuse"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let query = super::super::targets::CaptureReuseQuery {
        state: &state,
        rendered_output: Some((&tex, wgpu::TextureFormat::Bgra8Unorm, (64, 64))),
        output_size: (64, 64),
        options: StageBRenderOptions {
            include_cursor: true,
            ..StageBRenderOptions::display()
        },
        rendered_has_cursor: false,
    };
    assert!(
        !super::super::targets::can_reuse_rendered_output_for_dmabuf_with_fused_cursor(
            &query,
            kylver_gpu::DRM_FORMAT_ARGB8888,
            false,
        )
    );
    assert!(
        super::super::targets::can_reuse_rendered_output_for_dmabuf_with_fused_cursor(
            &query,
            kylver_gpu::DRM_FORMAT_ARGB8888,
            true,
        )
    );
}
