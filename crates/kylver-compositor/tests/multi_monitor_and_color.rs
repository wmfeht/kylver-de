// SPDX-License-Identifier: MIT

//! End-to-end multi-monitor, fractional scaling, output management, gamma control, Night Light
//! arbitration, and Stage B `llvmpipe` pixel verification integration suite (WP-03-8).
//!
//! Core multi-monitor & color verification scenarios:
//! 1. **Multi-Output Lifecycle & Hotplug:** `DP-1` (`2560x1440 @ 1.25x`) + hotplugged `HDMI-A-1`
//!    (`1920x1080 @ 1.0x` at `x=2048`), independent active workspaces, per-output shell panels,
//!    unplug window migration, `kylver_shell_panel_v1::closed`, and `wl_output` global withdrawal.
//! 2. **Cross-Output Pointer, Drag & Fractional Scale:** Dragging a real Wayland floating window
//!    across the shared `x=2048` boundary from `DP-1` onto `HDMI-A-1`, asserting `wl_surface::leave`,
//!    `wl_surface::enter`, and `wp_fractional_scale_v1::preferred_scale` (`150 -> 120`).
//! 3. **`zwlr_output_management_v1` Transaction & Persistence:** Real Wayland client driving
//!    `test` + `apply` to rotate `HDMI-A-1` to `90°` and set scale `1.5x`, verifying `monitors.toml`
//!    persistence and live `ControlRequest::Monitor { List }` IPC response parity.
//! 4. **`zwlr_gamma_control_v1` & Night Light Arbitration:** Enabling `3400K` Night Light, binding
//!    `zwlr_gamma_control_v1` on `DP-1` with a valid `memfd` LUT, asserting `DP-1` yields while
//!    `HDMI-A-1` remains warm, and verifying automatic Night Light resumption upon control destroy.
//! 5. **Stage B `llvmpipe` Pixel Verification:** Rendering a `90°`-rotated `1.5x`-scaled
//!    multi-window scene with frosted-glass panel blur and `3400K` shader CTM fallback offscreen,
//!    verifying exact rotated physical coordinates, blur blending, and warm RGB channel attenuation.
//!
//! Regression cases cover mirrored and retired globals, scroll overflow, and XWayland geometry.

mod common;

use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    backend::{
        nested::BTN_LEFT,
        scene::{OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost},
    },
    ctm::ColorTransformMatrix,
    ipc::IpcServer,
    monitors::MonitorConfigStore,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, OutputId, Rect, Size, WindowId};
use kylver_gpu::{MemfdPanelHost, OutputTransform, VulkanHostContext, readback_texture_rgba};
use kylver_protocol::{
    ipc::{
        ControlRequest, ControlResponse, MonitorCommand, NightLightCommand, OutputModeSummary,
        OutputSummary, send_request,
    },
    shm_ring::{PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{Edge, KylverShellManagerV1, PanelLayer, PanelRole},
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    backend::input::ButtonState,
    reexports::{
        wayland_protocols_wlr::{
            gamma_control::v1::server::{
                zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1 as ServerGammaMgr,
                zwlr_gamma_control_v1::ZwlrGammaControlV1 as ServerGammaCtrl,
            },
            output_management::v1::server::{
                zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1 as ServerCfgHead,
                zwlr_output_configuration_v1::ZwlrOutputConfigurationV1 as ServerCfg,
                zwlr_output_head_v1::ZwlrOutputHeadV1 as ServerHead,
                zwlr_output_manager_v1::ZwlrOutputManagerV1 as ServerMgr,
                zwlr_output_mode_v1::ZwlrOutputModeV1 as ServerMode,
            },
        },
        wayland_server::{Display, Resource},
    },
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::{
    wp::fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    xdg::{
        shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::XdgToplevel,
            xdg_wm_base::{self, XdgWmBase},
        },
        xdg_output::zv1::client::{
            zxdg_output_manager_v1::ZxdgOutputManagerV1,
            zxdg_output_v1::{self, ZxdgOutputV1},
        },
    },
};

#[path = "multi_monitor_and_color/app.rs"]
mod app;
#[path = "multi_monitor_and_color/gamma.rs"]
mod gamma;
#[path = "multi_monitor_and_color/management.rs"]
mod management;
#[path = "multi_monitor_and_color/mirror.rs"]
mod mirror;
#[path = "multi_monitor_and_color/pixels.rs"]
mod pixels;
#[path = "multi_monitor_and_color/retired.rs"]
mod retired;
#[path = "multi_monitor_and_color/scroll.rs"]
mod scroll;
#[path = "multi_monitor_and_color/shell.rs"]
mod shell;
#[path = "multi_monitor_and_color/wayland.rs"]
mod wayland;
#[path = "multi_monitor_and_color/xwayland.rs"]
mod xwayland;

use app::FractionalAppClient;
use management::ipc_list_monitors;
use shell::MultiOutputShellClient;
use wayland::Session;

// The Wayland trait fixes the callback signature for every interface. The test
// clients only need the event, its tag and the source (proxy and queue).
struct TestDispatch;

trait HandleEvent<I: Proxy, Data = ()>: Sized {
    fn handle(&mut self, event: I::Event, data: &Data, source: (&I, &QueueHandle<Self>));
}

impl<I: Proxy, Data, C> Dispatch<I, Data, C> for TestDispatch
where
    C: Dispatch<I, Data> + HandleEvent<I, Data>,
{
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        data: &Data,
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(event, data, (proxy, qh));
    }
}

