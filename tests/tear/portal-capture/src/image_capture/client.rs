// SPDX-License-Identifier: MIT

use std::{
    ffi::CString,
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
};

use kylver_compositor::state::{ClientState, KylverState};
use smithay::reexports::{
    wayland_protocols_wlr::screencopy::v1::server::{
        zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    },
    wayland_server::{Display, Resource as _},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::{
        Backend, ObjectData, ObjectId,
        protocol::{Argument, Message},
    },
    delegate_noop,
    protocol::{
        wl_buffer, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::{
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
            ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
            ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
            ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
            ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
        },
        session_lock::v1::client::{
            ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use kylver_tear_support::wayland::{connect_pair, pump_queue};

#[derive(Debug, Default)]
pub struct ForeignRecord {
    pub handle: Option<ExtForeignToplevelHandleV1>,
    pub identifier: Option<String>,
    pub title: String,
    pub app_id: String,
    pub done_count: usize,
    pub closed: bool,
}

#[derive(Debug, Default)]
pub struct SessionRecord {
    pub sizes: Vec<(u32, u32)>,
    pub shm_formats: Vec<wl_shm::Format>,
    pub done_count: usize,
    pub stopped: bool,
    pub ordering_violation: Option<String>,
}

impl SessionRecord {
    pub fn latest_size(&self) -> Option<(u32, u32)> {
        self.sizes.last().copied()
    }

    fn record_size(&mut self, width: u32, height: u32) {
        if self.stopped {
            self.ordering_violation = Some("buffer_size received after session stopped".to_owned());
        } else if width == 0 || height == 0 {
            self.ordering_violation = Some(format!("invalid zero buffer_size ({width}x{height})"));
        }
        self.sizes.push((width, height));
    }

    fn record_format(&mut self, fmt: wl_shm::Format) {
        if self.stopped {
            self.ordering_violation = Some("shm_format received after session stopped".to_owned());
        }
        self.shm_formats.push(fmt);
    }

    fn record_done(&mut self) {
        if self.stopped {
            self.ordering_violation = Some("done received after session stopped".to_owned());
        } else if self.sizes.is_empty() || self.shm_formats.is_empty() {
            self.ordering_violation = Some(format!(
                "session done before buffer_size/shm_format (sizes={}, formats={})",
                self.sizes.len(),
                self.shm_formats.len()
            ));
        }
        self.done_count += 1;
    }
}

#[derive(Debug, Default)]
pub struct FrameRecord {
    pub ready: bool,
    pub failed: Option<FailureReason>,
    pub double_terminal: bool,
    pub got_transform: bool,
    pub got_presentation_time: bool,
}

#[derive(Debug, Default)]
pub struct CursorRecord {
    pub enters: usize,
    pub leaves: usize,
}

#[derive(Default)]
pub struct CaptureClientState {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub seat: Option<wl_seat::WlSeat>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub foreign_list: Option<ExtForeignToplevelListV1>,
    pub output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    pub toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    pub copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
    pub lock_mgr: Option<ExtSessionLockManagerV1>,
    pub outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    pub foreign_handles: Vec<ForeignRecord>,
    pub sessions: Vec<SessionRecord>,
    pub frames: Vec<FrameRecord>,
    pub cursors: Vec<CursorRecord>,
    pub sc_global: Option<(u32, u32)>,
    pub lock_confirmed: bool,
    pub lock_finished: bool,
}

impl CaptureClientState {
    pub fn alloc_session(&mut self) -> usize {
        let idx = self.sessions.len();
        self.sessions.push(SessionRecord::default());
        idx
    }

    pub fn alloc_frame(&mut self) -> usize {
        let idx = self.frames.len();
        self.frames.push(FrameRecord::default());
        idx
    }

    pub fn alloc_cursor(&mut self) -> usize {
        let idx = self.cursors.len();
        self.cursors.push(CursorRecord::default());
        idx
    }

    pub fn has_privileged_capture_globals(&self) -> bool {
        self.foreign_list.is_some()
            || self.copy_mgr.is_some()
            || self.output_source_mgr.is_some()
            || self.toplevel_source_mgr.is_some()
            || self.sc_global.is_some()
    }
}

trait CaptureEvent<I: Proxy, Data = ()>: Sized {
    fn on_event(&mut self, event: I::Event, ctx: (&I, &Data, &QueueHandle<Self>));
    wayland_client::event_created_child!(Self, I, []);
}

macro_rules! impl_capture_dispatch {
    ($target:ty) => {
        impl<I: Proxy, Data> Dispatch<I, Data> for $target
        where
            Self: CaptureEvent<I, Data>,
        {
            fn event(
                state: &mut Self,
                proxy: &I,
                event: I::Event,
                data: &Data,
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                state.on_event(event, (proxy, data, qh));
            }

            fn event_created_child(
                opcode: u16,
                qh: &QueueHandle<Self>,
            ) -> Arc<dyn wayland_client::backend::ObjectData> {
                <Self as CaptureEvent<I, Data>>::event_created_child(opcode, qh)
            }
        }
    };
}

impl_capture_dispatch!(CaptureClientState);

impl CaptureEvent<wl_registry::WlRegistry> for CaptureClientState {
    fn on_event(
        &mut self,
        event: wl_registry::Event,
        (reg, _, qh): (&wl_registry::WlRegistry, &(), &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "wl_output" => {
                let idx = self.outputs.len();
                self.outputs
                    .push((reg.bind(name, version.min(4), qh, idx), None));
            }
            "ext_foreign_toplevel_list_v1" => {
                self.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_output_image_capture_source_manager_v1" => {
                self.output_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                self.toplevel_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_image_copy_capture_manager_v1" => {
                self.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "zwlr_screencopy_manager_v1" => self.sc_global = Some((name, version.min(3))),
            _ => {}
        }
    }
}

impl CaptureEvent<wl_output::WlOutput, usize> for CaptureClientState {
    fn on_event(
        &mut self,
        event: wl_output::Event,
        (_, &idx, _): (&wl_output::WlOutput, &usize, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(slot) = self.outputs.get_mut(idx)
        {
            slot.1 = Some(name);
        }
    }
}

impl CaptureEvent<wl_seat::WlSeat> for CaptureClientState {
    fn on_event(
        &mut self,
        event: wl_seat::Event,
        (seat, _, qh): (&wl_seat::WlSeat, &(), &QueueHandle<Self>),
    ) {
        if let wl_seat::Event::Capabilities { .. } = event
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl CaptureEvent<xdg_wm_base::XdgWmBase> for CaptureClientState {
    fn on_event(
        &mut self,
        event: xdg_wm_base::Event,
        (wm, _, _): (&xdg_wm_base::XdgWmBase, &(), &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl CaptureEvent<xdg_surface::XdgSurface> for CaptureClientState {
    fn on_event(
        &mut self,
        event: xdg_surface::Event,
        (xdg, _, _): (&xdg_surface::XdgSurface, &(), &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
        }
    }
}

impl CaptureEvent<ExtForeignToplevelListV1> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_foreign_toplevel_list_v1::Event,
        _: (&ExtForeignToplevelListV1, &(), &QueueHandle<Self>),
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            self.foreign_handles.push(ForeignRecord {
                handle: Some(toplevel),
                ..ForeignRecord::default()
            });
        }
    }

    wayland_client::event_created_child!(
        CaptureClientState,
        ExtForeignToplevelListV1,
        [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]
    );
}

impl CaptureEvent<ExtForeignToplevelHandleV1> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_foreign_toplevel_handle_v1::Event,
        (proxy, _, _): (&ExtForeignToplevelHandleV1, &(), &QueueHandle<Self>),
    ) {
        let Some(rec) = self
            .foreign_handles
            .iter_mut()
            .find(|r| r.handle.as_ref() == Some(proxy))
        else {
            return;
        };
        match event {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                rec.identifier = Some(identifier);
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => rec.title = title,
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => rec.app_id = app_id,
            ext_foreign_toplevel_handle_v1::Event::Done => rec.done_count += 1,
            ext_foreign_toplevel_handle_v1::Event::Closed => rec.closed = true,
            _ => {}
        }
    }
}

impl CaptureEvent<ExtImageCopyCaptureSessionV1, usize> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_image_copy_capture_session_v1::Event,
        (_, &slot, _): (&ExtImageCopyCaptureSessionV1, &usize, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.sessions.get_mut(slot) else {
            return;
        };
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                rec.record_size(width, height);
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => rec.record_format(fmt),
            ext_image_copy_capture_session_v1::Event::Done => rec.record_done(),
            ext_image_copy_capture_session_v1::Event::Stopped => rec.stopped = true,
            _ => {}
        }
    }
}

impl CaptureEvent<ExtImageCopyCaptureFrameV1, usize> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_image_copy_capture_frame_v1::Event,
        (_, &slot, _): (&ExtImageCopyCaptureFrameV1, &usize, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.frames.get_mut(slot) else {
            return;
        };
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { .. } => rec.got_transform = true,
            ext_image_copy_capture_frame_v1::Event::PresentationTime { .. } => {
                rec.got_presentation_time = true;
            }
            ext_image_copy_capture_frame_v1::Event::Ready => {
                rec.double_terminal |= rec.ready || rec.failed.is_some();
                rec.ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed {
                reason: WEnum::Value(reason),
            } => {
                rec.double_terminal |= rec.ready || rec.failed.is_some();
                rec.failed = Some(reason);
            }
            _ => {}
        }
    }
}

impl CaptureEvent<ExtImageCopyCaptureCursorSessionV1, usize> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        (_, &slot, _): (
            &ExtImageCopyCaptureCursorSessionV1,
            &usize,
            &QueueHandle<Self>,
        ),
    ) {
        let Some(rec) = self.cursors.get_mut(slot) else {
            return;
        };
        match event {
            ext_image_copy_capture_cursor_session_v1::Event::Enter => rec.enters += 1,
            ext_image_copy_capture_cursor_session_v1::Event::Leave => rec.leaves += 1,
            _ => {}
        }
    }
}

