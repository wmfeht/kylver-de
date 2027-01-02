// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs::File;
use std::os::fd::AsFd;

use kylver_compositor::state::ClientState;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_output::WlOutput,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

use kylver_tear_support::wire::IsolatedCompositor;

struct ClientDispatch;

trait OnEvent<I: Proxy>: Sized {
    fn on_event(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);

    fn on_child(
        _opcode: u16,
        _qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        panic!("unexpected child object for {}", I::interface().name);
    }
}

kylver_tear_support::impl_client_dispatch!(ClientDispatch, OnEvent);

#[derive(Default)]
pub struct InhibitClientState {
    pub compositor: Option<WlCompositor>,
    pub shm: Option<WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub seat: Option<WlSeat>,
    pub seat_global: Option<(u32, u32)>,
    pub keyboard: Option<WlKeyboard>,
    pub inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    pub pending_configure: Option<u32>,
    pub kbd_focused: bool,
    pub pressed_keys: BTreeSet<u32>,
    pub key_events: Vec<(u32, bool)>,
    pub modifiers_depressed: u32,
    pub active_events: usize,
    pub inactive_events: usize,
}

wayland_client::delegate_noop!(InhibitClientState: ignore WlCompositor);
wayland_client::delegate_noop!(InhibitClientState: ignore WlSurface);
wayland_client::delegate_noop!(InhibitClientState: ignore WlShm);
wayland_client::delegate_noop!(InhibitClientState: ignore WlShmPool);
wayland_client::delegate_noop!(InhibitClientState: ignore WlBuffer);
wayland_client::delegate_noop!(InhibitClientState: ignore XdgToplevel);
wayland_client::delegate_noop!(InhibitClientState: ignore ZwpKeyboardShortcutsInhibitManagerV1);

wayland_client::delegate_dispatch!(InhibitClientState: [WlRegistry: ()] => ClientDispatch);
impl OnEvent<WlRegistry> for InhibitClientState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_seat" => {
                self.seat_global = Some((name, version.min(7)));
                self.seat = Some(reg.bind(name, version.min(7), qh, ()));
            }
            "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                self.inhibit_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(InhibitClientState: [XdgWmBase: ()] => ClientDispatch);
