// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{Action, Size};
use kylver_portal::remote_desktop::KeysymMapper;
use kylver_protocol::wayland::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use kylver_tokens::{SemanticTokens, ThemeStore};
use reis::{
    ei,
    event::{DeviceCapability, EiEvent},
    tokio::EiConvertEventStream,
};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_server::{Display, Resource};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState as WlKeyState, KeymapFormat, WlKeyboard},
        wl_output::WlOutput,
        wl_pointer::{self, ButtonState as WlButtonState, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::security_context::v1::client::{
        wp_security_context_manager_v1::WpSecurityContextManagerV1,
        wp_security_context_v1::WpSecurityContextV1,
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};
use zbus::export::futures_core::Stream;

use super::actions::{DEVICE_KEYBOARD, DEVICE_POINTER, DEVICE_TOUCH};
use crate::wayland_util::{ShmBuffer, ShmSpec, connect_pair, create_shm_buffer};

pub struct DbusDaemonGuard {
    child: Child,
    pub address: String,
}

impl DbusDaemonGuard {
    pub fn spawn() -> Result<Self, String> {
        let mut child = Command::new("/usr/bin/dbus-daemon")
            .args([
                "--session",
                "--address=unix:tmpdir=/tmp",
                "--print-address=1",
                "--nofork",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn dbus-daemon failed: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "dbus-daemon missing stdout".to_owned())?;
        let mut address = String::new();
        BufReader::new(stdout)
            .read_line(&mut address)
            .map_err(|e| format!("read dbus-daemon address failed: {e}"))?;
        let address = address.trim().to_owned();
        if address.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("dbus-daemon returned empty address".to_owned());
        }
        Ok(Self { child, address })
    }
}

impl Drop for DbusDaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct CompositorServer {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub listener: UnixListener,
    pub socket_path: PathBuf,
}

impl CompositorServer {
    pub fn start(socket_path: PathBuf, label: &str) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind wayland socket failed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../workflows");
        let display: Display<KylverState> =
            Display::new().map_err(|e| format!("Display::new failed: {e}"))?;
        let mut state = KylverState::new_with_config_paths(
            display.handle(),
            label.to_owned(),
            Size::new(1280, 720),
            false,
            None,
            Some(workflows_dir.as_path()),
            None,
            ThemeStore::new(SemanticTokens::dark_default()),
            None,
            None,
        )
        .map_err(|e| format!("KylverState init failed: {e:?}"))?;
        state.headless_mode = true;
        Ok(Self {
            display,
            state,
            listener,
            socket_path,
        })
    }

    pub fn restart_in_place(&mut self, label: &str) -> Result<(), String> {
        let sock = self.socket_path.clone();
        let placeholder = Self::start(sock.with_extension("restarting.sock"), label)?;
        let old = std::mem::replace(self, placeholder);
        drop(old);
        let new_server = Self::start(sock, label)?;
        let old_placeholder = std::mem::replace(self, new_server);
        drop(old_placeholder);
        Ok(())
    }

    pub fn pump_once(&mut self) -> Result<(), String> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    self.display
                        .handle()
                        .insert_client(stream, Arc::new(ClientState::trusted_portal()))
                        .map_err(|e| format!("insert_client failed: {e}"))?;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(format!("accept failed: {err}")),
            }
        }
        self.display
            .dispatch_clients(&mut self.state)
            .map_err(|e| format!("dispatch_clients failed: {e}"))?;
        self.display
            .flush_clients()
            .map_err(|e| format!("flush_clients failed: {e}"))?;
        Ok(())
    }
}

impl Drop for CompositorServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[derive(Default)]
pub struct RegistryOnlyData {
    pub globals: BTreeSet<String>,
}

impl Dispatch<WlRegistry, ()> for RegistryOnlyData {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { interface, .. } = event {
            state.globals.insert(interface);
        }
    }
}

#[derive(Default)]
pub struct SurfaceClientData {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    pub configured: bool,
    pub motion_events: Vec<(f64, f64)>,
    pub button_events: Vec<(u32, bool)>,
    pub axis_events: Vec<(u32, f64)>,
    pub axis_discrete_events: Vec<(u32, i32)>,
    pub pointer_frames: usize,
    pub key_events: Vec<(u32, bool)>,
}

