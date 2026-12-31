// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{os::fd::AsFd as _, path::Path};

use kylver_gpu::TearingPolicy;
use kylver_tokens::ThemeStore;

use super::*;

#[derive(Clone, Copy)]
struct BarTestModel {
    bg: Color,
    fg: Color,
}

fn bar_test_view(m: &BarTestModel, _: &mut Cx<BarTestModel>) -> El {
    el().w_full()
        .h_full()
        .fill(m.bg)
        .child(el().absolute(120.0, 6.0).size(60.0, 18.0).fill(m.fg))
}

fn init_master_bar_state(
    display: &Display<KylverState>,
    name: &str,
    size: (u32, u32),
    theme_store: ThemeStore,
) -> KylverState {
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(size.0 as i32, size.1 as i32),
        true,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        theme_store,
    )
    .expect("init KylverState")
}

fn build_bar_ring_and_commit(
    panel: &KylverShellPanelV1,
    name: &str,
    model: BarTestModel,
    glass: PanelGlassSpec,
) -> ShmRingWriter {
    let mut rt = Runtime::new(model, bar_test_view, (320.0, 30.0), Env::new(true, 1.0));
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);

    let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create(name, layout).expect("create ring");
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write slot 0");
    assert!(count >= 1, "bar runtime must emit at least foreground rect");
    let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
        .expect("atlas h");
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring bytes fit u32"),
    );
    panel.commit_frame(
        0,
        1,
        count,
        0,
        0,
        rune::text::ATLAS_SIZE,
        atlas_h,
        glass.blur_px,
        u32::from(glass.opacity_u8),
        0,
    );
    writer
}

fn create_bar_panel(
    client: &MockShellClient,
    qh: &QueueHandle<MockShellClient>,
) -> (WlSurface, KylverShellPanelV1) {
    let surface = client
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(qh, ());
    let panel = client.manager.as_ref().expect("mgr").create_panel(
        &surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:DP-1".to_owned(),
        qh,
        (),
    );
    panel.set_visible(1);
    (surface, panel)
}

fn render_bar_variant(
    name: &str,
    model: BarTestModel,
    glass: PanelGlassSpec,
) -> (Vec<u8>, StageBFrameReport, DirectScanoutDecision) {
    let (out_w, out_h, bar_h) = (320_u32, 200_u32, 30_u32);
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut tokens = SemanticTokens::dark_default();
    tokens.surface.base = Rgba {
        r: 0.90,
        g: 0.10,
        b: 0.50,
        a: 1.0,
    };
    tokens.transparency.frosted_glass = true;
    tokens.transparency.surface_opacity = 0.72;
    let mut state = init_master_bar_state(&display, name, (out_w, out_h), ThemeStore::new(tokens));

    let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
    let qh = queue.handle();
    let (_surface, panel) = create_bar_panel(&client, &qh);
    panel.set_geometry(0, 0, out_w, bar_h);
    panel.set_exclusive_zone(Edge::Top, bar_h as i32);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    let _writer = build_bar_ring_and_commit(&panel, name, model, glass);
    conn.flush().expect("flush bar requests");
    display
        .dispatch_clients(&mut state)
        .expect("dispatch bar requests");
    display.flush_clients().expect("flush server events");

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (tex, view) = create_offscreen_target(
        panel_host.context(),
        out_w,
        out_h,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let report = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render bar scene");
    assert_eq!(report.dirty_panels_encoded, 1);
    let rgba = readback_texture_rgba(panel_host.context(), &tex, out_w, out_h).expect("readback");
    let scanout = scene_host.evaluate_output_scanout(
        &state,
        &OutputScanoutCaps {
            output_size: Size::new(out_w as i32, out_h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: TearingPolicy::Off,
            hdr_enabled: false,
            output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
            output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
            has_output_hdr_shader_override: false,
            disallow_overlays_for_capture_tap: false,
        },
    );
    (rgba, report, scanout)
}

#[test]
fn stage_b_transparent_and_glassy_bar_keep_foreground_opaque_and_background_accurate() {
    let _gpu = scene_gpu_guard();
    let fg = Color {
        r: 0.02,
        g: 0.90,
        b: 0.05,
        a: 1.0,
    };
    let (trans_rgba, trans_report, trans_scanout) = render_bar_variant(
        "kylver-stage-b-transparent-bar",
        BarTestModel {
            bg: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            fg,
        },
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
    );
    assert_eq!(trans_report.blur_stats.blur_passes_executed, 0);
    assert_eq!(
        trans_scanout,
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            )
        }
    );
    let backdrop_px = pixel_at(&trans_rgba, 320, 20, 100);
    assert_eq!(pixel_at(&trans_rgba, 320, 20, 15), backdrop_px);
    let trans_fg = pixel_at(&trans_rgba, 320, 150, 15);
    assert!(trans_fg[1] >= 220 && trans_fg[0] <= 40 && trans_fg[3] == 255);

    let (glass_rgba, glass_report, _) = render_bar_variant(
        "kylver-stage-b-glassy-bar",
        BarTestModel {
            bg: Color {
                r: 0.01,
                g: 0.01,
                b: 0.02,
                a: 0.72,
            },
            fg,
        },
        PanelGlassSpec {
            blur_px: 14,
            opacity_u8: 184,
        },
    );
    assert!(glass_report.blur_stats.blur_passes_executed >= 2);
    let glass_bg = pixel_at(&glass_rgba, 320, 20, 15);
    let glass_fg = pixel_at(&glass_rgba, 320, 150, 15);
    assert!(glass_bg[0] < backdrop_px[0].saturating_sub(40) && glass_bg[0] > 15);
    assert!(glass_fg[1] >= 220 && glass_fg[0] <= 40 && glass_fg[3] == 255);
}

