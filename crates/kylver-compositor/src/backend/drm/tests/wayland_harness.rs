// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{Arc, mpsc},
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
                ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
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
    Connection, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectData, ObjectId, protocol::Message},
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_display,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::{self, WlSurface as ClientWlSurface},
    },
};
use wayland_protocols::{
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{Flags as DmabufFlags, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    },
    xdg::dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
};

use crate::state::{ClientState, KylverState};

// Keep protocol replies local to the proxy. Only observations needed by the tests cross
// back into the single-threaded pump, in wire order, without sharing mutable client state.
type ChildData = Option<Arc<dyn ObjectData>>;
struct Listener<P: Proxy>(Box<dyn Fn(P, P::Event) -> ChildData + Send + Sync>);

impl<P: Proxy + 'static> Listener<P> {
    fn bind(self: Arc<Self>, registry: &WlRegistry, name: u32, version: u32) -> P {
        let request = wl_registry::Request::Bind {
            name,
            id: (P::interface(), version),
        };
        registry
            .send_constructor(request, self)
            .unwrap_or_else(|err| panic!("bind {}: {err}", P::interface().name))
    }
}

impl<P: Proxy + 'static> ObjectData for Listener<P> {
    fn event(self: Arc<Self>, backend: &Backend, msg: Message<ObjectId, OwnedFd>) -> ChildData {
        let conn = Connection::from_backend(backend.clone());
        let (proxy, event) = P::parse_event(&conn, msg).expect("decode Wayland test event");
        (self.0)(proxy, event)
    }

    fn destroyed(&self, _: ObjectId) {}
}

fn listen<P: Proxy + 'static>(
    handler: impl Fn(P, P::Event) -> ChildData + Send + Sync + 'static,
) -> Arc<Listener<P>> {
    Arc::new(Listener::<P>(Box::new(handler)))
}

enum Observation {
    Registry(wl_registry::Event),
    OutputName(WlOutput, String),
    Toplevel(ExtForeignToplevelHandleV1),
    Title(ExtForeignToplevelHandleV1, String),
    FrameDone(usize),
}

fn output_listener(tx: mpsc::Sender<Observation>) -> Arc<Listener<WlOutput>> {
    listen::<WlOutput>(move |output, event| {
        if let wl_output::Event::Name { name } = event {
            tx.send(Observation::OutputName(output, name))
                .expect("output");
        }
        None
    })
}

fn wm_listener() -> Arc<Listener<xdg_wm_base::XdgWmBase>> {
    listen::<xdg_wm_base::XdgWmBase>(|wm, event| {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
        None
    })
}

fn toplevel_list_listener(
    tx: mpsc::Sender<Observation>,
) -> Arc<Listener<ExtForeignToplevelListV1>> {
    listen::<ExtForeignToplevelListV1>(move |_, event| {
        let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event else {
            return None;
        };
        tx.send(Observation::Toplevel(toplevel)).expect("toplevel");
        let tx = tx.clone();
        Some(listen::<ExtForeignToplevelHandleV1>(
            move |handle, event| {
                if let ext_foreign_toplevel_handle_v1::Event::Title { title } = event {
                    tx.send(Observation::Title(handle, title)).expect("title");
                }
                None
            },
        ))
    })
}

#[derive(Default)]
pub(super) struct WaylandTestClient {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    wm_dialog: Option<XdgWmDialogV1>,
    toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
    pub(super) shell_manager: Option<KylverShellManagerV1>,
    pub(super) outputs: HashMap<String, WlOutput>,
    handles: Vec<(ExtForeignToplevelHandleV1, String)>,
    pub(super) frame_done_counts: [usize; 2],
}

wayland_client::delegate_noop!(WaylandTestClient: ignore WlCompositor);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlSubcompositor);
wayland_client::delegate_noop!(WaylandTestClient: ignore ClientWlSurface);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlSubsurface);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlShm);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlShmPool);
wayland_client::delegate_noop!(WaylandTestClient: ignore WlBuffer);
wayland_client::delegate_noop!(WaylandTestClient: ignore XdgToplevel);
wayland_client::delegate_noop!(WaylandTestClient: ignore XdgWmDialogV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore XdgDialogV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ZwpLinuxDmabufV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ZwpLinuxBufferParamsV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore KylverShellManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore KylverShellPanelV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtOutputImageCaptureSourceManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtImageCaptureSourceV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtImageCopyCaptureManagerV1);
wayland_client::delegate_noop!(WaylandTestClient: ignore ExtImageCopyCaptureSessionV1);

