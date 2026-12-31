// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    os::fd::AsFd as _,
    sync::{Arc as StdArc, Mutex},
};

use kylver_protocol::ipc::CaptureAudioMode;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1 as ServerScFrame,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 as ServerScMgr,
};
use wayland_client::{
    Proxy,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    protocol::{
        wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_shm as c_wl_shm,
        wl_shm_pool as c_wl_shm_pool,
    },
};

use super::*;

fn wait_for_screenshot_saved(
    state: &mut KylverState,
    timeout: Duration,
) -> Option<CaptureEventPayload> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(ev) = state
            .capture
            .poll_completions()
            .into_iter()
            .find(|e| matches!(e, CaptureEventPayload::ScreenshotSaved { .. }))
        {
            return Some(ev);
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

fn default_test_scanout_caps(size: (u32, u32), scale: f32) -> OutputScanoutCaps {
    OutputScanoutCaps {
        output_size: Size::new(size.0 as i32, size.1 as i32),
        scale,
        transform: OutputTransform::Normal,
        primary_plane_formats: Vec::new(),
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: false,
    }
}

fn render_live_display_pass(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    dims: (u32, u32),
    exp: [u8; 3],
) -> wgpu::Texture {
    let (scene_host, state, panel_host) = hosts;
    let (out_w, out_h) = dims;
    let (target_tex, target_view) = create_offscreen_target(
        panel_host.context(),
        out_w,
        out_h,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let report = scene_host
        .render_frame_into_view(
            state,
            panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("render Stage B display frame");
    assert_eq!(report.dirty_panels_encoded, 2);
    assert!(report.used_intermediate_blur_target);
    assert!(
        report.blur_stats.blur_passes_executed >= 2,
        "frosted panel must execute separable Gaussian blur passes, got {:?}",
        report.blur_stats
    );
    assert!(
        report.compositor_stats.ssd_renders_last_frame >= 1,
        "floating window must rasterize Rune SSD chrome"
    );
    let display_rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
        .expect("readback display");
    assert_display_pass_pixels(&display_rgba, dims, exp);
    target_tex
}

fn verify_display_and_filtered_passes(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    dims: (u32, u32),
) -> (wgpu::Texture, wgpu::Texture) {
    let (scene_host, state, panel_host) = hosts;
    let (out_w, out_h) = dims;
    let expected_bg = kylver_tokens::SemanticTokens::default().surface.base;
    let exp = [
        (expected_bg.r * 255.0).round() as u8,
        (expected_bg.g * 255.0).round() as u8,
        (expected_bg.b * 255.0).round() as u8,
    ];
    let target_tex = render_live_display_pass((scene_host, state, panel_host), dims, exp);

    let (filtered_tex, filtered_view) = create_offscreen_target(
        panel_host.context(),
        out_w,
        out_h,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );
    let filtered_report = scene_host
        .render_frame_into_view(
            state,
            panel_host,
            &filtered_view,
            Some(&filtered_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions {
                include_cursor: false,
                exclude_capture_ui: true,
                only_window: None,
                target_source_key: None,
            },
        )
        .expect("render capture-filtered frame");
    assert!(
        !filtered_report.used_intermediate_blur_target,
        "target with TEXTURE_BINDING must blur directly without intermediate target"
    );
    assert_eq!(
        filtered_report.dirty_panels_encoded, 0,
        "unchanged panels must do zero Rune work on subsequent frames"
    );
    let filtered_rgba = readback_texture_rgba(panel_host.context(), &filtered_tex, out_w, out_h)
        .expect("readback filtered");
    assert_filtered_pass_pixels(&filtered_rgba, out_w, exp);
    (target_tex, filtered_tex)
}

fn assert_display_pass_pixels(display_rgba: &[u8], dims: (u32, u32), exp: [u8; 3]) {
    let (out_w, out_h) = dims;
    let bg = pixel_at(display_rgba, out_w, out_w - 3, out_h - 3);
    assert!(
        bg[0].abs_diff(exp[0]) <= 3
            && bg[1].abs_diff(exp[1]) <= 3
            && bg[2].abs_diff(exp[2]) <= 3
            && bg[3] == 255,
        "bg={bg:?}, expected≈[{}, {}, {}, 255]",
        exp[0],
        exp[1],
        exp[2]
    );
    let glass_px = pixel_at(display_rgba, out_w, 210, 110);
    assert!(
        glass_px[1] > glass_px[0] + 20 && glass_px[1] > 60,
        "expected green frosted panel pixel at (210,110), got {glass_px:?}"
    );
    let cap_px = pixel_at(display_rgba, out_w, 260, 25);
    assert!(
        cap_px[0] > 200 && cap_px[0] > cap_px[1].saturating_add(100) && cap_px[3] == 255,
        "expected bright red capture-overlay pixel in display pass, got {cap_px:?}"
    );
}

fn assert_filtered_pass_pixels(filtered_rgba: &[u8], out_w: u32, exp: [u8; 3]) {
    let cap_px = pixel_at(filtered_rgba, out_w, 260, 25);
    assert!(
        cap_px[0].abs_diff(exp[0]) <= 3
            && cap_px[1].abs_diff(exp[1]) <= 3
            && cap_px[2].abs_diff(exp[2]) <= 3,
        "capture-overlay must be excluded when exclude_capture_ui=true, got {cap_px:?}"
    );
    let glass_px = pixel_at(filtered_rgba, out_w, 210, 110);
    assert!(
        glass_px[1] > 60,
        "normal frosted panel must still render when exclude_capture_ui=true, got {glass_px:?}"
    );
}

fn verify_cropped_and_reused_screenshots(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    targets: (&wgpu::Texture, &wgpu::Texture, (u32, u32)),
) {
    let (scene_host, state, panel_host) = hosts;
    let (target_tex, filtered_tex, (out_w, out_h)) = targets;
    let dir = tempfile::tempdir().expect("tempdir");

    let png_path = dir.path().join("stage-b-crop.png");
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::Region {
                x: 140,
                y: 10,
                width: 150,
                height: 130,
            },
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(png_path.to_string_lossy().into_owned()),
            annotate: false,
        })
        .expect("queue screenshot");
    state.process_wgpu_captures(
        scene_host,
        panel_host,
        Some((target_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
        true,
    );
    let saved_event = wait_for_screenshot_saved(state, Duration::from_secs(4));
    assert!(
        matches!(
            saved_event,
            Some(CaptureEventPayload::ScreenshotSaved {
                width: 150,
                height: 130,
                ..
            })
        ),
        "expected ScreenshotSaved 150x130, got {saved_event:?}"
    );
    let img = image::open(&png_path)
        .expect("open captured PNG")
        .to_rgba8();
    assert_eq!(img.dimensions(), (150, 130));
    let crop_cap_px = img.get_pixel(120, 15).0;
    assert!(
        crop_cap_px[0] < 50 && crop_cap_px[3] == 255,
        "captured PNG must exclude capture-overlay and force opaque alpha, got {crop_cap_px:?}"
    );
    let crop_glass_px = img.get_pixel(70, 100).0;
    assert!(
        crop_glass_px[1] > 60 && crop_glass_px[3] == 255,
        "captured PNG must contain green frosted panel pixels, got {crop_glass_px:?}"
    );

    verify_direct_reuse_screenshot(
        (scene_host, state, panel_host),
        (filtered_tex, (out_w, out_h)),
        dir.path(),
    );
}

fn verify_direct_reuse_screenshot(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target_and_dims: (&wgpu::Texture, (u32, u32)),
    dir: &std::path::Path,
) {
    let (scene_host, state, panel_host) = hosts;
    let (filtered_tex, (out_w, out_h)) = target_and_dims;
    for panel in state.shell.panels_mut() {
        if panel.panel_key == CAPTURE_OVERLAY_PANEL_KEY {
            panel.visible = false;
        }
    }
    let reuse_png_path = dir.join("stage-b-reuse.png");
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::Region {
                x: 150,
                y: 70,
                width: 90,
                height: 60,
            },
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(reuse_png_path.to_string_lossy().into_owned()),
            annotate: false,
        })
        .expect("queue reuse screenshot");
    state.process_wgpu_captures(
        scene_host,
        panel_host,
        Some((
            filtered_tex,
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
        )),
        false,
    );
    let reused_event = wait_for_screenshot_saved(state, Duration::from_secs(4));
    assert!(
        matches!(
            reused_event,
            Some(CaptureEventPayload::ScreenshotSaved {
                width: 90,
                height: 60,
                ..
            })
        ),
        "expected direct-reuse ScreenshotSaved 90x60, got {reused_event:?}"
    );
    let reuse_img = image::open(&reuse_png_path)
        .expect("open direct-reuse PNG")
        .to_rgba8();
    assert_eq!(reuse_img.dimensions(), (90, 60));
    let reuse_px = reuse_img.get_pixel(45, 30).0;
    assert!(
        reuse_px[1] > 60 && reuse_px[3] == 255,
        "direct-reuse PNG must match green frosted panel pixels, got {reuse_px:?}"
    );
}

fn mount_capture_test_panels(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (&Connection, &QueueHandle<MockShellClient>, &MockShellClient),
) -> (MountedMockPanel, MountedMockPanel) {
    let (display, state) = server;
    let frosted = mount_mock_shell_panel(
        (display, state),
        shell,
        MockPanelSpec {
            panel_key: "frosted-card",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (140, 60, 140, 80),
            bg: Color {
                r: 0.10,
                g: 0.65,
                b: 0.35,
                a: 0.65,
            },
            label: "GLASS",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 220,
            },
        },
    );
    let capture_overlay = mount_mock_shell_panel(
        (display, state),
        shell,
        MockPanelSpec {
            panel_key: CAPTURE_OVERLAY_PANEL_KEY,
            layer: PanelLayer::Overlay,
            role: PanelRole::Hud,
            geom: (220, 10, 80, 40),
            bg: Color {
                r: 0.95,
                g: 0.08,
                b: 0.08,
                a: 1.0,
            },
            label: "CAP",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
        },
    );
    (frosted, capture_overlay)
}

#[test]
fn stage_b_scene_host_renders_ssd_frosted_panel_capture_exclusion_and_wgpu_capture() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (320_u32, 200_u32);
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stage-b-scene-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        Some("kylver.floating"),
    )
    .expect("init KylverState");

    let _ = state
        .theme_store
        .apply_override(&kylver_tokens::ThemeOverride {
            transparency: Some(kylver_tokens::TransparencyOverride {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        });
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(20.0, 20.0, 180.0, 120.0),
    });
    settle_springs(&mut state, 180);

    let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
    let qh = queue.handle();
    let _panels = mount_capture_test_panels((&mut display, &mut state), (&conn, &qh, &client));

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext on llvmpipe/GPU");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let (target_tex, filtered_tex) = verify_display_and_filtered_passes(
        (&mut scene_host, &mut state, &mut panel_host),
        (out_w, out_h),
    );

    let caps = default_test_scanout_caps((out_w, out_h), 1.0);
    assert_eq!(
        scene_host.evaluate_output_scanout(&state, &caps),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::CaptureOverlay
            )
        }
    );
    assert_eq!(
        (
            scene_host.scanout_stats.total_frames,
            scene_host.scanout_stats.composite_frames
        ),
        (1, 1)
    );

    verify_cropped_and_reused_screenshots(
        (&mut scene_host, &mut state, &mut panel_host),
        (&target_tex, &filtered_tex, (out_w, out_h)),
    );
}