impl<C> HandleEvent<XdgWmBase> for C {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        _: &(),
        (wm, _): (&XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

const fn output_mode(width: u32, height: u32, refresh_mhz: u32) -> OutputModeSummary {
    OutputModeSummary {
        width,
        height,
        refresh_mhz,
    }
}

const FULL_HD: OutputModeSummary = output_mode(1920, 1080, 60_000);

struct Monitor {
    name: &'static str,
    model: &'static str,
    serial: &'static str,
    size_mm: (u32, u32),
    modes: [OutputModeSummary; 2],
}

impl Monitor {
    fn summary(self) -> OutputSummary {
        OutputSummary {
            name: self.name.to_owned(),
            model: self.model.to_owned(),
            serial: self.serial.to_owned(),
            description: format!("Kylver {} ({})", self.model, self.name),
            width: self.modes[0].width,
            height: self.modes[0].height,
            refresh_mhz: self.modes[0].refresh_mhz,
            available_modes: self.modes.into(),
            make: "Kylver".to_owned(),
            physical_width_mm: self.size_mm.0,
            physical_height_mm: self.size_mm.1,
            enabled: true,
            ..OutputSummary::default()
        }
    }
}

const DP1: Monitor = Monitor {
    name: "DP-1",
    model: "Studio-27",
    serial: "DP1-0001",
    size_mm: (600, 340),
    modes: [output_mode(2560, 1440, 144_000), FULL_HD],
};

const HDMI1: Monitor = Monitor {
    name: "HDMI-A-1",
    model: "Side-24",
    serial: "HDMI1-0002",
    size_mm: (530, 300),
    modes: [FULL_HD, output_mode(1280, 720, 60_000)],
};

fn dp1_summary() -> OutputSummary {
    OutputSummary {
        scale_120: 150,
        focused: true,
        active_workspace: 1,
        ..DP1.summary()
    }
}

fn hdmi1_summary() -> OutputSummary {
    OutputSummary {
        x: 2048,
        scale_120: 120,
        active_workspace: 2,
        ..HDMI1.summary()
    }
}

fn compositor_state(
    display: &Display<KylverState>,
    socket_name: String,
    initial_size: Size,
    track_renderer_buffers: bool,
) -> (KylverState, Option<TempDir>) {
    common::TestConfig::new()
        .with_renderer_buffers(track_renderer_buffers)
        .new_state(display.handle(), socket_name, initial_size)
        .expect("init KylverState")
}

fn create_headless_compositor(
    initial_size: Size,
    name_tag: &str,
) -> (Display<KylverState>, KylverState, Option<TempDir>) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let (mut state, _tmp) = compositor_state(
        &display,
        format!("kylver-multi-monitor-{name_tag}"),
        initial_size,
        true,
    );
    state.monitor_store = MonitorConfigStore::in_memory();
    state.night_light = kylver_compositor::night_light::NightLightManager::in_memory();
    (display, state, _tmp)
}

fn settle_layout(state: &mut KylverState) {
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

fn float_window(state: &mut KylverState, id: WindowId, rect: Rect) {
    state.dispatch(Action::ToggleFloating { id });
    state.dispatch(Action::SetFloatingRect { id, rect });
}

fn create_solid_shm_buffer<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    (width, height): (i32, i32),
    bgra: [u8; 4],
) -> (WlShmPool, WlBuffer, File)
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
    let stride = width * 4;
    let byte_len = usize::try_from(stride * height).expect("positive shm size");
    let mut pixels = vec![0_u8; byte_len];
    for chunk in pixels.as_chunks_mut::<4>().0 {
        *chunk = bgra;
    }
    let fd = memfd_create("kylver-test-shm", MemfdFlags::CLOEXEC).expect("memfd_create");
    let mut file = File::from(fd);
    file.write_all(&pixels).expect("write shm pixels");
    let pool = shm.create_pool(file.as_fd(), stride * height, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    (pool, buffer, file)
}

#[test]
fn multi_output_lifecycle_hotplug_workspace_isolation_and_unplug_migration() {
    let (mut display, mut state, _tmp) = create_headless_compositor(Size::new(2560, 1440), "test1");
    state.configure_primary_output(dp1_summary());
    let dp1_id = state.primary_output().expect("DP-1 primary output").id;

    // Connect a trusted `kylver-shell` client.
    let (server_sock, client_sock) = UnixStream::pair().expect("shell socketpair");
    let _shell_client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    let mut shell = Session::<MultiOutputShellClient>::new(
        Connection::from_socket(client_sock).expect("shell Wayland connection"),
    );

    shell.pump(&mut display, &mut state, 4);
    assert!(shell.data.manager.is_some());
    let (_, dp1) = shell
        .data
        .output("DP-1")
        .expect("shell client must discover DP-1 wl_output");
    let _dp1_bar = shell.mount_bar(&dp1, "bar:DP-1");
    shell.pump(&mut display, &mut state, 3);

    let hdmi_id = state.add_output(hdmi1_summary());
    shell.pump(&mut display, &mut state, 4);
    let (global, hdmi) = shell
        .data
        .output("HDMI-A-1")
        .expect("shell client must discover hotplugged HDMI-A-1 wl_output");
    let _hdmi_bar = shell.mount_bar(&hdmi, "bar:HDMI-A-1");
    shell.pump(&mut display, &mut state, 3);

    let win_dp1 = shell::open_window(&mut state, dp1_id, 1);
    let win_hdmi = shell::open_window(&mut state, hdmi_id, 2);
    shell::assert_workspaces(&state, dp1_id, hdmi_id);
    shell::assert_output_snapshot(&state);

    let removed = state.remove_output(hdmi_id);
    assert!(removed.is_some());
    shell.pump(&mut display, &mut state, 4);
    shell::assert_windows_migrated(&state, dp1_id, win_dp1, win_hdmi);
    shell.data.assert_hdmi_withdrawn(global);
}

#[test]
fn cross_output_pointer_drag_and_fractional_scale_update() {
    let (mut display, mut state, _tmp) = create_headless_compositor(Size::new(2560, 1440), "test2");
    state.configure_primary_output(dp1_summary());
    let dp1_id = state.primary_output().expect("DP-1").id;
    let hdmi_id = state.add_output(hdmi1_summary());

    // Keep DP-1 focused while creating the client toplevel so it maps on DP-1 (1.25x = 150).
    state.dispatch(Action::FocusOutput { id: dp1_id });

    let (server_sock, client_sock) = UnixStream::pair().expect("app socketpair");
    let _client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert app client");
    let mut app = Session::<FractionalAppClient>::new(
        Connection::from_socket(client_sock).expect("app Wayland connection"),
    );

    app.pump(&mut display, &mut state, 4);
    let qh = app.qh.clone();
    let compositor = app.data.compositor.as_ref().expect("wl_compositor").clone();
    let shm = app.data.shm.as_ref().expect("wl_shm").clone();
    let wm_base = app.data.wm_base.as_ref().expect("xdg_wm_base").clone();
    let frac_mgr = app
        .data
        .fractional_mgr
        .as_ref()
        .expect("wp_fractional_scale_manager_v1")
        .clone();

    let surface = compositor.create_surface(&qh, ());
    let _frac_scale = frac_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();

    app.pump(&mut display, &mut state, 4);
    assert!(
        !app.data.configured_serials.is_empty(),
        "xdg_surface must receive initial configure"
    );
    let (_pool, buffer, _backing) =
        create_solid_shm_buffer(&shm, &qh, (400, 300), [220, 140, 80, 255]);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 400, 300);
    surface.commit();

