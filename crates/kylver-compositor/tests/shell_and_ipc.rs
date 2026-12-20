// SPDX-License-Identifier: MIT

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
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_dispatch,
    protocol::{
        wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

#[path = "shell_and_ipc/capture.rs"]
mod capture;
#[path = "shell_and_ipc/control.rs"]
mod control;
#[path = "shell_and_ipc/lifecycle.rs"]
mod lifecycle;
#[path = "shell_and_ipc/panels.rs"]
mod panels;
#[path = "shell_and_ipc/peer.rs"]
mod peer;
#[path = "shell_and_ipc/theme.rs"]
mod theme;

use peer::{App, Shell};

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

    fn click(&self, press: &str, release: &str) {
        self.handle.send_pointer_button(0x110, true).expect(press);
        self.handle
            .send_pointer_button(0x110, false)
            .expect(release);
    }

    fn move_pointer(&self, x: f64, y: f64, label: &str) {
        self.handle.send_pointer_motion(x, y).expect(label);
    }

    fn control_socket(&self) -> &Path {
        self.handle
            .control_socket_path()
            .expect("control socket bound")
    }
}

// Adapt Wayland's callback once for both clients. Only panel events carry a tag;
// all other proxies use unit data.
struct TestDispatch;

struct EventContext<'a, I, C, D = ()> {
    proxy: &'a I,
    data: &'a D,
    qh: &'a QueueHandle<C>,
}

trait HandleEvent<I: Proxy, D = ()>: Sized {
    fn handle(&mut self, event: I::Event, context: EventContext<'_, I, Self, D>);
}

impl<I, D, C> Dispatch<I, D, C> for TestDispatch
where
    I: Proxy,
    C: Dispatch<I, D> + HandleEvent<I, D>,
{
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        data: &D,
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(event, EventContext { proxy, data, qh });
    }
}

#[derive(Default)]
struct RegistryBindings {
    names: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    seat: Option<wl_seat::WlSeat>,
}

impl RegistryBindings {
    fn seat(&self) -> &wl_seat::WlSeat {
        self.seat.as_ref().expect("seat")
    }

    // Record every advertised interface, including those this client must never see.
    // Each client selects its one role-specific global by proxy type.
    fn observe<T, I: Proxy + 'static>(
        &mut self,
        event: wl_registry::Event,
        ctx: EventContext<'_, wl_registry::WlRegistry, T>,
        max_version: u32,
    ) -> Option<I>
    where
        T: Dispatch<wl_compositor::WlCompositor, ()>
            + Dispatch<wl_seat::WlSeat, ()>
            + Dispatch<I, ()>
            + 'static,
    {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return None;
        };
        self.names.insert(interface.clone());
        let EventContext {
            proxy: registry,
            qh,
            ..
        } = ctx;
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_seat" => self.seat = Some(registry.bind(name, version.min(7), qh, ())),
            role if role == I::interface().name => {
                return Some(registry.bind(name, version.min(max_version), qh, ()));
            }
            _ => {}
        }
        None
    }
}

fn leave_surface(
    current: &mut Option<wayland_client::backend::ObjectId>,
    surface: &wl_surface::WlSurface,
) {
    if current.as_ref() == Some(&surface.id()) {
        *current = None;
    }
}

#[derive(Default)]
struct UntrustedClient {
    bindings: RegistryBindings,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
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

delegate_dispatch!(UntrustedClient: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_dispatch!(UntrustedClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(UntrustedClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
delegate_dispatch!(UntrustedClient: [xdg_toplevel::XdgToplevel: ()] => TestDispatch);
delegate_dispatch!(UntrustedClient: [wl_keyboard::WlKeyboard: ()] => TestDispatch);
delegate_dispatch!(UntrustedClient: [wl_pointer::WlPointer: ()] => TestDispatch);
delegate_dispatch!(UntrustedClient: [xdg_popup::XdgPopup: ()] => TestDispatch);
wayland_client::delegate_noop!(UntrustedClient: ignore xdg_positioner::XdgPositioner);
wayland_client::delegate_noop!(UntrustedClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(UntrustedClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(UntrustedClient: ignore wl_seat::WlSeat);

impl HandleEvent<wl_registry::WlRegistry> for UntrustedClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        ctx: EventContext<'_, wl_registry::WlRegistry, Self>,
    ) {
        if let Some(wm_base) = self.bindings.observe(event, ctx, 5) {
            self.wm_base = Some(wm_base);
        }
    }
}

impl HandleEvent<xdg_wm_base::XdgWmBase> for UntrustedClient {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        ctx: EventContext<'_, xdg_wm_base::XdgWmBase, Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            ctx.proxy.pong(serial);
        }
    }
}

impl HandleEvent<xdg_surface::XdgSurface> for UntrustedClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        ctx: EventContext<'_, xdg_surface::XdgSurface, Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            ctx.proxy.ack_configure(serial);
        }
    }
}

impl HandleEvent<xdg_toplevel::XdgToplevel> for UntrustedClient {
    fn handle(
        &mut self,
        event: xdg_toplevel::Event,
        _: EventContext<'_, xdg_toplevel::XdgToplevel, Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            self.last_configure_size = Some((width, height));
        }
    }
}

impl HandleEvent<wl_keyboard::WlKeyboard> for UntrustedClient {
    fn handle(
        &mut self,
        event: wl_keyboard::Event,
        _: EventContext<'_, wl_keyboard::WlKeyboard, Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => {
                self.keyboard_entered_count += 1;
                self.keyboard_focused = true;
            }
            wl_keyboard::Event::Leave { .. } => {
                self.keyboard_focused = false;
            }
            _ => {}
        }
    }
}

