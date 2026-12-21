// SPDX-License-Identifier: MIT

//! Modern Wayland screen capture protocols (`ext-image-capture-source-v1` and
//! `ext-image-copy-capture-v1`) and Component 06 portal contract helpers.
//!
//! Advertises three privileged globals — all strictly gated by
//! [`crate::security_context::can_view_privileged_desktop`] so sandboxed clients and clients
//! lacking a [`crate::state::ClientState`] attachment never see or bind them:
//! - `ext_output_image_capture_source_manager_v1` (v1)
//! - `ext_foreign_toplevel_image_capture_source_manager_v1` (v1)
//! - `ext_image_copy_capture_manager_v1` (v1)
//!
//! All capture fulfillment shares the Stage B `wgpu` capture pipeline
//! ([`kylver_gpu::DmabufCaptureBlitter`] for zero-copy GPU-to-DMA-BUF blits and
//! [`kylver_gpu::AsyncCaptureReadback`] + `wl_shm` writer for shared-memory buffers) plus a
//! deterministic headless fallback. Single-window captures render through
//! [`StageBRenderOptions::only_window`] with `exclude_capture_ui: true` so sibling windows,
//! notifications, and shell panels never bleed into captured pixels. While the session is locked
//! (`KylverState::core.is_locked()`), all pending and newly submitted capture frames immediately
//! fail with [`FailureReason::Unknown`] and cursor sessions emit `leave` so zero pre-lock or
//! lock-screen pixels or pointer positions ever leak.
//!
//! This module is 100% safe Rust (zero `unsafe`).

mod buffer;
mod constraints;
mod copy;
mod cursor;
mod dispatch;
mod registration;
mod sessions;
use cursor::resolve_current_cursor_sprite;
mod geometry;
use buffer::{emit_session_constraints, validate_dmabuf_constraints, validate_frame_buffer};
use geometry::{logical_point_to_physical_transformed, resolve_target_geometry};
pub(crate) use geometry::{resolve_window_geometry, unrotated_window_render_target};
use std::{
    collections::HashMap,
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use kylver_core::{OutputId, Rect as CoreRect, WindowId};
use kylver_gpu::{
    CaptureCropRect, DmabufPlaneDesc, MAX_DMABUF_PLANES, MemfdPanelHost, OutputTransform,
    ScanoutDmabufDesc, logical_rect_to_physical_transformed,
};
use smithay::{
    backend::allocator::{Buffer as AllocatorBuffer, dmabuf::Dmabuf},
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    reexports::{
        wayland_protocols::ext::{
            image_capture_source::v1::server::{
                ext_foreign_toplevel_image_capture_source_manager_v1::{
                    self, ExtForeignToplevelImageCaptureSourceManagerV1,
                },
                ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
                ext_output_image_capture_source_manager_v1::{
                    self, ExtOutputImageCaptureSourceManagerV1,
                },
            },
            image_copy_capture::v1::server::{
                ext_image_copy_capture_cursor_session_v1::{
                    self, ExtImageCopyCaptureCursorSessionV1,
                },
                ext_image_copy_capture_frame_v1::{
                    self, ExtImageCopyCaptureFrameV1, FailureReason,
                },
                ext_image_copy_capture_manager_v1::{
                    self, ExtImageCopyCaptureManagerV1, Options as CaptureOptions,
                },
                ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::ClientId,
            protocol::{wl_buffer::WlBuffer, wl_output, wl_shm},
        },
    },
    wayland::{compositor, dmabuf::get_dmabuf, shm::with_buffer_contents},
};
use tracing::{debug, warn};

use crate::{
    backend::scene::{
        CaptureRequest, OutputRenderTargetSpec, SceneCaptureTarget, StageBRenderOptions,
        StageBSceneHost, resolve_isolated_window_pose,
    },
    capture::{
        output_render_target_spec, screencopy_dmabuf_flags_supported, synthetic_rgba_frame,
        write_rgba_to_shm_argb8888,
    },
    cursor_theme::{CursorSprite, fallback_cursor_sprite},
    foreign_toplevel::resolve_foreign_toplevel_window_id,
    presentation::{CLOCK_MONOTONIC_ID, current_clock_duration},
    security_context::can_view_privileged_desktop,
    state::KylverState,
};

/// Maximum number of concurrent active `ext_image_copy_capture_session_v1` (or cursor session)
/// instances permitted compositor-wide to prevent unbounded resource exhaustion.
pub const MAX_IMAGE_COPY_SESSIONS: usize = 32;

/// Maximum number of client `damage_buffer` rectangles retained on a single frame.
const MAX_FRAME_DAMAGE_RECTS: usize = 64;

/// Protocol version advertised for `ext_output_image_capture_source_manager_v1`,
/// `ext_foreign_toplevel_image_capture_source_manager_v1`, and
/// `ext_image_copy_capture_manager_v1`.
const IMAGE_CAPTURE_PROTOCOL_VERSION: u32 = 1;

/// SHM buffer formats advertised on every `ext_image_copy_capture_session_v1`.
const SUPPORTED_SHM_FORMATS: [wl_shm::Format; 3] = [
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Abgr8888,
];

/// Registers the three `ext-image-capture-source-v1` and `ext-image-copy-capture-v1` Wayland
/// globals on `display_handle`, each gated by [`can_view_privileged_desktop`].
pub fn register_image_capture_globals(display_handle: &DisplayHandle) {
    display_handle.create_global::<KylverState, ExtOutputImageCaptureSourceManagerV1, ()>(
        IMAGE_CAPTURE_PROTOCOL_VERSION,
        (),
    );
    display_handle.create_global::<KylverState, ExtForeignToplevelImageCaptureSourceManagerV1, ()>(
        IMAGE_CAPTURE_PROTOCOL_VERSION,
        (),
    );
    display_handle.create_global::<KylverState, ExtImageCopyCaptureManagerV1, ()>(
        IMAGE_CAPTURE_PROTOCOL_VERSION,
        (),
    );
}

/// Logical target referenced by an `ext_image_capture_source_v1` object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CaptureSourceTarget {
    /// Captures a live compositor output identified by its connector/output name.
    Output(String),
    /// Captures an isolated single managed window (and its popups) identified by [`WindowId`].
    Toplevel(WindowId),
    /// Target could not be resolved or was already inactive when the source was created.
    Invalid,
}

/// User data attached to each `ext_image_capture_source_v1` resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCaptureSourceData {
    /// Resolved capture source target.
    pub target: CaptureSourceTarget,
}

