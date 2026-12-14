//! End-to-end multi-monitor, fractional scaling, output management, gamma control, Night Light
//! arbitration, and Stage B `llvmpipe` pixel verification integration suite (WP-03-8).
//!
//! Covers all 5 end-to-end multi-monitor & color verification scenarios:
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
use kylver_core::{Action, Rect, Size};
use kylver_gpu::{MemfdPanelHost, OutputTransform, VulkanHostContext, readback_texture_rgba};
use kylver_protocol::{
    ipc::{
        ControlRequest, ControlResponse, MonitorCommand, NightLightCommand, OutputModeSummary,
        OutputSummary, send_request,
    },
    shm_ring::{PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{self, Edge, KylverShellManagerV1, PanelLayer, PanelRole},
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
        wl_buffer::{self, WlBuffer},
        wl_compositor::{self, WlCompositor},
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::{
    wp::fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::{self, WpFractionalScaleManagerV1},
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    xdg::{
        shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        },
        xdg_output::zv1::client::{
            zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
            zxdg_output_v1::{self, ZxdgOutputV1},
        },
    },
};

// ============================================================================
// Shared Headless Compositor & Wayland Dispatch Helpers
// ============================================================================

fn dp1_summary() -> OutputSummary {
    OutputSummary {
        name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 144_000,
        scale_120: 150, // 1.25x -> logical 2048x1152
        focused: true,
        x: 0,
        y: 0,
        transform: 0,
        physical_width_mm: 600,
        physical_height_mm: 340,
        internal: false,
        make: "Kylver".to_owned(),
        model: "Studio-27".to_owned(),
        serial: "DP1-0001".to_owned(),
        description: "Kylver Studio-27 (DP-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        active_workspace: 1,
        gamma_controlled: false,
        ..OutputSummary::default()
    }
}

fn hdmi1_summary() -> OutputSummary {
    OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120, // 1.0x -> logical 1920x1080 at x=2048
        focused: false,
        x: 2048,
        y: 0,
        transform: 0,
        physical_width_mm: 530,
        physical_height_mm: 300,
        internal: false,
        make: "Kylver".to_owned(),
        model: "Side-24".to_owned(),
        serial: "HDMI1-0002".to_owned(),
        description: "Kylver Side-24 (HDMI-A-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1280,
                height: 720,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        active_workspace: 2,
        gamma_controlled: false,
        ..OutputSummary::default()
    }
}

fn create_headless_compositor(
    initial_size: Size,
    name_tag: &str,
) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        format!("kylver-multi-monitor-{name_tag}"),
        initial_size,
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.monitor_store = MonitorConfigStore::in_memory();
    state.night_light = kylver_compositor::night_light::NightLightManager::in_memory();
    (display, state)
}

fn flush_and_dispatch(display: &mut Display<KylverState>, state: &mut KylverState) {
    display.dispatch_clients(state).expect("dispatch_clients");
    display.flush_clients().expect("flush_clients");
}

fn pump_client<D: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<D>,
    client_data: &mut D,
    rounds: usize,
) {
    for _ in 0..rounds {
        let _ = conn.flush();
        flush_and_dispatch(display, state);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        queue
            .dispatch_pending(client_data)
            .expect("client dispatch_pending");
        let _ = conn.flush();
        flush_and_dispatch(display, state);
    }
}

fn make_memfd_with_bytes(name: &str, bytes: &[u8]) -> OwnedFd {
    let fd = memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd_create");
    let mut file = File::from(fd);
    file.write_all(bytes).expect("write memfd bytes");
    OwnedFd::from(file)
}

fn create_solid_shm_buffer<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    width: i32,
    height: i32,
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

// ============================================================================
// Test 1: Multi-Output Lifecycle, Hotplug, Independent Workspaces & Unplug
// ============================================================================

#[derive(Default)]
struct MultiOutputShellClient {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    outputs: BTreeMap<u32, (WlOutput, String)>,
    removed_globals: Vec<u32>,
    closed_panels: Vec<String>,
    configured_panels: Vec<(String, u32, u32, u32, String)>,
}

impl Dispatch<WlRegistry, ()> for MultiOutputShellClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "kylver_shell_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    ));
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                    state.outputs.insert(name, (out, String::new()));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.removed_globals.push(name);
                if let Some((out, _)) = state.outputs.remove(&name)
                    && out.version() >= 3
                {
                    out.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for MultiOutputShellClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlCompositor,
        _event: wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for MultiOutputShellClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlSurface,
        _event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for MultiOutputShellClient {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, stored_name)) = state.outputs.get_mut(global_name)
        {
            *stored_name = name;
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for MultiOutputShellClient {
    fn event(
        _state: &mut Self,
        _proxy: &KylverShellManagerV1,
        _event: kylver_shell_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellPanelV1, String> for MultiOutputShellClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        panel_id: &String,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_panel_v1::Event::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                state.configured_panels.push((
                    panel_id.clone(),
                    width,
                    height,
                    scale_120,
                    output_name,
                ));
            }
            kylver_shell_panel_v1::Event::Closed => {
                state.closed_panels.push(panel_id.clone());
            }
            _ => {}
        }
    }
}

#[test]
fn multi_output_lifecycle_hotplug_workspace_isolation_and_unplug_migration() {
    let (mut display, mut state) = create_headless_compositor(Size::new(2560, 1440), "test1");
    state.configure_primary_output(dp1_summary());
    let dp1_id = state.primary_output().expect("DP-1 primary output").id;

    // Connect a trusted `kylver-shell` client.
    let (server_sock, client_sock) = UnixStream::pair().expect("shell socketpair");
    let _shell_client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    let shell_conn = Connection::from_socket(client_sock).expect("shell Wayland connection");
    let mut shell_queue: EventQueue<MultiOutputShellClient> = shell_conn.new_event_queue();
    let shell_qh = shell_queue.handle();
    let mut shell_data = MultiOutputShellClient::default();
    let _registry = shell_conn.display().get_registry(&shell_qh, ());
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_data,
        4,
    );

    assert!(shell_data.manager.is_some());
    let dp1_wl_out = shell_data
        .outputs
        .values()
        .find(|(_, name)| name == "DP-1")
        .map(|(out, _)| out.clone())
        .expect("shell client must discover DP-1 wl_output");

    // Mount bar pinned to DP-1.
    let bar_dp1_surf = shell_data
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&shell_qh, ());
    let _bar_dp1 = shell_data
        .manager
        .as_ref()
        .expect("shell manager")
        .create_panel(
            &bar_dp1_surf,
            Some(&dp1_wl_out),
            PanelRole::Bar,
            PanelLayer::Bar,
            "bar:DP-1".to_owned(),
            &shell_qh,
            "bar:DP-1".to_owned(),
        );
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_data,
        3,
    );

    // Hotplug HDMI-A-1 (1920x1080 @ 1.0x at x=2048).
    let hdmi_id = state.add_output(hdmi1_summary());
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_data,
        4,
    );

    let (hdmi_global_name, hdmi_wl_out) = shell_data
        .outputs
        .iter()
        .find(|(_, (_, name))| name == "HDMI-A-1")
        .map(|(&gname, (out, _))| (gname, out.clone()))
        .expect("shell client must discover hotplugged HDMI-A-1 wl_output");

    // Mount bar:HDMI-A-1 pinned to HDMI-A-1.
    let bar_hdmi_surf = shell_data
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&shell_qh, ());
    let _bar_hdmi = shell_data
        .manager
        .as_ref()
        .expect("shell manager")
        .create_panel(
            &bar_hdmi_surf,
            Some(&hdmi_wl_out),
            PanelRole::Bar,
            PanelLayer::Bar,
            "bar:HDMI-A-1".to_owned(),
            &shell_qh,
            "bar:HDMI-A-1".to_owned(),
        );
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_data,
        3,
    );

    // Open a window on DP-1 (workspace 1), then focus HDMI-A-1 on independent workspace 2 and open
    // a second window there.
    state.dispatch(Action::FocusOutput { id: dp1_id });
    state.dispatch(Action::SwitchWorkspace(1));
    let win_dp1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_dp1 });

    state.dispatch(Action::FocusOutput { id: hdmi_id });
    state.dispatch(Action::SwitchWorkspace(2));
    let win_hdmi = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_hdmi });

    // Verify independent active workspaces and CompositorSnapshot.outputs.
    let dp1_ws = state
        .core
        .output(dp1_id)
        .expect("DP-1 core output")
        .active_workspace;
    let hdmi_ws = state
        .core
        .output(hdmi_id)
        .expect("HDMI-A-1 core output")
        .active_workspace;
    assert_eq!(dp1_ws, 1, "DP-1 must stay on workspace 1");
    assert_eq!(
        hdmi_ws, 2,
        "HDMI-A-1 must independently display workspace 2"
    );

    let snap = state.compositor_snapshot();
    assert_eq!(snap.outputs.len(), 2);
    let dp1_snap = snap
        .outputs
        .iter()
        .find(|o| o.name == "DP-1")
        .expect("DP-1 in snapshot");
    let hdmi_snap = snap
        .outputs
        .iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 in snapshot");
    assert_eq!(
        (dp1_snap.width, dp1_snap.height, dp1_snap.scale_120),
        (2560, 1440, 150)
    );
    assert_eq!(dp1_snap.active_workspace, 1);
    assert_eq!(
        (
            hdmi_snap.width,
            hdmi_snap.height,
            hdmi_snap.scale_120,
            hdmi_snap.x
        ),
        (1920, 1080, 120, 2048)
    );
    assert_eq!(hdmi_snap.active_workspace, 2);

    // Unplug HDMI-A-1 and pump Wayland events.
    let removed = state.remove_output(hdmi_id);
    assert!(removed.is_some());
    pump_client(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell_data,
        4,
    );

    // Verify windows migrated to DP-1, bar:HDMI-A-1 closed (bar:DP-1 stayed alive), and wl_output
    // global for HDMI-A-1 was withdrawn cleanly.
    assert!(
        state.core.window(win_dp1).is_some(),
        "DP-1 window must remain open after HDMI-A-1 unplug"
    );
    assert!(
        state.core.window(win_hdmi).is_some(),
        "HDMI-A-1 window must migrate cleanly to DP-1 instead of being dropped"
    );
    assert_eq!(state.core.focused_output(), dp1_id);
    assert_eq!(state.compositor_snapshot().outputs.len(), 1);
    assert!(
        shell_data
            .closed_panels
            .iter()
            .any(|id| id == "bar:HDMI-A-1"),
        "kylver_shell_panel_v1::closed must fire for bar:HDMI-A-1, got {:?}",
        shell_data.closed_panels
    );
    assert!(
        !shell_data.closed_panels.iter().any(|id| id == "bar:DP-1"),
        "bar:DP-1 must stay open when HDMI-A-1 is unplugged"
    );
    assert!(
        shell_data.removed_globals.contains(&hdmi_global_name),
        "HDMI-A-1 wl_output global ({hdmi_global_name}) must be withdrawn via global_remove, got {:?}",
        shell_data.removed_globals
    );
}

// ============================================================================
// Test 2: Cross-Output Pointer, Drag & Fractional Scale Update
// ============================================================================