impl HandleEvent<wl_pointer::WlPointer> for UntrustedClient {
    fn handle(
        &mut self,
        event: wl_pointer::Event,
        _: EventContext<'_, wl_pointer::WlPointer, Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. } => {
                self.current_pointer_surface = Some(surface.id());
                self.pointer_entered_surface_ids.push(surface.id());
            }
            wl_pointer::Event::Leave { surface, .. } => {
                leave_surface(&mut self.current_pointer_surface, &surface);
            }
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                self.pointer_button_count += 1;
                self.last_pointer_button_serial = Some(serial);
            }
            _ => {}
        }
    }
}

impl HandleEvent<xdg_popup::XdgPopup> for UntrustedClient {
    fn handle(&mut self, event: xdg_popup::Event, _: EventContext<'_, xdg_popup::XdgPopup, Self>) {
        match event {
            xdg_popup::Event::Configure { .. } => {
                self.popup_configured_count += 1;
            }
            xdg_popup::Event::PopupDone => {
                self.popup_done_count += 1;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct TrustedShellClient {
    bindings: RegistryBindings,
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

delegate_dispatch!(TrustedShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_dispatch!(TrustedShellClient: [KylverShellManagerV1: ()] => TestDispatch);
delegate_dispatch!(TrustedShellClient: [KylverShellPanelV1: u32] => TestDispatch);
delegate_dispatch!(TrustedShellClient: [wl_pointer::WlPointer: ()] => TestDispatch);
delegate_dispatch!(TrustedShellClient: [wl_keyboard::WlKeyboard: ()] => TestDispatch);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(TrustedShellClient: ignore wl_seat::WlSeat);

impl HandleEvent<wl_registry::WlRegistry> for TrustedShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        ctx: EventContext<'_, wl_registry::WlRegistry, Self>,
    ) {
        if let Some(manager) = self.bindings.observe(event, ctx, 1) {
            self.manager = Some(manager);
        }
    }
}

impl HandleEvent<KylverShellManagerV1> for TrustedShellClient {
    fn handle(
        &mut self,
        event: kylver_shell_manager_v1::Event,
        _: EventContext<'_, KylverShellManagerV1, Self>,
    ) {
        match event {
            kylver_shell_manager_v1::Event::StateSnapshot { json_payload } => {
                let parsed: CompositorSnapshot =
                    serde_json::from_str(&json_payload).expect("valid CompositorSnapshot JSON");
                self.snapshots.push(parsed);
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
                self.snapshots.push(parsed);
            }
            kylver_shell_manager_v1::Event::ThemeChanged { toml_payload } => {
                self.theme_payloads.push(toml_payload);
            }
            kylver_shell_manager_v1::Event::ThemeChangedFd { memfd, byte_size } => {
                use std::os::unix::fs::FileExt;
                let file = std::fs::File::from(memfd);
                let mut buf = vec![0_u8; byte_size as usize];
                file.read_exact_at(&mut buf, 0)
                    .expect("read theme_changed_fd memfd");
                let toml_payload = String::from_utf8(buf).expect("valid UTF-8 theme_changed_fd");
                self.theme_payloads.push(toml_payload);
            }
            kylver_shell_manager_v1::Event::LauncherCommand { action, route } => {
                self.launcher_commands.push((action, route));
            }
            kylver_shell_manager_v1::Event::BarCommand { action } => {
                self.bar_commands.push(action);
            }
            kylver_shell_manager_v1::Event::CaptureCommand { action, args_json } => {
                self.capture_commands.push((action, args_json));
            }
            kylver_shell_manager_v1::Event::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                self.shell_commands.push((seq, target, action, args_json));
            }
            _ => {}
        }
    }
}

impl HandleEvent<KylverShellPanelV1, u32> for TrustedShellClient {
    fn handle(
        &mut self,
        event: kylver_shell_panel_v1::Event,
        ctx: EventContext<'_, KylverShellPanelV1, Self, u32>,
    ) {
        let tag = *ctx.data;
        match event {
            kylver_shell_panel_v1::Event::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                self.panel_configures
                    .push((tag, width, height, scale_120, output_name));
            }
            kylver_shell_panel_v1::Event::FrameDone {
                slot_idx,
                frame_seq,
            } => {
                self.frame_dones.push((tag, slot_idx, frame_seq));
            }
            _ => {}
        }
    }
}

impl HandleEvent<wl_pointer::WlPointer> for TrustedShellClient {
    fn handle(
        &mut self,
        event: wl_pointer::Event,
        _: EventContext<'_, wl_pointer::WlPointer, Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                self.current_pointer_surface = Some(surface.id());
                self.pointer_entered_surface_ids.push(surface.id());
                self.pointer_enters
                    .push((surface.id(), surface_x, surface_y));
            }
            wl_pointer::Event::Leave { surface, .. } => {
                leave_surface(&mut self.current_pointer_surface, &surface);
            }
            wl_pointer::Event::Button {
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                self.pointer_button_count += 1;
                self.pointer_button_surfaces
                    .push(self.current_pointer_surface.clone());
            }
            _ => {}
        }
    }
}

impl HandleEvent<wl_keyboard::WlKeyboard> for TrustedShellClient {
    fn handle(
        &mut self,
        event: wl_keyboard::Event,
        _: EventContext<'_, wl_keyboard::WlKeyboard, Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                self.current_keyboard_surface = Some(surface.id());
                self.keyboard_entered_surface_ids.push(surface.id());
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                leave_surface(&mut self.current_keyboard_surface, &surface);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                self.keyboard_pressed_keys.push(key);
            }
            _ => {}
        }
    }
}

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
