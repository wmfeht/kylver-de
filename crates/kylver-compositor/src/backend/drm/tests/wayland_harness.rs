//! Shared headless Wayland client harness and raw wire helpers for DRM explicit-sync and
//! frame-callback unit tests.

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
};

use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::KylverShellManagerV1, kylver_shell_panel_v1::KylverShellPanelV1,
};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::{
    wayland_protocols::{
        ext::{
            foreign_toplevel_list::v1::client::{
                ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
                ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
            },
            image_capture_source::v1::client::{
                ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
                ext_image_capture_source_v1::ExtImageCaptureSourceV1,
            },
            image_copy_capture::v1::client::{
                ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
            },
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel::XdgToplevel, xdg_wm_base},
    },
    wayland_server::Display,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface as ClientWlSurface,
    },
};

use crate::state::{ClientState, KylverState};

#[derive(Default)]
pub(super) struct WaylandTestClient {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) subcompositor: Option<WlSubcompositor>,
    pub(super) shm: Option<WlShm>,
    pub(super) wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) foreign_list: Option<ExtForeignToplevelListV1>,
    pub(super) toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    pub(super) copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
    pub(super) shell_manager: Option<KylverShellManagerV1>,
    pub(super) outputs: Vec<(u32, WlOutput)>,
    pub(super) output_names: HashMap<u32, String>,
    pub(super) handles: Vec<(Option<ExtForeignToplevelHandleV1>, String)>,
    pub(super) frame_done_counts: [usize; 2],
}

impl Dispatch<WlRegistry, ()> for WaylandTestClient {
    fn event(
        state: &mut Self,
        reg: &WlRegistry,
        ev: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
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
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_subcompositor" => {
                state.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_output" => {
                let output = reg.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                state.outputs.push((name, output));
            }
            "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "kylver_shell_manager_v1" => {
                state.shell_manager = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_foreign_toplevel_list_v1" => {
                state.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                state.toplevel_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_image_copy_capture_manager_v1" => {
                state.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(WaylandTestClient: ignore WlCompositor);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlSubcompositor);
wayland_client::delegate_noop!(WaylandTestClient: ignore ClientWlSurface);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlSubsurface);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlShm);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlShmPool);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlBuffer);
wayland_client::delegate_noop!(WaylandTestClient: ignore XdgToplevel);
wayland_client::delegate_noop!(WaylandTestClient: ignore KylverShellManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore KylverShellPanelV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtImageCopyCaptureManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtImageCopyCaptureSessionV1);

impl Dispatch<WlOutput, u32> for WaylandTestClient {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        ev: wl_output::Event,
        global_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = ev {
            state.output_names.insert(*global_id, name);
        }
    }
}

impl Dispatch<WlCallback, usize> for WaylandTestClient {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        ev: wl_callback::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(ev, wl_callback::Event::Done { .. }) {
            state.frame_done_counts[*slot] += 1;
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WaylandTestClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_wm_base::Event::Ping { serial } = ev else {
            return;
        };
        wm.pong(serial);
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WaylandTestClient {
    fn event(
        _: &mut Self,
        surf: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            surf.ack_configure(serial);
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for WaylandTestClient {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        ev: ext_foreign_toplevel_list_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            state.handles.push((Some(toplevel), String::new()));
        }
    }

    wayland_client::event_created_child!(WaylandTestClient, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for WaylandTestClient {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        ev: ext_foreign_toplevel_handle_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Event::Title { title } = ev
            && let Some(entry) = state
                .handles
                .iter_mut()
                .find(|(h, _)| h.as_ref() == Some(proxy))
        {
            entry.1 = title;
        }
    }
}

pub(super) struct ConnectedTestClient {
    _server_client: smithay::reexports::wayland_server::Client,
    conn: Connection,
    queue: EventQueue<WaylandTestClient>,
    pub(super) qh: QueueHandle<WaylandTestClient>,
    pub(super) state: WaylandTestClient,
}

impl ConnectedTestClient {
    pub(super) fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        Self::connect_with_state(display, state, ClientState::default())
    }

    pub(super) fn connect_trusted_shell(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Self {
        Self::connect_with_state(display, state, ClientState::trusted_shell())
    }

    fn connect_with_state(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_state: ClientState,
    ) -> Self {
        let (srv, cli) = UnixStream::pair().expect("socketpair");
        let server_client = display
            .handle()
            .insert_client(srv, Arc::new(client_state))
            .expect("insert Wayland test client");
        let conn = Connection::from_socket(cli).expect("client Connection");
        let queue = conn.new_event_queue::<WaylandTestClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = Self {
            _server_client: server_client,
            conn,
            queue,
            qh,
            state: WaylandTestClient::default(),
        };
        client.pump(display, state);
        client
    }

    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..8 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }

    pub(super) fn create_shm_buffer(
        &self,
        label: &std::ffi::CStr,
    ) -> (std::fs::File, WlShmPool, WlBuffer) {
        let shm = self.state.shm.clone().expect("wl_shm");
        let memfd = memfd_create(label, MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(64 * 64 * 4).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), 64 * 64 * 4, &self.qh, ());
        let buf = pool.create_buffer(0, 64, 64, 64 * 4, ShmFormat::Argb8888, &self.qh, ());
        (file, pool, buf)
    }

