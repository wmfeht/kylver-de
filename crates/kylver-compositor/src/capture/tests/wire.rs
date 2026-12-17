// SPDX-License-Identifier: MIT

use super::*;
use smithay::reexports::wayland_server::Resource;
use wayland_client::{
    Proxy,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
};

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

pub(super) struct Manager {
    backend: Backend,
    mgr_id: ClientObjectId,
    version: u32,
    output: ClientObjectId,
}

impl Manager {
    pub(super) fn bind(
        backend: Backend,
        reg: &wl_registry::WlRegistry,
        (sc_name, sc_ver): (u32, u32),
        output: ClientObjectId,
    ) -> Self {
        let mgr_id = backend
            .send_request(
                Message {
                    sender_id: reg.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ZwlrScreencopyManagerV1::interface(), sc_ver)),
            )
            .expect("bind screencopy manager");

        Self {
            backend,
            mgr_id,
            version: sc_ver,
            output,
        }
    }

    pub(super) fn capture(
        &self,
        region: Option<[i32; 4]>,
        log: impl ObjectData + 'static,
        description: &str,
    ) -> ClientObjectId {
        let mut args = vec![
            Argument::NewId(ClientObjectId::null()),
            Argument::Int(0),
            Argument::Object(self.output.clone()),
        ];
        if let Some(rect) = region {
            args.extend(rect.map(Argument::Int));
        }
        self.backend
            .send_request(
                Message {
                    sender_id: self.mgr_id.clone(),
                    opcode: u16::from(region.is_some()),
                    args: args.into_iter().collect(),
                },
                Some(Arc::new(log)),
                Some((ZwlrScreencopyFrameV1::interface(), self.version)),
            )
            .expect(description)
    }

    pub(super) fn copy(&self, frame: ClientObjectId, buffer: ClientObjectId, opcode: u16) {
        let _ = self
            .backend
            .send_request(
                Message {
                    sender_id: frame,
                    opcode,
                    args: [Argument::Object(buffer)].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("send copy");
    }
}
