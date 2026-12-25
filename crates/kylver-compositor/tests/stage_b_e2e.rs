// SPDX-License-Identifier: MIT

//! End-to-end Stage B Vulkan/`wgpu` golden pixel and integration test suite.
//!
//! Exercises real Wayland clients, shell memfd panels, SSD chrome, scanout,
//! GPU recovery, buffer eviction, and live and frozen screenshot capture.
//! Runs headlessly on software Vulkan (`llvmpipe`).

use kylver_compositor::backend::scene::StageBRenderOptions;
use kylver_core::{Action, Rect};
use kylver_gpu::{
    DirectScanoutDecision, DirectScanoutFallbackReason, GpuError, OverlayBlockerKind,
};
use kylver_protocol::{
    shm_ring::PanelGlassSpec,
    wayland::client::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

#[path = "stage_b_e2e/capture.rs"]
mod capture;
#[path = "stage_b_e2e/clients.rs"]
mod clients;
mod common;
#[path = "stage_b_e2e/desktop.rs"]
mod desktop;
#[path = "stage_b_e2e/panels.rs"]
mod panels;
#[path = "stage_b_e2e/render.rs"]
mod render;
#[path = "stage_b_e2e/scanout.rs"]
mod scanout;

use clients::Server;
use panels::{OPAQUE, PanelSpec};
use render::{DISPLAY_WITHOUT_CURSOR, Gpu, pixel_at};
use scanout::assert_counts;

// Both app and panel clients use unit user data and need only the proxy,
// event and queue handle from Wayland's fixed Dispatch::event signature.
struct TestDispatch;

trait HandleEvent<I: Proxy>: Sized {
    fn handle(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);
}

impl<I: Proxy, C: Dispatch<I, ()> + HandleEvent<I>> Dispatch<I, (), C> for TestDispatch {
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(proxy, event, qh);
    }
}

#[test]
fn stage_b_desktop_golden_pixels_ssd_roundness_pose_and_frosted_blur() {
    let layouts = desktop::layouts();
    let mut server = Server::with_layout(
        "kylver-stage-b-golden-e2e",
        (360, 240),
        Some(layouts.path()),
        Some("test.flat"),
    );
    let mut app = server.app();
    let tiled = app.window(&mut server, "Tiled Orange");
    let orange = app.solid_buffer((140, 160), [250, 125, 15, 255]);
    orange.commit_to(&tiled);
    app.pump(&mut server);

    let floating = app.window(&mut server, "Floating Cyan");
    let id = *server
        .state
        .core
        .window_order()
        .last()
        .expect("second window id");
    server.float(id, Rect::new(184.0, 20.0, 156.0, 112.0));
    let cyan = app.solid_buffer((156, 112), [18, 224, 238, 255]);
    cyan.commit_to(&floating);
    app.pump(&mut server);
    server.settle_springs();

    // Straddle the orange window and dark canvas so the blur samples both backdrops.
    let mut shell = server.shell();
    let _glass = shell.mount(
        &mut server,
        PanelSpec {
            key: "frosted-dock",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (60, 140, 200, 72),
            bg: [0.10, 0.14, 0.22, 0.35],
            label: "KYLVER",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 160,
            },
            visible: true,
        },
    );

    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);
    let rgba_100 = desktop::assert_desktop(&mut server, &mut gpu, &target);
    desktop::compare_roundness(&mut server, &mut gpu, &target, &rgba_100);
    desktop::assert_tilted_pose(&mut server, &mut gpu, &target);
}

#[test]
fn stage_b_direct_scanout_transition_sequence_and_fallback_stats() {
    let mut server = Server::new("kylver-stage-b-scanout-e2e", (1280, 720));
    scanout::advertise(&mut server);
    let mut app = server.app();
    let _game = scanout::fullscreen_game(&mut server, &mut app);
    let expected = scanout::expected_candidate(&server);

    let mut shell = server.shell();
    let osd = shell.mount(
        &mut server,
        PanelSpec {
            key: "kylver.osd",
            layer: PanelLayer::Overlay,
            role: PanelRole::Hud,
            geom: (540, 600, 200, 56),
            bg: [0.12, 0.14, 0.20, 0.92],
            label: "VOL 80%",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 235,
            },
            visible: false,
        },
    );
    let mut gpu = Gpu::new();
    let scene = &mut gpu.scene;
    let caps = scanout::caps(server.size);
    let first = scene.evaluate_output_scanout(&server.state, &caps);
    assert_eq!(first, expected);
    assert_counts(&scene.scanout_stats, 1, 1, 0);
    assert!(scene.scanout_stats.is_currently_scanning_out());

    osd.panel.set_visible(1);
    shell.pump(&mut server);
    let obstructed = scene.evaluate_output_scanout(&server.state, &caps);
    assert_eq!(
        obstructed,
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd),
        }
    );
    assert_counts(&scene.scanout_stats, 2, 1, 1);
    assert!(!scene.scanout_stats.is_currently_scanning_out());

    osd.panel.set_visible(0);
    shell.pump(&mut server);
    let resumed = scene.evaluate_output_scanout(&server.state, &caps);
    assert_eq!(resumed, first);
    assert_counts(&scene.scanout_stats, 3, 2, 1);
    assert!(scene.scanout_stats.is_currently_scanning_out());

    // Runtime DRM fallback reclassifies frame 3 without inflating total_frames.
    scene.record_direct_scanout_fallback(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    assert_counts(&scene.scanout_stats, 3, 1, 2);
    assert!(!scene.scanout_stats.is_currently_scanning_out());
    assert_eq!(
        scene.scanout_stats.last_decision,
        Some(DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::UnsupportedFormatOrModifier,
        })
    );
}

