// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_compositor::state::ClientState;
use kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::{
    InputCaptureCapability, KylverPortalBridgeManagerV1,
};
use kylver_protocol::wayland::client::kylver_portal_input_capture_v1::{
    self, KylverPortalInputCaptureV1,
};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
};
use kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_server::Client as ServerClient;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::WlDataDevice,
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_source::WlDataSource,
    wl_keyboard::{self, WlKeyboard},
    wl_output::WlOutput,
    wl_pointer::{self, WlPointer},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::{self, WlSurface},
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_positioner::{self, XdgPositioner},
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

use kylver_tear_support::wire::IsolatedCompositor;

struct WarpDispatch;

trait OnWarpEvent<I: Proxy>: Sized {
    fn on_event(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);
}

impl<I: Proxy, C: wayland_client::Dispatch<I, ()> + OnWarpEvent<I>>
    wayland_client::Dispatch<I, (), C> for WarpDispatch
{
    fn event(c: &mut C, p: &I, ev: I::Event, _: &(), _: &Connection, qh: &QueueHandle<C>) {
        c.on_event(p, ev, qh);
    }
}

#[derive(Default)]
pub struct WarpClientData {
    pub compositor: Option<WlCompositor>,
    pub subcompositor: Option<WlSubcompositor>,
    pub shm: Option<WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub seat: Option<WlSeat>,
    pub ddm: Option<WlDataDeviceManager>,
    pub data_device: Option<WlDataDevice>,
    pub pointer: Option<WlPointer>,
    pub keyboard: Option<WlKeyboard>,
    pub pointer_warp: Option<WpPointerWarpV1>,
    pub pointer_warp_version: Option<u32>,
    pub constraints: Option<ZwpPointerConstraintsV1>,
    pub rel_mgr: Option<ZwpRelativePointerManagerV1>,
    pub rel_pointer: Option<ZwpRelativePointerV1>,
    pub inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    pub idle_notifier: Option<ExtIdleNotifierV1>,
    pub viewporter: Option<WpViewporter>,
    pub activation: Option<XdgActivationV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub outputs: HashMap<u32, WlOutput>,
    pub entered_outputs: HashMap<ObjectId, HashSet<u32>>,
    pub pending_configures: HashMap<ObjectId, u32>,
    pub entered_surface: Option<ObjectId>,
    pub destroyed_entered_surface: Option<ObjectId>,
    pub last_enter_serial: Option<u32>,
    pub stale_enter_serial: Option<u32>,
    pub last_button_serial: Option<u32>,
    pub last_kbd_serial: Option<u32>,
    pub last_local: Option<(f64, f64)>,
    pub enters: usize,
    pub leaves: usize,
    pub motions: usize,
    pub buttons: usize,
    pub rel_motions: usize,
    pub enter_leave_violation: Option<String>,
    pub locked: bool,
    pub unlocks: usize,
    pub confined: bool,
    pub unconfines: usize,
    pub inhibited: bool,
    pub idle_idled: bool,
    pub idle_resumes: usize,
    pub last_activation_token: Option<String>,
}

impl WarpClientData {
    pub fn reset_step_counters(&mut self) {
        self.enters = 0;
        self.leaves = 0;
        self.motions = 0;
        self.buttons = 0;
        self.rel_motions = 0;
        self.unlocks = 0;
        self.unconfines = 0;
        self.enter_leave_violation = None;
    }

    pub fn warp(&self, surface: &WlSurface, pointer: &WlPointer, x: f64, y: f64, serial: u32) {
        self.pointer_warp
            .as_ref()
            .expect("wp_pointer_warp_v1")
            .warp_pointer(surface, pointer, x, y, serial);
    }

    pub fn warp_default(&self, surface: &WlSurface, x: f64, y: f64, serial: u32) {
        let ptr = self.pointer.as_ref().expect("wl_pointer");
        self.warp(surface, ptr, x, y, serial);
    }

    pub fn entered_output_names(&self, surf: &WlSurface) -> HashSet<u32> {
        self.entered_outputs
            .get(&surf.id())
            .cloned()
            .unwrap_or_default()
    }
}

