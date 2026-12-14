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

use std::{
    collections::HashMap,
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
        OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost, resolve_isolated_window_pose,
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
struct ResolvedTargetGeometry {
    output_id: OutputId,
    output_logical_rect: CoreRect,
    target_spec: OutputRenderTargetSpec,
    crop: CaptureCropRect,
    only_window: Option<WindowId>,
}

struct ImageCopySession {
    resource: ExtImageCopyCaptureSessionV1,
    target: CaptureSourceTarget,
    kind: SessionKind,
    current_size: (u32, u32),
    dirty: bool,
    has_delivered_frame: bool,
    live_frame: Option<ImageCopyFrameId>,
    stopped: bool,
    resource_destroyed: bool,
}

impl ImageCopySession {
    const fn is_active(&self) -> bool {
        !self.stopped && !self.resource_destroyed
    }

    const fn tracks_damage(&self) -> bool {
        !self.stopped && (!self.resource_destroyed || self.live_frame.is_some())
    }

    const fn is_cursor(&self) -> bool {
        matches!(self.kind, SessionKind::Cursor)
    }

    const fn paint_cursors(&self) -> bool {
        matches!(
            self.kind,
            SessionKind::Content {
                paint_cursors: true
            }
        )
    }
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

/// Compositor-owned runtime managing `ext-image-capture-source-v1` and
/// `ext-image-copy-capture-v1` sessions, cursor sessions, and damage-paced frame fulfillment.
pub struct ImageCopyCaptureManager {
    next_session_id: u64,
    next_frame_id: u64,
    next_cursor_session_id: u64,
    sessions: HashMap<ImageCopySessionId, ImageCopySession>,
    frames: HashMap<ImageCopyFrameId, ImageCopyFrame>,
    cursor_sessions: HashMap<ImageCopyCursorSessionId, ImageCopyCursorSession>,
    last_cursor_signature: Option<CursorSignature>,
}

impl Default for ImageCopyCaptureManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageCopyCaptureManager {
    /// Creates an empty [`ImageCopyCaptureManager`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_session_id: 1,
            next_frame_id: 1,
            next_cursor_session_id: 1,
            sessions: HashMap::new(),
            frames: HashMap::new(),
            cursor_sessions: HashMap::new(),
            last_cursor_signature: None,
        }
    }

    /// Returns the count of currently active (non-stopped, non-destroyed)
    /// `ext_image_copy_capture_session_v1` sessions.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions.values().filter(|s| s.is_active()).count()
    }

    /// Returns the count of currently active (non-stopped)
    /// `ext_image_copy_capture_cursor_session_v1` sessions.
    #[must_use]
    pub fn active_cursor_session_count(&self) -> usize {
        self.cursor_sessions.values().filter(|c| !c.stopped).count()
    }

    /// Returns `true` if at least one `ext_image_copy_capture_session_v1` session is active.
    #[must_use]
    pub fn has_active_sessions(&self) -> bool {
        self.sessions.values().any(ImageCopySession::is_active)
    }

    /// Returns `true` if any active content `ext_image_copy_capture_session_v1` session targets
    /// `window_id`.
    #[must_use]
    pub fn is_window_captured(&self, window_id: WindowId) -> bool {
        self.is_window_actively_captured(window_id)
    }

    /// Returns `true` if at least one active (non-stopped, non-destroyed) content capture session
    /// targets a toplevel window (`CaptureSourceTarget::Toplevel`).
    #[must_use]
    pub fn has_active_toplevel_captures(&self) -> bool {
        self.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && matches!(session.target, CaptureSourceTarget::Toplevel(_))
        })
    }

    /// Returns `true` if `window_id` is currently targeted by at least one active (non-stopped,
    /// non-destroyed) content `ext_image_copy_capture_session_v1` session.
    ///
    /// Pointer-cursor-only sessions (`SessionKind::Cursor`) are excluded because they do not
    /// capture the toplevel's surface frames.
    #[must_use]
    pub fn is_window_actively_captured(&self, window_id: WindowId) -> bool {
        self.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && session.target == CaptureSourceTarget::Toplevel(window_id)
        })
    }

    /// Returns `true` if any live or detached-with-in-flight-frame session is tracking damage.
    #[must_use]
    pub fn has_damage_tracking_sessions(&self) -> bool {
        self.sessions.values().any(ImageCopySession::tracks_damage)
    }

    /// Returns `true` if any `ext_image_copy_capture_frame_v1` is currently parked/pending
    /// fulfillment (even if its parent session resource was already destroyed).
    #[must_use]
    pub fn has_in_flight_frames(&self) -> bool {
        self.frames
            .values()
            .any(|frame| frame.pending_capture && !frame.completed)
    }

    /// Returns `true` if any pending `ext_image_copy_capture_frame_v1` is ready to be fulfilled
    /// right now (either its target is dirty or it is the first frame on its session).
    #[must_use]
    pub fn has_due_frames(&self) -> bool {
        self.frames.values().any(|frame| {
            if !frame.pending_capture || frame.completed {
                return false;
            }
            self.sessions
                .get(&frame.session_id)
                .is_some_and(|session| session.dirty || !session.has_delivered_frame)
        })
    }

    /// Marks all damage-tracking non-cursor sessions dirty so parked frames capture on the next
    /// render pass.
    pub fn mark_all_content_dirty(&mut self) {
        for session in self.sessions.values_mut() {
            if session.tracks_damage() && !session.is_cursor() {
                session.dirty = true;
            }
        }
    }

    /// Marks all damage-tracking sessions targeting `output_name` dirty.
    pub fn mark_output_dirty(&mut self, output_name: &str) {
        for session in self.sessions.values_mut() {
            if session.tracks_damage()
                && !session.is_cursor()
                && matches!(session.target, CaptureSourceTarget::Output(ref name) if name == output_name)
            {
                session.dirty = true;
            }
        }
    }

    /// Marks all damage-tracking content sessions targeting `CaptureSourceTarget::Output(_)` dirty.
    pub fn mark_all_outputs_dirty(&mut self) {
        for session in self.sessions.values_mut() {
            if session.tracks_damage()
                && !session.is_cursor()
                && matches!(session.target, CaptureSourceTarget::Output(_))
            {
                session.dirty = true;
            }
        }
    }

    /// Marks all damage-tracking sessions targeting `CaptureSourceTarget::Toplevel(window_id)` dirty.
    pub fn mark_window_dirty(&mut self, window_id: WindowId) {
        for session in self.sessions.values_mut() {
            if session.tracks_damage()
                && !session.is_cursor()
                && session.target == CaptureSourceTarget::Toplevel(window_id)
            {
                session.dirty = true;
            }
        }
    }

    /// Marks all damage-tracking cursor sessions (and content sessions with `paint_cursors`) dirty.
    pub fn mark_cursor_dirty(&mut self, cursor_image_changed: bool) {
        for session in self.sessions.values_mut() {
            if !session.tracks_damage() {
                continue;
            }
            if session.paint_cursors() || (cursor_image_changed && session.is_cursor()) {
                session.dirty = true;
            }
        }
    }

    /// Stops every active capture session and cursor session targeting `output_name` (invoked
    /// when an output disconnects or is disabled), emitting `session.stopped()` and failing any
    /// pending frames with [`FailureReason::Stopped`].
    pub fn handle_output_removed(&mut self, output_name: &str) {
        self.stop_sessions_matching(
            |target| matches!(target, CaptureSourceTarget::Output(name) if name == output_name),
        );
    }

    /// Stops every active capture session and cursor session targeting `window_id` (invoked when
    /// a Wayland toplevel or X11 window closes), emitting `session.stopped()` and failing any
    /// pending frames with [`FailureReason::Stopped`].
    pub fn handle_window_removed(&mut self, window_id: WindowId) {
        self.stop_sessions_matching(|target| *target == CaptureSourceTarget::Toplevel(window_id));
    }

    /// Immediately aborts all pending capture frames and emits `leave` on entered cursor sessions
    /// when the session locks so zero pre-lock or lock-screen pixels or pointer positions ever
    /// leak.
    pub fn abort_all_for_session_lock(&mut self) {
        for frame in self.frames.values_mut() {
            if frame.pending_capture && !frame.completed {
                frame.pending_capture = false;
                frame.completed = true;
                frame.attached_buffer = None;
                if frame.resource.is_alive() {
                    frame.resource.failed(FailureReason::Unknown);
                }
            }
        }
        for cursor_session in self.cursor_sessions.values_mut() {
            if cursor_session.entered {
                cursor_session.entered = false;
                cursor_session.last_position = None;
                cursor_session.last_hotspot = None;
                if cursor_session.resource.is_alive() {
                    cursor_session.resource.leave();
                }
            }
        }
    }

    fn allocate_session_id(&mut self) -> ImageCopySessionId {
        let id = ImageCopySessionId(self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1).max(1);
        id
    }

    fn allocate_frame_id(&mut self) -> ImageCopyFrameId {
        let id = ImageCopyFrameId(self.next_frame_id);
        self.next_frame_id = self.next_frame_id.saturating_add(1).max(1);
        id
    }

    fn allocate_cursor_session_id(&mut self) -> ImageCopyCursorSessionId {
        let id = ImageCopyCursorSessionId(self.next_cursor_session_id);
        self.next_cursor_session_id = self.next_cursor_session_id.saturating_add(1).max(1);
        id
    }

    fn stop_session(&mut self, session_id: ImageCopySessionId) {
        let remove_now = {
            let Some(session) = self.sessions.get_mut(&session_id) else {
                return;
            };
            if !session.stopped {
                session.stopped = true;
                if !session.resource_destroyed && session.resource.is_alive() {
                    session.resource.stopped();
                }
            }
            if let Some(frame_id) = session.live_frame
                && let Some(frame) = self.frames.get_mut(&frame_id)
            {
                frame.session_stopped = true;
                if frame.pending_capture && !frame.completed {
                    frame.pending_capture = false;
                    frame.completed = true;
                    frame.attached_buffer = None;
                    if frame.resource.is_alive() {
                        frame.resource.failed(FailureReason::Stopped);
                    }
                }
            }
            session.live_frame.is_none()
        };
        if remove_now {
            self.sessions.remove(&session_id);
        }
    }

    fn stop_sessions_matching<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&CaptureSourceTarget) -> bool,
    {
        let matching_sessions: Vec<ImageCopySessionId> = self
            .sessions
            .iter()
            .filter_map(|(&id, s)| (!s.stopped && predicate(&s.target)).then_some(id))
            .collect();
        for id in matching_sessions {
            self.stop_session(id);
        }

        let matching_cursors: Vec<ImageCopyCursorSessionId> = self
            .cursor_sessions
            .iter()
            .filter_map(|(&id, cs)| predicate(&cs.target).then_some(id))
            .collect();
        for cursor_id in matching_cursors {
            if let Some(mut cursor_session) = self.cursor_sessions.remove(&cursor_id) {
                cursor_session.stopped = true;
                if cursor_session.entered {
                    cursor_session.entered = false;
                    if cursor_session.resource.is_alive() {
                        cursor_session.resource.leave();
                    }
                }
            }
        }
    }

    fn handle_session_destroyed(&mut self, session_id: ImageCopySessionId) {
        let remove_now = if let Some(session) = self.sessions.get_mut(&session_id) {
            session.resource_destroyed = true;
            session.live_frame.is_none()
        } else {
            false
        };
        if remove_now {
            self.sessions.remove(&session_id);
        }
    }

    fn handle_frame_destroyed(&mut self, data: &ImageCopyFrameData) {
        data.release_session_slot();
        if data.id.0 == 0 {
            return;
        }
        if let Some(frame) = self.frames.remove(&data.id) {
            let remove_session = if let Some(session) = self.sessions.get_mut(&frame.session_id) {
                if session.live_frame == Some(data.id) {
                    session.live_frame = None;
                }
                (session.resource_destroyed || session.stopped) && session.live_frame.is_none()
            } else {
                false
            };
            if remove_session {
                self.sessions.remove(&frame.session_id);
            }
        }
    }

    fn handle_cursor_session_destroyed(&mut self, cursor_id: ImageCopyCursorSessionId) {
        self.cursor_sessions.remove(&cursor_id);
    }
}

impl KylverState {
    /// Component 06 portal contract helper: returns `true` when at least one
    /// `ext_image_copy_capture_session_v1` capture session is active.
    ///
    /// Used by KMS Direct Scanout coordination (`OverlayBlockerKind::CaptureInProgress`) and
    /// `kylver-shell` screen-sharing status indicators.
    #[must_use]
    pub fn has_active_image_copy_captures(&self) -> bool {
        self.image_capture.has_active_sessions()
    }

    /// Component 06 portal contract helper: returns the number of currently active
    /// `ext_image_copy_capture_session_v1` sessions.
    #[must_use]
    pub fn image_copy_session_count(&self) -> usize {
        self.image_capture.active_session_count()
    }

    /// Returns `true` when at least one parked `ext_image_copy_capture_frame_v1` is ready for
    /// fulfillment on the next render pass.
    #[must_use]
    pub fn has_due_image_copy_captures(&self) -> bool {
        self.image_capture.has_due_frames()
    }