pub(super) struct ConnectedTestClient {
    _server_client: smithay::reexports::wayland_server::Client,
    conn: Connection,
    registry: WlRegistry,
    tx: mpsc::Sender<Observation>,
    observations: mpsc::Receiver<Observation>,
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
        let (tx, observations) = mpsc::channel();
        let events = tx.clone();
        let registry = conn
            .display()
            .send_constructor(
                wl_display::Request::GetRegistry {},
                listen::<WlRegistry>(move |_, event| {
                    events.send(Observation::Registry(event)).expect("registry");
                    None
                }),
            )
            .expect("get registry");
        let mut client = Self {
            _server_client: server_client,
            conn,
            registry,
            tx,
            observations,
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
            self.queue
                .dispatch_pending(&mut self.state)
                .expect("dispatch");
            while let Ok(observation) = self.observations.try_recv() {
                self.observe(observation);
            }
        }
    }

    fn observe(&mut self, observation: Observation) {
        match observation {
            Observation::Registry(event) => self.bind_global(event),
            Observation::OutputName(output, name) => {
                self.state.outputs.insert(name, output);
            }
            Observation::Toplevel(handle) => self.state.handles.push((handle, String::new())),
            Observation::Title(handle, title) => {
                let (_, current) = self
                    .state
                    .handles
                    .iter_mut()
                    .find(|(proxy, _)| *proxy == handle)
                    .expect("announced foreign toplevel");
                *current = title;
            }
            Observation::FrameDone(slot) => self.state.frame_done_counts[slot] += 1,
        }
    }

    fn bind_global(&mut self, event: wl_registry::Event) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        let reg = &self.registry;
        let qh = &self.qh;
        let state = &mut self.state;
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_subcompositor" => {
                state.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "zwp_linux_dmabuf_v1" => {
                state.dmabuf = Some(reg.bind(name, version.min(4), qh, ()));
            }
            "xdg_wm_dialog_v1" => {
                state.wm_dialog = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "kylver_shell_manager_v1" => {
                state.shell_manager = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                state.toplevel_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_output_image_capture_source_manager_v1" => {
                state.output_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_image_copy_capture_manager_v1" => {
                state.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wl_output" => {
                output_listener(self.tx.clone()).bind(reg, name, version.min(4));
            }
            "xdg_wm_base" => state.wm_base = Some(wm_listener().bind(reg, name, version.min(5))),
            "ext_foreign_toplevel_list_v1" => {
                toplevel_list_listener(self.tx.clone()).bind(reg, name, version.min(1));
            }
            _ => {}
        }
    }

    pub(super) fn request_frame(&self, surface: &ClientWlSurface, slot: usize) {
        let tx = self.tx.clone();
        surface
            .send_constructor::<WlCallback>(
                wl_surface::Request::Frame {},
                listen::<WlCallback>(move |_, event| {
                    if matches!(event, wl_callback::Event::Done { .. }) {
                        tx.send(Observation::FrameDone(slot)).expect("frame");
                    }
                    None
                }),
            )
            .expect("request frame callback");
        surface.commit();
    }

    pub(super) fn create_toplevel(
        &self,
        surface: &ClientWlSurface,
    ) -> (xdg_surface::XdgSurface, XdgToplevel) {
        let wm = self.state.wm_base.as_ref().expect("xdg_wm_base");
        let xdg: xdg_surface::XdgSurface = wm
            .send_constructor(
                xdg_wm_base::Request::GetXdgSurface {
                    surface: surface.clone(),
                },
                listen::<xdg_surface::XdgSurface>(|xdg, event| {
                    if let xdg_surface::Event::Configure { serial } = event {
                        xdg.ack_configure(serial);
                    }
                    None
                }),
            )
            .expect("get xdg_surface");
        let toplevel = xdg.get_toplevel(&self.qh, ());
        (xdg, toplevel)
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

    pub(super) fn create_dmabuf_buffer(
        &self,
        size: (u32, u32),
        fourcc: u32,
    ) -> (std::fs::File, ZwpLinuxBufferParamsV1, WlBuffer) {
        let (width, height) = size;
        let dmabuf = self.state.dmabuf.as_ref().expect("zwp_linux_dmabuf_v1");
        let file = tempfile::tempfile().expect("dmabuf backing fd");
        file.set_len(u64::from(width) * u64::from(height) * 4)
            .expect("resize dmabuf file");
        let params = dmabuf.create_params(&self.qh, ());
        params.add(file.as_fd(), 0, 0, width * 4, 0, 0);
        let buf = params.create_immed(
            width as i32,
            height as i32,
            fourcc,
            DmabufFlags::empty(),
            &self.qh,
            (),
        );
        (file, params, buf)
    }

    pub(super) fn create_dialog_toplevel(
        &self,
        parent: &XdgToplevel,
        title: &str,
    ) -> (
        ClientWlSurface,
        xdg_surface::XdgSurface,
        XdgToplevel,
        XdgDialogV1,
    ) {
        let comp = self.state.compositor.as_ref().expect("wl_compositor");
        let wm_dialog = self.state.wm_dialog.as_ref().expect("xdg_wm_dialog_v1");
        let surf = comp.create_surface(&self.qh, ());
        let (xdg, tl) = self.create_toplevel(&surf);
        tl.set_title(title.to_owned());
        tl.set_parent(Some(parent));
        let role = wm_dialog.get_xdg_dialog(&tl, &self.qh, ());
        surf.commit();
        (surf, xdg, tl, role)
    }

    pub(super) fn create_mapped_toplevel(
        &self,
        buf: &WlBuffer,
        title: &str,
    ) -> (ClientWlSurface, xdg_surface::XdgSurface, XdgToplevel) {
        let comp = self.state.compositor.clone().expect("wl_compositor");
        let surf = comp.create_surface(&self.qh, ());
        let (xdg, tl) = self.create_toplevel(&surf);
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
            .map(|(h, _)| h)
            .expect("foreign toplevel handle");
        let src = self
            .state
            .toplevel_source_mgr
            .clone()
            .expect("toplevel_source_mgr")
            .create_source(handle, &self.qh, ());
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

    pub(super) fn create_output_capture_session(
        &self,
    ) -> (ExtImageCaptureSourceV1, ExtImageCopyCaptureSessionV1) {
        let output = self.state.outputs.values().next().expect("bound wl_output");
        let src = self
            .state
            .output_source_mgr
            .clone()
            .expect("output_source_mgr")
            .create_source(output, &self.qh, ());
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
    let app_surf = comp.create_surface(&app.qh, ());
    let (_app_xdg, _app_tl) = app.create_toplevel(&app_surf);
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
