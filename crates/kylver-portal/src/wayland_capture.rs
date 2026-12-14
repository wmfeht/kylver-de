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
    io::{self, Cursor},
    os::fd::OwnedFd,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use image::{ImageFormat, RgbaImage, imageops};
use rustix::{
    event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll},
    io::{Errno, read as rustix_read, write as rustix_write},
};
use thiserror::Error;
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout as tokio_timeout,
};
use tracing::{debug, warn};
use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum,
    backend::{ReadEventsGuard, WaylandError},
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
    compute_frame_geometry, decode_dmabuf_dev_t, decode_dmabuf_modifiers,
};

/// Maximum width in pixels for downscaled ScreenCast source-picker thumbnails.
pub const THUMBNAIL_MAX_WIDTH: u32 = 320;

/// Maximum height in pixels for downscaled ScreenCast source-picker thumbnails.
pub const THUMBNAIL_MAX_HEIGHT: u32 = 180;

/// Default timeout applied to [`WaylandCaptureClient::capture_snapshot`].
pub const DEFAULT_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);

/// Backoff delay before retrying continuous capture after `FailureReason::Unknown` (for example,
/// while the desktop session is locked) so streaming resumes automatically on unlock without
/// spinning.
pub const UNKNOWN_FAILURE_RETRY_BACKOFF: Duration = Duration::from_millis(300);

/// Maximum consecutive `BufferConstraints` retries allowed for a one-shot snapshot capture.
const MAX_SNAPSHOT_RETRIES: u8 = 2;

/// XDG Desktop Portal ScreenCast cursor rendering mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CursorMode {
    /// Cursor is omitted from captured video frames (`portal bit 1`).
    Hidden = 1,
    /// Cursor is composited directly into captured video frames (`portal bit 2`).
    Embedded = 2,
    /// Cursor position, hotspot, and sprite are delivered separately as metadata (`portal bit 4`).
    Metadata = 4,
}

impl CursorMode {
    /// Parses an XDG Desktop Portal `cursor_mode` bit value (`1`, `2`, or `4`).
    #[must_use]
    pub const fn from_portal_bits(bits: u32) -> Option<Self> {
        match bits {
            1 => Some(Self::Hidden),
            2 => Some(Self::Embedded),
            4 => Some(Self::Metadata),
            _ => None,
        }
    }

    /// Returns the XDG Desktop Portal `cursor_mode` bitmask value (`1`, `2`, or `4`).
    #[must_use]
    pub const fn to_portal_bits(self) -> u32 {
        self as u32
    }

    /// Maps this cursor mode to the corresponding `ext_image_copy_capture_manager_v1::Options`.
    #[must_use]
    pub fn to_capture_options(self) -> CaptureOptions {
        match self {
            Self::Embedded => CaptureOptions::PaintCursors,
            Self::Hidden | Self::Metadata => CaptureOptions::empty(),
        }
    }

    /// Returns `true` when this mode requires a separate `ext_image_copy_capture_cursor_session_v1`.
    #[must_use]
    pub const fn uses_cursor_session(self) -> bool {
        matches!(self, Self::Metadata)
    }
}

/// Target surface or monitor selected for one-shot or continuous capture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CaptureTarget {
    /// Captures a connected Wayland output identified by its connector name (e.g. `"DP-1"`).
    Output(String),
    /// Captures an isolated open window identified by its `ext_foreign_toplevel_handle_v1`
    /// `identifier`.
    Toplevel(String),
}

/// Reason a continuous capture session terminated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Explicitly stopped by caller command.
    Requested,
    /// Compositor emitted `ext_image_copy_capture_session_v1::stopped` (window closed or output
    /// unplugged).
    CompositorStopped,
    /// Wayland display connection closed or worker thread shut down.
    Disconnected,
    /// Required Wayland global or target was unavailable when starting.
    TargetUnavailable,
}

/// Rectangular damage region reported by `ext_image_copy_capture_frame_v1::damage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageRect {
    /// Horizontal offset in pixels.
    pub x: i32,
    /// Vertical offset in pixels.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

/// Live snapshot of a connected Wayland output maintained by [`CaptureCatalog`].
#[derive(Debug, Clone)]
pub struct OutputCatalogEntry {
    /// Registry global ID of this `wl_output`.
    pub global_id: u32,
    /// Connector/output name reported by `wl_output::name` or `zxdg_output_v1::name`.
    pub connector_name: String,
    /// Human-readable output description reported by `wl_output::description`.
    pub description: String,
    /// Logical X coordinate in compositor desktop space.
    pub logical_x: i32,
    /// Logical Y coordinate in compositor desktop space.
    pub logical_y: i32,
    /// Logical width in compositor desktop space.
    pub logical_width: i32,
    /// Logical height in compositor desktop space.
    pub logical_height: i32,
    /// Active physical mode width in pixels.
    pub mode_width: i32,
    /// Active physical mode height in pixels.
    pub mode_height: i32,
    /// Active physical mode refresh rate in millihertz (e.g. `60000` for 60 Hz).
    pub refresh_mhz: i32,
    /// Integer scale factor reported by `wl_output::scale`.
    pub scale: i32,
    /// Output buffer transform reported by `wl_output::geometry`.
    pub transform: wl_output::Transform,
    /// Live `wl_output` proxy when populated from a Wayland connection.
    pub wl_output: Option<WlOutput>,
}

impl OutputCatalogEntry {
    /// Returns the active refresh rate rounded to the nearest whole hertz, defaulting to `60`
    /// when unreported.
    #[must_use]
    pub fn refresh_hz(&self) -> u32 {
        if self.refresh_mhz <= 0 {
            60
        } else {
            u32::try_from(self.refresh_mhz.saturating_add(500) / 1000)
                .unwrap_or(60)
                .max(1)
        }
    }
}

/// Live snapshot of an open toplevel window maintained by [`CaptureCatalog`].
#[derive(Debug, Clone)]
pub struct ToplevelCatalogEntry {
    /// Stable compositor-assigned identifier from `ext_foreign_toplevel_handle_v1::identifier`.
    pub identifier: String,
    /// Application ID (`app_id`) from `ext_foreign_toplevel_handle_v1::app_id`.
    pub app_id: String,
    /// Window title from `ext_foreign_toplevel_handle_v1::title`.
    pub title: String,
    /// Live `ext_foreign_toplevel_handle_v1` proxy when populated from a Wayland connection.
    pub handle: Option<ExtForeignToplevelHandleV1>,
}

/// Thread-safe snapshot catalog of connected outputs and open toplevel windows.
#[derive(Debug, Default, Clone)]
pub struct CaptureCatalog {
    outputs: HashMap<u32, OutputCatalogEntry>,
    toplevels: HashMap<String, ToplevelCatalogEntry>,
}

impl CaptureCatalog {
    /// Creates an empty [`CaptureCatalog`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates a connected output entry keyed by its registry `global_id`.
    pub fn upsert_output(&mut self, entry: OutputCatalogEntry) {
        self.outputs.insert(entry.global_id, entry);
    }

    /// Removes an output entry when `wl_registry::global_remove` fires.
    pub fn remove_output_by_global(&mut self, global_id: u32) -> Option<OutputCatalogEntry> {
        self.outputs.remove(&global_id)
    }

    /// Returns all currently connected outputs sorted deterministically by `connector_name` then
    /// `global_id`.
    #[must_use]
    pub fn outputs(&self) -> Vec<OutputCatalogEntry> {
        let mut list: Vec<OutputCatalogEntry> = self.outputs.values().cloned().collect();
        list.sort_by(|a, b| {
            a.connector_name
                .cmp(&b.connector_name)
                .then_with(|| a.global_id.cmp(&b.global_id))
        });
        list
    }

    /// Finds a connected output by its `connector_name`.
    #[must_use]
    pub fn output_by_name(&self, name: &str) -> Option<OutputCatalogEntry> {
        self.outputs
            .values()
            .find(|entry| entry.connector_name == name)
            .cloned()
    }

    /// Inserts or updates an open toplevel window keyed by its `identifier`.
    pub fn upsert_toplevel(&mut self, entry: ToplevelCatalogEntry) {
        self.toplevels.insert(entry.identifier.clone(), entry);
    }

    /// Removes an open toplevel window when `ext_foreign_toplevel_handle_v1::closed` fires.
    pub fn remove_toplevel(&mut self, identifier: &str) -> Option<ToplevelCatalogEntry> {
        self.toplevels.remove(identifier)
    }

    /// Returns all currently open toplevel windows sorted deterministically by `app_id`, `title`,
    /// then `identifier`.
    #[must_use]
    pub fn toplevels(&self) -> Vec<ToplevelCatalogEntry> {
        let mut list: Vec<ToplevelCatalogEntry> = self.toplevels.values().cloned().collect();
        list.sort_by(|a, b| {
            a.app_id
                .cmp(&b.app_id)
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.identifier.cmp(&b.identifier))
        });
        list
    }

    /// Finds an open toplevel window by its stable `identifier`.
    #[must_use]
    pub fn toplevel_by_identifier(&self, identifier: &str) -> Option<ToplevelCatalogEntry> {
        self.toplevels.get(identifier).cloned()
    }
}

/// Captured tightly-packed `RGBA8` image returned by one-shot snapshots and thumbnail helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Tightly packed `RGBA8` (`[R, G, B, A]`) pixel buffer of length `width * height * 4`.
    pub rgba8: Vec<u8>,
}