#[derive(Default)]
struct FractionalAppClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    fractional_mgr: Option<WpFractionalScaleManagerV1>,
    output_names: HashMap<ClientObjectId, String>,
    entered_outputs: Vec<String>,
    left_outputs: Vec<String>,
    preferred_scales: Vec<u32>,
    configured_serials: Vec<u32>,
}

impl Dispatch<WlRegistry, ()> for FractionalAppClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(5), qh, ()));
                }
                "wp_fractional_scale_manager_v1" if state.fractional_mgr.is_none() => {
                    state.fractional_mgr = Some(registry.bind::<WpFractionalScaleManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "wl_output" => {
                    let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    state.output_names.insert(out.id(), String::new());
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlCompositor,
        _event: wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlShm,
        _event: wl_shm::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlShmPool,
        _event: wl_shm_pool::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        _proxy: &WlBuffer,
        _event: wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, ()> for FractionalAppClient {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.insert(proxy.id(), name);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for FractionalAppClient {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configured_serials.push(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        _proxy: &XdgToplevel,
        _event: xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for FractionalAppClient {
    fn event(
        _state: &mut Self,
        _proxy: &WpFractionalScaleManagerV1,
        _event: wp_fractional_scale_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for FractionalAppClient {
    fn event(
        state: &mut Self,
        _proxy: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scales.push(scale);
        }
    }
}

impl Dispatch<WlSurface, ()> for FractionalAppClient {
    fn event(
        state: &mut Self,
        _proxy: &WlSurface,
        event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_default();
                state.entered_outputs.push(name);
            }
            wl_surface::Event::Leave { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_default();
                state.left_outputs.push(name);
            }
            _ => {}
        }
    }
}

#[test]
fn cross_output_pointer_drag_and_fractional_scale_update() {
    let (mut display, mut state) = create_headless_compositor(Size::new(2560, 1440), "test2");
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
    let conn = Connection::from_socket(client_sock).expect("app Wayland connection");
    let mut queue: EventQueue<FractionalAppClient> = conn.new_event_queue();
    let qh = queue.handle();
    let mut app = FractionalAppClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut app, 4);

    let compositor = app.compositor.as_ref().expect("wl_compositor").clone();
    let shm = app.shm.as_ref().expect("wl_shm").clone();
    let wm_base = app.wm_base.as_ref().expect("xdg_wm_base").clone();
    let frac_mgr = app
        .fractional_mgr
        .as_ref()
        .expect("wp_fractional_scale_manager_v1")
        .clone();

    let surface = compositor.create_surface(&qh, ());
    let _frac_scale = frac_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut app, 4);

    assert!(
        !app.configured_serials.is_empty(),
        "xdg_surface must receive initial configure"
    );
    let (_pool, buffer, _backing) =
        create_solid_shm_buffer(&shm, &qh, 400, 300, [220, 140, 80, 255]);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 400, 300);
    surface.commit();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut app, 4);

    let win_id = *state
        .windows
        .keys()
        .next()
        .expect("mapped Wayland toplevel window");
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(400.0, 200.0, 400.0, 300.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    state.sync_all_window_output_memberships();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut app, 4);

    assert!(
        app.entered_outputs.iter().any(|n| n == "DP-1"),
        "window on DP-1 must receive wl_surface::enter(DP-1), got {:?}",
        app.entered_outputs
    );
    assert_eq!(
        app.preferred_scales.last().copied(),
        Some(150),
        "window on DP-1 (1.25x) must receive preferred_scale=150, got {:?}",
        app.preferred_scales
    );

    // Drag the floating window across the shared x=2048 boundary onto HDMI-A-1 using Mod+LeftDrag.
    state.apply_pointer_motion((600.0, 350.0).into(), 100);
    state.modifiers.alt = true;
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 110);
    assert!(
        state.core.active_grab().is_some(),
        "Mod+LeftDrag on floating window must begin move grab"
    );
    // Cross the x=2048 boundary onto HDMI-A-1 (window center lands cleanly inside HDMI-A-1).
    state.apply_pointer_motion((2450.0, 350.0).into(), 120);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 130);
    state.modifiers.alt = false;
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    state.sync_all_window_output_memberships();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut app, 4);

    assert_eq!(
        state.core.focused_output(),
        hdmi_id,
        "pointer drag across x=2048 must focus HDMI-A-1"
    );
    assert!(
        state.pointer_location.x >= 2048.0,
        "pointer must reside on HDMI-A-1, got {:?}",
        state.pointer_location
    );
    assert!(
        app.left_outputs.iter().any(|n| n == "DP-1"),
        "client must receive wl_surface::leave(DP-1), got {:?}",
        app.left_outputs
    );
    assert!(
        app.entered_outputs.iter().any(|n| n == "HDMI-A-1"),
        "client must receive wl_surface::enter(HDMI-A-1), got {:?}",
        app.entered_outputs
    );
    assert_eq!(
        app.preferred_scales.last().copied(),
        Some(120),
        "preferred_scale must transition 150 -> 120 after crossing onto HDMI-A-1, got {:?}",
        app.preferred_scales
    );
}

// ============================================================================
// Test 3: zwlr_output_management_v1 Transaction, monitors.toml & IPC Parity
// ============================================================================

#[derive(Clone, Debug, Default)]
struct WlrHeadRecord {
    id: Option<ClientObjectId>,
    name: String,
    enabled: bool,
    transform: i32,
    scale_fixed: i32,
}

#[derive(Default)]
struct WlrManagerLog {
    heads: HashMap<ClientObjectId, WlrHeadRecord>,
    done_serials: Vec<u32>,
}

#[derive(Default)]
struct WlrConfigLog {
    succeeded: bool,
    failed: bool,
    cancelled: bool,
}

struct NoopObjData;
impl ObjectData for NoopObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrHeadObjData {
    log: Arc<Mutex<WlrManagerLog>>,
}