#[test]
fn stage_b_non_modal_shm_dialog_above_fullscreen_dmabuf_forces_composite() {
    let mut server = Server::new("kylver-stage-b-scanout-shm-dialog", (1280, 720));
    scanout::advertise(&mut server);
    let mut app = server.app();
    let game = scanout::fullscreen_game(&mut server, &mut app);
    let expected = scanout::expected_candidate(&server);
    let mut gpu = Gpu::new();
    let scene = &mut gpu.scene;
    let caps = scanout::caps(server.size);

    assert_eq!(
        scene.evaluate_output_scanout(&server.state, &caps),
        expected
    );

    let dialog = app.child_dialog(&mut server, "Open File", &game.window.toplevel);
    let shm_buf = app.solid_buffer((480, 320), [240, 240, 240, 255]);
    shm_buf.commit_to(&dialog.window);
    app.pump(&mut server);
    server.settle_springs();

    let game_id = server.state.core.window_order()[0];
    let dialog_id = server
        .state
        .core
        .focused_window()
        .expect("dialog window mapped");
    assert_ne!(dialog_id, game_id);
    assert!(server.state.core.window(game_id).expect("game").fullscreen);
    assert!(!server.state.modal_windows.contains(&dialog_id));
    assert!(server.state.core.has_dialog_parents());

    assert_eq!(
        scene.evaluate_output_scanout(&server.state, &caps),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel,
            ),
        }
    );

    dialog.window.surface.attach(None, 0, 0);
    dialog.window.surface.commit();
    app.pump(&mut server);
    server.settle_springs();
    assert_eq!(
        scene.evaluate_output_scanout(&server.state, &caps),
        expected
    );
}

#[test]
fn stage_b_e2e_gpu_lost_recovery_rebuilds_pipeline_and_shell_glyphs() {
    let mut server = Server::new("kylver-stage-b-gpu-lost-e2e", (320, 200));
    let mut app = server.app();
    let win = app.window(&mut server, "Recovery App");
    server.float(
        server.state.core.window_order()[0],
        Rect::new(20.0, 56.0, 200.0, 120.0),
    );
    let blue = app.solid_buffer((200, 120), [30, 110, 245, 255]);
    blue.commit_to(&win);
    app.pump(&mut server);
    server.settle_springs();

    let mut shell = server.shell();
    let bar = PanelSpec {
        key: "top-bar",
        layer: PanelLayer::Bar,
        role: PanelRole::Bar,
        geom: (0, 0, server.size.0, 32),
        bg: [0.08, 0.45, 0.22, 1.0],
        label: "KYLVER GPU OK",
        glass: OPAQUE,
        visible: true,
    };
    let mut top_bar = shell.mount(&mut server, bar);
    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);
    let pre_report = gpu
        .render(&mut server, &target, StageBRenderOptions::display())
        .expect("pre-loss frame must succeed");
    assert_eq!(pre_report.dirty_panels_encoded, 1);
    server.state.shell.flush_frame_dones();
    shell.pump(&mut server);

    gpu.panels.context().mark_lost();
    assert!(gpu.panels.gpu_lost());
    let lost_err = gpu
        .render(&mut server, &target, StageBRenderOptions::display())
        .expect_err("render while GPU_LOST must return GpuError::DeviceLost");
    assert!(matches!(lost_err, GpuError::DeviceLost));
    drop(target);

    gpu.scene
        .reset_for_gpu_lost(&mut gpu.panels)
        .expect("reset_for_gpu_lost must recreate VulkanHostContext and SceneCompositor");
    assert!(!gpu.panels.gpu_lost());
    let _ = server.state.init_dmabuf_from_vulkan(
        gpu.panels.context().drm_format_modifiers(),
        None,
        None,
    );
    server.state.shell.send_gpu_reset();
    shell.pump(&mut server);
    assert_eq!(
        shell.events.gpu_reset_count, 1,
        "kylver-shell must receive kylver_shell_manager_v1::gpu_reset"
    );
    top_bar.commit_full_atlas_frame(1);
    shell.pump(&mut server);
    desktop::assert_recovered(&mut server, &mut gpu);
}