impl OnEvent<XdgWmBase> for InhibitClientState {
    fn on_event(&mut self, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

wayland_client::delegate_dispatch!(InhibitClientState: [XdgSurface: ()] => ClientDispatch);
impl OnEvent<XdgSurface> for InhibitClientState {
    fn on_event(&mut self, _: &XdgSurface, ev: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            self.pending_configure = Some(serial);
        }
    }
}

wayland_client::delegate_dispatch!(InhibitClientState: [WlSeat: ()] => ClientDispatch);
impl OnEvent<WlSeat> for InhibitClientState {
    fn on_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
            && caps.contains(wl_seat::Capability::Keyboard)
            && self.keyboard.is_none()
        {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(InhibitClientState: [WlKeyboard: ()] => ClientDispatch);
impl OnEvent<WlKeyboard> for InhibitClientState {
    fn on_event(&mut self, _: &WlKeyboard, ev: wl_keyboard::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Enter { keys, .. } => {
                self.kbd_focused = true;
                self.pressed_keys.clear();
                for &chunk in keys.as_chunks::<4>().0 {
                    self.pressed_keys.insert(u32::from_ne_bytes(chunk));
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                self.kbd_focused = false;
                self.pressed_keys.clear();
            }
            wl_keyboard::Event::Key { key, state, .. } => match state {
                WEnum::Value(wl_keyboard::KeyState::Pressed) => {
                    self.pressed_keys.insert(key);
                    self.key_events.push((key, true));
                }
                WEnum::Value(wl_keyboard::KeyState::Released) => {
                    self.pressed_keys.remove(&key);
                    self.key_events.push((key, false));
                }
                _ => {}
            },
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => {
                self.modifiers_depressed = mods_depressed;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(
    InhibitClientState: [ZwpKeyboardShortcutsInhibitorV1: ()] => ClientDispatch
);
impl OnEvent<ZwpKeyboardShortcutsInhibitorV1> for InhibitClientState {
    fn on_event(
        &mut self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        ev: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => self.active_events += 1,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => self.inactive_events += 1,
            _ => {}
        }
    }
}

pub struct InhibitAppClient {
    pub conn: Connection,
    pub queue: EventQueue<InhibitClientState>,
    pub state: InhibitClientState,
    pub inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub _toplevel: XdgToplevel,
    pub _registry: WlRegistry,
    pub _pool: WlShmPool,
    pub buffer: WlBuffer,
    pub _memfd: File,
    pub surface_alive: bool,
    pub mapped: bool,
}

impl InhibitAppClient {
    pub fn connect_and_map(comp: &mut IsolatedCompositor, size: (i32, i32)) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::default());
        let conn = Connection::from_socket(cli).expect("inhibit client Connection");
        let mut queue = conn.new_event_queue::<InhibitClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = InhibitClientState::default();

        pump_queue(&conn, &mut queue, &mut state, comp);
        pump_queue(&conn, &mut queue, &mut state, comp);

        let compositor = state.compositor.clone().expect("wl_compositor");
        let shm = state.shm.clone().expect("wl_shm");
        let wm = state.wm_base.clone().expect("xdg_wm_base");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_queue(&conn, &mut queue, &mut state, comp);

        let configure_serial = state
            .pending_configure
            .take()
            .expect("initial xdg_surface.configure");
        let (memfd, pool, buffer) = make_shm_buffer(&shm, &qh, size);
        xdg_surface.ack_configure(configure_serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        pump_queue(&conn, &mut queue, &mut state, comp);
        comp.settle_animations();

        Self {
            conn,
            queue,
            state,
            inhibitor: None,
            surface,
            xdg_surface,
            _toplevel: toplevel,
            _registry: registry,
            _pool: pool,
            buffer,
            _memfd: memfd,
            surface_alive: true,
            mapped: true,
        }
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }

    pub fn create_inhibitor(&mut self, comp: &mut IsolatedCompositor) -> bool {
        if !self.surface_alive || self.inhibitor.is_some() {
            return false;
        }
        let mgr = self.state.inhibit_mgr.clone().expect("inhibit manager");
        let seat = self.state.seat.clone().expect("wl_seat");
        let qh = self.queue.handle();
        let inh = mgr.inhibit_shortcuts(&self.surface, &seat, &qh, ());
        self.inhibitor = Some(inh);
        self.pump(comp);
        true
    }

    pub fn destroy_inhibitor(&mut self, comp: &mut IsolatedCompositor) -> bool {
        let Some(inh) = self.inhibitor.take() else {
            return false;
        };
        inh.destroy();
        self.pump(comp);
        true
    }

    pub fn unmap(&mut self, comp: &mut IsolatedCompositor) {
        if !self.surface_alive || !self.mapped {
            return;
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.mapped = false;
        self.pump(comp);
    }

    pub fn remap(&mut self, comp: &mut IsolatedCompositor) {
        if !self.surface_alive || self.mapped {
            return;
        }
        self.surface.attach(Some(&self.buffer), 0, 0);
        self.surface.commit();
        self.pump(comp);
        if let Some(serial) = self.state.pending_configure.take() {
            self.xdg_surface.ack_configure(serial);
            self.surface.attach(Some(&self.buffer), 0, 0);
            self.surface.commit();
            self.pump(comp);
        }
        self.mapped = true;
    }

    pub fn destroy_surface(&mut self, comp: &mut IsolatedCompositor) {
        if !self.surface_alive {
            return;
        }
        self.surface.destroy();
        self.surface_alive = false;
        self.mapped = false;
        self.pump(comp);
    }
}

#[derive(Default)]
pub struct OsdShellState {
    manager: Option<KylverShellManagerV1>,
    pub labels: Vec<String>,
}

wayland_client::delegate_dispatch!(OsdShellState: [WlRegistry: ()] => ClientDispatch);
impl OnEvent<WlRegistry> for OsdShellState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "kylver_shell_manager_v1"
        {
            self.manager = Some(reg.bind(name, version.min(5), qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(OsdShellState: [KylverShellManagerV1: ()] => ClientDispatch);
impl OnEvent<KylverShellManagerV1> for OsdShellState {
    fn on_event(
        &mut self,
        _: &KylverShellManagerV1,
        ev: kylver_shell_manager_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        let kylver_shell_manager_v1::Event::ShellCommand {
            target,
            action,
            args_json,
            ..
        } = ev
        else {
            return;
        };
        if target != "osd" || action != "show" {
            return;
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&args_json)
            && let Some(label) = parsed
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|obj| obj.get("label"))
                .and_then(serde_json::Value::as_str)
        {
            self.labels.push(label.to_owned());
        }
    }
}

pub struct OsdShellClient {
    pub conn: Connection,
    pub queue: EventQueue<OsdShellState>,
    pub state: OsdShellState,
    pub _registry: WlRegistry,
}

impl OsdShellClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("osd shell Connection");
        let mut queue = conn.new_event_queue::<OsdShellState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = OsdShellState::default();
        pump_queue(&conn, &mut queue, &mut state, comp);
        pump_queue(&conn, &mut queue, &mut state, comp);
        Self {
            conn,
            queue,
            state,
            _registry: registry,
        }
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }

    pub fn drain_labels(&mut self, comp: &mut IsolatedCompositor) -> Vec<String> {
        self.pump(comp);
        std::mem::take(&mut self.state.labels)
    }
}

#[derive(Default)]
pub struct LockerState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    output: Option<WlOutput>,
    lock_mgr: Option<ExtSessionLockManagerV1>,
    pub locked_events: usize,
    pub finished_events: usize,
    pending_configure: Option<u32>,
}

wayland_client::delegate_noop!(LockerState: ignore WlCompositor);
wayland_client::delegate_noop!(LockerState: ignore WlSurface);
wayland_client::delegate_noop!(LockerState: ignore WlShm);
wayland_client::delegate_noop!(LockerState: ignore WlShmPool);
wayland_client::delegate_noop!(LockerState: ignore WlBuffer);
wayland_client::delegate_noop!(LockerState: ignore WlOutput);
wayland_client::delegate_noop!(LockerState: ignore ExtSessionLockManagerV1);

wayland_client::delegate_dispatch!(LockerState: [WlRegistry: ()] => ClientDispatch);
impl OnEvent<WlRegistry> for LockerState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_output" if self.output.is_none() => {
                self.output = Some(reg.bind(name, version.min(4), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(LockerState: [ExtSessionLockV1: ()] => ClientDispatch);
impl OnEvent<ExtSessionLockV1> for LockerState {
    fn on_event(
        &mut self,
        _: &ExtSessionLockV1,
        ev: ext_session_lock_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_session_lock_v1::Event::Locked => self.locked_events += 1,
            ext_session_lock_v1::Event::Finished => self.finished_events += 1,
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(LockerState: [ExtSessionLockSurfaceV1: ()] => ClientDispatch);
impl OnEvent<ExtSessionLockSurfaceV1> for LockerState {
    fn on_event(
        &mut self,
        _: &ExtSessionLockSurfaceV1,
        ev: ext_session_lock_surface_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = ev {
            self.pending_configure = Some(serial);
        }
    }
}

struct ActiveLock {
    lock: ExtSessionLockV1,
    _lock_surface: ExtSessionLockSurfaceV1,
    _surface: WlSurface,
    _pool: WlShmPool,
    _buffer: WlBuffer,
    _memfd: File,
}

pub struct LockerClient {
    conn: Connection,
    queue: EventQueue<LockerState>,
    pub state: LockerState,
    _registry: WlRegistry,
    active: Option<ActiveLock>,
}

impl LockerClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("locker Connection");
        let mut queue = conn.new_event_queue::<LockerState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = LockerState::default();
        pump_queue(&conn, &mut queue, &mut state, comp);
        pump_queue(&conn, &mut queue, &mut state, comp);
        Self {
            conn,
            queue,
            state,
            _registry: registry,
            active: None,
        }
    }

    pub fn has_active_lock(&self) -> bool {
        self.active.is_some()
    }

    pub fn lock(&mut self, comp: &mut IsolatedCompositor) -> bool {
        if self.active.is_some() {
            return false;
        }
        let mgr = self.state.lock_mgr.clone().expect("lock manager");
        let compositor = self.state.compositor.clone().expect("wl_compositor");
        let shm = self.state.shm.clone().expect("wl_shm");
        let output = self.state.output.clone().expect("wl_output");
        let qh = self.queue.handle();

        let prev_locked = self.state.locked_events;
        let prev_finished = self.state.finished_events;
        let lock = mgr.lock(&qh, ());
        let surface = compositor.create_surface(&qh, ());
        let lock_surface = lock.get_lock_surface(&surface, &output, &qh, ());
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);

        if self.state.finished_events > prev_finished {
            lock.destroy();
            pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
            return false;
        }

        let (memfd, pool, buffer) = make_shm_buffer(&shm, &qh, (1280, 720));
        if let Some(serial) = self.state.pending_configure.take() {
            lock_surface.ack_configure(serial);
        }
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
        let _ = comp.state.mark_all_outputs_locked_frame_presented();
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);

        if self.state.locked_events <= prev_locked {
            pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
        }
        self.active = Some(ActiveLock {
            lock,
            _lock_surface: lock_surface,
            _surface: surface,
            _pool: pool,
            _buffer: buffer,
            _memfd: memfd,
        });
        true
    }

    pub fn unlock(&mut self, comp: &mut IsolatedCompositor) -> bool {
        let Some(active) = self.active.take() else {
            return false;
        };
        active.lock.unlock_and_destroy();
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
        true
    }

    pub fn drop_handle(&mut self) {
        self.active = None;
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }
}

pub fn pump_queue<S: 'static>(
    conn: &Connection,
    queue: &mut EventQueue<S>,
    state: &mut S,
    comp: &mut IsolatedCompositor,
) {
    for _ in 0..5 {
        let _ = conn.flush();
        comp.dispatch();
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(state);
    }
}

pub fn make_shm_buffer<S>(
    shm: &WlShm,
    qh: &QueueHandle<S>,
    (width, height): (i32, i32),
) -> (File, WlShmPool, WlBuffer)
where
    S: wayland_client::Dispatch<WlShmPool, ()> + wayland_client::Dispatch<WlBuffer, ()> + 'static,
{
    let fd = memfd_create(c"tear-inhibit-shm", MemfdFlags::CLOEXEC).expect("memfd_create");
    let memfd = File::from(fd);
    let stride = width * 4;
    let byte_len = usize::try_from(stride * height).expect("positive byte_len");
    memfd.set_len(byte_len as u64).expect("set_len shm buffer");
    let pool = shm.create_pool(memfd.as_fd(), stride * height, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, ShmFormat::Argb8888, qh, ());
    (memfd, pool, buffer)
}