/// Monotonic identifier for an `ext_image_copy_capture_session_v1` resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageCopySessionId(pub u64);

/// Monotonic identifier for an `ext_image_copy_capture_frame_v1` resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageCopyFrameId(pub u64);

/// Monotonic identifier for an `ext_image_copy_capture_cursor_session_v1` resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageCopyCursorSessionId(pub u64);

/// User data attached to each `ext_image_copy_capture_session_v1` resource.
///
/// Tracks whether a live `ext_image_copy_capture_frame_v1` child object currently exists via an
/// atomic flag so `Error::DuplicateFrame` is enforced unconditionally even on immediately-stopped
/// or cap-rejected sessions without retaining dead entries in [`ImageCopyCaptureManager`].
#[derive(Debug)]
pub struct ImageCopySessionData {
    /// Monotonic identifier for this session.
    pub id: ImageCopySessionId,
    live_frame: Arc<AtomicBool>,
}

impl ImageCopySessionData {
    fn new(id: ImageCopySessionId) -> Self {
        Self {
            id,
            live_frame: Arc::new(AtomicBool::new(false)),
        }
    }

    fn claim_frame_slot(&self) -> bool {
        !self.live_frame.swap(true, Ordering::AcqRel)
    }
}

/// User data attached to each `ext_image_copy_capture_frame_v1` resource.
///
/// Carries an optional reference to the parent session's `live_frame` atomic flag (cleared on
/// destroy/disconnect) plus lightweight per-frame atomics so frames created on immediately-stopped
/// sessions enforce `NoBuffer`, `InvalidBufferDamage`, `AlreadyCaptured`, and
/// `FailureReason::Stopped` without allocating entries in [`ImageCopyCaptureManager`].
#[derive(Debug)]
pub struct ImageCopyFrameData {
    /// Monotonic identifier for this frame (`ImageCopyFrameId(0)` for stopped/inert frames).
    pub id: ImageCopyFrameId,
    session_live_frame: Option<Arc<AtomicBool>>,
    stopped_has_buffer: AtomicBool,
    stopped_captured: AtomicBool,
}