    app.pump(&mut display, &mut state, 4);
    let win_id = *state
        .windows
        .keys()
        .next()
        .expect("mapped Wayland toplevel window");

    float_window(&mut state, win_id, Rect::new(400.0, 200.0, 400.0, 300.0));
    settle_layout(&mut state);
    state.sync_all_window_output_memberships();
    app.pump(&mut display, &mut state, 4);
    app.data.assert_on_dp1();

    app::drag_to_hdmi(&mut state);
    settle_layout(&mut state);
    state.sync_all_window_output_memberships();
    app.pump(&mut display, &mut state, 4);
    app::assert_pointer_on_hdmi(&state, hdmi_id);
    app.data.assert_crossed_to_hdmi();
}

#[test]
fn wlr_output_management_transaction_and_monitors_toml_persistence() {
    use management::*;
    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let ipc_socket_path = tmp.path().join("kylver-test3.sock");

    let (mut display, mut state, _tmp) = create_headless_compositor(Size::new(2560, 1440), "test3");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);
    state.configure_primary_output(dp1_summary());
    let _hdmi_id = state.add_output(hdmi1_summary());
    let mut ipc_server = IpcServer::bind(ipc_socket_path.clone()).expect("bind IpcServer");

    let (server_sock, client_sock) = UnixStream::pair().expect("wlr_output_mgmt socketpair");
    let _client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert wlr_output_mgmt client");
    let mut mgmt = Session::<WlrMgmtRegistryClient>::new(
        Connection::from_socket(client_sock).expect("Wayland connection"),
    );

    mgmt.pump(&mut display, &mut state, 3);
    let global = mgmt
        .data
        .mgr_global
        .expect("zwlr_output_manager_v1 global must be advertised");
    let (mgr_id, mgr_log) = bind_output_manager(&mgmt, global);
    // Check the server interfaces for both child objects.
    let _ = (ServerHead::interface(), ServerMode::interface());

    mgmt.pump(&mut display, &mut state, 4);
    let heads = mgr_log.lock().expect("mgr_log lock").initial_heads();
    let serial = heads.serial;
    let test_log = heads.send_transaction(&mgmt.conn, &mgr_id, false);
    mgmt.pump(&mut display, &mut state, 4);
    assert!(
        test_log.lock().expect("test_log").succeeded,
        "zwlr_output_configuration_v1::test must succeed"
    );

    // Apply the same configuration with the original serial.
    let apply_log = heads.send_transaction(&mgmt.conn, &mgr_id, true);
    mgmt.pump(&mut display, &mut state, 4);
    assert!(
        apply_log.lock().expect("apply_log").succeeded,
        "zwlr_output_configuration_v1::apply must succeed"
    );
    let next_serial = *mgr_log
        .lock()
        .expect("mgr_log")
        .done_serials
        .last()
        .expect("post-apply done(serial)");
    assert!(
        next_serial > serial,
        "apply must bump done(serial): {serial} -> {next_serial}"
    );

    assert_persisted(&monitors_path);
    let outputs = ipc_list_monitors(&mut ipc_server, &ipc_socket_path, &mut state);
    assert_ipc_parity(&outputs);
}

