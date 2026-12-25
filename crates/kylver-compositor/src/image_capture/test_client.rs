// SPDX-License-Identifier: MIT

//! Client-side capture event records and bindings for the headless protocol tests.
use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use kylver_protocol::wayland::client::{kylver_shell_manager_v1, kylver_shell_panel_v1};
use wayland_client::{
    QueueHandle, WEnum, delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::{
    ext::{
        foreign_toplevel_list::v1::client::{
            ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
        },
        image_capture_source::v1::client::{
            ext_foreign_toplevel_image_capture_source_manager_v1, ext_image_capture_source_v1,
            ext_output_image_capture_source_manager_v1,
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_cursor_session_v1, ext_image_copy_capture_frame_v1,
            ext_image_copy_capture_manager_v1, ext_image_copy_capture_session_v1,
        },
        session_lock::v1::client::{ext_session_lock_manager_v1, ext_session_lock_v1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

#[derive(Debug, Default, Clone)]
pub(super) struct SessionEvents {
    pub(super) sizes: Vec<(u32, u32)>,
    pub(super) shm_formats: Vec<wl_shm::Format>,
    pub(super) dmabuf_devices: Vec<Vec<u8>>,
    pub(super) dmabuf_formats: Vec<(u32, Vec<u64>)>,
    pub(super) done_count: usize,
    pub(super) stopped: bool,
}

#[derive(Debug, Default, Clone)]
pub(super) struct FrameEvents {
    pub(super) transforms: Vec<wl_output::Transform>,
    pub(super) damages: Vec<(i32, i32, i32, i32)>,
    pub(super) presentation_times: Vec<(u32, u32, u32)>,
    pub(super) ready: bool,
    pub(super) failed: Option<ext_image_copy_capture_frame_v1::FailureReason>,
}

#[derive(Debug, Default, Clone)]
pub(super) struct CursorEvents {
    pub(super) enters: usize,
    pub(super) leaves: usize,
    pub(super) positions: Vec<(i32, i32)>,
    pub(super) hotspots: Vec<(i32, i32)>,
}

#[derive(Debug, Default)]
pub(super) struct ForeignHandleRecord {
    pub(super) handle: Option<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1>,
    pub(super) title: String,
    pub(super) closed: bool,
}

pub(super) struct CaptureTestClient {
    pub(super) bind_globals: bool,
    pub(super) globals: Vec<String>,
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    pub(super) shm: Option<wl_shm::WlShm>,
    pub(super) wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pub(super) pointer: Option<wl_pointer::WlPointer>,
    pub(super) outputs: Vec<wl_output::WlOutput>,
    pub(super) foreign_list: Option<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1>,
    pub(super) output_source_mgr:
        Option<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1>,
    pub(super) toplevel_source_mgr: Option<
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    >,
    pub(super) copy_mgr: Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
    pub(super) shell_mgr: Option<kylver_shell_manager_v1::KylverShellManagerV1>,
    pub(super) session_lock_mgr: Option<ext_session_lock_manager_v1::ExtSessionLockManagerV1>,
    pub(super) foreign_handles: Vec<ForeignHandleRecord>,
    pub(super) sessions: Vec<SessionEvents>,
    pub(super) frames: Vec<FrameEvents>,
    pub(super) cursors: Vec<CursorEvents>,
    pub(super) last_configure_serial: Option<u32>,
}

impl Default for CaptureTestClient {
    fn default() -> Self {
        Self {
            bind_globals: true,
            globals: Vec::new(),
            compositor: None,
            shm: None,
            wm_base: None,
            seat: None,
            pointer: None,
            outputs: Vec::new(),
            foreign_list: None,
            output_source_mgr: None,
            toplevel_source_mgr: None,
            copy_mgr: None,
            shell_mgr: None,
            session_lock_mgr: None,
            foreign_handles: Vec::new(),
            sessions: Vec::new(),
            frames: Vec::new(),
            cursors: Vec::new(),
            last_configure_serial: None,
        }
    }
}

fn decode_modifiers(modifiers: &[u8]) -> Vec<u64> {
    modifiers
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect()
}

impl CaptureTestClient {
    pub(super) fn alloc_session_slot(&mut self) -> usize {
        let idx = self.sessions.len();
        self.sessions.push(SessionEvents::default());
        idx
    }

    pub(super) fn alloc_frame_slot(&mut self) -> usize {
        let idx = self.frames.len();
        self.frames.push(FrameEvents::default());
        idx
    }

    pub(super) fn alloc_cursor_slot(&mut self) -> usize {
        let idx = self.cursors.len();
        self.cursors.push(CursorEvents::default());
        idx
    }
}

delegate_noop!(CaptureTestClient: ignore wl_compositor::WlCompositor);
delegate_noop!(CaptureTestClient: ignore wl_surface::WlSurface);
delegate_noop!(CaptureTestClient: ignore wl_shm::WlShm);
delegate_noop!(CaptureTestClient: ignore wl_shm_pool::WlShmPool);
delegate_noop!(CaptureTestClient: ignore wl_buffer::WlBuffer);
delegate_noop!(CaptureTestClient: ignore wl_output::WlOutput);
delegate_noop!(CaptureTestClient: ignore wl_seat::WlSeat);
delegate_noop!(CaptureTestClient: ignore wl_pointer::WlPointer);
delegate_noop!(CaptureTestClient: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(CaptureTestClient: ignore ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(CaptureTestClient: ignore ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(CaptureTestClient: ignore ext_image_capture_source_v1::ExtImageCaptureSourceV1);
delegate_noop!(CaptureTestClient: ignore ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1);
delegate_noop!(CaptureTestClient: ignore kylver_shell_manager_v1::KylverShellManagerV1);
delegate_noop!(CaptureTestClient: ignore kylver_shell_panel_v1::KylverShellPanelV1);
delegate_noop!(CaptureTestClient: ignore ext_session_lock_manager_v1::ExtSessionLockManagerV1);
delegate_noop!(CaptureTestClient: ignore ext_session_lock_v1::ExtSessionLockV1);

delegate_dispatch!(CaptureTestClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for CaptureTestClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            self.globals.push(interface.clone());
            if !self.bind_globals {
                return;
            }
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    self.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, version.min(9), qh, ());
                    self.pointer = Some(seat.get_pointer(qh, ()));
                    self.seat = Some(seat);
                }
                "wl_output" => {
                    self.outputs
                        .push(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    self.foreign_list = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    self.output_source_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    self.toplevel_source_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    self.copy_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.shell_mgr = Some(registry.bind(name, version.min(10), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    self.session_lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_dispatch!(CaptureTestClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);

impl HandleEvent<xdg_wm_base::XdgWmBase> for CaptureTestClient {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        (): &(),
        (wm_base, _): (&xdg_wm_base::XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

delegate_dispatch!(CaptureTestClient: [xdg_surface::XdgSurface: ()] => TestDispatch);

impl HandleEvent<xdg_surface::XdgSurface> for CaptureTestClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        (): &(),
        (xdg_surface, _): (&xdg_surface::XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            self.last_configure_serial = Some(serial);
        }
    }
}

delegate_dispatch!(CaptureTestClient: [ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1: ()] => TestDispatch);

impl HandleEvent<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1> for CaptureTestClient {
    fn handle(
        &mut self,
        event: ext_foreign_toplevel_handle_v1::Event,
        (): &(),
        (proxy, _): (
            &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            &QueueHandle<Self>,
        ),
    ) {
        if let Some(rec) = self
            .foreign_handles
            .iter_mut()
            .find(|r| r.handle.as_ref() == Some(proxy))
        {
            match event {
                ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                    rec.title = title;
                }
                ext_foreign_toplevel_handle_v1::Event::Closed => {
                    rec.closed = true;
                }
                _ => {}
            }
        }
    }
}

delegate_dispatch!(CaptureTestClient: [ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1: usize] => TestDispatch);

impl HandleEvent<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, usize>
    for CaptureTestClient
{
    fn handle(
        &mut self,
        event: ext_image_copy_capture_session_v1::Event,
        &slot: &usize,
        _: (
            &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
            &QueueHandle<Self>,
        ),
    ) {
        let Some(rec) = self.sessions.get_mut(slot) else {
            return;
        };
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                rec.sizes.push((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => {
                rec.shm_formats.push(fmt);
            }
            ext_image_copy_capture_session_v1::Event::DmabufDevice { device } => {
                rec.dmabuf_devices.push(device);
            }
            ext_image_copy_capture_session_v1::Event::DmabufFormat { format, modifiers } => {
                rec.dmabuf_formats
                    .push((format, decode_modifiers(&modifiers)));
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                rec.done_count += 1;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                rec.stopped = true;
            }
            _ => {}
        }
    }
}

delegate_dispatch!(CaptureTestClient: [ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1: usize] => TestDispatch);

impl HandleEvent<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, usize>
    for CaptureTestClient
{
    fn handle(
        &mut self,
        event: ext_image_copy_capture_frame_v1::Event,
        &slot: &usize,
        _: (
            &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
            &QueueHandle<Self>,
        ),
    ) {
        let Some(rec) = self.frames.get_mut(slot) else {
            return;
        };
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform {
                transform: WEnum::Value(t),
            } => {
                rec.transforms.push(t);
            }
            ext_image_copy_capture_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                rec.damages.push((x, y, width, height));
            }
            ext_image_copy_capture_frame_v1::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                rec.presentation_times.push((tv_sec_hi, tv_sec_lo, tv_nsec));
            }
            ext_image_copy_capture_frame_v1::Event::Ready => {
                rec.ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed {
                reason: WEnum::Value(r),
            } => {
                rec.failed = Some(r);
            }
            _ => {}
        }
    }
}

delegate_dispatch!(CaptureTestClient: [ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1: usize] => TestDispatch);

impl
    HandleEvent<ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1, usize>
    for CaptureTestClient
{
    fn handle(
        &mut self,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        &slot: &usize,
        _: (
            &ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
            &QueueHandle<Self>,
        ),
    ) {
        let Some(rec) = self.cursors.get_mut(slot) else {
            return;
        };
        match event {
            ext_image_copy_capture_cursor_session_v1::Event::Enter => {
                rec.enters += 1;
            }
            ext_image_copy_capture_cursor_session_v1::Event::Leave => {
                rec.leaves += 1;
            }
            ext_image_copy_capture_cursor_session_v1::Event::Position { x, y } => {
                rec.positions.push((x, y));
            }
            ext_image_copy_capture_cursor_session_v1::Event::Hotspot { x, y } => {
                rec.hotspots.push((x, y));
            }
            _ => {}
        }
    }
}
