// SPDX-License-Identifier: MIT

//! Real two-process end-to-end integration tests:
//! `kylver-compositor` (`spawn_headless`) + spawned out-of-process GPU-free `kylver-shell`
//! connected via `WAYLAND_SOCKET` (`spawn_trusted_shell`) + control IPC (`kylver-protocol::ipc`)
//! + concurrent untrusted Wayland client crash-isolation and recovery verification.

#[path = "lifecycle/dispatch.rs"]
mod dispatch;

use dispatch::{EventContext, Global, HandleEvent, HandleGlobal};
use std::{
    collections::HashSet,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, HeadlessPanelInfo,
    shell_protocol::resolve_shell_binary, spawn_headless,
};
use kylver_core::Size;
use kylver_protocol::ipc::{
    BarAction, CompositorSnapshot, ControlRequest, ControlResponse, LauncherAction, PanelSummary,
    ThemeCommand, send_request,
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    protocol::{wl_compositor, wl_registry, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const POLL_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_STEP: Duration = Duration::from_millis(20);

static SHELL_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Resolves the freshly built `kylver-shell` executable, building it once via Cargo only if it
/// does not already exist next to the test binary (during `cargo test --workspace`, Cargo has
/// already compiled `target/<profile>/kylver-shell`).
fn resolve_or_build_shell_binary() -> PathBuf {
    SHELL_BIN_PATH
        .get_or_init(|| {
            let candidate = resolve_shell_binary(None);
            if candidate.is_file() {
                return candidate;
            }

            let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(&manifest_path)
                .args(["-p", "kylver-shell"]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let status = cmd
                .status()
                .expect("failed to invoke cargo build -p kylver-shell");
            assert!(
                status.success(),
                "cargo build -p kylver-shell exited with {status}"
            );

            let built = resolve_shell_binary(None);
            assert!(
                built.is_file(),
                "expected built kylver-shell binary at {}",
                built.display()
            );
            built
        })
        .clone()
}

/// Ensures any spawned `kylver-shell` child process is cleanly terminated and reaped even if an
/// assertion panics mid-test.
struct ShellChildGuard {
    child: Option<Child>,
}

impl ShellChildGuard {
    const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ShellChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn ipc_ok(socket: &Path, req: &ControlRequest) -> (String, Option<serde_json::Value>) {
    let resp = send_request(socket, req).expect("send control IPC request");
    match resp {
        ControlResponse::Ok { message, data } => (message.unwrap_or_default(), data),
        ControlResponse::Err { message } => {
            panic!("expected Ok response for {req:?}, got Err({message})");
        }
    }
}

fn fetch_status(socket: &Path) -> CompositorSnapshot {
    let (_, data) = ipc_ok(socket, &ControlRequest::Status);
    serde_json::from_value(data.expect("Status must include data"))
        .expect("deserialize CompositorSnapshot")
}

fn poll_until<T>(label: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + POLL_TIMEOUT;
    loop {
        if let Some(val) = check() {
            return val;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {}s waiting for: {label}",
            POLL_TIMEOUT.as_secs()
        );
        thread::sleep(POLL_STEP);
    }
}

fn bar_frame_ready(p: &HeadlessPanelInfo) -> bool {
    p.panel_id.starts_with("bar:")
        && p.role == "bar"
        && p.visible
        && p.has_ring
        && p.width > 0
        && p.height > 0
        && p.last_frame_seq.is_some_and(|seq| seq >= 1)
}

fn wait_for_initial_shell_panels(handle: &HeadlessHandle) -> Vec<HeadlessPanelInfo> {
    poll_until(
        "kylver-shell bar:* + launcher mounted with committed memfd frame",
        || {
            let panels = handle.shell_panels().ok()?;
            let bar_ready = panels.iter().any(bar_frame_ready);
            let launcher_ready = panels.iter().any(|p| {
                p.panel_id == "launcher" && p.role == "launcher" && p.has_ring && !p.visible
            });
            (bar_ready && launcher_ready).then_some(panels)
        },
    )
}

#[derive(Default)]
struct UntrustedAppClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
}

impl<I: Proxy> Dispatch<I, ()> for UntrustedAppClient
where
    Self: HandleEvent<I>,
{
    fn event(
        client: &mut Self,
        proxy: &I,
        event: I::Event,
        data: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        client.handle(proxy, event, (queue, data));
    }
}

delegate_noop!(UntrustedAppClient: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(UntrustedAppClient: ignore wl_compositor::WlCompositor);
delegate_noop!(UntrustedAppClient: ignore wl_surface::WlSurface);

impl HandleGlobal for UntrustedAppClient {
    fn global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        global: Global,
        qh: &QueueHandle<Self>,
    ) {
        let Global {
            name,
            interface,
            version,
        } = global;
        self.globals.insert(interface.clone());
        match interface.as_str() {
            "wl_compositor" => {
                self.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                    name,
                    version.min(6),
                    qh,
                    (),
                ));
            }
            "xdg_wm_base" => {
                self.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                    name,
                    version.min(5),
                    qh,
                    (),
                ));
            }
            _ => {}
        }
    }
}