impl CapturedImage {
    /// Validates dimensions and wraps tightly packed `RGBA8` pixel data.
    pub fn new(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self, CaptureError> {
        let geom = compute_frame_geometry(width, height, PixelFormat::Abgr8888)?;
        if rgba8.len() != geom.byte_size {
            return Err(CaptureError::InvalidImageBuffer {
                expected: geom.byte_size,
                actual: rgba8.len(),
            });
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }

    /// Converts this captured image into an [`image::RgbaImage`].
    pub fn to_rgba_image(&self) -> Result<RgbaImage, CaptureError> {
        RgbaImage::from_raw(self.width, self.height, self.rgba8.clone()).ok_or_else(|| {
            CaptureError::InvalidImageBuffer {
                expected: (self.width as usize)
                    .saturating_mul(self.height as usize)
                    .saturating_mul(4),
                actual: self.rgba8.len(),
            }
        })
    }

    /// Downscales this image to fit within `(max_width, max_height)` while strictly preserving
    /// aspect ratio and never upscaling images already smaller than the target box.
    pub fn downscale_thumbnail(
        &self,
        max_width: u32,
        max_height: u32,
    ) -> Result<Self, CaptureError> {
        let (target_w, target_h) =
            compute_aspect_fit_dimensions(self.width, self.height, max_width, max_height)?;
        if target_w == self.width && target_h == self.height {
            return Ok(self.clone());
        }
        let rgba_img = self.to_rgba_image()?;
        let resized = imageops::resize(
            &rgba_img,
            target_w,
            target_h,
            imageops::FilterType::Triangle,
        );
        Ok(Self {
            width: target_w,
            height: target_h,
            rgba8: resized.into_raw(),
        })
    }

    /// Downscales this image to a ScreenCast source-picker thumbnail fitting within `320×180`.
    pub fn to_picker_thumbnail(&self) -> Result<Self, CaptureError> {
        self.downscale_thumbnail(THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
    }

    /// Encodes this image into PNG bytes.
    pub fn encode_png(&self) -> Result<Vec<u8>, CaptureError> {
        let img = self.to_rgba_image()?;
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png)
            .map_err(|err| CaptureError::ImageEncode(err.to_string()))?;
        Ok(out.into_inner())
    }
}

/// Computes aspect-preserving target dimensions that fit within `(max_width, max_height)` without
/// upscaling.
pub fn compute_aspect_fit_dimensions(
    src_width: u32,
    src_height: u32,
    max_width: u32,
    max_height: u32,
) -> Result<(u32, u32), CaptureError> {
    if src_width == 0 || src_height == 0 || max_width == 0 || max_height == 0 {
        return Err(CaptureError::InvalidDimensions {
            width: src_width,
            height: src_height,
        });
    }
    if src_width <= max_width && src_height <= max_height {
        return Ok((src_width, src_height));
    }

    let w_scaled = u64::from(src_width).saturating_mul(u64::from(max_height));
    let h_scaled = u64::from(src_height).saturating_mul(u64::from(max_width));

    let (target_w, target_h) = if h_scaled <= w_scaled {
        // Width-limited: set width = max_width, scale height proportionally.
        let numerator = u64::from(src_height)
            .saturating_mul(u64::from(max_width))
            .saturating_add(u64::from(src_width) / 2);
        let h = (numerator / u64::from(src_width)).max(1);
        (
            max_width,
            u32::try_from(h).unwrap_or(max_height).min(max_height),
        )
    } else {
        // Height-limited: set height = max_height, scale width proportionally.
        let numerator = u64::from(src_width)
            .saturating_mul(u64::from(max_height))
            .saturating_add(u64::from(src_height) / 2);
        let w = (numerator / u64::from(src_height)).max(1);
        (
            u32::try_from(w).unwrap_or(max_width).min(max_width),
            max_height,
        )
    };

    Ok((target_w.max(1), target_h.max(1)))
}

/// Buffer constraints advertised by an `ext_image_copy_capture_session_v1` `done` batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConstraints {
    /// Required frame width in pixels.
    pub width: u32,
    /// Required frame height in pixels.
    pub height: u32,
    /// Compositor-supported `wl_shm` pixel formats.
    pub shm_formats: Vec<wl_shm::Format>,
    /// Optional DRM device `dev_t` for DMA-BUF capture.
    pub dmabuf_device: Option<u64>,
    /// Compositor-supported DMA-BUF FourCC + modifier offers.
    pub dmabuf_formats: Vec<DmabufFormatOffer>,
}

/// Latest cursor metadata snapshot tracked by a `CursorMode::Metadata` cursor session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorState {
    /// Whether the pointer is currently inside the capture target.
    pub visible: bool,
    /// Pointer X position relative to the capture target in pixels.
    pub x: i32,
    /// Pointer Y position relative to the capture target in pixels.
    pub y: i32,
    /// Cursor hotspot X offset in pixels.
    pub hotspot_x: i32,
    /// Cursor hotspot Y offset in pixels.
    pub hotspot_y: i32,
    /// Cursor sprite width in pixels (when bitmap bytes are present).
    pub bitmap_width: u32,
    /// Cursor sprite height in pixels (when bitmap bytes are present).
    pub bitmap_height: u32,
    /// Cursor sprite row stride in bytes.
    pub bitmap_stride: u32,
    /// Pixel format of `bitmap_bytes`.
    pub bitmap_format: PixelFormat,
    /// Raw cursor sprite pixels in `bitmap_format` layout, if captured.
    pub bitmap_bytes: Option<Vec<u8>>,
    /// Monotonic generation incremented whenever the cursor bitmap changes.
    pub generation: u64,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            visible: false,
            x: 0,
            y: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            bitmap_width: 0,
            bitmap_height: 0,
            bitmap_stride: 0,
            bitmap_format: PixelFormat::Argb8888,
            bitmap_bytes: None,
            generation: 0,
        }
    }
}

/// Captured video frame delivered by a continuous `ext-image-copy-capture-v1` session.
#[derive(Debug)]
pub struct CapturedFrame {
    /// Capture session ID that produced this frame.
    pub session_id: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Row stride in bytes.
    pub stride: u32,
    /// Pixel format of the frame memory.
    pub format: PixelFormat,
    /// `CLOEXEC`-duplicated `memfd` pointing directly to the captured buffer slot (zero memcpy).
    pub memfd: OwnedFd,
    /// Total valid byte size of `memfd`.
    pub byte_size: usize,
    /// Pool slot index currently marked [`crate::dmabuf_pool::BufferSlotState::QueuedInPipeWire`].
    pub slot_index: usize,
    /// Pool generation counter matching [`ShmBufferPool::generation`].
    pub pool_generation: u64,
    /// Output buffer transform reported by the compositor.
    pub transform: wl_output::Transform,
    /// Frame damage rectangles reported by the compositor.
    pub damage: Vec<DamageRect>,
    /// Monotonic presentation timestamp in nanoseconds, if reported by the compositor.
    pub presentation_time_ns: Option<u64>,
    /// Latest cursor metadata snapshot when running in [`CursorMode::Metadata`].
    pub cursor: Option<CursorState>,
}

/// Asynchronous lifecycle and frame events emitted by a continuous capture session.
#[derive(Debug)]
pub enum CaptureSessionEvent {
    /// Initial or resized buffer constraints committed by `ext_image_copy_capture_session_v1::done`.
    ConstraintsChanged(SessionConstraints),
    /// A new video frame has been captured into a buffer slot and is ready for PipeWire delivery.
    FrameReady(CapturedFrame),
    /// Cursor position, visibility, hotspot, or bitmap changed (`CursorMode::Metadata`).
    CursorUpdated(CursorState),
    /// Capture session terminated cleanly or because the target disappeared.
    Stopped {
        /// Reason the session stopped.
        reason: StopReason,
    },
}

/// Typed commands sent to the `kylver-pw-wl` worker thread to control continuous capture sessions.
#[derive(Debug)]
pub enum CaptureSessionCommand {
    /// Starts a new continuous capture session for `target`.
    Start {
        /// Unique caller-assigned session identifier.
        session_id: u64,
        /// Output or toplevel window to capture.
        target: CaptureTarget,
        /// Cursor visibility / embedding / metadata mode.
        cursor_mode: CursorMode,
        /// When `true`, creates the Wayland capture session and emits initial
        /// [`CaptureSessionEvent::ConstraintsChanged`] without requesting any frames until
        /// [`CaptureSessionCommand::Resume`] arrives (`0%` idle GPU overhead while PipeWire is
        /// paused).
        start_paused: bool,
        /// Channel receiving session constraints, captured frames, cursor updates, and stop notice.
        event_tx: mpsc::UnboundedSender<CaptureSessionEvent>,
    },
    /// Pauses frame requests immediately (`0%` idle GPU overhead while PipeWire stream is paused).
    Pause {
        /// Session identifier to pause.
        session_id: u64,
    },
    /// Resumes frame requests when the PipeWire stream enters `Streaming`.
    Resume {
        /// Session identifier to resume.
        session_id: u64,
    },
    /// Returns a buffer slot back to `Free` once PipeWire finishes consuming it.
    ReleaseSlot {
        /// Session identifier owning the buffer pool.
        session_id: u64,
        /// Pool generation counter from [`CapturedFrame::pool_generation`].
        pool_generation: u64,
        /// Slot index from [`CapturedFrame::slot_index`].
        slot_index: usize,
    },
    /// Applies a newly negotiated format from PipeWire `param_changed`.
    UpdateFormat {
        /// Session identifier to update.
        session_id: u64,
        /// Negotiated pixel format and geometry.
        format: NegotiatedFormat,
    },
    /// Stops and destroys the capture session and releases all Wayland/memfd resources.
    Stop {
        /// Session identifier to destroy.
        session_id: u64,
    },
}

/// Errors returned by [`WaylandCaptureClient`] operations.
#[derive(Debug, Error)]
pub enum CaptureError {
    /// Failed to connect to the Wayland display from `WAYLAND_DISPLAY`.
    #[error("failed to connect to Wayland display: {0}")]
    Connect(String),
    /// Failed to spawn or initialize the `kylver-pw-wl` worker thread.
    #[error("failed to start kylver-pw-wl worker thread: {0}")]
    WorkerSpawn(String),
    /// Worker thread has already exited or disconnected from the compositor.
    #[error("kylver-pw-wl worker thread is not running")]
    WorkerStopped,
    /// Required Wayland capture global was not advertised by the compositor.
    #[error("missing required Wayland protocol global: {0}")]
    MissingGlobal(&'static str),
    /// Requested output or toplevel target was not found in the live catalog.
    #[error("capture target not found: {0:?}")]
    TargetNotFound(CaptureTarget),
    /// Capture frame failed or session stopped before completion.
    #[error("Wayland image capture failed: {0}")]
    CaptureFailed(String),
    /// One-shot snapshot capture timed out before the compositor delivered a frame.
    #[error("Wayland snapshot capture timed out after {0:?}")]
    Timeout(Duration),
    /// One-shot snapshot capture was cancelled by the caller before completion.
    #[error("Wayland snapshot capture was cancelled")]
    Cancelled,
    /// Buffer pool or geometry calculation failed.
    #[error("buffer pool error: {0}")]
    Pool(#[from] PoolError),
    /// Provided raw RGBA buffer did not match declared image dimensions.
    #[error("invalid RGBA image buffer length: expected {expected} bytes, got {actual}")]
    InvalidImageBuffer {
        /// Expected tightly-packed RGBA8 byte length.
        expected: usize,
        /// Actual provided byte length.
        actual: usize,
    },
    /// Zero dimensions passed to thumbnail scaling helper.
    #[error("invalid image dimensions {width}x{height}")]
    InvalidDimensions {
        /// Image width.
        width: u32,
        /// Image height.
        height: u32,
    },
    /// PNG encoding failed.
    #[error("failed to encode captured image: {0}")]
    ImageEncode(String),
}

#[derive(Clone, Debug)]
struct WorkerCommandSender {
    tx: mpsc::UnboundedSender<WorkerCommand>,
    wakeup: Arc<OwnedFd>,
}

impl WorkerCommandSender {
    fn send(&self, cmd: WorkerCommand) -> Result<(), CaptureError> {
        self.tx.send(cmd).map_err(|_| CaptureError::WorkerStopped)?;
        signal_eventfd(&self.wakeup);
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// Thread-safe handle to the background `kylver-pw-wl` Wayland capture client worker.
#[derive(Debug)]
pub struct WaylandCaptureClient {
    catalog: Arc<RwLock<CaptureCatalog>>,
    cmd_tx: WorkerCommandSender,
    alive: Arc<AtomicBool>,
    #[cfg(test)]
    poll_iterations: Arc<AtomicU64>,
    next_session_id: AtomicU64,
    next_snapshot_id: AtomicU64,
    worker: Mutex<Option<JoinHandle<()>>>,
}

struct SnapshotCancelGuard {
    snapshot_id: u64,
    cmd_tx: WorkerCommandSender,
    armed: bool,
}

impl SnapshotCancelGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SnapshotCancelGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.cmd_tx.send(WorkerCommand::CancelSnapshot {
                snapshot_id: self.snapshot_id,
            });
        }
    }
}

impl WaylandCaptureClient {
    /// Connects to the active Wayland compositor (`WAYLAND_DISPLAY`), performs an initial registry
    /// roundtrip to populate outputs and toplevels, and starts the `kylver-pw-wl` worker thread.
    pub fn connect() -> Result<Self, CaptureError> {
        let conn =
            Connection::connect_to_env().map_err(|err| CaptureError::Connect(err.to_string()))?;
        Self::connect_with_connection(conn)
    }

    /// Starts the `kylver-pw-wl` worker thread over an already established Wayland [`Connection`].
    pub fn connect_with_connection(conn: Connection) -> Result<Self, CaptureError> {
        let wakeup_fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(|err| CaptureError::WorkerSpawn(format!("eventfd failed: {err}")))?;
        let wakeup = Arc::new(wakeup_fd);
        let catalog = Arc::new(RwLock::new(CaptureCatalog::new()));
        let alive = Arc::new(AtomicBool::new(true));
        #[cfg(test)]
        let poll_iterations = Arc::new(AtomicU64::new(0));
        let (raw_tx, cmd_rx) = mpsc::unbounded_channel();
        let cmd_tx = WorkerCommandSender {
            tx: raw_tx,
            wakeup: Arc::clone(&wakeup),
        };
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), CaptureError>>(1);
        let worker_catalog = Arc::clone(&catalog);
        let worker_alive = Arc::clone(&alive);
        #[cfg(test)]
        let worker_iterations = Arc::clone(&poll_iterations);

