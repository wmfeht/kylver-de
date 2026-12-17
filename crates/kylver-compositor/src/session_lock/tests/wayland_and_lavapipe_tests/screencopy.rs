// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1 as ServerScFrame,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 as ServerScMgr,
};
use wayland_client::{
    Proxy,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    protocol::wl_output::WlOutput,
};
struct NoopObjData;
impl ObjectData for NoopObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

#[derive(Default)]
pub(super) struct ScFrameLog {
    buffer_events: u32,
    ready_events: u32,
    failed_events: u32,
}

struct ScFrameData(Arc<Mutex<ScFrameLog>>);
impl ObjectData for ScFrameData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.0.lock().expect("lock ScFrameLog");
        match msg.opcode {
            0 => log.buffer_events += 1,
            2 => log.ready_events += 1,
            3 => log.failed_events += 1,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

pub(super) fn start_recording(state: &mut KylverState) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    let rec_path = tmp.path().join("pre-lock-rec.mp4");
    state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::FullScreen,
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 30,
            save_path: Some(rec_path.to_string_lossy().into_owned()),
        })
        .expect("start pre-lock recording");
    assert!(state.capture.is_recording());
    tmp
}

pub(super) struct Capture {
    backend: Backend,
    manager: ClientObjectId,
    version: u32,
    output: WlOutput,
}

impl Capture {
    pub(super) fn bind(app: &Peer, output: WlOutput) -> Self {
        let (sc_name, sc_ver) = app.events.screencopy_global.expect("screencopy global");
        let app_backend = app.conn.backend();
        let sc_mgr_id = app_backend
            .send_request(
                Message {
                    sender_id: app.registry.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstring"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ServerScMgr::interface(), sc_ver)),
            )
            .expect("bind screencopy manager");
        Self {
            backend: app_backend,
            manager: sc_mgr_id,
            version: sc_ver,
            output,
        }
    }

    fn request(
        &self,
        server: &mut Server,
        app: &mut Peer,
        message: &str,
    ) -> Arc<Mutex<ScFrameLog>> {
        let log = Arc::new(Mutex::new(ScFrameLog::default()));
        let _frame = self
            .backend
            .send_request(
                Message {
                    sender_id: self.manager.clone(),
                    opcode: 0, // capture_output
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(self.output.id()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(ScFrameData(Arc::clone(&log)))),
                Some((ServerScFrame::interface(), self.version)),
            )
            .expect(message);
        app.pump(server);
        log
    }

    pub(super) fn pre_lock(&self, server: &mut Server, app: &mut Peer) -> Arc<Mutex<ScFrameLog>> {
        let pre_lock_sc_log = self.request(server, app, "pre-lock capture_output");
        assert!(
            pre_lock_sc_log.lock().expect("lock").buffer_events >= 1,
            "pre-lock screencopy should advertise buffer while unlocked"
        );
        pre_lock_sc_log
    }

    pub(super) fn locked(&self, server: &mut Server, app: &mut Peer) -> Arc<Mutex<ScFrameLog>> {
        let locked_sc_log = self.request(server, app, "locked capture_output");
        assert_eq!(locked_sc_log.lock().expect("lock").failed_events, 1);
        assert_eq!(locked_sc_log.lock().expect("lock").buffer_events, 0);
        locked_sc_log
    }

    pub(super) fn crashed(&self, server: &mut Server, app: &mut Peer) -> Arc<Mutex<ScFrameLog>> {
        let crashed_sc_log = self.request(server, app, "crashed capture_output");
        assert_eq!(crashed_sc_log.lock().expect("lock").failed_events, 1);
        crashed_sc_log
    }
}

pub(super) fn assert_stopped(state: &KylverState, pre_lock_sc_log: &Mutex<ScFrameLog>, app: &Peer) {
    // Active recording MUST be stopped and pending screencopy frame MUST have failed!
    assert!(
        !state.capture.is_recording(),
        "lock entry must stop active screen recording"
    );
    assert_eq!(
        pre_lock_sc_log.lock().expect("lock").failed_events,
        1,
        "pending pre-lock zwlr_screencopy frame must fail on lock entry"
    );
    assert!(
        app.events.kb_leaves >= 1,
        "underlying app must receive wl_keyboard::leave on lock"
    );
}