impl HandleEvent<xdg_wm_base::XdgWmBase> for UntrustedAppClient {
    fn handle(
        &mut self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: EventContext<'_, Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl HandleEvent<xdg_surface::XdgSurface> for UntrustedAppClient {
    fn handle(
        &mut self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: EventContext<'_, Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            self.configured = true;
        }
    }
}

struct ConnectedApp {
    _surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    queue: EventQueue<UntrustedAppClient>,
    state: UntrustedAppClient,
}

impl ConnectedApp {
    fn connect(wayland_socket: &Path) -> Self {
        Self::connect_with_metadata(wayland_socket, "org.kylver.e2e-app", "E2E Survival App")
    }

    fn connect_with_metadata(wayland_socket: &Path, app_id: &str, title: &str) -> Self {
        let stream = UnixStream::connect(wayland_socket).expect("connect untrusted Wayland client");
        let conn = Connection::from_socket(stream).expect("create Wayland Connection");
        let mut queue: EventQueue<UntrustedAppClient> = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = UntrustedAppClient::default();

        let _registry = conn.display().get_registry(&qh, ());
        queue
            .roundtrip(&mut state)
            .expect("initial client roundtrip");
        assert!(
            !state.globals.contains("kylver_shell_manager_v1"),
            "untrusted Wayland client must never see privileged kylver_shell_manager_v1"
        );

        let compositor = state.compositor.clone().expect("wl_compositor bound");
        let wm_base = state.wm_base.clone().expect("xdg_wm_base bound");
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_owned());
        toplevel.set_title(title.to_owned());
        surface.commit();

        poll_until("untrusted client receives xdg_surface configure", || {
            queue.roundtrip(&mut state).ok()?;
            state.configured.then_some(())
        });

        Self {
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            queue,
            state,
        }
    }

    fn verify_alive(&mut self) {
        self.queue
            .roundtrip(&mut self.state)
            .expect("Wayland client must remain connected after kylver-shell crash");
    }
}

fn check_workspace_and_layout(control_sock: &Path, bar_id: &str) {
    let (pong, _) = ipc_ok(control_sock, &ControlRequest::Ping);
    assert_eq!(pong, "pong");

    let status = fetch_status(control_sock);
    assert!(status.shell_connected, "Status must report shell_connected");
    assert_eq!(status.outputs[0].active_workspace, 1);
    assert!(status.panels.iter().any(|p| p.panel_id == bar_id));
    assert!(status.panels.iter().any(|p| p.panel_id == "launcher"));

    // SwitchWorkspace(3)
    let _ = ipc_ok(
        control_sock,
        &ControlRequest::SwitchWorkspace {
            id: 3,
            output: None,
        },
    );
    let status_ws3 = fetch_status(control_sock);
    assert_eq!(status_ws3.outputs[0].active_workspace, 3);

    // LayoutCycle
    let layout_before = status_ws3.outputs[0].active_layout.clone();
    let _ = ipc_ok(control_sock, &ControlRequest::LayoutCycle { output: None });
    let status_cycled = fetch_status(control_sock);
    if status_cycled.available_layouts.len() > 1 {
        assert_ne!(
            status_cycled.outputs[0].active_layout, layout_before,
            "LayoutCycle must advance active layout"
        );
    }
}