    /// Returns `true` when a parked `ext_image_copy_capture_frame_v1` targeting `output_id` is
    /// ready for fulfillment right now.
    #[must_use]
    pub fn has_due_image_copy_captures_for_output(&self, output_id: OutputId) -> bool {
        let Some(output_name) = self
            .outputs
            .get(output_id)
            .filter(|out| out.is_independent())
            .map(|out| out.info.name.as_str())
        else {
            return false;
        };
        self.image_capture.frames.values().any(|frame| {
            if !frame.pending_capture || frame.completed {
                return false;
            }
            let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
                return false;
            };
            if !session.dirty && session.has_delivered_frame {
                return false;
            }
            match &session.target {
                CaptureSourceTarget::Output(name) => name == output_name,
                CaptureSourceTarget::Toplevel(win_id) => {
                    self.core.output_for_window(*win_id) == Some(output_id)
                }
                CaptureSourceTarget::Invalid => false,
            }
        })
    }

    /// Synchronizes all active `ext_image_copy_capture_cursor_session_v1` objects with the current
    /// compositor pointer location and cursor image, emitting `enter`, `leave`, `position`, and
    /// `hotspot` events and marking cursor / `paint_cursors` sessions dirty as needed.
    pub fn sync_image_copy_cursors(&mut self) {
        let current_sig = current_cursor_signature(&self.cursor_status);
        let cursor_image_changed = self
            .image_capture
            .last_cursor_signature
            .as_ref()
            .is_some_and(|prev| *prev != current_sig);
        self.image_capture.last_cursor_signature = Some(current_sig);

        if self.image_capture.cursor_sessions.is_empty()
            && !self
                .image_capture
                .sessions
                .values()
                .any(|s| s.tracks_damage() && (s.is_cursor() || s.paint_cursors()))
        {
            return;
        }

        if self.core.is_locked() {
            self.image_capture.abort_all_for_session_lock();
            return;
        }

        self.image_capture.mark_cursor_dirty(cursor_image_changed);

        let sprite = resolve_current_cursor_sprite(&self.cursor_status);
        let pointer = self.pointer_location;
        let cursor_ids: Vec<ImageCopyCursorSessionId> =
            self.image_capture.cursor_sessions.keys().copied().collect();

        for cursor_id in cursor_ids {
            let Some((target, stopped)) = self
                .image_capture
                .cursor_sessions
                .get(&cursor_id)
                .map(|c| (c.target.clone(), c.stopped))
            else {
                continue;
            };
            if stopped {
                continue;
            }
            let Some(geom) = resolve_target_geometry(self, &target) else {
                self.image_capture.stop_sessions_matching(|t| *t == target);
                continue;
            };

            let inside_state = sprite.as_ref().and_then(|spr| {
                let local_x = pointer.x - f64::from(geom.output_logical_rect.x);
                let local_y = pointer.y - f64::from(geom.output_logical_rect.y);
                let (phys_x, phys_y) = logical_point_to_physical_transformed(
                    local_x,
                    local_y,
                    (
                        f64::from(geom.output_logical_rect.width.max(1.0)),
                        f64::from(geom.output_logical_rect.height.max(1.0)),
                    ),
                    geom.target_spec.physical_size,
                    geom.target_spec.transform,
                );
                let px = (phys_x - f64::from(geom.crop.x)).round() as i32;
                let py = (phys_y - f64::from(geom.crop.y)).round() as i32;
                let cur_w = i32::try_from(spr.width).unwrap_or(1);
                let cur_h = i32::try_from(spr.height).unwrap_or(1);
                let target_w = i32::try_from(geom.crop.width).unwrap_or(1);
                let target_h = i32::try_from(geom.crop.height).unwrap_or(1);
                let left = px.saturating_sub(spr.hotspot_x);
                let top = py.saturating_sub(spr.hotspot_y);
                let right = left.saturating_add(cur_w);
                let bottom = top.saturating_add(cur_h);
                let intersects = left < target_w && right > 0 && top < target_h && bottom > 0;
                intersects.then_some(((px, py), (spr.hotspot_x, spr.hotspot_y)))
            });

            if let Some(cursor_session) = self.image_capture.cursor_sessions.get_mut(&cursor_id) {
                if !cursor_session.resource.is_alive() {
                    continue;
                }
                match inside_state {
                    Some((pos, hotspot)) => {
                        if !cursor_session.entered {
                            cursor_session.entered = true;
                            cursor_session.resource.enter();
                            cursor_session.resource.position(pos.0, pos.1);
                            cursor_session.resource.hotspot(hotspot.0, hotspot.1);
                            cursor_session.last_position = Some(pos);
                            cursor_session.last_hotspot = Some(hotspot);
                        } else {
                            if cursor_session.last_position != Some(pos) {
                                cursor_session.resource.position(pos.0, pos.1);
                                cursor_session.last_position = Some(pos);
                            }
                            if cursor_session.last_hotspot != Some(hotspot) {
                                cursor_session.resource.hotspot(hotspot.0, hotspot.1);
                                cursor_session.last_hotspot = Some(hotspot);
                            }
                        }
                    }
                    None => {
                        if cursor_session.entered {
                            cursor_session.entered = false;
                            cursor_session.last_position = None;
                            cursor_session.last_hotspot = None;
                            cursor_session.resource.leave();
                        }
                    }
                }
            }
        }

        if self.image_capture.has_due_frames() {
            self.needs_redraw = true;
        }
    }

    /// Re-evaluates live dimensions for all active `ext_image_copy_capture_session_v1` sessions,
    /// stopping sessions whose target disappeared, emitting updated `buffer_size` + constraint
    /// batches + `done` when a target resized, and failing any incompatible parked frame with
    /// [`FailureReason::BufferConstraints`].
    pub fn sync_image_copy_constraints(&mut self) {
        if self.image_capture.sessions.is_empty() {
            return;
        }
        let session_ids: Vec<ImageCopySessionId> =
            self.image_capture.sessions.keys().copied().collect();
        for session_id in session_ids {
            self.sync_single_session_constraints(session_id);
        }
    }

    fn sync_single_session_constraints(&mut self, session_id: ImageCopySessionId) {
        let Some((target, is_cursor, current_size, stopped, resource_destroyed, resource)) =
            self.image_capture.sessions.get(&session_id).map(|s| {
                (
                    s.target.clone(),
                    s.is_cursor(),
                    s.current_size,
                    s.stopped,
                    s.resource_destroyed,
                    s.resource.clone(),
                )
            })
        else {
            return;
        };
        if stopped {
            return;
        }

        let live_size = if is_cursor {
            if resolve_target_geometry(self, &target).is_none() {
                None
            } else {
                let spr = resolve_current_cursor_sprite(&self.cursor_status)
                    .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
                Some((spr.width.max(1), spr.height.max(1)))
            }
        } else {
            resolve_target_geometry(self, &target).map(|g| (g.crop.width, g.crop.height))
        };

        let Some(new_size) = live_size else {
            self.image_capture.stop_session(session_id);
            return;
        };

        if new_size != current_size {
            if let Some(session) = self.image_capture.sessions.get_mut(&session_id) {
                session.current_size = new_size;
                session.dirty = true;
            }
            if !resource_destroyed && resource.is_alive() {
                emit_session_constraints(self, &resource, new_size, !is_cursor);
            }
            let mismatch_frame_id = self
                .image_capture
                .sessions
                .get(&session_id)
                .and_then(|s| s.live_frame)
                .filter(|frame_id| {
                    self.image_capture
                        .frames
                        .get(frame_id)
                        .is_some_and(|frame| {
                            frame.pending_capture
                                && !frame.completed
                                && !frame.attached_buffer.as_ref().is_some_and(|buf| {
                                    validate_frame_buffer(self, buf, new_size, !is_cursor).is_ok()
                                })
                        })
                });
            if let Some(frame_id) = mismatch_frame_id
                && let Some(frame) = self.image_capture.frames.get_mut(&frame_id)
            {
                frame.pending_capture = false;
                frame.completed = true;
                frame.attached_buffer = None;
                if frame.resource.is_alive() {
                    frame.resource.failed(FailureReason::BufferConstraints);
                }
            }
        }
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
        for frame_id in due_frame_ids {
            self.fulfill_single_wgpu_frame(
                frame_id,
                scene,
                panel_host,
                rendered_output_id,
                rendered_output,
                include_software_cursor,
            );
        }
    }

    /// Executes due `ext-image-copy-capture-v1` frames deterministically in `--backend headless`
    /// without a Vulkan/GPU context.
    pub fn process_headless_image_copy_captures(&mut self) {
        if self.core.is_locked() {
            self.image_capture.abort_all_for_session_lock();
            return;
        }
        self.sync_image_copy_cursors();
        if self.image_capture.frames.is_empty() {
            return;
        }
        self.sync_image_copy_constraints();

        let due_frame_ids = self.collect_due_frame_ids(None, true);
        for frame_id in due_frame_ids {
            self.fulfill_single_headless_frame(frame_id);
        }
    }

    fn collect_due_frame_ids(
        &self,
        rendered_output_id: Option<OutputId>,
        process_primary_work: bool,
    ) -> Vec<ImageCopyFrameId> {
        let mut due = Vec::new();
        for (&frame_id, frame) in &self.image_capture.frames {
            if !frame.pending_capture || frame.completed {
                continue;
            }
            let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
                due.push(frame_id);
                continue;
            };
            if session.stopped {
                due.push(frame_id);
                continue;
            }
            if !session.dirty && session.has_delivered_frame {
                continue;
            }
            if !process_primary_work {
                if session.is_cursor() {
                    continue;
                }
                let matches_output = resolve_target_geometry(self, &session.target)
                    .is_some_and(|g| rendered_output_id == Some(g.output_id));
                if !matches_output {
                    continue;
                }
            }
            due.push(frame_id);
        }
        due
    }

    fn fulfill_single_wgpu_frame(
        &mut self,
        frame_id: ImageCopyFrameId,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
    ) {
        let Some((frame_res, session_id, buffer)) =
            self.take_pending_frame_for_fulfillment(frame_id)
        else {
            return;
        };
        if !frame_res.is_alive() {
            return;
        }

        let Some((target, kind, current_size, stopped)) = self
            .image_capture
            .sessions
            .get(&session_id)
            .map(|s| (s.target.clone(), s.kind, s.current_size, s.stopped))
        else {
            frame_res.failed(FailureReason::Stopped);
            return;
        };
        if stopped {
            frame_res.failed(FailureReason::Stopped);
            return;
        }

        let Some(geom) = resolve_target_geometry(self, &target) else {
            self.image_capture.stop_session(session_id);
            frame_res.failed(FailureReason::Stopped);
            return;
        };

        match kind {
            SessionKind::Cursor => {
                let sprite = resolve_current_cursor_sprite(&self.cursor_status)
                    .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
                let live_size = (sprite.width.max(1), sprite.height.max(1));
                if live_size != current_size {
                    self.sync_single_session_constraints(session_id);
                    frame_res.failed(FailureReason::BufferConstraints);
                    return;
                }
                if validate_frame_buffer(self, &buffer, live_size, false).is_err() {
                    frame_res.failed(FailureReason::BufferConstraints);
                    return;
                }
                match write_rgba_to_shm_argb8888(
                    &buffer,
                    &sprite.rgba8_premul,
                    live_size.0,
                    live_size.1,
                ) {
                    Ok(()) => {
                        let ts = presentation_timestamp_for_output(self, geom.output_id);
                        emit_frame_ready(
                            &frame_res,
                            wl_output::Transform::Normal,
                            live_size.0,
                            live_size.1,
                            ts,
                        );
                        mark_session_delivered(&mut self.image_capture, session_id);
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to copy cursor sprite into ext-image-copy-capture wl_shm buffer");
                        frame_res.failed(FailureReason::BufferConstraints);
                    }
                }
            }
            SessionKind::Content { paint_cursors } => {
                let live_size = (geom.crop.width, geom.crop.height);
                if live_size != current_size {
                    self.sync_single_session_constraints(session_id);
                    frame_res.failed(FailureReason::BufferConstraints);
                    return;
                }
                if validate_frame_buffer(self, &buffer, live_size, true).is_err() {
                    frame_res.failed(FailureReason::BufferConstraints);
                    return;
                }

                let opts = StageBRenderOptions {
                    include_cursor: paint_cursors,
                    exclude_capture_ui: true,
                    only_window: geom.only_window,
                    target_source_key: None,
                };
                let wl_transform = output_transform_to_wl(geom.target_spec.transform);
                let ts = presentation_timestamp_for_output(self, geom.output_id);

                match get_dmabuf(&buffer) {
                    Ok(dmabuf) => {
                        let dmabuf_res = blit_dmabuf_for_image_copy(
                            self,
                            scene,
                            panel_host,
                            rendered_output,
                            rendered_output_id,
                            geom.target_spec,
                            geom.crop,
                            opts,
                            include_software_cursor,
                            dmabuf,
                        );
                        match dmabuf_res {
                            Ok(()) => {
                                emit_frame_ready(
                                    &frame_res,
                                    wl_transform,
                                    live_size.0,
                                    live_size.1,
                                    ts,
                                );
                                mark_session_delivered(&mut self.image_capture, session_id);
                            }
                            Err(reason) => {
                                frame_res.failed(reason);
                            }
                        }
                    }
                    Err(_) => match scene.capture_region_sync_for_output(
                        self,
                        panel_host,
                        rendered_output,
                        rendered_output_id,
                        geom.target_spec,
                        geom.crop,
                        opts,
                        include_software_cursor,
                    ) {
                        Ok(result) => {
                            match write_rgba_to_shm_argb8888(
                                &buffer,
                                &result.rgba,
                                result.width,
                                result.height,
                            ) {
                                Ok(()) => {
                                    emit_frame_ready(
                                        &frame_res,
                                        wl_transform,
                                        result.width,
                                        result.height,
                                        ts,
                                    );
                                    mark_session_delivered(&mut self.image_capture, session_id);
                                }
                                Err(err) => {
                                    warn!(error = %err, "failed to write ext-image-copy-capture wl_shm buffer");
                                    frame_res.failed(FailureReason::BufferConstraints);
                                }
                            }
                        }
                        Err(err) => {
                            warn!(error = %err, "ext-image-copy-capture wgpu capture failed");
                            frame_res.failed(FailureReason::Unknown);
                        }
                    },
                }
            }
        }
    }

    fn fulfill_single_headless_frame(&mut self, frame_id: ImageCopyFrameId) {
        let Some((frame_res, session_id, buffer)) =
            self.take_pending_frame_for_fulfillment(frame_id)
        else {
            return;
        };
        if !frame_res.is_alive() {
            return;
        }

        let Some((target, kind, current_size, stopped)) = self
            .image_capture
            .sessions
            .get(&session_id)
            .map(|s| (s.target.clone(), s.kind, s.current_size, s.stopped))
        else {
            frame_res.failed(FailureReason::Stopped);
            return;
        };
        if stopped {
            frame_res.failed(FailureReason::Stopped);
            return;
        }

        let Some(geom) = resolve_target_geometry(self, &target) else {
            self.image_capture.stop_session(session_id);
            frame_res.failed(FailureReason::Stopped);
            return;
        };

        if get_dmabuf(&buffer).is_ok() {
            frame_res.failed(FailureReason::BufferConstraints);
            return;
        }

        let (live_size, rgba, wl_transform) = match kind {
            SessionKind::Cursor => {
                let spr = resolve_current_cursor_sprite(&self.cursor_status)
                    .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
                (
                    (spr.width.max(1), spr.height.max(1)),
                    spr.rgba8_premul,
                    wl_output::Transform::Normal,
                )
            }
            SessionKind::Content { .. } => {
                let sz = (geom.crop.width, geom.crop.height);
                (
                    sz,
                    synthetic_rgba_frame(sz.0, sz.1),
                    output_transform_to_wl(geom.target_spec.transform),
                )
            }
        };

        if live_size != current_size {
            self.sync_single_session_constraints(session_id);
            frame_res.failed(FailureReason::BufferConstraints);
            return;
        }
        if validate_frame_buffer(self, &buffer, live_size, false).is_err() {
            frame_res.failed(FailureReason::BufferConstraints);
            return;
        }

        match write_rgba_to_shm_argb8888(&buffer, &rgba, live_size.0, live_size.1) {
            Ok(()) => {
                let ts = presentation_timestamp_for_output(self, geom.output_id);
                emit_frame_ready(&frame_res, wl_transform, live_size.0, live_size.1, ts);
                mark_session_delivered(&mut self.image_capture, session_id);
            }
            Err(err) => {
                warn!(error = %err, "failed to write headless ext-image-copy-capture wl_shm buffer");
                frame_res.failed(FailureReason::BufferConstraints);
            }
        }
    }

    fn take_pending_frame_for_fulfillment(
        &mut self,
        frame_id: ImageCopyFrameId,
    ) -> Option<(ExtImageCopyCaptureFrameV1, ImageCopySessionId, WlBuffer)> {
        let frame = self.image_capture.frames.get_mut(&frame_id)?;
        if !frame.pending_capture || frame.completed {
            return None;
        }
        frame.pending_capture = false;
        frame.completed = true;
        let buffer = frame.attached_buffer.take()?;
        Some((frame.resource.clone(), frame.session_id, buffer))
    }
}

fn mark_session_delivered(mgr: &mut ImageCopyCaptureManager, session_id: ImageCopySessionId) {
    if let Some(session) = mgr.sessions.get_mut(&session_id) {
        session.dirty = false;
        session.has_delivered_frame = true;
    }
}

/// Maps a Kylver [`OutputTransform`] onto the corresponding Wayland [`wl_output::Transform`].
#[must_use]
pub(crate) const fn output_transform_to_wl(transform: OutputTransform) -> wl_output::Transform {
    match transform {
        OutputTransform::Normal => wl_output::Transform::Normal,
        OutputTransform::Rotate90 => wl_output::Transform::_90,
        OutputTransform::Rotate180 => wl_output::Transform::_180,
        OutputTransform::Rotate270 => wl_output::Transform::_270,
        OutputTransform::Flipped => wl_output::Transform::Flipped,
        OutputTransform::Flipped90 => wl_output::Transform::Flipped90,
        OutputTransform::Flipped180 => wl_output::Transform::Flipped180,
        OutputTransform::Flipped270 => wl_output::Transform::Flipped270,
    }
}