#[test]
fn stage_b_unified_client_buffer_id_eviction_has_zero_mismatch() {
    let mut server = Server::new("kylver-stage-b-unified-id-e2e", (160, 120));
    let mut app = server.app();
    let win = app.window(&mut server, "Unified ID Window");
    let buf1 = app.solid_buffer((80, 60), [240, 30, 30, 255]);
    let buf2 = app.solid_buffer((80, 60), [30, 240, 60, 255]);
    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);
    let surface = server.surface(server.state.core.window_order()[0]);

    buf1.commit_to(&win);
    app.pump(&mut server);
    server.settle_springs();
    let id1 = server.buffer_id(
        &surface,
        "attached buf1",
        "KylverState must assign ClientBufferId on commit",
    );
    gpu.render(&mut server, &target, StageBRenderOptions::display())
        .expect("render frame 1 with buf1");
    assert!(
        gpu.scene.shm_cache.contains(id1),
        "StageBSceneHost must cache buf1 under KylverState's exact ClientBufferId {id1}"
    );

    buf2.commit_to(&win);
    app.pump(&mut server);
    let id2 = server.buffer_id(
        &surface,
        "attached buf2",
        "KylverState must assign ClientBufferId for buf2",
    );
    assert_ne!(id1, id2);
    gpu.render(&mut server, &target, StageBRenderOptions::display())
        .expect("render frame 2 with buf2");
    assert!(gpu.scene.shm_cache.contains(id1));
    assert!(gpu.scene.shm_cache.contains(id2));

    buf1.buffer.destroy();
    app.pump(&mut server);
    let evicted = server.state.take_evicted_client_buffers();
    assert_eq!(
        evicted,
        vec![id1],
        "KylverState must emit exact ClientBufferId for destroyed buf1"
    );
    gpu.scene.evict_client_buffers(&evicted);
    assert!(
        !gpu.scene.shm_cache.contains(id1),
        "evicting KylverState's ID must remove buf1 directly from StageBSceneHost::shm_cache"
    );
    assert!(
        gpu.scene.shm_cache.contains(id2),
        "live buf2 must remain intact in StageBSceneHost::shm_cache"
    );
}

#[test]
fn stage_b_wgpu_capture_excludes_capture_overlay_and_hud_preserving_scene_and_ssd() {
    let mut server = Server::new("kylver-stage-b-capture-exclusion-e2e", (320, 200));
    server.state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    let mut app = server.app();
    let win = app.window(&mut server, "Emerald Window");
    server.float(
        server.state.core.window_order()[0],
        Rect::new(30.0, 44.0, 240.0, 136.0),
    );
    let emerald = app.solid_buffer((240, 136), [25, 225, 90, 255]);
    emerald.commit_to(&win);
    app.pump(&mut server);
    server.settle_springs();

    let mut shell = server.shell();
    let bar = capture::top_bar(server.size.0);
    let _normal_bar = shell.mount(&mut server, bar);
    let _overlay = shell.mount(&mut server, capture::OVERLAY);
    let popup = capture::popover((220, 96, 60, 48), [0.08, 0.14, 0.96, 1.0], "");
    let _popup = shell.mount(&mut server, popup);
    let _hud = shell.mount(&mut server, capture::HUD);
    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);
    capture::assert_live_overlays(&mut server, &mut gpu, &target);
    let img = capture::fullscreen_png(
        &mut server,
        &mut gpu,
        &target,
        "stage-b-excluded-capture.png",
    );
    capture::assert_captured_desktop(&img);
}