impl ImageCopyFrameData {
    const fn active(id: ImageCopyFrameId, session_live_frame: Arc<AtomicBool>) -> Self {
        Self {
            id,
            session_live_frame: Some(session_live_frame),
            stopped_has_buffer: AtomicBool::new(false),
            stopped_captured: AtomicBool::new(false),
        }
    }

    const fn stopped(session_live_frame: Arc<AtomicBool>) -> Self {
        Self {
            id: ImageCopyFrameId(0),
            session_live_frame: Some(session_live_frame),
            stopped_has_buffer: AtomicBool::new(false),
            stopped_captured: AtomicBool::new(false),
        }
    }

    const fn inert() -> Self {
        Self {
            id: ImageCopyFrameId(0),
            session_live_frame: None,
            stopped_has_buffer: AtomicBool::new(false),
            stopped_captured: AtomicBool::new(false),
        }
    }

    fn release_session_slot(&self) {
        if let Some(ref live_frame) = self.session_live_frame {
            live_frame.store(false, Ordering::Release);
        }
    }
}

/// User data attached to each `ext_image_copy_capture_cursor_session_v1` resource.
///
/// Tracks `get_capture_session` invocation atomically so `Error::DuplicateSession` is enforced
/// unconditionally even on cap-rejected or immediately-stopped cursor sessions.
#[derive(Debug)]
pub struct ImageCopyCursorSessionData {
    /// Monotonic identifier for this cursor session.
    pub id: ImageCopyCursorSessionId,
    capture_session_created: AtomicBool,
}

impl ImageCopyCursorSessionData {
    const fn new(id: ImageCopyCursorSessionId) -> Self {
        Self {
            id,
            capture_session_created: AtomicBool::new(false),
        }
    }

