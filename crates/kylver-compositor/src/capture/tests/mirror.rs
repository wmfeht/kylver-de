// SPDX-License-Identifier: MIT

use super::*;
use std::{
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{Arc, Mutex},
};

use kylver_core::Size;
use kylver_protocol::ipc::OutputSummary;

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

#[derive(Default)]
struct FrameLog {
    ready: bool,
    failed: bool,
}

struct FrameObjData(Arc<Mutex<FrameLog>>);
impl ObjectData for FrameObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.0.lock().expect("lock frame log");
        match msg.opcode {
            2 => log.ready = true,
            3 => log.failed = true,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

#[derive(Default)]
struct MirrorScClient {
    shm: Option<c_wl_shm::WlShm>,
    sc_global: Option<(u32, u32)>,
    outputs: Vec<(c_wl_output::WlOutput, Option<String>)>,
}

delegate_probe!(MirrorScClient: wl_registry::WlRegistry, () => registry);

impl MirrorScClient {
    fn registry(&mut self, msg: RegistryEvent<'_, Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = msg.event
        {
            match interface.as_str() {
                "wl_shm" => self.shm = Some(msg.proxy.bind(name, version.min(1), msg.queue, ())),
                "zwlr_screencopy_manager_v1" => self.sc_global = Some((name, version.min(3))),
                "wl_output" => {
                    let idx = self.outputs.len();
                    let out = msg.proxy.bind(name, version.min(4), msg.queue, idx);
                    self.outputs.push((out, None));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(MirrorScClient: ignore c_wl_shm::WlShm);
wayland_client::delegate_noop!(MirrorScClient: ignore c_wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(MirrorScClient: ignore c_wl_buffer::WlBuffer);
delegate_probe!(MirrorScClient: c_wl_output::WlOutput, usize => output_name);

impl MirrorScClient {
    fn output_name(&mut self, msg: ProbeEvent<'_, Self, c_wl_output::WlOutput, usize>) {
        if let c_wl_output::Event::Name { name } = msg.event
            && let Some(slot) = self.outputs.get_mut(*msg.data)
        {
            slot.1 = Some(name);
        }
    }
}

fn setup() -> (Display<KylverState>, KylverState, String, OutputId) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-screencopy-mirror-test".to_owned(),
        Size::new(128, 96),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    let primary_name = state
        .primary_output()
        .expect("primary output")
        .info
        .name
        .clone();
    let hdmi_id = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: 128,
        y: 0,
        width: 128,
        height: 96,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        ..OutputSummary::default()
    });
    (display, state, primary_name, hdmi_id)
}

#[test]
fn zwlr_screencopy_fails_in_flight_frame_when_target_output_enters_mirror_mode() {
    let (mut display, mut state, primary_name, hdmi_id) = setup();
    let (srv_sock, cli_sock) = UnixStream::pair().expect("pair");
    let _handle = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli_sock).expect("conn");

    let mut client = TestClient::<MirrorScClient>::new(conn);
    let qh = client.queue.handle();
    client.pump(&mut display, &mut state, 6);
    let probe = &client.data;
    let (sc_name, sc_ver) = probe.sc_global.expect("screencopy global");
    let shm = probe.shm.clone().expect("wl_shm");
    let hdmi_out = probe
        .outputs
        .iter()
        .find_map(|(o, name)| (name.as_deref() == Some("HDMI-A-1")).then(|| o.clone()))
        .expect("HDMI-A-1 wl_output");

    let manager = wire::Manager::bind(
        client.conn.backend(),
        &client.registry,
        (sc_name, sc_ver),
        hdmi_out.id(),
    );
    // Queue an in-flight `copy` on independent HDMI-A-1 before it enters mirror mode.
    let in_flight_log = Arc::new(Mutex::new(FrameLog::default()));
    let frame_id = manager.capture(
        None,
        FrameObjData(Arc::clone(&in_flight_log)),
        "capture_output",
    );
    let buf_len = (128 * 96 * 4) as usize;
    let mut shm_file = tempfile::tempfile().expect("shm file");
    shm_file.write_all(&vec![0_u8; buf_len]).expect("zero shm");
    let pool = shm.create_pool(shm_file.as_fd(), buf_len as i32, &qh, ());
    let buf = pool.create_buffer(0, 128, 96, 128 * 4, c_wl_shm::Format::Argb8888, &qh, ());

    manager.copy(frame_id, buf.id(), 0);
    client.pump(&mut display, &mut state, 6);
    // Transition HDMI-A-1 into mirror mode before capture fulfillment runs.
    let mut mirrored_hdmi = state.outputs.get(hdmi_id).expect("HDMI-A-1").info.clone();
    mirrored_hdmi.mirror_of = Some(primary_name);
    state
        .reconfigure_output(hdmi_id, mirrored_hdmi)
        .expect("mirror HDMI-A-1");

    state.process_headless_captures();

    client.pump(&mut display, &mut state, 6);
    {
        let log = in_flight_log.lock().expect("lock in_flight_log");
        assert!(
            log.failed && !log.ready,
            "in-flight zwlr_screencopy frame must fail once target output enters mirror mode"
        );
    }

    // Subsequent capture_output using the stale HDMI-A-1 wl_output proxy must also fail.
    let stale_log = Arc::new(Mutex::new(FrameLog::default()));
    let _stale_frame = manager.capture(
        None,
        FrameObjData(Arc::clone(&stale_log)),
        "stale capture_output",
    );
    client.pump(&mut display, &mut state, 6);
    let log2 = stale_log.lock().expect("lock stale_log");
    assert!(
        log2.failed && !log2.ready,
        "new zwlr_screencopy request against stale mirrored wl_output must fail immediately"
    );
}