#[test]
fn frozen_selector_receipt_is_held_until_its_output_flip() {
    use crate::backend::drm::receipts::FrameReceipts;
    let _gpu = scene_gpu_guard();
    let mut display = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "frozen-selector".into(),
        Size::new(320, 200),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    let (conn, mut queue, mut client) = connect_mock_shell(&mut display, &mut state);
    let mut panels =
        MemfdPanelHost::new_internal_texture(VulkanHostContext::new().expect("context"));
    let mut scene = StageBSceneHost::new(panels.context()).expect("scene");
    state.capture.request_frozen_overlay();
    scene
        .capture_frozen_frames_for_state(&mut state, &mut panels)
        .expect("freeze");
    state.capture.mark_frozen(true, Instant::now());
    let (card, selector) = mount_capture_test_panels(
        (&mut display, &mut state),
        (&conn, &queue.handle(), &client),
    );
    let (tex, view) = create_offscreen_target(
        panels.context(),
        320,
        200,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (320, 200));
    let mut contents = crate::presentation::FrameContents::default();
    scene
        .render_output_frame_into_view_with_scanout(
            &mut state,
            &mut panels,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            StageBRenderOptions::display(),
            StageBScanoutSubmission {
                contents: Some(&mut contents),
                ..Default::default()
            },
        )
        .expect("scanout");
    let id = state
        .shell
        .visible_panels_front_to_back()
        .into_iter()
        .find(|p| p.panel_key == CAPTURE_OVERLAY_PANEL_KEY)
        .expect("selector")
        .id;
    assert_eq!(contents.panels, [(id, 1)]);
    let mut receipts = FrameReceipts::collect(&mut state, &contents, None, |_| unreachable!());
    state.shell.flush_frame_dones();
    let mut receive = |client: &mut MockShellClient| {
        display.flush_clients().expect("flush");
        for _ in 0..16 {
            let read_more = conn
                .prepare_read()
                .is_some_and(|guard| matches!(guard.read(), Ok(n) if n > 0));
            queue.dispatch_pending(client).expect("dispatch");
            if !read_more {
                break;
            }
        }
        std::mem::take(&mut client.frame_dones)
    };
    assert_eq!(receive(&mut client), [(card._panel, 0, 1)]);
    receipts.release();
    assert_eq!(receive(&mut client), [(selector._panel, 0, 1)]);
}