impl ObjectData for WlrHeadObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("manager log lock");
        let rec = log.heads.entry(msg.sender_id.clone()).or_default();
        rec.id = Some(msg.sender_id);
        match msg.opcode {
            0 => {
                if let Some(Argument::Str(Some(bytes))) = msg.args.first() {
                    rec.name = bytes.to_string_lossy().into_owned();
                }
            }
            3 => {
                // zwlr_output_head_v1::mode -> child mode object
                return Some(Arc::new(NoopObjData));
            }
            4 => {
                if let Some(Argument::Int(v)) = msg.args.first() {
                    rec.enabled = *v != 0;
                }
            }
            7 => {
                if let Some(Argument::Int(v)) = msg.args.first() {
                    rec.transform = *v;
                }
            }
            8 => {
                if let Some(Argument::Fixed(v)) = msg.args.first() {
                    rec.scale_fixed = *v;
                }
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrManagerObjData {
    log: Arc<Mutex<WlrManagerLog>>,
}

impl ObjectData for WlrManagerObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match msg.opcode {
            0 => {
                if let Some(Argument::NewId(head_id)) = msg.args.first() {
                    let mut log = self.log.lock().expect("manager log lock");
                    log.heads
                        .entry(head_id.clone())
                        .or_insert_with(|| WlrHeadRecord {
                            id: Some(head_id.clone()),
                            ..WlrHeadRecord::default()
                        });
                }
                Some(Arc::new(WlrHeadObjData {
                    log: Arc::clone(&self.log),
                }))
            }
            1 => {
                if let Some(Argument::Uint(serial)) = msg.args.first() {
                    self.log
                        .lock()
                        .expect("manager log lock")
                        .done_serials
                        .push(*serial);
                }
                None
            }
            _ => None,
        }
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrConfigObjData {
    log: Arc<Mutex<WlrConfigLog>>,
}

impl ObjectData for WlrConfigObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("config log lock");
        match msg.opcode {
            0 => log.succeeded = true,
            1 => log.failed = true,
            2 => log.cancelled = true,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

#[derive(Default)]
struct WlrMgmtRegistryClient {
    mgr_global: Option<(u32, u32)>,
}

impl Dispatch<WlRegistry, ()> for WlrMgmtRegistryClient {
    fn event(
        state: &mut Self,
        _registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwlr_output_manager_v1"
        {
            state.mgr_global = Some((name, version));
        }
    }
}

fn send_wlr_config_transaction(
    conn: &Connection,
    mgr_id: &ClientObjectId,
    serial: u32,
    dp1_head: &ClientObjectId,
    hdmi_head: &ClientObjectId,
    apply: bool,
) -> Arc<Mutex<WlrConfigLog>> {
    let backend = conn.backend();
    let cfg_log = Arc::new(Mutex::new(WlrConfigLog::default()));
    let cfg_id = backend
        .send_request(
            Message {
                sender_id: mgr_id.clone(),
                opcode: 0, // create_configuration
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Uint(serial),
                ]
                .into(),
            },
            Some(Arc::new(WlrConfigObjData {
                log: Arc::clone(&cfg_log),
            })),
            Some((ServerCfg::interface(), 4)),
        )
        .expect("create_configuration");

    // Keep DP-1 enabled.
    let _dp1_cfg_head = backend
        .send_request(
            Message {
                sender_id: cfg_id.clone(),
                opcode: 0, // enable_head
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(dp1_head.clone()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObjData)),
            Some((ServerCfgHead::interface(), 4)),
        )
        .expect("enable DP-1 head");

    // Enable HDMI-A-1 with transform = 90 deg (1) and scale = 1.5x (wl_fixed = 384).
    let hdmi_cfg_head = backend
        .send_request(
            Message {
                sender_id: cfg_id.clone(),
                opcode: 0, // enable_head
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(hdmi_head.clone()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObjData)),
            Some((ServerCfgHead::interface(), 4)),
        )
        .expect("enable HDMI-A-1 head");

    // set_transform (opcode 3): wl_output::Transform::_90 = 1
    let _ = backend
        .send_request(
            Message {
                sender_id: hdmi_cfg_head.clone(),
                opcode: 3,
                args: vec![Argument::Int(1)].into(),
            },
            None,
            None,
        )
        .expect("set_transform 90");

    // set_scale (opcode 4): wl_fixed_from_double(1.5) = 384
    let _ = backend
        .send_request(
            Message {
                sender_id: hdmi_cfg_head,
                opcode: 4,
                args: vec![Argument::Fixed(384)].into(),
            },
            None,
            None,
        )
        .expect("set_scale 1.5x");

    // opcode 2 = apply, opcode 3 = test
    let _ = backend
        .send_request(
            Message {
                sender_id: cfg_id,
                opcode: if apply { 2 } else { 3 },
                args: vec![].into(),
            },
            None,
            None,
        )
        .expect("commit configuration");

    cfg_log
}

#[test]
fn wlr_output_management_transaction_and_monitors_toml_persistence() {
    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let ipc_socket_path = tmp.path().join("kylver-test3.sock");

    let (mut display, mut state) = create_headless_compositor(Size::new(2560, 1440), "test3");
    state.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);
    state.configure_primary_output(dp1_summary());
    let _hdmi_id = state.add_output(hdmi1_summary());
    let mut ipc_server = IpcServer::bind(ipc_socket_path.clone()).expect("bind IpcServer");

    let (server_sock, client_sock) = UnixStream::pair().expect("wlr_output_mgmt socketpair");
    let _client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert wlr_output_mgmt client");
    let conn = Connection::from_socket(client_sock).expect("Wayland connection");
    let mut queue: EventQueue<WlrMgmtRegistryClient> = conn.new_event_queue();
    let qh = queue.handle();
    let mut reg_state = WlrMgmtRegistryClient::default();
    let registry = conn.display().get_registry(&qh, ());
    pump_client(
        &mut display,
        &mut state,
        &conn,
        &mut queue,
        &mut reg_state,
        3,
    );

    let (mgr_name, mgr_ver) = reg_state
        .mgr_global
        .expect("zwlr_output_manager_v1 global must be advertised");
    let mgr_log = Arc::new(Mutex::new(WlrManagerLog::default()));
    let mgr_id = conn
        .backend()
        .send_request(
            Message {
                sender_id: registry.id(),
                opcode: 0, // wl_registry::bind
                args: vec![
                    Argument::Uint(mgr_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_output_manager_v1").expect("cstring"),
                    ))),
                    Argument::Uint(mgr_ver.min(4)),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(WlrManagerObjData {
                log: Arc::clone(&mgr_log),
            })),
            Some((ServerMgr::interface(), mgr_ver.min(4))),
        )
        .expect("bind zwlr_output_manager_v1");

    // Keep unused ServerHead/ServerMode imported check satisfied cleanly.
    let _ = (ServerHead::interface(), ServerMode::interface());

    pump_client(
        &mut display,
        &mut state,
        &conn,
        &mut queue,
        &mut reg_state,
        4,
    );

    let (serial, dp1_head, hdmi_head) = {
        let log = mgr_log.lock().expect("mgr_log lock");
        let serial = *log.done_serials.last().expect("initial done(serial)");
        let dp1_head = log
            .heads
            .values()
            .find(|h| h.name == "DP-1")
            .and_then(|h| h.id.clone())
            .expect("DP-1 head");
        let hdmi_head = log
            .heads
            .values()
            .find(|h| h.name == "HDMI-A-1")
            .and_then(|h| h.id.clone())
            .expect("HDMI-A-1 head");
        (serial, dp1_head, hdmi_head)
    };

    // 1. Dry-run `test` transaction succeeds without mutating outputs yet.
    let test_log =
        send_wlr_config_transaction(&conn, &mgr_id, serial, &dp1_head, &hdmi_head, false);
    pump_client(
        &mut display,
        &mut state,
        &conn,
        &mut queue,
        &mut reg_state,
        4,
    );
    assert!(
        test_log.lock().expect("test_log").succeeded,
        "zwlr_output_configuration_v1::test must succeed"
    );

    // 2. Real `apply` transaction rotates HDMI-A-1 to 90° and sets scale 1.5x.
    let apply_log =
        send_wlr_config_transaction(&conn, &mgr_id, serial, &dp1_head, &hdmi_head, true);
    pump_client(
        &mut display,
        &mut state,
        &conn,
        &mut queue,
        &mut reg_state,
        4,
    );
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

    // 3. Assert `monitors.toml` persisted HDMI-A-1 transform=1 and scale_120=180.
    let persisted = MonitorConfigStore::load_from_path(&monitors_path);
    let saved_hdmi = persisted
        .get("HDMI-A-1")
        .expect("HDMI-A-1 must be persisted in monitors.toml");
    assert_eq!(saved_hdmi.transform, Some(1));
    assert_eq!(saved_hdmi.scale_120, Some(180));

    // 4. Drive a real `ControlRequest::Monitor { List }` over the IPC socket and assert parity.
    let sock_for_thread = ipc_socket_path.clone();
    let client_thread = thread::spawn(move || {
        send_request(
            &sock_for_thread,
            &ControlRequest::Monitor {
                command: MonitorCommand::List,
            },
        )
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while !client_thread.is_finished() && Instant::now() < deadline {
        let _ = ipc_server.poll(&mut state);
        thread::sleep(Duration::from_millis(5));
    }
    let response = client_thread
        .join()
        .expect("IPC client thread join")
        .expect("IPC monitor list response");
    match response {
        ControlResponse::Ok {
            data: Some(data), ..
        } => {
            let outputs: Vec<OutputSummary> =
                serde_json::from_value(data).expect("deserialize monitor list outputs");
            let hdmi = outputs
                .iter()
                .find(|o| o.name == "HDMI-A-1")
                .expect("HDMI-A-1 in ControlRequest::Monitor List");
            assert_eq!(hdmi.transform, 1);
            assert_eq!(hdmi.scale_120, 180);
        }
        other => panic!("unexpected ControlRequest::Monitor List response: {other:?}"),
    }
}

// ============================================================================
// Test 4: zwlr_gamma_control_v1 & Night Light Arbitration
// ============================================================================

#[derive(Default)]
struct GammaControlLog {
    gamma_size: Option<u32>,
    failed: bool,
}

struct GammaCtrlObjData {
    log: Arc<Mutex<GammaControlLog>>,
}

impl ObjectData for GammaCtrlObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("gamma ctrl log");
        match msg.opcode {
            0 => {
                if let Some(Argument::Uint(sz)) = msg.args.first() {
                    log.gamma_size = Some(*sz);
                }
            }
            1 => {
                log.failed = true;
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

#[derive(Default)]
struct GammaTestClient {
    gamma_mgr_global: Option<(u32, u32)>,
    outputs: BTreeMap<u32, (WlOutput, String)>,
}

impl Dispatch<WlRegistry, ()> for GammaTestClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "zwlr_gamma_control_manager_v1" {
                state.gamma_mgr_global = Some((name, version));
            } else if interface == "wl_output" {
                let out = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                state.outputs.insert(name, (out, String::new()));
            }
        }
    }
}

impl Dispatch<WlOutput, u32> for GammaTestClient {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, stored)) = state.outputs.get_mut(global_name)
        {
            *stored = name;
        }
    }
}

#[test]
fn gamma_control_and_night_light_arbitration_yield_and_resume() {
    let (mut display, mut state) = create_headless_compositor(Size::new(2560, 1440), "test4");
    state.configure_primary_output(dp1_summary());
    let dp1_id = state.primary_output().expect("DP-1").id;
    let hdmi_id = state.add_output(hdmi1_summary());
    state.set_output_gamma_size(dp1_id, 256);
    state.set_output_gamma_size(hdmi_id, 256);

    // Enable Night Light at 3400K and settle the smooth toggle ramp.
    let _ = state
        .apply_night_light_command(NightLightCommand::Set {
            temperature_k: Some(3400),
            mode: Some("manual".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: None,
        })
        .expect("night light set 3400K");
    let _ = state
        .apply_night_light_command(NightLightCommand::On)
        .expect("night light on");
    let _ = state
        .night_light
        .tick_at(Instant::now() + Duration::from_secs(5), 0, 0);

    let initial_nl = state
        .compositor_snapshot()
        .night_light
        .expect("night_light snapshot");
    assert!(initial_nl.active, "Night Light must be active");
    assert_eq!(initial_nl.effective_kelvin, 3400);
    assert!(initial_nl.yielded_outputs.is_empty());

    // Connect a real Wayland client binding `zwlr_gamma_control_manager_v1` + `wl_output`s.
    let (server_sock, client_sock) = UnixStream::pair().expect("gamma socketpair");
    let _client_handle = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert gamma client");
    let conn = Connection::from_socket(client_sock).expect("Wayland connection");
    let mut queue: EventQueue<GammaTestClient> = conn.new_event_queue();
    let qh = queue.handle();
    let mut client = GammaTestClient::default();
    let registry = conn.display().get_registry(&qh, ());
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 4);

    let (gamma_mgr_name, gamma_mgr_ver) = client
        .gamma_mgr_global
        .expect("zwlr_gamma_control_manager_v1 must be advertised");
    let dp1_wl_out = client
        .outputs
        .values()
        .find(|(_, name)| name == "DP-1")
        .map(|(out, _)| out.clone())
        .expect("DP-1 wl_output");

    let gamma_mgr_id = conn
        .backend()
        .send_request(
            Message {
                sender_id: registry.id(),
                opcode: 0,
                args: vec![
                    Argument::Uint(gamma_mgr_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_gamma_control_manager_v1").expect("cstring"),
                    ))),
                    Argument::Uint(gamma_mgr_ver.min(1)),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObjData)),
            Some((ServerGammaMgr::interface(), gamma_mgr_ver.min(1))),
        )
        .expect("bind zwlr_gamma_control_manager_v1");

    let ctrl_log = Arc::new(Mutex::new(GammaControlLog::default()));
    let ctrl_id = conn
        .backend()
        .send_request(
            Message {
                sender_id: gamma_mgr_id,
                opcode: 0, // get_gamma_control
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(dp1_wl_out.id()),
                ]
                .into(),
            },
            Some(Arc::new(GammaCtrlObjData {
                log: Arc::clone(&ctrl_log),
            })),
            Some((ServerGammaCtrl::interface(), 1)),
        )
        .expect("get_gamma_control on DP-1");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 4);

    assert_eq!(ctrl_log.lock().expect("ctrl_log").gamma_size, Some(256));
    assert!(!ctrl_log.lock().expect("ctrl_log").failed);

    // Upload a valid 256-entry RGB gamma LUT (3 * 256 * 2 bytes).
    let mut lut_bytes = Vec::with_capacity(3 * 256 * 2);
    for _ch in 0..3 {
        for i in 0_u16..256 {
            lut_bytes.extend_from_slice(&(i * 257).to_ne_bytes());
        }
    }
    let lut_fd = make_memfd_with_bytes("kylver-gamma-lut", &lut_bytes);
    let _ = conn
        .backend()
        .send_request(
            Message {
                sender_id: ctrl_id.clone(),
                opcode: 0, // set_gamma(fd)
                args: vec![Argument::Fd(lut_fd.as_raw_fd())].into(),
            },
            None,
            None,
        )
        .expect("set_gamma on DP-1");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 4);

    // Assert DP-1 is yielded while HDMI-A-1 stays warm.
    let yielded_snap = state.compositor_snapshot();
    let nl_after_lut = yielded_snap.night_light.expect("night_light snapshot");
    assert_eq!(
        nl_after_lut.yielded_outputs,
        vec!["DP-1".to_owned()],
        "DP-1 must appear in yielded_outputs after gamma LUT upload"
    );
    assert!(
        yielded_snap
            .outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 summary")
            .gamma_controlled
    );
    assert!(
        !yielded_snap
            .outputs
            .iter()
            .find(|o| o.name == "HDMI-A-1")
            .expect("HDMI-A-1 summary")
            .gamma_controlled
    );

    let dp1_plan = state.resolve_output_color_policy_for_night_light(dp1_id, false);
    let hdmi_plan = state.resolve_output_color_policy_for_night_light(hdmi_id, false);
    assert!(
        dp1_plan.shader_ctm.is_none() && dp1_plan.ctm_matrix.is_identity(),
        "DP-1 Night Light must yield while gamma control LUT is active"
    );
    assert!(
        hdmi_plan.shader_ctm.is_some(),
        "HDMI-A-1 must remain warm while only DP-1 is gamma controlled"
    );

    // Destroy the gamma control handle and assert DP-1 resumes Night Light automatically.
    let _ = conn
        .backend()
        .send_request(
            Message {
                sender_id: ctrl_id,
                opcode: 1, // destroy
                args: vec![].into(),
            },
            None,
            None,
        )
        .expect("destroy gamma control");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 4);

    let resumed_snap = state.compositor_snapshot();
    let nl_resumed = resumed_snap.night_light.expect("night_light snapshot");
    assert!(
        nl_resumed.yielded_outputs.is_empty(),
        "DP-1 must clear from yielded_outputs after destroy, got {:?}",
        nl_resumed.yielded_outputs
    );
    assert!(
        !resumed_snap
            .outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 summary")
            .gamma_controlled
    );
    let resume_ids = state.gamma_control.take_night_light_resume_needed();
    assert!(
        resume_ids.contains(&dp1_id),
        "gamma_control must flag DP-1 for Night Light resumption"
    );
    let dp1_resumed_plan = state.resolve_output_color_policy_for_night_light(dp1_id, false);
    assert!(
        dp1_resumed_plan.shader_ctm.is_some(),
        "DP-1 must resume warm 3400K Night Light automatically after gamma control release"
    );
}

