// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
mod async_dmabuf;
pub use async_dmabuf::{
    AsyncCaptureContext, AsyncCaptureSubmission, AsyncDmabufJobId, CaptureSourcePin,
    MAX_PINNED_SLOTS_PER_OUTPUT, OutputSlotPinRegistry, PendingAsyncDmabufFrame,
    PendingDstFenceWait,
};
mod buffer;
mod constraints;
mod copy;
mod cursor;
mod damage;
pub use damage::{
    MAX_CAPTURE_DAMAGE_RECTS, SessionDamage, from_frame_damage, rect_list_bounds,
    union_session_and_client_damage,
};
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
    os::fd::OwnedFd,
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

pub const MAX_IMAGE_COPY_SESSIONS: usize = 32;

const MAX_FRAME_DAMAGE_RECTS: usize = 64;

const IMAGE_CAPTURE_PROTOCOL_VERSION: u32 = 1;

const SUPPORTED_SHM_FORMATS: [wl_shm::Format; 3] = [
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Abgr8888,
];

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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CaptureSourceTarget {
    Output(String),
    Toplevel(WindowId),
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCaptureSourceData {
    pub target: CaptureSourceTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageCopySessionId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageCopyFrameId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageCopyCursorSessionId(pub u64);

#[derive(Debug)]
pub struct ImageCopySessionData {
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

#[derive(Debug)]
pub struct ImageCopyFrameData {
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

#[derive(Debug)]
pub struct ImageCopyCursorSessionData {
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
    damage: SessionDamage,
    has_delivered_frame: bool,
    last_cursor_inside: bool,
    last_cursor_rect: Option<kylver_gpu::PhysicalRect>,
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
    submitted_damage: SessionDamage,
    captured: bool,
    completed: bool,
    pending_capture: bool,
    waiting_on_dst_fence: bool,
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
    submitted_damage: SessionDamage,
    damage_rects: Vec<kylver_gpu::PhysicalRect>,
}

pub struct ImageCopyCaptureManager {
    next_session_id: u64,
    next_frame_id: u64,
    next_cursor_session_id: u64,
    next_dmabuf_job_id: u64,
    sessions: HashMap<ImageCopySessionId, ImageCopySession>,
    frames: HashMap<ImageCopyFrameId, ImageCopyFrame>,
    pending_async_shm: VecDeque<PendingAsyncShmFrame>,
    pending_async_dmabuf: HashMap<AsyncDmabufJobId, PendingAsyncDmabufFrame>,
    pending_dst_fence_waits: Vec<PendingDstFenceWait>,
    cancelled_dst_wait_frames: Vec<ImageCopyFrameId>,
    pending_dmabuf_sync_registrations: Vec<(AsyncDmabufJobId, OwnedFd)>,
    cancelled_async_dmabuf_jobs: Vec<AsyncDmabufJobId>,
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

    pub fn process_image_copy_captures_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
    ) {
        if self.capture_blocked() {
            self.drain_async_shm_frames(scene, panel_host);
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
            explicit_sync: None,
            source_surface: None,
            source_pin: None,
            pinned_slots: None,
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
        self.process_image_copy_captures_async_for_output(
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            process_primary_work,
            AsyncCaptureContext::default(),
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "extends non-blocking image-copy dispatch with async DMA-BUF sync pool, source surface, and slot pin context"
    )]
    pub fn process_image_copy_captures_async_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
        async_ctx: AsyncCaptureContext<'_>,
    ) {
        if self.capture_blocked() {
            self.drain_async_shm_frames(scene, panel_host);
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

        let due_frame_ids = self.collect_due_frame_ids_with_policy(
            rendered_output_id,
            process_primary_work,
            async_ctx.pinned_slots.as_deref(),
            async_ctx.source_pin.as_ref(),
            async_ctx.skip_outputs,
        );
        let mut pass = copy::RenderPass {
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            explicit_sync: async_ctx.explicit_sync,
            source_surface: async_ctx.source_surface,
            source_pin: async_ctx.source_pin,
            pinned_slots: async_ctx.pinned_slots,
        };
        for frame_id in due_frame_ids {
            self.submit_single_wgpu_frame_nonblocking(frame_id, &mut pass);
        }
    }
}

pub(crate) use geometry::output_transform_to_wl;

// `ext-image-capture-source-v1` Wayland Global & Resource Dispatch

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

// `ext-image-copy-capture-v1` Wayland Global & Resource Dispatch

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
                            submitted_damage: SessionDamage::None,
                            captured: false,
                            completed: false,
                            pending_capture: false,
                            waiting_on_dst_fence: false,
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