#[derive(Default)]
struct ScFrameLog {
    buffer_dims: Option<(u32, u32, u32)>,
    ready: bool,
    failed: bool,
}

struct ScFrameData(StdArc<Mutex<ScFrameLog>>);
impl ObjectData for ScFrameData {
    fn event(
        self: StdArc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<StdArc<dyn ObjectData>> {
        let mut log = self.0.lock().expect("lock frame log");
        match msg.opcode {
            0 => {
                if let [
                    Argument::Uint(_fmt),
                    Argument::Uint(w),
                    Argument::Uint(h),
                    Argument::Uint(stride),
                ] = msg.args.as_slice()
                {
                    log.buffer_dims = Some((*w, *h, *stride));
                }
            }
            2 => log.ready = true,
            3 => log.failed = true,
            _ => {}
        }
        None
    }
    fn destroyed(&self, _: ClientObjectId) {}
}

struct NoopObjData;
impl ObjectData for NoopObjData {
    fn event(
        self: StdArc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<StdArc<dyn ObjectData>> {
        None
    }
    fn destroyed(&self, _: ClientObjectId) {}
}

#[derive(Default)]
struct ScClient {
    shm: Option<c_wl_shm::WlShm>,
    output: Option<c_wl_output::WlOutput>,
    sc_global: Option<(u32, u32)>,
}

delegate_dispatch!(ScClient: [WlRegistry: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for ScClient {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_output" => self.output = Some(reg.bind(name, version.min(3), qh, ())),
            "zwlr_screencopy_manager_v1" => self.sc_global = Some((name, version.min(3))),
            _ => {}
        }
    }
}

delegate_noop!(ScClient: ignore c_wl_shm::WlShm);
delegate_noop!(ScClient: ignore c_wl_shm_pool::WlShmPool);
delegate_noop!(ScClient: ignore c_wl_buffer::WlBuffer);
delegate_noop!(ScClient: ignore c_wl_output::WlOutput);

fn mount_faulty_unattached_panel(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (&Connection, &QueueHandle<MockShellClient>, &MockShellClient),
) -> (WlSurface, KylverShellPanelV1) {
    let (display, state) = server;
    let (shell_conn, shell_qh, shell_client) = shell;
    let faulty_surf = shell_client
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(shell_qh, ());
    let faulty_panel = shell_client.manager.as_ref().expect("mgr").create_panel(
        &faulty_surf,
        None,
        PanelRole::Panel,
        PanelLayer::Overlay,
        "faulty-no-ring".to_owned(),
        shell_qh,
        (),
    );
    faulty_panel.set_geometry(0, 0, 40, 20);
    faulty_panel.set_visible(1);
    faulty_panel.commit_frame(0, 1, 1, 0, 0, 2048, 256, 0, 255, 0);
    shell_conn.flush().expect("flush faulty panel");
    display.dispatch_clients(state).expect("dispatch faulty");
    display.flush_clients().expect("flush server");
    (faulty_surf, faulty_panel)
}

fn verify_isolated_window_screenshot(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target_and_dims: (&wgpu::Texture, (u32, u32)),
    win_id: WindowId,
    dir: &std::path::Path,
) {
    let (scene_host, state, panel_host) = hosts;
    let (out_tex, (out_w, out_h)) = target_and_dims;
    let win_png = dir.join("window-isolated.png");
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::Window { id: win_id.0 },
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(win_png.to_string_lossy().into_owned()),
            annotate: false,
        })
        .expect("queue window screenshot");
    state.process_wgpu_captures(
        scene_host,
        panel_host,
        Some((out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
        false,
    );
    let saved = wait_for_screenshot_saved(state, Duration::from_secs(4));
    assert!(
        matches!(
            saved,
            Some(CaptureEventPayload::ScreenshotSaved {
                width: 120,
                height: 90,
                ..
            })
        ),
        "CaptureTarget::Window screenshot must save 120x90 PNG, got {saved:?}"
    );
    let win_img = image::open(&win_png).expect("open window PNG").to_rgba8();
    assert_eq!(win_img.dimensions(), (120, 90));
    let center_px = win_img.get_pixel(60, 60).0;
    assert!(
        center_px[0] < 80 && center_px[3] == 255,
        "isolated window capture must exclude bright red overlay panel, got {center_px:?}"
    );
}

fn run_mock_recording_session(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target_and_dims: (&wgpu::Texture, (u32, u32)),
    region: (i32, i32, u32, u32),
    path_and_ticks: (&std::path::Path, usize),
) -> String {
    let (scene_host, state, panel_host) = hosts;
    let (out_tex, (out_w, out_h)) = target_and_dims;
    let (path, ticks) = path_and_ticks;
    let _ = state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Region {
                x: region.0,
                y: region.1,
                width: region.2,
                height: region.3,
            },
            fps: 60,
            audio: CaptureAudioMode::None,
            include_cursor: false,
            save_path: Some(path.to_string_lossy().into_owned()),
        })
        .expect("start recording");
    for _ in 0..ticks {
        state.process_wgpu_captures(
            scene_host,
            panel_host,
            Some((out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
            false,
        );
        thread::sleep(Duration::from_millis(18));
    }
    state
        .execute_capture_action(CaptureAction::RecordStop)
        .expect("stop recording")
}

fn assert_recording_header_and_frames(path: &std::path::Path, expected_prefix: &str) {
    let text = std::fs::read_to_string(path).expect("read mock recording");
    assert!(
        text.starts_with(expected_prefix),
        "unexpected recording header (expected {expected_prefix}): {text:?}"
    );
    let frames: u64 = text
        .trim()
        .rsplit_once("frames=")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(0);
    assert!(
        frames >= 1,
        "async wgpu recording must drain >= 1 frame, got {text:?}"
    );
}

fn verify_async_recording_sessions(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target_and_dims: (&wgpu::Texture, (u32, u32)),
    dir: &std::path::Path,
) {
    let (scene_host, state, panel_host) = hosts;
    let rec_path = dir.join("stage-b-rec.mp4");
    let stop_msg = run_mock_recording_session(
        (scene_host, state, panel_host),
        target_and_dims,
        (10, 10, 64, 48),
        (&rec_path, 8),
    );
    assert!(stop_msg.contains("Recording stopped"), "msg={stop_msg}");

    let rec_path_2 = dir.join("stage-b-rec-2.mp4");
    let _ = run_mock_recording_session(
        (scene_host, state, panel_host),
        target_and_dims,
        (0, 0, 80, 60),
        (&rec_path_2, 5),
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if rec_path.exists() && rec_path_2.exists() {
            break;
        }
        let _ = state.capture.poll_completions();
        thread::sleep(Duration::from_millis(10));
    }
    assert_recording_header_and_frames(&rec_path, "kylver-headless-recording 64x48 frames=");
    assert_recording_header_and_frames(&rec_path_2, "kylver-headless-recording 80x60 frames=");
}

fn bind_screencopy_and_request_region(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    sc_conn: &Connection,
    sc_queue_and_client: (&mut EventQueue<ScClient>, &mut ScClient),
) -> (ClientObjectId, StdArc<Mutex<ScFrameLog>>, c_wl_shm::WlShm) {
    let (sc_queue, sc_client) = sc_queue_and_client;
    let sc_qh = sc_queue.handle();
    let sc_reg = sc_conn.display().get_registry(&sc_qh, ());
    pump_wayland_client((display, state), (sc_conn, sc_queue, sc_client), 8);

    let (sc_name, sc_ver) = sc_client.sc_global.expect("screencopy manager global");
    let sc_output = sc_client.output.as_ref().expect("wl_output").clone();
    let sc_shm = sc_client.shm.as_ref().expect("wl_shm").clone();

    let backend = sc_conn.backend();
    let mgr_id = backend
        .send_request(
            Message {
                sender_id: sc_reg.id(),
                opcode: 0,
                args: [
                    Argument::Uint(sc_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstring"),
                    ))),
                    Argument::Uint(sc_ver),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(StdArc::new(NoopObjData)),
            Some((ServerScMgr::interface(), sc_ver)),
        )
        .expect("bind zwlr_screencopy_manager_v1");

    let frame_log = StdArc::new(Mutex::new(ScFrameLog::default()));
    let frame_id = backend
        .send_request(
            Message {
                sender_id: mgr_id,
                opcode: 1,
                args: [
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Int(0),
                    Argument::Object(sc_output.id()),
                    Argument::Int(20),
                    Argument::Int(20),
                    Argument::Int(64),
                    Argument::Int(48),
                ]
                .into_iter()
                .collect(),
            },
            Some(StdArc::new(ScFrameData(StdArc::clone(&frame_log)))),
            Some((ServerScFrame::interface(), sc_ver)),
        )
        .expect("capture_output_region");
    pump_wayland_client((display, state), (sc_conn, sc_queue, sc_client), 6);
    (frame_id, frame_log, sc_shm)
}

fn create_screencopy_shm_buffer(
    sc_shm: &c_wl_shm::WlShm,
    sc_qh: &QueueHandle<ScClient>,
    dims: (u32, u32, u32),
) -> (File, c_wl_shm_pool::WlShmPool, c_wl_buffer::WlBuffer) {
    let (sc_w, sc_h, sc_stride) = dims;
    let sc_bytes_len = (sc_stride * sc_h) as usize;
    let mut sc_file: File = tempfile::tempfile().expect("sc shm file");
    sc_file
        .write_all(&vec![0_u8; sc_bytes_len])
        .expect("zero sc shm");
    sc_file.flush().expect("flush sc shm");
    let sc_pool = sc_shm.create_pool(sc_file.as_fd(), sc_bytes_len as i32, sc_qh, ());
    let sc_buf = sc_pool.create_buffer(
        0,
        sc_w as i32,
        sc_h as i32,
        sc_stride as i32,
        c_wl_shm::Format::Argb8888,
        sc_qh,
        (),
    );
    (sc_file, sc_pool, sc_buf)
}

fn assert_screencopy_shm_ready(
    frame_log: &Arc<Mutex<ScFrameLog>>,
    sc_file: &mut std::fs::File,
    dims: (u32, u32, u32),
) {
    let (sc_w, sc_h, sc_stride) = dims;
    let final_log = frame_log.lock().expect("lock final");
    assert!(
        final_log.ready && !final_log.failed,
        "zwlr_screencopy_v1 must deliver Ready event via process_wgpu_captures"
    );
    sc_file.seek(SeekFrom::Start(0)).expect("seek sc shm");
    let mut out_bytes = vec![0_u8; (sc_stride * sc_h) as usize];
    sc_file.read_exact(&mut out_bytes).expect("read sc shm");
    let mid_idx = ((24 * sc_w + 32) * 4) as usize;
    assert!(
        out_bytes[mid_idx + 2] > 200 && out_bytes[mid_idx + 3] == 255,
        "screencopy shm pixel must contain bright red overlay in BGRA8, got {:?}",
        &out_bytes[mid_idx..mid_idx + 4]
    );
}

fn verify_zwlr_screencopy_wire_capture(
    display: &mut Display<KylverState>,
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target_and_dims: (&wgpu::Texture, (u32, u32)),
) {
    let (scene_host, state, panel_host) = hosts;
    let (out_tex, (out_w, out_h)) = target_and_dims;
    let (sc_server_sock, sc_client_sock) = UnixStream::pair().expect("sc pair");
    let _sc_srv = display
        .handle()
        .insert_client(sc_server_sock, Arc::new(ClientState::default()))
        .expect("insert sc client");
    let sc_conn = Connection::from_socket(sc_client_sock).expect("sc conn");
    let mut sc_queue = sc_conn.new_event_queue::<ScClient>();
    let sc_qh = sc_queue.handle();
    let mut sc_client = ScClient::default();

    let (frame_id, frame_log, sc_shm) = bind_screencopy_and_request_region(
        display,
        state,
        &sc_conn,
        (&mut sc_queue, &mut sc_client),
    );
    let dims = frame_log
        .lock()
        .expect("lock")
        .buffer_dims
        .expect("screencopy Buffer event must advertise dimensions");
    assert_eq!(dims, (64, 48, 64 * 4));

    let (mut sc_file, _sc_pool, sc_buf) = create_screencopy_shm_buffer(&sc_shm, &sc_qh, dims);
    let _ = sc_conn
        .backend()
        .send_request(
            Message {
                sender_id: frame_id,
                opcode: 0,
                args: [Argument::Object(sc_buf.id())].into_iter().collect(),
            },
            None,
            None,
        )
        .expect("send screencopy copy");
    sc_conn.flush().expect("sc flush copy");
    display.dispatch_clients(state).expect("srv dispatch copy");

    state.process_wgpu_captures(
        scene_host,
        panel_host,
        Some((out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
        false,
    );
    pump_wayland_client(
        (display, state),
        (&sc_conn, &mut sc_queue, &mut sc_client),
        6,
    );
    assert_screencopy_shm_ready(&frame_log, &mut sc_file, dims);
}

fn setup_wgpu_capture_suite_state(
    dims: (u32, u32),
) -> (Display<KylverState>, KylverState, WindowId) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-wgpu-capture-suite".to_owned(),
        Size::new(dims.0 as i32, dims.1 as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(20.0, 20.0, 120.0, 90.0),
    });
    settle_springs(&mut state, 180);
    (display, state, win_id)
}

fn mount_wgpu_capture_cover_panel(
    server: (&mut Display<KylverState>, &mut KylverState),
    shell: (&Connection, &QueueHandle<MockShellClient>, &MockShellClient),
) -> MountedMockPanel {
    mount_mock_shell_panel(
        server,
        shell,
        MockPanelSpec {
            panel_key: "red-overlay",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (10, 10, 160, 110),
            bg: Color {
                r: 0.95,
                g: 0.05,
                b: 0.05,
                a: 1.0,
            },
            label: "COVER",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
        },
    )
}

#[test]
fn stage_b_wgpu_captures_cover_async_recording_screencopy_and_window_isolation() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (240_u32, 160_u32);
    let (mut display, mut state, win_id) = setup_wgpu_capture_suite_state((out_w, out_h));
    let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
    let shell_qh = shell_queue.handle();
    let _cover_panel = mount_wgpu_capture_cover_panel(
        (&mut display, &mut state),
        (&shell_conn, &shell_qh, &shell_client),
    );
    let _faulty = mount_faulty_unattached_panel(
        (&mut display, &mut state),
        (&shell_conn, &shell_qh, &shell_client),
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let (out_tex, out_view) = create_offscreen_target(panel_host.context(), out_w, out_h, usage);

    let report = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            StageBRenderOptions::display(),
        )
        .expect("faulty panel must not abort desktop frame");
    assert_eq!(report.dirty_panels_encoded, 1);
    assert_eq!(
        scene_host.evaluate_output_scanout(
            &state,
            &default_test_scanout_caps((out_w * 2, out_h * 2), 2.0)
        ),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            )
        }
    );

    let dir = tempfile::tempdir().expect("tempdir");
    verify_isolated_window_screenshot(
        (&mut scene_host, &mut state, &mut panel_host),
        (&out_tex, (out_w, out_h)),
        win_id,
        dir.path(),
    );
    verify_async_recording_sessions(
        (&mut scene_host, &mut state, &mut panel_host),
        (&out_tex, (out_w, out_h)),
        dir.path(),
    );
    verify_zwlr_screencopy_wire_capture(
        &mut display,
        (&mut scene_host, &mut state, &mut panel_host),
        (&out_tex, (out_w, out_h)),
    );
}