/// Maps an output-local logical point `(local_x, local_y)` into transformed physical framebuffer
/// coordinates matching [`kylver_gpu::logical_rect_to_physical_transformed`].
#[must_use]
fn logical_point_to_physical_transformed(
    local_x: f64,
    local_y: f64,
    logical_size: (f64, f64),
    phys_size: (u32, u32),
    transform: OutputTransform,
) -> (f64, f64) {
    let lw = logical_size.0.max(1.0);
    let lh = logical_size.1.max(1.0);
    let pw = f64::from(phys_size.0.max(1));
    let ph = f64::from(phys_size.1.max(1));
    let sx = local_x / lw;
    let sy = local_y / lh;
    match transform {
        OutputTransform::Normal => (sx * pw, sy * ph),
        OutputTransform::Rotate90 => (sy * pw, (1.0 - sx) * ph),
        OutputTransform::Rotate180 => ((1.0 - sx) * pw, (1.0 - sy) * ph),
        OutputTransform::Rotate270 => ((1.0 - sy) * pw, sx * ph),
        OutputTransform::Flipped => ((1.0 - sx) * pw, sy * ph),
        OutputTransform::Flipped90 => (sy * pw, sx * ph),
        OutputTransform::Flipped180 => (sx * pw, (1.0 - sy) * ph),
        OutputTransform::Flipped270 => ((1.0 - sy) * pw, (1.0 - sx) * ph),
    }
}

fn current_cursor_signature(status: &CursorImageStatus) -> CursorSignature {
    match status {
        CursorImageStatus::Hidden => CursorSignature::Hidden,
        CursorImageStatus::Named(icon) => CursorSignature::Named(*icon),
        CursorImageStatus::Surface(surf) => {
            let hotspot = compositor::with_states(surf, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|data| {
                        let guard = data
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (guard.hotspot.x, guard.hotspot.y)
                    })
                    .unwrap_or((0, 0))
            });
            CursorSignature::Surface {
                object_id: surf.id().protocol_id(),
                hotspot,
            }
        }
    }
}

fn resolve_current_cursor_sprite(status: &CursorImageStatus) -> Option<CursorSprite> {
    match status {
        CursorImageStatus::Hidden => None,
        CursorImageStatus::Named(icon) => Some(fallback_cursor_sprite(*icon)),
        CursorImageStatus::Surface(surf) => {
            let mut sprite = fallback_cursor_sprite(CursorIcon::Default);
            let hotspot = compositor::with_states(surf, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|data| {
                        let guard = data
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (guard.hotspot.x, guard.hotspot.y)
                    })
                    .unwrap_or((sprite.hotspot_x, sprite.hotspot_y))
            });
            sprite.hotspot_x = hotspot.0;
            sprite.hotspot_y = hotspot.1;
            Some(sprite)
        }
    }
}

fn resolve_target_geometry(
    state: &KylverState,
    target: &CaptureSourceTarget,
) -> Option<ResolvedTargetGeometry> {
    match target {
        CaptureSourceTarget::Invalid => None,
        CaptureSourceTarget::Output(name) => {
            let managed = state
                .outputs
                .output_by_name(name)
                .filter(|out| out.is_independent())?;
            let target_spec = output_render_target_spec(managed);
            let (phys_w, phys_h) = target_spec.physical_size;
            Some(ResolvedTargetGeometry {
                output_id: managed.id,
                output_logical_rect: managed.logical_rect,
                target_spec,
                crop: CaptureCropRect::new(0, 0, phys_w, phys_h),
                only_window: None,
            })
        }
        CaptureSourceTarget::Toplevel(win_id) => {
            let output_id = state
                .core
                .output_for_window(*win_id)
                .or_else(|| state.primary_output().map(|o| o.id))?;
            let managed = state
                .outputs
                .get(output_id)
                .filter(|out| out.is_independent())
                .or_else(|| state.primary_output())?;
            let pose = resolve_isolated_window_pose(state, *win_id, managed.id)?;
            let target_spec = output_render_target_spec(managed);
            let (phys_w, phys_h) = target_spec.physical_size;
            let rect = pose.rect;

            let local_x = rect.x - managed.logical_rect.x;
            let local_y = rect.y - managed.logical_rect.y;
            let logical_size = managed.logical_size();
            let log_w = logical_size.width.max(1) as f32;
            let log_h = logical_size.height.max(1) as f32;

            let clamped_x0 = local_x.clamp(0.0, (log_w - 1.0).max(0.0));
            let clamped_y0 = local_y.clamp(0.0, (log_h - 1.0).max(0.0));
            let clamped_x1 = (local_x + rect.width).clamp(clamped_x0 + 1.0, log_w);
            let clamped_y1 = (local_y + rect.height).clamp(clamped_y0 + 1.0, log_h);
            let local_rect = CoreRect::new(
                clamped_x0,
                clamped_y0,
                (clamped_x1 - clamped_x0).max(1.0),
                (clamped_y1 - clamped_y0).max(1.0),
            );

            let crop = if target_spec.transform == OutputTransform::Normal
                && phys_w == u32::try_from(logical_size.width.max(1)).unwrap_or(1)
                && phys_h == u32::try_from(logical_size.height.max(1)).unwrap_or(1)
            {
                let px0 = (local_rect.x.round() as i64).clamp(0, i64::from(phys_w) - 1);
                let py0 = (local_rect.y.round() as i64).clamp(0, i64::from(phys_h) - 1);
                let px1 = ((local_rect.x + local_rect.width).round() as i64)
                    .clamp(px0 + 1, i64::from(phys_w));
                let py1 = ((local_rect.y + local_rect.height).round() as i64)
                    .clamp(py0 + 1, i64::from(phys_h));
                CaptureCropRect::new(
                    u32::try_from(px0).unwrap_or(0),
                    u32::try_from(py0).unwrap_or(0),
                    u32::try_from(px1 - px0).unwrap_or(1),
                    u32::try_from(py1 - py0).unwrap_or(1),
                )
            } else {
                let phys_rect = logical_rect_to_physical_transformed(
                    local_rect,
                    [log_w, log_h],
                    (phys_w, phys_h),
                    target_spec.scale,
                    target_spec.transform,
                );
                const EPS: f32 = 1e-3;
                let px0 = ((phys_rect.x + EPS).floor() as i64).clamp(0, i64::from(phys_w) - 1);
                let py0 = ((phys_rect.y + EPS).floor() as i64).clamp(0, i64::from(phys_h) - 1);
                let px1 = ((phys_rect.x + phys_rect.width - EPS).ceil() as i64)
                    .clamp(px0 + 1, i64::from(phys_w));
                let py1 = ((phys_rect.y + phys_rect.height - EPS).ceil() as i64)
                    .clamp(py0 + 1, i64::from(phys_h));
                CaptureCropRect::new(
                    u32::try_from(px0).unwrap_or(0),
                    u32::try_from(py0).unwrap_or(0),
                    u32::try_from(px1 - px0).unwrap_or(1),
                    u32::try_from(py1 - py0).unwrap_or(1),
                )
            };

            Some(ResolvedTargetGeometry {
                output_id: managed.id,
                output_logical_rect: managed.logical_rect,
                target_spec,
                crop,
                only_window: Some(*win_id),
            })
        }
    }
}

fn emit_session_constraints(
    state: &KylverState,
    session: &ExtImageCopyCaptureSessionV1,
    size: (u32, u32),
    advertise_dmabuf: bool,
) {
    session.buffer_size(size.0.max(1), size.1.max(1));
    for fmt in SUPPORTED_SHM_FORMATS {
        session.shm_format(fmt);
    }
    if advertise_dmabuf
        && !state.capture_dmabuf_formats().is_empty()
        && let Some(dev_t) = state.capture_dmabuf_dev_t()
    {
        session.dmabuf_device(dev_t.to_ne_bytes().to_vec());
        for fmt in state.capture_dmabuf_formats() {
            let mut modifiers_bytes =
                Vec::with_capacity(fmt.modifiers.len() * std::mem::size_of::<u64>());
            for &modifier in &fmt.modifiers {
                modifiers_bytes.extend_from_slice(&modifier.to_ne_bytes());
            }
            session.dmabuf_format(fmt.fourcc, modifiers_bytes);
        }
    }
    session.done();
}

fn validate_frame_buffer(
    state: &KylverState,
    buffer: &WlBuffer,
    expected_size: (u32, u32),
    allow_dmabuf: bool,
) -> Result<(), &'static str> {
    if !buffer.is_alive() {
        return Err("attached wl_buffer is no longer alive");
    }

    if let Ok(dmabuf) = get_dmabuf(buffer) {
        if !allow_dmabuf {
            return Err("DMA-BUF buffers are not advertised for this capture session");
        }
        return validate_dmabuf_constraints(state, dmabuf, expected_size);
    }

    validate_shm_constraints(buffer, expected_size)
}

fn validate_shm_constraints(
    buffer: &WlBuffer,
    expected_size: (u32, u32),
) -> Result<(), &'static str> {
    let expected_w = i32::try_from(expected_size.0).map_err(|_| "expected width overflow")?;
    let expected_h = i32::try_from(expected_size.1).map_err(|_| "expected height overflow")?;
    let row_bytes = (expected_size.0 as usize)
        .checked_mul(4)
        .ok_or("shm row bytes overflow")?;

    let check = with_buffer_contents(buffer, |_, pool_len, data| {
        if !SUPPORTED_SHM_FORMATS.contains(&data.format) {
            return Err("unsupported wl_shm format");
        }
        if data.width != expected_w || data.height != expected_h {
            return Err("wl_shm buffer dimensions mismatch");
        }
        let offset = usize::try_from(data.offset).map_err(|_| "negative wl_shm offset")?;
        let stride = usize::try_from(data.stride).map_err(|_| "negative wl_shm stride")?;
        if stride < row_bytes {
            return Err("wl_shm stride smaller than row bytes");
        }
        let required = offset
            .checked_add(
                stride
                    .checked_mul(expected_size.1 as usize)
                    .ok_or("wl_shm size overflow")?,
            )
            .ok_or("wl_shm end offset overflow")?;
        if required > pool_len {
            return Err("wl_shm pool smaller than declared buffer geometry");
        }
        Ok(())
    });

    match check {
        Ok(res) => res,
        Err(_) => Err("buffer is neither a valid wl_shm buffer nor a supported DMA-BUF"),
    }
}

fn validate_dmabuf_constraints(
    state: &KylverState,
    dmabuf: &Dmabuf,
    expected_size: (u32, u32),
) -> Result<(), &'static str> {
    if state.capture_dmabuf_formats().is_empty() || state.capture_dmabuf_dev_t().is_none() {
        return Err("DMA-BUF capture is not available");
    }
    if !screencopy_dmabuf_flags_supported(dmabuf) {
        return Err("unsupported Y_INVERT DMA-BUF flag");
    }
    let buf_w = u32::try_from(dmabuf.size().w).map_err(|_| "negative DMA-BUF width")?;
    let buf_h = u32::try_from(dmabuf.size().h).map_err(|_| "negative DMA-BUF height")?;
    if (buf_w, buf_h) != expected_size {
        return Err("DMA-BUF dimensions mismatch");
    }
    let num_planes = dmabuf.num_planes();
    if num_planes == 0 || num_planes > MAX_DMABUF_PLANES {
        return Err("unsupported DMA-BUF plane count");
    }
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let supported = state.capture_dmabuf_formats().iter().any(|entry| {
        entry.fourcc == fourcc
            && (entry.modifiers.is_empty() || entry.modifiers.contains(&modifier))
    });
    if !supported {
        return Err("unsupported DMA-BUF fourcc or modifier");
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "zero-copy DMA-BUF image-copy-capture blit threads state, scene, panel host, optional rendered output, target spec, crop, render options, cursor flag, and validated Dmabuf"
)]
fn blit_dmabuf_for_image_copy(
    state: &mut KylverState,
    scene: &mut StageBSceneHost,
    panel_host: &mut MemfdPanelHost,
    rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    rendered_output_id: Option<OutputId>,
    target_spec: OutputRenderTargetSpec,
    crop: CaptureCropRect,
    opts: StageBRenderOptions,
    include_software_cursor: bool,
    dmabuf: &Dmabuf,
) -> Result<(), FailureReason> {
    if validate_dmabuf_constraints(state, dmabuf, (crop.width, crop.height)).is_err() {
        return Err(FailureReason::BufferConstraints);
    }

    let num_planes = dmabuf.num_planes();
    let mut planes = Vec::with_capacity(num_planes);
    for ((fd, offset), stride) in dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()) {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }
    if planes.len() != num_planes {
        return Err(FailureReason::BufferConstraints);
    }

    let fmt = dmabuf.format();
    let dst_desc = ScanoutDmabufDesc {
        width: crop.width,
        height: crop.height,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes: &planes,
    };

    scene
        .capture_dmabuf_for_output(
            state,
            panel_host,
            rendered_output,
            rendered_output_id,
            target_spec,
            crop,
            opts,
            include_software_cursor,
            &dst_desc,
        )
        .map(|_report| ())
        .map_err(|err| {
            warn!(error = %err, "ext-image-copy-capture zero-copy DMA-BUF blit failed");
            FailureReason::Unknown
        })
}

fn presentation_timestamp_for_output(state: &KylverState, output_id: OutputId) -> Duration {
    // `ext_image_copy_capture_frame_v1::presentation_time` is strictly defined in system monotonic
    // time (`CLOCK_MONOTONIC`). Reuse the recorded hardware VBlank sample whenever the active
    // presentation clock is monotonic, falling back to `CLOCK_MONOTONIC` otherwise.
    if state.presentation_clock_id() == CLOCK_MONOTONIC_ID
        && let Some(sample) = state.last_output_vblank(output_id)
    {
        return sample.timestamp;
    }
    current_clock_duration(CLOCK_MONOTONIC_ID)
}