    pub(super) fn create_mapped_toplevel(
        &self,
        buf: &WlBuffer,
        title: &str,
    ) -> (ClientWlSurface, xdg_surface::XdgSurface, XdgToplevel) {
        let comp = self.state.compositor.clone().expect("wl_compositor");
        let wm = self.state.wm_base.clone().expect("xdg_wm_base");
        let surf = comp.create_surface(&self.qh, ());
        let xdg = wm.get_xdg_surface(&surf, &self.qh, ());
        let tl = xdg.get_toplevel(&self.qh, ());
        tl.set_title(title.to_owned());
        surf.attach(Some(buf), 0, 0);
        surf.damage_buffer(0, 0, 64, 64);
        surf.commit();
        (surf, xdg, tl)
    }

    pub(super) fn start_toplevel_capture(
        &self,
        title: &str,
    ) -> (ExtImageCaptureSourceV1, ExtImageCopyCaptureSessionV1) {
        let handle = self
            .state
            .handles
            .iter()
            .find(|(_, t)| t == title)
            .and_then(|(h, _)| h.clone())
            .expect("foreign toplevel handle");
        let src = self
            .state
            .toplevel_source_mgr
            .clone()
            .expect("toplevel_source_mgr")
            .create_source(&handle, &self.qh, ());
        let sess = self
            .state
            .copy_mgr
            .clone()
            .expect("copy_mgr")
            .create_session(
                &src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &self.qh,
                (),
            );
        (src, sess)
    }
}

pub(super) fn raw_wl_msg(obj: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
    let size = (8 + words.len() * 4) as u16;
    let mut out = Vec::with_capacity(usize::from(size));
    out.extend_from_slice(&obj.to_ne_bytes());
    out.extend_from_slice(&((u32::from(size) << 16) | u32::from(opcode)).to_ne_bytes());
    for w in words {
        out.extend_from_slice(&w.to_ne_bytes());
    }
    out
}

pub(super) struct RawGlobalBind<'a> {
    pub(super) reg: u32,
    pub(super) name: u32,
    pub(super) iface: &'a str,
    pub(super) ver: u32,
    pub(super) new_id: u32,
}

pub(super) fn raw_wl_bind(bind: RawGlobalBind<'_>) -> Vec<u8> {
    let mut str_bytes = bind.iface.as_bytes().to_vec();
    str_bytes.push(0);
    let str_len = str_bytes.len() as u32;
    while !str_bytes.len().is_multiple_of(4) {
        str_bytes.push(0);
    }
    let size = (8 + 4 + 4 + str_bytes.len() + 4 + 4) as u16;
    let mut out = Vec::with_capacity(usize::from(size));
    out.extend_from_slice(&bind.reg.to_ne_bytes());
    out.extend_from_slice(&(u32::from(size) << 16).to_ne_bytes());
    out.extend_from_slice(&bind.name.to_ne_bytes());
    out.extend_from_slice(&str_len.to_ne_bytes());
    out.extend_from_slice(&str_bytes);
    out.extend_from_slice(&bind.ver.to_ne_bytes());
    out.extend_from_slice(&bind.new_id.to_ne_bytes());
    out
}

pub(super) fn pump_raw_wl(
    stream: &mut UnixStream,
    bytes: &[u8],
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Vec<u8> {
    if !bytes.is_empty() {
        stream.write_all(bytes).expect("write raw wayland bytes");
    }
    let _ = display.dispatch_clients(state);
    let _ = display.flush_clients();
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) => panic!("read raw wayland stream failed: {err}"),
        }
    }
    buf
}