impl CaptureEvent<ExtSessionLockV1> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_session_lock_v1::Event,
        _: (&ExtSessionLockV1, &(), &QueueHandle<Self>),
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => self.lock_confirmed = true,
            ext_session_lock_v1::Event::Finished => self.lock_finished = true,
            _ => {}
        }
    }
}

impl CaptureEvent<ExtSessionLockSurfaceV1> for CaptureClientState {
    fn on_event(
        &mut self,
        event: ext_session_lock_surface_v1::Event,
        (surf, _, _): (&ExtSessionLockSurfaceV1, &(), &QueueHandle<Self>),
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = event {
            surf.ack_configure(serial);
        }
    }
}

delegate_noop!(CaptureClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(CaptureClientState: ignore wl_surface::WlSurface);
delegate_noop!(CaptureClientState: ignore wl_shm::WlShm);
delegate_noop!(CaptureClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(CaptureClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(CaptureClientState: ignore wl_pointer::WlPointer);
delegate_noop!(CaptureClientState: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(CaptureClientState: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(CaptureClientState: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(CaptureClientState: ignore ExtImageCaptureSourceV1);
delegate_noop!(CaptureClientState: ignore ExtImageCopyCaptureManagerV1);
delegate_noop!(CaptureClientState: ignore ExtSessionLockManagerV1);

pub struct ConnectedPeer {
    pub conn: Connection,
    pub queue: EventQueue<CaptureClientState>,
    pub registry: wl_registry::WlRegistry,
    pub state: CaptureClientState,
}

impl ConnectedPeer {
    pub fn connect(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
    ) -> Result<Self, String> {
        let conn = connect_pair(display, ClientState::default())?;
        let queue = conn.new_event_queue::<CaptureClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut peer = Self {
            conn,
            queue,
            registry,
            state: CaptureClientState::default(),
        };
        peer.pump(display, comp_state)?;
        Ok(peer)
    }

    pub fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
    ) -> Result<(), String> {
        pump_queue(
            &self.conn,
            &mut self.queue,
            &mut self.state,
            (display, comp_state),
        )
    }
}

#[derive(Default)]
pub struct ScreencopyLog {
    pub shm_buffer: Option<(u32, u32, u32)>,
    pub buffer_done: bool,
    pub ready: bool,
    pub failed: bool,
    pub non_failed_events: usize,
}

struct ScreencopyFrameData(Arc<Mutex<ScreencopyLog>>);

impl ObjectData for ScreencopyFrameData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match msg.opcode {
            0 => {
                log.non_failed_events += 1;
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
            2 => {
                log.non_failed_events += 1;
                log.ready = true;
            }
            3 => log.failed = true,
            6 => {
                log.non_failed_events += 1;
                log.buffer_done = true;
            }
            _ => log.non_failed_events += 1,
        }
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

struct ScreencopyNoop;

impl ObjectData for ScreencopyNoop {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

pub struct ScreencopyHandle {
    mgr_id: ObjectId,
    ver: u32,
}

impl ScreencopyHandle {
    pub fn bind(peer: &ConnectedPeer) -> Result<Self, String> {
        let (name, ver) = peer
            .state
            .sc_global
            .ok_or_else(|| "zwlr_screencopy_manager_v1 global not advertised".to_owned())?;
        let mgr_iface = ZwlrScreencopyManagerV1::interface();
        let mgr_id = peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: peer.registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(name),
                        Argument::Str(Some(Box::new(
                            CString::new("zwlr_screencopy_manager_v1").expect("valid cstr"),
                        ))),
                        Argument::Uint(ver),
                        Argument::NewId(ObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(ScreencopyNoop)),
                Some((mgr_iface, ver)),
            )
            .map_err(|e| format!("bind zwlr_screencopy_manager_v1 failed: {e}"))?;
        Ok(Self { mgr_id, ver })
    }

    fn send_capture_request(
        &self,
        peer: &ConnectedPeer,
        opcode: u16,
        args: Vec<Argument<ObjectId, std::os::fd::RawFd>>,
    ) -> Result<(ObjectId, Arc<Mutex<ScreencopyLog>>), String> {
        let log = Arc::new(Mutex::new(ScreencopyLog::default()));
        let id = peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.mgr_id.clone(),
                    opcode,
                    args: args.into(),
                },
                Some(Arc::new(ScreencopyFrameData(Arc::clone(&log)))),
                Some((ZwlrScreencopyFrameV1::interface(), self.ver)),
            )
            .map_err(|e| format!("screencopy opcode {opcode} failed: {e}"))?;
        Ok((id, log))
    }

    pub fn capture_output(
        &self,
        peer: &ConnectedPeer,
        output: &wl_output::WlOutput,
    ) -> Result<(ObjectId, Arc<Mutex<ScreencopyLog>>), String> {
        let args = vec![
            Argument::NewId(ObjectId::null()),
            Argument::Int(0),
            Argument::Object(output.id()),
        ];
        self.send_capture_request(peer, 0, args)
    }

    pub fn capture_region_oob(
        &self,
        peer: &ConnectedPeer,
        output: &wl_output::WlOutput,
        out_size: (u32, u32),
    ) -> Result<(ObjectId, Arc<Mutex<ScreencopyLog>>), String> {
        let args = vec![
            Argument::NewId(ObjectId::null()),
            Argument::Int(0),
            Argument::Object(output.id()),
            Argument::Int(i32::try_from(out_size.0).unwrap_or(1000) + 10),
            Argument::Int(i32::try_from(out_size.1).unwrap_or(1000) + 10),
            Argument::Int(64),
            Argument::Int(64),
        ];
        self.send_capture_request(peer, 1, args)
    }

    pub fn send_copy(
        &self,
        peer: &ConnectedPeer,
        frame_id: ObjectId,
        target: (&wl_buffer::WlBuffer, bool),
    ) -> Result<(), String> {
        let (buf, with_damage) = target;
        let opcode = if with_damage { 2 } else { 0 };
        peer.conn
            .backend()
            .send_request(
                Message {
                    sender_id: frame_id,
                    opcode,
                    args: vec![Argument::Object(buf.id())].into(),
                },
                None,
                None,
            )
            .map_err(|e| format!("screencopy copy(with_damage={with_damage}) failed: {e}"))?;
        Ok(())
    }

    pub fn destroy_frame(&self, peer: &ConnectedPeer, frame_id: ObjectId) {
        let _ = peer.conn.backend().send_request(
            Message {
                sender_id: frame_id,
                opcode: 1,
                args: Vec::new().into(),
            },
            None,
            None,
        );
    }
}