#[test]
fn stage_b_screenshot_captures_open_start_menu_beneath_excluded_capture_overlay() {
    let mut server = Server::new("kylver-stage-b-start-menu-capture-e2e", (320, 200));
    let mut shell = server.shell();
    // Mount capture-overlay first, so launcher has a higher PanelId on the same layer.
    let overlay = capture::modal(server.size, [0.95, 0.06, 0.06, 1.0], "CAPTURE", true);
    let _overlay = shell.mount(&mut server, overlay);
    let _start_menu = shell.mount(
        &mut server,
        PanelSpec {
            key: "launcher",
            layer: PanelLayer::Overlay,
            role: PanelRole::Launcher,
            geom: (60, 40, 200, 120),
            bg: [0.06, 0.72, 0.96, 1.0],
            label: "MENU",
            glass: OPAQUE,
            visible: true,
        },
    );

    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render live display frame");
    let display_rgba = gpu.read(&target).expect("readback display frame");
    let live_center = pixel_at(&display_rgba, server.size.0, 160, 100);
    assert!(
        live_center[0] > 220 && live_center[0] > live_center[2].saturating_add(140),
        "live display must composite red capture-overlay above Start Menu, got {live_center:?}"
    );

    let img = capture::fullscreen_png(&mut server, &mut gpu, &target, "start-menu-screenshot.png");
    let captured_menu_px = img.get_pixel(160, 100).0;
    assert!(
        captured_menu_px[2] > 210 && captured_menu_px[1] > 180 && captured_menu_px[0] < 90,
        "captured PNG must preserve cyan Start Menu beneath excluded capture-overlay, got {captured_menu_px:?}"
    );
}

#[test]
fn stage_b_commit_then_destroy_wl_buffer_reuses_retired_id_without_leaking() {
    let mut server = Server::new("kylver-stage-b-commit-destroy-e2e", (160, 120));
    let mut app = server.app();
    let win = app.window(&mut server, "Commit Then Destroy");
    let buf1 = app.solid_buffer((140, 100), [240, 30, 30, 255]);
    let buf2 = app.solid_buffer((140, 100), [30, 235, 65, 255]);
    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);

    // Destroy before the first pump, keeping the surface mapped.
    buf1.commit_to(&win);
    buf1.buffer.destroy();
    app.pump(&mut server);
    server.settle_springs();
    gpu.scene
        .evict_client_buffers(&server.state.take_evicted_client_buffers());
    assert_retired_buffer_reused(&mut server, &mut gpu, &target);

    buf2.commit_to(&win);
    app.pump(&mut server);
    let surface = server.surface(server.state.core.window_order()[0]);
    let id2 = server.buffer_id(&surface, "attached buf2", "live buf2 ClientBufferId");
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render frame 3 with live buf2");
    assert_eq!(
        gpu.scene.shm_cache.len(),
        1,
        "replacing retired buf1 with live buf2 must evict retired buf1 immediately"
    );
    assert!(gpu.scene.shm_cache.contains(id2));
    let rgba_f3 = gpu.read(&target).expect("readback frame 3");
    let f3_px = pixel_at(&rgba_f3, server.size.0, 80, 60);
    assert!(
        f3_px[1] > 190 && f3_px[0] < 60,
        "live buf2 must render bright green pixels on frame 3, got {f3_px:?}"
    );

    buf2.buffer.destroy();
    app.pump(&mut server);
    gpu.scene
        .evict_client_buffers(&server.state.take_evicted_client_buffers());
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render frame 4 with retired buf2");
    assert_eq!(gpu.scene.shm_cache.len(), 1);
    win.surface.attach(None, 0, 0);
    win.surface.commit();
    app.pump(&mut server);
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render frame 5 after unmap");
    assert!(
        gpu.scene.shm_cache.is_empty(),
        "unmapping a surface holding a retired buffer must evict its GPU texture cleanly"
    );
}

fn assert_retired_buffer_reused(server: &mut Server, gpu: &mut Gpu, target: &render::Target) {
    gpu.render(server, target, DISPLAY_WITHOUT_CURSOR)
        .expect("render frame 1 with retired buf1");
    assert_eq!(
        gpu.scene.shm_cache.len(),
        1,
        "retired buf1 must occupy exactly 1 ShmTextureCache entry on frame 1"
    );
    gpu.render(server, target, DISPLAY_WITHOUT_CURSOR)
        .expect("render frame 2 with retired buf1");
    assert_eq!(
        gpu.scene.shm_cache.len(),
        1,
        "subsequent frames with the same retired buf1 must reuse its ID with zero leak"
    );
    let rgba_f2 = gpu.read(target).expect("readback frame 2");
    let f2_px = pixel_at(&rgba_f2, server.size.0, 80, 60);
    assert!(
        f2_px[0] > 200 && f2_px[1] < 60,
        "retired buf1 must still render bright red pixels on frame 2, got {f2_px:?}"
    );
}

