// SPDX-License-Identifier: MIT

//! Wayland `ext-image-copy-capture-v1` capture client and live output/toplevel catalog.
//!
//! Runs a dedicated `kylver-pw-wl` OS worker thread that owns the `wayland-client` connection,
//! tracks live `wl_output` (plus optional `zxdg_output_v1`) and `ext_foreign_toplevel_list_v1`
//! catalogs in a thread-safe [`CaptureCatalog`], and drives both:
//!
//! - **One-shot snapshot captures** ([`WaylandCaptureClient::capture_snapshot`]) returning
//!   [`CapturedImage`] buffers convertible to [`image::RgbaImage`], PNG bytes, or aspect-preserving
//!   `320×180` ScreenCast source-picker thumbnails.
//! - **Continuous capture sessions** ([`CaptureSessionCommand`]) backed by `ext-image-copy-capture-v1`
//!   and reusable 3-slot `memfd` buffer pools ([`ShmBufferPool`]), with immediate pause gating
//!   (`0%` idle compositor GPU overhead), cursor mode handling (`Hidden` / `Embedded` / `Metadata`),
//!   resize renegotiation on `FailureReason::BufferConstraints`, and target-closed notification on
//!   `session.stopped`.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use tokio::sync::{mpsc, oneshot};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    protocol::{
        wl_buffer::WlBuffer,
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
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
            ext_image_copy_capture_manager_v1::{
                self, ExtImageCopyCaptureManagerV1, Options as CaptureOptions,
            },
            ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
        },
    },
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    },
    xdg::xdg_output::zv1::client::{
        zxdg_output_manager_v1::ZxdgOutputManagerV1,
        zxdg_output_v1::{self, ZxdgOutputV1},
    },
};

use crate::dmabuf_pool::{
    DmabufFormatOffer, NegotiatedFormat, PixelFormat, PoolError, ShmBufferPool,
};

mod api;
mod catalog;
mod client;
mod constraints;
mod frames;
mod scheduling;
mod sessions;
mod snapshot;
mod state;
mod worker;

pub use api::{
    CaptureError, CaptureSessionCommand, CaptureSessionEvent, CaptureTarget, CapturedFrame,
    CursorMode, CursorState, DEFAULT_SNAPSHOT_TIMEOUT, DamageRect, SessionConstraints, StopReason,
    THUMBNAIL_MAX_HEIGHT, THUMBNAIL_MAX_WIDTH, UNKNOWN_FAILURE_RETRY_BACKOFF,
    combine_presentation_time_ns,
};
pub use catalog::{CaptureCatalog, OutputCatalogEntry, ToplevelCatalogEntry};
pub use client::WaylandCaptureClient;
use constraints::PendingConstraints;
pub use snapshot::{CapturedImage, compute_aspect_fit_dimensions};

#[cfg(test)]
use worker::{MAX_PREPARE_READ_ATTEMPTS, prepare_read_after_dispatch, prepare_read_with};

/// Maximum consecutive `BufferConstraints` retries allowed for a one-shot snapshot capture.
const MAX_SNAPSHOT_RETRIES: u8 = 2;

struct SnapshotRequest {
    snapshot_id: u64,
    target: CaptureTarget,
    include_cursor: bool,
    reply_tx: oneshot::Sender<Result<CapturedImage, CaptureError>>,
}

