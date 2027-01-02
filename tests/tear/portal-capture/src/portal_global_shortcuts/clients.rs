// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::Arc,
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{Action, Size};
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    xx_hotkey_manager_v1::XxHotkeyManagerV1,
    xx_hotkey_v1::{self, XxHotkeyV1},
};
use kylver_tokens::{SemanticTokens, ThemeStore};
use smithay::{
    backend::input::{
        Axis, AxisRelativeDirection, AxisSource, Device, DeviceCapability,
        Event as InputEventTrait, InputBackend, InputEvent, PointerAxisEvent, UnusedEvent,
    },
    reexports::wayland_server::{Display, Resource},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState as WlKeyState, WlKeyboard},
        wl_pointer::{self, ButtonState as WlButtonState, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::{
        keyboard_shortcuts_inhibit::zv1::client::{
            zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
            zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
        },
        security_context::v1::client::{
            wp_security_context_manager_v1::WpSecurityContextManagerV1,
            wp_security_context_v1::WpSecurityContextV1,
        },
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};

use crate::wayland_util::{ShmBuffer, ShmSpec, connect_pair, create_shm_buffer};

#[derive(Default)]
pub struct XxSlotEvents {
    pub triggered: Vec<(u32, String)>,
    pub released: Vec<u32>,
    pub revoked: Vec<(u32, String)>,
}

#[derive(Default)]
pub struct XxClientData {
    pub globals: BTreeMap<String, u32>,
    pub xx_mgr: Option<XxHotkeyManagerV1>,
    pub bridge_mgr: Option<KylverPortalBridgeManagerV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub slot_events: BTreeMap<u8, XxSlotEvents>,
}

impl Dispatch<WlRegistry, ()> for XxClientData {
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
                "xx_hotkey_manager_v1" if state.xx_mgr.is_none() => {
                    state.xx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_portal_bridge_manager_v1" if state.bridge_mgr.is_none() => {
                    state.bridge_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wp_security_context_manager_v1" if state.sec_ctx_mgr.is_none() => {
                    state.sec_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XxHotkeyV1, u8> for XxClientData {
    fn event(
        state: &mut Self,
        _: &XxHotkeyV1,
        event: xx_hotkey_v1::Event,
        slot: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let bucket = state.slot_events.entry(*slot).or_default();
        match event {
            xx_hotkey_v1::Event::Triggered {
                time_msec,
                activation_token,
            } => bucket.triggered.push((time_msec, activation_token)),
            xx_hotkey_v1::Event::Released { time_msec } => bucket.released.push(time_msec),
            xx_hotkey_v1::Event::Revoked { reason, message } => {
                let raw = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                bucket.revoked.push((raw, message));
            }
            _ => {}
        }
    }
}

delegate_noop!(XxClientData: ignore XxHotkeyManagerV1);
delegate_noop!(XxClientData: ignore KylverPortalBridgeManagerV1);
delegate_noop!(XxClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(XxClientData: ignore WpSecurityContextV1);

pub struct XxPeer {
    pub conn: Connection,
    pub queue: EventQueue<XxClientData>,
    pub qh: QueueHandle<XxClientData>,
    pub data: XxClientData,
    pub slots: BTreeMap<u8, XxHotkeyV1>,
    _registry: WlRegistry,
}

impl XxPeer {
    pub fn connect(server: &mut CompositorServer, app_id: &str) -> Result<Self, String> {
        let conn = connect_pair(&mut server.display, ClientState::default())?;
        let mut queue = conn.new_event_queue::<XxClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut data = XxClientData::default();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut data);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut data);
        }
        if let Some(mgr) = data.xx_mgr.as_ref() {
            mgr.set_app_id(app_id.to_owned());
            let _ = conn.flush();
            server.pump_once()?;
        }
        Ok(Self {
            conn,
            queue,
            qh,
            data,
            slots: BTreeMap::new(),
            _registry: registry,
        })
    }

    pub fn flush_out(&self) {
        let _ = self.conn.flush();
    }

    pub fn read_in(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.data);
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.queue.dispatch_pending(&mut self.data);
    }

    pub fn drain_slot(&mut self, slot: u8) -> XxSlotEvents {
        self.data.slot_events.remove(&slot).unwrap_or_default()
    }

    pub fn clear_all_events(&mut self) {
        self.data.slot_events.clear();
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
    inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    pub configured: bool,
    pub key_events: Vec<(u32, bool)>,
    pub button_events: Vec<(u32, bool)>,
    pub inhibitor_active: bool,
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
                "zwp_keyboard_shortcuts_inhibit_manager_v1" if state.inhibit_mgr.is_none() => {
                    state.inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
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
        if let wl_pointer::Event::Button {
            button,
            state: WEnum::Value(st),
            ..
        } = event
        {
            state
                .button_events
                .push((button, st == WlButtonState::Pressed));
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for SurfaceClientData {
    fn event(
        state: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => state.inhibitor_active = true,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => state.inhibitor_active = false,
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
delegate_noop!(SurfaceClientData: ignore ZwpKeyboardShortcutsInhibitManagerV1);

pub struct SurfacePeer {
    pub conn: Connection,
    pub queue: EventQueue<SurfaceClientData>,
    pub qh: QueueHandle<SurfaceClientData>,
    pub data: SurfaceClientData,
    pub surface: WlSurface,
    pub _xdg_surface: XdgSurface,
    pub _toplevel: XdgToplevel,
    pub _buf: ShmBuffer,
    pub inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    _registry: WlRegistry,
}

impl SurfacePeer {
    pub fn connect_and_focus(server: &mut CompositorServer) -> Result<Self, String> {
        let (srv, cli) =
            std::os::unix::net::UnixStream::pair().map_err(|e| format!("pair failed: {e}"))?;
        let server_client = server
            .display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .map_err(|e| format!("insert surface client failed: {e}"))?;
        let conn = Connection::from_socket(cli).map_err(|e| format!("surface conn failed: {e}"))?;
        let mut queue = conn.new_event_queue::<SurfaceClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut data = SurfaceClientData::default();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut data);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut data);
        }
        let compositor = data.compositor.clone().ok_or("missing wl_compositor")?;
        let shm = data.shm.clone().ok_or("missing wl_shm")?;
        let wm = data.wm_base.clone().ok_or("missing xdg_wm_base")?;
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id("org.tear.FocusTarget".to_owned());
        toplevel.set_title("Focus Target".to_owned());
        surface.commit();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut data);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut data);
            if data.configured {
                break;
            }
        }
        let buf = create_shm_buffer(&shm, &qh, ShmSpec::argb(64, 64, [255, 0, 0, 255]))?;
        surface.attach(Some(&buf.buffer), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        for _ in 0..6 {
            let _ = conn.flush();
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut data);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut data);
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
        // Ensure pointer is over the window too so pointer button events deliver if unconsumed.
        server.state.apply_pointer_motion((100.0, 100.0).into(), 1);
        for _ in 0..4 {
            let _ = conn.flush();
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut data);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut data);
        }
        data.key_events.clear();
        data.button_events.clear();
        Ok(Self {
            conn,
            queue,
            qh,
            data,
            surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _buf: buf,
            inhibitor: None,
            _registry: registry,
        })
    }

    pub fn set_inhibit(&mut self, enable: bool) -> Result<(), String> {
        if enable {
            if self.inhibitor.is_none() {
                let mgr = self
                    .data
                    .inhibit_mgr
                    .as_ref()
                    .ok_or("missing zwp_keyboard_shortcuts_inhibit_manager_v1")?;
                let seat = self.data.seat.as_ref().ok_or("missing wl_seat")?;
                self.inhibitor = Some(mgr.inhibit_shortcuts(&self.surface, seat, &self.qh, ()));
            }
        } else if let Some(inh) = self.inhibitor.take() {
            inh.destroy();
            self.data.inhibitor_active = false;
        }
        Ok(())
    }

    pub fn flush_out(&self) {
        let _ = self.conn.flush();
    }

    pub fn read_in(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.data);
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.queue.dispatch_pending(&mut self.data);
    }

    pub fn clear_input(&mut self) {
        self.data.key_events.clear();
        self.data.button_events.clear();
    }

    pub fn teardown(&mut self, server: &mut CompositorServer) {
        if let Some(inh) = self.inhibitor.take() {
            inh.destroy();
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self._toplevel.destroy();
        self._xdg_surface.destroy();
        self.surface.destroy();
        self._buf.buffer.destroy();
        self._buf.pool.destroy();
        let _ = self.conn.flush();
        let _ = server.pump_once();
    }
}