struct BarRegionSpec {
    geom: (i32, i32, u32, u32),
    input_rect: Option<(i32, i32, i32, i32)>,
}

fn commit_bar_input_region_and_build_spec(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (
        &Connection,
        &mut EventQueue<MockShellClient>,
        &mut MockShellClient,
    ),
    bar: (&WlSurface, &KylverShellPanelV1),
    spec: BarRegionSpec,
) -> super::panels::PanelDrawSpec {
    let (display, state) = server;
    let (conn, queue, client) = shell;
    let (surface, panel) = bar;
    let BarRegionSpec { geom, input_rect } = spec;
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    panel.set_geometry(geom.0, geom.1, geom.2, geom.3);
    if let Some((x, y, w, h)) = input_rect {
        let region = comp.create_region(&qh, ());
        region.add(x, y, w, h);
        surface.set_input_region(Some(&region));
        surface.commit();
        region.destroy();
    } else {
        surface.set_input_region(None);
        surface.commit();
    }
    pump_wayland_client((display, state), (conn, queue, client), 3);
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == "bar:DP-1")
        .expect("bar panel");
    let tokens = SemanticTokens::dark_default();
    let glass = PanelGlassSpec {
        blur_px: 16,
        opacity_u8: 184,
    };
    build_panel_draw_spec(rec, glass, &tokens, (1920, 1080))
}

#[test]
fn glassy_bar_blur_region_uses_visible_input_region_instead_of_shadow_bleed() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = init_master_bar_state(
        &display,
        "kylver-glassy-bar-blur-test",
        (1920, 1080),
        ThemeStore::load_from_paths(None, None),
    );
    let (conn, mut queue, mut client) = connect_mock_shell(&mut display, &mut state);
    let qh = queue.handle();
    let (surface, panel) = create_bar_panel(&client, &qh);

    // 1. Docked Glassy Top bar with downward shadow bleed (1920x76), input_region (0, 0, 1920, 30).
    let docked = commit_bar_input_region_and_build_spec(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        (&surface, &panel),
        BarRegionSpec {
            geom: (0, 0, 1920, 76),
            input_rect: Some((0, 0, 1920, 30)),
        },
    );
    assert_eq!(docked.blur_regions.len(), 1);
    assert_eq!(
        (
            docked.rect,
            docked.blur_regions[0].rect,
            docked.blur_regions[0].corner_radii_px
        ),
        (
            Rect::new(0.0, 0.0, 1920.0, 76.0),
            Rect::new(0.0, 0.0, 1920.0, 30.0),
            [0.0; 4]
        )
    );
    assert!(docked.blur_regions[0].blur_px > 0);

    // 2. Floating Glassy Top bar with side bleed (1920x84), input_region (10, 8, 1900, 30).
    let float_spec = commit_bar_input_region_and_build_spec(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        (&surface, &panel),
        BarRegionSpec {
            geom: (0, 0, 1920, 84),
            input_rect: Some((10, 8, 1900, 30)),
        },
    );
    assert_eq!(float_spec.blur_regions.len(), 1);
    assert_eq!(
        (float_spec.rect, float_spec.blur_regions[0].rect),
        (
            Rect::new(0.0, 0.0, 1920.0, 84.0),
            Rect::new(10.0, 8.0, 1900.0, 30.0)
        )
    );
    assert!(
        float_spec.blur_regions[0]
            .corner_radii_px
            .iter()
            .all(|&r| r > 0.0)
    );

    // 3. Clearing input_region back to None falls back cleanly to full panel geometry.
    let fb_spec = commit_bar_input_region_and_build_spec(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        (&surface, &panel),
        BarRegionSpec {
            geom: (0, 0, 1920, 30),
            input_rect: None,
        },
    );
    assert_eq!(fb_spec.blur_regions.len(), 1);
    assert_eq!(
        (
            fb_spec.blur_regions[0].rect,
            fb_spec.blur_regions[0].corner_radii_px
        ),
        (Rect::new(0.0, 0.0, 1920.0, 30.0), [0.0; 4])
    );
}
