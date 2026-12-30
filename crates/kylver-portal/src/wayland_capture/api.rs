// SPDX-License-Identifier: MIT

use thiserror::Error;

use super::*;

pub const THUMBNAIL_MAX_WIDTH: u32 = 320;

pub const THUMBNAIL_MAX_HEIGHT: u32 = 180;

pub const DEFAULT_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);

pub const UNKNOWN_FAILURE_RETRY_BACKOFF: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum CursorMode {
    Hidden = 1,
    Embedded = 2,
    Metadata = 4,
}

impl CursorMode {
    #[must_use]
    pub const fn from_portal_bits(bits: u32) -> Option<Self> {
        match bits {
            1 => Some(Self::Hidden),
            2 => Some(Self::Embedded),
            4 => Some(Self::Metadata),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_portal_bits(self) -> u32 {
        self as u32
    }

    #[must_use]
    pub fn to_capture_options(self) -> CaptureOptions {
        match self {
            Self::Embedded => CaptureOptions::PaintCursors,
            Self::Hidden | Self::Metadata => CaptureOptions::empty(),
        }
    }

    #[must_use]
    pub const fn uses_cursor_session(self) -> bool {
        matches!(self, Self::Metadata)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CaptureTarget {
    Output(String),
    Toplevel(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Requested,
    CompositorStopped,
    Disconnected,
    TargetUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConstraints {
    pub width: u32,
    pub height: u32,
    pub shm_formats: Vec<wl_shm::Format>,
    pub dmabuf_device: Option<u64>,
    pub dmabuf_formats: Vec<DmabufFormatOffer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorState {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub bitmap_stride: u32,
    pub bitmap_format: PixelFormat,
    pub bitmap_bytes: Option<Vec<u8>>,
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

#[derive(Debug)]
pub struct CapturedFrame {
    pub session_id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub memfd: OwnedFd,
    pub byte_size: usize,
    pub slot_index: usize,
    pub pool_generation: u64,
    pub transform: wl_output::Transform,
    pub damage: Vec<DamageRect>,
    pub presentation_time_ns: Option<u64>,
    pub cursor: Option<CursorState>,
}

#[derive(Debug)]
pub struct SlotCapturedFrame {
    pub session_id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub pool_generation: u64,
    pub slot_id: u64,
    pub transform: wl_output::Transform,
    pub damage: Vec<DamageRect>,
    pub presentation_time_ns: Option<u64>,
    pub cursor: Option<CursorState>,
}

#[derive(Debug)]
pub enum CaptureSessionEvent {
    ConstraintsChanged(SessionConstraints),
    FrameReady(CapturedFrame),
    SlotFrameReady(SlotCapturedFrame),
    SlotReturnedUnused {
        pool_generation: u64,
        slot_id: u64,
        retry_lease: bool,
    },
    CursorUpdated(CursorState),
    Stopped {
        reason: StopReason,
    },
}

#[derive(Debug)]
pub enum CaptureSessionCommand {
    Start {
        session_id: u64,
        target: CaptureTarget,
        cursor_mode: CursorMode,
        start_paused: bool,
        external_buffers: bool,
        event_tx: mpsc::UnboundedSender<CaptureSessionEvent>,
    },
    Pause {
        session_id: u64,
    },
    Resume {
        session_id: u64,
    },
    ReleaseSlot {
        session_id: u64,
        pool_generation: u64,
        slot_index: usize,
    },
    RegisterBuffer {
        session_id: u64,
        pool_generation: u64,
        slot_id: u64,
        buffer: crate::pw_stream::PwBufferExport,
    },
    UnregisterBuffer {
        session_id: u64,
        pool_generation: u64,
        slot_id: u64,
    },
    OfferSlot {
        session_id: u64,
        pool_generation: u64,
        slot_id: u64,
    },
    UpdateFormat {
        session_id: u64,
        format: NegotiatedFormat,
        min_frame_interval: Option<Duration>,
    },
    Stop {
        session_id: u64,
    },
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("failed to connect to Wayland display: {0}")]
    Connect(String),
    #[error("failed to start kylver-pw-wl worker thread: {0}")]
    WorkerSpawn(String),
    #[error("kylver-pw-wl worker thread is not running")]
    WorkerStopped,
    #[error("missing required Wayland protocol global: {0}")]
    MissingGlobal(&'static str),
    #[error("capture target not found: {0:?}")]
    TargetNotFound(CaptureTarget),
    #[error("Wayland image capture failed: {0}")]
    CaptureFailed(String),
    #[error("Wayland snapshot capture timed out after {0:?}")]
    Timeout(Duration),
    #[error("Wayland snapshot capture was cancelled")]
    Cancelled,
    #[error("buffer pool error: {0}")]
    Pool(#[from] PoolError),
    #[error("invalid RGBA image buffer length: expected {expected} bytes, got {actual}")]
    InvalidImageBuffer { expected: usize, actual: usize },
    #[error("invalid image dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("failed to encode captured image: {0}")]
    ImageEncode(String),
}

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