enum WorkerCommand {
    Snapshot(SnapshotRequest),
    CancelSnapshot { snapshot_id: u64 },
    Session(CaptureSessionCommand),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SessionDispatchKey {
    Snapshot(u64),
    Continuous(u64),
    Cursor(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FrameDispatchKey {
    Snapshot(u64),
    Continuous(u64),
    Cursor(u64),
}

struct OutputRecord {
    global_id: u32,
    proxy: WlOutput,
    xdg_output: Option<ZxdgOutputV1>,
    connector_name: String,
    description: String,
    logical_x: i32,
    logical_y: i32,
    logical_width: i32,
    logical_height: i32,
    has_xdg_logical_pos: bool,
    has_xdg_logical_size: bool,
    mode_width: i32,
    mode_height: i32,
    refresh_mhz: i32,
    scale: i32,
    transform: wl_output::Transform,
}

struct ToplevelRecord {
    handle: ExtForeignToplevelHandleV1,
    identifier: String,
    app_id: String,
    title: String,
}

struct InFlightFrame {
    proxy: ExtImageCopyCaptureFrameV1,
    slot_index: usize,
    transform: wl_output::Transform,
    damage: Vec<DamageRect>,
    presentation_time_ns: Option<u64>,
}

struct SnapshotCapture {
    source: ExtImageCaptureSourceV1,
    session: ExtImageCopyCaptureSessionV1,
    pending_constraints: PendingConstraints,
    constraints: Option<SessionConstraints>,
    pool: Option<ShmBufferPool>,
    in_flight: Option<InFlightFrame>,
    retries: u8,
    reply_tx: Option<oneshot::Sender<Result<CapturedImage, CaptureError>>>,
}

struct CursorCaptureSubsession {
    cursor_session: ExtImageCopyCaptureCursorSessionV1,
    inner_session: ExtImageCopyCaptureSessionV1,
    pending_constraints: PendingConstraints,
    constraints: Option<SessionConstraints>,
    pool: Option<ShmBufferPool>,
    in_flight: Option<InFlightFrame>,
    retry_deadline: Option<Instant>,
    state: CursorState,
    stopped: bool,
}

struct ContinuousCaptureSession {
    session_id: u64,
    source: ExtImageCaptureSourceV1,
    session: ExtImageCopyCaptureSessionV1,
    cursor: Option<CursorCaptureSubsession>,
    pending_constraints: PendingConstraints,
    constraints: Option<SessionConstraints>,
    preferred_format: Option<PixelFormat>,
    pool: Option<ShmBufferPool>,
    in_flight: Option<InFlightFrame>,
    retry_deadline: Option<Instant>,
    paused: bool,
    stopped: bool,
    event_tx: mpsc::UnboundedSender<CaptureSessionEvent>,
}

struct CaptureClientState {
    catalog: Arc<RwLock<CaptureCatalog>>,
    shm: Option<WlShm>,
    dmabuf: Option<ZwpLinuxDmabufV1>,
    xdg_output_manager: Option<ZxdgOutputManagerV1>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    foreign_list: Option<ExtForeignToplevelListV1>,
    output_source_mgr: Option<ExtOutputImageCaptureSourceManagerV1>,
    toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    capture_mgr: Option<ExtImageCopyCaptureManagerV1>,
    outputs: HashMap<u32, OutputRecord>,
    toplevels: Vec<ToplevelRecord>,
    snapshots: HashMap<u64, SnapshotCapture>,
    sessions: HashMap<u64, ContinuousCaptureSession>,
}

struct Global<'a> {
    registry: &'a WlRegistry,
    name: u32,
    version: u32,
    qh: &'a QueueHandle<CaptureClientState>,
}

impl Global<'_> {
    fn bind(&self, state: &mut CaptureClientState, interface: &str) {
        let Self {
            registry,
            name,
            version,
            qh,
        } = *self;
        match interface {
            "wl_shm" if state.shm.is_none() => {
                state.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_output" => {
                let proxy: WlOutput = registry.bind(name, version.min(4), qh, name);
                let mut rec = OutputRecord::new(name, proxy);
                if let Some(ref xdg_mgr) = state.xdg_output_manager {
                    rec.xdg_output = Some(xdg_mgr.get_xdg_output(&rec.proxy, qh, name));
                }
                state.outputs.insert(name, rec);
            }
            "zxdg_output_manager_v1" if state.xdg_output_manager.is_none() => {
                state.xdg_output_manager = Some(registry.bind(name, version.min(3), qh, ()));
                state.bind_missing_xdg_outputs(qh);
            }
            "wl_seat" if state.seat.is_none() => {
                state.seat = Some(registry.bind(name, version.min(7), qh, ()));
            }
            "zwp_linux_dmabuf_v1" if state.dmabuf.is_none() => {
                state.dmabuf = Some(registry.bind(name, version.min(4), qh, ()));
            }
            _ => self.bind_capture(state, interface),
        }
    }

    fn bind_capture(&self, state: &mut CaptureClientState, interface: &str) {
        let Self {
            registry,
            name,
            version,
            qh,
        } = *self;
        match interface {
            "ext_foreign_toplevel_list_v1" if state.foreign_list.is_none() => {
                state.foreign_list = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "ext_output_image_capture_source_manager_v1" if state.output_source_mgr.is_none() => {
                state.output_source_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "ext_foreign_toplevel_image_capture_source_manager_v1"
                if state.toplevel_source_mgr.is_none() =>
            {
                state.toplevel_source_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "ext_image_copy_capture_manager_v1" if state.capture_mgr.is_none() => {
                state.capture_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, ()> for CaptureClientState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => Global {
                registry,
                name,
                version,
                qh,
            }
            .bind(state, &interface),
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(mut rec) = state.outputs.remove(&name) {
                    rec.destroy();
                    let mut cat = state
                        .catalog
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cat.remove_output_by_global(name);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlShm, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wayland_client::protocol::wl_shm_pool::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wayland_client::protocol::wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxDmabufV1,
        _: wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        _: wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, u32> for CaptureClientState {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        &global_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.outputs.get_mut(&global_id) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                rec.logical_x = x;
                rec.logical_y = y;
                rec.has_xdg_logical_pos = true;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                rec.logical_width = width;
                rec.logical_height = height;
                rec.has_xdg_logical_size = true;
            }
            zxdg_output_v1::Event::Name { name } => {
                rec.connector_name = name;
            }
            zxdg_output_v1::Event::Description { description } => {
                rec.description = description;
            }
            zxdg_output_v1::Event::Done => {
                state.publish_output(global_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for CaptureClientState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &global_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.outputs.get_mut(&global_id) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x,
                y,
                transform: WEnum::Value(transform),
                ..
            } => {
                if !rec.has_xdg_logical_pos {
                    rec.logical_x = x;
                    rec.logical_y = y;
                }
                rec.transform = transform;
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                rec.mode_width = width;
                rec.mode_height = height;
                rec.refresh_mhz = refresh;
            }
            wl_output::Event::Scale { factor } => {
                rec.scale = factor.max(1);
            }
            wl_output::Event::Name { name } => {
                rec.connector_name = name;
            }
            wl_output::Event::Description { description } => {
                rec.description = description;
            }
            wl_output::Event::Done => {
                state.publish_output(global_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for CaptureClientState {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(pointer) = state.pointer.take()
                && pointer.version() >= 3
            {
                pointer.release();
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &WlPointer,
        _: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for CaptureClientState {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                state.toplevels.push(ToplevelRecord {
                    handle: toplevel,
                    identifier: String::new(),
                    app_id: String::new(),
                    title: String::new(),
                });
            }
            ext_foreign_toplevel_list_v1::Event::Finished => {
                state.foreign_list = None;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        CaptureClientState,
        ExtForeignToplevelListV1,
        [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (
                ExtForeignToplevelHandleV1,
                ()
            ),
        ]
    );
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for CaptureClientState {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(pos) = state.toplevels.iter().position(|rec| &rec.handle == proxy) else {
            return;
        };
        match event {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                state.toplevels[pos].identifier = identifier;
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                state.toplevels[pos].title = title;
            }
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                state.toplevels[pos].app_id = app_id;
            }
            ext_foreign_toplevel_handle_v1::Event::Done => {
                let rec = &state.toplevels[pos];
                if !rec.identifier.is_empty() {
                    let entry = ToplevelCatalogEntry {
                        identifier: rec.identifier.clone(),
                        app_id: rec.app_id.clone(),
                        title: rec.title.clone(),
                        handle: Some(rec.handle.clone()),
                    };
                    let mut cat = state
                        .catalog
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cat.upsert_toplevel(entry);
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                let rec = state.toplevels.swap_remove(pos);
                if !rec.identifier.is_empty() {
                    let mut cat = state
                        .catalog
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cat.remove_toplevel(&rec.identifier);
                }
                rec.handle.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ExtOutputImageCaptureSourceManagerV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCaptureSourceV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ExtImageCaptureSourceV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for CaptureClientState {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureManagerV1,
        _: ext_image_copy_capture_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionDispatchKey> for CaptureClientState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        &key: &SessionDispatchKey,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::Done => state.constraints_done(key, qh),
            Event::Stopped => state.session_stopped(key),
            offer => {
                if let Some(pending) = state.pending_constraints(key) {
                    pending.record_offer(offer, key);
                }
            }
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, FrameDispatchKey> for CaptureClientState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        &key: &FrameDispatchKey,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => state.frame_ready(key, qh),
            Event::Failed { reason } => state.frame_failed(key, reason, qh),
            metadata => state.frame_metadata(key, metadata),
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, u64> for CaptureClientState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        &session_id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(session) = state.sessions.get_mut(&session_id) else {
            return;
        };
        let Some(ref mut cursor) = session.cursor else {
            return;
        };
        match event {
            ext_image_copy_capture_cursor_session_v1::Event::Enter => {
                cursor.state.visible = true;
            }
            ext_image_copy_capture_cursor_session_v1::Event::Leave => {
                cursor.state.visible = false;
            }
            ext_image_copy_capture_cursor_session_v1::Event::Position { x, y } => {
                cursor.state.x = x;
                cursor.state.y = y;
            }
            ext_image_copy_capture_cursor_session_v1::Event::Hotspot { x, y } => {
                cursor.state.hotspot_x = x;
                cursor.state.hotspot_y = y;
            }
            _ => return,
        }
        let _ = session
            .event_tx
            .send(CaptureSessionEvent::CursorUpdated(cursor.state.clone()));
    }
}

#[cfg(test)]
pub(crate) mod tests;