// ============================================================================
// Test 5: Stage B llvmpipe Rotated 90° + 1.5x Scaled + Blur + Shader CTM Pixels
// ============================================================================

#[derive(Clone)]
struct FrostedPanelModel {
    bg: Color,
    label: &'static str,
}

fn frosted_panel_view(model: &FrostedPanelModel, _: &mut Cx<FrostedPanelModel>) -> El {
    col().w_full().h_full().fill(model.bg).child(
        el().w_full().h(24.0).child(
            text(model.label)
                .font(TextStyle::new(14.0, 700.0))
                .color(Color::WHITE),
        ),
    )
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn stage_b_llvmpipe_rotated_scaled_blur_and_shader_ctm_pixels() {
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
    let phys_w = 960_u32;
    let phys_h = 720_u32;
    let (mut display, mut state) = create_headless_compositor(Size::new(960, 720), "test5");
    let mut rotated_out = OutputSummary {
        name: "DP-1".to_owned(),
        width: phys_w,
        height: phys_h,
        refresh_mhz: 60_000,
        scale_120: 180, // 1.5x
        focused: true,
        transform: 1, // 90 deg CCW
        enabled: true,
        active_workspace: 1,
        ..OutputSummary::default()
    };
    rotated_out.available_modes.push(OutputModeSummary {
        width: phys_w,
        height: phys_h,
        refresh_mhz: 60_000,
    });
    state.configure_primary_output(rotated_out);
    let output_id = state.primary_output().expect("primary output").id;

    // 1. Connect a Wayland app client with two floating windows in portrait logical 480x640 space:
    //    - Top window:    logical (20, 20, 440, 260)  cool blue-white RGBA [200, 210, 255, 255]
    //    - Bottom window: logical (20, 300, 440, 300) bright emerald  RGBA [ 40, 220, 120, 255]
    let (app_srv, app_cli) = UnixStream::pair().expect("app socketpair");
    let _app_handle = display
        .handle()
        .insert_client(app_srv, Arc::new(ClientState::default()))
        .expect("insert app client");
    let app_conn = Connection::from_socket(app_cli).expect("app connection");
    let mut app_queue: EventQueue<FractionalAppClient> = app_conn.new_event_queue();
    let app_qh = app_queue.handle();
    let mut app = FractionalAppClient::default();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
        4,
    );

    let comp = app.compositor.as_ref().expect("wl_compositor").clone();
    let shm = app.shm.as_ref().expect("wl_shm").clone();
    let wm_base = app.wm_base.as_ref().expect("xdg_wm_base").clone();

    let surf_top = comp.create_surface(&app_qh, ());
    let xdg_top = wm_base.get_xdg_surface(&surf_top, &app_qh, ());
    let _top_tl = xdg_top.get_toplevel(&app_qh, ());
    surf_top.commit();

    let surf_bot = comp.create_surface(&app_qh, ());
    let xdg_bot = wm_base.get_xdg_surface(&surf_bot, &app_qh, ());
    let _bot_tl = xdg_bot.get_toplevel(&app_qh, ());
    surf_bot.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
        4,
    );

    // wl_shm Argb8888 is little-endian BGRA bytes:
    // Top window: RGBA(200, 210, 255, 255) -> BGRA [255, 210, 200, 255]
    // Bottom window: RGBA(40, 220, 120, 255) -> BGRA [120, 220, 40, 255]
    let (_pool_top, buf_top, _file_top) =
        create_solid_shm_buffer(&shm, &app_qh, 440, 260, [255, 210, 200, 255]);
    surf_top.attach(Some(&buf_top), 0, 0);
    surf_top.damage_buffer(0, 0, 440, 260);
    surf_top.commit();

    let (_pool_bot, buf_bot, _file_bot) =
        create_solid_shm_buffer(&shm, &app_qh, 440, 300, [120, 220, 40, 255]);
    surf_bot.attach(Some(&buf_bot), 0, 0);
    surf_bot.damage_buffer(0, 0, 440, 300);
    surf_bot.commit();
    pump_client(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
        4,
    );

    let mut win_ids: Vec<_> = state.windows.keys().copied().collect();
    win_ids.sort_by_key(|id| id.0);
    assert_eq!(win_ids.len(), 2, "both test windows must be mapped");
    let top_id = win_ids[0];
    let bot_id = win_ids[1];

    state.dispatch(Action::ToggleFloating { id: top_id });
    state.dispatch(Action::SetFloatingRect {
        id: top_id,
        rect: Rect::new(20.0, 20.0, 440.0, 260.0),
    });
    state.dispatch(Action::ToggleFloating { id: bot_id });
    state.dispatch(Action::SetFloatingRect {
        id: bot_id,
        rect: Rect::new(20.0, 300.0, 440.0, 300.0),
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // 2. Mount a translucent frosted-glass shell panel spanning the top/bottom window boundary
    //    at logical (120, 240, 240, 120) with `blur_px = 12`.
    let (sh_srv, sh_cli) = UnixStream::pair().expect("shell socketpair");
    let _sh_handle = display
        .handle()
        .insert_client(sh_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert shell client");
    let sh_conn = Connection::from_socket(sh_cli).expect("shell connection");
    let mut sh_queue: EventQueue<MultiOutputShellClient> = sh_conn.new_event_queue();
    let sh_qh = sh_queue.handle();
    let mut sh_data = MultiOutputShellClient::default();
    let _sh_reg = sh_conn.display().get_registry(&sh_qh, ());
    pump_client(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_data,
        4,
    );

    let panel_surf = sh_data
        .compositor
        .as_ref()
        .expect("shell wl_compositor")
        .create_surface(&sh_qh, ());
    let panel_proxy = sh_data
        .manager
        .as_ref()
        .expect("shell manager")
        .create_panel(
            &panel_surf,
            None,
            PanelRole::Panel,
            PanelLayer::Top,
            "frosted-test-panel".to_owned(),
            &sh_qh,
            "frosted-test-panel".to_owned(),
        );
    let ring_layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer =
        ShmRingWriter::create("frosted-test-panel", ring_layout).expect("create ShmRingWriter");
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel_proxy.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring byte_size fits u32"),
    );
    panel_proxy.set_geometry(120, 240, 240, 120);
    panel_proxy.set_exclusive_zone(Edge::None, 0);
    panel_proxy.set_visible(1);

    let mut panel_rt = Runtime::new(
        FrostedPanelModel {
            bg: Color::p3a(1.0, 1.0, 1.0, 0.35),
            label: "Frost",
        },
        frosted_panel_view,
        (240.0, 120.0),
        Env::new(true, 1.5),
    );
    panel_rt.set_font_smoothing(FontSmoothing::Off);
    panel_rt.set_transparent(true);
    let _ = panel_rt.frame(0.0);
    let inst_bytes: &[u8] = bytemuck::cast_slice(panel_rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let atlas_w = rune::text::ATLAS_SIZE;
    let atlas_h =
        u32::try_from(panel_rt.text.atlas.data.len() / (atlas_w as usize)).expect("atlas_h");
    writer
        .write_slot_atlas_rows(
            0,
            0,
            atlas_h,
            &panel_rt.text.atlas.data[..(atlas_h as usize * atlas_w as usize)],
        )
        .expect("write atlas");
    let glass = PanelGlassSpec {
        blur_px: 12,
        opacity_u8: 90,
    };
    panel_proxy.commit_frame(
        0,
        1,
        inst_count,
        0,
        atlas_h,
        atlas_w,
        atlas_h,
        glass.blur_px,
        u32::from(glass.opacity_u8),
        0,
    );
    pump_client(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_data,
        4,
    );

    // 3. Render offscreen with StageBSceneHost on Vulkan/llvmpipe.
    let mut panel_host = MemfdPanelHost::new_internal_texture(vulkan_ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let _ = scene.sync_window_decorations(
        panel_host.context(),
        panel_host.context_generation(),
        &mut state,
    );

    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("wp03-8-rotated-scaled-ctm-target"),
            size: wgpu::Extent3d {
                width: phys_w,
                height: phys_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let logical_rect = state.primary_output().expect("primary output").logical_rect;
    assert_eq!(logical_rect, Rect::new(0.0, 0.0, 480.0, 640.0));

    // Pass A: Neutral (no CTM) at Rotate90 + 1.5x scale.
    let neutral_spec = OutputRenderTargetSpec {
        output_id,
        logical_rect,
        physical_size: (phys_w, phys_h),
        scale: 1.5,
        transform: OutputTransform::Rotate90,
        mirror_source: None,
        color_matrix: None,
    };
    let report_a = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            neutral_spec,
            StageBRenderOptions {
                include_cursor: false,
                exclude_capture_ui: false,
                only_window: None,
                target_source_key: None,
            },
        )
        .expect("render neutral rotated+scaled frame");
    assert!(
        report_a.blur_stats.blur_passes_executed > 0,
        "frosted panel must execute backdrop blur passes on Rotate90@1.5x"
    );

    let neutral_rgba = readback_texture_rgba(panel_host.context(), &target_tex, phys_w, phys_h)
        .expect("readback neutral frame");

    // Sample interior of top window at logical (100, 120):
    // CCW Rotate90 @ 1.5x -> px = 120 * 1.5 = 180, py = 720 - 100 * 1.5 = 570.
    let top_neutral = pixel_at(&neutral_rgba, phys_w, 180, 570);
    assert!(
        top_neutral[2] > top_neutral[0] + 30 && top_neutral[2] > 235,
        "logical top window (cool blue-white) must land at rotated physical (180, 570), got {top_neutral:?}"
    );

    // Sample interior of bottom window at logical (100, 500):
    // CCW Rotate90 @ 1.5x -> px = 500 * 1.5 = 750, py = 720 - 100 * 1.5 = 570.
    let bot_neutral = pixel_at(&neutral_rgba, phys_w, 750, 570);
    assert!(
        bot_neutral[1] > 190 && bot_neutral[0] < 80,
        "logical bottom window (bright emerald) must land at rotated physical (750, 570), got {bot_neutral:?}"
    );

    // Sample frosted-glass panel over the gap/boundary at logical (240, 290):
    // CCW Rotate90 @ 1.5x -> px = 290 * 1.5 = 435, py = 720 - 240 * 1.5 = 360.
    // Must be visibly composited (brighter than dark background, alpha=255).
    let panel_neutral = pixel_at(&neutral_rgba, phys_w, 435, 360);
    assert_eq!(panel_neutral[3], 255);
    assert!(
        panel_neutral[0] > 40 || panel_neutral[1] > 40 || panel_neutral[2] > 40,
        "frosted panel at rotated physical (435, 360) must render blurred translucent backdrop, got {panel_neutral:?}"
    );

    // Pass B: Same scene with 3400K Night Light shader CTM fallback enabled.
    let warm_ctm = ColorTransformMatrix::from_kelvin(3400);
    let warm_spec = OutputRenderTargetSpec {
        color_matrix: Some(warm_ctm.to_f32_array()),
        ..neutral_spec
    };
    let _report_b = scene
        .render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            warm_spec,
            StageBRenderOptions {
                include_cursor: false,
                exclude_capture_ui: false,
                only_window: None,
                target_source_key: None,
            },
        )
        .expect("render 3400K warm CTM frame");

    let warm_rgba = readback_texture_rgba(panel_host.context(), &target_tex, phys_w, phys_h)
        .expect("readback warm frame");

    let top_warm = pixel_at(&warm_rgba, phys_w, 180, 570);
    assert!(
        top_warm[0] >= top_neutral[0].saturating_sub(5),
        "3400K warm CTM must preserve red channel on top window: neutral={top_neutral:?}, warm={top_warm:?}"
    );
    assert!(
        top_warm[2] + 60 < top_neutral[2],
        "3400K warm CTM must strongly attenuate blue channel on top window: neutral={top_neutral:?}, warm={top_warm:?}"
    );
    assert!(
        top_warm[0] > top_warm[2],
        "cool blue-white window must become warm (R > B) under 3400K shader CTM: warm={top_warm:?}"
    );
}

// ============================================================================
// Test 6: Mirrored Output `wl_output` / `xdg_output` Visibility & Management
// ============================================================================

#[derive(Default)]
struct MirrorObserverOutput {
    proxy: Option<WlOutput>,
    xdg_output: Option<ZxdgOutputV1>,
    name: Option<String>,
    logical_pos: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
}

#[derive(Default)]
struct MirrorObserverClient {
    compositor: Option<WlCompositor>,
    shell_manager: Option<KylverShellManagerV1>,
    xdg_output_mgr: Option<ZxdgOutputManagerV1>,
    wlr_mgr_global: Option<(u32, u32)>,
    outputs: HashMap<u32, MirrorObserverOutput>,
    removed_globals: Vec<u32>,
    closed_panels: Vec<String>,
}

impl MirrorObserverClient {
    fn active_output_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .outputs
            .values()
            .filter_map(|o| o.name.clone())
            .collect();
        names.sort();
        names
    }

    fn find_output(&self, target_name: &str) -> Option<(u32, &MirrorObserverOutput)> {
        self.outputs
            .iter()
            .find(|(_, o)| o.name.as_deref() == Some(target_name))
            .map(|(&gname, o)| (gname, o))
    }
}

impl Dispatch<WlRegistry, ()> for MirrorObserverClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    state.shell_manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    let mgr: ZxdgOutputManagerV1 = registry.bind(name, version.min(3), qh, ());
                    for (&global_name, entry) in &mut state.outputs {
                        if entry.xdg_output.is_none()
                            && let Some(ref wl_out) = entry.proxy
                        {
                            entry.xdg_output = Some(mgr.get_xdg_output(wl_out, qh, global_name));
                        }
                    }
                    state.xdg_output_mgr = Some(mgr);
                }
                "zwlr_output_manager_v1" => {
                    state.wlr_mgr_global = Some((name, version));
                }
                "wl_output" => {
                    let out: WlOutput = registry.bind(name, version.min(4), qh, name);
                    let xdg_output = state
                        .xdg_output_mgr
                        .as_ref()
                        .map(|mgr| mgr.get_xdg_output(&out, qh, name));
                    state.outputs.insert(
                        name,
                        MirrorObserverOutput {
                            proxy: Some(out),
                            xdg_output,
                            ..MirrorObserverOutput::default()
                        },
                    );
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.removed_globals.push(name);
                if let Some(removed) = state.outputs.remove(&name) {
                    if let Some(xdg_out) = removed.xdg_output {
                        xdg_out.destroy();
                    }
                    if let Some(wl_out) = removed.proxy
                        && wl_out.version() >= 3
                    {
                        wl_out.release();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for MirrorObserverClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for MirrorObserverClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellManagerV1, ()> for MirrorObserverClient {
    fn event(
        _: &mut Self,
        _: &KylverShellManagerV1,
        _: kylver_shell_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellPanelV1, String> for MirrorObserverClient {
    fn event(
        state: &mut Self,
        _: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        panel_id: &String,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, kylver_shell_panel_v1::Event::Closed) {
            state.closed_panels.push(panel_id.clone());
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for MirrorObserverClient {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: zxdg_output_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for MirrorObserverClient {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.get_mut(global_name)
        {
            entry.name = Some(name);
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for MirrorObserverClient {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.outputs.get_mut(global_name) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                entry.logical_pos = Some((x, y));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.logical_size = Some((width, height));
            }
            zxdg_output_v1::Event::Name { name } if entry.name.is_none() => {
                entry.name = Some(name);
            }
            _ => {}
        }
    }
}

fn ipc_list_monitors(
    ipc_server: &mut IpcServer,
    socket_path: &std::path::Path,
    state: &mut KylverState,
) -> Vec<OutputSummary> {
    let sock_for_thread = socket_path.to_path_buf();
    let client_thread = thread::spawn(move || {
        send_request(
            &sock_for_thread,
            &ControlRequest::Monitor {
                command: MonitorCommand::List,
            },
        )
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while !client_thread.is_finished() && Instant::now() < deadline {
        let _ = ipc_server.poll(state);
        thread::sleep(Duration::from_millis(5));
    }
    let response = client_thread
        .join()
        .expect("IPC client thread join")
        .expect("IPC monitor list response");
    match response {
        ControlResponse::Ok {
            data: Some(data), ..
        } => serde_json::from_value(data).expect("deserialize monitor list outputs"),
        other => panic!("unexpected ControlRequest::Monitor List response: {other:?}"),
    }
}

#[test]
fn mirrored_output_hides_wl_output_global_while_preserving_management_and_restores_on_unmirror_or_source_loss()
 {
    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let ipc_socket_path = tmp.path().join("kylver-mirror-test.sock");

    let (mut display, mut state) = create_headless_compositor(Size::new(2560, 1440), "mirror");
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
    let conn = Connection::from_socket(client_sock).expect("Wayland connection");
    let mut queue: EventQueue<MirrorObserverClient> = conn.new_event_queue();
    let qh = queue.handle();
    let mut obs = MirrorObserverClient::default();
    let registry = conn.display().get_registry(&qh, ());
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    // Bind `zwlr_output_manager_v1` on the same connection to inspect management heads.
    let (mgr_name, mgr_ver) = obs
        .wlr_mgr_global
        .expect("zwlr_output_manager_v1 must be advertised");
    let wlr_log = Arc::new(Mutex::new(WlrManagerLog::default()));
    let _mgr_id = conn
        .backend()
        .send_request(
            Message {
                sender_id: registry.id(),
                opcode: 0, // wl_registry::bind
                args: vec![
                    Argument::Uint(mgr_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_output_manager_v1").expect("cstring"),
                    ))),
                    Argument::Uint(mgr_ver.min(4)),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(WlrManagerObjData {
                log: Arc::clone(&wlr_log),
            })),
            Some((ServerMgr::interface(), mgr_ver.min(4))),
        )
        .expect("bind zwlr_output_manager_v1");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    // 1. Mirrored HDMI-A-1 MUST NOT be advertised as a separate `wl_output` / `zxdg_output_v1`,
    //    so Wayland clients see ONLY independent DP-1 (2048x1152 at 0,0).
    assert_eq!(
        obs.active_output_names(),
        vec!["DP-1".to_owned()],
        "clients must only see independent wl_output DP-1 while HDMI-A-1 mirrors DP-1"
    );
    let (_, dp1_entry) = obs.find_output("DP-1").expect("DP-1 wl_output");
    assert_eq!(dp1_entry.logical_pos, Some((0, 0)));
    assert_eq!(dp1_entry.logical_size, Some((2048, 1152)));

    // Management interfaces (`zwlr_output_management_v1` and IPC `Monitor::List` / Settings)
    // MUST STILL expose HDMI-A-1 with its `mirror_of` metadata so users can manage/unmirror it!
    {
        let log = wlr_log.lock().expect("wlr_log");
        let mut head_names: Vec<String> = log.heads.values().map(|h| h.name.clone()).collect();
        head_names.sort();
        assert_eq!(
            head_names,
            vec!["DP-1".to_owned(), "HDMI-A-1".to_owned()],
            "zwlr_output_management_v1 must still list mirrored HDMI-A-1"
        );
    }
    let ipc_initial = ipc_list_monitors(&mut ipc_server, &ipc_socket_path, &mut state);
    let hdmi_ipc = ipc_initial
        .iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 must remain visible in IPC monitor list");
    assert_eq!(hdmi_ipc.mirror_of.as_deref(), Some("DP-1"));
    assert!(hdmi_ipc.enabled);

    // 2. Unmirror HDMI-A-1 -> immediately publishes its `wl_output` + `zxdg_output_v1` global.
    state
        .apply_monitor_set(
            "HDMI-A-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(String::new()),
            None,
            None,
            None,
        )
        .expect("unmirror HDMI-A-1");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    assert_eq!(
        obs.active_output_names(),
        vec!["DP-1".to_owned(), "HDMI-A-1".to_owned()],
        "unmirroring HDMI-A-1 must immediately restore its wl_output global"
    );
    let (hdmi_global_name, hdmi_entry) = obs.find_output("HDMI-A-1").expect("HDMI-A-1 wl_output");
    assert_eq!(hdmi_entry.logical_pos, Some((2048, 0)));
    assert_eq!(hdmi_entry.logical_size, Some((1920, 1080)));
    let hdmi_wl_out = hdmi_entry.proxy.as_ref().expect("HDMI-A-1 proxy").clone();
    let dp1_wl_out = obs
        .find_output("DP-1")
        .and_then(|(_, e)| e.proxy.clone())
        .expect("DP-1 proxy");

    // Mount per-output shell bars on both independent outputs.
    let comp = obs.compositor.as_ref().expect("wl_compositor").clone();
    let sm = obs.shell_manager.as_ref().expect("shell manager").clone();
    let bar_dp1_surf = comp.create_surface(&qh, ());
    let _bar_dp1 = sm.create_panel(
        &bar_dp1_surf,
        Some(&dp1_wl_out),
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:DP-1".to_owned(),
        &qh,
        "bar:DP-1".to_owned(),
    );
    let bar_hdmi_surf = comp.create_surface(&qh, ());
    let _bar_hdmi = sm.create_panel(
        &bar_hdmi_surf,
        Some(&hdmi_wl_out),
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:HDMI-A-1".to_owned(),
        &qh,
        "bar:HDMI-A-1".to_owned(),
    );
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 4);

    // 3. Re-mirror HDMI-A-1 onto DP-1 -> withdraws HDMI-A-1's `wl_output` global, closes
    //    `bar:HDMI-A-1` while keeping `bar:DP-1` open, and keeps HDMI-A-1 visible in IPC/wlr-mgmt.
    state
        .apply_monitor_set(
            "HDMI-A-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("DP-1".to_owned()),
            None,
            None,
            None,
        )
        .expect("mirror HDMI-A-1 onto DP-1");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    assert!(
        obs.removed_globals.contains(&hdmi_global_name),
        "re-mirroring HDMI-A-1 must withdraw its wl_output global ({hdmi_global_name}), removed={:?}",
        obs.removed_globals
    );
    assert_eq!(
        obs.active_output_names(),
        vec!["DP-1".to_owned()],
        "Wayland client must only see DP-1 after HDMI-A-1 enters mirror mode"
    );
    assert!(
        obs.closed_panels.iter().any(|p| p == "bar:HDMI-A-1"),
        "bar:HDMI-A-1 must close when HDMI-A-1 enters mirror mode: {:?}",
        obs.closed_panels
    );
    assert!(
        !obs.closed_panels.iter().any(|p| p == "bar:DP-1"),
        "bar:DP-1 must stay open when HDMI-A-1 enters mirror mode"
    );
    let ipc_mirrored = ipc_list_monitors(&mut ipc_server, &ipc_socket_path, &mut state);
    assert_eq!(
        ipc_mirrored
            .iter()
            .find(|o| o.name == "HDMI-A-1")
            .and_then(|o| o.mirror_of.as_deref()),
        Some("DP-1"),
        "IPC monitor list must still report HDMI-A-1 mirroring DP-1"
    );

    // 4. Disconnect mirror source DP-1 -> HDMI-A-1 falls back to independent and immediately
    //    re-publishes its `wl_output` + `zxdg_output_v1` global.
    assert!(state.remove_output(dp1_id).is_some());
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    assert_eq!(
        obs.active_output_names(),
        vec!["HDMI-A-1".to_owned()],
        "disconnecting mirror source DP-1 must restore HDMI-A-1 wl_output global"
    );
    let (_, restored_hdmi) = obs.find_output("HDMI-A-1").expect("restored HDMI-A-1");
    assert_eq!(restored_hdmi.logical_pos, Some((2048, 0)));
    assert_eq!(restored_hdmi.logical_size, Some((1920, 1080)));
    assert_eq!(
        state.outputs.get(hdmi_id).expect("HDMI-A-1").mirror_of,
        None
    );

    // 5. Add DP-2 mirroring HDMI-A-1 and independent DP-3, then DISABLE mirror source HDMI-A-1 ->
    //    DP-2 falls back to independent and immediately publishes its `wl_output` global.
    let mut dp2 = hdmi1_summary();
    dp2.name = "DP-2".to_owned();
    dp2.x = 3968;
    dp2.mirror_of = Some("HDMI-A-1".to_owned());
    let _dp2_id = state.add_output(dp2);

    let mut dp3 = hdmi1_summary();
    dp3.name = "DP-3".to_owned();
    dp3.x = 5888;
    dp3.mirror_of = None;
    let _dp3_id = state.add_output(dp3);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    assert_eq!(
        obs.active_output_names(),
        vec!["DP-3".to_owned(), "HDMI-A-1".to_owned()],
        "DP-2 must not advertise a wl_output global while mirroring HDMI-A-1"
    );

    state
        .apply_monitor_set(
            "HDMI-A-1",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(false),
            None,
            None,
        )
        .expect("disable mirror source HDMI-A-1 while DP-3 remains independent");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut obs, 5);

    assert_eq!(
        obs.active_output_names(),
        vec!["DP-2".to_owned(), "DP-3".to_owned()],
        "disabling mirror source HDMI-A-1 must promote DP-2 and immediately advertise its wl_output global"
    );
}

// ============================================================================
// Test 8 (#156): Re-enabling or unmirroring an output never emits wl_output or
// wl_surface.enter/leave events on an unreleased wl_output bound to a retired global
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum DeadOutputTraceEvent {
    GlobalRemove(u32),
    OutputEvent {
        global_name: u32,
        kind: &'static str,
    },
    SurfaceEnter {
        global_name: u32,
    },
    SurfaceLeave {
        global_name: u32,
    },
}

#[derive(Default)]
struct DeadOutputTraceClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    /// Keep every bound `WlOutput` alive (intentionally never calling `.release()` on
    /// `global_remove`, simulating a busy sctk client or same-turn disable+enable).
    bound_outputs: Vec<(u32, WlOutput)>,
    global_by_proxy: HashMap<ClientObjectId, u32>,
    name_by_global: HashMap<u32, String>,
    trace: Vec<DeadOutputTraceEvent>,
    pending_configure: Option<u32>,
}

impl DeadOutputTraceClient {
    fn latest_global_for_name(&self, name: &str) -> Option<u32> {
        self.bound_outputs.iter().rev().find_map(|(global, _)| {
            self.name_by_global
                .get(global)
                .filter(|n| n.as_str() == name)
                .map(|_| *global)
        })
    }

    fn assert_no_events_after_global_remove(&self, removed_global: u32, context: &str) {
        let remove_pos = self
            .trace
            .iter()
            .position(|ev| *ev == DeadOutputTraceEvent::GlobalRemove(removed_global))
            .unwrap_or_else(|| {
                panic!(
                    "{context}: expected wl_registry.global_remove({removed_global}), trace={:?}",
                    self.trace
                )
            });
        let violations: Vec<&DeadOutputTraceEvent> = self.trace[remove_pos + 1..]
            .iter()
            .filter(|ev| match ev {
                DeadOutputTraceEvent::OutputEvent { global_name, .. }
                | DeadOutputTraceEvent::SurfaceEnter { global_name }
                | DeadOutputTraceEvent::SurfaceLeave { global_name } => {
                    *global_name == removed_global
                }
                DeadOutputTraceEvent::GlobalRemove(_) => false,
            })
            .collect();
        assert!(
            violations.is_empty(),
            "{context}: received events for removed wl_output global {removed_global} after global_remove: {violations:?}\nfull trace: {:?}",
            self.trace
        );
    }
}

impl Dispatch<WlRegistry, ()> for DeadOutputTraceClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_output" => {
                    let proxy: WlOutput = registry.bind(name, version.min(4), qh, name);
                    state.global_by_proxy.insert(proxy.id(), name);
                    state.bound_outputs.push((name, proxy));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                // Intentionally do NOT release the old `WlOutput` proxy so any server-side
                // reuse of the old Smithay `Output` immediately shows up in `state.trace`.
                state.trace.push(DeadOutputTraceEvent::GlobalRemove(name));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for DeadOutputTraceClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for DeadOutputTraceClient {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let kind = match event {
            wl_output::Event::Geometry { .. } => "geometry",
            wl_output::Event::Mode { .. } => "mode",
            wl_output::Event::Done => "done",
            wl_output::Event::Scale { .. } => "scale",
            wl_output::Event::Name { name } => {
                state.name_by_global.insert(global_name, name);
                "name"
            }
            wl_output::Event::Description { .. } => "description",
            _ => "other",
        };
        state
            .trace
            .push(DeadOutputTraceEvent::OutputEvent { global_name, kind });
    }
}

impl Dispatch<WlSurface, ()> for DeadOutputTraceClient {
    fn event(
        state: &mut Self,
        _: &WlSurface,
        event: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(&global_name) = state.global_by_proxy.get(&output.id()) {
                    state
                        .trace
                        .push(DeadOutputTraceEvent::SurfaceEnter { global_name });
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some(&global_name) = state.global_by_proxy.get(&output.id()) {
                    state
                        .trace
                        .push(DeadOutputTraceEvent::SurfaceLeave { global_name });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for DeadOutputTraceClient {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for DeadOutputTraceClient {
    fn event(
        state: &mut Self,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.pending_configure = Some(serial);
            xdg.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for DeadOutputTraceClient {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[test]
fn reenabling_or_unmirroring_output_emits_no_events_on_removed_wl_output_global() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-issue-156-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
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

    let conn = Connection::from_socket(client_sock).expect("connect");
    let mut queue = conn.new_event_queue::<DeadOutputTraceClient>();
    let qh = queue.handle();
    let mut client = DeadOutputTraceClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    let g1 = client
        .latest_global_for_name("HDMI-A-8")
        .expect("initial HDMI-A-8 wl_output global");

    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _top = xdg.get_toplevel(&qh, ());
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    let win_id = *state.windows.keys().next().expect("mapped toplevel");
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: hdmi_id,
    });
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);
    assert!(
        client
            .trace
            .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g1 }),
        "surface must initially enter HDMI-A-8 global {g1}: {:?}",
        client.trace
    );

    // (a) Disable + re-enable in the SAME turn (before client reads or releases old wl_output).
    client.trace.clear();
    let mut hdmi_disabled = hdmi_summary.clone();
    hdmi_disabled.enabled = false;
    state
        .reconfigure_output(hdmi_id, hdmi_disabled.clone())
        .expect("disable HDMI-A-8");
    state
        .reconfigure_output(hdmi_id, hdmi_summary.clone())
        .expect("re-enable HDMI-A-8 in same turn");
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: hdmi_id,
    });
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 6);

    client.assert_no_events_after_global_remove(g1, "same-turn disable+re-enable");
    let g2 = client
        .latest_global_for_name("HDMI-A-8")
        .expect("new HDMI-A-8 global after same-turn re-enable");
    assert_ne!(
        g2, g1,
        "re-enabled output must advertise a new wl_output global"
    );
    assert!(
        client
            .trace
            .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g2 }),
        "surface must enter new HDMI-A-8 global {g2}: {:?}",
        client.trace
    );

    // (b) Disable, flush to client (without releasing g2), then re-enable in a LATER turn.
    client.trace.clear();
    state
        .reconfigure_output(hdmi_id, hdmi_disabled)
        .expect("disable HDMI-A-8");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);
    client.assert_no_events_after_global_remove(g2, "disable phase before later re-enable");
    assert!(
        client
            .trace
            .contains(&DeadOutputTraceEvent::SurfaceLeave { global_name: g2 }),
        "disabling output must emit wl_surface.leave for {g2} before global_remove: {:?}",
        client.trace
    );

    state
        .reconfigure_output(hdmi_id, hdmi_summary.clone())
        .expect("re-enable HDMI-A-8 later");
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: hdmi_id,
    });
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 6);

    client.assert_no_events_after_global_remove(g2, "later-turn re-enable without release");
    assert!(
        !client.trace.iter().any(|ev| match ev {
            DeadOutputTraceEvent::OutputEvent { global_name, .. }
            | DeadOutputTraceEvent::SurfaceEnter { global_name }
            | DeadOutputTraceEvent::SurfaceLeave { global_name } => *global_name == g1,
            DeadOutputTraceEvent::GlobalRemove(_) => false,
        }),
        "removed global {g1} must stay completely silent on later re-enable: {:?}",
        client.trace
    );
    let g3 = client
        .latest_global_for_name("HDMI-A-8")
        .expect("new HDMI-A-8 global after later re-enable");
    assert_ne!(g3, g2);
    assert!(
        client
            .trace
            .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g3 }),
        "surface must enter new HDMI-A-8 global {g3}: {:?}",
        client.trace
    );

    // (c) Enter mirror mode, flush (without releasing g3), then exit mirror mode.
    client.trace.clear();
    let mut hdmi_mirrored = hdmi_summary.clone();
    hdmi_mirrored.mirror_of = Some("kylver-0".to_owned());
    state
        .reconfigure_output(hdmi_id, hdmi_mirrored)
        .expect("mirror HDMI-A-8 onto kylver-0");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);
    client.assert_no_events_after_global_remove(g3, "entering mirror mode");

    state
        .reconfigure_output(hdmi_id, hdmi_summary)
        .expect("unmirror HDMI-A-8");
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: hdmi_id,
    });
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 6);

    client.assert_no_events_after_global_remove(g3, "exiting mirror mode without release");
    let g4 = client
        .latest_global_for_name("HDMI-A-8")
        .expect("new HDMI-A-8 global after unmirror");
    assert_ne!(g4, g3);
    assert!(
        client
            .trace
            .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g4 }),
        "surface must enter new HDMI-A-8 global {g4} after unmirror: {:?}",
        client.trace
    );

    // (d) Enter mirror mode onto a third output DP-3, then remove DP-3 so HDMI-A-8 is
    //     automatically unmirrored via `OutputRegistry::remove_output`: g4 must stay silent after
    //     its global_remove and HDMI-A-8 must publish a fresh global g5.
    let dp3_summary = OutputSummary {
        name: "DP-3".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        x: 3520,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    };
    let dp3_id = state.add_output(dp3_summary);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    client.trace.clear();
    let hdmi_mirror_dp3 = OutputSummary {
        name: "HDMI-A-8".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        x: 1600,
        y: 0,
        enabled: true,
        mirror_of: Some("DP-3".to_owned()),
        ..OutputSummary::default()
    };
    state
        .reconfigure_output(hdmi_id, hdmi_mirror_dp3)
        .expect("mirror HDMI-A-8 onto DP-3");
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);
    client.assert_no_events_after_global_remove(g4, "mirroring HDMI-A-8 onto DP-3");

    assert!(state.remove_output(dp3_id).is_some());
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: hdmi_id,
    });
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 6);

    client.assert_no_events_after_global_remove(g4, "auto-unmirror via mirror-source removal");
    let g5 = client
        .latest_global_for_name("HDMI-A-8")
        .expect("new HDMI-A-8 global after mirror-source removal");
    assert_ne!(g5, g4);
    assert!(
        client
            .trace
            .contains(&DeadOutputTraceEvent::SurfaceEnter { global_name: g5 }),
        "surface must enter new HDMI-A-8 global {g5} after mirror-source removal: {:?}",
        client.trace
    );
}