#[test]
fn gamma_control_and_night_light_arbitration_yield_and_resume() {
    use gamma::*;
    let (mut display, mut state, _tmp) = create_headless_compositor(Size::new(2560, 1440), "test4");
    state.configure_primary_output(dp1_summary());
    let dp1_id = state.primary_output().expect("DP-1").id;
    let hdmi_id = state.add_output(hdmi1_summary());
    state.set_output_gamma_size(dp1_id, 256);
    state.set_output_gamma_size(hdmi_id, 256);

    enable_night_light(&mut state);
    // Connect a real Wayland client binding `zwlr_gamma_control_manager_v1` + `wl_output`s.
    let (server_sock, client_sock) = UnixStream::pair().expect("gamma socketpair");
    let _client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert gamma client");
    let mut gamma = Session::<GammaTestClient>::new(
        Connection::from_socket(client_sock).expect("Wayland connection"),
    );

    gamma.pump(&mut display, &mut state, 4);
    let (ctrl_id, ctrl_log) = gamma.acquire_dp1();
    gamma.pump(&mut display, &mut state, 4);
    assert_eq!(ctrl_log.lock().expect("ctrl_log").gamma_size, Some(256));
    assert!(!ctrl_log.lock().expect("ctrl_log").failed);

    let _lut_fd = gamma.upload_lut(&ctrl_id);
    gamma.pump(&mut display, &mut state, 4);
    assert_dp1_yielded(&state, dp1_id, hdmi_id);
    gamma.destroy_control(ctrl_id);
    gamma.pump(&mut display, &mut state, 4);
    assert_dp1_resumed(&mut state, dp1_id);
}

