// SPDX-License-Identifier: MIT

//! Raw zwlr_screencopy requests against the secondary output.
use super::*;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use wayland_client::backend::protocol::Interface;

#[derive(Default)]
struct ScFrameLog {
    shm_buffer: Option<(u32, u32, u32)>,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

struct ScFrameData(Arc<Mutex<ScFrameLog>>);

impl ObjectData for ScFrameData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match msg.opcode {
            // buffer(format, width, height, stride) = opcode 0
            0 => {
                if let [
                    Argument::Uint(_fmt),
                    Argument::Uint(w),
                    Argument::Uint(h),
                    Argument::Uint(stride),
                ] = msg.args.as_slice()
                {
                    log.shm_buffer = Some((*w, *h, *stride));
                }
            }
            // ready(tv_sec_hi, tv_sec_lo, tv_nsec) = opcode 2
            2 => log.ready = true,
            // failed() = opcode 3
            3 => log.failed = true,
            // buffer_done() = opcode 6
            6 => log.buffer_done = true,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct ScNoopData;

impl ObjectData for ScNoopData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

pub(super) struct Screencopy {
    sc_mgr_id: ClientObjectId,
    sc_frame_iface: &'static Interface,
    sc_ver: u32,
    hdmi_out: wl_output::WlOutput,
    shm: wl_shm::WlShm,
    qh: QueueHandle<CaptureClient>,
    peer: ConnectedPeer,
}

impl Screencopy {
    pub(super) fn bind(peer: ConnectedPeer) -> Self {
        let qh = peer.queue.handle();
        let shm = peer.state.shm.clone().expect("wl_shm");
        let (sc_name, sc_ver) = peer
            .state
            .sc_global
            .expect("zwlr_screencopy_manager_v1 advertised");
        let hdmi_out = peer
            .state
            .outputs
            .iter()
            .find(|(_, name)| name.as_deref() == Some("HDMI-A-1"))
            .map(|(out, _)| out.clone())
            .expect("HDMI-A-1 wl_output bound");

        let sc_mgr_iface = ZwlrScreencopyManagerV1::interface();
        let sc_frame_iface = ZwlrScreencopyFrameV1::interface();

        let sc_mgr_id = peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: peer.registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(ScNoopData)),
                Some((sc_mgr_iface, sc_ver)),
            )
            .expect("bind zwlr_screencopy_manager_v1");
        Self {
            sc_mgr_id,
            sc_frame_iface,
            sc_ver,
            hdmi_out,
            shm,
            qh,
            peer,
        }
    }

    fn capture_output(&self, message: &str) -> (ClientObjectId, Arc<Mutex<ScFrameLog>>) {
        let log = Arc::new(Mutex::new(ScFrameLog::default()));
        let id = self
            .peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.sc_mgr_id.clone(),
                    opcode: 0, // capture_output(frame, overlay_cursor, output)
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(self.hdmi_out.id()),
                    ]
                    .into(),
                },
                Some(Arc::new(ScFrameData(Arc::clone(&log)))),
                Some((self.sc_frame_iface, self.sc_ver)),
            )
            .expect(message);
        (id, log)
    }

    pub(super) fn check_copy(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> ShmBuffer {
        // 1. `capture_output(HDMI-A-1)` must resolve secondary output's 800x600 size (NOT primary 640x480!).
        let (f1_id, f1_log) = self.capture_output("capture_output HDMI-A-1");
        self.peer.pump(display, state);
        {
            let log = f1_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(
                log.shm_buffer,
                Some((800, 600, 800 * 4)),
                "zwlr_screencopy must advertise exact HDMI-A-1 dimensions"
            );
            assert!(log.buffer_done);
            assert!(!log.failed);
        }

        let (mut f1_file, f1_pool, f1_buf) =
            create_shm_buffer(&self.shm, &self.qh, (800, 600), [0; 4]);
        self.peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: f1_id,
                    opcode: 0, // copy(buffer)
                    args: vec![Argument::Object(f1_buf.id())].into(),
                },
                None,
                None,
            )
            .expect("copy HDMI-A-1");
        self.peer.pump(display, state);
        state.process_headless_captures();
        self.peer.pump(display, state);
        assert!(
            f1_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ready,
            "HDMI-A-1 screencopy copy() must emit ready"
        );
        assert_eq!(read_shm_pixel(&mut f1_file, 800, 10, 10)[3], 255);
        (f1_file, f1_pool, f1_buf)
    }

    pub(super) fn check_out_of_bounds(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) {
        // 2. Out-of-bounds `capture_output_region` on HDMI-A-1 must emit `failed()`.
        let oob_log = Arc::new(Mutex::new(ScFrameLog::default()));
        let _oob_id = self
            .peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.sc_mgr_id.clone(),
                    opcode: 1, // capture_output_region(frame, overlay_cursor, output, x, y, w, h)
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(self.hdmi_out.id()),
                        Argument::Int(760),
                        Argument::Int(560),
                        Argument::Int(100),
                        Argument::Int(100),
                    ]
                    .into(),
                },
                Some(Arc::new(ScFrameData(Arc::clone(&oob_log)))),
                Some((self.sc_frame_iface, self.sc_ver)),
            )
            .expect("capture_output_region OOB");
        self.peer.pump(display, state);
        assert!(
            oob_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .failed,
            "out-of-bounds capture_output_region must emit failed()"
        );
    }

    pub(super) fn check_stale(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) {
        let (_stale_id, stale_log) = self.capture_output("capture_output on removed output");
        self.peer.pump(display, state);
        assert!(
            stale_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .failed,
            "capture_output targeting a removed/stale wl_output must emit failed() immediately"
        );
    }
}