#[test]
fn async_shm_capture_reuses_rendered_output_with_cursor_overlay_and_skips_off_output_cursor() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (160_u32, 120_u32);
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-cursor-overlay-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let out1_id = state.core.focused_output();
    let _out2_id = state.add_output(kylver_protocol::ipc::OutputSummary {
        name: "DP-2".to_owned(),
        width: out_w,
        height: out_h,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 500,
        y: 0,
        enabled: true,
        ..kylver_protocol::ipc::OutputSummary::default()
    });

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    // Solid blue Bgra8Unorm texture pretending to be a rendered hw-cursor-only scanout slot.
    let src_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("test-hw-cursor-scanout"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
    let mut bg = vec![0_u8; (out_w * out_h * 4) as usize];
    for px in bg.as_chunks_mut::<4>().0 {
        *px = [200, 40, 20, 255]; // BGRA: B=200, G=40, R=20
    }
    panel_host.context().queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &src_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &bg,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(out_w * 4),
            rows_per_image: Some(out_h),
        },
        wgpu::Extent3d {
            width: out_w,
            height: out_h,
            depth_or_array_layers: 1,
        },
    );

    let poll_first_px =
        |host: &mut StageBSceneHost, panels: &MemfdPanelHost, (px, py): (u32, u32)| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(rgb) = host
                    .poll_shm_capture_ready(panels, |frame| {
                        let row = frame.padded_bytes_per_row as usize;
                        let off = (py as usize) * row + (px as usize) * 4;
                        [frame.data[off], frame.data[off + 1], frame.data[off + 2]]
                    })
                    .expect("poll_shm_capture_ready")
                {
                    return rgb;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out polling async shm capture"
                );
                thread::sleep(Duration::from_millis(2));
            }
        };

    // 1. Pointer on output 1 at (30, 30): cursor overlay MUST draw the arrow hotspot pixel on top
    //    of the reused blue BGRA texture (zero full-scene re-render).
    state.pointer_location = (30.0, 30.0).into();
    let req_on = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&src_tex, wgpu::TextureFormat::Bgra8Unorm, (out_w, out_h))),
        rendered_output_id: Some(out1_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out1_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: StageBRenderOptions {
                include_cursor: true,
                exclude_capture_ui: true,
                only_window: None,
                target_source_key: None,
            },
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_on)
            .expect("enqueue on")
            .is_some()
    );
    let at_cursor = poll_first_px(&mut scene_host, &panel_host, (30, 30));
    assert_ne!(
        at_cursor,
        [200, 40, 20],
        "cursor overlay must paint pointer arrow over reused scanout texture"
    );

    // 2. Pointer moved to DP-2 (x=550, y=30): DirectReuse skips cursor overlay completely and
    //    preserves the exact blue BGRA background pixel at (30, 30).
    state.pointer_location = (550.0, 30.0).into();
    let req_off = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&src_tex, wgpu::TextureFormat::Bgra8Unorm, (out_w, out_h))),
        rendered_output_id: Some(out1_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out1_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: StageBRenderOptions {
                include_cursor: true,
                exclude_capture_ui: true,
                only_window: None,
                target_source_key: None,
            },
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_off)
            .expect("enqueue off")
            .is_some()
    );
    let off_output = poll_first_px(&mut scene_host, &panel_host, (30, 30));
    assert_eq!(off_output, [200, 40, 20]);
}