        let handle = thread::Builder::new()
            .name("kylver-pw-wl".to_owned())
            .spawn(move || {
                run_wayland_worker(
                    conn,
                    worker_catalog,
                    cmd_rx,
                    wakeup,
                    worker_alive,
                    #[cfg(test)]
                    worker_iterations,
                    ready_tx,
                );
            })
            .map_err(|err| CaptureError::WorkerSpawn(err.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                catalog,
                cmd_tx,
                alive,
                #[cfg(test)]
                poll_iterations,
                next_session_id: AtomicU64::new(1),
                next_snapshot_id: AtomicU64::new(1),
                worker: Mutex::new(Some(handle)),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(CaptureError::WorkerStopped)
            }
        }
    }

    /// Returns `true` while the background `kylver-pw-wl` worker thread is still running and
    /// connected to the Wayland compositor.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.cmd_tx.is_closed()
    }

    #[cfg(test)]
    pub(crate) fn poll_iterations(&self) -> u64 {
        self.poll_iterations.load(Ordering::Relaxed)
    }

    /// Returns a cloned snapshot of the live output and toplevel catalog.
    #[must_use]
    pub fn catalog(&self) -> CaptureCatalog {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns all currently connected Wayland outputs.
    #[must_use]
    pub fn outputs(&self) -> Vec<OutputCatalogEntry> {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outputs()
    }

    /// Returns all currently open Wayland/XWayland toplevel windows.
    #[must_use]
    pub fn toplevels(&self) -> Vec<ToplevelCatalogEntry> {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .toplevels()
    }

    /// Allocates a fresh unique session identifier for [`CaptureSessionCommand::Start`].
    #[must_use]
    pub fn allocate_session_id(&self) -> u64 {
        self.next_session_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Captures a single one-shot RGBA8 image of `target` (used for `Screenshot` and source-picker
    /// thumbnails) with [`DEFAULT_SNAPSHOT_TIMEOUT`], tearing down all Wayland and `memfd`
    /// resources immediately on completion, timeout, or future cancellation.
    pub async fn capture_snapshot(
        &self,
        target: CaptureTarget,
        include_cursor: bool,
    ) -> Result<CapturedImage, CaptureError> {
        self.capture_snapshot_with_timeout(target, include_cursor, DEFAULT_SNAPSHOT_TIMEOUT)
            .await
    }

    /// Captures a single one-shot RGBA8 image of `target` bounded by `timeout`, guaranteeing
    /// immediate worker-side session teardown if the future times out or is dropped.
    pub async fn capture_snapshot_with_timeout(
        &self,
        target: CaptureTarget,
        include_cursor: bool,
        timeout: Duration,
    ) -> Result<CapturedImage, CaptureError> {
        let snapshot_id = self.next_snapshot_id.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(WorkerCommand::Snapshot {
                snapshot_id,
                target,
                include_cursor,
                reply_tx,
            })
            .map_err(|_| CaptureError::WorkerStopped)?;

        let mut cancel_guard = SnapshotCancelGuard {
            snapshot_id,
            cmd_tx: self.cmd_tx.clone(),
            armed: true,
        };

        match tokio_timeout(timeout, reply_rx).await {
            Ok(Ok(res)) => {
                cancel_guard.disarm();
                res
            }
            Ok(Err(_)) => {
                cancel_guard.disarm();
                Err(CaptureError::WorkerStopped)
            }
            Err(_) => {
                // Dropping `cancel_guard` sends `WorkerCommand::CancelSnapshot` to tear down the
                // compositor session and memfd pool cleanly.
                Err(CaptureError::Timeout(timeout))
            }
        }
    }

    /// Convenience helper that starts a continuous capture session and returns its assigned
    /// `(session_id, event_rx)`.
    pub fn start_session(
        &self,
        target: CaptureTarget,
        cursor_mode: CursorMode,
        start_paused: bool,
    ) -> Result<(u64, mpsc::UnboundedReceiver<CaptureSessionEvent>), CaptureError> {
        let session_id = self.allocate_session_id();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        self.send_session_command(CaptureSessionCommand::Start {
            session_id,
            target,
            cursor_mode,
            start_paused,
            event_tx,
        })?;
        Ok((session_id, event_rx))
    }

    /// Dispatches a [`CaptureSessionCommand`] to the `kylver-pw-wl` worker thread.
    pub fn send_session_command(&self, cmd: CaptureSessionCommand) -> Result<(), CaptureError> {
        self.cmd_tx.send(WorkerCommand::Session(cmd))
    }

    /// Signals the `kylver-pw-wl` worker thread to tear down all active sessions and exit cleanly.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
        self.alive.store(false, Ordering::Release);
    }
}

impl Drop for WaylandCaptureClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum WorkerCommand {
    Snapshot {
        snapshot_id: u64,
        target: CaptureTarget,
        include_cursor: bool,
        reply_tx: oneshot::Sender<Result<CapturedImage, CaptureError>>,
    },
    CancelSnapshot {
        snapshot_id: u64,
    },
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

impl OutputRecord {
    fn new(global_id: u32, proxy: WlOutput) -> Self {
        Self {
            global_id,
            proxy,
            xdg_output: None,
            connector_name: String::new(),
            description: String::new(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 0,
            logical_height: 0,
            has_xdg_logical_pos: false,
            has_xdg_logical_size: false,
            mode_width: 0,
            mode_height: 0,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
        }
    }

    fn to_catalog_entry(&self) -> OutputCatalogEntry {
        let scale = self.scale.max(1);
        let (derived_w, derived_h) = match self.transform {
            wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270 => {
                (self.mode_height / scale, self.mode_width / scale)
            }
            _ => (self.mode_width / scale, self.mode_height / scale),
        };
        let logical_width = if self.has_xdg_logical_size && self.logical_width > 0 {
            self.logical_width
        } else {
            derived_w
        };
        let logical_height = if self.has_xdg_logical_size && self.logical_height > 0 {
            self.logical_height
        } else {
            derived_h
        };
        let connector_name = if self.connector_name.is_empty() {
            format!("output-{}", self.global_id)
        } else {
            self.connector_name.clone()
        };

        OutputCatalogEntry {
            global_id: self.global_id,
            connector_name,
            description: self.description.clone(),
            logical_x: self.logical_x,
            logical_y: self.logical_y,
            logical_width,
            logical_height,
            mode_width: self.mode_width,
            mode_height: self.mode_height,
            refresh_mhz: self.refresh_mhz,
            scale,
            transform: self.transform,
            wl_output: Some(self.proxy.clone()),
        }
    }

    fn destroy(&mut self) {
        if let Some(xdg) = self.xdg_output.take() {
            xdg.destroy();
        }
        if self.proxy.version() >= 3 {
            self.proxy.release();
        }
    }
}

struct ToplevelRecord {
    handle: ExtForeignToplevelHandleV1,
    identifier: String,
    app_id: String,
    title: String,
}

#[derive(Default)]
struct PendingConstraints {
    width: u32,
    height: u32,
    batch_shm_formats: Vec<wl_shm::Format>,
    batch_dmabuf_device: Option<u64>,
    batch_dmabuf_formats: Vec<DmabufFormatOffer>,
    committed_shm_formats: Vec<wl_shm::Format>,
    committed_dmabuf_device: Option<u64>,
    committed_dmabuf_formats: Vec<DmabufFormatOffer>,
}

impl PendingConstraints {
    fn on_buffer_size(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
    }

    fn on_shm_format(&mut self, format: wl_shm::Format) {
        if !self.batch_shm_formats.contains(&format) {
            self.batch_shm_formats.push(format);
        }
    }

    fn on_dmabuf_device(&mut self, device: Option<u64>) {
        self.batch_dmabuf_device = device;
    }

    fn on_dmabuf_format(&mut self, offer: DmabufFormatOffer) {
        self.batch_dmabuf_formats.push(offer);
    }

    /// Commits the accumulated constraint batch on `ext_image_copy_capture_session_v1::done`,
    /// preserving dimensions and previously committed format lists across partial updates while
    /// resetting per-batch buffers so full re-emissions never accumulate duplicate formats.
    fn commit_done(&mut self) -> SessionConstraints {
        if !self.batch_shm_formats.is_empty() {
            self.committed_shm_formats = std::mem::take(&mut self.batch_shm_formats);
        }
        if self.batch_dmabuf_device.is_some() {
            self.committed_dmabuf_device = self.batch_dmabuf_device.take();
        }
        if !self.batch_dmabuf_formats.is_empty() {
            self.committed_dmabuf_formats = std::mem::take(&mut self.batch_dmabuf_formats);
        }
        SessionConstraints {
            width: self.width,
            height: self.height,
            shm_formats: self.committed_shm_formats.clone(),
            dmabuf_device: self.committed_dmabuf_device,
            dmabuf_formats: self.committed_dmabuf_formats.clone(),
        }
    }
}

struct InFlightFrame {
    proxy: ExtImageCopyCaptureFrameV1,
    slot_index: usize,
    transform: wl_output::Transform,
    damage: Vec<DamageRect>,
    presentation_time_ns: Option<u64>,
}

impl InFlightFrame {
    fn destroy(self) {
        self.proxy.destroy();
    }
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

impl SnapshotCapture {
    fn finish(mut self, result: Result<CapturedImage, CaptureError>) {
        if let Some(frame) = self.in_flight.take() {
            frame.destroy();
        }
        if let Some(mut pool) = self.pool.take() {
            pool.destroy_wayland();
        }
        self.session.destroy();
        self.source.destroy();
        if let Some(tx) = self.reply_tx.take() {
            let _ = tx.send(result);
        }
    }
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

impl CursorCaptureSubsession {
    fn destroy(mut self) {
        if let Some(frame) = self.in_flight.take() {
            frame.destroy();
        }
        if let Some(mut pool) = self.pool.take() {
            pool.destroy_wayland();
        }
        self.inner_session.destroy();
        self.cursor_session.destroy();
    }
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

impl ContinuousCaptureSession {
    fn destroy(mut self, reason: Option<StopReason>) {
        self.stopped = true;
        self.retry_deadline = None;
        if let Some(frame) = self.in_flight.take() {
            frame.destroy();
        }
        if let Some(mut pool) = self.pool.take() {
            pool.destroy_wayland();
        }
        if let Some(cursor) = self.cursor.take() {
            cursor.destroy();
        }
        self.session.destroy();
        self.source.destroy();
        if let Some(stop_reason) = reason {
            let _ = self.event_tx.send(CaptureSessionEvent::Stopped {
                reason: stop_reason,
            });
        }
    }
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

impl CaptureClientState {
    fn new(catalog: Arc<RwLock<CaptureCatalog>>) -> Self {
        Self {
            catalog,
            shm: None,
            dmabuf: None,
            xdg_output_manager: None,
            seat: None,
            pointer: None,
            foreign_list: None,
            output_source_mgr: None,
            toplevel_source_mgr: None,
            capture_mgr: None,
            outputs: HashMap::new(),
            toplevels: Vec::new(),
            snapshots: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    fn publish_output(&self, global_id: u32) {
        if let Some(rec) = self.outputs.get(&global_id) {
            let entry = rec.to_catalog_entry();
            let mut cat = self
                .catalog
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cat.upsert_output(entry);
        }
    }

    fn bind_missing_xdg_outputs(&mut self, qh: &QueueHandle<Self>) {
        let Some(ref xdg_mgr) = self.xdg_output_manager else {
            return;
        };
        for (&global_id, rec) in &mut self.outputs {
            if rec.xdg_output.is_none() {
                rec.xdg_output = Some(xdg_mgr.get_xdg_output(&rec.proxy, qh, global_id));
            }
        }
    }

    fn create_capture_source(
        &self,
        target: &CaptureTarget,
        qh: &QueueHandle<Self>,
    ) -> Result<ExtImageCaptureSourceV1, CaptureError> {
        match target {
            CaptureTarget::Output(name) => {
                let mgr = self
                    .output_source_mgr
                    .as_ref()
                    .ok_or(CaptureError::MissingGlobal(
                        "ext_output_image_capture_source_manager_v1",
                    ))?;
                let output = self
                    .outputs
                    .values()
                    .find(|rec| rec.to_catalog_entry().connector_name == *name)
                    .map(|rec| &rec.proxy)
                    .ok_or_else(|| CaptureError::TargetNotFound(target.clone()))?;
                Ok(mgr.create_source(output, qh, ()))
            }
            CaptureTarget::Toplevel(identifier) => {
                let mgr = self
                    .toplevel_source_mgr
                    .as_ref()
                    .ok_or(CaptureError::MissingGlobal(
                        "ext_foreign_toplevel_image_capture_source_manager_v1",
                    ))?;
                let handle = self
                    .toplevels
                    .iter()
                    .find(|rec| rec.identifier == *identifier)
                    .map(|rec| &rec.handle)
                    .ok_or_else(|| CaptureError::TargetNotFound(target.clone()))?;
                Ok(mgr.create_source(handle, qh, ()))
            }
        }
    }

    fn start_snapshot(
        &mut self,
        snapshot_id: u64,
        target: CaptureTarget,
        include_cursor: bool,
        reply_tx: oneshot::Sender<Result<CapturedImage, CaptureError>>,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(existing) = self.snapshots.remove(&snapshot_id) {
            existing.finish(Err(CaptureError::Cancelled));
        }
        let Some(ref capture_mgr) = self.capture_mgr else {
            let _ = reply_tx.send(Err(CaptureError::MissingGlobal(
                "ext_image_copy_capture_manager_v1",
            )));
            return;
        };
        if self.shm.is_none() {
            let _ = reply_tx.send(Err(CaptureError::MissingGlobal("wl_shm")));
            return;
        }
        let source = match self.create_capture_source(&target, qh) {
            Ok(src) => src,
            Err(err) => {
                let _ = reply_tx.send(Err(err));
                return;
            }
        };

        let options = if include_cursor {
            CaptureOptions::PaintCursors
        } else {
            CaptureOptions::empty()
        };
        let session = capture_mgr.create_session(
            &source,
            options,
            qh,
            SessionDispatchKey::Snapshot(snapshot_id),
        );

        self.snapshots.insert(
            snapshot_id,
            SnapshotCapture {
                source,
                session,
                pending_constraints: PendingConstraints::default(),
                constraints: None,
                pool: None,
                in_flight: None,
                retries: 0,
                reply_tx: Some(reply_tx),
            },
        );
    }

    fn cancel_snapshot(&mut self, snapshot_id: u64) {
        if let Some(snap) = self.snapshots.remove(&snapshot_id) {
            snap.finish(Err(CaptureError::Cancelled));
        }
    }

    fn earliest_retry_deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for session in self.sessions.values() {
            if session.paused || session.stopped {
                continue;
            }
            if let Some(deadline) = session.retry_deadline {
                earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
            }
            if let Some(ref cursor) = session.cursor
                && !cursor.stopped
                && let Some(deadline) = cursor.retry_deadline
            {
                earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
            }
        }
        earliest
    }

    fn fire_due_retries(&mut self, now: Instant, qh: &QueueHandle<Self>) {
        let mut due_content = Vec::new();
        let mut due_cursor = Vec::new();
        for (&session_id, session) in &mut self.sessions {
            if session.paused || session.stopped {
                session.retry_deadline = None;
                if let Some(ref mut cursor) = session.cursor {
                    cursor.retry_deadline = None;
                }
                continue;
            }
            if let Some(deadline) = session.retry_deadline
                && deadline <= now
            {
                session.retry_deadline = None;
                due_content.push(session_id);
            }
            if let Some(ref mut cursor) = session.cursor
                && !cursor.stopped
                && let Some(deadline) = cursor.retry_deadline
                && deadline <= now
            {
                cursor.retry_deadline = None;
                due_cursor.push(session_id);
            }
        }
        for session_id in due_content {
            self.maybe_schedule_continuous_frame(session_id, qh);
        }
        for session_id in due_cursor {
            self.maybe_schedule_cursor_frame(session_id, qh);
        }
    }

    fn handle_session_command(&mut self, cmd: CaptureSessionCommand, qh: &QueueHandle<Self>) {
        match cmd {
            CaptureSessionCommand::Start {
                session_id,
                target,
                cursor_mode,
                start_paused,
                event_tx,
            } => {
                if let Some(existing) = self.sessions.remove(&session_id) {
                    existing.destroy(Some(StopReason::Requested));
                }
                let Some(capture_mgr) = self.capture_mgr.clone() else {
                    let _ = event_tx.send(CaptureSessionEvent::Stopped {
                        reason: StopReason::TargetUnavailable,
                    });
                    return;
                };
                if self.shm.is_none() {
                    let _ = event_tx.send(CaptureSessionEvent::Stopped {
                        reason: StopReason::TargetUnavailable,
                    });
                    return;
                }
                let Ok(source) = self.create_capture_source(&target, qh) else {
                    let _ = event_tx.send(CaptureSessionEvent::Stopped {
                        reason: StopReason::TargetUnavailable,
                    });
                    return;
                };

                let session = capture_mgr.create_session(
                    &source,
                    cursor_mode.to_capture_options(),
                    qh,
                    SessionDispatchKey::Continuous(session_id),
                );

                let cursor = if cursor_mode.uses_cursor_session() {
                    self.pointer.as_ref().map(|pointer| {
                        let cursor_session = capture_mgr
                            .create_pointer_cursor_session(&source, pointer, qh, session_id);
                        let inner_session = cursor_session
                            .get_capture_session(qh, SessionDispatchKey::Cursor(session_id));
                        CursorCaptureSubsession {
                            cursor_session,
                            inner_session,
                            pending_constraints: PendingConstraints::default(),
                            constraints: None,
                            pool: None,
                            in_flight: None,
                            retry_deadline: None,
                            state: CursorState::default(),
                            stopped: false,
                        }
                    })
                } else {
                    None
                };

                self.sessions.insert(
                    session_id,
                    ContinuousCaptureSession {
                        session_id,
                        source,
                        session,
                        cursor,
                        pending_constraints: PendingConstraints::default(),
                        constraints: None,
                        preferred_format: None,
                        pool: None,
                        in_flight: None,
                        retry_deadline: None,
                        paused: start_paused,
                        stopped: false,
                        event_tx,
                    },
                );
            }
            CaptureSessionCommand::Pause { session_id } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.paused = true;
                    session.retry_deadline = None;
                    if let Some(ref mut cursor) = session.cursor {
                        cursor.retry_deadline = None;
                    }
                }
            }
            CaptureSessionCommand::Resume { session_id } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.paused = false;
                    session.retry_deadline = None;
                    if let Some(ref mut cursor) = session.cursor {
                        cursor.retry_deadline = None;
                    }
                }
                self.maybe_schedule_continuous_frame(session_id, qh);
                self.maybe_schedule_cursor_frame(session_id, qh);
            }
            CaptureSessionCommand::ReleaseSlot {
                session_id,
                pool_generation,
                slot_index,
            } => {
                if let Some(session) = self.sessions.get_mut(&session_id)
                    && let Some(ref mut pool) = session.pool
                    && pool.generation() == pool_generation
                {
                    let _ = pool.release_slot(slot_index);
                }
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            CaptureSessionCommand::UpdateFormat { session_id, format } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.preferred_format = Some(format.format);
                    if let Some(ref mut pool) = session.pool
                        && (pool.geometry() != format.geometry || pool.format() != format.format)
                        && session.in_flight.is_none()
                    {
                        let _ = pool.resize(
                            format.geometry.width,
                            format.geometry.height,
                            format.format,
                        );
                    }
                }
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            CaptureSessionCommand::Stop { session_id } => {
                if let Some(session) = self.sessions.remove(&session_id) {
                    session.destroy(Some(StopReason::Requested));
                }
            }
        }
    }

    fn choose_shm_format(
        shm_formats: &[wl_shm::Format],
        preferred: Option<PixelFormat>,
    ) -> Option<PixelFormat> {
        if let Some(pref) = preferred
            && shm_formats.contains(&pref.to_wl_shm())
        {
            return Some(pref);
        }
        PixelFormat::PREFERRED_ORDER
            .into_iter()
            .find(|fmt| shm_formats.contains(&fmt.to_wl_shm()))
    }

    fn schedule_snapshot_frame(&mut self, snapshot_id: u64, qh: &QueueHandle<Self>) {
        let Some(shm) = self.shm.clone() else {
            if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                snap.finish(Err(CaptureError::MissingGlobal("wl_shm")));
            }
            return;
        };
        let Some(snap) = self.snapshots.get_mut(&snapshot_id) else {
            return;
        };
        if snap.in_flight.is_some() {
            return;
        }
        let Some(ref constraints) = snap.constraints else {
            return;
        };
        let width = constraints.width;
        let height = constraints.height;
        let Some(format) = Self::choose_shm_format(&constraints.shm_formats, None) else {
            if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                snap.finish(Err(CaptureError::Pool(PoolError::NoCompatibleFormat)));
            }
            return;
        };

        let pool_result = match snap.pool.as_mut() {
            Some(existing) => existing.resize(width, height, format),
            None => match ShmBufferPool::new(width, height, format, 1) {
                Ok(new_pool) => {
                    snap.pool = Some(new_pool);
                    Ok(())
                }
                Err(err) => Err(err),
            },
        };
        if let Err(err) = pool_result {
            if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                snap.finish(Err(CaptureError::Pool(err)));
            }
            return;
        }

        let Some(ref mut pool) = snap.pool else {
            if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                snap.finish(Err(CaptureError::CaptureFailed(
                    "snapshot buffer pool missing after allocation".to_owned(),
                )));
            }
            return;
        };
        let Some(slot_index) = pool.acquire_for_capture() else {
            if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                snap.finish(Err(CaptureError::CaptureFailed(
                    "failed to acquire free snapshot buffer slot".to_owned(),
                )));
            }
            return;
        };
        let Some(slot) = pool.slot_mut(slot_index) else {
            if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                snap.finish(Err(CaptureError::CaptureFailed(
                    "acquired snapshot buffer slot was missing".to_owned(),
                )));
            }
            return;
        };
        let geom = slot.geometry();
        let wl_buffer = slot.ensure_wl_buffer(&shm, qh, (), ());
        let frame = snap
            .session
            .create_frame(qh, FrameDispatchKey::Snapshot(snapshot_id));
        frame.attach_buffer(&wl_buffer);
        frame.damage_buffer(0, 0, geom.width_i32(), geom.height_i32());
        frame.capture();
        snap.in_flight = Some(InFlightFrame {
            proxy: frame,
            slot_index,
            transform: wl_output::Transform::Normal,
            damage: Vec::new(),
            presentation_time_ns: None,
        });
    }

    fn maybe_schedule_continuous_frame(&mut self, session_id: u64, qh: &QueueHandle<Self>) {
        let Some(shm) = self.shm.clone() else {
            return;
        };
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if session.paused || session.stopped || session.in_flight.is_some() {
            return;
        }
        let Some(ref constraints) = session.constraints else {
            return;
        };
        let Some(format) =
            Self::choose_shm_format(&constraints.shm_formats, session.preferred_format)
        else {
            return;
        };

        let width = constraints.width;
        let height = constraints.height;
        let pool_ready = match session.pool.as_mut() {
            Some(pool) => {
                if pool.geometry().width != width
                    || pool.geometry().height != height
                    || pool.format() != format
                {
                    pool.resize(width, height, format)
                } else {
                    Ok(())
                }
            }
            None => match ShmBufferPool::new_default(width, height, format) {
                Ok(new_pool) => {
                    session.pool = Some(new_pool);
                    Ok(())
                }
                Err(err) => Err(err),
            },
        };
        if let Err(err) = pool_ready {
            warn!(session_id, error = %err, "failed to prepare capture SHM buffer pool");
            return;
        }

        let Some(ref mut pool) = session.pool else {
            return;
        };
        let Some(slot_index) = pool.acquire_for_capture() else {
            // All pool slots are currently queued in PipeWire; the next ReleaseSlot will kick capture.
            return;
        };
        let Some(slot) = pool.slot_mut(slot_index) else {
            return;
        };
        let geom = slot.geometry();
        let wl_buffer = slot.ensure_wl_buffer(&shm, qh, (), ());
        let frame = session
            .session
            .create_frame(qh, FrameDispatchKey::Continuous(session_id));
        frame.attach_buffer(&wl_buffer);
        frame.damage_buffer(0, 0, geom.width_i32(), geom.height_i32());
        frame.capture();
        session.in_flight = Some(InFlightFrame {
            proxy: frame,
            slot_index,
            transform: wl_output::Transform::Normal,
            damage: Vec::new(),
            presentation_time_ns: None,
        });
    }

    fn maybe_schedule_cursor_frame(&mut self, session_id: u64, qh: &QueueHandle<Self>) {
        let Some(shm) = self.shm.clone() else {
            return;
        };
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if session.paused || session.stopped {
            return;
        }
        let Some(ref mut cursor) = session.cursor else {
            return;
        };
        if cursor.stopped || cursor.in_flight.is_some() {
            return;
        }
        let Some(ref constraints) = cursor.constraints else {
            return;
        };
        let Some(format) =
            Self::choose_shm_format(&constraints.shm_formats, Some(PixelFormat::Argb8888))
        else {
            return;
        };

        let width = constraints.width;
        let height = constraints.height;
        let pool_ready = match cursor.pool.as_mut() {
            Some(pool) => {
                if pool.geometry().width != width
                    || pool.geometry().height != height
                    || pool.format() != format
                {
                    pool.resize(width, height, format)
                } else {
                    Ok(())
                }
            }
            None => match ShmBufferPool::new(width, height, format, 1) {
                Ok(new_pool) => {
                    cursor.pool = Some(new_pool);
                    Ok(())
                }
                Err(err) => Err(err),
            },
        };
        if pool_ready.is_err() {
            return;
        }

        let Some(ref mut pool) = cursor.pool else {
            return;
        };
        let Some(slot_index) = pool.acquire_for_capture() else {
            return;
        };
        let Some(slot) = pool.slot_mut(slot_index) else {
            return;
        };
        let geom = slot.geometry();
        let wl_buffer = slot.ensure_wl_buffer(&shm, qh, (), ());
        let frame = cursor
            .inner_session
            .create_frame(qh, FrameDispatchKey::Cursor(session_id));
        frame.attach_buffer(&wl_buffer);
        frame.damage_buffer(0, 0, geom.width_i32(), geom.height_i32());
        frame.capture();
        cursor.in_flight = Some(InFlightFrame {
            proxy: frame,
            slot_index,
            transform: wl_output::Transform::Normal,
            damage: Vec::new(),
            presentation_time_ns: None,
        });
    }

    fn teardown_all(&mut self, reason: StopReason) {
        let snapshot_ids: Vec<u64> = self.snapshots.keys().copied().collect();
        for id in snapshot_ids {
            if let Some(snap) = self.snapshots.remove(&id) {
                snap.finish(Err(CaptureError::WorkerStopped));
            }
        }
        let session_ids: Vec<u64> = self.sessions.keys().copied().collect();
        for id in session_ids {
            if let Some(session) = self.sessions.remove(&id) {
                session.destroy(Some(reason));
            }
        }
        for (_, mut out) in self.outputs.drain() {
            out.destroy();
        }
        for rec in self.toplevels.drain(..) {
            rec.handle.destroy();
        }
        if let Some(list) = self.foreign_list.take() {
            list.stop();
        }
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
        if let Some(seat) = self.seat.take()
            && seat.version() >= 5
        {
            seat.release();
        }
        if let Some(mgr) = self.xdg_output_manager.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.output_source_mgr.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.toplevel_source_mgr.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.capture_mgr.take() {
            mgr.destroy();
        }
        if let Some(dmabuf) = self.dmabuf.take() {
            dmabuf.destroy();
        }
    }
}