impl Dispatch<WlRegistry, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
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
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for SurfaceClientData {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        surf: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surf.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<WlSeat, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(st),
            ..
        } = event
        {
            state.key_events.push((key, st == WlKeyState::Pressed));
        }
    }
}

impl Dispatch<WlPointer, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => state.motion_events.push((surface_x, surface_y)),
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(st),
                ..
            } => state
                .button_events
                .push((button, st == WlButtonState::Pressed)),
            wl_pointer::Event::Axis {
                axis: WEnum::Value(ax),
                value,
                ..
            } => state.axis_events.push((ax as u32, value)),
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(ax),
                discrete,
            } => state.axis_discrete_events.push((ax as u32, discrete)),
            wl_pointer::Event::Frame => state.pointer_frames += 1,
            _ => {}
        }
    }
}

delegate_noop!(SurfaceClientData: ignore WlCompositor);
delegate_noop!(SurfaceClientData: ignore WlShm);
delegate_noop!(SurfaceClientData: ignore WlShmPool);
delegate_noop!(SurfaceClientData: ignore WlBuffer);
delegate_noop!(SurfaceClientData: ignore WlSurface);
delegate_noop!(SurfaceClientData: ignore XdgToplevel);

pub struct SurfacePeer {
    pub conn: Connection,
    pub queue: EventQueue<SurfaceClientData>,
    pub data: SurfaceClientData,
    _surface: WlSurface,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _buf: ShmBuffer,
    _registry: WlRegistry,
}

impl SurfacePeer {
    pub fn connect_and_focus(server: &mut CompositorServer) -> Result<Self, String> {
        let (srv, cli) = UnixStream::pair().map_err(|e| format!("UnixStream::pair failed: {e}"))?;
        let server_client = server
            .display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .map_err(|e| format!("insert_client failed: {e}"))?;
        let conn = Connection::from_socket(cli)
            .map_err(|e| format!("Connection::from_socket failed: {e}"))?;
        let mut queue = conn.new_event_queue::<SurfaceClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut data = SurfaceClientData::default();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            pump_client(&mut queue, &mut data);
        }
        let compositor = data.compositor.clone().ok_or("missing wl_compositor")?;
        let shm = data.shm.clone().ok_or("missing wl_shm")?;
        let wm = data.wm_base.clone().ok_or("missing xdg_wm_base")?;
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id("org.tear.RemoteTarget".to_owned());
        toplevel.set_title("Remote Target".to_owned());
        surface.commit();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            pump_client(&mut queue, &mut data);
            if data.configured {
                break;
            }
        }
        let buf = create_shm_buffer(&shm, &qh, ShmSpec::argb(640, 480, [0x22, 0x44, 0x88, 0xff]))?;
        surface.attach(Some(&buf.buffer), 0, 0);
        surface.damage_buffer(0, 0, 640, 480);
        surface.commit();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            pump_client(&mut queue, &mut data);
        }
        let target_proto_id = surface.id().protocol_id();
        let target_client_id = server_client.id();
        let window_id = server
            .state
            .windows
            .iter()
            .find_map(|(&wid, w)| {
                let surf = w.wl_surface()?;
                let same_client = surf.client().is_some_and(|c| c.id() == target_client_id);
                (same_client && surf.id().protocol_id() == target_proto_id).then_some(wid)
            })
            .ok_or_else(|| "mapped surface window not found in compositor".to_owned())?;
        server.state.dispatch(Action::FocusWindow { id: window_id });
        // Focused tiled window spans the 1280x720 output; place pointer at center.
        server.state.apply_pointer_motion((640.0, 360.0).into(), 1);
        for _ in 0..4 {
            let _ = conn.flush();
            server.pump_once()?;
            pump_client(&mut queue, &mut data);
        }
        data.clear();
        Ok(Self {
            conn,
            queue,
            data,
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _buf: buf,
            _registry: registry,
        })
    }

    pub fn flush_out(&self) {
        let _ = self.conn.flush();
    }

    pub fn read_in(&mut self) {
        pump_client(&mut self.queue, &mut self.data);
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }

    pub fn teardown(&mut self, server: &mut CompositorServer) {
        self._surface.attach(None, 0, 0);
        self._surface.commit();
        self._toplevel.destroy();
        self._xdg_surface.destroy();
        self._surface.destroy();
        self._buf.buffer.destroy();
        self._buf.pool.destroy();
        let _ = self.conn.flush();
        let _ = server.pump_once();
    }
}