fn poll_shm_capture_pixel(
    host: &mut StageBSceneHost,
    panels: &MemfdPanelHost,
    (px, py): (u32, u32),
) -> [u8; 3] {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(rgb) = host
            .poll_shm_capture_ready(panels, |frame| {
                let row = frame.padded_bytes_per_row as usize;
                let off = (py as usize) * row + (px as usize) * 4;
                [frame.data[off], frame.data[off + 1], frame.data[off + 2]]
            })
            .expect("poll_shm_capture_ready")
        {
            return rgb;
        }
        assert!(
            Instant::now() < deadline,
            "timed out polling async shm capture"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn create_solid_texture(
    ctx: &VulkanHostContext,
    dims: (u32, u32),
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    bytes: &[u8],
    bytes_per_row: u32,
) -> wgpu::Texture {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("test-cursor-overlay-src"),
        size: wgpu::Extent3d {
            width: dims.0,
            height: dims.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    });
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: Some(dims.1),
        },
        wgpu::Extent3d {
            width: dims.0,
            height: dims.1,
            depth_or_array_layers: 1,
        },
    );
    tex
}

#[test]
fn cursor_overlay_reuse_checks_texture_binding_for_srgb_and_handles_cropped_hidpi_and_hdr() {
    use super::super::targets::{CaptureReuseQuery, can_reuse_rendered_output_with_cursor_overlay};

    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (200_u32, 160_u32);
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-cursor-overlay-ext-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let out_id = state.core.focused_output();
    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    let opts = StageBRenderOptions {
        include_cursor: true,
        exclude_capture_ui: true,
        only_window: None,
        target_source_key: None,
    };

    let rgba8_bg: Vec<u8> = [20_u8, 40, 200, 255].repeat((out_w * out_h) as usize);
    let srgb_no_bind = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        &rgba8_bg,
        out_w * 4,
    );
    assert!(!can_reuse_rendered_output_with_cursor_overlay(
        &CaptureReuseQuery {
            state: &state,
            rendered_output: Some((
                &srgb_no_bind,
                wgpu::TextureFormat::Bgra8UnormSrgb,
                (out_w, out_h),
            )),
            output_size: (out_w, out_h),
            options: opts,
            rendered_has_cursor: false,
        }
    ));

    let srgb_with_bind = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
        &rgba8_bg,
        out_w * 4,
    );
    assert!(can_reuse_rendered_output_with_cursor_overlay(
        &CaptureReuseQuery {
            state: &state,
            rendered_output: Some((
                &srgb_with_bind,
                wgpu::TextureFormat::Bgra8UnormSrgb,
                (out_w, out_h),
            )),
            output_size: (out_w, out_h),
            options: opts,
            rendered_has_cursor: false,
        }
    ));

    let hidpi_bg: Vec<u8> = [200_u8, 40, 20, 255].repeat((out_w * out_h) as usize);
    let bgra_tex = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        &hidpi_bg,
        out_w * 4,
    );
    state.pointer_location = (30.0, 30.0).into();
    let hidpi_spec = OutputRenderTargetSpec {
        output_id: out_id,
        logical_rect: Rect::new(0.0, 0.0, (out_w / 2) as f32, (out_h / 2) as f32),
        physical_size: (out_w, out_h),
        scale: 2.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    };
    let req_crop = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&bgra_tex, wgpu::TextureFormat::Bgra8Unorm, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: hidpi_spec,
            crop: kylver_gpu::CaptureCropRect {
                x: 40,
                y: 40,
                width: 80,
                height: 60,
            },
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_crop)
            .expect("enqueue cropped hidpi")
            .is_some()
    );
    let cropped_px = poll_shm_capture_pixel(&mut scene_host, &panel_host, (20, 20));
    assert_ne!(
        cropped_px,
        [200, 40, 20],
        "cropped HiDPI cursor overlay must draw cursor at physical (60,60) -> crop (20,20)"
    );

    let f16_px: [u8; 8] = [0x00, 0x20, 0x00, 0x30, 0x00, 0x38, 0x00, 0x3C];
    let hdr_bg: Vec<u8> = f16_px.repeat((out_w * out_h) as usize);
    let hdr_tex = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Rgba16Float,
        wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
        &hdr_bg,
        out_w * 8,
    );
    let req_hdr = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&hdr_tex, wgpu::TextureFormat::Rgba16Float, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_hdr)
            .expect("enqueue hdr")
            .is_some()
    );
    let hdr_bg_px = poll_shm_capture_pixel(&mut scene_host, &panel_host, (5, 5));
    let req_hdr_2 = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&hdr_tex, wgpu::TextureFormat::Rgba16Float, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_hdr_2)
            .expect("enqueue hdr 2")
            .is_some()
    );
    let hdr_cursor_px = poll_shm_capture_pixel(&mut scene_host, &panel_host, (30, 30));
    assert_ne!(
        hdr_cursor_px, hdr_bg_px,
        "HDR Rgba16Float cursor overlay must draw cursor onto tone-mapped SDR readback"
    );
}