// ============================================================================
// Test 9 (#167): Off-screen scroll columns and overhanging floating windows
// never enter neighbouring outputs or adopt their preferred scale
// ============================================================================

#[derive(Default)]
struct PerSurfaceScaleRecord {
    entered: Vec<String>,
    left: Vec<String>,
    preferred_scales: Vec<u32>,
    preferred_buffer_scales: Vec<i32>,
}

#[derive(Default)]
struct MultiWindowScaleClient {
    compositor: Option<WlCompositor>,
    wm_base: Option<XdgWmBase>,
    fractional_mgr: Option<WpFractionalScaleManagerV1>,
    output_names: HashMap<ClientObjectId, String>,
    surfaces: HashMap<usize, PerSurfaceScaleRecord>,
}

impl Dispatch<WlRegistry, ()> for MultiWindowScaleClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    let _out: WlOutput = registry.bind(name, version.min(4), qh, ());
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for MultiWindowScaleClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, ()> for MultiWindowScaleClient {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.insert(proxy.id(), name);
        }
    }
}

impl Dispatch<WpFractionalScaleManagerV1, ()> for MultiWindowScaleClient {
    fn event(
        _: &mut Self,
        _: &WpFractionalScaleManagerV1,
        _: wp_fractional_scale_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, usize> for MultiWindowScaleClient {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state
                .surfaces
                .entry(idx)
                .or_default()
                .preferred_scales
                .push(scale);
        }
    }
}