impl SurfaceClientData {
    pub fn clear(&mut self) {
        self.motion_events.clear();
        self.button_events.clear();
        self.axis_events.clear();
        self.axis_discrete_events.clear();
        self.pointer_frames = 0;
        self.key_events.clear();
    }
}

#[derive(Default)]
pub struct VpClientData {
    pub globals: BTreeMap<String, u32>,
    pub vp_mgr: Option<ZwlrVirtualPointerManagerV1>,
    pub vk_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    pub seat: Option<WlSeat>,
    pub output: Option<WlOutput>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
}

impl Dispatch<WlRegistry, ()> for VpClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface.clone(), version);
            match interface.as_str() {
                "zwlr_virtual_pointer_manager_v1" if state.vp_mgr.is_none() => {
                    state.vp_mgr = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" if state.vk_mgr.is_none() => {
                    state.vk_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wp_security_context_manager_v1" if state.sec_ctx_mgr.is_none() => {
                    state.sec_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(VpClientData: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(VpClientData: ignore ZwlrVirtualPointerV1);
delegate_noop!(VpClientData: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(VpClientData: ignore ZwpVirtualKeyboardV1);
delegate_noop!(VpClientData: ignore WlSeat);
delegate_noop!(VpClientData: ignore WlOutput);
delegate_noop!(VpClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(VpClientData: ignore WpSecurityContextV1);

pub struct DirectVpPeer {
    pub conn: Connection,
    pub queue: EventQueue<VpClientData>,
    pub qh: QueueHandle<VpClientData>,
    pub data: VpClientData,
    pub vp: ZwlrVirtualPointerV1,
    _registry: WlRegistry,
}

impl DirectVpPeer {
    pub fn connect(server: &mut CompositorServer, with_output: bool) -> Result<Self, String> {
        let conn = connect_pair(&mut server.display, ClientState::default())?;
        let mut queue = conn.new_event_queue::<VpClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut data = VpClientData::default();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            pump_client(&mut queue, &mut data);
        }
        let mgr = data
            .vp_mgr
            .clone()
            .ok_or("missing zwlr_virtual_pointer_manager_v1")?;
        let vp = if with_output {
            mgr.create_virtual_pointer_with_output(
                data.seat.as_ref(),
                data.output.as_ref(),
                &qh,
                (),
            )
        } else {
            mgr.create_virtual_pointer(data.seat.as_ref(), &qh, ())
        };
        let _ = conn.flush();
        server.pump_once()?;
        Ok(Self {
            conn,
            queue,
            qh,
            data,
            vp,
            _registry: registry,
        })
    }

    pub fn flush_out(&self) {
        let _ = self.conn.flush();
    }

    pub fn read_in(&mut self) {
        pump_client(&mut self.queue, &mut self.data);
    }
}

impl Drop for DirectVpPeer {
    fn drop(&mut self) {
        self.vp.destroy();
        let _ = self.conn.flush();
    }
}

pub struct DirectVkPeer {
    pub conn: Connection,
    pub queue: EventQueue<VpClientData>,
    pub data: VpClientData,
    pub vk: ZwpVirtualKeyboardV1,
    _registry: WlRegistry,
}

impl DirectVkPeer {
    pub fn connect(server: &mut CompositorServer) -> Result<Self, String> {
        let conn = connect_pair(&mut server.display, ClientState::default())?;
        let mut queue = conn.new_event_queue::<VpClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut data = VpClientData::default();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            pump_client(&mut queue, &mut data);
        }
        let mgr = data
            .vk_mgr
            .clone()
            .ok_or("missing zwp_virtual_keyboard_manager_v1")?;
        let seat = data.seat.clone().ok_or("missing wl_seat")?;
        let vk = mgr.create_virtual_keyboard(&seat, &qh, ());
        let mapper = KeysymMapper::default_us();
        let keymap = mapper.keymap_bytes();
        let fd = memfd_create(c"kylver-tear-vk", MemfdFlags::CLOEXEC)
            .map_err(|e| format!("memfd_create failed: {e}"))?;
        let mut file = std::fs::File::from(fd);
        file.write_all(&keymap)
            .map_err(|e| format!("write keymap failed: {e}"))?;
        let size = u32::try_from(keymap.len()).map_err(|e| format!("keymap len overflow: {e}"))?;
        vk.keymap(KeymapFormat::XkbV1 as u32, file.as_fd(), size);
        let _ = conn.flush();
        server.pump_once()?;
        Ok(Self {
            conn,
            queue,
            data,
            vk,
            _registry: registry,
        })
    }

    pub fn flush_out(&self) {
        let _ = self.conn.flush();
    }

    pub fn read_in(&mut self) {
        pump_client(&mut self.queue, &mut self.data);
    }
}

impl Drop for DirectVkPeer {
    fn drop(&mut self) {
        self.vk.destroy();
        let _ = self.conn.flush();
    }
}

pub struct EisSenderClient {
    ctx: ei::Context,
    _events: EiConvertEventStream,
    pointer: Option<reis::event::Device>,
    keyboard: Option<reis::event::Device>,
    serial: u32,
}

impl EisSenderClient {
    pub async fn connect_and_negotiate(
        fd: OwnedFd,
        expected_granted: u32,
    ) -> Result<Self, (String, String)> {
        let stream = UnixStream::from(fd);
        stream
            .set_nonblocking(true)
            .map_err(|e| ("eis-nonblock".to_owned(), e.to_string()))?;
        let ctx = ei::Context::new(stream).map_err(|e| ("eis-ctx".to_owned(), e.to_string()))?;
        let (_conn, mut events) = tokio::time::timeout(
            Duration::from_secs(4),
            ctx.handshake_tokio("kylver-tear-rd-client", ei::handshake::ContextType::Sender),
        )
        .await
        .map_err(|_| ("eis-handshake-timeout".to_owned(), "timeout".to_owned()))?
        .map_err(|e| ("eis-handshake".to_owned(), e.to_string()))?;

        let mut pointer = None;
        let mut keyboard = None;
        let mut serial = 0_u32;
        let expect_ptr = (expected_granted & DEVICE_POINTER) != 0;
        let expect_kbd = (expected_granted & DEVICE_KEYBOARD) != 0;
        let expect_touch = (expected_granted & DEVICE_TOUCH) != 0;
        let mut saw_seat = false;
        let deadline = Instant::now() + Duration::from_secs(4);
        while !saw_seat || (expect_ptr && pointer.is_none()) || (expect_kbd && keyboard.is_none()) {
            let maybe_ev = tokio::time::timeout(Duration::from_secs(2), next_ei_event(&mut events))
                .await
                .map_err(|_| {
                    (
                        "eis-ev-timeout".to_owned(),
                        "timed out waiting for EIS devices".to_owned(),
                    )
                })?;
            let Some(Ok(ev)) = maybe_ev else {
                return Err((
                    "eis-ev-closed".to_owned(),
                    "EIS stream closed during negotiation".to_owned(),
                ));
            };
            match ev {
                EiEvent::SeatAdded(seat_ev) => {
                    saw_seat = true;
                    // Request every capability; verify DeviceResumed only returns granted ones.
                    seat_ev.seat.bind_capabilities(
                        DeviceCapability::Keyboard
                            | DeviceCapability::Text
                            | DeviceCapability::Pointer
                            | DeviceCapability::PointerAbsolute
                            | DeviceCapability::Button
                            | DeviceCapability::Scroll
                            | DeviceCapability::Touch,
                    );
                    let _ = ctx.flush();
                }
                EiEvent::DeviceResumed(dev_ev) => {
                    serial = dev_ev.serial;
                    if dev_ev.device.interface::<ei::Pointer>().is_some() {
                        if !expect_ptr {
                            return Err((
                                "eis-ungranted-pointer".to_owned(),
                                format!(
                                    "EIS resumed pointer without POINTER grant ({expected_granted})"
                                ),
                            ));
                        }
                        dev_ev.device.device().start_emulating(dev_ev.serial, 1);
                        pointer = Some(dev_ev.device);
                    } else if dev_ev.device.interface::<ei::PointerAbsolute>().is_some() {
                        if !expect_ptr {
                            return Err((
                                "eis-ungranted-pointer-abs".to_owned(),
                                format!(
                                    "EIS resumed pointer_abs without POINTER grant ({expected_granted})"
                                ),
                            ));
                        }
                    } else if dev_ev.device.interface::<ei::Keyboard>().is_some() {
                        if !expect_kbd {
                            return Err((
                                "eis-ungranted-keyboard".to_owned(),
                                format!(
                                    "EIS resumed keyboard without KEYBOARD grant ({expected_granted})"
                                ),
                            ));
                        }
                        dev_ev.device.device().start_emulating(dev_ev.serial, 1);
                        keyboard = Some(dev_ev.device);
                    } else if dev_ev.device.interface::<ei::Touchscreen>().is_some()
                        && !expect_touch
                    {
                        return Err((
                            "eis-ungranted-touch".to_owned(),
                            format!(
                                "EIS resumed touchscreen without TOUCHSCREEN grant ({expected_granted})"
                            ),
                        ));
                    }
                    let _ = ctx.flush();
                }
                EiEvent::Disconnected(disc) => {
                    return Err((
                        "eis-disconnected".to_owned(),
                        format!("EIS disconnected early: {disc:?}"),
                    ));
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err((
                    "eis-negotiate-deadline".to_owned(),
                    "deadline exceeded".to_owned(),
                ));
            }
        }

        Ok(Self {
            ctx,
            _events: events,
            pointer,
            keyboard,
            serial,
        })
    }

    pub fn send_motion(&self, dx: f32, dy: f32, time_us: u64) -> bool {
        let Some(dev) = self.pointer.as_ref() else {
            return false;
        };
        let Some(ptr) = dev.interface::<ei::Pointer>() else {
            return false;
        };
        ptr.motion_relative(dx, dy);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }

    pub fn send_button(&self, button: u32, pressed: bool, time_us: u64) -> bool {
        let Some(dev) = self.pointer.as_ref() else {
            return false;
        };
        let Some(btn) = dev.interface::<ei::Button>() else {
            return false;
        };
        let st = if pressed {
            ei::button::ButtonState::Press
        } else {
            ei::button::ButtonState::Released
        };
        btn.button(button, st);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }

    pub fn send_key(&self, key: u32, pressed: bool, time_us: u64) -> bool {
        let Some(dev) = self.keyboard.as_ref() else {
            return false;
        };
        let Some(kbd) = dev.interface::<ei::Keyboard>() else {
            return false;
        };
        let st = if pressed {
            ei::keyboard::KeyState::Press
        } else {
            ei::keyboard::KeyState::Released
        };
        kbd.key(key, st);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }

    pub fn send_scroll_discrete(&self, dx: i32, dy: i32, time_us: u64) -> bool {
        let Some(dev) = self.pointer.as_ref() else {
            return false;
        };
        let Some(scroll) = dev.interface::<ei::Scroll>() else {
            return false;
        };
        scroll.scroll_discrete(dx, dy);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }
}

pub async fn next_ei_event(
    events: &mut EiConvertEventStream,
) -> Option<Result<EiEvent, reis::Error>> {
    poll_fn(|cx| Pin::new(&mut *events).poll_next(cx)).await
}

fn pump_client<T>(queue: &mut EventQueue<T>, data: &mut T) {
    let _ = queue.dispatch_pending(data);
    if let Some(guard) = queue.prepare_read() {
        let _ = guard.read();
    }
    let _ = queue.dispatch_pending(data);
}