#[test]
fn stage_b_frozen_screenshot_preserves_dismissed_popover_and_releases_on_completion() {
    let mut server = Server::new("kylver-stage-b-frozen-screenshot-e2e", (320, 200));
    let mut shell = server.shell();
    let scrim = capture::modal(server.size, [0.0, 0.0, 0.0, 0.25], "CAPTURE", false);
    let overlay = shell.mount(&mut server, scrim);
    let magenta = capture::popover((60, 40, 200, 120), [0.94, 0.08, 0.88, 1.0], "POPOVER");
    let popover = shell.mount(&mut server, magenta);
    let hud = PanelSpec {
        geom: (180, 90, 70, 60),
        bg: [0.05, 0.95, 0.05, 1.0],
        label: "",
        ..capture::HUD
    };
    let _hud = shell.mount(&mut server, hud);
    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);

    capture::assert_freeze_before_focus(&mut server, &mut shell, &mut gpu);
    capture::dismiss_popover(&mut server, &mut shell, &popover, &overlay);
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render frozen display frame");
    let frozen_display = gpu.read(&target).expect("readback frozen display");
    let frozen_hud = pixel_at(&frozen_display, server.size.0, 210, 120);
    assert!(
        frozen_hud[0] > 140 && frozen_hud[1] < 80,
        "the live HUD must not cover the frozen popover: {frozen_hud:?}"
    );
    let frozen_center = pixel_at(&frozen_display, server.size.0, 160, 100);
    assert!(
        frozen_center[0] > 140 && frozen_center[2] > 130 && frozen_center[1] < 80,
        "frozen display must keep dismissed magenta popover visible beneath overlay, got {frozen_center:?}"
    );

    overlay.panel.set_visible(0);
    shell.pump(&mut server);
    capture::assert_frozen_crop(&mut server, &mut gpu);
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render unfrozen live frame");
    let live_after = gpu
        .read(&target)
        .expect("readback live frame after unfreeze");
    let live_center = pixel_at(&live_after, server.size.0, 160, 100);
    let live_hud = pixel_at(&live_after, server.size.0, 210, 120);
    assert!(
        live_hud[1] > 220 && live_hud[0] < 80,
        "the recording HUD must return after unfreeze: {live_hud:?}"
    );
    assert!(
        live_center[0] < 100 && live_center[2] < 100,
        "live display after screenshot completion must be unfrozen (no dismissed magenta popover), got {live_center:?}"
    );
}

#[test]
fn stage_b_frozen_screenshot_unfreezes_on_video_switch_and_session_lock() {
    let mut server = Server::new("kylver-stage-b-frozen-unfreeze-e2e", (240, 160));
    let mut shell = server.shell();
    let transparent = capture::modal(server.size, [0.0; 4], "", false);
    let overlay = shell.mount(&mut server, transparent);
    let green = capture::popover((40, 30, 160, 100), [0.08, 0.92, 0.14, 1.0], "GREEN");
    let popover = shell.mount(&mut server, green);
    let mut gpu = Gpu::new();
    let target = gpu.target(server.size);

    capture::request_freeze(&mut server, "queue frozen screenshot");
    capture::process(&mut server, &mut gpu, None);
    capture::dismiss_popover(&mut server, &mut shell, &popover, &overlay);
    assert!(server.state.capture.is_frozen());

    server
        .state
        .execute_capture_wire_request("overlay-mode", r#"{"mode":"video"}"#);
    capture::process(&mut server, &mut gpu, None);
    assert!(
        !server.state.capture.is_frozen(),
        "switching capture-overlay to Video mode must immediately release frozen backdrop"
    );
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render live video-mode frame");
    let video_rgba = gpu.read(&target).expect("readback video frame");
    let video_center = pixel_at(&video_rgba, server.size.0, 120, 80);
    assert!(
        video_center[1] < 100,
        "video mode must show live desktop without dismissed green popover, got {video_center:?}"
    );

    // Restore the popover and freeze again before locking the session.
    popover.panel.set_visible(1);
    shell.pump(&mut server);
    server
        .state
        .execute_capture_wire_request("overlay-mode", r#"{"mode":"screenshot"}"#);
    capture::process(&mut server, &mut gpu, None);
    assert!(server.state.capture.is_frozen());
    server.state.dispatch(Action::LockSession);
    assert!(
        !server.state.capture.is_frozen(),
        "locking the session must immediately abort frozen screenshot mode"
    );
    gpu.render(&mut server, &target, DISPLAY_WITHOUT_CURSOR)
        .expect("render locked frame");
    let locked_rgba = gpu.read(&target).expect("readback locked frame");
    let locked_center = pixel_at(&locked_rgba, server.size.0, 120, 80);
    assert_eq!(
        locked_center,
        [0, 0, 0, 255],
        "locked frame must never leak frozen pre-lock pixels"
    );
}