wayland_client::delegate_noop!(WarpClientData: ignore WlCompositor);
wayland_client::delegate_noop!(WarpClientData: ignore WlSubcompositor);
wayland_client::delegate_noop!(WarpClientData: ignore WlSubsurface);
wayland_client::delegate_noop!(WarpClientData: ignore WlShm);
wayland_client::delegate_noop!(WarpClientData: ignore WlShmPool);
wayland_client::delegate_noop!(WarpClientData: ignore WlBuffer);
wayland_client::delegate_noop!(WarpClientData: ignore WlRegion);
wayland_client::delegate_noop!(WarpClientData: ignore WlOutput);
wayland_client::delegate_noop!(WarpClientData: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(WarpClientData: ignore WlDataDevice);
wayland_client::delegate_noop!(WarpClientData: ignore WlDataSource);
wayland_client::delegate_noop!(WarpClientData: ignore XdgPositioner);
wayland_client::delegate_noop!(WarpClientData: ignore XdgToplevel);
wayland_client::delegate_noop!(WarpClientData: ignore XdgPopup);
wayland_client::delegate_noop!(WarpClientData: ignore WpPointerWarpV1);
wayland_client::delegate_noop!(WarpClientData: ignore ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(WarpClientData: ignore ZwpRelativePointerManagerV1);
wayland_client::delegate_noop!(WarpClientData: ignore ZwpKeyboardShortcutsInhibitManagerV1);
wayland_client::delegate_noop!(WarpClientData: ignore ExtIdleNotifierV1);
wayland_client::delegate_noop!(WarpClientData: ignore WpViewporter);
wayland_client::delegate_noop!(WarpClientData: ignore WpViewport);
wayland_client::delegate_noop!(WarpClientData: ignore XdgActivationV1);
wayland_client::delegate_noop!(WarpClientData: ignore WpSecurityContextManagerV1);
wayland_client::delegate_noop!(WarpClientData: ignore WpSecurityContextV1);

wayland_client::delegate_dispatch!(WarpClientData: [WlRegistry: ()] => WarpDispatch);
impl OnWarpEvent<WlRegistry> for WarpClientData {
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
            "wl_subcompositor" => self.subcompositor = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "wl_data_device_manager" => self.ddm = Some(reg.bind(name, version.min(3), qh, ())),
            "wl_output" => {
                self.outputs
                    .insert(name, reg.bind(name, version.min(4), qh, ()));
            }
            "wp_pointer_warp_v1" => {
                self.pointer_warp_version = Some(version);
                self.pointer_warp = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "zwp_pointer_constraints_v1" => {
                self.constraints = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "zwp_relative_pointer_manager_v1" => {
                self.rel_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                self.inhibit_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_idle_notifier_v1" => {
                self.idle_notifier = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wp_viewporter" => self.viewporter = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_activation_v1" => self.activation = Some(reg.bind(name, version.min(1), qh, ())),
            "wp_security_context_manager_v1" => {
                self.sec_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [XdgWmBase: ()] => WarpDispatch);
impl OnWarpEvent<XdgWmBase> for WarpClientData {
    fn on_event(&mut self, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [XdgSurface: ()] => WarpDispatch);
impl OnWarpEvent<XdgSurface> for WarpClientData {
    fn on_event(&mut self, xdg: &XdgSurface, ev: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            self.pending_configures.insert(xdg.id(), serial);
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [WlSeat: ()] => WarpDispatch);
impl OnWarpEvent<WlSeat> for WarpClientData {
    fn on_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
        else {
            return;
        };
        if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
            let ptr = seat.get_pointer(qh, ());
            if let Some(rel_mgr) = &self.rel_mgr {
                self.rel_pointer = Some(rel_mgr.get_relative_pointer(&ptr, qh, ()));
            }
            self.pointer = Some(ptr);
        }
        if caps.contains(wl_seat::Capability::Keyboard) && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [WlPointer: ()] => WarpDispatch);
impl OnWarpEvent<WlPointer> for WarpClientData {
    fn on_event(&mut self, ptr: &WlPointer, ev: wl_pointer::Event, _: &QueueHandle<Self>) {
        let is_primary = self.pointer.as_ref().is_some_and(|p| p == ptr);
        if !is_primary {
            return;
        }
        match ev {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                if self.entered_surface.is_some() && self.enter_leave_violation.is_none() {
                    self.enter_leave_violation = Some(format!(
                        "double wl_pointer.enter without leave (prev={:?}, next={:?})",
                        self.entered_surface,
                        surface.id()
                    ));
                }
                if let Some(prev) = self.last_enter_serial.replace(serial) {
                    self.stale_enter_serial = Some(prev);
                }
                self.entered_surface = Some(surface.id());
                self.last_local = Some((surface_x, surface_y));
                self.enters += 1;
            }
            wl_pointer::Event::Leave { surface, .. } => {
                let destroyed = self.destroyed_entered_surface.take();
                match self.entered_surface.take() {
                    Some(prev) if prev == surface.id() => {}
                    Some(prev)
                        if surface.id().protocol_id() == 0 && destroyed.as_ref() == Some(&prev) => {
                    }
                    other => {
                        if self.enter_leave_violation.is_none() {
                            self.enter_leave_violation = Some(format!(
                                "mismatched wl_pointer.leave (expected={other:?}, got={:?})",
                                surface.id()
                            ));
                        }
                    }
                }
                self.leaves += 1;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                self.last_local = Some((surface_x, surface_y));
                self.motions += 1;
            }
            wl_pointer::Event::Button { serial, .. } => {
                self.last_button_serial = Some(serial);
                self.buttons += 1;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [WlKeyboard: ()] => WarpDispatch);
impl OnWarpEvent<WlKeyboard> for WarpClientData {
    fn on_event(&mut self, _: &WlKeyboard, ev: wl_keyboard::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Enter { serial, .. } | wl_keyboard::Event::Key { serial, .. } => {
                self.last_kbd_serial = Some(serial);
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [ZwpRelativePointerV1: ()] => WarpDispatch);
impl OnWarpEvent<ZwpRelativePointerV1> for WarpClientData {
    fn on_event(
        &mut self,
        _: &ZwpRelativePointerV1,
        ev: zwp_relative_pointer_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if matches!(ev, zwp_relative_pointer_v1::Event::RelativeMotion { .. }) {
            self.rel_motions += 1;
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [ZwpLockedPointerV1: ()] => WarpDispatch);
impl OnWarpEvent<ZwpLockedPointerV1> for WarpClientData {
    fn on_event(
        &mut self,
        _: &ZwpLockedPointerV1,
        ev: zwp_locked_pointer_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_locked_pointer_v1::Event::Locked => self.locked = true,
            zwp_locked_pointer_v1::Event::Unlocked => {
                self.locked = false;
                self.unlocks += 1;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [ZwpConfinedPointerV1: ()] => WarpDispatch);
impl OnWarpEvent<ZwpConfinedPointerV1> for WarpClientData {
    fn on_event(
        &mut self,
        _: &ZwpConfinedPointerV1,
        ev: zwp_confined_pointer_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_confined_pointer_v1::Event::Confined => self.confined = true,
            zwp_confined_pointer_v1::Event::Unconfined => {
                self.confined = false;
                self.unconfines += 1;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [ZwpKeyboardShortcutsInhibitorV1: ()] => WarpDispatch);
impl OnWarpEvent<ZwpKeyboardShortcutsInhibitorV1> for WarpClientData {
    fn on_event(
        &mut self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        ev: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => self.inhibited = true,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => self.inhibited = false,
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [ExtIdleNotificationV1: ()] => WarpDispatch);
impl OnWarpEvent<ExtIdleNotificationV1> for WarpClientData {
    fn on_event(
        &mut self,
        _: &ExtIdleNotificationV1,
        ev: ext_idle_notification_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_idle_notification_v1::Event::Idled => self.idle_idled = true,
            ext_idle_notification_v1::Event::Resumed => {
                self.idle_idled = false;
                self.idle_resumes += 1;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [XdgActivationTokenV1: ()] => WarpDispatch);
impl OnWarpEvent<XdgActivationTokenV1> for WarpClientData {
    fn on_event(
        &mut self,
        _: &XdgActivationTokenV1,
        ev: xdg_activation_token_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = ev {
            self.last_activation_token = Some(token);
        }
    }
}

wayland_client::delegate_dispatch!(WarpClientData: [WlSurface: ()] => WarpDispatch);
impl OnWarpEvent<WlSurface> for WarpClientData {
    fn on_event(&mut self, surf: &WlSurface, ev: wl_surface::Event, _: &QueueHandle<Self>) {
        let id = surf.id();
        match ev {
            wl_surface::Event::Enter { output } => {
                if let Some((&name, _)) = self.outputs.iter().find(|(_, o)| **o == output) {
                    self.entered_outputs.entry(id).or_default().insert(name);
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some((&name, _)) = self.outputs.iter().find(|(_, o)| **o == output)
                    && let Some(set) = self.entered_outputs.get_mut(&id)
                {
                    set.remove(&name);
                }
            }
            _ => {}
        }
    }
}

pub struct ShmBuf {
    pub file: File,
    pub pool: WlShmPool,
    pub buffer: WlBuffer,
}

impl ShmBuf {
    pub fn create(shm: &WlShm, qh: &QueueHandle<WarpClientData>, size: (i32, i32)) -> Self {
        let w = size.0.max(1);
        let h = size.1.max(1);
        let stride = w * 4;
        let len = usize::try_from(stride * h).expect("positive shm len");
        let fd = memfd_create(c"kylver-tear-warp-shm", MemfdFlags::CLOEXEC).expect("memfd_create");
        let mut file = File::from(fd);
        file.write_all(&vec![0xaa_u8; len]).expect("write shm");
        let pool = shm.create_pool(file.as_fd(), stride * h, qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, ShmFormat::Argb8888, qh, ());
        Self { file, pool, buffer }
    }

    pub fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
        drop(self.file);
    }
}

pub struct SubsurfaceHandle {
    pub surface: WlSurface,
    pub subsurface: WlSubsurface,
    pub shm: Option<ShmBuf>,
}

impl SubsurfaceHandle {
    pub fn destroy(self) {
        if let Some(shm) = self.shm {
            shm.destroy();
        }
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

pub struct PopupHandle {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub popup: XdgPopup,
    pub shm: ShmBuf,
    pub sub: Option<SubsurfaceHandle>,
}

impl PopupHandle {
    pub fn destroy(self) {
        if let Some(sub) = self.sub {
            sub.destroy();
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.shm.destroy();
        self.popup.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

pub struct ToplevelHandle {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub shm: ShmBuf,
    pub popup: Option<PopupHandle>,
}

impl ToplevelHandle {
    pub fn destroy(self) {
        if let Some(popup) = self.popup {
            popup.destroy();
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.shm.destroy();
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

pub struct WarpClient {
    pub server: ServerClient,
    pub conn: Connection,
    pub queue: EventQueue<WarpClientData>,
    pub data: WarpClientData,
    pub _registry: WlRegistry,
}

impl WarpClient {
    pub fn connect(comp: &mut IsolatedCompositor, client_state: ClientState) -> Self {
        let (server, cli) = comp.insert_client(client_state);
        Self::from_stream(comp, server, cli)
    }

    pub fn connect_sandboxed(
        comp: &mut IsolatedCompositor,
        host: &mut WarpClient,
        app_id: &str,
    ) -> Self {
        let dir = tempfile::tempdir().expect("sandbox tempdir");
        let sock_path = dir.path().join("warp-sandbox.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind sandbox listener");
        listener.set_nonblocking(true).expect("nb listener");
        let close_fd =
            memfd_create(c"tear-warp-secctx-close", MemfdFlags::CLOEXEC).expect("close memfd");

        let qh = host.queue.handle();
        let mgr = host
            .data
            .sec_ctx_mgr
            .clone()
            .expect("wp_security_context_manager_v1");
        let ctx = mgr.create_listener(listener.as_fd(), close_fd.as_fd(), &qh, ());
        ctx.set_sandbox_engine("tear.sandbox".to_owned());
        ctx.set_app_id(app_id.to_owned());
        ctx.commit();
        host.pump(comp);

        let cli = UnixStream::connect(&sock_path).expect("connect sandbox sock");
        let _ = cli.set_nonblocking(true);
        let (srv, _) = listener.accept().expect("accept sandbox sock");
        let _ = srv.set_nonblocking(true);
        let _ = comp.state.take_pending_security_contexts();
        let server_client = comp
            .display
            .handle()
            .insert_client(
                srv,
                std::sync::Arc::new(ClientState::sandboxed(
                    smithay::wayland::security_context::SecurityContext {
                        sandbox_engine: Some("tear.sandbox".to_owned()),
                        app_id: Some(app_id.to_owned()),
                        instance_id: Some("warp-inst-1".to_owned()),
                        creator_client_id: host.server.id(),
                    },
                )),
            )
            .expect("insert sandboxed client");
        drop(ctx);
        drop(close_fd);
        drop(listener);
        drop(dir);
        Self::from_stream(comp, server_client, cli)
    }

    fn from_stream(
        comp: &mut IsolatedCompositor,
        server: ServerClient,
        stream: UnixStream,
    ) -> Self {
        let _ = stream.set_nonblocking(true);
        let conn = Connection::from_socket(stream).expect("Connection::from_socket");
        let queue = conn.new_event_queue::<WarpClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            server,
            conn,
            queue,
            data: WarpClientData::default(),
            _registry: registry,
        };
        this.pump(comp);
        this.pump(comp);
        if let Some(seat) = this.data.seat.clone()
            && let Some(ddm) = this.data.ddm.clone()
            && this.data.data_device.is_none()
        {
            let qh = this.queue.handle();
            this.data.data_device = Some(ddm.get_data_device(&seat, &qh, ()));
        }
        this.pump(comp);
        this
    }

    pub fn handle(&self) -> QueueHandle<WarpClientData> {
        self.queue.handle()
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            let _ = self.queue.dispatch_pending(&mut self.data);
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
        }
    }

    pub fn map_toplevel(
        &mut self,
        comp: &mut IsolatedCompositor,
        buf_size: (i32, i32),
        geom: (i32, i32, i32, i32),
    ) -> ToplevelHandle {
        let qh = self.handle();
        let compositor = self.data.compositor.clone().expect("wl_compositor");
        let shm_global = self.data.shm.clone().expect("wl_shm");
        let wm = self.data.wm_base.clone().expect("xdg_wm_base");
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        self.pump(comp);
        if let Some(serial) = self.data.pending_configures.remove(&xdg_surface.id()) {
            xdg_surface.ack_configure(serial);
        }
        let shm = ShmBuf::create(&shm_global, &qh, buf_size);
        xdg_surface.set_window_geometry(geom.0, geom.1, geom.2, geom.3);
        surface.attach(Some(&shm.buffer), 0, 0);
        surface.commit();
        self.pump(comp);
        ToplevelHandle {
            surface,
            xdg_surface,
            toplevel,
            shm,
            popup: None,
        }
    }

    pub fn create_subsurface(
        &mut self,
        comp: &mut IsolatedCompositor,
        parent: &WlSurface,
        offset: (i32, i32),
        size: Option<(i32, i32)>,
    ) -> SubsurfaceHandle {
        let qh = self.handle();
        let compositor = self.data.compositor.clone().expect("wl_compositor");
        let subcomp = self.data.subcompositor.clone().expect("wl_subcompositor");
        let surface = compositor.create_surface(&qh, ());
        let subsurface = subcomp.get_subsurface(&surface, parent, &qh, ());
        subsurface.set_position(offset.0, offset.1);
        let shm = size.map(|sz| {
            let shm_global = self.data.shm.clone().expect("wl_shm");
            let buf = ShmBuf::create(&shm_global, &qh, sz);
            surface.attach(Some(&buf.buffer), 0, 0);
            buf
        });
        surface.commit();
        parent.commit();
        self.pump(comp);
        SubsurfaceHandle {
            surface,
            subsurface,
            shm,
        }
    }

    pub fn attach_popup(
        &mut self,
        comp: &mut IsolatedCompositor,
        parent_xdg: &XdgSurface,
        anchor_rect: (i32, i32, i32, i32),
        size: (i32, i32),
        geom_loc: (i32, i32),
    ) -> PopupHandle {
        let qh = self.handle();
        let compositor = self.data.compositor.clone().expect("wl_compositor");
        let shm_global = self.data.shm.clone().expect("wl_shm");
        let wm = self.data.wm_base.clone().expect("xdg_wm_base");
        let pos: XdgPositioner = wm.create_positioner(&qh, ());
        pos.set_size(size.0 + geom_loc.0, size.1 + geom_loc.1);
        pos.set_anchor_rect(anchor_rect.0, anchor_rect.1, anchor_rect.2, anchor_rect.3);
        pos.set_anchor(xdg_positioner::Anchor::BottomLeft);
        pos.set_gravity(xdg_positioner::Gravity::BottomRight);
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let popup = xdg_surface.get_popup(Some(parent_xdg), &pos, &qh, ());
        pos.destroy();
        surface.commit();
        self.pump(comp);
        if let Some(serial) = self.data.pending_configures.remove(&xdg_surface.id()) {
            xdg_surface.ack_configure(serial);
        }
        let buf_w = size.0 + geom_loc.0;
        let buf_h = size.1 + geom_loc.1;
        let shm = ShmBuf::create(&shm_global, &qh, (buf_w, buf_h));
        if geom_loc != (0, 0) {
            xdg_surface.set_window_geometry(geom_loc.0, geom_loc.1, size.0, size.1);
        }
        surface.attach(Some(&shm.buffer), 0, 0);
        surface.commit();
        self.pump(comp);
        PopupHandle {
            surface,
            xdg_surface,
            popup,
            shm,
            sub: None,
        }
    }

    pub fn set_cursor_surface(
        &mut self,
        comp: &mut IsolatedCompositor,
        serial: u32,
    ) -> (WlSurface, ShmBuf) {
        let qh = self.handle();
        let compositor = self.data.compositor.clone().expect("wl_compositor");
        let shm_global = self.data.shm.clone().expect("wl_shm");
        let surf = compositor.create_surface(&qh, ());
        let buf = ShmBuf::create(&shm_global, &qh, (16, 16));
        surf.attach(Some(&buf.buffer), 0, 0);
        surf.commit();
        self.data
            .pointer
            .as_ref()
            .expect("wl_pointer")
            .set_cursor(serial, Some(&surf), 0, 0);
        self.pump(comp);
        (surf, buf)
    }

    pub fn start_dummy_drag(
        &mut self,
        comp: &mut IsolatedCompositor,
        origin: &WlSurface,
        serial: u32,
    ) -> WlDataSource {
        let qh = self.handle();
        let src = self
            .data
            .ddm
            .as_ref()
            .expect("wl_data_device_manager")
            .create_data_source(&qh, ());
        src.offer("text/plain".to_owned());
        src.set_actions(DndAction::Copy);
        self.data
            .data_device
            .as_ref()
            .expect("wl_data_device")
            .start_drag(Some(&src), origin, None, serial);
        self.pump(comp);
        src
    }
}

pub fn pump_clients(comp: &mut IsolatedCompositor, clients: &mut [&mut WarpClient]) {
    for _ in 0..4 {
        for c in clients.iter() {
            let _ = c.conn.flush();
        }
        comp.dispatch();
        for c in clients.iter_mut() {
            let _ = c.queue.dispatch_pending(&mut c.data);
            if let Some(guard) = c.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = c.queue.dispatch_pending(&mut c.data);
        }
    }
}

#[derive(Default)]
pub struct LockerState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    outputs: Vec<WlOutput>,
    lock_mgr: Option<ExtSessionLockManagerV1>,
    pending_configures: HashMap<ObjectId, u32>,
    pub locked_events: usize,
    pub finished_events: usize,
}

wayland_client::delegate_noop!(LockerState: ignore WlCompositor);
wayland_client::delegate_noop!(LockerState: ignore WlSurface);
wayland_client::delegate_noop!(LockerState: ignore WlShm);
wayland_client::delegate_noop!(LockerState: ignore WlShmPool);
wayland_client::delegate_noop!(LockerState: ignore WlBuffer);
wayland_client::delegate_noop!(LockerState: ignore WlOutput);
wayland_client::delegate_noop!(LockerState: ignore ExtSessionLockManagerV1);

wayland_client::delegate_dispatch!(LockerState: [WlRegistry: ()] => WarpDispatch);
impl OnWarpEvent<WlRegistry> for LockerState {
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
            "wl_output" => self.outputs.push(reg.bind(name, version.min(4), qh, ())),
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(LockerState: [ExtSessionLockV1: ()] => WarpDispatch);
impl OnWarpEvent<ExtSessionLockV1> for LockerState {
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

wayland_client::delegate_dispatch!(LockerState: [ExtSessionLockSurfaceV1: ()] => WarpDispatch);
impl OnWarpEvent<ExtSessionLockSurfaceV1> for LockerState {
    fn on_event(
        &mut self,
        ls: &ExtSessionLockSurfaceV1,
        ev: ext_session_lock_surface_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = ev {
            self.pending_configures.insert(ls.id(), serial);
        }
    }
}

struct LockSurfEntry {
    lock_surface: ExtSessionLockSurfaceV1,
    surface: WlSurface,
    pool: WlShmPool,
    buffer: WlBuffer,
    file: File,
}

pub struct LockerClient {
    conn: Connection,
    queue: EventQueue<LockerState>,
    state: LockerState,
    _registry: WlRegistry,
    active: Option<(ExtSessionLockV1, Vec<LockSurfEntry>, bool)>,
}

impl LockerClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_srv, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("locker Connection");
        let queue = conn.new_event_queue::<LockerState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            conn,
            queue,
            state: LockerState::default(),
            _registry: registry,
            active: None,
        };
        this.pump(comp);
        this.pump(comp);
        this
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }

    pub fn lock(&mut self, comp: &mut IsolatedCompositor) -> bool {
        if self.active.is_some() {
            return false;
        }
        let mgr = self.state.lock_mgr.clone().expect("lock mgr");
        let compositor = self.state.compositor.clone().expect("wl_compositor");
        let shm = self.state.shm.clone().expect("wl_shm");
        let outputs = self.state.outputs.clone();
        let qh = self.queue.handle();
        let prev_locked = self.state.locked_events;
        let prev_finished = self.state.finished_events;
        let lock = mgr.lock(&qh, ());
        let mut pending = Vec::new();
        for output in &outputs {
            let surface = compositor.create_surface(&qh, ());
            let lock_surface = lock.get_lock_surface(&surface, output, &qh, ());
            pending.push((surface, lock_surface));
        }
        self.pump(comp);
        if self.state.finished_events > prev_finished {
            for (s, ls) in pending {
                ls.destroy();
                s.destroy();
            }
            lock.destroy();
            self.pump(comp);
            return false;
        }
        let mut entries = Vec::new();
        for (surface, lock_surface) in pending {
            let fd = memfd_create(c"tear-warp-lock-shm", MemfdFlags::CLOEXEC).expect("lock memfd");
            let mut file = File::from(fd);
            file.write_all(&[0x11_u8; 4]).expect("write lock shm");
            let pool = shm.create_pool(file.as_fd(), 4, &qh, ());
            let buffer = pool.create_buffer(0, 1, 1, 4, ShmFormat::Argb8888, &qh, ());
            if let Some(serial) = self.state.pending_configures.remove(&lock_surface.id()) {
                lock_surface.ack_configure(serial);
            }
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            entries.push(LockSurfEntry {
                lock_surface,
                surface,
                pool,
                buffer,
                file,
            });
        }
        self.pump(comp);
        let _ = comp.state.mark_all_outputs_locked_frame_presented();
        self.pump(comp);
        let confirmed = self.state.locked_events > prev_locked;
        self.active = Some((lock, entries, confirmed));
        true
    }

    pub fn unlock(&mut self, comp: &mut IsolatedCompositor) {
        if let Some((lock, entries, confirmed)) = self.active.take() {
            for e in entries {
                e.lock_surface.destroy();
                e.surface.destroy();
                e.buffer.destroy();
                e.pool.destroy();
                drop(e.file);
            }
            if confirmed {
                lock.unlock_and_destroy();
            } else {
                lock.destroy();
            }
            self.pump(comp);
        }
    }
}

#[derive(Default)]
pub struct PortalIcState {
    manager: Option<KylverPortalBridgeManagerV1>,
    pub zone_set: Option<u32>,
    pub active_id: Option<u32>,
}

wayland_client::delegate_noop!(PortalIcState: ignore KylverPortalBridgeManagerV1);

wayland_client::delegate_dispatch!(PortalIcState: [WlRegistry: ()] => WarpDispatch);
impl OnWarpEvent<WlRegistry> for PortalIcState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "kylver_portal_bridge_manager_v1"
        {
            self.manager = Some(reg.bind(name, version.min(4), qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(PortalIcState: [KylverPortalInputCaptureV1: ()] => WarpDispatch);
impl OnWarpEvent<KylverPortalInputCaptureV1> for PortalIcState {
    fn on_event(
        &mut self,
        _: &KylverPortalInputCaptureV1,
        ev: kylver_portal_input_capture_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            kylver_portal_input_capture_v1::Event::ZonesChanged { zone_set } => {
                self.zone_set = Some(zone_set);
            }
            kylver_portal_input_capture_v1::Event::Activated { activation_id, .. } => {
                self.active_id = Some(activation_id);
            }
            kylver_portal_input_capture_v1::Event::Deactivated { .. }
            | kylver_portal_input_capture_v1::Event::Disabled => {
                self.active_id = None;
            }
            _ => {}
        }
    }
}

pub struct PortalIcClient {
    conn: Connection,
    queue: EventQueue<PortalIcState>,
    pub state: PortalIcState,
    _registry: WlRegistry,
    pub session: Option<KylverPortalInputCaptureV1>,
}

impl PortalIcClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_srv, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("portal ic Connection");
        let queue = conn.new_event_queue::<PortalIcState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            conn,
            queue,
            state: PortalIcState::default(),
            _registry: registry,
            session: None,
        };
        this.pump(comp);
        this.pump(comp);
        this
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }

    pub fn enable_top_barrier(&mut self, comp: &mut IsolatedCompositor) {
        if self.session.is_none() {
            let mgr = self.state.manager.clone().expect("portal bridge mgr");
            let qh = self.queue.handle();
            let s = mgr.create_input_capture_session(
                "org.tear.WarpBarrier".to_owned(),
                InputCaptureCapability::Keyboard as u32 | InputCaptureCapability::Pointer as u32,
                &qh,
                (),
            );
            self.session = Some(s);
            self.pump(comp);
        }
        let zs = self.state.zone_set.expect("zone_set");
        let session = self.session.as_ref().expect("ic session");
        session.clear_pending_barriers();
        session.add_barrier(1, 0, 0, 1279, 0);
        session.commit_barriers(zs, 1);
        session.enable();
        self.pump(comp);
    }

    pub fn release_and_destroy(&mut self, comp: &mut IsolatedCompositor) {
        if let Some(session) = self.session.take() {
            if let Some(id) = self.state.active_id.take() {
                session.release(id, 1, 600.0, 300.0);
            }
            session.destroy();
            self.pump(comp);
        }
    }
}

#[derive(Default)]
pub struct PanelClientState {
    compositor: Option<WlCompositor>,
    shell_mgr: Option<KylverShellManagerV1>,
}

wayland_client::delegate_noop!(PanelClientState: ignore WlCompositor);
wayland_client::delegate_noop!(PanelClientState: ignore WlRegion);
wayland_client::delegate_noop!(PanelClientState: ignore WlSurface);
wayland_client::delegate_noop!(PanelClientState: ignore KylverShellManagerV1);
wayland_client::delegate_noop!(PanelClientState: ignore KylverShellPanelV1);

wayland_client::delegate_dispatch!(PanelClientState: [WlRegistry: ()] => WarpDispatch);
impl OnWarpEvent<WlRegistry> for PanelClientState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "kylver_shell_manager_v1" => {
                    self.shell_mgr = Some(reg.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

pub struct ShellPanelClient {
    conn: Connection,
    queue: EventQueue<PanelClientState>,
    state: PanelClientState,
    _registry: WlRegistry,
    _panel: Option<(WlSurface, KylverShellPanelV1)>,
}

impl ShellPanelClient {
    pub fn mount(
        comp: &mut IsolatedCompositor,
        layer: ClientLayer,
        key: &str,
        geo: (i32, i32, u32, u32),
    ) -> Self {
        let (_srv, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("panel Connection");
        let queue = conn.new_event_queue::<PanelClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            conn,
            queue,
            state: PanelClientState::default(),
            _registry: registry,
            _panel: None,
        };
        this.pump(comp);
        this.pump(comp);
        let surface = this
            .state
            .compositor
            .as_ref()
            .expect("panel compositor")
            .create_surface(&qh, ());
        let panel = this
            .state
            .shell_mgr
            .as_ref()
            .expect("kylver_shell_manager_v1")
            .create_panel(
                &surface,
                None,
                ClientRole::Bar,
                layer,
                key.to_owned(),
                &qh,
                (),
            );
        panel.set_geometry(geo.0, geo.1, geo.2, geo.3);
        panel.set_visible(1);
        surface.commit();
        this._panel = Some((surface, panel));
        this.pump(comp);
        this
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }
}