struct WorkerAliveGuard {
    alive: Arc<AtomicBool>,
}

impl Drop for WorkerAliveGuard {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
    }
}

fn signal_eventfd(fd: &OwnedFd) {
    let one = 1_u64.to_ne_bytes();
    loop {
        match rustix_write(fd, &one) {
            Ok(_) | Err(Errno::AGAIN) => break,
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }
    }
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut buf = [0_u8; 8];
    loop {
        match rustix_read(fd, &mut buf) {
            Ok(_) => continue,
            Err(Errno::INTR) => continue,
            Err(Errno::AGAIN) | Err(_) => break,
        }
    }
}

fn duration_to_timespec(dur: Duration) -> Timespec {
    Timespec::try_from(dur).unwrap_or(Timespec {
        tv_sec: i64::MAX,
        tv_nsec: 0,
    })
}

/// Drains all queued commands from `cmd_rx`. Returns `false` when the worker should shut down.
fn drain_worker_commands(
    cmd_rx: &mut mpsc::UnboundedReceiver<WorkerCommand>,
    state: &mut CaptureClientState,
    qh: &QueueHandle<CaptureClientState>,
) -> bool {
    loop {
        match cmd_rx.try_recv() {
            Ok(WorkerCommand::Snapshot {
                snapshot_id,
                target,
                include_cursor,
                reply_tx,
            }) => {
                state.start_snapshot(snapshot_id, target, include_cursor, reply_tx, qh);
            }
            Ok(WorkerCommand::CancelSnapshot { snapshot_id }) => {
                state.cancel_snapshot(snapshot_id);
            }
            Ok(WorkerCommand::Session(cmd)) => {
                state.handle_session_command(cmd, qh);
            }
            Ok(WorkerCommand::Shutdown) | Err(mpsc::error::TryRecvError::Disconnected) => {
                return false;
            }
            Err(mpsc::error::TryRecvError::Empty) => return true,
        }
    }
}