fn connect_cursor_test_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (
    smithay::reexports::wayland_server::Client,
    Connection,
    EventQueue<BasicXdgShmClient>,
    BasicXdgShmClient,
) {
    let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
    let server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut queue = conn.new_event_queue::<BasicXdgShmClient>();
    let qh = queue.handle();
    let mut client = BasicXdgShmClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 4);
    (server_client, conn, queue, client)
}

fn server_wl_surface(
    display: &Display<KylverState>,
    server_client: &smithay::reexports::wayland_server::Client,
    client_surf: &WlSurface,
) -> smithay::reexports::wayland_server::protocol::wl_surface::WlSurface {
    server_client
        .object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
            &display.handle(),
            client_surf.id().protocol_id(),
        )
        .expect("server WlSurface")
}

fn make_cursor_shm_buffer(
    shm: &ClientWlShm,
    qh: &QueueHandle<BasicXdgShmClient>,
    size: (i32, i32),
    bgra: [u8; 4],
) -> (ClientWlShmPool, ClientWlBuffer) {
    let (w, h) = size;
    let bytes: Vec<u8> = bgra.repeat((w * h) as usize);
    let mut file: File = tempfile::tempfile().expect("cursor shm file");
    file.write_all(&bytes).expect("write cursor shm");
    file.flush().expect("flush cursor shm");
    let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, qh, ());
    let buf = pool.create_buffer(
        0,
        w,
        h,
        w * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        qh,
        (),
    );
    (pool, buf)
}