fn emit_frame_ready(
    resource: &ExtImageCopyCaptureFrameV1,
    transform: wl_output::Transform,
    width: u32,
    height: u32,
    timestamp: Duration,
) {
    let w_i32 = i32::try_from(width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(height).unwrap_or(i32::MAX);
    let secs = timestamp.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xffff_ffff) as u32;
    let tv_nsec = timestamp.subsec_nanos();

    resource.transform(transform);
    resource.damage(0, 0, w_i32, h_i32);
    resource.presentation_time(tv_sec_hi, tv_sec_lo, tv_nsec);
    resource.ready();
}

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

                let target = source
                    .data::<ImageCaptureSourceData>()
                    .map_or(CaptureSourceTarget::Invalid, |d| d.target.clone());

                if state.image_capture.active_session_count() >= MAX_IMAGE_COPY_SESSIONS {
                    warn!(
                        limit = MAX_IMAGE_COPY_SESSIONS,
                        "rejecting ext_image_copy_capture_session_v1: max concurrent sessions reached"
                    );
                    session_res.stopped();
                    return;
                }

                let Some(geom) = resolve_target_geometry(state, &target) else {
                    debug!(
                        ?target,
                        "stopping ext_image_copy_capture_session_v1 immediately: dead/invalid source"
                    );
                    session_res.stopped();
                    return;
                };

                let size = (geom.crop.width, geom.crop.height);
                emit_session_constraints(state, &session_res, size, true);

                let is_toplevel = matches!(target, CaptureSourceTarget::Toplevel(_));
                state.image_capture.sessions.insert(
                    session_id,
                    ImageCopySession {
                        resource: session_res,
                        target,
                        kind: SessionKind::Content { paint_cursors },
                        current_size: size,
                        dirty: true,
                        has_delivered_frame: false,
                        live_frame: None,
                        stopped: false,
                        resource_destroyed: false,
                    },
                );
                if is_toplevel {
                    state.reevaluate_stashed_windows();
                    state.sync_x11_hidden_states();
                }
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source,
                pointer: _,
            } => {
                let cursor_id = state.image_capture.allocate_cursor_session_id();
                let cursor_res =
                    data_init.init(session, ImageCopyCursorSessionData::new(cursor_id));

                if state.image_capture.active_cursor_session_count() >= MAX_IMAGE_COPY_SESSIONS {
                    warn!(
                        limit = MAX_IMAGE_COPY_SESSIONS,
                        "rejecting ext_image_copy_capture_cursor_session_v1: max concurrent sessions reached"
                    );
                    return;
                }

                let target = source
                    .data::<ImageCaptureSourceData>()
                    .map_or(CaptureSourceTarget::Invalid, |d| d.target.clone());
                if resolve_target_geometry(state, &target).is_none() {
                    return;
                }

                state.image_capture.cursor_sessions.insert(
                    cursor_id,
                    ImageCopyCursorSession {
                        resource: cursor_res,
                        target,
                        inner_session_id: None,
                        entered: false,
                        last_position: None,
                        last_hotspot: None,
                        stopped: false,
                    },
                );

                state.sync_image_copy_cursors();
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

                if cursor_data
                    .capture_session_created
                    .swap(true, Ordering::AcqRel)
                {
                    resource.post_error(
                        ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession,
                        "get_capture_session has already been called on this cursor session",
                    );
                    return;
                }

                let Some((target, cursor_stopped)) = state
                    .image_capture
                    .cursor_sessions
                    .get(&cursor_data.id)
                    .map(|cs| (cs.target.clone(), cs.stopped))
                else {
                    session_res.stopped();
                    return;
                };

                if cursor_stopped
                    || resolve_target_geometry(state, &target).is_none()
                    || state.image_capture.active_session_count() >= MAX_IMAGE_COPY_SESSIONS
                {
                    if let Some(mut cs) =
                        state.image_capture.cursor_sessions.remove(&cursor_data.id)
                    {
                        cs.stopped = true;
                        if cs.entered && cs.resource.is_alive() {
                            cs.resource.leave();
                        }
                    }
                    session_res.stopped();
                    return;
                }

                let sprite = resolve_current_cursor_sprite(&state.cursor_status)
                    .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
                let size = (sprite.width.max(1), sprite.height.max(1));
                emit_session_constraints(state, &session_res, size, false);

                if let Some(cs) = state.image_capture.cursor_sessions.get_mut(&cursor_data.id) {
                    cs.inner_session_id = Some(session_id);
                }
                state.image_capture.sessions.insert(
                    session_id,
                    ImageCopySession {
                        resource: session_res,
                        target,
                        kind: SessionKind::Cursor,
                        current_size: size,
                        dirty: true,
                        has_delivered_frame: false,
                        live_frame: None,
                        stopped: false,
                        resource_destroyed: false,
                    },
                );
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
                if session_data.live_frame.swap(true, Ordering::AcqRel) {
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
                state
                    .image_capture
                    .handle_session_destroyed(session_data.id);
                state.reevaluate_stashed_windows();
                state.sync_x11_hidden_states();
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
        state
            .image_capture
            .handle_session_destroyed(session_data.id);
        state.reevaluate_stashed_windows();
        state.sync_x11_hidden_states();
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
        // Handle frames belonging to immediately-stopped or evicted sessions without touching
        // `state.image_capture.frames`.
        if frame_data.id.0 == 0 {
            match request {
                ext_image_copy_capture_frame_v1::Request::AttachBuffer { .. } => {
                    if frame_data.stopped_captured.load(Ordering::Acquire) {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "attach_buffer sent after capture",
                        );
                        return;
                    }
                    frame_data.stopped_has_buffer.store(true, Ordering::Release);
                }
                ext_image_copy_capture_frame_v1::Request::DamageBuffer {
                    x,
                    y,
                    width,
                    height,
                } => {
                    if frame_data.stopped_captured.load(Ordering::Acquire) {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "damage_buffer sent after capture",
                        );
                        return;
                    }
                    if !is_valid_buffer_damage(x, y, width, height) {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                            "damage_buffer requires x >= 0, y >= 0, width > 0, height > 0 without overflow",
                        );
                    }
                }
                ext_image_copy_capture_frame_v1::Request::Capture => {
                    if frame_data.stopped_captured.load(Ordering::Acquire) {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "capture has already been sent on this frame",
                        );
                        return;
                    }
                    if !frame_data.stopped_has_buffer.load(Ordering::Acquire) {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::NoBuffer,
                            "capture sent without attach_buffer",
                        );
                        return;
                    }
                    frame_data.stopped_captured.store(true, Ordering::Release);
                    resource.failed(FailureReason::Stopped);
                }
                ext_image_copy_capture_frame_v1::Request::Destroy => {
                    state.image_capture.handle_frame_destroyed(frame_data);
                }
                _ => {}
            }
            return;
        }

        let frame_id = frame_data.id;
        match request {
            ext_image_copy_capture_frame_v1::Request::AttachBuffer { buffer } => {
                let Some(frame) = state.image_capture.frames.get_mut(&frame_id) else {
                    return;
                };
                if frame.captured {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                        "attach_buffer sent after capture",
                    );
                    return;
                }
                frame.attached_buffer = Some(buffer);
            }
            ext_image_copy_capture_frame_v1::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                let Some(frame) = state.image_capture.frames.get_mut(&frame_id) else {
                    return;
                };
                if frame.captured {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                        "damage_buffer sent after capture",
                    );
                    return;
                }
                if !is_valid_buffer_damage(x, y, width, height) {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                        "damage_buffer requires x >= 0, y >= 0, width > 0, height > 0 without overflow",
                    );
                    return;
                }
                if frame.damage_rects.len() < MAX_FRAME_DAMAGE_RECTS {
                    frame.damage_rects.push([x, y, width, height]);
                }
            }
            ext_image_copy_capture_frame_v1::Request::Capture => {
                let (session_id, session_stopped, buffer) = {
                    let Some(frame) = state.image_capture.frames.get_mut(&frame_id) else {
                        return;
                    };
                    if frame.captured {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "capture has already been sent on this frame",
                        );
                        return;
                    }
                    let Some(buf) = frame.attached_buffer.clone() else {
                        resource.post_error(
                            ext_image_copy_capture_frame_v1::Error::NoBuffer,
                            "capture sent without attach_buffer",
                        );
                        return;
                    };
                    frame.captured = true;
                    (frame.session_id, frame.session_stopped, buf)
                };

                if session_stopped
                    || state
                        .image_capture
                        .sessions
                        .get(&session_id)
                        .is_none_or(|s| s.stopped)
                {
                    if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                        frame.completed = true;
                        frame.attached_buffer = None;
                    }
                    resource.failed(FailureReason::Stopped);
                    return;
                }

                if state.core.is_locked() {
                    debug!(
                        "rejecting ext_image_copy_capture_frame_v1::capture while session is locked"
                    );
                    if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                        frame.completed = true;
                        frame.attached_buffer = None;
                    }
                    resource.failed(FailureReason::Unknown);
                    return;
                }

                // Sync live target liveness & resize constraints before parking the frame so a
                // resized output/window emits fresh `buffer_size` + `done` and fails mismatched
                // buffers with `FailureReason::BufferConstraints` immediately.
                state.sync_single_session_constraints(session_id);

                let Some((current_size, is_cursor, stopped, is_due_now)) =
                    state.image_capture.sessions.get(&session_id).map(|s| {
                        (
                            s.current_size,
                            s.is_cursor(),
                            s.stopped,
                            s.dirty || !s.has_delivered_frame,
                        )
                    })
                else {
                    if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                        frame.completed = true;
                        frame.attached_buffer = None;
                    }
                    resource.failed(FailureReason::Stopped);
                    return;
                };

                if stopped {
                    if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                        frame.completed = true;
                        frame.attached_buffer = None;
                    }
                    resource.failed(FailureReason::Stopped);
                    return;
                }

                if let Err(reason) = validate_frame_buffer(state, &buffer, current_size, !is_cursor)
                {
                    debug!(
                        reason,
                        ?current_size,
                        "failing ext_image_copy_capture_frame_v1: buffer constraints mismatch"
                    );
                    if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                        frame.completed = true;
                        frame.attached_buffer = None;
                    }
                    resource.failed(FailureReason::BufferConstraints);
                    return;
                }

                if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                    frame.pending_capture = true;
                }
                if is_due_now {
                    state.needs_redraw = true;
                }
            }
            ext_image_copy_capture_frame_v1::Request::Destroy => {
                state.image_capture.handle_frame_destroyed(frame_data);
            }
            _ => {}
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