impl Dispatch<WlSurface, usize> for MultiWindowScaleClient {
    fn event(
        state: &mut Self,
        _: &WlSurface,
        event: wl_surface::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let rec = state.surfaces.entry(idx).or_default();
        match event {
            wl_surface::Event::Enter { output } => {
                if let Some(name) = state.output_names.get(&output.id()).cloned() {
                    rec.entered.push(name);
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some(name) = state.output_names.get(&output.id()).cloned() {
                    rec.left.push(name);
                }
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                rec.preferred_buffer_scales.push(factor);
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for MultiWindowScaleClient {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for MultiWindowScaleClient {
    fn event(
        _: &mut Self,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for MultiWindowScaleClient {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[test]
fn offscreen_scroll_columns_and_overhanging_floating_windows_do_not_enter_neighbour_output() {
    use kylver_compositor::state::SurfaceOutputState;
    use smithay::wayland::compositor::with_states;

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-issue-167-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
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

    let conn = Connection::from_socket(client_sock).expect("connect");
    let mut queue = conn.new_event_queue::<MultiWindowScaleClient>();
    let qh = queue.handle();
    let mut client = MultiWindowScaleClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_mgr
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    // (a) Map 4 windows on output A (1600x900 @ 1.0x) in `kylver.scroll` and focus window 2 so
    //     that window 4 extends past x=1600 into output B's logical rect (1600..2880 @ 1.5x).
    let mut handles = Vec::new();
    let mut win_ids = Vec::new();
    for idx in 0..4 {
        let surf = comp.create_surface(&qh, idx);
        let fs = fs_mgr.get_fractional_scale(&surf, &qh, idx);
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 4);
        let wid = state
            .windows
            .keys()
            .copied()
            .find(|id| !win_ids.contains(id))
            .expect("new window registered");
        win_ids.push(wid);
        handles.push((surf, fs, xdg, top));
    }

    state.dispatch(Action::FocusWindow { id: win_ids[1] });
    state.sync_all_window_output_memberships();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    // Confirm the layout genuinely placed at least one column overhanging into output B's rect.
    let overhanging_scroll_col = win_ids.iter().any(|&wid| {
        let r = state
            .core
            .window(wid)
            .expect("window state")
            .desired_pose
            .rect;
        r.x + r.width > 1600.0
    });
    assert!(
        overhanging_scroll_col,
        "expected at least one kylver.scroll column to overhang past x=1600 into DP-2's logical rect"
    );

    // Every scroll column owned by output A must enter ONLY output A and keep scale 120 (1.0x).
    for (idx, &wid) in win_ids.iter().enumerate() {
        let wl = state
            .windows
            .get(&wid)
            .and_then(|w| w.wl_surface())
            .expect("window wl_surface");
        let (entered, scale_120) = with_states(&wl, |states| {
            let lock = states
                .data_map
                .get::<Mutex<SurfaceOutputState>>()
                .expect("SurfaceOutputState");
            let guard = lock.lock().expect("lock");
            (guard.entered.clone(), guard.last_scale_120)
        });
        assert_eq!(
            entered,
            vec![out_a],
            "scroll column {idx} (rect={:?}) must enter ONLY output A ({out_a:?}), not neighbour output B ({out_b:?})",
            state.core.window(wid).map(|w| w.desired_pose.rect)
        );
        assert_eq!(
            scale_120, 120,
            "scroll column {idx} must keep preferred scale 120 (1.0x), not DP-2's 180 (1.5x)"
        );

        let rec = client.surfaces.get(&idx).expect("client surface record");
        assert!(
            !rec.entered.iter().any(|n| n == "DP-2"),
            "scroll column {idx} must never receive wl_surface.enter(DP-2): {:?}",
            rec.entered
        );
        assert_eq!(
            rec.preferred_scales.last().copied(),
            Some(120),
            "scroll column {idx} client fractional scale must stay 120: {:?}",
            rec.preferred_scales
        );
    }

    // (b) Floating window on output A overhanging into output B's logical rect must ALSO stay on
    //     output A at scale 120 (1.0x).
    let float_idx = 0;
    let float_win = win_ids[float_idx];
    state.dispatch(Action::ToggleFloating { id: float_win });
    state.dispatch(Action::SetFloatingRect {
        id: float_win,
        rect: Rect::new(1300.0, 100.0, 600.0, 400.0),
    });
    state.sync_all_window_output_memberships();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    let float_rect = state
        .core
        .window(float_win)
        .expect("floating window")
        .desired_pose
        .rect;
    assert!(
        float_rect.x + float_rect.width > 1600.0,
        "floating window must overhang into output B's logical rect: {float_rect:?}"
    );
    let float_wl = state
        .windows
        .get(&float_win)
        .and_then(|w| w.wl_surface())
        .expect("floating wl_surface");
    let (float_entered, float_scale) = with_states(&float_wl, |states| {
        let lock = states
            .data_map
            .get::<Mutex<SurfaceOutputState>>()
            .expect("SurfaceOutputState");
        let guard = lock.lock().expect("lock");
        (guard.entered.clone(), guard.last_scale_120)
    });
    assert_eq!(
        float_entered,
        vec![out_a],
        "overhanging floating window on output A must enter ONLY output A"
    );
    assert_eq!(
        float_scale, 120,
        "overhanging floating window on output A must keep preferred scale 120"
    );
    let float_rec = client
        .surfaces
        .get(&float_idx)
        .expect("floating client record");
    assert!(
        !float_rec.entered.iter().any(|n| n == "DP-2"),
        "overhanging floating window must not receive wl_surface.enter(DP-2): {:?}",
        float_rec.entered
    );
    assert_eq!(
        float_rec.preferred_scales.last().copied(),
        Some(120),
        "overhanging floating window must keep preferred scale 120: {:?}",
        float_rec.preferred_scales
    );

    // (c) Moving the window to output B must leave output A, enter output B, and update preferred
    //     scale to 180 (1.5x) / preferred_buffer_scale 2.
    state.dispatch(Action::MoveWindowToOutput {
        window: float_win,
        output: out_b,
    });
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut client, 5);

    let (moved_entered, moved_scale) = with_states(&float_wl, |states| {
        let lock = states
            .data_map
            .get::<Mutex<SurfaceOutputState>>()
            .expect("SurfaceOutputState");
        let guard = lock.lock().expect("lock");
        (guard.entered.clone(), guard.last_scale_120)
    });
    assert_eq!(
        moved_entered,
        vec![out_b],
        "moved window must enter ONLY output B"
    );
    assert_eq!(
        moved_scale, 180,
        "moved window must adopt output B's preferred scale 180 (1.5x)"
    );
    let moved_rec = client
        .surfaces
        .get(&float_idx)
        .expect("moved client record");
    assert!(
        moved_rec.left.iter().any(|n| n == "kylver-0"),
        "moving window to DP-2 must emit wl_surface.leave(kylver-0): {:?}",
        moved_rec.left
    );
    assert!(
        moved_rec.entered.iter().any(|n| n == "DP-2"),
        "moving window to DP-2 must emit wl_surface.enter(DP-2): {:?}",
        moved_rec.entered
    );
    assert_eq!(
        moved_rec.preferred_scales.last().copied(),
        Some(180),
        "moving window to DP-2 must update fractional scale to 180: {:?}",
        moved_rec.preferred_scales
    );
    assert_eq!(
        moved_rec.preferred_buffer_scales.last().copied(),
        Some(2),
        "moving window to DP-2 must update preferred_buffer_scale to 2: {:?}",
        moved_rec.preferred_buffer_scales
    );

    drop(handles);
}

// ============================================================================
// Test 11: XWayland Per-Output Native `zxdg_output_v1` & Coordinate Mapping (#169)
// ============================================================================

#[test]
fn xwayland_native_xdg_output_single_4k_fractional_and_mixed_scale_multi_output() {
    use kylver_compositor::xwayland::XWaylandScaleMode;

    let make_summary =
        |name: &str, x: i32, y: i32, width: u32, height: u32, scale_120: u32| OutputSummary {
            name: name.to_owned(),
            width,
            height,
            refresh_mhz: 60_000,
            scale_120,
            x,
            y,
            enabled: true,
            ..OutputSummary::default()
        };

    // ------------------------------------------------------------------------
    // Part A: Single 4K output at 1.5x scale (and rotated 90° portrait)
    // ------------------------------------------------------------------------
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-xwayland-native-single-test".to_owned(),
        Size::new(2560, 1440),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    assert_eq!(
        state.xwayland_scale_mode,
        XWaylandScaleMode::Native,
        "KylverState must default to XWaylandScaleMode::Native"
    );

    let out_b = state.outputs.primary_output().expect("initial output").id;
    let b_summary = make_summary("DP-1", 0, 0, 3840, 2160, 180);
    state
        .reconfigure_output(out_b, b_summary.clone())
        .expect("configure 4K @ 1.5x");

    // Connect a regular Wayland client AND an XWayland client.
    let (wl_srv, wl_cli) = UnixStream::pair().expect("wl socketpair");
    let _wl_handle = display
        .handle()
        .insert_client(wl_srv, Arc::new(ClientState::default()))
        .expect("insert regular wl client");
    let wl_conn = Connection::from_socket(wl_cli).expect("wl conn");
    let mut wl_queue: EventQueue<MirrorObserverClient> = wl_conn.new_event_queue();
    let wl_qh = wl_queue.handle();
    let mut wl_obs = MirrorObserverClient::default();
    let _wl_reg = wl_conn.display().get_registry(&wl_qh, ());

    let (xw_srv, xw_cli) = UnixStream::pair().expect("xw socketpair");
    let xw_handle = display
        .handle()
        .insert_client(xw_srv, Arc::new(ClientState::default()))
        .expect("insert mock xwayland client");
    state.xwayland_client = Some(xw_handle);
    state.sync_xwayland_scale();
    let xw_conn = Connection::from_socket(xw_cli).expect("xw conn");
    let mut xw_queue: EventQueue<MirrorObserverClient> = xw_conn.new_event_queue();
    let xw_qh = xw_queue.handle();
    let mut xw_obs = MirrorObserverClient::default();
    let _xw_reg = xw_conn.display().get_registry(&xw_qh, ());

    pump_client(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_obs,
        6,
    );
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );

    // Regular Wayland client sees logical 2560x1440; XWayland sees exact native 3840x2160
    // (NOT inflated 5120x2880 and NOT downscaled 2560x1440!).
    let (_, wl_dp1) = wl_obs.find_output("DP-1").expect("wl DP-1");
    assert_eq!(wl_dp1.logical_pos, Some((0, 0)));
    assert_eq!(wl_dp1.logical_size, Some((2560, 1440)));

    let (_, xw_dp1) = xw_obs.find_output("DP-1").expect("xw DP-1");
    assert_eq!(xw_dp1.logical_pos, Some((0, 0)));
    assert_eq!(
        xw_dp1.logical_size,
        Some((3840, 2160)),
        "single 4K @ 1.5x output must report native 3840x2160 to XWayland"
    );

    // Rotate 4K output 90° into portrait: Wayland sees 1440x2560, XWayland sees 2160x3840.
    let mut b_portrait = b_summary.clone();
    b_portrait.transform = 1;
    state
        .reconfigure_output(out_b, b_portrait)
        .expect("rotate 4K output to portrait");
    pump_client(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_obs,
        6,
    );
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );

    let (_, wl_dp1_rot) = wl_obs.find_output("DP-1").expect("wl DP-1 rotated");
    assert_eq!(wl_dp1_rot.logical_size, Some((1440, 2560)));
    let (_, xw_dp1_rot) = xw_obs.find_output("DP-1").expect("xw DP-1 rotated");
    assert_eq!(
        xw_dp1_rot.logical_size,
        Some((2160, 3840)),
        "rotated 4K @ 1.5x portrait output must report native 2160x3840 to XWayland"
    );

    // ------------------------------------------------------------------------
    // Part B: Mixed-scale two-output setup (Issue #169 exact repro)
    //   A (HDMI-A-1) = 1600x900 @ 1.0x at (0, 0)
    //   B (DP-1)     = 3840x2160 @ 1.5x (logical 2560x1440) at (1600, 0)
    // ------------------------------------------------------------------------
    let mut a_summary = make_summary("HDMI-A-1", 0, 0, 1600, 900, 120);
    let out_a = state.add_output(a_summary.clone());

    let mut b_landscape = make_summary("DP-1", 1600, 0, 3840, 2160, 180);
    state
        .reconfigure_output(out_b, b_landscape.clone())
        .expect("place B at (1600, 0)");

    pump_client(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_obs,
        6,
    );
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );

    // Wayland client sees standard logical geometry on both outputs.
    let (_, wl_a) = wl_obs.find_output("HDMI-A-1").expect("wl HDMI-A-1");
    let (_, wl_b) = wl_obs.find_output("DP-1").expect("wl DP-1");
    assert_eq!(wl_a.logical_pos, Some((0, 0)));
    assert_eq!(wl_a.logical_size, Some((1600, 900)));
    assert_eq!(wl_b.logical_pos, Some((1600, 0)));
    assert_eq!(wl_b.logical_size, Some((2560, 1440)));

    // XWayland client sees EACH output's exact native physical resolution, non-overlapping!
    let (_, xw_a) = xw_obs.find_output("HDMI-A-1").expect("xw HDMI-A-1");
    let (_, xw_b) = xw_obs.find_output("DP-1").expect("xw DP-1");
    assert_eq!(xw_a.logical_pos, Some((0, 0)));
    assert_eq!(
        xw_a.logical_size,
        Some((1600, 900)),
        "unscaled output A must report native 1600x900 to XWayland"
    );
    assert_eq!(xw_b.logical_pos, Some((1600, 0)));
    assert_eq!(
        xw_b.logical_size,
        Some((3840, 2160)),
        "scaled 4K output B must report native 3840x2160 to XWayland"
    );

    // Verify per-output fullscreen configure & pointer/scene scale factors on BOTH outputs.
    assert_eq!(
        state.logical_rect_to_x11(Rect::new(0.0, 0.0, 1600.0, 900.0), Some(out_a)),
        smithay::utils::Rectangle::new((0, 0).into(), (1600, 900).into())
    );
    assert_eq!(
        state.logical_rect_to_x11(Rect::new(1600.0, 0.0, 2560.0, 1440.0), Some(out_b)),
        smithay::utils::Rectangle::new((1600, 0).into(), (3840, 2160).into())
    );
    let (sx_a, sy_a) = state.xwayland_scale_for_output(out_a);
    let (sx_b, sy_b) = state.xwayland_scale_for_output(out_b);
    assert!((sx_a - 1.0).abs() < 1e-9 && (sy_a - 1.0).abs() < 1e-9);
    assert!((sx_b - 1.5).abs() < 1e-9 && (sy_b - 1.5).abs() < 1e-9);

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
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );

    let (_, xw_b_left) = xw_obs.find_output("DP-1").expect("xw DP-1 left");
    let (_, xw_a_right) = xw_obs.find_output("HDMI-A-1").expect("xw HDMI-A-1 right");
    assert_eq!(xw_b_left.logical_pos, Some((0, 0)));
    assert_eq!(xw_b_left.logical_size, Some((3840, 2160)));
    assert_eq!(xw_a_right.logical_pos, Some((3840, 0)));
    assert_eq!(xw_a_right.logical_size, Some((1600, 900)));

    // Explicitly opting into legacy Unscaled / Auto modes continues working dynamically.
    state.xwayland_scale_mode = XWaylandScaleMode::Unscaled;
    state.sync_xwayland_scale();
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );
    assert_eq!(
        xw_obs
            .find_output("DP-1")
            .expect("unscaled DP-1")
            .1
            .logical_size,
        Some((2560, 1440))
    );
    assert_eq!(
        xw_obs
            .find_output("HDMI-A-1")
            .expect("unscaled HDMI-A-1")
            .1
            .logical_size,
        Some((1600, 900))
    );

    state.xwayland_scale_mode = XWaylandScaleMode::Auto;
    state.sync_xwayland_scale();
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );
    assert_eq!(
        xw_obs
            .find_output("DP-1")
            .expect("auto DP-1")
            .1
            .logical_size,
        Some((5120, 2880))
    );
    assert_eq!(
        xw_obs
            .find_output("HDMI-A-1")
            .expect("auto HDMI-A-1")
            .1
            .logical_size,
        Some((3200, 1800))
    );

    // Switching back to Native restores exact non-overlapping native physical sizes.
    state.xwayland_scale_mode = XWaylandScaleMode::Native;
    state.sync_xwayland_scale();
    pump_client(
        &mut display,
        &mut state,
        &xw_conn,
        &mut xw_queue,
        &mut xw_obs,
        6,
    );
    assert_eq!(
        xw_obs
            .find_output("DP-1")
            .expect("restored DP-1")
            .1
            .logical_size,
        Some((3840, 2160))
    );
    assert_eq!(
        xw_obs
            .find_output("HDMI-A-1")
            .expect("restored HDMI-A-1")
            .1
            .logical_pos,
        Some((3840, 0))
    );
    assert_eq!(
        xw_obs
            .find_output("HDMI-A-1")
            .expect("restored HDMI-A-1")
            .1
            .logical_size,
        Some((1600, 900))
    );
}