#[test]
fn stage_b_llvmpipe_rotated_scaled_blur_and_shader_ctm_pixels() {
    use pixels::*;
    let vulkan_ctx = match VulkanHostContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            eprintln!("skipping Stage B pixel test: no Vulkan/Lavapipe adapter available: {err}");
            return;
        }
    };

    // Physical 960x720 @ 1.5x (scale_120=180) + Rotate90 (CCW) => logical portrait 480x640.
    // Wayland CCW Rotate90 mapping of logical point (lx, ly) to physical pixel:
    //   px = ly * 1.5
    //   py = 720 - lx * 1.5
    let (mut display, mut state, _tmp) = create_headless_compositor(Size::new(960, 720), "test5");
    let output_id = configure_portrait(&mut state);
    // 1. Connect a Wayland app client with two floating windows in portrait logical 480x640 space:
    //    - Top window:    logical (20, 20, 440, 260)  cool blue-white RGBA [200, 210, 255, 255]
    //    - Bottom window: logical (20, 300, 440, 300) bright emerald  RGBA [ 40, 220, 120, 255]
    let (app_srv, app_cli) = UnixStream::pair().expect("app socketpair");
    let _app_handle = display
        .handle()
        .insert_client(app_srv, Arc::new(ClientState::default()))
        .expect("insert app client");
    let mut app = Session::<FractionalAppClient>::new(
        Connection::from_socket(app_cli).expect("app connection"),
    );

    app.pump(&mut display, &mut state, 4);
    let (top, bottom, shm) = create_windows(&app);
    app.pump(&mut display, &mut state, 4);
    // wl_shm Argb8888 is little-endian BGRA bytes:
    // Top window: RGBA(200, 210, 255, 255) -> BGRA [255, 210, 200, 255]
    // Bottom window: RGBA(40, 220, 120, 255) -> BGRA [120, 220, 40, 255]

    let _top_buffer = top.attach(&shm, (440, 260), [255, 210, 200, 255]);
    let _bottom_buffer = bottom.attach(&shm, (440, 300), [120, 220, 40, 255]);
    app.pump(&mut display, &mut state, 4);
    place_windows(&mut state);
    // 2. Mount a translucent frosted-glass shell panel spanning the top/bottom window boundary
    //    at logical (120, 240, 240, 120) with `blur_px = 12`.
    let (sh_srv, sh_cli) = UnixStream::pair().expect("shell socketpair");
    let _sh_handle = display
        .handle()
        .insert_client(sh_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert shell client");
    let mut shell = Session::<MultiOutputShellClient>::new(
        Connection::from_socket(sh_cli).expect("shell connection"),
    );

    shell.pump(&mut display, &mut state, 4);
    let (_surface, panel, writer, _ring_fd) = mount_panel(&shell);
    let _runtime = commit_frosted_frame(&writer, &panel);
    shell.pump(&mut display, &mut state, 4);

    let mut scene = OffscreenScene::new(vulkan_ctx, &mut state);
    let neutral_spec = neutral_target(&state, output_id);
    let report_a = scene.render(
        &mut state,
        neutral_spec,
        "render neutral rotated+scaled frame",
    );
    assert!(
        report_a.blur_stats.blur_passes_executed > 0,
        "frosted panel must execute backdrop blur passes on Rotate90@1.5x"
    );

    let neutral_rgba = scene.readback("readback neutral frame");
    let top_neutral = assert_neutral_pixels(&neutral_rgba);
    // Pass B: Same scene with 3400K Night Light shader CTM fallback enabled.
    let warm_ctm = ColorTransformMatrix::from_kelvin(3400);
    let warm_spec = OutputRenderTargetSpec {
        color_matrix: Some(warm_ctm.to_f32_array()),
        ..neutral_spec
    };

    let _report_b = scene.render(&mut state, warm_spec, "render 3400K warm CTM frame");
    let warm_rgba = scene.readback("readback warm frame");
    assert_warm_pixels(&warm_rgba, top_neutral);
}