pub struct CompositorServer {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub ipc: kylver_compositor::ipc::IpcServer,
    listener: UnixListener,
    pub socket_path: PathBuf,
    ipc_sock_path: PathBuf,
}

impl CompositorServer {
    pub fn start(
        socket_path: PathBuf,
        keybinds_path: PathBuf,
        settings_sock_path: PathBuf,
        label: &str,
    ) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let ipc_sock_path = socket_path.with_extension("ctl.sock");
        let _ = std::fs::remove_file(&ipc_sock_path);
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind {} failed: {e}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;
        let ipc = kylver_compositor::ipc::IpcServer::bind(ipc_sock_path.clone())
            .map_err(|e| format!("IpcServer::bind failed: {e}"))?;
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
            Some(keybinds_path),
            Some(settings_sock_path),
        )
        .map_err(|e| format!("KylverState init failed: {e:?}"))?;
        state.headless_mode = true;
        Ok(Self {
            display,
            state,
            ipc,
            listener,
            socket_path,
            ipc_sock_path,
        })
    }

    pub fn send_ipc(
        &mut self,
        request: &kylver_protocol::ipc::ControlRequest,
    ) -> Result<kylver_protocol::ipc::ControlResponse, String> {
        let path = self.ipc_sock_path.clone();
        let req = request.clone();
        std::thread::scope(|scope| {
            let handle = scope.spawn(move || kylver_protocol::ipc::send_request(&path, &req));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !handle.is_finished() {
                self.ipc.poll(&mut self.state);
                let _ = self.display.flush_clients();
                if std::time::Instant::now() >= deadline {
                    return Err("IPC request timed out".to_owned());
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            self.ipc.poll(&mut self.state);
            handle
                .join()
                .map_err(|_| "IPC client thread panicked".to_owned())?
                .map_err(|e| format!("IPC send_request failed: {e}"))
        })
    }

    pub fn restart_in_place(
        &mut self,
        keybinds_path: PathBuf,
        settings_sock_path: PathBuf,
        label: &str,
    ) -> Result<(), String> {
        let sock = self.socket_path.clone();
        let placeholder = Self::start(
            sock.with_extension("restarting.sock"),
            keybinds_path.clone(),
            settings_sock_path.clone(),
            label,
        )?;
        // Drop the old server (and its UnixListener + Display) before rebinding `sock`.
        let old = std::mem::replace(self, placeholder);
        drop(old);
        let new_server = Self::start(sock, keybinds_path, settings_sock_path, label)?;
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
        self.ipc.poll(&mut self.state);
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
        let _ = std::fs::remove_file(&self.ipc_sock_path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct WheelDevice;

impl Device for WheelDevice {
    fn id(&self) -> String {
        "tear-wheel".to_owned()
    }

    fn name(&self) -> String {
        "Tear Wheel".to_owned()
    }

    fn has_capability(&self, cap: DeviceCapability) -> bool {
        cap == DeviceCapability::Pointer
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct WheelAxisEvent {
    time_us: u64,
}

impl InputEventTrait<WheelBackend> for WheelAxisEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> WheelDevice {
        WheelDevice
    }
}

impl PointerAxisEvent<WheelBackend> for WheelAxisEvent {
    fn amount(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Vertical => Some(15.0),
            Axis::Horizontal => None,
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Vertical => Some(120.0),
            Axis::Horizontal => None,
        }
    }

    fn source(&self) -> AxisSource {
        AxisSource::Wheel
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

struct WheelBackend;

impl InputBackend for WheelBackend {
    type Device = WheelDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = WheelAxisEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
}

pub fn inject_pointer_axis(state: &mut KylverState, time_msec: u32) {
    state.handle_input_event::<WheelBackend>(InputEvent::PointerAxis {
        event: WheelAxisEvent {
            time_us: u64::from(time_msec) * 1000,
        },
    });
}
