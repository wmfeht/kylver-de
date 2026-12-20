// SPDX-License-Identifier: MIT

//! Public capture requests, session events and errors.
use thiserror::Error;

use super::*;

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

/// Combines split Wayland `ext_image_copy_capture_frame_v1::presentation_time` fields into a
/// single monotonic nanosecond timestamp.
#[must_use]
pub const fn combine_presentation_time_ns(tv_sec_hi: u32, tv_sec_lo: u32, tv_nsec: u32) -> u64 {
    let secs = ((tv_sec_hi as u64) << 32) | (tv_sec_lo as u64);
    secs.saturating_mul(1_000_000_000)
        .saturating_add(tv_nsec as u64)
}

#[cfg(test)]
mod tests {
    use super::{CursorMode, combine_presentation_time_ns};
    use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::Options;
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
    fn presentation_time_combines_high_low_and_nsec() {
        assert_eq!(combine_presentation_time_ns(0, 12, 345_000), 12_000_345_000);
        assert_eq!(
            combine_presentation_time_ns(1, 0, 5),
            (1_u64 << 32) * 1_000_000_000 + 5
        );
    }
}