#[test]
fn mirrored_output_hides_wl_output_global_while_preserving_management_and_restores_on_unmirror_or_source_loss()
 {
    use mirror::*;
    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let ipc_socket_path = tmp.path().join("kylver-mirror-test.sock");

    let (mut display, mut state, _tmp) =
        create_headless_compositor(Size::new(2560, 1440), "mirror");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);
    state.configure_primary_output(dp1_summary());
    let dp1_id = state.primary_output().expect("DP-1 primary").id;

    // Register HDMI-A-1 already configured to mirror DP-1 at x=2048.
    let mut hdmi_mirrored = hdmi1_summary();
    hdmi_mirrored.mirror_of = Some("DP-1".to_owned());
    let hdmi_id = state.add_output(hdmi_mirrored);
    let mut ipc_server = IpcServer::bind(ipc_socket_path.clone()).expect("bind IpcServer");

    // Connect a trusted client observing `wl_output`, `zxdg_output_v1`, `kylver_shell_manager_v1`,
    // and `zwlr_output_manager_v1`.
    let (server_sock, client_sock) = UnixStream::pair().expect("mirror client socketpair");
    let _client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert mirror observer client");
    let mut observer = Session::<MirrorObserverClient>::new(
        Connection::from_socket(client_sock).expect("Wayland connection"),
    );

    observer.pump(&mut display, &mut state, 5);
    let global = observer
        .data
        .wlr_mgr_global
        .expect("zwlr_output_manager_v1 must be advertised");
    let (_mgr_id, wlr_log) = management::bind_output_manager(&observer, global);
    observer.pump(&mut display, &mut state, 5);
    observer.data.assert_only_source_visible();
    wlr_log.lock().expect("wlr_log").assert_mirrored_heads();
    assert_initial_ipc(&ipc_list_monitors(
        &mut ipc_server,
        &ipc_socket_path,
        &mut state,
    ));

    set_hdmi_mirror(&mut state, "", "unmirror HDMI-A-1");
    observer.pump(&mut display, &mut state, 5);
    let (hdmi_global_name, _bars) = observer.mount_independent_bars();
    observer.pump(&mut display, &mut state, 4);

    set_hdmi_mirror(&mut state, "DP-1", "mirror HDMI-A-1 onto DP-1");
    observer.pump(&mut display, &mut state, 5);
    observer.data.assert_remirrored(hdmi_global_name);
    assert_mirrored_ipc(&ipc_list_monitors(
        &mut ipc_server,
        &ipc_socket_path,
        &mut state,
    ));

    assert!(state.remove_output(dp1_id).is_some());
    observer.pump(&mut display, &mut state, 5);
    observer.data.assert_hdmi_restored(&state, hdmi_id);

    add_mirror_and_independent_output(&mut state);
    observer.pump(&mut display, &mut state, 5);
    assert_eq!(
        observer.data.active_output_names(),
        vec!["DP-3".to_owned(), "HDMI-A-1".to_owned()],
        "DP-2 must not advertise a wl_output global while mirroring HDMI-A-1"
    );

    disable_hdmi_source(&mut state);
    observer.pump(&mut display, &mut state, 5);
    assert_eq!(
        observer.data.active_output_names(),
        vec!["DP-2".to_owned(), "DP-3".to_owned()],
        "disabling mirror source HDMI-A-1 must promote DP-2 and immediately advertise its wl_output global"
    );
}