fn poll_shm_capture_frame(host: &mut StageBSceneHost, panels: &MemfdPanelHost) -> (Vec<u8>, u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(res) = host
            .poll_shm_capture_ready(panels, |frame| {
                (frame.data.to_vec(), frame.padded_bytes_per_row)
            })
            .expect("poll_shm_capture_ready")
        {
            return res;
        }
        assert!(
            Instant::now() < deadline,
            "timed out polling async shm capture"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn frame_pixel_rgb(frame: &(Vec<u8>, u32), (px, py): (u32, u32)) -> [u8; 3] {
    let (data, row) = frame;
    let off = (py as usize) * (*row as usize) + (px as usize) * 4;
    [data[off], data[off + 1], data[off + 2]]
}

fn assert_rgb_close(actual: [u8; 3], expected: [u8; 3], tol: u8, label: &str) {
    assert!(
        actual[0].abs_diff(expected[0]) <= tol
            && actual[1].abs_diff(expected[1]) <= tol
            && actual[2].abs_diff(expected[2]) <= tol,
        "{label}: actual={actual:?}, expected={expected:?} (tol={tol})"
    );
}

#[test]
fn overlay_surface_cursor_shm_hotspot_sdr_and_hdr() {
    use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};

    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (160_u32, 120_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-surface-cursor-overlay-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let out_id = state.core.focused_output();

    let (server_client, conn, mut queue, mut client) =
        connect_cursor_test_client(&mut display, &mut state);
    let qh = queue.handle();
    let cursor_wl = client
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(&qh, ());
    // Mid-tone color chosen so linear BT.2020 nit scaling on HDR (> 203/80 = 2.53x) clamps R to 255
    // if the overlay pass fails to bypass the HDR scene pipeline.
    let cursor_bgra = [60_u8, 120, 200, 255];
    let (_pool, buf) = make_cursor_shm_buffer(
        client.shm.as_ref().expect("shm"),
        &qh,
        (12, 12),
        cursor_bgra,
    );
    cursor_wl.attach(Some(&buf), 0, 0);
    cursor_wl.damage_buffer(0, 0, 12, 12);
    cursor_wl.commit();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    let cursor_srv = server_wl_surface(&display, &server_client, &cursor_wl);
    with_states(&cursor_srv, |states| {
        states.data_map.insert_if_missing(|| {
            Mutex::new(smithay::input::pointer::CursorImageAttributes::default())
        });
        let data = states
            .data_map
            .get::<CursorImageSurfaceData>()
            .expect("CursorImageSurfaceData");
        data.lock().expect("lock hotspot").hotspot = (4, 5).into();
    });
    state.cursor_status = CursorImageStatus::Surface(cursor_srv);
    state.pointer_location = (40.0, 40.0).into();

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let opts = StageBRenderOptions {
        include_cursor: true,
        exclude_capture_ui: true,
        only_window: None,
        target_source_key: None,
    };

    let sdr_bg = [20_u8, 40, 200, 255].repeat((out_w * out_h) as usize);
    let sdr_tex = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        &sdr_bg,
        out_w * 4,
    );
    let sdr_req = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&sdr_tex, wgpu::TextureFormat::Bgra8Unorm, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(sdr_req)
            .expect("enqueue sdr surface cursor")
            .is_some()
    );
    let sdr_frame = poll_shm_capture_frame(&mut scene_host, &panel_host);
    // Hotspot (4, 5) at pointer (40, 40) places the 12x12 cursor at [36..48, 35..47].
    assert_rgb_close(
        frame_pixel_rgb(&sdr_frame, (36, 35)),
        [60, 120, 200],
        3,
        "SDR surface cursor top-left",
    );
    assert_rgb_close(
        frame_pixel_rgb(&sdr_frame, (47, 46)),
        [60, 120, 200],
        3,
        "SDR surface cursor bottom-right",
    );
    assert_eq!(frame_pixel_rgb(&sdr_frame, (35, 35)), [20, 40, 200]);
    assert_eq!(frame_pixel_rgb(&sdr_frame, (48, 35)), [20, 40, 200]);

    state
        .outputs
        .get_mut(out_id)
        .expect("output")
        .info
        .hdr_enabled = true;
    let f16_px: [u8; 8] = [0x00, 0x20, 0x00, 0x30, 0x00, 0x38, 0x00, 0x3C];
    let hdr_bg = f16_px.repeat((out_w * out_h) as usize);
    let hdr_tex = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Rgba16Float,
        wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
        &hdr_bg,
        out_w * 8,
    );
    let hdr_req = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&hdr_tex, wgpu::TextureFormat::Rgba16Float, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(hdr_req)
            .expect("enqueue hdr surface cursor")
            .is_some()
    );
    let hdr_frame = poll_shm_capture_frame(&mut scene_host, &panel_host);
    let hdr_bg_px = frame_pixel_rgb(&hdr_frame, (5, 5));
    // Rgba16Float captures blit into Rgba8Unorm, so cursor color is [R, G, B] = [200, 120, 60].
    assert_rgb_close(
        frame_pixel_rgb(&hdr_frame, (36, 35)),
        [200, 120, 60],
        3,
        "HDR surface cursor top-left",
    );
    assert_rgb_close(
        frame_pixel_rgb(&hdr_frame, (47, 46)),
        [200, 120, 60],
        3,
        "HDR surface cursor bottom-right",
    );
    assert_eq!(frame_pixel_rgb(&hdr_frame, (35, 35)), hdr_bg_px);
    assert_eq!(frame_pixel_rgb(&hdr_frame, (48, 35)), hdr_bg_px);
}

