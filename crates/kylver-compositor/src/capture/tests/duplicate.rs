// SPDX-License-Identifier: MIT

use super::*;
use std::os::{fd::AsFd, unix::net::UnixStream};

use smithay::reexports::wayland_server::Display;
use wayland_client::{
    Connection, Proxy,
    backend::{Backend, ObjectData, ObjectId as ClientObjectId, protocol::Message},
    protocol::{
        wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_registry, wl_shm as c_wl_shm,
        wl_shm_pool as c_wl_shm_pool,
    },
};

use crate::state::ClientState;

struct NoopObjData;
impl ObjectData for NoopObjData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

#[derive(Default)]
struct Probe {
    shm: Option<c_wl_shm::WlShm>,
    output: Option<c_wl_output::WlOutput>,
    sc_global: Option<(u32, u32)>,
}

delegate_probe!(Probe: wl_registry::WlRegistry, () => registry);

impl Probe {
    fn registry(&mut self, msg: RegistryEvent<'_, Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = msg.event
        {
            match interface.as_str() {
                "wl_shm" => self.shm = Some(msg.proxy.bind(name, version.min(1), msg.queue, ())),
                "wl_output" if self.output.is_none() => {
                    self.output = Some(msg.proxy.bind(name, version.min(4), msg.queue, ()));
                }
                "zwlr_screencopy_manager_v1" => self.sc_global = Some((name, version.min(3))),
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(Probe: ignore c_wl_shm::WlShm);
wayland_client::delegate_noop!(Probe: ignore c_wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(Probe: ignore c_wl_buffer::WlBuffer);
wayland_client::delegate_noop!(Probe: ignore c_wl_output::WlOutput);
fn dispatch_initial(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut TestClient<Probe>,
) {
    for _ in 0..8 {
        let _ = client.conn.flush();
        display.dispatch_clients(state).expect("srv dispatch");
        display.flush_clients().expect("srv flush");
        if let Some(g) = client.conn.prepare_read() {
            let _ = g.read();
        }
        client
            .queue
            .dispatch_pending(&mut client.data)
            .expect("cli dispatch");
    }
}

fn dispatch_until_error(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut TestClient<Probe>,
) {
    for _ in 0..8 {
        let _ = client.conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(g) = client.conn.prepare_read() {
            let _ = g.read();
        }
        let _ = client.queue.dispatch_pending(&mut client.data);
    }
}

#[test]
fn zwlr_screencopy_duplicate_copy_posts_already_used_protocol_error() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-sc-already-used".to_owned(),
        CoreSize::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    let (srv_sock, cli_sock) = UnixStream::pair().expect("pair");
    let _cli = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("conn");

    let mut client = TestClient::<Probe>::new(conn);
    let qh = client.queue.handle();
    dispatch_initial(&mut display, &mut state, &mut client);
    let probe = &client.data;
    let (sc_name, sc_ver) = probe.sc_global.expect("screencopy global");
    let out = probe.output.as_ref().expect("wl_output").clone();
    let shm = probe.shm.as_ref().expect("wl_shm").clone();

    let manager = wire::Manager::bind(
        client.conn.backend(),
        &client.registry,
        (sc_name, sc_ver),
        out.id(),
    );
    let frame_id = manager.capture(Some([0, 0, 32, 24]), NoopObjData, "capture_output_region");
    let buf_len = (32 * 24 * 4) as usize;
    let mut shm_file = tempfile::tempfile().expect("shm file");
    shm_file.write_all(&vec![0_u8; buf_len]).expect("zero shm");
    let pool = shm.create_pool(shm_file.as_fd(), buf_len as i32, &qh, ());
    let buf = pool.create_buffer(0, 32, 24, 32 * 4, c_wl_shm::Format::Argb8888, &qh, ());

    // Send two Copy requests on the same frame before capture fulfillment.
    for opcode in [0_u16, 2_u16] {
        manager.copy(frame_id.clone(), buf.id(), opcode);
    }
    dispatch_until_error(&mut display, &mut state, &mut client);
    let proto_err = client
        .conn
        .protocol_error()
        .expect("duplicate copy must trigger zwlr_screencopy_frame_v1 AlreadyUsed error");
    assert_eq!(
        proto_err.code,
        zwlr_screencopy_frame_v1::Error::AlreadyUsed as u32
    );
    assert_eq!(proto_err.object_interface, "zwlr_screencopy_frame_v1");
}