    fn claim_capture_session(&self) -> bool {
        !self.capture_session_created.swap(true, Ordering::AcqRel)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionKind {
    Content { paint_cursors: bool },
    Cursor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CursorSignature {
    Hidden,
    Named(CursorIcon),
    Surface { object_id: u32, hotspot: (i32, i32) },
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedTargetGeometry {
    pub(crate) output_id: OutputId,
    pub(crate) output_logical_rect: CoreRect,
    pub(crate) local_logical_rect: CoreRect,
    pub(crate) target_spec: OutputRenderTargetSpec,
    pub(crate) crop: CaptureCropRect,
    pub(crate) only_window: Option<WindowId>,
    pub(crate) output_is_hdr: bool,
}

struct ImageCopySession {
    resource: ExtImageCopyCaptureSessionV1,
    target: CaptureSourceTarget,
    kind: SessionKind,
    current_size: (u32, u32),
    current_is_hdr: bool,
    dirty: bool,
    has_delivered_frame: bool,
    last_cursor_inside: bool,
    live_frame: Option<ImageCopyFrameId>,
    stopped: bool,
    resource_destroyed: bool,
}

struct ImageCopyFrame {
    resource: ExtImageCopyCaptureFrameV1,
    session_id: ImageCopySessionId,
    session_stopped: bool,
    attached_buffer: Option<WlBuffer>,
    damage_rects: Vec<[i32; 4]>,
    captured: bool,
    completed: bool,
    pending_capture: bool,
}

struct ImageCopyCursorSession {
    resource: ExtImageCopyCaptureCursorSessionV1,
    target: CaptureSourceTarget,
    inner_session_id: Option<ImageCopySessionId>,
    entered: bool,
    last_position: Option<(i32, i32)>,
    last_hotspot: Option<(i32, i32)>,
    stopped: bool,
}

/// Pending non-blocking GPU-to-SHM `ext-image-copy-capture-v1` frame awaiting async staging map.
struct PendingAsyncShmFrame {
    generation: u64,
    resource: ExtImageCopyCaptureFrameV1,
    session_id: ImageCopySessionId,
    buffer: WlBuffer,
    output_id: OutputId,
    size: (u32, u32),
    is_hdr: bool,
    transform: wl_output::Transform,
    timestamp: Duration,
}

/// Compositor-owned runtime managing `ext-image-capture-source-v1` and
/// `ext-image-copy-capture-v1` sessions, cursor sessions, and damage-paced frame fulfillment.
pub struct ImageCopyCaptureManager {
    next_session_id: u64,
    next_frame_id: u64,
    next_cursor_session_id: u64,
    sessions: HashMap<ImageCopySessionId, ImageCopySession>,
    frames: HashMap<ImageCopyFrameId, ImageCopyFrame>,
    pending_async_shm: VecDeque<PendingAsyncShmFrame>,
    cursor_sessions: HashMap<ImageCopyCursorSessionId, ImageCopyCursorSession>,
    last_cursor_signature: Option<CursorSignature>,
    last_pointer_location: Option<(f64, f64)>,
}

impl KylverState {
    fn destroy_image_copy_session(&mut self, id: ImageCopySessionId) {
        self.image_capture.handle_session_destroyed(id);
        self.reevaluate_stashed_windows();
        self.sync_x11_hidden_states();
    }

    /// Executes due `ext-image-copy-capture-v1` frames using the Stage B `wgpu` pipeline on the
    /// primary output (or offscreen capture target).
    pub fn process_image_copy_captures(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
    ) {
        let rendered_output_id = rendered_output.map(|_| {
            self.primary_output()
                .map_or_else(|| self.core.focused_output(), |out| out.id)
        });
        self.process_image_copy_captures_for_output(
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            true,
        );
    }

    /// Multi-output aware Stage B `wgpu` fulfillment entrypoint for `ext-image-copy-capture-v1`.
    pub fn process_image_copy_captures_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
    ) {
        if self.core.is_locked() {
            self.image_capture.abort_all_for_session_lock();
            return;
        }
        if process_primary_work {
            self.sync_image_copy_cursors();
        }
        if self.image_capture.frames.is_empty() {
            return;
        }
        self.sync_image_copy_constraints();

        let due_frame_ids = self.collect_due_frame_ids(rendered_output_id, process_primary_work);
        let mut pass = copy::RenderPass {
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
        };
        for frame_id in due_frame_ids {
            self.fulfill_single_wgpu_frame(frame_id, &mut pass);
        }
    }

    pub fn poll_async_image_copy_captures(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &MemfdPanelHost,
    ) {
        self.drain_async_shm_frames(scene, panel_host);
    }

    pub fn process_image_copy_captures_nonblocking_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
    ) {
        if self.core.is_locked() {
            self.image_capture.abort_all_for_session_lock();
            return;
        }
        if process_primary_work {
            self.drain_async_shm_frames(scene, panel_host);
            self.sync_image_copy_cursors();
        }
        if self.image_capture.frames.is_empty() {
            return;
        }
        self.sync_image_copy_constraints();

        let due_frame_ids = self.collect_due_frame_ids(rendered_output_id, process_primary_work);
        let mut pass = copy::RenderPass {
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
        };
        for frame_id in due_frame_ids {
            self.submit_single_wgpu_frame_nonblocking(frame_id, &mut pass);
        }
    }
}

pub(crate) use geometry::output_transform_to_wl;

// ============================================================================
// `ext-image-capture-source-v1` Wayland Global & Resource Dispatch
// ============================================================================

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource {
            source,
            output,
        } = request
        {
            let target = state
                .outputs
                .output_by_resource(&output)
                .filter(|out| out.is_independent())
                .map_or(CaptureSourceTarget::Invalid, |out| {
                    CaptureSourceTarget::Output(out.info.name.clone())
                });
            data_init.init(source, ImageCaptureSourceData { target });
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let target = resolve_foreign_toplevel_window_id(&toplevel_handle)
                .filter(|&win_id| state.core.window(win_id).is_some())
                .map_or(CaptureSourceTarget::Invalid, CaptureSourceTarget::Toplevel);
            data_init.init(source, ImageCaptureSourceData { target });
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, ImageCaptureSourceData> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &ImageCaptureSourceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // Only `destroy` exists on `ext_image_capture_source_v1`.
    }
}

// ============================================================================
// `ext-image-copy-capture-v1` Wayland Global & Resource Dispatch
// ============================================================================

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let session_id = state.image_capture.allocate_session_id();
                let session_res = data_init.init(session, ImageCopySessionData::new(session_id));

                let paint_cursors = match options {
                    WEnum::Value(opts) => opts.contains(CaptureOptions::PaintCursors),
                    WEnum::Unknown(raw) => {
                        debug!(
                            raw_options = raw,
                            "rejecting ext_image_copy_capture_manager_v1::create_session with invalid options"
                        );
                        resource.post_error(
                            ext_image_copy_capture_manager_v1::Error::InvalidOption,
                            "invalid option flags in create_session",
                        );
                        return;
                    }
                };