const fn is_valid_buffer_damage(x: i32, y: i32, width: i32, height: i32) -> bool {
    x >= 0
        && y >= 0
        && width > 0
        && height > 0
        && x.checked_add(width).is_some()
        && y.checked_add(height).is_some()
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::{Read, Seek, SeekFrom, Write},
        os::{fd::AsFd, unix::net::UnixStream},
        sync::Arc,
        time::Duration,
    };

    use kylver_core::{Action, Rect, Size};
    use kylver_gpu::{
        CaptureDmabufFormat, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DirectScanoutDecision,
        DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps, OutputTransform,
        VulkanHostContext,
    };
    use kylver_protocol::{
        ipc::OutputSummary,
        shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
        wayland::client::{
            kylver_shell_manager_v1::{self, PanelLayer, PanelRole},
            kylver_shell_panel_v1,
        },
    };
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, col};
    use smithay::{
        input::pointer::CursorIcon,
        reexports::wayland_server::{Display, backend::ClientData},
        wayland::security_context::SecurityContext,
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle, WEnum,
        backend::WaylandError,
        protocol::{
            wl_buffer, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
            wl_shm_pool, wl_surface,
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

    use super::*;
    use crate::state::{ClientState, KylverState};

    #[derive(Debug, Default)]
    struct RawClientData;
    impl ClientData for RawClientData {}

    #[derive(Debug, Default, Clone)]
    struct SessionEvents {
        sizes: Vec<(u32, u32)>,
        shm_formats: Vec<wl_shm::Format>,
        dmabuf_devices: Vec<Vec<u8>>,
        dmabuf_formats: Vec<(u32, Vec<u64>)>,
        done_count: usize,
        stopped: bool,
    }

    #[derive(Debug, Default, Clone)]
    struct FrameEvents {
        transforms: Vec<wl_output::Transform>,
        damages: Vec<(i32, i32, i32, i32)>,
        presentation_times: Vec<(u32, u32, u32)>,
        ready: bool,
        failed: Option<ext_image_copy_capture_frame_v1::FailureReason>,
    }

    #[derive(Debug, Default, Clone)]
    struct CursorEvents {
        enters: usize,
        leaves: usize,
        positions: Vec<(i32, i32)>,
        hotspots: Vec<(i32, i32)>,
    }

    #[derive(Debug, Default)]
    struct ForeignHandleRecord {
        handle: Option<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1>,
        title: String,
        closed: bool,
    }

    struct CaptureTestClient {
        bind_globals: bool,
        globals: Vec<String>,
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        outputs: Vec<wl_output::WlOutput>,
        foreign_list: Option<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1>,
        output_source_mgr:
            Option<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1>,
        toplevel_source_mgr: Option<
            ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        >,
        copy_mgr: Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
        shell_mgr: Option<kylver_shell_manager_v1::KylverShellManagerV1>,
        session_lock_mgr: Option<ext_session_lock_manager_v1::ExtSessionLockManagerV1>,
        foreign_handles: Vec<ForeignHandleRecord>,
        sessions: Vec<SessionEvents>,
        frames: Vec<FrameEvents>,
        cursors: Vec<CursorEvents>,
        last_configure_serial: Option<u32>,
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

    impl CaptureTestClient {
        fn alloc_session_slot(&mut self) -> usize {
            let idx = self.sessions.len();
            self.sessions.push(SessionEvents::default());
            idx
        }

        fn alloc_frame_slot(&mut self) -> usize {
            let idx = self.frames.len();
            self.frames.push(FrameEvents::default());
            idx
        }

        fn alloc_cursor_slot(&mut self) -> usize {
            let idx = self.cursors.len();
            self.cursors.push(CursorEvents::default());
            idx
        }
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for CaptureTestClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                state.globals.push(interface.clone());
                if !state.bind_globals {
                    return;
                }
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_shm" => {
                        state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        let seat: wl_seat::WlSeat = registry.bind(name, version.min(9), qh, ());
                        state.pointer = Some(seat.get_pointer(qh, ()));
                        state.seat = Some(seat);
                    }
                    "wl_output" => {
                        state
                            .outputs
                            .push(registry.bind(name, version.min(4), qh, ()));
                    }
                    "ext_foreign_toplevel_list_v1" => {
                        state.foreign_list = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "ext_output_image_capture_source_manager_v1" => {
                        state.output_source_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                        state.toplevel_source_mgr =
                            Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "ext_image_copy_capture_manager_v1" => {
                        state.copy_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "kylver_shell_manager_v1" => {
                        state.shell_mgr = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                    "ext_session_lock_manager_v1" => {
                        state.session_lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    macro_rules! noop_dispatch {
        ($iface:ty) => {
            impl Dispatch<$iface, ()> for CaptureTestClient {
                fn event(
                    _: &mut Self,
                    _: &$iface,
                    _: <$iface as wayland_client::Proxy>::Event,
                    (): &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }
        };
    }

    noop_dispatch!(wl_compositor::WlCompositor);
    noop_dispatch!(wl_surface::WlSurface);
    noop_dispatch!(wl_shm::WlShm);
    noop_dispatch!(wl_shm_pool::WlShmPool);
    noop_dispatch!(wl_buffer::WlBuffer);
    noop_dispatch!(wl_output::WlOutput);
    noop_dispatch!(wl_seat::WlSeat);
    noop_dispatch!(wl_pointer::WlPointer);
    noop_dispatch!(xdg_toplevel::XdgToplevel);
    noop_dispatch!(
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1
    );
    noop_dispatch!(ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1);
    noop_dispatch!(ext_image_capture_source_v1::ExtImageCaptureSourceV1);
    noop_dispatch!(ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1);
    noop_dispatch!(kylver_shell_manager_v1::KylverShellManagerV1);
    noop_dispatch!(kylver_shell_panel_v1::KylverShellPanelV1);
    noop_dispatch!(ext_session_lock_manager_v1::ExtSessionLockManagerV1);
    noop_dispatch!(ext_session_lock_v1::ExtSessionLockV1);

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CaptureTestClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }

    impl Dispatch<xdg_surface::XdgSurface, ()> for CaptureTestClient {
        fn event(
            state: &mut Self,
            xdg_surface: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
                state.last_configure_serial = Some(serial);
            }
        }
    }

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
                let idx = state.foreign_handles.len();
                state.foreign_handles.push(ForeignHandleRecord {
                    handle: Some(toplevel),
                    title: String::new(),
                    closed: false,
                });
                let _ = idx;
            }
        }

        wayland_client::event_created_child!(CaptureTestClient, ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ())
        ]);
    }

    impl Dispatch<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()>
        for CaptureTestClient
    {
        fn event(
            state: &mut Self,
            proxy: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            event: ext_foreign_toplevel_handle_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let Some(rec) = state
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

    impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, usize>
        for CaptureTestClient
    {
        fn event(
            state: &mut Self,
            _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
            event: ext_image_copy_capture_session_v1::Event,
            &slot: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(rec) = state.sessions.get_mut(slot) else {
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
                    let mods: Vec<u64> = modifiers
                        .as_chunks::<8>()
                        .0
                        .iter()
                        .copied()
                        .map(u64::from_ne_bytes)
                        .collect();
                    rec.dmabuf_formats.push((format, mods));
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

    impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, usize>
        for CaptureTestClient
    {
        fn event(
            state: &mut Self,
            _: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
            event: ext_image_copy_capture_frame_v1::Event,
            &slot: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(rec) = state.frames.get_mut(slot) else {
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

    impl
        Dispatch<
            ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
            usize,
        > for CaptureTestClient
    {
        fn event(
            state: &mut Self,
            _: &ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
            event: ext_image_copy_capture_cursor_session_v1::Event,
            &slot: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(rec) = state.cursors.get_mut(slot) else {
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

    struct ConnectedTestClient {
        conn: Connection,
        queue: wayland_client::EventQueue<CaptureTestClient>,
        state: CaptureTestClient,
        server_client_id: ClientId,
    }

    impl ConnectedTestClient {
        fn connect(
            display: &mut Display<KylverState>,
            comp_state: &mut KylverState,
            client_data: Arc<dyn ClientData + Send + Sync>,
        ) -> Self {
            Self::connect_with_bind(display, comp_state, client_data, true)
        }

        fn connect_registry_only(
            display: &mut Display<KylverState>,
            comp_state: &mut KylverState,
            client_data: Arc<dyn ClientData + Send + Sync>,
        ) -> Self {
            Self::connect_with_bind(display, comp_state, client_data, false)
        }

        fn connect_with_bind(
            display: &mut Display<KylverState>,
            comp_state: &mut KylverState,
            client_data: Arc<dyn ClientData + Send + Sync>,
            bind_globals: bool,
        ) -> Self {
            let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
            let server_client = display
                .handle()
                .insert_client(server_sock, client_data)
                .expect("insert_client");
            let server_client_id = server_client.id();
            let conn = Connection::from_socket(client_sock).expect("Connection::from_socket");
            let mut queue = conn.new_event_queue::<CaptureTestClient>();
            let qh = queue.handle();
            let _registry = conn.display().get_registry(&qh, ());
            let mut state = CaptureTestClient {
                bind_globals,
                ..CaptureTestClient::default()
            };
            pump_client(display, comp_state, &conn, &mut queue, &mut state);
            Self {
                conn,
                queue,
                state,
                server_client_id,
            }
        }

        fn pump(&mut self, display: &mut Display<KylverState>, comp_state: &mut KylverState) {
            pump_client(
                display,
                comp_state,
                &self.conn,
                &mut self.queue,
                &mut self.state,
            );
        }

        fn pump_expect_protocol_error(
            &mut self,
            display: &mut Display<KylverState>,
            comp_state: &mut KylverState,
            expected_interface: &str,
            expected_code: u32,
        ) {
            let mut saw_error = false;
            for _ in 0..8 {
                let _ = self.conn.flush();
                let _ = display.dispatch_clients(comp_state);
                let _ = display.flush_clients();
                if let Some(guard) = self.queue.prepare_read() {
                    match guard.read() {
                        Ok(_) => {}
                        Err(WaylandError::Protocol(err)) => {
                            assert_eq!(
                                err.object_interface, expected_interface,
                                "unexpected protocol error interface: {err:?}"
                            );
                            assert_eq!(
                                err.code, expected_code,
                                "unexpected protocol error code: {err:?}"
                            );
                            saw_error = true;
                            break;
                        }
                        Err(WaylandError::Io(_)) => {
                            if let Some(WaylandError::Protocol(err)) =
                                self.conn.protocol_error().map(WaylandError::Protocol)
                            {
                                assert_eq!(err.object_interface, expected_interface);
                                assert_eq!(err.code, expected_code);
                                saw_error = true;
                                break;
                            }
                        }
                    }
                }
                let _ = self.queue.dispatch_pending(&mut self.state);
                if let Some(err) = self.conn.protocol_error() {
                    assert_eq!(
                        err.object_interface, expected_interface,
                        "unexpected protocol error interface: {err:?}"
                    );
                    assert_eq!(
                        err.code, expected_code,
                        "unexpected protocol error code: {err:?}"
                    );
                    saw_error = true;
                    break;
                }
            }
            assert!(
                saw_error,
                "expected protocol error {expected_interface}::{expected_code}"
            );
        }
    }

    fn pump_client(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
        conn: &Connection,
        queue: &mut wayland_client::EventQueue<CaptureTestClient>,
        client: &mut CaptureTestClient,
    ) {
        for _ in 0..6 {
            let _ = conn.flush();
            display
                .dispatch_clients(comp_state)
                .expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    fn create_shm_buffer(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<CaptureTestClient>,
        width: u32,
        height: u32,
        format: wl_shm::Format,
        fill_pixel: [u8; 4],
    ) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
        let stride = (width * 4) as usize;
        let len = stride * (height as usize);
        let mut file = tempfile::tempfile().expect("create shm tempfile");
        let mut bytes = vec![0_u8; len];
        for px in bytes.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&fill_pixel);
        }
        file.write_all(&bytes).expect("write shm bytes");
        file.flush().expect("flush shm file");
        let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        (file, pool, buffer)
    }

    fn read_shm_pixel(file: &mut File, width: u32, x: u32, y: u32) -> [u8; 4] {
        let offset = u64::from((y * width + x) * 4);
        file.seek(SeekFrom::Start(offset)).expect("seek shm");
        let mut px = [0_u8; 4];
        file.read_exact(&mut px).expect("read shm pixel");
        px
    }

    fn init_test_compositor(width: i32, height: i32) -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-image-capture-test".to_owned(),
            Size::new(width, height),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        (display, state)
    }

    #[test]
    fn output_capture_shm_roundtrip_damage_pacing_vblank_timestamp_dmabuf_constraints_and_scanout_blocker()
     {
        let (mut display, mut state) = init_test_compositor(128, 96);
        let output_id = state.primary_output().expect("primary output").id;

        // Advertise synthetic DMA-BUF device + format so constraint emission is verified end-to-end.
        let fake_dev_t = 0x0000_00e2_0000_0080_u64;
        state.set_capture_dmabuf_dev_t(Some(fake_dev_t));
        state.set_capture_dmabuf_formats(vec![CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }]);

        // Record a known monotonic hardware VBlank sample.
        let expected_vblank = Duration::new(42, 123_456_789);
        state.record_output_vblank(output_id, expected_vblank, 7);

        let mut client = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        assert!(!state.has_active_image_copy_captures());
        assert_eq!(state.image_copy_session_count(), 0);

        let qh = client.queue.handle();
        let output = client.state.outputs[0].clone();
        let out_src_mgr = client
            .state
            .output_source_mgr
            .clone()
            .expect("ext_output_image_capture_source_manager_v1 bound");
        let copy_mgr = client
            .state
            .copy_mgr
            .clone()
            .expect("ext_image_copy_capture_manager_v1 bound");
        let shm = client.state.shm.clone().expect("wl_shm bound");

        let source = out_src_mgr.create_source(&output, &qh, ());
        let sess_slot = client.state.alloc_session_slot();
        let session = copy_mgr.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            sess_slot,
        );
        client.pump(&mut display, &mut state);

        // Verify portal contract helpers and Direct Scanout CaptureInProgress blocker.
        assert!(state.has_active_image_copy_captures());
        assert_eq!(state.image_copy_session_count(), 1);

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut scene_host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");
        let scanout_caps = OutputScanoutCaps {
            output_size: Size::new(128, 96),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
        };
        assert_eq!(
            scene_host.evaluate_output_scanout(&state, &scanout_caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::CaptureInProgress
            },
            "active ext-image-copy-capture session must engage CaptureInProgress Direct Scanout blocker"
        );

        // Verify full initial buffer constraints batch (size, shm formats, dmabuf device/format, done).
        let ev = &client.state.sessions[sess_slot];
        assert_eq!(ev.sizes, vec![(128, 96)]);
        assert!(ev.shm_formats.contains(&wl_shm::Format::Argb8888));
        assert!(ev.shm_formats.contains(&wl_shm::Format::Xrgb8888));
        assert!(ev.shm_formats.contains(&wl_shm::Format::Abgr8888));
        assert_eq!(ev.dmabuf_devices, vec![fake_dev_t.to_ne_bytes().to_vec()]);
        assert_eq!(
            ev.dmabuf_formats,
            vec![(DRM_FORMAT_ARGB8888, vec![DRM_FORMAT_MOD_LINEAR])]
        );
        assert_eq!(ev.done_count, 1);
        assert!(!ev.stopped);

        // Capture frame 1 into an Argb8888 wl_shm buffer.
        let (mut shm_file1, _pool1, buf1) =
            create_shm_buffer(&shm, &qh, 128, 96, wl_shm::Format::Argb8888, [0, 0, 0, 0]);
        let frame1_slot = client.state.alloc_frame_slot();
        let frame1 = session.create_frame(&qh, frame1_slot);
        frame1.attach_buffer(&buf1);
        frame1.damage_buffer(0, 0, 128, 96);
        frame1.capture();
        client.pump(&mut display, &mut state);

        assert!(state.has_due_image_copy_captures());
        state.process_headless_captures();
        client.pump(&mut display, &mut state);

        let f1 = &client.state.frames[frame1_slot];
        assert!(f1.ready, "first output capture frame must become ready");
        assert!(f1.failed.is_none());
        assert_eq!(f1.transforms, vec![wl_output::Transform::Normal]);
        assert_eq!(f1.damages, vec![(0, 0, 128, 96)]);
        assert_eq!(f1.presentation_times, vec![(0, 42, 123_456_789)]);
        let px = read_shm_pixel(&mut shm_file1, 128, 10, 10);
        // Synthetic headless background RGB = [15, 18, 26, 255] -> LE ARGB8888 [26, 18, 15, 255].
        assert_eq!(px, [26, 18, 15, 255]);
        frame1.destroy();
        client.pump(&mut display, &mut state);

        // Capture frame 2 into an Abgr8888 buffer: must remain parked (damage-paced) until dirty!
        let (mut shm_file2, _pool2, buf2) =
            create_shm_buffer(&shm, &qh, 128, 96, wl_shm::Format::Abgr8888, [0, 0, 0, 0]);
        let frame2_slot = client.state.alloc_frame_slot();
        let frame2 = session.create_frame(&qh, frame2_slot);
        frame2.attach_buffer(&buf2);
        frame2.capture();
        client.pump(&mut display, &mut state);

        assert!(
            !state.has_due_image_copy_captures(),
            "second frame must stay parked without busy-looping when source has no new damage"
        );
        state.process_headless_captures();
        client.pump(&mut display, &mut state);
        assert!(
            !client.state.frames[frame2_slot].ready,
            "parked frame must not complete before target damage arrives"
        );

        // Mark output dirty -> frame 2 must now fulfill into Abgr8888 ([R, G, B, A] = [15, 18, 26, 255]).
        state.image_capture.mark_output_dirty("kylver-0");
        assert!(state.has_due_image_copy_captures());
        state.process_headless_captures();
        client.pump(&mut display, &mut state);
        assert!(client.state.frames[frame2_slot].ready);
        let px_abgr = read_shm_pixel(&mut shm_file2, 128, 10, 10);
        assert_eq!(px_abgr, [15, 18, 26, 255]);

        frame2.destroy();
        session.destroy();
        source.destroy();
        client.pump(&mut display, &mut state);
        assert!(!state.has_active_image_copy_captures());
        assert_eq!(state.image_copy_session_count(), 0);
    }

    #[test]
    fn single_window_isolated_capture_excludes_overlapping_sibling_and_shell_panel_llvmpipe() {
        let out_w = 240_u32;
        let out_h = 160_u32;
        let (mut display, mut state) = init_test_compositor(out_w as i32, out_h as i32);

        // 1. Connect an app client and create two overlapping floating xdg_toplevel windows:
        //    - Window A ("target-green"): bright GREEN wl_shm buffer (100x80) at (20, 20)
        //    - Window B ("sibling-blue"): bright BLUE wl_shm buffer (100x80) overlapping at (20, 20)
        let mut app = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let app_qh = app.queue.handle();
        let app_comp = app.state.compositor.clone().expect("wl_compositor");
        let app_wm = app.state.wm_base.clone().expect("xdg_wm_base");
        let app_shm = app.state.shm.clone().expect("wl_shm");

        let surf_a = app_comp.create_surface(&app_qh, ());
        let xdg_a = app_wm.get_xdg_surface(&surf_a, &app_qh, ());
        let tl_a = xdg_a.get_toplevel(&app_qh, ());
        tl_a.set_title("target-green".to_owned());
        surf_a.commit();
        app.pump(&mut display, &mut state);

        // LE ARGB8888 for pure green (R=0, G=240, B=0, A=255) -> [B=0, G=240, R=0, A=255].
        let (_f_a, _p_a, buf_a) = create_shm_buffer(
            &app_shm,
            &app_qh,
            100,
            80,
            wl_shm::Format::Argb8888,
            [0, 240, 0, 255],
        );
        surf_a.attach(Some(&buf_a), 0, 0);
        surf_a.damage_buffer(0, 0, 100, 80);
        surf_a.commit();
        app.pump(&mut display, &mut state);

        let win_a = *state.windows.keys().next().expect("window A registered");
        state.dispatch(Action::SetFloatingRect {
            id: win_a,
            rect: Rect::new(20.0, 20.0, 100.0, 80.0),
        });

        let surf_b = app_comp.create_surface(&app_qh, ());
        let xdg_b = app_wm.get_xdg_surface(&surf_b, &app_qh, ());
        let tl_b = xdg_b.get_toplevel(&app_qh, ());
        tl_b.set_title("sibling-blue".to_owned());
        surf_b.commit();
        app.pump(&mut display, &mut state);

        // LE ARGB8888 for pure blue (R=0, G=0, B=245, A=255) -> [B=245, G=0, R=0, A=255].
        let (_f_b, _p_b, buf_b) = create_shm_buffer(
            &app_shm,
            &app_qh,
            100,
            80,
            wl_shm::Format::Argb8888,
            [245, 0, 0, 255],
        );
        surf_b.attach(Some(&buf_b), 0, 0);
        surf_b.damage_buffer(0, 0, 100, 80);
        surf_b.commit();
        app.pump(&mut display, &mut state);

        let win_b = state
            .windows
            .keys()
            .copied()
            .find(|&id| id != win_a)
            .expect("window B registered");
        // Place sibling Window B directly ON TOP of Window A and focus it!
        state.dispatch(Action::SetFloatingRect {
            id: win_b,
            rect: Rect::new(20.0, 20.0, 100.0, 80.0),
        });
        state.dispatch(Action::FocusWindow { id: win_b });

        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // 2. Mount a bright RED kylver-shell overlay panel directly covering (10, 10, 140, 110)!
        let mut shell = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::trusted_shell()),
        );
        let shell_qh = shell.queue.handle();
        let shell_surf = shell
            .state
            .compositor
            .clone()
            .expect("shell wl_compositor")
            .create_surface(&shell_qh, ());
        let shell_panel = shell
            .state
            .shell_mgr
            .clone()
            .expect("kylver_shell_manager_v1")
            .create_panel(
                &shell_surf,
                None,
                PanelRole::Panel,
                PanelLayer::Overlay,
                "red-cover-panel".to_owned(),
                &shell_qh,
                (),
            );
        shell_panel.set_geometry(10, 10, 140, 110);
        shell_panel.set_visible(1);

        fn red_panel_view(_: &(), _: &mut Cx<()>) -> El {
            col().w_full().h_full().fill(Color {
                r: 0.96,
                g: 0.04,
                b: 0.04,
                a: 1.0,
            })
        }
        let mut rt = Runtime::new((), red_panel_view, (140.0, 110.0), Env::new(true, 1.0));
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        let ring_layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
        let writer = ShmRingWriter::create("red-cover-panel", ring_layout).expect("ring writer");
        let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
        let inst_count = writer
            .write_slot_instances(0, inst_bytes)
            .expect("write instances");
        let ring_fd = writer.try_clone_fd().expect("clone ring fd");
        shell_panel.attach_ring(
            ring_fd.as_fd(),
            u32::try_from(writer.byte_size()).expect("ring byte_size"),
        );
        let commit = FrameCommitMeta {
            slot_idx: 0,
            frame_seq: 1,
            instance_count: inst_count,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            atlas_width: rune::text::ATLAS_SIZE,
            atlas_height: 1,
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
            wants_next_frame: false,
        };
        shell_panel.commit_frame(
            commit.slot_idx,
            commit.frame_seq,
            commit.instance_count,
            commit.atlas_dirty_y_start,
            commit.atlas_dirty_y_end,
            commit.atlas_width,
            commit.atlas_height,
            commit.glass.blur_px,
            u32::from(commit.glass.opacity_u8),
            u32::from(commit.wants_next_frame),
        );
        shell.pump(&mut display, &mut state);

        // 3. Connect a privileged capturer client, bind ext_foreign_toplevel_list_v1 +
        //    ext_foreign_toplevel_image_capture_source_manager_v1 + ext_image_copy_capture_manager_v1,
        //    and capture ONLY Window A ("target-green") through real Stage B wgpu (`llvmpipe`)!
        let mut capturer = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let cap_qh = capturer.queue.handle();
        let tl_handle_a = capturer
            .state
            .foreign_handles
            .iter()
            .find(|r| r.title == "target-green")
            .and_then(|r| r.handle.clone())
            .expect("foreign toplevel handle for Window A");
        let tl_src_mgr = capturer
            .state
            .toplevel_source_mgr
            .clone()
            .expect("ext_foreign_toplevel_image_capture_source_manager_v1");
        let copy_mgr = capturer
            .state
            .copy_mgr
            .clone()
            .expect("ext_image_copy_capture_manager_v1");
        let cap_shm = capturer.state.shm.clone().expect("wl_shm");

        let source_a = tl_src_mgr.create_source(&tl_handle_a, &cap_qh, ());
        let sess_slot = capturer.state.alloc_session_slot();
        let session = copy_mgr.create_session(
            &source_a,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            sess_slot,
        );
        capturer.pump(&mut display, &mut state);
        assert_eq!(capturer.state.sessions[sess_slot].sizes, vec![(100, 80)]);

        let (mut cap_file, _cap_pool, cap_buf) = create_shm_buffer(
            &cap_shm,
            &cap_qh,
            100,
            80,
            wl_shm::Format::Argb8888,
            [0, 0, 0, 0],
        );
        let frame_slot = capturer.state.alloc_frame_slot();
        let frame = session.create_frame(&cap_qh, frame_slot);
        frame.attach_buffer(&cap_buf);
        frame.damage_buffer(0, 0, 100, 80);
        frame.capture();
        capturer.pump(&mut display, &mut state);

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
        capturer.pump(&mut display, &mut state);

        assert!(
            capturer.state.frames[frame_slot].ready,
            "isolated toplevel wgpu capture frame must succeed"
        );
        // Sample center pixel (50, 50) in LE ARGB8888 ([B, G, R, A]): must be bright GREEN
        // with ZERO bleed from overlapping BLUE sibling window B or RED overlay shell panel!
        let center_bgra = read_shm_pixel(&mut cap_file, 100, 50, 50);
        assert!(
            center_bgra[1] > 200
                && center_bgra[0] < 40
                && center_bgra[2] < 40
                && center_bgra[3] == 255,
            "isolated single-window capture must show pure GREEN target window without sibling BLUE or panel RED bleed, got BGRA={center_bgra:?}"
        );
    }

    #[test]
    fn resize_emits_buffer_constraints_and_updated_size_for_output_and_toplevel() {
        let (mut display, mut state) = init_test_compositor(160, 120);
        let mut client = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let qh = client.queue.handle();

        let output = client.state.outputs[0].clone();
        let out_src_mgr = client
            .state
            .output_source_mgr
            .clone()
            .expect("output source mgr");
        let copy_mgr = client.state.copy_mgr.clone().expect("copy mgr");
        let shm = client.state.shm.clone().expect("shm");

        let source = out_src_mgr.create_source(&output, &qh, ());
        let sess_slot = client.state.alloc_session_slot();
        let session = copy_mgr.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            sess_slot,
        );
        client.pump(&mut display, &mut state);
        assert_eq!(client.state.sessions[sess_slot].sizes, vec![(160, 120)]);
        assert_eq!(client.state.sessions[sess_slot].done_count, 1);

        // Resize output from 160x120 -> 200x150.
        state.resize_output(Size::new(200, 150));
        client.pump(&mut display, &mut state);

        assert_eq!(
            client.state.sessions[sess_slot].sizes,
            vec![(160, 120), (200, 150)],
            "resize must emit updated buffer_size"
        );
        assert_eq!(
            client.state.sessions[sess_slot].done_count, 2,
            "resize must emit done() after updated constraints"
        );

        // Submitting an old 160x120 buffer must fail with FailureReason::BufferConstraints.
        let (_f_old, _p_old, old_buf) =
            create_shm_buffer(&shm, &qh, 160, 120, wl_shm::Format::Argb8888, [0; 4]);
        let bad_slot = client.state.alloc_frame_slot();
        let bad_frame = session.create_frame(&qh, bad_slot);
        bad_frame.attach_buffer(&old_buf);
        bad_frame.capture();
        client.pump(&mut display, &mut state);
        assert_eq!(
            client.state.frames[bad_slot].failed,
            Some(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints)
        );
        bad_frame.destroy();
        client.pump(&mut display, &mut state);

        // Retrying with a fresh 200x150 buffer succeeds cleanly.
        let (_f_new, _p_new, new_buf) =
            create_shm_buffer(&shm, &qh, 200, 150, wl_shm::Format::Argb8888, [0; 4]);
        let ok_slot = client.state.alloc_frame_slot();
        let ok_frame = session.create_frame(&qh, ok_slot);
        ok_frame.attach_buffer(&new_buf);
        ok_frame.capture();
        client.pump(&mut display, &mut state);
        state.process_headless_captures();
        client.pump(&mut display, &mut state);
        assert!(client.state.frames[ok_slot].ready);
        ok_frame.destroy();
        client.pump(&mut display, &mut state);

        // Now park a 200x150 frame (session is clean after delivering ok_frame), then resize
        // while parked -> must emit fresh constraints AND fail parked frame with BufferConstraints!
        let parked_slot = client.state.alloc_frame_slot();
        let parked_frame = session.create_frame(&qh, parked_slot);
        parked_frame.attach_buffer(&new_buf);
        parked_frame.capture();
        client.pump(&mut display, &mut state);
        assert!(!client.state.frames[parked_slot].ready);
        assert!(client.state.frames[parked_slot].failed.is_none());

        state.resize_output(Size::new(256, 144));
        client.pump(&mut display, &mut state);
        assert_eq!(
            client.state.sessions[sess_slot].sizes.last().copied(),
            Some((256, 144))
        );
        assert_eq!(
            client.state.frames[parked_slot].failed,
            Some(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints)
        );
    }

    #[test]
    fn closing_window_and_removing_output_emit_session_stopped() {
        let (mut display, mut state) = init_test_compositor(320, 200);

        // Add a second output so we can remove it cleanly (cannot remove last active monitor).
        let second_id = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 160,
            height: 100,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 320,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });

        // Create a real xdg_toplevel window on an app client.
        let mut app = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let app_qh = app.queue.handle();
        let surf = app
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&app_qh, ());
        let xdg_s = app
            .state
            .wm_base
            .clone()
            .expect("wm_base")
            .get_xdg_surface(&surf, &app_qh, ());
        let toplevel = xdg_s.get_toplevel(&app_qh, ());
        toplevel.set_title("ephemeral-win".to_owned());
        surf.commit();
        app.pump(&mut display, &mut state);

        // Connect capturer and bind sessions to BOTH the toplevel AND the second output.
        let mut cap = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let cap_qh = cap.queue.handle();
        let tl_handle = cap
            .state
            .foreign_handles
            .iter()
            .find(|r| r.title == "ephemeral-win")
            .and_then(|r| r.handle.clone())
            .expect("foreign handle");
        let tl_src = cap
            .state
            .toplevel_source_mgr
            .clone()
            .expect("tl_src_mgr")
            .create_source(&tl_handle, &cap_qh, ());
        let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
        let tl_sess_slot = cap.state.alloc_session_slot();
        let _tl_sess = copy_mgr.create_session(
            &tl_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            tl_sess_slot,
        );

        let second_wl_output = cap.state.outputs[1].clone();
        let out_src = cap
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&second_wl_output, &cap_qh, ());
        let out_sess_slot = cap.state.alloc_session_slot();
        let _out_sess = copy_mgr.create_session(
            &out_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            out_sess_slot,
        );
        cap.pump(&mut display, &mut state);
        assert!(!cap.state.sessions[tl_sess_slot].stopped);
        assert!(!cap.state.sessions[out_sess_slot].stopped);

        // 1. Destroy the toplevel window -> toplevel session must emit `stopped()`.
        toplevel.destroy();
        xdg_s.destroy();
        surf.destroy();
        app.pump(&mut display, &mut state);
        cap.pump(&mut display, &mut state);
        assert!(
            cap.state.sessions[tl_sess_slot].stopped,
            "closing captured window must immediately emit session.stopped()"
        );
        assert!(!cap.state.sessions[out_sess_slot].stopped);

        // 2. Remove the second output -> output session must emit `stopped()`.
        let removed = state.remove_output(second_id);
        assert!(removed.is_some());
        cap.pump(&mut display, &mut state);
        assert!(
            cap.state.sessions[out_sess_slot].stopped,
            "removing captured output must immediately emit session.stopped()"
        );
        assert!(!state.has_active_image_copy_captures());
    }

    #[test]
    fn protocol_errors_no_buffer_already_captured_invalid_damage_duplicate_frame_and_duplicate_session()
     {
        let (mut display, mut state) = init_test_compositor(128, 96);

        // 1. Error::NoBuffer (code 1 on ext_image_copy_capture_frame_v1).
        {
            let mut c = ConnectedTestClient::connect(
                &mut display,
                &mut state,
                Arc::new(ClientState::default()),
            );
            let qh = c.queue.handle();
            let src = c
                .state
                .output_source_mgr
                .clone()
                .expect("mgr")
                .create_source(&c.state.outputs[0], &qh, ());
            let s_slot = c.state.alloc_session_slot();
            let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
                &src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &qh,
                s_slot,
            );
            let f_slot = c.state.alloc_frame_slot();
            let frame = sess.create_frame(&qh, f_slot);
            frame.capture();
            c.pump_expect_protocol_error(
                &mut display,
                &mut state,
                "ext_image_copy_capture_frame_v1",
                ext_image_copy_capture_frame_v1::Error::NoBuffer as u32,
            );
        }

        // 2. Error::InvalidBufferDamage (code 2 on ext_image_copy_capture_frame_v1).
        {
            let mut c = ConnectedTestClient::connect(
                &mut display,
                &mut state,
                Arc::new(ClientState::default()),
            );
            let qh = c.queue.handle();
            let src = c
                .state
                .output_source_mgr
                .clone()
                .expect("mgr")
                .create_source(&c.state.outputs[0], &qh, ());
            let s_slot = c.state.alloc_session_slot();
            let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
                &src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &qh,
                s_slot,
            );
            let f_slot = c.state.alloc_frame_slot();
            let frame = sess.create_frame(&qh, f_slot);
            frame.damage_buffer(-1, 0, 10, 10);
            c.pump_expect_protocol_error(
                &mut display,
                &mut state,
                "ext_image_copy_capture_frame_v1",
                ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage as u32,
            );
        }

        // 3. Error::AlreadyCaptured (code 3 on ext_image_copy_capture_frame_v1).
        {
            let mut c = ConnectedTestClient::connect(
                &mut display,
                &mut state,
                Arc::new(ClientState::default()),
            );
            let qh = c.queue.handle();
            let shm = c.state.shm.clone().expect("shm");
            let (_f, _p, buf) =
                create_shm_buffer(&shm, &qh, 128, 96, wl_shm::Format::Argb8888, [0; 4]);
            let src = c
                .state
                .output_source_mgr
                .clone()
                .expect("mgr")
                .create_source(&c.state.outputs[0], &qh, ());
            let s_slot = c.state.alloc_session_slot();
            let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
                &src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &qh,
                s_slot,
            );
            let f_slot = c.state.alloc_frame_slot();
            let frame = sess.create_frame(&qh, f_slot);
            frame.attach_buffer(&buf);
            frame.capture();
            frame.capture();
            c.pump_expect_protocol_error(
                &mut display,
                &mut state,
                "ext_image_copy_capture_frame_v1",
                ext_image_copy_capture_frame_v1::Error::AlreadyCaptured as u32,
            );
        }

        // 4. Error::DuplicateFrame (code 1 on ext_image_copy_capture_session_v1).
        {
            let mut c = ConnectedTestClient::connect(
                &mut display,
                &mut state,
                Arc::new(ClientState::default()),
            );
            let qh = c.queue.handle();
            let src = c
                .state
                .output_source_mgr
                .clone()
                .expect("mgr")
                .create_source(&c.state.outputs[0], &qh, ());
            let s_slot = c.state.alloc_session_slot();
            let sess = c.state.copy_mgr.clone().expect("mgr").create_session(
                &src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &qh,
                s_slot,
            );
            let f1 = c.state.alloc_frame_slot();
            let _frame1 = sess.create_frame(&qh, f1);
            let f2 = c.state.alloc_frame_slot();
            let _frame2 = sess.create_frame(&qh, f2);
            c.pump_expect_protocol_error(
                &mut display,
                &mut state,
                "ext_image_copy_capture_session_v1",
                ext_image_copy_capture_session_v1::Error::DuplicateFrame as u32,
            );
        }

        // 5. Error::DuplicateSession (code 1 on ext_image_copy_capture_cursor_session_v1).
        {
            let mut c = ConnectedTestClient::connect(
                &mut display,
                &mut state,
                Arc::new(ClientState::default()),
            );
            let qh = c.queue.handle();
            let src = c
                .state
                .output_source_mgr
                .clone()
                .expect("mgr")
                .create_source(&c.state.outputs[0], &qh, ());
            let ptr = c.state.pointer.clone().expect("wl_pointer");
            let cur_slot = c.state.alloc_cursor_slot();
            let cur_sess = c
                .state
                .copy_mgr
                .clone()
                .expect("mgr")
                .create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
            let s1 = c.state.alloc_session_slot();
            let _inner1 = cur_sess.get_capture_session(&qh, s1);
            let s2 = c.state.alloc_session_slot();
            let _inner2 = cur_sess.get_capture_session(&qh, s2);
            c.pump_expect_protocol_error(
                &mut display,
                &mut state,
                "ext_image_copy_capture_cursor_session_v1",
                ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession as u32,
            );
        }
    }

    #[test]
    fn sandbox_and_session_lock_isolation_block_globals_and_never_leak_pixels() {
        let (mut display, mut state) = init_test_compositor(128, 96);

        let mut priv_client = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );

        // 1. Sandboxed client (wp_security_context_v1) MUST see ZERO of the 3 capture globals.
        let sandboxed = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::sandboxed(SecurityContext {
                sandbox_engine: Some("flatpak".to_owned()),
                app_id: Some("org.example.Untrusted".to_owned()),
                instance_id: Some("inst-1".to_owned()),
                creator_client_id: priv_client.server_client_id.clone(),
            })),
        );
        for forbidden in [
            "ext_output_image_capture_source_manager_v1",
            "ext_foreign_toplevel_image_capture_source_manager_v1",
            "ext_image_copy_capture_manager_v1",
        ] {
            assert!(
                !sandboxed.state.globals.iter().any(|g| g == forbidden),
                "sandboxed client must NOT see {forbidden}"
            );
        }

        // 2. Client lacking `ClientState` (fail-closed) MUST also see ZERO of the 3 capture globals.
        let raw_client = ConnectedTestClient::connect_registry_only(
            &mut display,
            &mut state,
            Arc::new(RawClientData),
        );
        assert!(
            raw_client
                .state
                .globals
                .iter()
                .any(|g| g == "wl_compositor"),
            "raw client should still enumerate standard Wayland globals"
        );
        for forbidden in [
            "ext_output_image_capture_source_manager_v1",
            "ext_foreign_toplevel_image_capture_source_manager_v1",
            "ext_image_copy_capture_manager_v1",
        ] {
            assert!(
                !raw_client.state.globals.iter().any(|g| g == forbidden),
                "client without ClientState must NOT see {forbidden}"
            );
        }

        // 3. Privileged client sees all 3 globals, but locking the session via
        //    `ext_session_lock_manager_v1::lock` aborts parked frames and refuses new captures
        //    without writing a single pixel!
        let qh = priv_client.queue.handle();
        let src = priv_client
            .state
            .output_source_mgr
            .clone()
            .expect("output source mgr")
            .create_source(&priv_client.state.outputs[0], &qh, ());
        let copy_mgr = priv_client.state.copy_mgr.clone().expect("copy mgr");
        let shm = priv_client.state.shm.clone().expect("shm");

        let sess_slot = priv_client.state.alloc_session_slot();
        let sess = copy_mgr.create_session(
            &src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            sess_slot,
        );
        let cur_slot = priv_client.state.alloc_cursor_slot();
        let ptr = priv_client.state.pointer.clone().expect("pointer");
        let _cur = copy_mgr.create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
        priv_client.pump(&mut display, &mut state);
        assert_eq!(priv_client.state.cursors[cur_slot].enters, 1);

        // Queue a pending frame right before entering session lock.
        let (mut prelock_file, _p1, prelock_buf) =
            create_shm_buffer(&shm, &qh, 128, 96, wl_shm::Format::Argb8888, [0; 4]);
        let prelock_slot = priv_client.state.alloc_frame_slot();
        let prelock_frame = sess.create_frame(&qh, prelock_slot);
        prelock_frame.attach_buffer(&prelock_buf);
        prelock_frame.capture();
        priv_client.pump(&mut display, &mut state);

        // Enter session lock via real `ext_session_lock_manager_v1::lock` -> parked frame MUST
        // immediately fail with FailureReason::Unknown, cursor session MUST emit leave(), and
        // buffer pixels MUST stay zeroed!
        let lock_mgr = priv_client
            .state
            .session_lock_mgr
            .clone()
            .expect("ext_session_lock_manager_v1 bound");
        let _session_lock = lock_mgr.lock(&qh, ());
        priv_client.pump(&mut display, &mut state);
        assert!(state.core.is_locked(), "session must be locked");

        assert_eq!(
            priv_client.state.frames[prelock_slot].failed,
            Some(ext_image_copy_capture_frame_v1::FailureReason::Unknown),
            "pending frame must fail cleanly when session locks"
        );
        assert!(!priv_client.state.frames[prelock_slot].ready);
        assert_eq!(read_shm_pixel(&mut prelock_file, 128, 10, 10), [0, 0, 0, 0]);
        assert_eq!(
            priv_client.state.cursors[cur_slot].leaves, 1,
            "cursor session must emit leave on session lock"
        );
        prelock_frame.destroy();
        priv_client.pump(&mut display, &mut state);

        // Attempting a new capture while locked MUST immediately fail with Unknown and leak 0 pixels.
        let (mut locked_file, _p2, locked_buf) =
            create_shm_buffer(&shm, &qh, 128, 96, wl_shm::Format::Argb8888, [0; 4]);
        let locked_slot = priv_client.state.alloc_frame_slot();
        let locked_frame = sess.create_frame(&qh, locked_slot);
        locked_frame.attach_buffer(&locked_buf);
        locked_frame.capture();
        priv_client.pump(&mut display, &mut state);
        state.process_headless_captures();
        priv_client.pump(&mut display, &mut state);

        assert_eq!(
            priv_client.state.frames[locked_slot].failed,
            Some(ext_image_copy_capture_frame_v1::FailureReason::Unknown),
            "new capture while locked must immediately fail with FailureReason::Unknown"
        );
        assert!(!priv_client.state.frames[locked_slot].ready);
        assert_eq!(read_shm_pixel(&mut locked_file, 128, 10, 10), [0, 0, 0, 0]);
    }

    #[test]
    fn cursor_session_enter_position_hotspot_leave_and_cursor_frame_capture() {
        let (mut display, mut state) = init_test_compositor(240, 160);

        // Create a floating window at (40, 30, 100, 80) so we can move the pointer inside and
        // outside its bounds cleanly.
        let mut app = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let app_qh = app.queue.handle();
        let surf = app
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&app_qh, ());
        let xdg_s = app
            .state
            .wm_base
            .clone()
            .expect("wm_base")
            .get_xdg_surface(&surf, &app_qh, ());
        let tl = xdg_s.get_toplevel(&app_qh, ());
        tl.set_title("cursor-target".to_owned());
        surf.commit();
        app.pump(&mut display, &mut state);
        let win_id = *state.windows.keys().next().expect("window id");
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(40.0, 30.0, 100.0, 80.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Start pointer outside the window at (5, 5).
        state.apply_pointer_motion((5.0, 5.0).into(), 1);

        let mut cap = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let cap_qh = cap.queue.handle();
        let tl_handle = cap
            .state
            .foreign_handles
            .iter()
            .find(|r| r.title == "cursor-target")
            .and_then(|r| r.handle.clone())
            .expect("foreign handle");
        let src = cap
            .state
            .toplevel_source_mgr
            .clone()
            .expect("tl_src_mgr")
            .create_source(&tl_handle, &cap_qh, ());
        let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
        let ptr = cap.state.pointer.clone().expect("wl_pointer");
        let shm = cap.state.shm.clone().expect("wl_shm");

        let cur_slot = cap.state.alloc_cursor_slot();
        let cur_sess = copy_mgr.create_pointer_cursor_session(&src, &ptr, &cap_qh, cur_slot);
        let inner_slot = cap.state.alloc_session_slot();
        let inner_sess = cur_sess.get_capture_session(&cap_qh, inner_slot);
        cap.pump(&mut display, &mut state);

        // Pointer is outside -> no enter yet.
        assert_eq!(cap.state.cursors[cur_slot].enters, 0);

        // Inner session advertised default cursor sprite dimensions (16x22) and done().
        let default_spr = fallback_cursor_sprite(CursorIcon::Default);
        assert_eq!(
            cap.state.sessions[inner_slot].sizes,
            vec![(default_spr.width, default_spr.height)]
        );
        assert_eq!(cap.state.sessions[inner_slot].done_count, 1);

        // Move pointer into window at global (65, 55) -> local (25, 25).
        state.apply_pointer_motion((65.0, 55.0).into(), 2);
        cap.pump(&mut display, &mut state);
        assert_eq!(cap.state.cursors[cur_slot].enters, 1);
        assert_eq!(cap.state.cursors[cur_slot].positions, vec![(25, 25)]);
        assert_eq!(
            cap.state.cursors[cur_slot].hotspots,
            vec![(default_spr.hotspot_x, default_spr.hotspot_y)]
        );

        // Capture a cursor RGBA frame via the inner capture session!
        let (mut cur_file, _cur_pool, cur_buf) = create_shm_buffer(
            &shm,
            &cap_qh,
            default_spr.width,
            default_spr.height,
            wl_shm::Format::Argb8888,
            [0; 4],
        );
        let frame_slot = cap.state.alloc_frame_slot();
        let cur_frame = inner_sess.create_frame(&cap_qh, frame_slot);
        cur_frame.attach_buffer(&cur_buf);
        cur_frame.capture();
        cap.pump(&mut display, &mut state);
        state.process_headless_captures();
        cap.pump(&mut display, &mut state);

        assert!(cap.state.frames[frame_slot].ready);
        // Default cursor hotspot (0, 0) has opaque dark outline pixel [B=20, G=14, R=11, A=255].
        let px0 = read_shm_pixel(&mut cur_file, default_spr.width, 0, 0);
        assert_eq!(
            px0[3], 255,
            "cursor frame pixel (0,0) must be opaque outline"
        );
        cur_frame.destroy();

        // Change cursor shape to CursorIcon::Pointer -> hotspot updates to (5, 1)!
        state.cursor_status = CursorImageStatus::Named(CursorIcon::Pointer);
        state.sync_image_copy_cursors();
        cap.pump(&mut display, &mut state);
        let pointer_spr = fallback_cursor_sprite(CursorIcon::Pointer);
        assert_eq!(
            cap.state.cursors[cur_slot].hotspots.last().copied(),
            Some((pointer_spr.hotspot_x, pointer_spr.hotspot_y))
        );

        // Move pointer far outside the window -> must emit leave()!
        state.apply_pointer_motion((220.0, 150.0).into(), 3);
        cap.pump(&mut display, &mut state);
        assert_eq!(cap.state.cursors[cur_slot].leaves, 1);
    }

    #[test]
    fn stopped_and_cap_rejected_sessions_enforce_duplicate_frame_duplicate_session_and_zero_slot_leak()
     {
        let (mut display, mut state) = init_test_compositor(128, 96);

        // 1. Saturate `MAX_IMAGE_COPY_SESSIONS` active content sessions, then create one more
        //    cap-rejected session -> must emit `stopped()`, MUST NOT insert into `self.sessions`
        //    or `self.frames`, and MUST still enforce `Error::DuplicateFrame` and
        //    `FailureReason::Stopped`!
        let mut holder = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let h_qh = holder.queue.handle();
        let h_src = holder
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&holder.state.outputs[0], &h_qh, ());
        let h_mgr = holder.state.copy_mgr.clone().expect("copy_mgr");
        let mut live_sessions = Vec::new();
        for _ in 0..MAX_IMAGE_COPY_SESSIONS {
            let slot = holder.state.alloc_session_slot();
            live_sessions.push(h_mgr.create_session(
                &h_src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &h_qh,
                slot,
            ));
        }
        holder.pump(&mut display, &mut state);
        assert_eq!(state.image_copy_session_count(), MAX_IMAGE_COPY_SESSIONS);
        assert_eq!(state.image_capture.sessions.len(), MAX_IMAGE_COPY_SESSIONS);
        assert_eq!(state.image_capture.frames.len(), 0);

        // Cap-rejected session: capture fails with Stopped with 0 entries in `self.frames`, and
        // creating two frames before destroying the first triggers `DuplicateFrame`.
        let mut cap_client = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let c_qh = cap_client.queue.handle();
        let c_src = cap_client
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&cap_client.state.outputs[0], &c_qh, ());
        let c_mgr = cap_client.state.copy_mgr.clone().expect("copy_mgr");
        let c_shm = cap_client.state.shm.clone().expect("wl_shm");
        let (_f, _p, buf) =
            create_shm_buffer(&c_shm, &c_qh, 128, 96, wl_shm::Format::Argb8888, [0; 4]);

        let rej_slot = cap_client.state.alloc_session_slot();
        let rej_sess = c_mgr.create_session(
            &c_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &c_qh,
            rej_slot,
        );
        cap_client.pump(&mut display, &mut state);
        assert!(cap_client.state.sessions[rej_slot].stopped);
        assert_eq!(state.image_capture.sessions.len(), MAX_IMAGE_COPY_SESSIONS);

        let f1_slot = cap_client.state.alloc_frame_slot();
        let f1 = rej_sess.create_frame(&c_qh, f1_slot);
        f1.attach_buffer(&buf);
        f1.capture();
        cap_client.pump(&mut display, &mut state);
        assert_eq!(
            cap_client.state.frames[f1_slot].failed,
            Some(ext_image_copy_capture_frame_v1::FailureReason::Stopped)
        );
        assert_eq!(
            state.image_capture.frames.len(),
            0,
            "stopped session frames must not allocate entries in manager.frames"
        );

        // Destroy f1, then create f2 + f3 without destroying f2 -> MUST post DuplicateFrame!
        f1.destroy();
        cap_client.pump(&mut display, &mut state);
        let f2_slot = cap_client.state.alloc_frame_slot();
        let _f2 = rej_sess.create_frame(&c_qh, f2_slot);
        let f3_slot = cap_client.state.alloc_frame_slot();
        let _f3 = rej_sess.create_frame(&c_qh, f3_slot);
        cap_client.pump_expect_protocol_error(
            &mut display,
            &mut state,
            "ext_image_copy_capture_session_v1",
            ext_image_copy_capture_session_v1::Error::DuplicateFrame as u32,
        );

        // 2. Saturate `MAX_IMAGE_COPY_SESSIONS` cursor sessions, then create a cap-rejected cursor
        //    session and call `get_capture_session` twice -> MUST post `DuplicateSession`!
        let h_ptr = holder.state.pointer.clone().expect("wl_pointer");
        let mut live_cursors = Vec::new();
        for _ in 0..MAX_IMAGE_COPY_SESSIONS {
            let slot = holder.state.alloc_cursor_slot();
            live_cursors.push(h_mgr.create_pointer_cursor_session(&h_src, &h_ptr, &h_qh, slot));
        }
        holder.pump(&mut display, &mut state);
        assert_eq!(
            state.image_capture.active_cursor_session_count(),
            MAX_IMAGE_COPY_SESSIONS
        );

        let mut cur_client = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let cc_qh = cur_client.queue.handle();
        let cc_src = cur_client
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&cur_client.state.outputs[0], &cc_qh, ());
        let cc_ptr = cur_client.state.pointer.clone().expect("wl_pointer");
        let cc_slot = cur_client.state.alloc_cursor_slot();
        let rej_cur = cur_client
            .state
            .copy_mgr
            .clone()
            .expect("copy_mgr")
            .create_pointer_cursor_session(&cc_src, &cc_ptr, &cc_qh, cc_slot);
        let s1 = cur_client.state.alloc_session_slot();
        let _inner1 = rej_cur.get_capture_session(&cc_qh, s1);
        let s2 = cur_client.state.alloc_session_slot();
        let _inner2 = rej_cur.get_capture_session(&cc_qh, s2);
        cur_client.pump_expect_protocol_error(
            &mut display,
            &mut state,
            "ext_image_copy_capture_cursor_session_v1",
            ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession as u32,
        );

        // 3. Stopping a window evicts its stopped sessions/cursor sessions immediately so slots
        //    never leak or starve new sessions.
        for s in live_sessions {
            s.destroy();
        }
        for c in live_cursors {
            c.destroy();
        }
        holder.pump(&mut display, &mut state);
        assert_eq!(state.image_capture.sessions.len(), 0);
        assert_eq!(state.image_capture.cursor_sessions.len(), 0);

        let mut app = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let a_qh = app.queue.handle();
        let surf = app
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&a_qh, ());
        let xdg_s = app
            .state
            .wm_base
            .clone()
            .expect("wm_base")
            .get_xdg_surface(&surf, &a_qh, ());
        let tl = xdg_s.get_toplevel(&a_qh, ());
        tl.set_title("evict-me".to_owned());
        surf.commit();
        app.pump(&mut display, &mut state);

        let mut watcher = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let w_qh = watcher.queue.handle();
        let handle = watcher
            .state
            .foreign_handles
            .iter()
            .find(|r| r.title == "evict-me")
            .and_then(|r| r.handle.clone())
            .expect("handle");
        let tl_src = watcher
            .state
            .toplevel_source_mgr
            .clone()
            .expect("tl_src_mgr")
            .create_source(&handle, &w_qh, ());
        let w_mgr = watcher.state.copy_mgr.clone().expect("copy_mgr");
        let w_ptr = watcher.state.pointer.clone().expect("wl_pointer");
        let ts_slot = watcher.state.alloc_session_slot();
        let _ts = w_mgr.create_session(
            &tl_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &w_qh,
            ts_slot,
        );
        let cs_slot = watcher.state.alloc_cursor_slot();
        let _cs = w_mgr.create_pointer_cursor_session(&tl_src, &w_ptr, &w_qh, cs_slot);
        watcher.pump(&mut display, &mut state);

        assert!(!watcher.state.sessions[ts_slot].stopped);
        assert_eq!(state.image_capture.sessions.len(), 1);
        assert_eq!(state.image_capture.cursor_sessions.len(), 1);
        tl.destroy();
        xdg_s.destroy();
        surf.destroy();
        app.pump(&mut display, &mut state);
        watcher.pump(&mut display, &mut state);
        assert!(watcher.state.sessions[ts_slot].stopped);
        assert_eq!(state.image_capture.sessions.len(), 0);
        assert_eq!(state.image_capture.cursor_sessions.len(), 0);

        // 4. `damage_buffer` integer overflow (x + width > i32::MAX) must post InvalidBufferDamage.
        let mut ovf = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let o_qh = ovf.queue.handle();
        let o_src = ovf
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&ovf.state.outputs[0], &o_qh, ());
        let o_slot = ovf.state.alloc_session_slot();
        let o_sess = ovf
            .state
            .copy_mgr
            .clone()
            .expect("copy_mgr")
            .create_session(
                &o_src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &o_qh,
                o_slot,
            );
        let of_slot = ovf.state.alloc_frame_slot();
        let o_frame = o_sess.create_frame(&o_qh, of_slot);
        o_frame.damage_buffer(i32::MAX, 0, 1, 1);
        ovf.pump_expect_protocol_error(
            &mut display,
            &mut state,
            "ext_image_copy_capture_frame_v1",
            ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage as u32,
        );
    }

    #[test]
    fn rotated_output_reports_wl_output_transform_and_transforms_cursor_coordinates() {
        let (mut display, mut state) = init_test_compositor(160, 120);
        let output_id = state.primary_output().expect("primary output").id;

        // Rotate primary output 90 degrees: physical 160x120 -> logical 120x160.
        let mut rotated = state.primary_output().expect("primary").info.clone();
        rotated.transform = 1; // OutputTransform::Rotate90
        state
            .reconfigure_output(output_id, rotated)
            .expect("reconfigure output to Rotate90");

        let mut client = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let qh = client.queue.handle();
        let src = client
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&client.state.outputs[0], &qh, ());
        let mgr = client.state.copy_mgr.clone().expect("copy_mgr");
        let ptr = client.state.pointer.clone().expect("wl_pointer");
        let shm = client.state.shm.clone().expect("wl_shm");

        let sess_slot = client.state.alloc_session_slot();
        let sess = mgr.create_session(
            &src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            sess_slot,
        );
        let cur_slot = client.state.alloc_cursor_slot();
        let _cur = mgr.create_pointer_cursor_session(&src, &ptr, &qh, cur_slot);
        client.pump(&mut display, &mut state);

        // Move pointer to logical (20, 30) on 120x160 logical -> physical Rotate90:
        //   px = (30 / 160) * 160 = 30
        //   py = (1 - 20 / 120) * 120 = 100
        state.apply_pointer_motion((20.0, 30.0).into(), 10);
        client.pump(&mut display, &mut state);
        assert_eq!(
            client.state.cursors[cur_slot].positions.last().copied(),
            Some((30, 100)),
            "Rotate90 cursor position must match transformed physical framebuffer space"
        );

        // Capture frame into Xrgb8888 buffer: must emit Transform::_90 and opaque X=0xff byte.
        let (mut shm_file, _pool, buf) =
            create_shm_buffer(&shm, &qh, 160, 120, wl_shm::Format::Xrgb8888, [0, 0, 0, 0]);
        let f1_slot = client.state.alloc_frame_slot();
        let f1 = sess.create_frame(&qh, f1_slot);
        f1.attach_buffer(&buf);
        f1.capture();
        client.pump(&mut display, &mut state);
        state.process_headless_captures();
        client.pump(&mut display, &mut state);

        assert!(client.state.frames[f1_slot].ready);
        assert_eq!(
            client.state.frames[f1_slot].transforms,
            vec![wl_output::Transform::_90]
        );
        let px = read_shm_pixel(&mut shm_file, 160, 4, 4);
        assert_eq!(px[3], 0xff, "Xrgb8888 padding byte must be forced to 0xff");
        f1.destroy();

        // Switch to Rotate180: physical 160x120 -> logical 160x120.
        // Logical (20, 30) -> physical ((1 - 20/160)*160, (1 - 30/120)*120) = (140, 90).
        let mut rot180 = state.primary_output().expect("primary").info.clone();
        rot180.transform = 2; // OutputTransform::Rotate180
        state
            .reconfigure_output(output_id, rot180)
            .expect("reconfigure output to Rotate180");
        state.apply_pointer_motion((20.0, 30.0).into(), 20);
        client.pump(&mut display, &mut state);
        assert_eq!(
            client.state.cursors[cur_slot].positions.last().copied(),
            Some((140, 90)),
            "Rotate180 cursor position must match transformed physical framebuffer space"
        );

        let f2_slot = client.state.alloc_frame_slot();
        let f2 = sess.create_frame(&qh, f2_slot);
        f2.attach_buffer(&buf);
        f2.capture();
        client.pump(&mut display, &mut state);
        state.process_headless_captures();
        client.pump(&mut display, &mut state);
        assert!(client.state.frames[f2_slot].ready);
        assert_eq!(
            client.state.frames[f2_slot].transforms,
            vec![wl_output::Transform::_180]
        );
    }

    #[test]
    fn off_workspace_and_overview_toplevel_capture_uses_full_desired_pose() {
        let out_w = 240_u32;
        let out_h = 160_u32;
        let (mut display, mut state) = init_test_compositor(out_w as i32, out_h as i32);

        let mut app = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let a_qh = app.queue.handle();
        let surf = app
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&a_qh, ());
        let xdg_s = app
            .state
            .wm_base
            .clone()
            .expect("wm_base")
            .get_xdg_surface(&surf, &a_qh, ());
        let tl = xdg_s.get_toplevel(&a_qh, ());
        tl.set_title("off-ws-green".to_owned());
        surf.commit();
        app.pump(&mut display, &mut state);

        let app_shm = app.state.shm.clone().expect("wl_shm");
        let (_f, _p, win_buf) = create_shm_buffer(
            &app_shm,
            &a_qh,
            120,
            90,
            wl_shm::Format::Argb8888,
            [0, 235, 0, 255],
        );
        surf.attach(Some(&win_buf), 0, 0);
        surf.damage_buffer(0, 0, 120, 90);
        surf.commit();
        app.pump(&mut display, &mut state);

        let win_id = *state.windows.keys().next().expect("window id");
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(20.0, 20.0, 120.0, 90.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Switch away to workspace 2 so Window A is off-workspace (and hidden in visual_pose).
        state.dispatch(Action::SwitchWorkspace(2));
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        let mut cap = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let c_qh = cap.queue.handle();
        let handle = cap
            .state
            .foreign_handles
            .iter()
            .find(|r| r.title == "off-ws-green")
            .and_then(|r| r.handle.clone())
            .expect("foreign handle");
        let src = cap
            .state
            .toplevel_source_mgr
            .clone()
            .expect("tl_src_mgr")
            .create_source(&handle, &c_qh, ());
        let mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
        let shm = cap.state.shm.clone().expect("wl_shm");

        let sess_slot = cap.state.alloc_session_slot();
        let sess = mgr.create_session(
            &src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &c_qh,
            sess_slot,
        );
        cap.pump(&mut display, &mut state);
        assert_eq!(
            cap.state.sessions[sess_slot].sizes,
            vec![(120, 90)],
            "off-workspace toplevel capture must report full desired_pose dimensions"
        );

        let (mut cap_file, _pool, cap_buf) =
            create_shm_buffer(&shm, &c_qh, 120, 90, wl_shm::Format::Argb8888, [0; 4]);
        let f_slot = cap.state.alloc_frame_slot();
        let frame = sess.create_frame(&c_qh, f_slot);
        frame.attach_buffer(&cap_buf);
        frame.capture();
        cap.pump(&mut display, &mut state);

        let ctx = VulkanHostContext::new().expect("VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
        state.process_wgpu_captures(&mut scene_host, &mut panel_host, None, false);
        cap.pump(&mut display, &mut state);
        assert!(cap.state.frames[f_slot].ready);
        let px = read_shm_pixel(&mut cap_file, 120, 60, 45);
        assert!(
            px[1] > 200 && px[0] < 40 && px[2] < 40 && px[3] == 255,
            "off-workspace toplevel capture must render full green window pixels, got {px:?}"
        );
        frame.destroy();

        // Also switch back to workspace 1 and toggle Overview (shrunk visual scale) ->
        // isolated toplevel capture must STILL keep full (120, 90) dimensions!
        state.dispatch(Action::SwitchWorkspace(1));
        state.dispatch(Action::ToggleOverview);
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        let geom = resolve_target_geometry(&state, &CaptureSourceTarget::Toplevel(win_id))
            .expect("resolved geometry in overview");
        assert_eq!(
            (geom.crop.width, geom.crop.height),
            (120, 90),
            "overview-scaled window must still resolve full unscaled desired_pose dimensions"
        );
    }

    #[test]
    fn parked_frame_completes_after_session_destroy_and_wakes_on_shell_panel_commit() {
        let (mut display, mut state) = init_test_compositor(160, 120);

        let mut cap = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let c_qh = cap.queue.handle();
        let src = cap
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&cap.state.outputs[0], &c_qh, ());
        let mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
        let shm = cap.state.shm.clone().expect("wl_shm");

        let sess_slot = cap.state.alloc_session_slot();
        let sess = mgr.create_session(
            &src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &c_qh,
            sess_slot,
        );
        cap.pump(&mut display, &mut state);

        // Deliver frame 1 so the session becomes clean (`dirty == false`, `has_delivered_frame == true`).
        let (_f1, _p1, buf1) =
            create_shm_buffer(&shm, &c_qh, 160, 120, wl_shm::Format::Argb8888, [0; 4]);
        let f1_slot = cap.state.alloc_frame_slot();
        let f1 = sess.create_frame(&c_qh, f1_slot);
        f1.attach_buffer(&buf1);
        f1.capture();
        cap.pump(&mut display, &mut state);
        state.process_headless_captures();
        cap.pump(&mut display, &mut state);
        assert!(cap.state.frames[f1_slot].ready);
        f1.destroy();

        // Park frame 2 and immediately destroy the parent session object before damage arrives!
        let f2_slot = cap.state.alloc_frame_slot();
        let f2 = sess.create_frame(&c_qh, f2_slot);
        f2.attach_buffer(&buf1);
        f2.capture();
        sess.destroy();
        cap.pump(&mut display, &mut state);

        assert!(!state.has_active_image_copy_captures());
        assert!(state.image_capture.has_in_flight_frames());
        assert!(state.image_capture.has_damage_tracking_sessions());
        assert!(!state.has_due_image_copy_captures());

        // Mount & commit a visible non-capture-UI `kylver-shell` panel -> must wake the parked
        // frame even though the parent session resource was already destroyed!
        let mut shell = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::trusted_shell()),
        );
        let s_qh = shell.queue.handle();
        let panel_surf = shell
            .state
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&s_qh, ());
        let panel = shell
            .state
            .shell_mgr
            .clone()
            .expect("shell_mgr")
            .create_panel(
                &panel_surf,
                None,
                PanelRole::Bar,
                PanelLayer::Top,
                "status-bar".to_owned(),
                &s_qh,
                (),
            );
        panel.set_geometry(0, 0, 160, 24);
        panel.set_visible(1);
        panel.commit_frame(0, 1, 0, 0, 0, 2048, 1, 0, 255, 0);
        shell.pump(&mut display, &mut state);

        assert!(
            state.has_due_image_copy_captures(),
            "visible shell panel commit must wake parked frame even after session.destroy()"
        );
        state.process_headless_captures();
        cap.pump(&mut display, &mut state);
        assert!(
            cap.state.frames[f2_slot].ready,
            "parked frame must complete cleanly after session.destroy() once damage arrives"
        );
        f2.destroy();
        cap.pump(&mut display, &mut state);
        assert!(!state.image_capture.has_in_flight_frames());
        assert!(state.image_capture.sessions.is_empty());
    }

    #[test]
    fn stale_output_capture_source_stops_sessions_after_output_enters_mirror_mode() {
        let (mut display, mut state) = init_test_compositor(160, 120);
        let primary_name = state
            .primary_output()
            .expect("primary output")
            .info
            .name
            .clone();
        let second_id = state.add_output(kylver_protocol::ipc::OutputSummary {
            name: "DP-2".to_owned(),
            width: 128,
            height: 96,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 160,
            y: 0,
            enabled: true,
            ..kylver_protocol::ipc::OutputSummary::default()
        });

        let mut cap = ConnectedTestClient::connect(
            &mut display,
            &mut state,
            Arc::new(ClientState::default()),
        );
        let cap_qh = cap.queue.handle();
        let copy_mgr = cap.state.copy_mgr.clone().expect("copy_mgr");
        let ptr = cap.state.pointer.clone().expect("wl_pointer");

        // Create an `ext_image_capture_source_v1` and an active session for DP-2 BEFORE it
        // transitions into mirror mode.
        let second_wl_output = cap.state.outputs[1].clone();
        let stale_src = cap
            .state
            .output_source_mgr
            .clone()
            .expect("out_src_mgr")
            .create_source(&second_wl_output, &cap_qh, ());
        let active_slot = cap.state.alloc_session_slot();
        let _active_sess = copy_mgr.create_session(
            &stale_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            active_slot,
        );
        cap.pump(&mut display, &mut state);
        assert!(
            !cap.state.sessions[active_slot].stopped,
            "session on independent DP-2 must be active before mirroring"
        );

        // Transition DP-2 into mirror mode targeting the primary output.
        let mut mirrored_dp2 = state.outputs.get(second_id).expect("DP-2").info.clone();
        mirrored_dp2.mirror_of = Some(primary_name);
        state
            .reconfigure_output(second_id, mirrored_dp2)
            .expect("mirror DP-2 onto primary");
        cap.pump(&mut display, &mut state);

        assert!(
            cap.state.sessions[active_slot].stopped,
            "active capture session on DP-2 must receive stopped() when DP-2 enters mirror mode"
        );
        assert!(
            !state.has_due_image_copy_captures_for_output(second_id),
            "mirrored output must never report due image-copy captures"
        );

        // Using the pre-existing `ext_image_capture_source_v1` to create a new capture session
        // or cursor session after DP-2 entered mirror mode must reject the mirrored target
        // immediately (`stopped()` on capture sessions and zero active cursor sessions).
        let stale_sess_slot = cap.state.alloc_session_slot();
        let _stale_sess = copy_mgr.create_session(
            &stale_src,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            stale_sess_slot,
        );
        let stale_cursor_slot = cap.state.alloc_cursor_slot();
        let stale_cursor_sess =
            copy_mgr.create_pointer_cursor_session(&stale_src, &ptr, &cap_qh, stale_cursor_slot);
        let stale_cursor_inner_slot = cap.state.alloc_session_slot();
        let _stale_cursor_inner =
            stale_cursor_sess.get_capture_session(&cap_qh, stale_cursor_inner_slot);
        cap.pump(&mut display, &mut state);

        assert!(
            cap.state.sessions[stale_sess_slot].stopped,
            "create_session on stale source for mirrored output must immediately emit stopped()"
        );
        assert_eq!(
            state.image_capture.active_cursor_session_count(),
            0,
            "create_pointer_cursor_session on stale source for mirrored output must not register an active cursor session"
        );
        assert!(
            cap.state.sessions[stale_cursor_inner_slot].stopped,
            "cursor session inner capture session on stale source for mirrored output must immediately emit stopped()"
        );
    }
}