#[test]
fn reenabling_or_unmirroring_output_emits_no_events_on_removed_wl_output_global() {
    use retired::*;
    let mut display: Display<KylverState> = Display::new().expect("display");
    let (mut state, _tmp) = compositor_state(
        &display,
        "kylver-issue-156-test".to_owned(),
        Size::new(1600, 900),
        false,
    );
    let hdmi_summary = OutputSummary {
        name: "HDMI-A-8".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        x: 1600,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    };
    let hdmi_id = state.add_output(hdmi_summary.clone());

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _srv = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let mut client = Session::<DeadOutputTraceClient>::new(
        Connection::from_socket(client_sock).expect("connect"),
    );

    client.pump(&mut display, &mut state, 5);
    let g1 = client
        .data
        .latest_global_for_name("HDMI-A-8")
        .expect("initial HDMI-A-8 wl_output global");

    let comp = client.data.compositor.clone().expect("wl_compositor");
    let wm = client.data.wm_base.clone().expect("xdg_wm_base");
    let surf = comp.create_surface(&client.qh, ());
    let xdg = wm.get_xdg_surface(&surf, &client.qh, ());
    let _top = xdg.get_toplevel(&client.qh, ());
    surf.commit();

    client.pump(&mut display, &mut state, 5);
    let win_id = *state.windows.keys().next().expect("mapped toplevel");
    // The client retains every retired wl_output proxy throughout all four transitions.
    let mut trace = RetiredOutputTrace {
        display: &mut display,
        state: &mut state,
        client,
        hdmi_id,
        hdmi_summary,
        win_id,
    };
    trace.enter_hdmi(g1);
    let g2 = trace.reenable_same_turn(g1);
    let g3 = trace.reenable_later(g1, g2);
    let g4 = trace.unmirror(g3);
    trace.remove_mirror_source(g4);
}

#[test]
fn offscreen_scroll_columns_and_overhanging_floating_windows_do_not_enter_neighbour_output() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let (mut state, _tmp) = compositor_state(
        &display,
        "kylver-issue-167-test".to_owned(),
        Size::new(1600, 900),
        false,
    );
    state
        .set_layout("kylver.scroll")
        .expect("switch to kylver.scroll");
    let out_a = state.primary_output().expect("primary output A").id;
    let out_b = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 180,
        transform: 0,
        x: 1600,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _srv = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let mut client = Session::<scroll::MultiWindowScaleClient>::new(
        Connection::from_socket(client_sock).expect("connect"),
    );

    client.pump(&mut display, &mut state, 5);
    let (handles, win_ids) = client.map_columns(&mut display, &mut state);
    state.dispatch(Action::FocusWindow { id: win_ids[1] });
    state.sync_all_window_output_memberships();

    client.pump(&mut display, &mut state, 5);
    scroll::assert_overhang(&state, &win_ids);
    client.data.assert_columns(&state, &win_ids, (out_a, out_b));

    let float_idx = 0;
    let float_win = win_ids[float_idx];
    float_window(
        &mut state,
        float_win,
        Rect::new(1300.0, 100.0, 600.0, 400.0),
    );
    state.sync_all_window_output_memberships();
    client.pump(&mut display, &mut state, 5);
    let float_wl = client
        .data
        .assert_floating(&state, (float_idx, float_win), out_a);

    // Only the explicit move should change membership and scale.
    state.dispatch(Action::MoveWindowToOutput {
        window: float_win,
        output: out_b,
    });

    client.pump(&mut display, &mut state, 5);
    client.data.assert_moved(&float_wl, float_idx, out_b);
    drop(handles);
}