const MAX_PREPARE_READ_ATTEMPTS: usize = 16;

fn flush_nonblocking(conn: &Connection) -> Result<bool, DispatchError> {
    match conn.flush() {
        Ok(()) => Ok(false),
        Err(WaylandError::Io(io_err))
            if io_err.kind() == io::ErrorKind::WouldBlock
                || io_err.kind() == io::ErrorKind::Interrupted =>
        {
            Ok(true)
        }
        Err(err) => Err(DispatchError::Backend(err)),
    }
}

fn prepare_read_with<T, FStep>(mut step: FStep) -> Result<(T, bool), DispatchError>
where
    FStep: FnMut() -> Result<(Option<T>, bool), DispatchError>,
{
    for _ in 0..MAX_PREPARE_READ_ATTEMPTS {
        let (maybe_guard, flush_pending) = step()?;
        if let Some(read_guard) = maybe_guard {
            return Ok((read_guard, flush_pending));
        }
    }

    Err(DispatchError::Backend(WaylandError::Io(io::Error::other(
        "Wayland prepare_read() repeatedly returned None after dispatch_pending",
    ))))
}

/// Dispatches all pending Wayland events, flushes outgoing requests, and acquires a
/// [`ReadEventsGuard`] for the next `poll()` wait.
///
/// Boundedly loops if `prepare_read()` returns `None` (indicating events are already buffered in
/// `event_queue`) so the caller never enters a tight busy-spin.
fn prepare_read_after_dispatch<D>(
    conn: &Connection,
    event_queue: &mut EventQueue<D>,
    state: &mut D,
) -> Result<(ReadEventsGuard, bool), DispatchError> {
    prepare_read_with(|| {
        let _ = event_queue.dispatch_pending(state)?;
        let flush_pending = flush_nonblocking(conn)?;
        Ok((event_queue.prepare_read(), flush_pending))
    })
}