#[test]
fn overlay_surface_cursor_empty_and_unmapped_root_fall_back_to_software_cursor() {
    use smithay::input::pointer::CursorImageStatus;

    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (160_u32, 120_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-surface-cursor-fallback-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let out_id = state.core.focused_output();

    let (server_client, conn, mut queue, mut client) =
        connect_cursor_test_client(&mut display, &mut state);
    let qh = queue.handle();
    let comp = client.compositor.as_ref().expect("comp");
    let empty_wl = comp.create_surface(&qh, ());
    let root_wl = comp.create_surface(&qh, ());
    let sub_wl = comp.create_surface(&qh, ());
    let sub = client
        .subcompositor
        .as_ref()
        .expect("subcomp")
        .get_subsurface(&sub_wl, &root_wl, &qh, ());
    sub.set_desync();
    let (_pool, buf) = make_cursor_shm_buffer(
        client.shm.as_ref().expect("shm"),
        &qh,
        (12, 12),
        [10, 220, 10, 255],
    );
    sub_wl.attach(Some(&buf), 0, 0);
    sub_wl.damage_buffer(0, 0, 12, 12);
    sub_wl.commit();
    // Commit root with no buffer so RendererSurfaceState exists with view() == None while the child
    // subsurface still carries a committed SHM buffer.
    root_wl.commit();
    pump_wayland_client(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    let empty_srv = server_wl_surface(&display, &server_client, &empty_wl);
    let root_srv = server_wl_surface(&display, &server_client, &root_wl);
    smithay::backend::renderer::utils::on_commit_buffer_handler::<KylverState>(&root_srv);

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let bg_px = [200_u8, 40, 20];
    let bg_bytes = [200_u8, 40, 20, 255].repeat((out_w * out_h) as usize);
    let src_tex = create_solid_texture(
        panel_host.context(),
        (out_w, out_h),
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        &bg_bytes,
        out_w * 4,
    );
    let opts = StageBRenderOptions {
        include_cursor: true,
        exclude_capture_ui: true,
        only_window: None,
        target_source_key: None,
    };
    state.pointer_location = (40.0, 40.0).into();

    state.cursor_status = CursorImageStatus::Surface(empty_srv);
    let req_empty = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&src_tex, wgpu::TextureFormat::Bgra8Unorm, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_empty)
            .expect("enqueue empty surface cursor")
            .is_some()
    );
    let empty_frame = poll_shm_capture_frame(&mut scene_host, &panel_host);
    assert_ne!(
        frame_pixel_rgb(&empty_frame, (40, 40)),
        bg_px,
        "empty surface cursor must fall back to software cursor overlay"
    );

    let synced =
        scene_host.sync_surface_roots(panel_host.context(), &mut state, std::iter::once(&root_srv));
    assert!(
        !synced.surfaces.is_empty(),
        "child subsurface must keep synced.surfaces non-empty"
    );
    assert!(
        super::super::quads::collect_surface_tree_back_to_front(&root_srv, (0, 0))
            .iter()
            .all(|(s, _)| synced.get(s).is_none()),
        "unmapped root with committed child subsurface must yield 0 scene items"
    );
    state.cursor_status = CursorImageStatus::Surface(root_srv);
    let req_unmapped = CaptureRequest {
        state: &mut state,
        panel_host: &mut panel_host,
        rendered_output: Some((&src_tex, wgpu::TextureFormat::Bgra8Unorm, (out_w, out_h))),
        rendered_output_id: Some(out_id),
        rendered_has_cursor: false,
        target: SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(out_id, (out_w, out_h)),
            crop: kylver_gpu::CaptureCropRect::full(out_w, out_h),
            options: opts,
        },
    };
    assert!(
        scene_host
            .start_shm_capture_async(req_unmapped)
            .expect("enqueue unmapped-root surface cursor")
            .is_some()
    );
    let unmapped_frame = poll_shm_capture_frame(&mut scene_host, &panel_host);
    assert_ne!(
        frame_pixel_rgb(&unmapped_frame, (40, 40)),
        bg_px,
        "unmapped root cursor with non-empty synced.surfaces must fall back to software cursor"
    );
}