#[test]
fn xwayland_native_xdg_output_single_4k_fractional_and_mixed_scale_multi_output() {
    use kylver_compositor::xwayland::XWaylandScaleMode;

    use xwayland::*;
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let (mut state, _tmp) = compositor_state(
        &display,
        "kylver-xwayland-native-single-test".to_owned(),
        Size::new(2560, 1440),
        false,
    );
    state.headless_mode = true;
    assert_eq!(
        state.xwayland_scale_mode,
        XWaylandScaleMode::Native,
        "KylverState must default to XWaylandScaleMode::Native"
    );

    let out_b = state.outputs.primary_output().expect("initial output").id;
    let b_summary = make_summary("DP-1", 0, (3840, 2160), 180);
    state
        .reconfigure_output(out_b, b_summary.clone())
        .expect("configure 4K @ 1.5x");

    let (_wl_handle, mut wl, mut xw) = connect_observers(&display, &mut state);
    wl.pump(&mut display, &mut state, 6);
    xw.pump(&mut display, &mut state, 6);
    assert_single_native(&wl.data, &xw.data);

    // Rotate 4K output 90° into portrait: Wayland sees 1440x2560, XWayland sees 2160x3840.
    let mut b_portrait = b_summary;
    b_portrait.transform = 1;
    state
        .reconfigure_output(out_b, b_portrait)
        .expect("rotate 4K output to portrait");

    wl.pump(&mut display, &mut state, 6);
    xw.pump(&mut display, &mut state, 6);
    assert_portrait(&wl.data, &xw.data);

    // Mixed-scale two-output setup (Issue #169 exact repro)
    //   A (HDMI-A-1) = 1600x900 @ 1.0x at (0, 0)
    //   B (DP-1)     = 3840x2160 @ 1.5x (logical 2560x1440) at (1600, 0)
    let mut a_summary = make_summary("HDMI-A-1", 0, (1600, 900), 120);
    let out_a = state.add_output(a_summary.clone());

    let mut b_landscape = make_summary("DP-1", 1600, (3840, 2160), 180);
    state
        .reconfigure_output(out_b, b_landscape.clone())
        .expect("place B at (1600, 0)");

    wl.pump(&mut display, &mut state, 6);
    xw.pump(&mut display, &mut state, 6);
    assert_mixed_logical(&wl.data);
    assert_mixed_native(&xw.data);
    assert_x11_mapping(&state, out_a, out_b);

    // Swap monitor layout so 4K B is on the left at (0,0) and A is on the right at (2560,0):
    // XWayland must pack A at x=3840 (non-overlapping with B [0..3840]).
    b_landscape.x = 0;
    a_summary.x = 2560;
    state
        .reconfigure_output(out_b, b_landscape)
        .expect("move B to (0,0)");
    state
        .reconfigure_output(out_a, a_summary)
        .expect("move A to (2560,0)");

    xw.pump(&mut display, &mut state, 6);
    assert_swapped(&xw.data);

    xw.switch_mode(&mut display, &mut state, XWaylandScaleMode::Unscaled);
    assert_legacy_sizes(&xw.data, "unscaled", (2560, 1440), (1600, 900));
    xw.switch_mode(&mut display, &mut state, XWaylandScaleMode::Auto);
    assert_legacy_sizes(&xw.data, "auto", (5120, 2880), (3200, 1800));
    xw.switch_mode(&mut display, &mut state, XWaylandScaleMode::Native);
    assert_restored(&xw.data);
}