fn run_wayland_worker(
    conn: Connection,
    catalog: Arc<RwLock<CaptureCatalog>>,
    mut cmd_rx: mpsc::UnboundedReceiver<WorkerCommand>,
    wakeup_fd: Arc<OwnedFd>,
    alive: Arc<AtomicBool>,
    #[cfg(test)] poll_iterations: Arc<AtomicU64>,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), CaptureError>>,
) {
    let _alive_guard = WorkerAliveGuard { alive };

    let mut event_queue: EventQueue<CaptureClientState> = conn.new_event_queue();
    let qh = event_queue.handle();
    let mut state = CaptureClientState::new(catalog);

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    // Two initial roundtrips: first discovers globals & binds them, second collects initial
    // wl_output / zxdg_output_v1 / ext_foreign_toplevel_list_v1 events.
    if let Err(err) = event_queue.roundtrip(&mut state) {
        let _ = ready_tx.send(Err(CaptureError::Connect(err.to_string())));
        return;
    }
    state.bind_missing_xdg_outputs(&qh);
    if let Err(err) = event_queue.roundtrip(&mut state) {
        let _ = ready_tx.send(Err(CaptureError::Connect(err.to_string())));
        return;
    }

    let _ = ready_tx.send(Ok(()));

    // Level-triggered kernel poll(2) loop: guarantees the worker blocks at 0% CPU whenever no
    // Wayland bytes, commands, or retry deadlines are pending, and exits cleanly on peer EOF.
    loop {
        // Drain eventfd BEFORE draining cmd_rx so concurrent senders can never lose a wakeup.
        drain_eventfd(&wakeup_fd);
        if !drain_worker_commands(&mut cmd_rx, &mut state, &qh) {
            state.teardown_all(StopReason::Requested);
            let _ = conn.flush();
            break;
        }

        state.fire_due_retries(Instant::now(), &qh);

        let (read_guard, flush_pending) =
            match prepare_read_after_dispatch(&conn, &mut event_queue, &mut state) {
                Ok(prepared) => prepared,
                Err(err) => {
                    debug!(error = %err, "Wayland worker ending before poll");
                    state.teardown_all(StopReason::Disconnected);
                    break;
                }
            };

        let poll_timeout = if let Some(deadline) = state.earliest_retry_deadline() {
            let now = Instant::now();
            if deadline <= now {
                drop(read_guard);
                state.fire_due_retries(now, &qh);
                continue;
            }
            Some(duration_to_timespec(
                deadline.saturating_duration_since(now),
            ))
        } else {
            None
        };

        #[cfg(test)]
        poll_iterations.fetch_add(1, Ordering::Relaxed);

        let (wl_revents, wakeup_revents) = {
            let wl_fd = read_guard.connection_fd();
            let mut wl_events = PollFlags::IN;
            if flush_pending {
                wl_events |= PollFlags::OUT;
            }
            let mut poll_fds = [
                PollFd::new(&wl_fd, wl_events),
                PollFd::new(&wakeup_fd, PollFlags::IN),
            ];
            match poll(&mut poll_fds, poll_timeout.as_ref()) {
                Ok(_) => (poll_fds[0].revents(), poll_fds[1].revents()),
                Err(Errno::INTR) => {
                    drop(read_guard);
                    continue;
                }
                Err(err) => {
                    drop(read_guard);
                    warn!(error = %err, "Wayland poll() failed");
                    state.teardown_all(StopReason::Disconnected);
                    break;
                }
            }
        };

        if wakeup_revents.intersects(PollFlags::ERR | PollFlags::NVAL | PollFlags::HUP) {
            drop(read_guard);
            warn!(
                ?wakeup_revents,
                "Wayland worker wakeup eventfd closed unexpectedly"
            );
            state.teardown_all(StopReason::Disconnected);
            break;
        }

        if wl_revents.contains(PollFlags::NVAL) {
            drop(read_guard);
            debug!("Wayland socket fd invalidated");
            state.teardown_all(StopReason::Disconnected);
            break;
        }

        if wl_revents.contains(PollFlags::IN) {
            match read_guard.read() {
                Ok(_) => {
                    if let Err(err) = event_queue.dispatch_pending(&mut state) {
                        debug!(error = %err, "Wayland dispatch_pending failed after read");
                        state.teardown_all(StopReason::Disconnected);
                        break;
                    }
                }
                Err(WaylandError::Io(io_err))
                    if io_err.kind() == io::ErrorKind::WouldBlock
                        || io_err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => {
                    debug!(error = %err, "Wayland socket read ended");
                    state.teardown_all(StopReason::Disconnected);
                    break;
                }
            }
            if wl_revents.intersects(PollFlags::HUP | PollFlags::ERR) {
                debug!(?wl_revents, "Wayland socket hangup/error after read");
                state.teardown_all(StopReason::Disconnected);
                break;
            }
        } else {
            drop(read_guard);
            if wl_revents.intersects(PollFlags::HUP | PollFlags::ERR) {
                debug!(?wl_revents, "Wayland socket hangup/error");
                state.teardown_all(StopReason::Disconnected);
                break;
            }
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
            } => match interface.as_str() {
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
                "ext_foreign_toplevel_list_v1" if state.foreign_list.is_none() => {
                    state.foreign_list = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "ext_output_image_capture_source_manager_v1"
                    if state.output_source_mgr.is_none() =>
                {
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
            },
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
        match key {
            SessionDispatchKey::Snapshot(snapshot_id) => match event {
                ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id) {
                        snap.pending_constraints.on_buffer_size(width, height);
                    }
                }
                ext_image_copy_capture_session_v1::Event::ShmFormat {
                    format: WEnum::Value(fmt),
                } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id) {
                        snap.pending_constraints.on_shm_format(fmt);
                    }
                }
                ext_image_copy_capture_session_v1::Event::DmabufDevice { device } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id) {
                        snap.pending_constraints
                            .on_dmabuf_device(decode_dmabuf_dev_t(&device));
                    }
                }
                ext_image_copy_capture_session_v1::Event::DmabufFormat { format, modifiers } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id) {
                        snap.pending_constraints
                            .on_dmabuf_format(DmabufFormatOffer {
                                fourcc: format,
                                modifiers: decode_dmabuf_modifiers(&modifiers),
                            });
                    }
                }
                ext_image_copy_capture_session_v1::Event::Done => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id) {
                        snap.constraints = Some(snap.pending_constraints.commit_done());
                    }
                    state.schedule_snapshot_frame(snapshot_id, qh);
                }
                ext_image_copy_capture_session_v1::Event::Stopped => {
                    if let Some(snap) = state.snapshots.remove(&snapshot_id) {
                        snap.finish(Err(CaptureError::CaptureFailed(
                            "capture session stopped before snapshot completed".to_owned(),
                        )));
                    }
                }
                _ => {}
            },
            SessionDispatchKey::Continuous(session_id) => match event {
                ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                    if let Some(session) = state.sessions.get_mut(&session_id) {
                        session.pending_constraints.on_buffer_size(width, height);
                    }
                }
                ext_image_copy_capture_session_v1::Event::ShmFormat {
                    format: WEnum::Value(fmt),
                } => {
                    if let Some(session) = state.sessions.get_mut(&session_id) {
                        session.pending_constraints.on_shm_format(fmt);
                    }
                }
                ext_image_copy_capture_session_v1::Event::DmabufDevice { device } => {
                    if let Some(session) = state.sessions.get_mut(&session_id) {
                        session
                            .pending_constraints
                            .on_dmabuf_device(decode_dmabuf_dev_t(&device));
                    }
                }
                ext_image_copy_capture_session_v1::Event::DmabufFormat { format, modifiers } => {
                    if let Some(session) = state.sessions.get_mut(&session_id) {
                        session
                            .pending_constraints
                            .on_dmabuf_format(DmabufFormatOffer {
                                fourcc: format,
                                modifiers: decode_dmabuf_modifiers(&modifiers),
                            });
                    }
                }
                ext_image_copy_capture_session_v1::Event::Done => {
                    if let Some(session) = state.sessions.get_mut(&session_id) {
                        let constraints = session.pending_constraints.commit_done();
                        session.constraints = Some(constraints.clone());
                        let _ = session
                            .event_tx
                            .send(CaptureSessionEvent::ConstraintsChanged(constraints));
                    }
                    state.maybe_schedule_continuous_frame(session_id, qh);
                }
                ext_image_copy_capture_session_v1::Event::Stopped => {
                    if let Some(session) = state.sessions.remove(&session_id) {
                        session.destroy(Some(StopReason::CompositorStopped));
                    }
                }
                _ => {}
            },
            SessionDispatchKey::Cursor(session_id) => match event {
                ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut cursor) = session.cursor
                    {
                        cursor.pending_constraints.on_buffer_size(width, height);
                    }
                }
                ext_image_copy_capture_session_v1::Event::ShmFormat {
                    format: WEnum::Value(fmt),
                } => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut cursor) = session.cursor
                    {
                        cursor.pending_constraints.on_shm_format(fmt);
                    }
                }
                ext_image_copy_capture_session_v1::Event::Done => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut cursor) = session.cursor
                    {
                        cursor.constraints = Some(cursor.pending_constraints.commit_done());
                    }
                    state.maybe_schedule_cursor_frame(session_id, qh);
                }
                ext_image_copy_capture_session_v1::Event::Stopped => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut cursor) = session.cursor
                    {
                        cursor.stopped = true;
                        cursor.retry_deadline = None;
                        cursor.state.visible = false;
                        cursor.state.bitmap_bytes = None;
                        let _ = session
                            .event_tx
                            .send(CaptureSessionEvent::CursorUpdated(cursor.state.clone()));
                    }
                }
                _ => {}
            },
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
        match key {
            FrameDispatchKey::Snapshot(snapshot_id) => match event {
                ext_image_copy_capture_frame_v1::Event::Transform {
                    transform: WEnum::Value(transform),
                } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id)
                        && let Some(ref mut frame) = snap.in_flight
                    {
                        frame.transform = transform;
                    }
                }
                ext_image_copy_capture_frame_v1::Event::Damage {
                    x,
                    y,
                    width,
                    height,
                } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id)
                        && let Some(ref mut frame) = snap.in_flight
                    {
                        frame.damage.push(DamageRect {
                            x,
                            y,
                            width,
                            height,
                        });
                    }
                }
                ext_image_copy_capture_frame_v1::Event::PresentationTime {
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                } => {
                    if let Some(snap) = state.snapshots.get_mut(&snapshot_id)
                        && let Some(ref mut frame) = snap.in_flight
                    {
                        frame.presentation_time_ns =
                            Some(combine_presentation_time_ns(tv_sec_hi, tv_sec_lo, tv_nsec));
                    }
                }
                ext_image_copy_capture_frame_v1::Event::Ready => {
                    if let Some(mut snap) = state.snapshots.remove(&snapshot_id) {
                        let result = if let Some(frame) = snap.in_flight.take() {
                            let slot_idx = frame.slot_index;
                            frame.destroy();
                            if let Some(ref pool) = snap.pool {
                                if let Some(slot) = pool.slot(slot_idx) {
                                    let geom = slot.geometry();
                                    slot.read_rgba8()
                                        .map_err(CaptureError::Pool)
                                        .and_then(|rgba| {
                                            CapturedImage::new(geom.width, geom.height, rgba)
                                        })
                                } else {
                                    Err(CaptureError::CaptureFailed(
                                        "missing snapshot buffer slot".to_owned(),
                                    ))
                                }
                            } else {
                                Err(CaptureError::CaptureFailed(
                                    "missing snapshot buffer pool".to_owned(),
                                ))
                            }
                        } else {
                            Err(CaptureError::CaptureFailed(
                                "snapshot frame ready with no active frame".to_owned(),
                            ))
                        };
                        snap.finish(result);
                    }
                }
                ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                    let is_constraints =
                        matches!(reason, WEnum::Value(FailureReason::BufferConstraints));
                    let should_retry = if let Some(snap) = state.snapshots.get_mut(&snapshot_id) {
                        if let Some(frame) = snap.in_flight.take() {
                            let slot_idx = frame.slot_index;
                            frame.destroy();
                            if let Some(ref mut pool) = snap.pool {
                                let _ = pool.release_slot(slot_idx);
                            }
                        }
                        if is_constraints && snap.retries < MAX_SNAPSHOT_RETRIES {
                            snap.retries += 1;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if should_retry {
                        state.schedule_snapshot_frame(snapshot_id, qh);
                    } else if let Some(snap) = state.snapshots.remove(&snapshot_id) {
                        snap.finish(Err(CaptureError::CaptureFailed(format!(
                            "compositor failed snapshot frame: {reason:?}"
                        ))));
                    }
                }
                _ => {}
            },
            FrameDispatchKey::Continuous(session_id) => match event {
                ext_image_copy_capture_frame_v1::Event::Transform {
                    transform: WEnum::Value(transform),
                } => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut frame) = session.in_flight
                    {
                        frame.transform = transform;
                    }
                }
                ext_image_copy_capture_frame_v1::Event::Damage {
                    x,
                    y,
                    width,
                    height,
                } => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut frame) = session.in_flight
                    {
                        frame.damage.push(DamageRect {
                            x,
                            y,
                            width,
                            height,
                        });
                    }
                }
                ext_image_copy_capture_frame_v1::Event::PresentationTime {
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                } => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut frame) = session.in_flight
                    {
                        frame.presentation_time_ns =
                            Some(combine_presentation_time_ns(tv_sec_hi, tv_sec_lo, tv_nsec));
                    }
                }
                ext_image_copy_capture_frame_v1::Event::Ready => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(frame) = session.in_flight.take()
                    {
                        session.retry_deadline = None;
                        let slot_idx = frame.slot_index;
                        let transform = frame.transform;
                        let damage = frame.damage.clone();
                        let pts = frame.presentation_time_ns;
                        frame.destroy();

                        if session.paused || session.stopped {
                            if let Some(ref mut pool) = session.pool {
                                let _ = pool.release_slot(slot_idx);
                            }
                            return;
                        }

                        if let Some(ref mut pool) = session.pool {
                            let pool_generation = pool.generation();
                            let frame_payload = pool.slot(slot_idx).and_then(|slot| {
                                let fd = slot.dup_cloexec_fd().ok()?;
                                Some((slot.geometry(), slot.format(), fd))
                            });
                            if let Some((geom, format, memfd)) = frame_payload
                                && pool.mark_queued_in_pipewire(slot_idx).is_ok()
                            {
                                let cursor = session.cursor.as_ref().map(|c| c.state.clone());
                                let _ = session.event_tx.send(CaptureSessionEvent::FrameReady(
                                    CapturedFrame {
                                        session_id: session.session_id,
                                        width: geom.width,
                                        height: geom.height,
                                        stride: geom.stride,
                                        format,
                                        memfd,
                                        byte_size: geom.byte_size,
                                        slot_index: slot_idx,
                                        pool_generation,
                                        transform,
                                        damage,
                                        presentation_time_ns: pts,
                                        cursor,
                                    },
                                ));
                            } else {
                                let _ = pool.release_slot(slot_idx);
                            }
                        }
                    }
                    state.maybe_schedule_continuous_frame(session_id, qh);
                }
                ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                    let mut should_stop = false;
                    let mut should_reschedule = false;
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(frame) = session.in_flight.take()
                    {
                        let slot_idx = frame.slot_index;
                        frame.destroy();
                        if let Some(ref mut pool) = session.pool {
                            let _ = pool.release_slot(slot_idx);
                        }
                        match reason {
                            WEnum::Value(FailureReason::Stopped) => should_stop = true,
                            WEnum::Value(FailureReason::BufferConstraints) => {
                                session.retry_deadline = None;
                                should_reschedule = true;
                            }
                            other => {
                                // Unknown or future failure reason (e.g. session locked): schedule
                                // a bounded backoff retry so capture resumes automatically on
                                // unlock without tight-spinning.
                                debug!(
                                    session_id,
                                    ?other,
                                    "continuous capture frame failed; scheduling backoff retry"
                                );
                                if !session.paused && !session.stopped {
                                    session.retry_deadline =
                                        Some(Instant::now() + UNKNOWN_FAILURE_RETRY_BACKOFF);
                                }
                            }
                        }
                    }
                    if should_stop {
                        if let Some(session) = state.sessions.remove(&session_id) {
                            session.destroy(Some(StopReason::CompositorStopped));
                        }
                    } else if should_reschedule {
                        state.maybe_schedule_continuous_frame(session_id, qh);
                    }
                }
                _ => {}
            },
            FrameDispatchKey::Cursor(session_id) => match event {
                ext_image_copy_capture_frame_v1::Event::Ready => {
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut cursor) = session.cursor
                        && let Some(frame) = cursor.in_flight.take()
                    {
                        cursor.retry_deadline = None;
                        let slot_idx = frame.slot_index;
                        frame.destroy();
                        if let Some(ref mut pool) = cursor.pool {
                            if let Some(slot) = pool.slot(slot_idx) {
                                let geom = slot.geometry();
                                let mut bytes = vec![0_u8; geom.byte_size];
                                if slot.read_bytes(&mut bytes).is_ok() {
                                    cursor.state.bitmap_width = geom.width;
                                    cursor.state.bitmap_height = geom.height;
                                    cursor.state.bitmap_stride = geom.stride;
                                    cursor.state.bitmap_format = slot.format();
                                    cursor.state.bitmap_bytes = Some(bytes);
                                    cursor.state.generation =
                                        cursor.state.generation.saturating_add(1);
                                    let _ = session.event_tx.send(
                                        CaptureSessionEvent::CursorUpdated(cursor.state.clone()),
                                    );
                                }
                            }
                            let _ = pool.release_slot(slot_idx);
                        }
                    }
                    state.maybe_schedule_cursor_frame(session_id, qh);
                }
                ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                    let mut should_reschedule = false;
                    if let Some(session) = state.sessions.get_mut(&session_id)
                        && let Some(ref mut cursor) = session.cursor
                        && let Some(frame) = cursor.in_flight.take()
                    {
                        let slot_idx = frame.slot_index;
                        frame.destroy();
                        if let Some(ref mut pool) = cursor.pool {
                            let _ = pool.release_slot(slot_idx);
                        }
                        match reason {
                            WEnum::Value(FailureReason::BufferConstraints) => {
                                cursor.retry_deadline = None;
                                should_reschedule = true;
                            }
                            WEnum::Value(FailureReason::Stopped) => {
                                cursor.stopped = true;
                                cursor.retry_deadline = None;
                            }
                            other => {
                                debug!(
                                    session_id,
                                    ?other,
                                    "cursor capture frame failed; scheduling backoff retry"
                                );
                                if !session.paused && !session.stopped && !cursor.stopped {
                                    cursor.retry_deadline =
                                        Some(Instant::now() + UNKNOWN_FAILURE_RETRY_BACKOFF);
                                }
                            }
                        }
                    }
                    if should_reschedule {
                        state.maybe_schedule_cursor_frame(session_id, qh);
                    }
                }
                _ => {}
            },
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

