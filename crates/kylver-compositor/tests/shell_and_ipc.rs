//! Headless integration tests covering:
//! 1. `kylverctl`-compatible control IPC (`kylver_protocol::ipc::send_request`) against `spawn_headless`.
//! 2. `kylver_shell_v1` security (`can_view` blocks untrusted clients), lifecycle (`configure`,
//!    `attach_ring`, `commit_frame` -> `frame_done`, `state_snapshot`, `theme_changed`,
//!    `switch_workspace`, exclusive zones, native seat pointer & exclusive keyboard focus,
//!    seq-matched `shell_command`/`shell_reply` relay, and crash/disconnect cleanup).

use std::{
    collections::HashSet,
    io::Write,
    os::unix::net::UnixStream,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{BackendKind, CompositorConfig, HeadlessHandle, spawn_headless};
use kylver_core::{KeyChord, Size};
use kylver_protocol::{
    ipc::{
        BarAction, CompositorSnapshot, ControlRequest, ControlResponse, DecorationCommand,
        LauncherAction, PanelSummary, ThemeCommand, WallpaperCommand, WindowSummary, send_request,
    },
    shm_ring::{RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use kylver_tokens::SemanticTokens;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{
        wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

struct Harness {
    _tmp: TempDir,
    handle: HeadlessHandle,
}

impl Harness {
    fn start(size: Size) -> Self {
        let tmp = TempDir::new().expect("create temp dir");
        let wayland_sock = tmp.path().join("kylver-wayland.sock");
        let control_sock = tmp.path().join("kylver-control.sock");
        let user_theme_path = tmp.path().join("theme.toml");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let config = CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
            initial_size: size,
            layouts_dir: Some(layouts_dir),
            workflows_dir: Some(workflows_dir),
            control_socket: Some(control_sock),
            user_theme_path: Some(user_theme_path),
            shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
            ..CompositorConfig::default()
        };
        let handle = spawn_headless(config).expect("spawn headless compositor");
        Self { _tmp: tmp, handle }
    }

    fn control_socket(&self) -> &Path {
        self.handle
            .control_socket_path()
            .expect("control socket bound")
    }
}

#[derive(Default)]
struct UntrustedClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    last_configure_size: Option<(i32, i32)>,
    pointer_entered_surface_ids: Vec<wayland_client::backend::ObjectId>,
    current_pointer_surface: Option<wayland_client::backend::ObjectId>,
    pointer_button_count: usize,
    last_pointer_button_serial: Option<u32>,
    keyboard_entered_count: usize,
    keyboard_focused: bool,
    popup_configured_count: usize,
    popup_done_count: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for UntrustedClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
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
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    ));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                        name,
                        version.min(5),
                        qh,
                        (),
                    ));
                }
                "wl_seat" => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for UntrustedClient {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for UntrustedClient {
    fn event(
        _: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for UntrustedClient {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            state.last_configure_size = Some((width, height));
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for UntrustedClient {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => {
                state.keyboard_entered_count += 1;
                state.keyboard_focused = true;
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_focused = false;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for UntrustedClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. } => {
                state.current_pointer_surface = Some(surface.id());
                state.pointer_entered_surface_ids.push(surface.id());
            }
            wl_pointer::Event::Leave { surface, .. }
                if state.current_pointer_surface.as_ref() == Some(&surface.id()) =>
            {
                state.current_pointer_surface = None;
            }
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                state.pointer_button_count += 1;
                state.last_pointer_button_serial = Some(serial);
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for UntrustedClient {
    fn event(
        state: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_popup::Event::Configure { .. } => {
                state.popup_configured_count += 1;
            }
            xdg_popup::Event::PopupDone => {
                state.popup_done_count += 1;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(UntrustedClient: ignore xdg_positioner::XdgPositioner);
wayland_client::delegate_noop!(UntrustedClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(UntrustedClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(UntrustedClient: ignore wl_seat::WlSeat);

#[derive(Default)]
struct TrustedShellClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    manager: Option<KylverShellManagerV1>,
    snapshots: Vec<CompositorSnapshot>,
    theme_payloads: Vec<String>,
    launcher_commands: Vec<(String, String)>,
    bar_commands: Vec<String>,
    capture_commands: Vec<(String, String)>,
    shell_commands: Vec<(u32, String, String, String)>,
    panel_configures: Vec<(u32, u32, u32, u32, String)>,
    frame_dones: Vec<(u32, u32, u32)>,
    pointer_entered_surface_ids: Vec<wayland_client::backend::ObjectId>,
    pointer_enters: Vec<(wayland_client::backend::ObjectId, f64, f64)>,
    current_pointer_surface: Option<wayland_client::backend::ObjectId>,
    pointer_button_count: usize,
    pointer_button_surfaces: Vec<Option<wayland_client::backend::ObjectId>>,
    keyboard_entered_surface_ids: Vec<wayland_client::backend::ObjectId>,
    current_keyboard_surface: Option<wayland_client::backend::ObjectId>,
    keyboard_pressed_keys: Vec<u32>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for TrustedShellClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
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
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    ));
                }
                "wl_seat" => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for TrustedShellClient {
    fn event(
        state: &mut Self,
        _: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_manager_v1::Event::StateSnapshot { json_payload } => {
                let parsed: CompositorSnapshot =
                    serde_json::from_str(&json_payload).expect("valid CompositorSnapshot JSON");
                state.snapshots.push(parsed);
            }
            kylver_shell_manager_v1::Event::StateSnapshotFd { memfd, byte_size } => {
                use std::os::unix::fs::FileExt;
                let file = std::fs::File::from(memfd);
                let mut buf = vec![0_u8; byte_size as usize];
                file.read_exact_at(&mut buf, 0)
                    .expect("read state_snapshot_fd memfd");
                let json_payload = String::from_utf8(buf).expect("valid UTF-8 state_snapshot_fd");
                let parsed: CompositorSnapshot =
                    serde_json::from_str(&json_payload).expect("valid CompositorSnapshot JSON");
                state.snapshots.push(parsed);
            }
            kylver_shell_manager_v1::Event::ThemeChanged { toml_payload } => {
                state.theme_payloads.push(toml_payload);
            }
            kylver_shell_manager_v1::Event::ThemeChangedFd { memfd, byte_size } => {
                use std::os::unix::fs::FileExt;
                let file = std::fs::File::from(memfd);
                let mut buf = vec![0_u8; byte_size as usize];
                file.read_exact_at(&mut buf, 0)
                    .expect("read theme_changed_fd memfd");
                let toml_payload = String::from_utf8(buf).expect("valid UTF-8 theme_changed_fd");
                state.theme_payloads.push(toml_payload);
            }
            kylver_shell_manager_v1::Event::LauncherCommand { action, route } => {
                state.launcher_commands.push((action, route));
            }
            kylver_shell_manager_v1::Event::BarCommand { action } => {
                state.bar_commands.push(action);
            }
            kylver_shell_manager_v1::Event::CaptureCommand { action, args_json } => {
                state.capture_commands.push((action, args_json));
            }
            kylver_shell_manager_v1::Event::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                state.shell_commands.push((seq, target, action, args_json));
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellPanelV1, u32> for TrustedShellClient {
    fn event(
        state: &mut Self,
        _: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_panel_v1::Event::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                state
                    .panel_configures
                    .push((tag, width, height, scale_120, output_name));
            }
            kylver_shell_panel_v1::Event::FrameDone {
                slot_idx,
                frame_seq,
            } => {
                state.frame_dones.push((tag, slot_idx, frame_seq));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for TrustedShellClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                state.current_pointer_surface = Some(surface.id());
                state.pointer_entered_surface_ids.push(surface.id());
                state
                    .pointer_enters
                    .push((surface.id(), surface_x, surface_y));
            }
            wl_pointer::Event::Leave { surface, .. }
                if state.current_pointer_surface.as_ref() == Some(&surface.id()) =>
            {
                state.current_pointer_surface = None;
            }
            wl_pointer::Event::Button {
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                state.pointer_button_count += 1;
                state
                    .pointer_button_surfaces
                    .push(state.current_pointer_surface.clone());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for TrustedShellClient {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                state.current_keyboard_surface = Some(surface.id());
                state.keyboard_entered_surface_ids.push(surface.id());
            }
            wl_keyboard::Event::Leave { surface, .. }
                if state.current_keyboard_surface.as_ref() == Some(&surface.id()) =>
            {
                state.current_keyboard_surface = None;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                state.keyboard_pressed_keys.push(key);
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(TrustedShellClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_seat::WlSeat);

#[track_caller]
fn pump_until<T>(
    queue: &mut EventQueue<T>,
    state: &mut T,
    timeout: Duration,
    mut pred: impl FnMut(&T) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        queue.roundtrip(state).expect("Wayland roundtrip");
        if pred(state) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for expected Wayland event");
}

#[test]
fn control_ipc_drives_status_workspaces_layouts_windows_and_theme() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    // Ping
    let pong = send_request(sock, &ControlRequest::Ping).expect("ping");
    assert_eq!(pong, ControlResponse::ok("pong"));

    // Status
    let status_resp = send_request(sock, &ControlRequest::Status).expect("status");
    let ControlResponse::Ok {
        data: Some(status_val),
        ..
    } = status_resp
    else {
        panic!("expected Ok status payload, got {status_resp:?}");
    };
    let snap: CompositorSnapshot =
        serde_json::from_value(status_val).expect("parse CompositorSnapshot");
    assert_eq!(snap.active_workspace, 1);
    assert_eq!(snap.active_layout, "kylver.master");
    assert!(!snap.shell_connected);
    assert!(snap.windows.is_empty());
    assert_eq!(snap.outputs.len(), 1);
    assert_eq!((snap.outputs[0].width, snap.outputs[0].height), (1280, 720));

    // SwitchWorkspace
    let sw = send_request(sock, &ControlRequest::SwitchWorkspace { id: 3 }).expect("switch ws");
    assert!(sw.is_ok());
    let status_after_ws = send_request(sock, &ControlRequest::Status).expect("status after ws");
    let ControlResponse::Ok {
        data: Some(val), ..
    } = status_after_ws
    else {
        panic!("expected status Ok");
    };
    let snap: CompositorSnapshot = serde_json::from_value(val).expect("snapshot");
    assert_eq!(snap.active_workspace, 3);

    // LayoutList, LayoutGet, LayoutCycle, LayoutSet
    let list_resp = send_request(sock, &ControlRequest::LayoutList).expect("layout list");
    let ControlResponse::Ok {
        data: Some(list_val),
        ..
    } = list_resp
    else {
        panic!("expected layout list");
    };
    let layouts: Vec<String> =
        serde_json::from_value(list_val["layouts"].clone()).expect("layouts array");
    assert!(layouts.contains(&"kylver.master".to_owned()));
    assert!(layouts.contains(&"kylver.dwindle".to_owned()));

    let cycle_resp = send_request(sock, &ControlRequest::LayoutCycle).expect("layout cycle");
    assert!(cycle_resp.is_ok());
    let get_resp = send_request(sock, &ControlRequest::LayoutGet).expect("layout get");
    let ControlResponse::Ok {
        data: Some(get_val),
        ..
    } = get_resp
    else {
        panic!("expected layout get");
    };
    assert_eq!(get_val["active_layout"], "kylver.dwindle");

    let set_resp = send_request(
        sock,
        &ControlRequest::LayoutSet {
            id: "scroll".to_owned(),
        },
    )
    .expect("layout set");
    assert!(set_resp.is_ok());
    let get_resp2 = send_request(sock, &ControlRequest::LayoutGet).expect("layout get 2");
    let ControlResponse::Ok {
        data: Some(get_val2),
        ..
    } = get_resp2
    else {
        panic!("expected layout get 2");
    };
    assert_eq!(get_val2["active_layout"], "kylver.scroll");

    let set_full_resp = send_request(
        sock,
        &ControlRequest::LayoutSet {
            id: "kylver.dwindle".to_owned(),
        },
    )
    .expect("layout set full id");
    assert!(set_full_resp.is_ok());
    let get_resp3 = send_request(sock, &ControlRequest::LayoutGet).expect("layout get 3");
    let ControlResponse::Ok {
        data: Some(get_val3),
        ..
    } = get_resp3
    else {
        panic!("expected layout get 3");
    };
    assert_eq!(get_val3["active_layout"], "kylver.dwindle");

    let set_master_resp = send_request(
        sock,
        &ControlRequest::LayoutSet {
            id: "master".to_owned(),
        },
    )
    .expect("layout set short master");
    assert!(set_master_resp.is_ok());
    let get_resp4 = send_request(sock, &ControlRequest::LayoutGet).expect("layout get 4");
    let ControlResponse::Ok {
        data: Some(get_val4),
        ..
    } = get_resp4
    else {
        panic!("expected layout get 4");
    };
    assert_eq!(get_val4["active_layout"], "kylver.master");

    let bogus_layout = send_request(
        sock,
        &ControlRequest::LayoutSet {
            id: "bogus".to_owned(),
        },
    )
    .expect("bogus layout response");
    assert!(!bogus_layout.is_ok());
    let get_resp5 = send_request(sock, &ControlRequest::LayoutGet).expect("layout get 5");
    let ControlResponse::Ok {
        data: Some(get_val5),
        ..
    } = get_resp5
    else {
        panic!("expected layout get 5");
    };
    assert_eq!(get_val5["active_layout"], "kylver.master");

    // Open a real Wayland client window and verify WindowList & WindowToggleFloat
    let stream = UnixStream::connect(harness.handle.socket_path()).expect("connect client");
    let conn = Connection::from_socket(stream).expect("conn");
    let mut queue = conn.new_event_queue::<UntrustedClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = UntrustedClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");

    let wl_surf = client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg_surf = client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&wl_surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_app_id("org.kylver.test".to_owned());
    toplevel.set_title("Hello Kylver".to_owned());
    wl_surf.commit();
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size.is_some()
    });

    let win_list_resp = send_request(sock, &ControlRequest::WindowList).expect("window list");
    let ControlResponse::Ok {
        data: Some(win_val),
        ..
    } = win_list_resp
    else {
        panic!("expected window list");
    };
    let windows: Vec<WindowSummary> = serde_json::from_value(win_val).expect("parse windows");
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].app_id, "org.kylver.test");
    assert_eq!(windows[0].title, "Hello Kylver");
    assert!(windows[0].focused);
    assert!(!windows[0].floating);

    let toggle_float =
        send_request(sock, &ControlRequest::WindowToggleFloat { id: None }).expect("toggle float");
    assert!(toggle_float.is_ok());
    let win_list_resp2 = send_request(sock, &ControlRequest::WindowList).expect("window list 2");
    let ControlResponse::Ok {
        data: Some(win_val2),
        ..
    } = win_list_resp2
    else {
        panic!("expected window list 2");
    };
    let windows2: Vec<WindowSummary> = serde_json::from_value(win_val2).expect("parse windows 2");
    assert!(windows2[0].floating);

    // Theme Get / Set / Roundness
    let theme_get = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Get,
        },
    )
    .expect("theme get");
    let ControlResponse::Ok {
        data: Some(theme_val),
        ..
    } = theme_get
    else {
        panic!("expected theme get");
    };
    let _: SemanticTokens =
        serde_json::from_value(theme_val["tokens"].clone()).expect("valid SemanticTokens");

    let theme_set = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "nord".to_owned(),
            },
        },
    )
    .expect("theme set nord");
    assert!(theme_set.is_ok());

    let theme_roundness = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Roundness { percent: 150 },
        },
    )
    .expect("theme roundness");
    assert!(theme_roundness.is_ok());

    let theme_get2 = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Get,
        },
    )
    .expect("theme get 2");
    let ControlResponse::Ok {
        data: Some(theme_val2),
        ..
    } = theme_get2
    else {
        panic!("expected theme get 2");
    };
    let tokens2: SemanticTokens =
        serde_json::from_value(theme_val2["tokens"].clone()).expect("parse updated tokens");
    assert_eq!(tokens2.name, "nord");
    assert!((tokens2.roundness - 1.5).abs() < 1e-4);

    // Shell-relayed commands fail cleanly when kylver-shell is not connected; ShellList returns []
    let launcher_err = send_request(
        sock,
        &ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
    )
    .expect("launcher disconnected");
    assert!(!launcher_err.is_ok());

    let shell_list = send_request(sock, &ControlRequest::ShellList).expect("shell list");
    let ControlResponse::Ok {
        data: Some(panels_val),
        ..
    } = shell_list
    else {
        panic!("expected empty shell list");
    };
    let panels: Vec<PanelSummary> = serde_json::from_value(panels_val).expect("parse panels");
    assert!(panels.is_empty());

    toplevel.destroy();
    xdg_surf.destroy();
    wl_surf.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn kylver_shell_v1_security_lifecycle_input_relay_and_disconnect_cleanup() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket().to_path_buf();

    // 1. Untrusted Wayland client must NOT see `kylver_shell_manager_v1`.
    let untrusted_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
    let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
    let mut untrusted_queue = untrusted_conn.new_event_queue::<UntrustedClient>();
    let u_qh = untrusted_queue.handle();
    let _u_reg = untrusted_conn.display().get_registry(&u_qh, ());
    let mut untrusted = UntrustedClient::default();
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("untrusted registry roundtrip");
    assert!(
        !untrusted.globals.contains("kylver_shell_manager_v1"),
        "untrusted Wayland client must never see kylver_shell_manager_v1; got {:?}",
        untrusted.globals
    );

    // Bind keyboard + open a managed xdg_toplevel window on the untrusted client so we can test
    // exclusive zone resizing and exclusive keyboard focus handoff/restoration!
    untrusted.keyboard = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_keyboard(&u_qh, ()),
    );
    let win_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let win_xdg = untrusted
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&win_surface, &u_qh, ());
    let win_toplevel = win_xdg.get_toplevel(&u_qh, ());
    win_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size == Some((1256, 696)) && u.keyboard_focused,
    );

    // 2. Trusted shell connects via pre-authenticated UnixStream pair.
    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted registry roundtrip");
    // Second roundtrip flushes initial bind events (`state_snapshot` & `theme_changed`).
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted initial events roundtrip");

    assert!(
        shell.globals.contains("kylver_shell_manager_v1"),
        "trusted shell must see kylver_shell_manager_v1"
    );
    let manager = shell
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1 bound")
        .clone();
    assert!(
        !shell.snapshots.is_empty(),
        "trusted shell must receive initial state_snapshot on bind"
    );
    assert!(shell.snapshots[0].shell_connected);
    assert_eq!(shell.snapshots[0].active_workspace, 1);
    assert!(
        !shell.theme_payloads.is_empty(),
        "trusted shell must receive initial theme_changed TOML on bind"
    );
    let _: SemanticTokens =
        toml::from_str(&shell.theme_payloads[0]).expect("valid initial theme TOML");

    shell.pointer = Some(shell.seat.as_ref().expect("seat").get_pointer(&t_qh, ()));
    shell.keyboard = Some(shell.seat.as_ref().expect("seat").get_keyboard(&t_qh, ()));

    // 3. Create a Bar panel, attach memfd ring, commit frame, verify configure + frame_done +
    //    exclusive zone top inset + native pointer input!
    let bar_surface = shell
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&t_qh, ());
    let bar_panel = manager.create_panel(
        &bar_surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:kylver-0".to_owned(),
        &t_qh,
        1,
    );
    let ring = ShmRingWriter::create(
        "test-bar-ring",
        RingLayout::new(64, 256, 256).expect("layout"),
    )
    .expect("create shm ring");
    bar_panel.attach_ring(ring.as_fd(), ring.byte_size_u32());
    bar_panel.set_geometry(0, 0, 1280, 32);
    bar_panel.set_exclusive_zone(Edge::Top, 32);
    bar_panel.set_visible(1);
    bar_panel.commit_frame(0, 1, 0, 0, 0, 256, 64, 0, 255, 0);

    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.panel_configures.is_empty() && s.frame_dones.contains(&(1, 0, 1)),
    );
    assert_eq!(
        shell.panel_configures[0],
        (1, 1280, 720, 120, "kylver-0".to_owned())
    );

    // Managed window height must shrink by 32px top inset (696 -> 664).
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size == Some((1256, 664)),
    );

    // Pointer inside bar rect delivers native wl_pointer enter + button to bar_surface.
    harness
        .handle
        .send_pointer_motion(100.0, 16.0)
        .expect("pointer motion onto bar");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("pointer press on bar");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("pointer release on bar");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.pointer_entered_surface_ids.contains(&bar_surface.id()) && s.pointer_button_count >= 1
        },
    );

    // 4. Shell calls switch_workspace(3) -> updates compositor state & pushes updated snapshot.
    manager.switch_workspace(3);
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.snapshots
                .last()
                .is_some_and(|snap| snap.active_workspace == 3)
        },
    );
    let status = send_request(&sock, &ControlRequest::Status).expect("status ws 3");
    let ControlResponse::Ok {
        data: Some(val), ..
    } = status
    else {
        panic!("expected status Ok");
    };
    let parsed_snap: CompositorSnapshot = serde_json::from_value(val).expect("parse snapshot");
    assert_eq!(parsed_snap.active_workspace, 3);
    assert!(parsed_snap.shell_connected);
    assert_eq!(parsed_snap.panels.len(), 1);
    assert_eq!(parsed_snap.panels[0].panel_id, "bar:kylver-0");

    // 5. Mod+Space routes launcher_command("toggle", "") to trusted shell; IPC launcher & bar
    //    commands forward cleanly too.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Space").expect("Mod+Space"))
        .expect("send Mod+Space");
    let ipc_bar = send_request(
        &sock,
        &ControlRequest::Bar {
            action: BarAction::Toggle,
        },
    )
    .expect("ipc bar toggle");
    assert!(ipc_bar.is_ok());
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.launcher_commands
                .contains(&("toggle".to_owned(), String::new()))
                && s.bar_commands.contains(&"toggle".to_owned())
        },
    );

    // 6. Relayed ShellToggle waits for `manager.shell_reply(seq, 1, ...)`.
    let sock_clone = sock.clone();
    let ipc_thread = thread::spawn(move || {
        send_request(
            &sock_clone,
            &ControlRequest::ShellToggle {
                id: "bar:kylver-0".to_owned(),
            },
        )
    });
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.shell_commands.is_empty(),
    );
    let (seq, target, action, _args) = shell.shell_commands[0].clone();
    assert_eq!(target, "bar:kylver-0");
    assert_eq!(action, "toggle");
    manager.shell_reply(seq, 1, r#"{"toggled":true}"#.to_owned());
    trusted_queue.roundtrip(&mut shell).expect("flush reply");

    let relayed_resp = ipc_thread
        .join()
        .expect("ipc thread")
        .expect("relayed shell toggle response");
    assert_eq!(
        relayed_resp,
        ControlResponse::ok_data("ok", serde_json::json!({ "toggled": true }))
    );

    // 7. Exclusive keyboard interactivity focuses the launcher surface on wl_keyboard.
    manager.switch_workspace(1);
    let launcher_surface = shell
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&t_qh, ());
    let launcher_panel = manager.create_panel(
        &launcher_surface,
        None,
        PanelRole::Launcher,
        PanelLayer::Overlay,
        "launcher".to_owned(),
        &t_qh,
        2,
    );
    launcher_panel.set_geometry(320, 100, 640, 520);
    launcher_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    launcher_panel.set_visible(1);
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.keyboard_entered_surface_ids
                .contains(&launcher_surface.id())
        },
    );

    // 8. Disconnect trusted shell -> compositor prunes all panels, resets top inset to 0, and
    //    restores keyboard focus to the managed window!
    drop(launcher_panel);
    drop(launcher_surface);
    drop(bar_panel);
    drop(bar_surface);
    drop(manager);
    drop(trusted_queue);
    drop(trusted_conn);

    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size == Some((1256, 696)) && u.keyboard_focused,
    );

    let after_disconnect = send_request(&sock, &ControlRequest::Status).expect("status after drop");
    let ControlResponse::Ok {
        data: Some(after_val),
        ..
    } = after_disconnect
    else {
        panic!("expected status Ok");
    };
    let after_snap: CompositorSnapshot = serde_json::from_value(after_val).expect("parse snap");
    assert!(!after_snap.shell_connected);
    assert!(after_snap.panels.is_empty());

    win_toplevel.destroy();
    win_xdg.destroy();
    win_surface.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn stalled_ipc_client_does_not_block_concurrent_ping() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    // Open a raw IPC socket, write a partial frame without '\n', and hold it open.
    let mut stalled = UnixStream::connect(sock).expect("connect stalled IPC client");
    stalled
        .write_all(br#"{"cmd":"#)
        .expect("write partial JSON line");
    stalled.flush().expect("flush partial JSON line");

    // A concurrent Ping must complete promptly without waiting on the stalled client's deadline.
    let started = Instant::now();
    let pong = send_request(sock, &ControlRequest::Ping).expect("concurrent ping must succeed");
    assert_eq!(pong, ControlResponse::ok("pong"));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "stalled IPC client blocked concurrent Ping for {:?}",
        started.elapsed()
    );

    drop(stalled);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn panel_z_order_hit_testing_and_local_pointer_coordinates() {
    let harness = Harness::start(Size::new(1280, 720));

    // Open a managed window on an untrusted client with wl_pointer bound.
    let untrusted_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
    let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
    let mut untrusted_queue = untrusted_conn.new_event_queue::<UntrustedClient>();
    let u_qh = untrusted_queue.handle();
    let _u_reg = untrusted_conn.display().get_registry(&u_qh, ());
    let mut untrusted = UntrustedClient::default();
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("untrusted registry roundtrip");
    untrusted.pointer = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_pointer(&u_qh, ()),
    );
    let win_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let win_xdg = untrusted
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&win_surface, &u_qh, ());
    let win_toplevel = win_xdg.get_toplevel(&u_qh, ());
    win_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size.is_some(),
    );

    // Connect trusted shell and mount a Background panel behind the window AND an Overlay panel
    // at non-zero origin (300, 200) above the window.
    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted registry roundtrip");
    shell.pointer = Some(shell.seat.as_ref().expect("seat").get_pointer(&t_qh, ()));
    let manager = shell
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .clone();

    // Position pointer inside the managed window at (100, 100) BEFORE mounting the Background panel
    // so we prove neither `set_visible(1)` nor subsequent pointer motion inside the window lets
    // the Background panel steal focus from the managed window.
    harness
        .handle
        .send_pointer_motion(100.0, 100.0)
        .expect("move pointer over managed window");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.pointer_entered_surface_ids.contains(&win_surface.id()),
    );

    let bg_surface = shell
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&t_qh, ());
    let bg_panel = manager.create_panel(
        &bg_surface,
        None,
        PanelRole::Panel,
        PanelLayer::Background,
        "wallpaper".to_owned(),
        &t_qh,
        10,
    );
    bg_panel.set_geometry(0, 0, 1280, 720);
    bg_panel.set_visible(1);

    let overlay_surface = shell
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&t_qh, ());
    let overlay_panel = manager.create_panel(
        &overlay_surface,
        None,
        PanelRole::Launcher,
        PanelLayer::Overlay,
        "launcher".to_owned(),
        &t_qh,
        11,
    );
    overlay_panel.set_geometry(300, 200, 400, 300);
    overlay_panel.set_visible(1);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush panel geometry");

    // 1. Move pointer within the managed window at (150, 150) (inside both the Background panel
    //    and the managed window, outside Overlay). The managed window MUST win over Background!
    harness
        .handle
        .send_pointer_motion(150.0, 150.0)
        .expect("move pointer inside managed window");
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("roundtrip untrusted after motion");
    trusted_queue
        .roundtrip(&mut shell)
        .expect("roundtrip shell after window hover");
    assert!(
        !shell.pointer_entered_surface_ids.contains(&bg_surface.id()),
        "Background panel behind managed window must not steal pointer focus"
    );

    // 2. Pointer at (345, 260) hits the Overlay panel at origin (300, 200) and must deliver exact
    //    surface-local coordinates (45.0, 60.0).
    harness
        .handle
        .send_pointer_motion(345.0, 260.0)
        .expect("move pointer over overlay panel");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.pointer_enters.iter().any(|(id, sx, sy)| {
                *id == overlay_surface.id()
                    && (*sx - 45.0).abs() < 1e-3
                    && (*sy - 60.0).abs() < 1e-3
            })
        },
    );

    overlay_panel.destroy();
    bg_panel.destroy();
    overlay_surface.destroy();
    bg_surface.destroy();
    win_toplevel.destroy();
    win_xdg.destroy();
    win_surface.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn disconnecting_shell_fails_inflight_relayed_ipc_immediately() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket().to_path_buf();

    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted registry roundtrip");
    // Second roundtrip flushes `registry.bind(kylver_shell_manager_v1)` to the compositor.
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted bind roundtrip");
    assert!(shell.manager.is_some());
    assert!(!shell.snapshots.is_empty());

    // Start an in-flight relayed ShellToggle IPC request on a background thread.
    let sock_clone = sock.clone();
    let ipc_thread = thread::spawn(move || {
        send_request(
            &sock_clone,
            &ControlRequest::ShellToggle {
                id: "bar:kylver-0".to_owned(),
            },
        )
    });

    // Wait until the trusted shell receives the relayed shell_command.
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.shell_commands.is_empty(),
    );

    // Drop the trusted shell connection abruptly without replying.
    let dropped_at = Instant::now();
    drop(shell);
    drop(trusted_queue);
    drop(trusted_conn);

    // Waiting IPC client must receive a clean disconnect error promptly (well under the 1.5s timeout).
    let resp = ipc_thread
        .join()
        .expect("ipc thread finished")
        .expect("IPC client receives JSON error response");
    assert!(
        matches!(resp, ControlResponse::Err { ref message } if message.contains("disconnected")),
        "expected disconnect error response, got {resp:?}"
    );
    assert!(
        dropped_at.elapsed() < Duration::from_millis(800),
        "disconnect error took too long ({:?}); expected immediate failure rather than timeout",
        dropped_at.elapsed()
    );

    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn theme_set_and_roundness_ipc_broadcast_theme_changed_toml() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted registry roundtrip");
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush initial theme_changed");
    let initial_count = shell.theme_payloads.len();
    assert!(initial_count >= 1);

    // Theme::Set -> must broadcast updated theme_changed(toml) with `name == "tokyo-night"`.
    let set_resp = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "tokyo-night".to_owned(),
            },
        },
    )
    .expect("theme set tokyo-night");
    assert!(set_resp.is_ok());
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.theme_payloads.len() > initial_count,
    );
    let after_set_toml = shell
        .theme_payloads
        .last()
        .expect("theme_changed after set");
    let parsed_after_set: SemanticTokens =
        toml::from_str(after_set_toml).expect("valid SemanticTokens TOML after Set");
    assert_eq!(parsed_after_set.name, "tokyo-night");

    // Theme::Roundness -> must broadcast updated theme_changed(toml) with `roundness == 1.6`.
    let count_after_set = shell.theme_payloads.len();
    let round_resp = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Roundness { percent: 160 },
        },
    )
    .expect("theme roundness 160");
    assert!(round_resp.is_ok());
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.theme_payloads.len() > count_after_set,
    );
    let after_round_toml = shell
        .theme_payloads
        .last()
        .expect("theme_changed after roundness");
    let parsed_after_round: SemanticTokens =
        toml::from_str(after_round_toml).expect("valid SemanticTokens TOML after Roundness");
    assert_eq!(parsed_after_round.name, "tokyo-night");
    assert!(
        (parsed_after_round.roundness - 1.6).abs() < 1e-4,
        "expected roundness 1.6, got {}",
        parsed_after_round.roundness
    );

    // Decoration::List / Get / Set / Reload -> Set updates theme_changed TOML `decoration`.
    let count_after_round = shell.theme_payloads.len();
    let list_resp = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::List,
        },
    )
    .expect("decoration list");
    assert!(list_resp.is_ok());

    let set_deco = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::Set {
                id: "neon".to_owned(),
            },
        },
    )
    .expect("decoration set neon");
    if set_deco.is_ok() {
        pump_until(
            &mut trusted_queue,
            &mut shell,
            Duration::from_secs(2),
            |s| s.theme_payloads.len() > count_after_round,
        );
        let after_deco_toml = shell
            .theme_payloads
            .last()
            .expect("theme_changed after decoration set");
        let parsed_after_deco: SemanticTokens =
            toml::from_str(after_deco_toml).expect("valid SemanticTokens TOML after DecorationSet");
        assert_eq!(parsed_after_deco.decoration, "kylver.neon");
    }

    let get_deco = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::Get,
        },
    )
    .expect("decoration get");
    assert!(get_deco.is_ok());

    let reload_deco = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::Reload,
        },
    )
    .expect("decoration reload");
    assert!(reload_deco.is_ok());

    // Verify Theme::Set / Roundness / Decoration::Set persisted cleanly to isolated `theme.toml`.
    let persisted = std::fs::read_to_string(harness._tmp.path().join("theme.toml"))
        .expect("read persisted theme.toml");
    assert!(persisted.contains("preset = \"tokyo-night\""));
    assert!(persisted.contains("roundness = 1.6"));
    if set_deco.is_ok() {
        assert!(persisted.contains("decoration = \"kylver.neon\""));
    }

    // Custom named theme in `themes/everforest.toml` is listed, selectable, and persisted.
    let themes_dir = harness._tmp.path().join("themes");
    std::fs::create_dir_all(&themes_dir).expect("mkdir themes");
    std::fs::write(
        themes_dir.join("everforest.toml"),
        "name = \"everforest\"\ndecoration = \"kylver.minimal\"\n[surface]\naccent = \"#7fbbb3\"\n",
    )
    .expect("write everforest.toml");

    let list_themes = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::List,
        },
    )
    .expect("theme list");
    assert!(list_themes.is_ok());
    let list_json = serde_json::to_string(&list_themes).expect("serialize theme list");
    assert!(
        list_json.contains("everforest"),
        "theme list must include custom theme everforest: {list_json}"
    );

    let count_before_custom = shell.theme_payloads.len();
    let set_custom = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "everforest".to_owned(),
            },
        },
    )
    .expect("theme set everforest");
    assert!(set_custom.is_ok());
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.theme_payloads.len() > count_before_custom,
    );
    let after_custom: SemanticTokens = toml::from_str(
        shell
            .theme_payloads
            .last()
            .expect("theme_changed after custom set"),
    )
    .expect("valid SemanticTokens TOML after custom set");
    assert_eq!(after_custom.name, "everforest");
    assert_eq!(after_custom.surface.accent.to_hex_rgb(), "#7fbbb3");

    // Editing `theme.toml` directly on disk triggers ThemeWatcher auto-reload without IPC Reload.
    let count_before_watch = shell.theme_payloads.len();
    std::fs::write(
        harness._tmp.path().join("theme.toml"),
        "preset = \"nord\"\n",
    )
    .expect("write nord to theme.toml");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(3),
        |s| s.theme_payloads.len() > count_before_watch,
    );
    let after_watch: SemanticTokens = toml::from_str(
        shell
            .theme_payloads
            .last()
            .expect("theme_changed after file watch"),
    )
    .expect("valid SemanticTokens TOML after file watch");
    assert_eq!(after_watch.name, "nord");

    // Wallpaper::List / Set / Get / Next / Clear + per-theme persistence across theme switches.
    let wp_dir = harness._tmp.path().join("wallpapers");
    std::fs::create_dir_all(&wp_dir).expect("mkdir wallpapers");
    let wp1 = wp_dir.join("01-pine.png");
    let wp2 = wp_dir.join("02-moss.png");
    std::fs::write(&wp1, b"fake").expect("write wp1");
    std::fs::write(&wp2, b"fake").expect("write wp2");

    let list_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::List { all: false },
        },
    )
    .expect("wallpaper list");
    assert!(list_wp.is_ok());
    let list_wp_json = serde_json::to_string(&list_wp).expect("serialize wallpaper list");
    assert!(list_wp_json.contains("01-pine.png") && list_wp_json.contains("02-moss.png"));

    let count_before_wp = shell.theme_payloads.len();
    let set_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: wp1.to_string_lossy().into_owned(),
                fit: Some("contain".to_owned()),
            },
        },
    )
    .expect("wallpaper set");
    assert!(set_wp.is_ok());
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.theme_payloads.len() > count_before_wp,
    );
    let after_wp: SemanticTokens = toml::from_str(
        shell
            .theme_payloads
            .last()
            .expect("theme_changed after wallpaper set"),
    )
    .expect("valid SemanticTokens TOML after wallpaper set");
    assert_eq!(
        after_wp.wallpaper.as_deref(),
        Some(
            std::fs::canonicalize(&wp1)
                .unwrap_or_else(|_| wp1.clone())
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(after_wp.wallpaper_fit, kylver_tokens::WallpaperFit::Contain);

    let next_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Next,
        },
    )
    .expect("wallpaper next");
    assert!(next_wp.is_ok());
    let get_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        },
    )
    .expect("wallpaper get");
    assert!(get_wp.is_ok());
    let get_wp_json = serde_json::to_string(&get_wp).expect("serialize wallpaper get");
    assert!(get_wp_json.contains("02-moss.png"));

    let clear_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Clear,
        },
    )
    .expect("wallpaper clear");
    assert!(clear_wp.is_ok());

    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn capture_overlay_focus_and_pointer_above_open_start_menu() {
    let harness = Harness::start(Size::new(1280, 720));

    // Open a managed window so we can also verify clean focus restoration once all panels close.
    let untrusted_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
    let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
    let mut untrusted_queue = untrusted_conn.new_event_queue::<UntrustedClient>();
    let u_qh = untrusted_queue.handle();
    let _u_reg = untrusted_conn.display().get_registry(&u_qh, ());
    let mut untrusted = UntrustedClient::default();
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("untrusted roundtrip");
    untrusted.keyboard = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_keyboard(&u_qh, ()),
    );
    let win_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let win_xdg = untrusted
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&win_surface, &u_qh, ());
    let win_toplevel = win_xdg.get_toplevel(&u_qh, ());
    win_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size.is_some() && u.keyboard_focused,
    );

    // Connect trusted shell with both keyboard and pointer bound.
    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted roundtrip");
    shell.pointer = Some(shell.seat.as_ref().expect("seat").get_pointer(&t_qh, ()));
    shell.keyboard = Some(shell.seat.as_ref().expect("seat").get_keyboard(&t_qh, ()));
    let manager = shell
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .clone();
    let compositor = shell.compositor.as_ref().expect("wl_compositor").clone();

    // Create `capture-overlay` BEFORE `launcher` so `launcher` gets a higher PanelId.
    let capture_surface = compositor.create_surface(&t_qh, ());
    let capture_panel = manager.create_panel(
        &capture_surface,
        None,
        PanelRole::Modal,
        PanelLayer::Overlay,
        "capture-overlay".to_owned(),
        &t_qh,
        100,
    );
    capture_panel.set_geometry(0, 0, 1280, 720);
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    capture_panel.set_visible(0);

    let launcher_surface = compositor.create_surface(&t_qh, ());
    let launcher_panel = manager.create_panel(
        &launcher_surface,
        None,
        PanelRole::Launcher,
        PanelLayer::Overlay,
        "launcher".to_owned(),
        &t_qh,
        101,
    );
    launcher_panel.set_geometry(0, 0, 1280, 720);
    launcher_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    launcher_panel.set_visible(1);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush initial panel setup");

    // 1. Start Menu is open and owns exclusive keyboard + pointer focus.
    harness
        .handle
        .send_pointer_motion(500.0, 320.0)
        .expect("move pointer over launcher");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.current_keyboard_surface.as_ref() == Some(&launcher_surface.id())
                && s.current_pointer_surface.as_ref() == Some(&launcher_surface.id())
        },
    );

    // 2. Show `capture-overlay` WITHOUT hiding `launcher`: keyboard + pointer focus MUST move to
    //    `capture-overlay`, and clicking at (500, 320) MUST hit `capture-overlay`, NOT `launcher`.
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    capture_panel.set_visible(1);
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.current_keyboard_surface.as_ref() == Some(&capture_surface.id())
                && s.current_pointer_surface.as_ref() == Some(&capture_surface.id())
        },
    );

    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press left button on capture-overlay");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release left button on capture-overlay");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(
        shell.pointer_button_surfaces,
        vec![Some(capture_surface.id())],
        "pointer clicks must target capture-overlay, never passing through to launcher"
    );

    // 3. Hide `capture-overlay` (cancel or complete): keyboard + pointer focus MUST return cleanly
    //    to the still-visible Start Menu (`launcher`).
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    capture_panel.set_visible(0);
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.current_keyboard_surface.as_ref() == Some(&launcher_surface.id())
                && s.current_pointer_surface.as_ref() == Some(&launcher_surface.id())
        },
    );

    // 4. Close Start Menu -> keyboard focus returns cleanly to the managed window.
    launcher_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    launcher_panel.set_visible(0);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush launcher hide");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.keyboard_focused,
    );
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_keyboard_surface.is_none(),
    );

    capture_panel.destroy();
    launcher_panel.destroy();
    capture_surface.destroy();
    launcher_surface.destroy();
    win_toplevel.destroy();
    win_xdg.destroy();
    win_surface.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn notification_toast_input_region_passes_pointer_through_to_windows_and_bar() {
    let harness = Harness::start(Size::new(1280, 720));

    // 1. Open a normal tiled application window with pointer bound.
    let untrusted_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
    let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
    let mut untrusted_queue = untrusted_conn.new_event_queue::<UntrustedClient>();
    let u_qh = untrusted_queue.handle();
    let _u_reg = untrusted_conn.display().get_registry(&u_qh, ());
    let mut untrusted = UntrustedClient::default();
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("untrusted roundtrip");
    untrusted.pointer = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_pointer(&u_qh, ()),
    );
    untrusted.keyboard = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_keyboard(&u_qh, ()),
    );
    let win_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let win_xdg = untrusted
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&win_surface, &u_qh, ());
    let win_toplevel = win_xdg.get_toplevel(&u_qh, ());
    win_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size.is_some() && u.keyboard_focused,
    );

    // 2. Connect trusted shell with pointer bound and mount both a top bar and a full-screen
    //    Overlay `notifications-toast` panel with a bounded 2-card `wl_surface` input region.
    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted roundtrip");
    shell.pointer = Some(shell.seat.as_ref().expect("seat").get_pointer(&t_qh, ()));
    let manager = shell
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .clone();
    let compositor = shell.compositor.as_ref().expect("wl_compositor").clone();

    let bar_surface = compositor.create_surface(&t_qh, ());
    let bar_panel = manager.create_panel(
        &bar_surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:HEADLESS-1".to_owned(),
        &t_qh,
        200,
    );
    bar_panel.set_geometry(0, 0, 1280, 32);
    bar_panel.set_exclusive_zone(Edge::Top, 32);
    bar_panel.set_visible(1);

    let toast_surface = compositor.create_surface(&t_qh, ());
    let toast_panel = manager.create_panel(
        &toast_surface,
        None,
        PanelRole::Notification,
        PanelLayer::Overlay,
        "notifications-toast".to_owned(),
        &t_qh,
        201,
    );
    toast_panel.set_geometry(0, 0, 1280, 720);
    toast_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    let cards = compositor.create_region(&t_qh, ());
    cards.add(886, 52, 380, 90);
    cards.add(886, 152, 380, 90);
    toast_surface.set_input_region(Some(&cards));
    toast_surface.commit();
    cards.destroy();
    toast_panel.set_visible(1);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush bar + toast setup");

    // 3. Moving and clicking outside the toast cards reaches the underlying application window!
    harness
        .handle
        .send_pointer_motion(400.0, 360.0)
        .expect("move pointer over app window");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.current_pointer_surface.as_ref() == Some(&win_surface.id()),
    );
    trusted_queue
        .roundtrip(&mut shell)
        .expect("check shell pointer idle");
    assert_eq!(
        shell.current_pointer_surface, None,
        "full-screen notification overlay must not steal pointer focus outside toast cards"
    );

    let clicks_before = untrusted.pointer_button_count;
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press over app window");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release over app window");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.pointer_button_count > clicks_before,
    );

    // 4. Moving and clicking on the top bar reaches the bar surface through the toast overlay!
    harness
        .handle
        .send_pointer_motion(200.0, 16.0)
        .expect("move pointer over bar");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.as_ref() == Some(&bar_surface.id()),
    );
    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press over bar");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release over bar");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(
        shell.pointer_button_surfaces,
        vec![Some(bar_surface.id())],
        "clicking bar while toast is visible must deliver click to bar"
    );

    // 5. Moving into the 10px gap between stacked toast cards passes through to the app window!
    harness
        .handle
        .send_pointer_motion(950.0, 146.0)
        .expect("move pointer into gap between toast cards");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.current_pointer_surface.as_ref() == Some(&win_surface.id()),
    );

    // 6. Moving and clicking inside toast card 1 hits `notifications-toast`!
    harness
        .handle
        .send_pointer_motion(950.0, 90.0)
        .expect("move pointer onto toast card 1");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.as_ref() == Some(&toast_surface.id()),
    );
    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press on toast card 1");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release on toast card 1");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(
        shell.pointer_button_surfaces,
        vec![Some(toast_surface.id())],
        "clicking inside a toast card must hit notifications-toast"
    );

    // 7. While the pointer stays stationary at `(950, 90)`, dismissing card 1 (shrinking the
    //    input region to card 2 only) immediately returns pointer focus to the app window!
    let card2_only = compositor.create_region(&t_qh, ());
    card2_only.add(886, 152, 380, 90);
    toast_surface.set_input_region(Some(&card2_only));
    toast_surface.commit();
    card2_only.destroy();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("commit shrunken toast input region");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.is_none(),
    );
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.current_pointer_surface.as_ref() == Some(&win_surface.id()),
    );

    // 8. Re-adding card 1 under the stationary cursor immediately returns focus to the toast!
    let card1_back = compositor.create_region(&t_qh, ());
    card1_back.add(886, 52, 380, 90);
    toast_surface.set_input_region(Some(&card1_back));
    toast_surface.commit();
    card1_back.destroy();
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.as_ref() == Some(&toast_surface.id()),
    );

    toast_panel.destroy();
    bar_panel.destroy();
    toast_surface.destroy();
    bar_surface.destroy();
    win_toplevel.destroy();
    win_xdg.destroy();
    win_surface.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn luau_panel_empty_input_region_passes_clicks_and_dismiss_restores_window_and_bar_input() {
    let harness = Harness::start(Size::new(1280, 720));

    // 1. Open a normal tiled application window with pointer bound.
    let untrusted_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
    let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
    let mut untrusted_queue = untrusted_conn.new_event_queue::<UntrustedClient>();
    let u_qh = untrusted_queue.handle();
    let _u_reg = untrusted_conn.display().get_registry(&u_qh, ());
    let mut untrusted = UntrustedClient::default();
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("untrusted roundtrip");
    untrusted.pointer = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_pointer(&u_qh, ()),
    );
    untrusted.keyboard = Some(
        untrusted
            .seat
            .as_ref()
            .expect("seat")
            .get_keyboard(&u_qh, ()),
    );
    let win_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let win_xdg = untrusted
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&win_surface, &u_qh, ());
    let win_toplevel = win_xdg.get_toplevel(&u_qh, ());
    win_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size.is_some() && u.keyboard_focused,
    );

    // 2. Connect trusted shell and mount top bar + fullscreen Top-layer `luau-panel` with empty
    //    `wl_surface` input region.
    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted roundtrip");
    shell.pointer = Some(shell.seat.as_ref().expect("seat").get_pointer(&t_qh, ()));
    let manager = shell
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .clone();
    let compositor = shell.compositor.as_ref().expect("wl_compositor").clone();

    let bar_surface = compositor.create_surface(&t_qh, ());
    let bar_panel = manager.create_panel(
        &bar_surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:HEADLESS-1".to_owned(),
        &t_qh,
        210,
    );
    bar_panel.set_geometry(0, 0, 1280, 32);
    bar_panel.set_exclusive_zone(Edge::Top, 32);
    bar_panel.set_visible(1);

    let popup_surface = compositor.create_surface(&t_qh, ());
    let popup_panel = manager.create_panel(
        &popup_surface,
        None,
        PanelRole::Panel,
        PanelLayer::Top,
        "luau-panel".to_owned(),
        &t_qh,
        211,
    );
    popup_panel.set_geometry(0, 0, 1280, 720);
    popup_panel.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    let empty_region = compositor.create_region(&t_qh, ());
    popup_surface.set_input_region(Some(&empty_region));
    popup_surface.commit();
    empty_region.destroy();
    // Even if `luau-panel` is momentarily visible with an empty input region, it must NOT block
    // clicks to the underlying app window or top bar.
    popup_panel.set_visible(1);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush bar + click-through luau-panel setup");

    // 3. Clicking the app window and top bar passes through the empty-input-region `luau-panel`.
    harness
        .handle
        .send_pointer_motion(320.0, 320.0)
        .expect("move over app window");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.current_pointer_surface.as_ref() == Some(&win_surface.id()),
    );
    let clicks_before = untrusted.pointer_button_count;
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press on app window");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release on app window");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.pointer_button_count > clicks_before,
    );

    harness
        .handle
        .send_pointer_motion(1200.0, 16.0)
        .expect("move over tray chevron on top bar");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.as_ref() == Some(&bar_surface.id()),
    );
    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click bar");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release bar");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(shell.pointer_button_surfaces, vec![Some(bar_surface.id())]);

    // 4. Open an active tray popup on `luau-panel`: restore full-surface input region (`None`)
    //    so clicking outside on the backdrop hits `luau-panel` and triggers dismissal.
    popup_surface.set_input_region(None);
    popup_surface.commit();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("activate full-surface popup input region");

    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_motion(200.0, 200.0)
        .expect("move to popup backdrop");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.as_ref() == Some(&popup_surface.id()),
    );
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click popup backdrop");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release popup backdrop");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(
        shell.pointer_button_surfaces,
        vec![Some(popup_surface.id())],
        "backdrop click on active tray popup must reach luau-panel for dismissal"
    );

    // 5. Dismiss `luau-panel` (empty input region + set_visible(0)): pointer focus and clicks
    //    must immediately return to the underlying app window and top bar.
    let empty_after = compositor.create_region(&t_qh, ());
    popup_surface.set_input_region(Some(&empty_after));
    popup_surface.commit();
    empty_after.destroy();
    popup_panel.set_visible(0);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("dismiss luau-panel");

    let clicks_after_dismiss = untrusted.pointer_button_count;
    harness
        .handle
        .send_pointer_motion(205.0, 205.0)
        .expect("move over window after popup dismiss");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.current_pointer_surface.as_ref() == Some(&win_surface.id()),
    );
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click window after popup dismiss");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release window after popup dismiss");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.pointer_button_count > clicks_after_dismiss,
    );

    harness
        .handle
        .send_pointer_motion(1200.0, 16.0)
        .expect("move over top bar after popup dismiss");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_pointer_surface.as_ref() == Some(&bar_surface.id()),
    );

    popup_panel.destroy();
    bar_panel.destroy();
    popup_surface.destroy();
    bar_surface.destroy();
    win_toplevel.destroy();
    win_xdg.destroy();
    win_surface.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn capture_overlay_works_over_overview_and_grabbed_xdg_popup() {
    use kylver_protocol::ipc::OverviewAction;

    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    // Connect an untrusted Wayland client with pointer + keyboard so we can open a grabbed
    // `xdg_popup` popover in Part 2.
    let untrusted_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect untrusted");
    let untrusted_conn = Connection::from_socket(untrusted_stream).expect("untrusted conn");
    let mut untrusted_queue = untrusted_conn.new_event_queue::<UntrustedClient>();
    let u_qh = untrusted_queue.handle();
    let _u_reg = untrusted_conn.display().get_registry(&u_qh, ());
    let mut untrusted = UntrustedClient::default();
    untrusted_queue
        .roundtrip(&mut untrusted)
        .expect("untrusted roundtrip");
    let u_seat = untrusted.seat.as_ref().expect("seat").clone();
    untrusted.pointer = Some(u_seat.get_pointer(&u_qh, ()));
    untrusted.keyboard = Some(u_seat.get_keyboard(&u_qh, ()));
    let win_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let win_xdg = untrusted
        .wm_base
        .as_ref()
        .expect("wm_base")
        .get_xdg_surface(&win_surface, &u_qh, ());
    let win_toplevel = win_xdg.get_toplevel(&u_qh, ());
    win_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_configure_size.is_some() && u.keyboard_focused,
    );

    // Connect trusted shell and mount `capture-overlay` (hidden initially).
    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted roundtrip");
    shell.pointer = Some(shell.seat.as_ref().expect("seat").get_pointer(&t_qh, ()));
    shell.keyboard = Some(shell.seat.as_ref().expect("seat").get_keyboard(&t_qh, ()));
    let manager = shell
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .clone();
    let compositor = shell.compositor.as_ref().expect("wl_compositor").clone();

    let capture_surface = compositor.create_surface(&t_qh, ());
    let capture_panel = manager.create_panel(
        &capture_surface,
        None,
        PanelRole::Modal,
        PanelLayer::Overlay,
        "capture-overlay".to_owned(),
        &t_qh,
        200,
    );
    capture_panel.set_geometry(0, 0, 1280, 720);
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    capture_panel.set_visible(0);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush capture-overlay setup");

    // -------------------------------------------------------------------------
    // Part 1: Global Overview is active.
    // -------------------------------------------------------------------------
    let resp = send_request(
        sock,
        &ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    )
    .expect("open overview via IPC");
    assert!(matches!(resp, ControlResponse::Ok { .. }));
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.snapshots
                .last()
                .is_some_and(|snap| snap.overview.is_some())
        },
    );

    // Pressing hardware `Print` (evdev 99) while Overview is active MUST dispatch
    // `OpenCaptureOverlay` (not get swallowed by Overview).
    shell.capture_commands.clear();
    harness
        .handle
        .send_key(99, true)
        .expect("press Print in overview");
    harness
        .handle
        .send_key(99, false)
        .expect("release Print in overview");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.capture_commands
                .iter()
                .any(|(action, _)| action == "overlay")
        },
    );

    // Show `capture-overlay` while Overview remains open underneath.
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    capture_panel.set_visible(1);
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.current_keyboard_surface.as_ref() == Some(&capture_surface.id()),
    );

    // Pressing `Escape` (evdev 1) and `Enter` (evdev 28) while `capture-overlay` is visible over
    // Overview MUST reach `capture-overlay` rather than closing or confirming Overview!
    shell.keyboard_pressed_keys.clear();
    harness
        .handle
        .send_key(1, true)
        .expect("press Escape on capture-overlay");
    harness
        .handle
        .send_key(1, false)
        .expect("release Escape on capture-overlay");
    harness
        .handle
        .send_key(28, true)
        .expect("press Enter on capture-overlay");
    harness
        .handle
        .send_key(28, false)
        .expect("release Enter on capture-overlay");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| s.keyboard_pressed_keys.contains(&1) && s.keyboard_pressed_keys.contains(&28),
    );

    // Verify Overview is STILL active underneath (not closed by Escape/Enter).
    let status_resp = send_request(sock, &ControlRequest::Status).expect("status in overview");
    let ControlResponse::Ok {
        data: Some(status_val),
        ..
    } = status_resp
    else {
        panic!("unexpected status response: {status_resp:?}");
    };
    let snapshot: CompositorSnapshot =
        serde_json::from_value(status_val).expect("parse CompositorSnapshot");
    assert!(
        snapshot.overview.is_some(),
        "Escape/Enter on capture-overlay must not close Overview underneath"
    );

    // Pointer clicks on `capture-overlay` over Overview must hit `capture-overlay` without
    // closing Overview.
    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_motion(320.0, 240.0)
        .expect("move pointer on capture-overlay");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click capture-overlay over overview");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release capture-overlay over overview");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(
        shell.pointer_button_surfaces,
        vec![Some(capture_surface.id())]
    );

    // Hide `capture-overlay` and close Overview before Part 2.
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    capture_panel.set_visible(0);
    trusted_queue
        .roundtrip(&mut shell)
        .expect("hide capture-overlay");
    let _ = send_request(
        sock,
        &ControlRequest::Overview {
            action: OverviewAction::Close { confirm: false },
        },
    )
    .expect("close overview");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.snapshots
                .last()
                .is_some_and(|snap| snap.overview.is_none())
        },
    );

    // -------------------------------------------------------------------------
    // Part 2: Client `xdg_popup` holds explicit `PopupPointerGrab` + `PopupKeyboardGrab`.
    // -------------------------------------------------------------------------
    harness
        .handle
        .send_pointer_motion(400.0, 300.0)
        .expect("move pointer over client window");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click client window for grab serial");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release click on client window");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.last_pointer_button_serial.is_some(),
    );
    let grab_serial = untrusted
        .last_pointer_button_serial
        .expect("pointer button serial");

    let wm_base = untrusted.wm_base.as_ref().expect("wm_base").clone();
    let positioner = wm_base.create_positioner(&u_qh, ());
    positioner.set_size(200, 140);
    positioner.set_anchor_rect(100, 100, 40, 24);
    let popup_surface = untrusted
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&u_qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_surface, &u_qh, ());
    let popup = popup_xdg.get_popup(Some(&win_xdg), &positioner, &u_qh, ());
    popup.grab(&u_seat, grab_serial);
    popup_surface.commit();
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.popup_configured_count > 0,
    );

    // Show `capture-overlay` while the `xdg_popup` holds both pointer and keyboard grabs.
    // The compositor must release the popup grab cleanly (`PopupDone`), move both keyboard and
    // pointer focus to `capture-overlay`, and deliver the VERY FIRST click directly to
    // `capture-overlay`!
    capture_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    capture_panel.set_visible(1);
    trusted_conn.flush().expect("flush capture-overlay show");
    pump_until(
        &mut untrusted_queue,
        &mut untrusted,
        Duration::from_secs(2),
        |u| u.popup_done_count > 0,
    );
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| {
            s.current_keyboard_surface.as_ref() == Some(&capture_surface.id())
                && s.current_pointer_surface.as_ref() == Some(&capture_surface.id())
        },
    );

    shell.pointer_button_surfaces.clear();
    harness
        .handle
        .send_pointer_motion(520.0, 360.0)
        .expect("move pointer on capture-overlay after popup grab release");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("first click on capture-overlay after popup grab release");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release first click on capture-overlay");
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.pointer_button_surfaces.is_empty(),
    );
    assert_eq!(
        shell.pointer_button_surfaces,
        vec![Some(capture_surface.id())],
        "very first click on capture-overlay must be delivered after preempting xdg_popup grab"
    );

    popup.destroy();
    popup_xdg.destroy();
    popup_surface.destroy();
    positioner.destroy();
    capture_panel.destroy();
    capture_surface.destroy();
    win_toplevel.destroy();
    win_xdg.destroy();
    win_surface.destroy();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn ipc_theme_reload_reflows_tiled_wayland_window_gaps() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();
    let theme_path = harness._tmp.path().join("theme.toml");

    // Open a real tiled Wayland client window.
    let stream = UnixStream::connect(harness.handle.socket_path()).expect("connect client");
    let conn = Connection::from_socket(stream).expect("conn");
    let mut queue = conn.new_event_queue::<UntrustedClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = UntrustedClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");

    let wl_surf = client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg_surf = client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&wl_surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_app_id("org.kylver.gap-test".to_owned());
    toplevel.set_title("Gap Test".to_owned());
    wl_surf.commit();
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size.is_some()
    });
    // Default outer_gap = 12 -> 1280 - 24 = 1256, 720 - 24 = 696.
    assert_eq!(client.last_configure_size, Some((1256, 696)));

    // Persist 0 px gapless config to theme.toml and trigger live IPC ThemeCommand::Reload.
    std::fs::write(&theme_path, "[space]\ninner_gap = 0\nouter_gap = 0\n")
        .expect("write gapless theme.toml");
    let reload_resp = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Reload,
        },
    )
    .expect("ipc theme reload");
    assert!(reload_resp.is_ok());

    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size == Some((1280, 720))
    });

    // Wait for spring reconciliation to settle visual geometry to [0, 0, 1280, 720].
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let win_list_resp = send_request(sock, &ControlRequest::WindowList).expect("window list");
        let ControlResponse::Ok {
            data: Some(win_val),
            ..
        } = win_list_resp
        else {
            panic!("expected window list");
        };
        let windows: Vec<WindowSummary> = serde_json::from_value(win_val).expect("parse windows");
        assert_eq!(windows.len(), 1);
        if windows[0].geometry == [0, 0, 1280, 720] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for gapless visual geometry [0, 0, 1280, 720], got {:?}",
            windows[0].geometry
        );
        thread::sleep(Duration::from_millis(16));
    }

    // Update to outer_gap = 20 and verify live reflow to [20, 20, 1240, 680].
    std::fs::write(&theme_path, "[space]\ninner_gap = 8\nouter_gap = 20\n")
        .expect("write custom gaps theme.toml");
    let reload_resp2 = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Reload,
        },
    )
    .expect("ipc theme reload 2");
    assert!(reload_resp2.is_ok());

    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size == Some((1240, 680))
    });
    let deadline2 = Instant::now() + Duration::from_secs(2);
    loop {
        let win_list_resp = send_request(sock, &ControlRequest::WindowList).expect("window list 2");
        let ControlResponse::Ok {
            data: Some(win_val),
            ..
        } = win_list_resp
        else {
            panic!("expected window list 2");
        };
        let windows: Vec<WindowSummary> = serde_json::from_value(win_val).expect("parse windows 2");
        assert_eq!(windows.len(), 1);
        if windows[0].geometry == [20, 20, 1240, 680] {
            break;
        }
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for [20, 20, 1240, 680], got {:?}",
            windows[0].geometry
        );
        thread::sleep(Duration::from_millis(16));
    }

    toplevel.destroy();
    xdg_surf.destroy();
    wl_surf.destroy();
    harness.handle.stop().expect("clean shutdown");
}
