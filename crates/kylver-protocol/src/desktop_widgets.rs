// SPDX-License-Identifier: MIT

use thiserror::Error;

pub mod codec;
mod mesh_validate;
pub mod records;
pub mod scene_codec;

pub use codec::{
    CAPABILITIES_WIRE_SIZE, FRAME_SAMPLE_WIRE_SIZE, PRESENTED_ACK_WIRE_SIZE,
    VISIBILITY_UPDATE_WIRE_SIZE, decode_capabilities, decode_frame_sample, decode_presented_ack,
    decode_rejected_diagnostic, decode_visibility_update, encode_capabilities, encode_frame_sample,
    encode_presented_ack, encode_rejected_diagnostic, encode_visibility_update,
};
pub use records::{
    DesktopCapabilities, DesktopDrawRangeRecord, DesktopFrameSample, DesktopMeshRecord,
    DesktopPresentedAck, DesktopRejectedDiagnostic, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopVisibilityUpdate, DesktopWidgetRecord, DrawRangeKind, MeshPointWire,
    TrackEasingWire, TrackKeyframeWire, TrackKindWire, TrackPropertyKind, WireRect,
};
pub use scene_codec::{decode_scene_revision, encode_scene_revision, validate_scene_revision};

pub const DESKTOP_WIRE_MAGIC: [u8; 8] = *b"KYLVDW01";
pub const DESKTOP_WIRE_VERSION: u16 = 1;

pub const FEATURE_RETAINED_PAINTS: u32 = 1 << 0;
pub const FEATURE_TRACK_SAMPLING: u32 = 1 << 1;
pub const FEATURE_PER_WIDGET_VISIBILITY: u32 = 1 << 2;
pub const FEATURE_CAPTURE_EXCLUSION: u32 = 1 << 3;
pub const FEATURE_GROUP_ISOLATION: u32 = 1 << 4;
pub const FEATURE_KNOWN_MASK: u32 = FEATURE_RETAINED_PAINTS
    | FEATURE_TRACK_SAMPLING
    | FEATURE_PER_WIDGET_VISIBILITY
    | FEATURE_CAPTURE_EXCLUSION
    | FEATURE_GROUP_ISOLATION;

pub const WIDGET_FLAG_PRIVATE: u32 = 1 << 0;
pub const WIDGET_FLAG_INTERACTIVE: u32 = 1 << 1;
pub const WIDGET_FLAG_VISIBLE: u32 = 1 << 2;
pub const WIDGET_FLAG_KNOWN_MASK: u32 =
    WIDGET_FLAG_PRIVATE | WIDGET_FLAG_INTERACTIVE | WIDGET_FLAG_VISIBLE;

pub const TRACK_FLAG_REDUCED_MOTION_SNAP: u32 = 1 << 0;
pub const TRACK_FLAG_ALTERNATE: u32 = 1 << 1;
pub const TRACK_FLAG_REVERSE: u32 = 1 << 2;
pub const TRACK_FLAG_KNOWN_MASK: u32 =
    TRACK_FLAG_REDUCED_MOTION_SNAP | TRACK_FLAG_ALTERNATE | TRACK_FLAG_REVERSE;

pub const MAX_WIDGETS_PER_OUTPUT: usize = 16;
pub const MAX_MESHES_PER_WIDGET: usize = 8;
pub const MAX_MESHES_PER_PLANE: usize = 128;
pub const MIN_MESH_DIM: u8 = 2;
pub const MAX_MESH_DIM: u8 = 8;
pub const MAX_POINTS_PER_MESH: usize = 64;
pub const MAX_TRACKS_PER_PLANE: usize = 64;
pub const MAX_DRAW_RANGES_PER_PLANE: usize = 1024;
pub const MAX_CLIP_GROUP_DEPTH: u8 = 16;
pub const MAX_KEYFRAMES_PER_TRACK: usize = 16;
pub const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 256;
pub const MAX_DESKTOP_PAYLOAD_BYTES: usize = 512 * 1024;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DesktopWireError {
    #[error("invalid wire magic bytes")]
    InvalidMagic,
    #[error("unsupported wire version {0}")]
    UnsupportedVersion(u16),
    #[error("unexpected wire frame kind {0}")]
    InvalidFrameKind(u16),
    #[error("buffer too short: need {needed} bytes at offset {offset}, have {available}")]
    Truncated {
        offset: usize,
        needed: usize,
        available: usize,
    },
    #[error("trailing bytes in wire payload: {0}")]
    TrailingBytes(usize),
    #[error("unknown bitflags {value:#x} for {field}")]
    UnknownFlags { field: &'static str, value: u32 },
    #[error("invalid enum tag {value} for {field}")]
    InvalidEnumTag { field: &'static str, value: u8 },
    #[error("non-finite float in {field}")]
    NonFiniteFloat { field: &'static str },
    #[error("value out of range for {field}: {value}")]
    OutOfRange { field: &'static str, value: usize },
    #[error("limit exceeded for {field}: {actual} > {max}")]
    LimitExceeded {
        field: &'static str,
        actual: usize,
        max: usize,
    },
    #[error("count mismatch for {field}: header says {expected}, actual {actual}")]
    CountMismatch {
        field: &'static str,
        expected: usize,
        actual: usize,
    },
    #[error("arithmetic overflow computing {0}")]
    Overflow(&'static str),
    #[error("invalid UTF-8 in diagnostic message")]
    InvalidUtf8,
    #[error("duplicate entry for {0}")]
    DuplicateEntry(&'static str),
    #[error("unbalanced group push/pop stack")]
    UnbalancedGroup,
    #[error("group nesting depth {actual} exceeds maximum {max}")]
    ClipDepthExceeded { actual: u8, max: u8 },
    #[error("invalid mesh dimensions {rows}x{cols}")]
    InvalidMeshDimensions { rows: u8, cols: u8 },
    #[error("mesh point coordinate out of [0, 1] at index {0}")]
    MeshPointOutOfBounds(usize),
    #[error("mesh point color channel out of [0, 1] at index {0}")]
    MeshColorOutOfBounds(usize),
    #[error("invalid fixed mesh corner at index {0}")]
    InvalidMeshCorner(usize),
    #[error("mesh boundary point off its edge at index {0}")]
    InvalidMeshBoundary(usize),
    #[error("mesh boundary points not strictly ordered at index {0}")]
    UnorderedMeshBoundary(usize),
    #[error("degenerate or inverted mesh cell at ({row}, {col})")]
    DegenerateMeshCell { row: usize, col: usize },
    #[error("track keyframe offset {0} out of [0, 1]")]
    InvalidKeyframeOffset(String),
    #[error("cross-widget reference in {0}")]
    CrossWidgetReference(&'static str),
    #[error("invalid rectangle dimensions for {0}")]
    InvalidRect(&'static str),
    #[error("invalid opacity value for {0}")]
    InvalidOpacity(&'static str),
    #[error("invalid corner radius for {0}")]
    InvalidRadius(&'static str),
    #[error("index range out of bounds for {0}")]
    IndexOutOfBounds(&'static str),
    #[error("non-zero reserved bytes in wire header")]
    NonZeroReserved,
}

#[cfg(test)]
mod tests;