/// Combines split Wayland `ext_image_copy_capture_frame_v1::presentation_time` fields into a
/// single monotonic nanosecond timestamp.
#[must_use]
pub const fn combine_presentation_time_ns(tv_sec_hi: u32, tv_sec_lo: u32, tv_nsec: u32) -> u64 {
    let secs = ((tv_sec_hi as u64) << 32) | (tv_sec_lo as u64);
    secs.saturating_mul(1_000_000_000)
        .saturating_add(tv_nsec as u64)
}

#[cfg(test)]
pub(crate) mod tests {
    use wayland_client::protocol::wl_output;
    use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::Options;

    use super::{
        CaptureCatalog, CapturedImage, CursorMode, OutputCatalogEntry, THUMBNAIL_MAX_HEIGHT,
        THUMBNAIL_MAX_WIDTH, ToplevelCatalogEntry, combine_presentation_time_ns,
        compute_aspect_fit_dimensions,
    };

    #[test]
    fn cursor_mode_maps_portal_bits_capture_options_and_cursor_session_flag() {
        assert_eq!(CursorMode::from_portal_bits(1), Some(CursorMode::Hidden));
        assert_eq!(CursorMode::from_portal_bits(2), Some(CursorMode::Embedded));
        assert_eq!(CursorMode::from_portal_bits(4), Some(CursorMode::Metadata));
        assert_eq!(CursorMode::from_portal_bits(0), None);
        assert_eq!(CursorMode::from_portal_bits(3), None);

        assert_eq!(CursorMode::Hidden.to_capture_options(), Options::empty());
        assert!(!CursorMode::Hidden.uses_cursor_session());

        assert_eq!(
            CursorMode::Embedded.to_capture_options(),
            Options::PaintCursors
        );
        assert!(!CursorMode::Embedded.uses_cursor_session());

        assert_eq!(CursorMode::Metadata.to_capture_options(), Options::empty());
        assert!(CursorMode::Metadata.uses_cursor_session());
    }