fn show_launcher(handle: &HeadlessHandle, control_sock: &Path, label: &str) {
    // Launcher Toggle (hidden -> visible, commits real GPU-free Rune frame)
    let _ = ipc_ok(
        control_sock,
        &ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
    );
    poll_until(label, || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id == "launcher")
            .and_then(|p| (p.visible && p.last_frame_seq.is_some_and(|seq| seq >= 1)).then_some(()))
    });
}

fn check_panel_toggles(handle: &HeadlessHandle, control_sock: &Path, bar_id: &str) {
    show_launcher(
        handle,
        control_sock,
        "launcher becomes visible and commits Rune frame",
    );
    // Launcher Toggle again (visible -> hidden)
    let _ = ipc_ok(
        control_sock,
        &ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
    );
    poll_until("launcher hides after second toggle", || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id == "launcher")
            .and_then(|p| (!p.visible).then_some(()))
    });

    // Bar Toggle (visible -> hidden -> visible)
    let _ = ipc_ok(
        control_sock,
        &ControlRequest::Bar {
            action: BarAction::Toggle,
        },
    );
    poll_until("bar hides after Bar Toggle", || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id == bar_id)
            .and_then(|p| (!p.visible).then_some(()))
    });
    let _ = ipc_ok(
        control_sock,
        &ControlRequest::Bar {
            action: BarAction::Toggle,
        },
    );
    poll_until("bar restores after second Bar Toggle", || {
        let panels = handle.shell_panels().ok()?;
        panels
            .iter()
            .find(|p| p.panel_id == bar_id)
            .and_then(|p| p.visible.then_some(()))
    });
}

fn check_shell_list_and_reload_theme(control_sock: &Path, bar_id: &str) {
    // ShellList
    let (_, list_data) = ipc_ok(control_sock, &ControlRequest::ShellList);
    let listed: Vec<PanelSummary> = serde_json::from_value(list_data.expect("ShellList data"))
        .expect("parse PanelSummary list");
    assert!(listed.iter().any(|p| p.panel_id == bar_id));
    assert!(listed.iter().any(|p| p.panel_id == "launcher"));

    // Theme Reload
    let (_, theme_data) = ipc_ok(
        control_sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Reload,
        },
    );
    assert!(
        theme_data
            .as_ref()
            .and_then(|v| v.get("revision"))
            .and_then(serde_json::Value::as_u64)
            .is_some(),
        "Theme Reload must return a revision"
    );
}

fn check_crash_isolation(control_sock: &Path, shell: &mut ShellChildGuard, app: &mut ConnectedApp) {
    poll_until("compositor tracks connected client window", || {
        let snap = fetch_status(control_sock);
        (!snap.windows.is_empty()).then_some(())
    });

    shell.kill_and_wait();

    poll_until(
        "compositor detects kylver-shell disconnect and prunes panels",
        || {
            let snap = fetch_status(control_sock);
            (!snap.shell_connected && snap.panels.is_empty()).then_some(())
        },
    );

    // Client and compositor must remain completely unaffected.
    app.verify_alive();
    let (pong_after_crash, _) = ipc_ok(control_sock, &ControlRequest::Ping);
    assert_eq!(pong_after_crash, "pong");
    let status_after_crash = fetch_status(control_sock);
    assert_eq!(
        status_after_crash.windows.len(),
        1,
        "Wayland client window must survive kylver-shell crash"
    );
}