fn read_u32_ne(bytes: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn is_registry_global_event(obj: u32, opcode: u16, size: usize) -> bool {
    obj == 2 && opcode == 0 && size >= 16
}

fn try_parse_global_event(bytes: &[u8], pos: usize, size: usize) -> Option<(u32, String)> {
    let obj = read_u32_ne(bytes, pos);
    let opcode = (read_u32_ne(bytes, pos + 4) & 0xffff) as u16;
    if !is_registry_global_event(obj, opcode, size) {
        return None;
    }
    let name = read_u32_ne(bytes, pos + 8);
    let slen = read_u32_ne(bytes, pos + 12) as usize;
    if slen == 0 || pos + 16 + slen > pos + size {
        return None;
    }
    let iface = String::from_utf8_lossy(&bytes[pos + 16..pos + 16 + slen - 1]).into_owned();
    Some((name, iface))
}

pub(super) fn create_ime_popup_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (ConnectedTestClient, UnixStream) {
    let mut app = ConnectedTestClient::connect(display, state);
    let comp = app.state.compositor.as_ref().expect("wl_compositor");
    let wm = app.state.wm_base.as_ref().expect("xdg_wm_base");
    let app_surf = comp.create_surface(&app.qh, ());
    let app_xdg = wm.get_xdg_surface(&app_surf, &app.qh, ());
    let _app_tl = app_xdg.get_toplevel(&app.qh, ());
    app_surf.commit();
    app.pump(display, state);
    let server_app_surf = state
        .windows
        .values()
        .next()
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("app window surface");
    crate::ime::sync_text_input_focus(
        state,
        Some(&crate::focus::FocusTarget::Wayland(server_app_surf)),
    );

    let (srv, mut cli) = UnixStream::pair().expect("pair");
    cli.set_nonblocking(true).expect("nonblocking");
    let _server = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert ime client");
    let globals = parse_raw_wl_globals(&pump_raw_wl(
        &mut cli,
        &raw_wl_msg(1, 1, &[2]),
        display,
        state,
    ));
    let mut setup = Vec::new();
    setup.extend_from_slice(&raw_wl_bind(RawGlobalBind {
        reg: 2,
        name: find_raw_global(&globals, "wl_seat"),
        iface: "wl_seat",
        ver: 7,
        new_id: 3,
    }));
    setup.extend_from_slice(&raw_wl_bind(RawGlobalBind {
        reg: 2,
        name: find_raw_global(&globals, "wl_compositor"),
        iface: "wl_compositor",
        ver: 4,
        new_id: 4,
    }));
    setup.extend_from_slice(&raw_wl_bind(RawGlobalBind {
        reg: 2,
        name: find_raw_global(&globals, "zwp_input_method_manager_v2"),
        iface: "zwp_input_method_manager_v2",
        ver: 1,
        new_id: 5,
    }));
    setup.extend_from_slice(&raw_wl_msg(4, 0, &[6]));
    setup.extend_from_slice(&raw_wl_msg(5, 0, &[3, 7]));
    setup.extend_from_slice(&raw_wl_msg(7, 4, &[8, 6]));
    let _ = pump_raw_wl(&mut cli, &setup, display, state);
    (app, cli)
}

pub(super) fn create_two_output_capture_state() -> (
    Display<KylverState>,
    KylverState,
    kylver_core::OutputId,
    kylver_core::OutputId,
) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-drm-cap-pace-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    let out1 = state.primary_output().expect("primary output").id;
    let out2 = state.add_output(kylver_protocol::ipc::OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: 1280,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        active_workspace: 3,
        make: "Test".to_owned(),
        model: "Second".to_owned(),
        serial: "2".to_owned(),
        ..kylver_protocol::ipc::OutputSummary::default()
    });
    (display, state, out1, out2)
}

pub(super) fn parse_raw_wl_globals(bytes: &[u8]) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= bytes.len() {
        let size = (read_u32_ne(bytes, pos + 4) >> 16) as usize;
        if size < 8 || pos + size > bytes.len() {
            break;
        }
        if let Some(entry) = try_parse_global_event(bytes, pos, size) {
            out.push(entry);
        }
        pos += size;
    }
    out
}

pub(super) fn find_raw_global(globals: &[(u32, String)], iface: &str) -> u32 {
    globals
        .iter()
        .find(|(_, name)| name == iface)
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("missing global {iface}"))
}