                registration::create_content_session(
                    state,
                    (session_id, session_res),
                    &source,
                    paint_cursors,
                );
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source,
                pointer: _,
            } => {
                let cursor_id = state.image_capture.allocate_cursor_session_id();
                let cursor_res =
                    data_init.init(session, ImageCopyCursorSessionData::new(cursor_id));

                registration::create_cursor_session(state, cursor_id, cursor_res, &source);
            }
            ext_image_copy_capture_manager_v1::Request::Destroy | _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ImageCopyCursorSessionData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        cursor_data: &ImageCopyCursorSessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } => {
                let session_id = state.image_capture.allocate_session_id();
                let session_res = data_init.init(session, ImageCopySessionData::new(session_id));

                if !cursor_data.claim_capture_session() {
                    resource.post_error(
                        ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession,
                        "get_capture_session has already been called on this cursor session",
                    );
                    return;
                }

                registration::create_cursor_capture(state, cursor_data, session_id, session_res);
            }
            ext_image_copy_capture_cursor_session_v1::Request::Destroy => {
                state
                    .image_capture
                    .handle_cursor_session_destroyed(cursor_data.id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtImageCopyCaptureCursorSessionV1,
        cursor_data: &ImageCopyCursorSessionData,
    ) {
        state
            .image_capture
            .handle_cursor_session_destroyed(cursor_data.id);
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ImageCopySessionData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        session_data: &ImageCopySessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_session_v1::Request::CreateFrame { frame } => {
                if !session_data.claim_frame_slot() {
                    data_init.init(frame, ImageCopyFrameData::inert());
                    resource.post_error(
                        ext_image_copy_capture_session_v1::Error::DuplicateFrame,
                        "create_frame sent before destroying previous frame",
                    );
                    return;
                }

                let live_flag = Arc::clone(&session_data.live_frame);
                let session_active = state
                    .image_capture
                    .sessions
                    .get(&session_data.id)
                    .is_some_and(|session| !session.stopped);
                if session_active {
                    let frame_id = state.image_capture.allocate_frame_id();
                    let frame_res =
                        data_init.init(frame, ImageCopyFrameData::active(frame_id, live_flag));
                    if let Some(session) = state.image_capture.sessions.get_mut(&session_data.id) {
                        session.live_frame = Some(frame_id);
                    }
                    state.image_capture.frames.insert(
                        frame_id,
                        ImageCopyFrame {
                            resource: frame_res,
                            session_id: session_data.id,
                            session_stopped: false,
                            attached_buffer: None,
                            damage_rects: Vec::new(),
                            captured: false,
                            completed: false,
                            pending_capture: false,
                        },
                    );
                } else {
                    // Session is stopped or cap-rejected: enforce per-frame protocol errors and
                    // emit `FailureReason::Stopped` using resource-local atomics without inserting
                    // into `self.frames` (preventing unbounded allocation from stopped sessions).
                    data_init.init(frame, ImageCopyFrameData::stopped(live_flag));
                }
            }
            ext_image_copy_capture_session_v1::Request::Destroy => {
                state.destroy_image_copy_session(session_data.id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtImageCopyCaptureSessionV1,
        session_data: &ImageCopySessionData,
    ) {
        state.destroy_image_copy_session(session_data.id);
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ImageCopyFrameData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        frame_data: &ImageCopyFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, ext_image_copy_capture_frame_v1::Request::Destroy) {
            state.image_capture.handle_frame_destroyed(frame_data);
        } else {
            dispatch::dispatch(state, resource, frame_data, request);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtImageCopyCaptureFrameV1,
        frame_data: &ImageCopyFrameData,
    ) {
        state.image_capture.handle_frame_destroyed(frame_data);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod test_client;

// Unlike the other probe events, a toplevel announcement creates a child proxy.
// Assign it to the announcing client's queue before handling its events.
#[cfg(test)]
mod toplevel_dispatch {
    use super::test_client::{CaptureTestClient, ForeignHandleRecord};
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
        ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1,
    };
    impl Dispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()> for CaptureTestClient {
        fn event(
            state: &mut Self,
            _: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
            event: ext_foreign_toplevel_list_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
                state.foreign_handles.push(ForeignHandleRecord {
                    handle: Some(toplevel),
                    title: String::new(),
                    closed: false,
                });
            }
        }

        wayland_client::event_created_child!(CaptureTestClient, ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ())
        ]);
    }
}