#[test]
fn two_process_kylver_shell_lifecycle_ipc_and_crash_recovery() {
    let shell_bin = resolve_or_build_shell_binary();

    let tmp = TempDir::new().expect("create isolated TempDir");
    let wayland_sock = tmp.path().join("kylver-e2e-wayland.sock");
    let control_sock = tmp.path().join("kylver-e2e-control.sock");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

    let config = CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(layouts_dir),
        workflows_dir: Some(workflows_dir),
        control_socket: Some(control_sock.clone()),
        shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    };
    let handle = spawn_headless(config).expect("spawn headless compositor");

    // 1. Spawn real out-of-process GPU-free `kylver-shell --no-watchers` via `spawn_trusted_shell`.
    let child_1 = handle
        .spawn_trusted_shell(Some(shell_bin.clone()), vec!["--no-watchers".to_owned()])
        .expect("spawn first kylver-shell");
    let mut shell_1 = ShellChildGuard::new(child_1);

    let initial_panels = wait_for_initial_shell_panels(&handle);
    let bar_id = initial_panels
        .iter()
        .find(|p| p.panel_id.starts_with("bar:"))
        .expect("mounted bar:* panel")
        .panel_id
        .clone();

    // 2. Verify full control IPC surface end-to-end against compositor + live `kylver-shell`.
    check_workspace_and_layout(&control_sock, &bar_id);
    check_panel_toggles(&handle, &control_sock, &bar_id);
    check_shell_list_and_reload_theme(&control_sock, &bar_id);

    // 3. Crash isolation & recovery:
    // Connect a real untrusted Wayland client window, then SIGKILL `kylver-shell`.
    let mut app = ConnectedApp::connect(handle.socket_path());
    check_crash_isolation(&control_sock, &mut shell_1, &mut app);

    // Respawn a fresh `kylver-shell --no-watchers` and verify full recovery.
    let child_2 = handle
        .spawn_trusted_shell(Some(shell_bin), vec!["--no-watchers".to_owned()])
        .expect("spawn second kylver-shell for crash recovery");
    let mut shell_2 = ShellChildGuard::new(child_2);

    let _recovered_panels = wait_for_initial_shell_panels(&handle);

    show_launcher(
        &handle,
        &control_sock,
        "recovered launcher becomes visible and commits Rune frame",
    );
    app.verify_alive();

    // Clean teardown.
    shell_2.kill_and_wait();
    drop(app);
    handle.stop().expect("stop headless compositor cleanly");
}

#[test]
fn kylver_shell_survives_oversized_state_snapshot_over_4kib() {
    let shell_bin = resolve_or_build_shell_binary();

    let tmp = TempDir::new().expect("create isolated TempDir");
    let wayland_sock = tmp.path().join("kylver-large-snap-wayland.sock");
    let control_sock = tmp.path().join("kylver-large-snap-control.sock");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");

    let config = CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(2560, 1440),
        layouts_dir: Some(layouts_dir),
        control_socket: Some(control_sock.clone()),
        shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    };

    let handle = spawn_headless(config).expect("spawn headless compositor");
    let child = handle
        .spawn_trusted_shell(Some(shell_bin), vec!["--no-watchers".to_owned()])
        .expect("spawn trusted kylver-shell");
    let mut shell = ShellChildGuard::new(child);

    let _initial_panels = wait_for_initial_shell_panels(&handle);

    // Open enough windows with long titles that the serialized `CompositorSnapshot` JSON is well
    // over Wayland's 4096-byte server wire buffer limit (just like a real DRM monitor with 17+
    // EDID modes plus Steam / browser windows). Without `state_snapshot_fd`, `wayland-backend`
    // silently disconnects `kylver-shell` with `DisconnectReason::ConnectionClosed`.
    let mut apps = Vec::new();
    for idx in 0..16 {
        let long_title = format!(
            "Steam Window #{idx} — {}",
            "Very Long Realistic Application Window Title ".repeat(6)
        );
        apps.push(ConnectedApp::connect_with_metadata(
            handle.socket_path(),
            "steam",
            &long_title,
        ));
    }

    let snap = poll_until(
        "compositor snapshot includes all 16 windows and >6 KiB JSON",
        || {
            let snap = fetch_status(&control_sock);
            let json_len = serde_json::to_string(&snap).ok()?.len();
            (snap.windows.len() == 16 && json_len > 6144).then_some(snap)
        },
    );
    assert!(
        snap.shell_connected,
        "kylver-shell must stay connected after >6 KiB state_snapshot_fd broadcast"
    );

    // Verify `kylver-shell` is still alive and actively responding to launcher toggles.
    let _ = ipc_ok(
        &control_sock,
        &ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
    );
    poll_until(
        "launcher still opens after oversized state_snapshot",
        || {
            let panels = handle.shell_panels().ok()?;
            panels
                .iter()
                .find(|p| p.panel_id == "launcher")
                .and_then(|p| p.visible.then_some(()))
        },
    );

    shell.kill_and_wait();
    drop(apps);
    handle.stop().expect("stop headless compositor cleanly");
}