    #[test]
    fn output_and_toplevel_catalog_updates_and_removals() {
        let mut catalog = CaptureCatalog::new();
        assert!(catalog.outputs().is_empty());
        assert!(catalog.toplevels().is_empty());

        let dp1 = OutputCatalogEntry {
            global_id: 10,
            connector_name: "DP-1".to_owned(),
            description: "Primary 4K Monitor".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 2560,
            logical_height: 1440,
            mode_width: 3840,
            mode_height: 2160,
            refresh_mhz: 143_998,
            scale: 2,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        };
        let hdmi1 = OutputCatalogEntry {
            global_id: 11,
            connector_name: "HDMI-A-1".to_owned(),
            description: "Side Monitor".to_owned(),
            logical_x: 2560,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        };
        assert_eq!(dp1.refresh_hz(), 144);
        assert_eq!(hdmi1.refresh_hz(), 60);

        catalog.upsert_output(hdmi1);
        catalog.upsert_output(dp1);
        let outputs = catalog.outputs();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].connector_name, "DP-1");
        assert_eq!(outputs[1].connector_name, "HDMI-A-1");
        assert_eq!(
            catalog
                .output_by_name("DP-1")
                .expect("find DP-1")
                .mode_width,
            3840
        );

        catalog.remove_output_by_global(11);
        assert_eq!(catalog.outputs().len(), 1);
        assert!(catalog.output_by_name("HDMI-A-1").is_none());

        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-2".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Kylver Docs".to_owned(),
            handle: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-1".to_owned(),
            app_id: "com.mitchellh.ghostty".to_owned(),
            title: "Terminal".to_owned(),
            handle: None,
        });
        let toplevels = catalog.toplevels();
        assert_eq!(toplevels.len(), 2);
        assert_eq!(toplevels[0].app_id, "com.mitchellh.ghostty");
        assert_eq!(toplevels[1].app_id, "org.mozilla.firefox");

        // Title update replaces entry in place.
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-2".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Updated Title".to_owned(),
            handle: None,
        });
        assert_eq!(
            catalog
                .toplevel_by_identifier("win-2")
                .expect("find win-2")
                .title,
            "Updated Title"
        );

        catalog.remove_toplevel("win-1");
        assert_eq!(catalog.toplevels().len(), 1);
    }

    #[test]
    fn thumbnail_downscale_preserves_aspect_ratio_and_encodes_png() {
        // 16:9 full HD -> exact 320x180
        assert_eq!(
            compute_aspect_fit_dimensions(1920, 1080, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("16:9 fit"),
            (320, 180)
        );
        // Portrait 9:16 -> height-limited (101x180)
        assert_eq!(
            compute_aspect_fit_dimensions(1080, 1920, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("9:16 fit"),
            (101, 180)
        );
        // Ultrawide 21:9 -> width-limited (320x135)
        assert_eq!(
            compute_aspect_fit_dimensions(3440, 1440, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("21:9 fit"),
            (320, 134)
        );
        // Smaller than target box -> never upscaled
        assert_eq!(
            compute_aspect_fit_dimensions(200, 100, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("no upscale"),
            (200, 100)
        );

        // Full RGBA -> picker thumbnail -> PNG round-trip
        let mut rgba = vec![0_u8; 640 * 360 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [0x20, 0x80, 0xe0, 0xff];
        }
        let img = CapturedImage::new(640, 360, rgba).expect("build captured image");
        let thumb = img.to_picker_thumbnail().expect("downscale to 320x180");
        assert_eq!((thumb.width, thumb.height), (320, 180));
        let png = thumb.encode_png().expect("encode PNG");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
    }

    #[test]
    fn presentation_time_combines_high_low_and_nsec() {
        assert_eq!(combine_presentation_time_ns(0, 12, 345_000), 12_000_345_000);
        assert_eq!(
            combine_presentation_time_ns(1, 0, 5),
            (1_u64 << 32) * 1_000_000_000 + 5
        );
    }

    #[test]
    fn pending_constraints_handles_reordered_events_and_partial_updates() {
        use wayland_client::protocol::wl_shm;

        use super::PendingConstraints;
        use crate::dmabuf_pool::{DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DmabufFormatOffer};

        let mut pending = PendingConstraints::default();

        // 1. shm_format and dmabuf events arrive BEFORE buffer_size: all must be retained on done.
        pending.on_shm_format(wl_shm::Format::Argb8888);
        pending.on_shm_format(wl_shm::Format::Xrgb8888);
        pending.on_dmabuf_device(Some(0xe280));
        pending.on_dmabuf_format(DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        });
        pending.on_buffer_size(1920, 1080);

        let first = pending.commit_done();
        assert_eq!((first.width, first.height), (1920, 1080));
        assert_eq!(
            first.shm_formats,
            vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888]
        );
        assert_eq!(first.dmabuf_device, Some(0xe280));
        assert_eq!(first.dmabuf_formats.len(), 1);

        // 2. Partial update (only buffer_size + done) preserves previously committed formats
        // without duplicating them.
        pending.on_buffer_size(1280, 720);
        let partial = pending.commit_done();
        assert_eq!((partial.width, partial.height), (1280, 720));
        assert_eq!(
            partial.shm_formats,
            vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888]
        );
        assert_eq!(partial.dmabuf_device, Some(0xe280));
        assert_eq!(partial.dmabuf_formats.len(), 1);

        // 3. Full resize re-emission replaces format lists cleanly without duplicates.
        pending.on_buffer_size(2560, 1440);
        pending.on_shm_format(wl_shm::Format::Xrgb8888);
        pending.on_shm_format(wl_shm::Format::Xrgb8888);
        let full = pending.commit_done();
        assert_eq!((full.width, full.height), (2560, 1440));
        assert_eq!(full.shm_formats, vec![wl_shm::Format::Xrgb8888]);
    }

    fn encode_wl_msg(object_id: u32, opcode: u16, payload: &[u8]) -> Vec<u8> {
        let total_len = 8 + payload.len();
        let size_and_op = ((total_len as u32) << 16) | u32::from(opcode);
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&object_id.to_ne_bytes());
        out.extend_from_slice(&size_and_op.to_ne_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn push_wl_string(buf: &mut Vec<u8>, s: &str) {
        let len_with_nul = (s.len() + 1) as u32;
        buf.extend_from_slice(&len_with_nul.to_ne_bytes());
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    }

    fn encode_wl_global(registry_id: u32, name: u32, interface: &str, version: u32) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&name.to_ne_bytes());
        push_wl_string(&mut payload, interface);
        payload.extend_from_slice(&version.to_ne_bytes());
        encode_wl_msg(registry_id, 0, &payload)
    }

    fn encode_wl_callback_done(callback_id: u32, serial: u32) -> Vec<u8> {
        let mut out = encode_wl_msg(callback_id, 0, &serial.to_ne_bytes());
        out.extend_from_slice(&encode_wl_msg(1, 1, &callback_id.to_ne_bytes()));
        out
    }

    fn encode_wl_output_name_and_done(output_id: u32, name: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        push_wl_string(&mut payload, name);
        let mut out = encode_wl_msg(output_id, 4, &payload);
        out.extend_from_slice(&encode_wl_msg(output_id, 2, &[]));
        out
    }

    fn read_wl_msg(sock: &mut std::os::unix::net::UnixStream) -> (u32, u16, Vec<u8>) {
        use std::io::Read;

        let mut hdr = [0_u8; 8];
        sock.read_exact(&mut hdr).expect("read Wayland header");
        let object_id = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let size_and_op = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let size = (size_and_op >> 16) as usize;
        let opcode = (size_and_op & 0xffff) as u16;
        let payload_len = size.saturating_sub(8);
        let mut payload = vec![0_u8; payload_len];
        if payload_len > 0 {
            sock.read_exact(&mut payload)
                .expect("read Wayland message payload");
        }
        (object_id, opcode, payload)
    }

    /// Spawns a live [`WaylandCaptureClient`] connected to an in-process Unix socketpair peer,
    /// completing both initial registry roundtrips and advertising minimal capture globals +
    /// output `"DP-TEST"`.
    pub(crate) fn spawn_test_mock_client() -> (
        super::WaylandCaptureClient,
        std::os::unix::net::UnixStream,
        u32,
    ) {
        use std::{io::Write, os::unix::net::UnixStream, thread, time::Duration};

        use wayland_client::Connection;

        let (client_sock, mut server_sock) = UnixStream::pair().expect("UnixStream::pair");
        server_sock
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set server read timeout");
        server_sock
            .set_write_timeout(Some(Duration::from_secs(5)))
            .expect("set server write timeout");

        let server_handle = thread::spawn(move || {
            let mut registry_id = 0_u32;
            let mut syncs_answered = 0_u32;
            while syncs_answered < 2 {
                let (obj_id, opcode, payload) = read_wl_msg(&mut server_sock);
                if obj_id == 1 && opcode == 1 && payload.len() >= 4 {
                    // wl_display.get_registry(new_id)
                    registry_id =
                        u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
                } else if obj_id == 1 && opcode == 0 && payload.len() >= 4 {
                    // wl_display.sync(callback_id)
                    let cb_id =
                        u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    if syncs_answered == 0 && registry_id != 0 {
                        for (name, iface, ver) in [
                            (1_u32, "wl_shm", 1_u32),
                            (2, "wl_output", 4),
                            (3, "ext_output_image_capture_source_manager_v1", 1),
                            (4, "ext_image_copy_capture_manager_v1", 1),
                        ] {
                            server_sock
                                .write_all(&encode_wl_global(registry_id, name, iface, ver))
                                .expect("write wl_registry.global");
                        }
                    }
                    syncs_answered += 1;
                    server_sock
                        .write_all(&encode_wl_callback_done(cb_id, syncs_answered))
                        .expect("write wl_callback.done");
                } else if obj_id == registry_id && opcode == 0 && payload.len() >= 12 {
                    // wl_registry.bind(name, interface_str, version, new_id)
                    let global_name =
                        u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    let new_id_off = payload.len() - 4;
                    let new_id = u32::from_ne_bytes([
                        payload[new_id_off],
                        payload[new_id_off + 1],
                        payload[new_id_off + 2],
                        payload[new_id_off + 3],
                    ]);
                    if global_name == 2 {
                        server_sock
                            .write_all(&encode_wl_output_name_and_done(new_id, "DP-TEST"))
                            .expect("write wl_output.name + done");
                    }
                }
            }
            (server_sock, registry_id)
        });

        let conn = Connection::from_socket(client_sock).expect("Connection::from_socket");
        let client = super::WaylandCaptureClient::connect_with_connection(conn)
            .expect("connect_with_connection");
        let (server_sock, registry_id) = server_handle.join().expect("server handshake thread");
        (client, server_sock, registry_id)
    }

    #[tokio::test]
    async fn wayland_worker_blocks_at_idle_after_startup_events_and_commands() {
        use std::{io::Write, time::Duration};

        use super::{CaptureError, CaptureTarget};

        let (client, mut server_sock, registry_id) = spawn_test_mock_client();
        assert!(client.is_alive());
        assert_eq!(client.outputs().len(), 1);
        assert_eq!(client.outputs()[0].connector_name, "DP-TEST");

        // 1. Idle right after startup: worker must block in poll() without busy-spinning.
        tokio::time::sleep(Duration::from_millis(25)).await;
        let idle_start = client.poll_iterations();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let idle_after_startup = client.poll_iterations();
        assert!(
            idle_after_startup.saturating_sub(idle_start) <= 2,
            "worker spun while idle after startup: before={idle_start} after={idle_after_startup}"
        );

        // 2. Wake with incoming Wayland events, then verify it returns cleanly to blocking idle.
        for global_name in 100..105_u32 {
            server_sock
                .write_all(&encode_wl_global(
                    registry_id,
                    global_name,
                    "kylver_test_unused_global",
                    1,
                ))
                .expect("write synthetic wl_registry.global");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let after_events = client.poll_iterations();
        assert!(
            after_events > idle_start,
            "worker should wake to dispatch incoming Wayland events"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        let idle_after_events = client.poll_iterations();
        assert!(
            idle_after_events.saturating_sub(after_events) <= 2,
            "worker spun while idle after Wayland events: before={after_events} after={idle_after_events}"
        );

        // 3. Wake with a worker command (snapshot for missing output), then verify idle blocking.
        let snap_err = client
            .capture_snapshot_with_timeout(
                CaptureTarget::Output("NONEXISTENT".to_owned()),
                false,
                Duration::from_secs(1),
            )
            .await
            .expect_err("unknown output snapshot must error");
        assert!(matches!(snap_err, CaptureError::TargetNotFound(_)));

        tokio::time::sleep(Duration::from_millis(25)).await;
        let after_cmd = client.poll_iterations();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let idle_after_cmd = client.poll_iterations();
        assert!(
            idle_after_cmd.saturating_sub(after_cmd) <= 2,
            "worker spun while idle after command: before={after_cmd} after={idle_after_cmd}"
        );

        client.shutdown();
        assert!(!client.is_alive());
    }

    #[tokio::test]
    async fn wayland_worker_handles_partial_reads_eagain_and_prepare_read_none_without_spinning() {
        use std::{io::Write, os::unix::net::UnixStream, time::Duration};

        use wayland_client::{
            Connection, Dispatch, EventQueue, QueueHandle,
            protocol::wl_registry::{self, WlRegistry},
        };

        use super::prepare_read_after_dispatch;

        let (client, mut server_sock, registry_id) = spawn_test_mock_client();

        // Write only the first 4 bytes of a 12-byte wl_display.delete_id message so the worker's
        // read hits EAGAIN/WouldBlock mid-frame; it must return to blocking poll() without spinning.
        let full_msg = encode_wl_msg(1, 1, &999_u32.to_ne_bytes());
        server_sock
            .write_all(&full_msg[..4])
            .expect("write partial Wayland header");
        tokio::time::sleep(Duration::from_millis(25)).await;
        let partial_start = client.poll_iterations();
        tokio::time::sleep(Duration::from_millis(120)).await;
        let partial_end = client.poll_iterations();
        assert!(
            partial_end.saturating_sub(partial_start) <= 2,
            "worker spun on partial read / EAGAIN: before={partial_start} after={partial_end}"
        );

        // Complete the message plus another full event, then confirm idle blocking resumes.
        let mut rest = full_msg[4..].to_vec();
        rest.extend_from_slice(&encode_wl_global(
            registry_id,
            200,
            "kylver_test_unused_global",
            1,
        ));
        server_sock
            .write_all(&rest)
            .expect("write remainder + global");
        tokio::time::sleep(Duration::from_millis(25)).await;
        let completed_start = client.poll_iterations();
        tokio::time::sleep(Duration::from_millis(120)).await;
        let completed_end = client.poll_iterations();
        assert!(
            completed_end.saturating_sub(completed_start) <= 2,
            "worker spun after completing partial read: before={completed_start} after={completed_end}"
        );
        client.shutdown();

        // Directly verify `prepare_read_after_dispatch` drains buffered EventQueue events when
        // `event_queue.prepare_read()` returns `None` instead of spinning.
        struct CountGlobals {
            seen: usize,
        }
        impl Dispatch<WlRegistry, ()> for CountGlobals {
            fn event(
                state: &mut Self,
                _: &WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(event, wl_registry::Event::Global { .. }) {
                    state.seen += 1;
                }
            }
        }

        let (c_sock, mut s_sock) = UnixStream::pair().expect("UnixStream::pair");
        let conn = Connection::from_socket(c_sock).expect("Connection::from_socket");
        let mut queue: EventQueue<CountGlobals> = conn.new_event_queue();
        let qh = queue.handle();
        let mut counter = CountGlobals { seen: 0 };
        let _reg = conn.display().get_registry(&qh, ());
        conn.flush().expect("flush get_registry");

        let (obj_id, opcode, payload) = read_wl_msg(&mut s_sock);
        assert_eq!((obj_id, opcode), (1, 1));
        let reg_id = u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);

        s_sock
            .write_all(&encode_wl_global(reg_id, 1, "kylver_buffered_global", 1))
            .expect("write buffered global");
        // Read into EventQueue without calling dispatch_pending() so the event sits buffered.
        let guard = queue.prepare_read().expect("initial prepare_read");
        assert!(guard.read().expect("read buffered global") >= 1);
        assert_eq!(counter.seen, 0);

        let (fresh_guard, flush_pending) =
            prepare_read_after_dispatch(&conn, &mut queue, &mut counter)
                .expect("prepare_read_after_dispatch drains buffered queue");
        drop(fresh_guard);
        assert!(!flush_pending);
        assert_eq!(counter.seen, 1);

        // Verify `prepare_read() == None` (buffered events remaining on sys/libwayland backends)
        // drains via dispatch_pending and succeeds once clear, and aborts boundedly instead of
        // busy-spinning if prepare_read() never yields a guard.
        let mut attempts = 0_usize;
        let (token, flush_needed) = super::prepare_read_with(|| {
            attempts += 1;
            Ok(((attempts >= 3).then_some("guard"), false))
        })
        .expect("transient prepare_read() == None must recover after dispatch");
        assert_eq!(token, "guard");
        assert!(!flush_needed);
        assert_eq!(attempts, 3);

        let mut stuck_attempts = 0_usize;
        let stuck_err = super::prepare_read_with(|| -> Result<(Option<()>, bool), _> {
            stuck_attempts += 1;
            Ok((None, false))
        })
        .expect_err("persistent prepare_read() == None must fail boundedly instead of spinning");
        assert_eq!(stuck_attempts, super::MAX_PREPARE_READ_ATTEMPTS);
        assert!(stuck_err.to_string().contains("prepare_read"));
    }

    #[tokio::test]
    async fn wayland_worker_exits_cleanly_on_peer_eof_and_half_close_without_spinning() {
        use std::{net::Shutdown, time::Duration};

        use super::{
            CaptureError, CaptureSessionCommand, CaptureSessionEvent, CaptureTarget, StopReason,
        };

        // 1. Full peer close (POLLHUP): tears down active session + pending snapshot and exits.
        let (client, server_sock, _registry_id) = spawn_test_mock_client();
        let client = std::sync::Arc::new(client);
        let (session_id, mut session_rx) = client
            .start_session(
                CaptureTarget::Output("DP-TEST".to_owned()),
                CursorMode::Hidden,
                false,
            )
            .expect("start continuous session");

        let client_for_snap = std::sync::Arc::clone(&client);
        let snap_task = tokio::spawn(async move {
            client_for_snap
                .capture_snapshot_with_timeout(
                    CaptureTarget::Output("DP-TEST".to_owned()),
                    false,
                    Duration::from_secs(2),
                )
                .await
        });

        // Give the worker a moment to register the session & snapshot before peer EOF.
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(server_sock);

        let stopped_ev = tokio::time::timeout(Duration::from_secs(1), session_rx.recv())
            .await
            .expect("session stop event must arrive promptly on peer EOF")
            .expect("session channel must emit Stopped before closing");
        assert!(matches!(
            stopped_ev,
            CaptureSessionEvent::Stopped {
                reason: StopReason::Disconnected
            }
        ));

        let snap_res = tokio::time::timeout(Duration::from_secs(1), snap_task)
            .await
            .expect("snapshot future must resolve promptly on peer EOF")
            .expect("snapshot task join");
        assert!(matches!(snap_res, Err(CaptureError::WorkerStopped)));

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while client.is_alive() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !client.is_alive(),
            "worker must mark itself not-alive and exit cleanly on peer EOF"
        );
        assert!(
            client.poll_iterations() < 50,
            "worker spun on peer EOF: iterations={}",
            client.poll_iterations()
        );
        assert!(matches!(
            client.send_session_command(CaptureSessionCommand::Pause { session_id }),
            Err(CaptureError::WorkerStopped)
        ));

        // 2. Peer write-side half-close (Shutdown::Write): also exits cleanly without spinning.
        let (client2, server_sock2, _registry_id2) = spawn_test_mock_client();
        server_sock2
            .shutdown(Shutdown::Write)
            .expect("half-close peer write end");
        let deadline2 = std::time::Instant::now() + Duration::from_secs(1);
        while client2.is_alive() && std::time::Instant::now() < deadline2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !client2.is_alive(),
            "worker must exit cleanly on peer write half-close"
        );
        assert!(
            client2.poll_iterations() < 50,
            "worker spun on half-close: iterations={}",
            client2.poll_iterations()
        );
        drop(server_sock2);
    }
}
