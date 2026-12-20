// SPDX-License-Identifier: MIT

//! Zero-`unsafe` double-buffered Linux `memfd` ring for streaming CPU-rasterized Rune instances,
//! incremental `R8` glyph atlas strips, and incremental RGBA8 `rune::render::ImageAtlas` page
//! updates from `kylver-shell` / `kylver-settings` to `kylver`.
//!
//! # Binary Layout
//!
//! ```text
//! [0 .. 64)                   RingHeader (64 bytes, little-endian)
//! [64 + s * slot_stride ..)   Slot s (s in 0..RING_SLOTS):
//!     [0 .. instances_bytes)                        max_instances * 128 bytes
//!     [instances_bytes .. +atlas_bytes)             atlas_width * atlas_max_height bytes (R8)
//!     [instances_bytes + atlas_bytes .. +img_bytes) optional RGBA8 image atlas delta (v2 only)
//!     [.. slot_stride)                              64-byte alignment padding
//! ```
//!
//! All reads and writes go through [`std::os::unix::fs::FileExt::read_exact_at`] and
//! [`std::os::unix::fs::FileExt::write_all_at`] with overflow-checked byte ranges, avoiding
//! `mmap` aliasing hazards and `unsafe` code entirely.

use std::ffi::CString;
use std::fs::File;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;

use rustix::fs::{MemfdFlags, memfd_create};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Exact size in bytes of a single `rune::render::Instance` record.
pub const INSTANCE_BYTE_SIZE: usize = 128;

/// Number of alternating slots in the double-buffered `memfd` ring.
pub const RING_SLOTS: usize = 2;

/// Default glyph atlas width in texels (`R8`, 1 byte per texel).
pub const DEFAULT_ATLAS_WIDTH: u32 = 1024;

/// Default maximum glyph atlas height in texels (`R8`, 1 byte per texel).
pub const DEFAULT_ATLAS_MAX_HEIGHT: u32 = 2048;

/// Default maximum Rune instance capacity per ring slot.
pub const DEFAULT_MAX_INSTANCES: u32 = 4096;

/// Magic header prefix identifying a `kylver_shell_v1` `memfd` ring (`b"KYLVSHM1"`).
pub const RING_MAGIC: [u8; 8] = *b"KYLVSHM1";

/// Legacy binary ring header format version (instances + `R8` glyph atlas only).
pub const RING_VERSION: u32 = 1;

/// Extended binary ring header format version adding an optional per-slot RGBA8 image atlas region.
pub const RING_VERSION_IMAGES: u32 = 2;

/// Fixed size in bytes of the little-endian [`RingHeader`] at offset `0`.
pub const RING_HEADER_SIZE: usize = 64;

/// Fixed size in bytes of the per-slot RGBA8 image delta header (`payload_len`, `flags`,
/// `page_count`, `record_count`).
pub const IMAGE_PAYLOAD_HEADER_SIZE: usize = 16;

/// Fixed size in bytes of each per-page update record header inside a slot's image delta payload.
pub const IMAGE_PAGE_RECORD_HEADER_SIZE: usize = 32;

/// Image delta header flag bit indicating a full snapshot of pages `0..page_count`.
pub const IMAGE_FLAG_FULL_RESYNC: u32 = 1 << 0;

/// Maximum per-slot RGBA8 image delta region size in bytes (`64 MiB`).
pub const MAX_IMAGE_REGION_BYTES: u32 = 64 * 1024 * 1024;

/// Maximum number of image atlas pages accepted in a single image delta payload.
pub const MAX_IMAGE_ATLAS_PAGES: u32 = 64;

/// Maximum permitted width or height in texels for a single mirrored image atlas page
/// (matches `rune::image::MAX_SIDE`).
pub const MAX_IMAGE_PAGE_DIMENSION: u32 = 8192;

/// Maximum cumulative RGBA8 CPU shadow bytes permitted per panel image atlas mirror (`64 MiB`).
pub const MAX_IMAGE_MIRROR_CPU_BYTES: usize = MAX_IMAGE_REGION_BYTES as usize;

/// Byte alignment applied to each ring slot stride (`64` bytes).
pub const SLOT_ALIGNMENT: usize = 64;

/// Errors produced when validating, creating, writing, or reading a `memfd` ring.
#[derive(Debug, Error)]
pub enum ShmRingError {
    /// One or more ring dimensions are zero or otherwise invalid.
    #[error("invalid shm ring dimensions: {reason}")]
    InvalidDimensions {
        /// Human-readable reason explaining the invalid parameter.
        reason: &'static str,
    },
    /// Byte-offset or size arithmetic overflowed platform or protocol bounds.
    #[error("shm ring size or offset arithmetic overflow")]
    Overflow,
    /// The ring header failed magic, version, or consistency validation.
    #[error("invalid shm ring header: {reason}")]
    InvalidHeader {
        /// Human-readable description of the validation failure.
        reason: String,
    },
    /// Declared or backing file size does not match the ring header layout.
    #[error("shm ring byte size mismatch: expected {expected} bytes, got {actual} bytes")]
    SizeMismatch {
        /// Expected byte length.
        expected: usize,
        /// Actual or declared byte length.
        actual: usize,
    },
    /// Slot index is outside `0..RING_SLOTS`.
    #[error("shm ring slot index {slot_idx} out of bounds (slots = {slots})")]
    SlotOutOfBounds {
        /// Out-of-bounds slot index.
        slot_idx: usize,
        /// Total configured slots.
        slots: usize,
    },
    /// Instance byte slice length is not a multiple of [`INSTANCE_BYTE_SIZE`].
    #[error("instance byte length {byte_len} is not a multiple of {INSTANCE_BYTE_SIZE}")]
    InstanceBytesMisaligned {
        /// Misaligned byte length.
        byte_len: usize,
    },
    /// Requested instance count exceeds the slot's configured capacity.
    #[error("instance count {count} exceeds slot capacity {max_instances}")]
    InstanceCountOutOfBounds {
        /// Requested number of instances.
        count: usize,
        /// Maximum instances configured in the ring layout.
        max_instances: u32,
    },
    /// Dirty atlas row range is inverted or exceeds the ring's `atlas_max_height`.
    #[error("atlas row range {y_start}..{y_end} invalid for max height {max_height}")]
    AtlasRowRangeInvalid {
        /// Inclusive start row.
        y_start: u32,
        /// Exclusive end row.
        y_end: u32,
        /// Configured maximum atlas height.
        max_height: u32,
    },
    /// Atlas byte slice length does not match `(y_end - y_start) * atlas_width`.
    #[error("atlas row buffer length mismatch: expected {expected} bytes, got {actual} bytes")]
    AtlasDataLengthMismatch {
        /// Expected byte length.
        expected: usize,
        /// Provided slice byte length.
        actual: usize,
    },
    /// Committed atlas width does not match the ring layout's configured width.
    #[error("atlas width mismatch: ring expects {expected}, commit declared {actual}")]
    AtlasWidthMismatch {
        /// Configured ring atlas width.
        expected: u32,
        /// Atlas width declared in commit metadata.
        actual: u32,
    },
    /// Buffer provided for reading into had an unexpected length.
    #[error("destination buffer length mismatch: expected {expected} bytes, got {actual} bytes")]
    DestinationLengthMismatch {
        /// Expected byte length.
        expected: usize,
        /// Actual destination slice length.
        actual: usize,
    },
    /// Image atlas delta payload exceeds the slot's configured `image_region_bytes` capacity.
    #[error(
        "image atlas payload {required} bytes exceeds slot image region capacity {capacity} bytes"
    )]
    ImagePayloadTooLarge {
        /// Encoded payload length required in bytes.
        required: usize,
        /// Configured per-slot image region capacity in bytes.
        capacity: usize,
    },
    /// Encoded image atlas delta payload in the ring failed structural validation.
    #[error("invalid image atlas payload: {reason}")]
    InvalidImagePayload {
        /// Human-readable validation failure description.
        reason: String,
    },
    /// Creating the Linux `memfd` failed.
    #[error("failed to create memfd: {0}")]
    MemfdCreate(#[source] std::io::Error),
    /// Underlying file I/O error.
    #[error("shm ring I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Borrowed per-page RGBA8 image atlas update passed to [`ShmRingWriter::write_slot_image_delta`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePageUpdate<'a> {
    /// Zero-based page index in Rune's `rune::render::ImageAtlas`.
    pub page_idx: u32,
    /// `true` if the page is active (`width > 0 && height > 0`); `false` if emptied/inactive.
    pub active: bool,
    /// Page width in texels (`0` when inactive).
    pub width: u32,
    /// Page height in texels (`0` when inactive).
    pub height: u32,
    /// Inclusive first dirty row in texels (`0` when inactive).
    pub dirty_y_start: u32,
    /// Exclusive last dirty row in texels (`0` when inactive).
    pub dirty_y_end: u32,
    /// Tightly packed straight-alpha RGBA8 bytes for rows `dirty_y_start..dirty_y_end`.
    pub rgba: &'a [u8],
}

/// Owned per-page RGBA8 image atlas update decoded by [`ShmRingReader::read_slot_image_delta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedImagePageUpdate {
    /// Zero-based page index in Rune's `rune::render::ImageAtlas`.
    pub page_idx: u32,
    /// `true` if the page is active; `false` if emptied/inactive.
    pub active: bool,
    /// Page width in texels (`0` when inactive).
    pub width: u32,
    /// Page height in texels (`0` when inactive).
    pub height: u32,
    /// Inclusive first dirty row in texels (`0` when inactive).
    pub dirty_y_start: u32,
    /// Exclusive last dirty row in texels (`0` when inactive).
    pub dirty_y_end: u32,
    /// Tightly packed straight-alpha RGBA8 bytes for rows `dirty_y_start..dirty_y_end`.
    pub rgba: Vec<u8>,
}

/// Decoded per-frame RGBA8 image atlas delta read from a ring slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAtlasDelta {
    /// `true` when this payload carries a full snapshot of pages `0..page_count`.
    pub full_resync: bool,
    /// Total number of pages in the client's `ImageAtlas` (`0` when all images were cleared).
    pub page_count: u32,
    /// Per-page activation, resize, or dirty-row updates for this frame.
    pub updates: Vec<OwnedImagePageUpdate>,
}

/// Computes the exact encoded byte size required to store `updates` in a ring slot's image region,
/// validating every record's dimensions and byte length.
///
/// # Errors
/// Returns [`ShmRingError::InvalidImagePayload`] if any record has inconsistent bounds or
/// [`ShmRingError::Overflow`] if byte-size arithmetic overflows.
pub fn encoded_image_delta_size(updates: &[ImagePageUpdate<'_>]) -> Result<usize, ShmRingError> {
    if updates.len() > MAX_IMAGE_ATLAS_PAGES as usize {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "image update record_count {} exceeds maximum {MAX_IMAGE_ATLAS_PAGES}",
                updates.len()
            ),
        });
    }
    let mut total = IMAGE_PAYLOAD_HEADER_SIZE;
    for rec in updates {
        validate_image_update_record(rec)?;
        total = total
            .checked_add(IMAGE_PAGE_RECORD_HEADER_SIZE)
            .and_then(|v| v.checked_add(rec.rgba.len()))
            .ok_or(ShmRingError::Overflow)?;
    }
    Ok(total)
}

fn validate_image_update_record(rec: &ImagePageUpdate<'_>) -> Result<(), ShmRingError> {
    if !rec.active {
        return validate_inactive_page(rec);
    }
    let width = validate_image_page_dimensions(rec)?;
    validate_image_rows(rec, width)
}

fn validate_inactive_page(rec: &ImagePageUpdate<'_>) -> Result<(), ShmRingError> {
    let cleared = rec.width == 0
        && rec.height == 0
        && rec.dirty_y_start == 0
        && rec.dirty_y_end == 0
        && rec.rgba.is_empty();
    if !cleared {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "inactive image page {} must have zero dimensions, zero dirty range, and empty rgba",
                rec.page_idx
            ),
        });
    }
    Ok(())
}

// Bound the full mirror allocation even when only a few rows are dirty.
fn validate_image_page_dimensions(rec: &ImagePageUpdate<'_>) -> Result<usize, ShmRingError> {
    if rec.width == 0 || rec.height == 0 {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "active image page {} must have non-zero dimensions, got {}x{}",
                rec.page_idx, rec.width, rec.height
            ),
        });
    }
    if rec.width > MAX_IMAGE_PAGE_DIMENSION || rec.height > MAX_IMAGE_PAGE_DIMENSION {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "active image page {} dimensions {}x{} exceed maximum {MAX_IMAGE_PAGE_DIMENSION}",
                rec.page_idx, rec.width, rec.height
            ),
        });
    }
    let width_usize = usize::try_from(rec.width).map_err(|_| ShmRingError::Overflow)?;
    let height_usize = usize::try_from(rec.height).map_err(|_| ShmRingError::Overflow)?;
    let full_page_bytes = width_usize
        .checked_mul(height_usize)
        .and_then(|v| v.checked_mul(4))
        .ok_or(ShmRingError::Overflow)?;
    if full_page_bytes > MAX_IMAGE_MIRROR_CPU_BYTES {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "active image page {} full RGBA footprint {full_page_bytes} bytes exceeds maximum {MAX_IMAGE_MIRROR_CPU_BYTES}",
                rec.page_idx
            ),
        });
    }
    Ok(width_usize)
}

fn validate_image_rows(rec: &ImagePageUpdate<'_>, width: usize) -> Result<(), ShmRingError> {
    if rec.dirty_y_start > rec.dirty_y_end || rec.dirty_y_end > rec.height {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "image page {} dirty rows {}..{} out of bounds for height {}",
                rec.page_idx, rec.dirty_y_start, rec.dirty_y_end, rec.height
            ),
        });
    }
    let dirty_rows =
        usize::try_from(rec.dirty_y_end - rec.dirty_y_start).map_err(|_| ShmRingError::Overflow)?;
    let expected_bytes = dirty_rows
        .checked_mul(width)
        .and_then(|v| v.checked_mul(4))
        .ok_or(ShmRingError::Overflow)?;
    if rec.rgba.len() != expected_bytes {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "image page {} rgba byte length {} does not match expected {}",
                rec.page_idx,
                rec.rgba.len(),
                expected_bytes
            ),
        });
    }
    Ok(())
}

/// Frosted-glass backdrop blur and opacity metadata associated with a panel frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelGlassSpec {
    /// Backdrop blur radius in logical pixels (`0` disables backdrop blur).
    pub blur_px: u32,
    /// Panel opacity in `0..=255` (`255` is fully opaque).
    pub opacity_u8: u8,
}

impl Default for PanelGlassSpec {
    fn default() -> Self {
        Self {
            blur_px: 0,
            opacity_u8: u8::MAX,
        }
    }
}

/// Frame commit metadata mirrored from `kylver_shell_panel_v1.commit_frame`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FrameCommitMeta {
    /// Ring slot index written for this frame (`0..RING_SLOTS`).
    pub slot_idx: u32,
    /// Monotonically increasing frame sequence number.
    pub frame_seq: u32,
    /// Number of 128-byte Rune instances written into `slot_idx`.
    pub instance_count: u32,
    /// First dirty `R8` glyph atlas row (inclusive).
    pub atlas_dirty_y_start: u32,
    /// Last dirty `R8` glyph atlas row (exclusive).
    pub atlas_dirty_y_end: u32,
    /// Current glyph atlas width in texels.
    pub atlas_width: u32,
    /// Current glyph atlas height in texels.
    pub atlas_height: u32,
    /// Frosted-glass backdrop blur and opacity metadata.
    pub glass: PanelGlassSpec,
    /// Whether the panel requests another frame tick (e.g. active spring animation).
    pub wants_next_frame: bool,
}

/// Serialized 64-byte little-endian header written at byte offset `0` of every `memfd` ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingHeader {
    /// Magic signature ([`RING_MAGIC`]).
    pub magic: [u8; 8],
    /// Header format version ([`RING_VERSION`] or [`RING_VERSION_IMAGES`]).
    pub version: u32,
    /// Number of ring slots ([`RING_SLOTS`]).
    pub slots: u32,
    /// Bytes per Rune draw instance ([`INSTANCE_BYTE_SIZE`]).
    pub instance_byte_size: u32,
    /// Maximum instances stored in each ring slot.
    pub max_instances: u32,
    /// Glyph atlas width in texels (`R8`).
    pub atlas_width: u32,
    /// Maximum glyph atlas height in texels (`R8`).
    pub atlas_max_height: u32,
    /// Byte stride between consecutive slots.
    pub slot_stride_bytes: u64,
    /// Total byte length of the ring backing file.
    pub total_byte_size: u64,
    /// Per-slot RGBA8 image atlas delta region capacity in bytes (`0` for v1 rings).
    pub image_region_bytes: u32,
}

impl RingHeader {
    /// Serializes this header into a fixed 64-byte little-endian array.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; RING_HEADER_SIZE] {
        let mut buf = [0_u8; RING_HEADER_SIZE];
        buf[0..8].copy_from_slice(&self.magic);
        buf[8..12].copy_from_slice(&self.version.to_le_bytes());
        buf[12..16].copy_from_slice(&self.slots.to_le_bytes());
        buf[16..20].copy_from_slice(&self.instance_byte_size.to_le_bytes());
        buf[20..24].copy_from_slice(&self.max_instances.to_le_bytes());
        buf[24..28].copy_from_slice(&self.atlas_width.to_le_bytes());
        buf[28..32].copy_from_slice(&self.atlas_max_height.to_le_bytes());
        buf[32..40].copy_from_slice(&self.slot_stride_bytes.to_le_bytes());
        buf[40..48].copy_from_slice(&self.total_byte_size.to_le_bytes());
        if self.version == RING_VERSION_IMAGES {
            buf[48..52].copy_from_slice(&self.image_region_bytes.to_le_bytes());
        }
        buf
    }

    /// Decodes a 64-byte little-endian header and validates its magic, version, and reserved bytes.
    ///
    /// # Errors
    /// Returns [`ShmRingError::InvalidHeader`] if the magic bytes, format version, slot count,
    /// instance size, or reserved padding bytes are invalid.
    pub fn from_bytes(buf: &[u8; RING_HEADER_SIZE]) -> Result<Self, ShmRingError> {
        let mut magic = [0_u8; 8];
        magic.copy_from_slice(&buf[0..8]);
        if magic != RING_MAGIC {
            return Err(ShmRingError::InvalidHeader {
                reason: format!("unexpected magic bytes {magic:?}"),
            });
        }

        let version = read_u32_le(buf, 8);
        if version != RING_VERSION && version != RING_VERSION_IMAGES {
            return Err(ShmRingError::InvalidHeader {
                reason: format!(
                    "unsupported ring version {version}, expected {RING_VERSION} or {RING_VERSION_IMAGES}"
                ),
            });
        }

        let slots = read_u32_le(buf, 12);
        if slots as usize != RING_SLOTS {
            return Err(ShmRingError::InvalidHeader {
                reason: format!("unsupported slot count {slots}, expected {RING_SLOTS}"),
            });
        }

        let instance_byte_size = read_u32_le(buf, 16);
        if instance_byte_size as usize != INSTANCE_BYTE_SIZE {
            return Err(ShmRingError::InvalidHeader {
                reason: format!(
                    "unsupported instance byte size {instance_byte_size}, expected {INSTANCE_BYTE_SIZE}"
                ),
            });
        }

        let image_region_bytes = Self::decode_image_region(buf, version)?;
        Ok(Self {
            magic,
            version,
            slots,
            instance_byte_size,
            max_instances: read_u32_le(buf, 20),
            atlas_width: read_u32_le(buf, 24),
            atlas_max_height: read_u32_le(buf, 28),
            slot_stride_bytes: read_u64_le(buf, 32),
            total_byte_size: read_u64_le(buf, 40),
            image_region_bytes,
        })
    }

    fn decode_image_region(
        buf: &[u8; RING_HEADER_SIZE],
        version: u32,
    ) -> Result<u32, ShmRingError> {
        let (image_region_bytes, reserved_start) = if version == RING_VERSION_IMAGES {
            let bytes = read_u32_le(buf, 48);
            if bytes < IMAGE_PAYLOAD_HEADER_SIZE as u32 || bytes > MAX_IMAGE_REGION_BYTES {
                return Err(ShmRingError::InvalidHeader {
                    reason: format!(
                        "v2 ring image_region_bytes {bytes} must be in {IMAGE_PAYLOAD_HEADER_SIZE}..={MAX_IMAGE_REGION_BYTES}"
                    ),
                });
            }
            (bytes, 52)
        } else {
            (0, 48)
        };
        if buf[reserved_start..].iter().any(|&b| b != 0) {
            return Err(ShmRingError::InvalidHeader {
                reason: "non-zero reserved header bytes".to_owned(),
            });
        }
        Ok(image_region_bytes)
    }
}

/// Overflow-checked byte layout for a double-buffered `memfd` ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLayout {
    max_instances: u32,
    atlas_width: u32,
    atlas_max_height: u32,
    instances_region_bytes: usize,
    atlas_region_bytes: usize,
    image_region_bytes: usize,
    slot_stride_bytes: usize,
    total_byte_size: usize,
}

impl Default for RingLayout {
    fn default() -> Self {
        Self::default_layout()
    }
}

impl RingLayout {
    /// Computes an overflow-checked ring layout for the given per-slot instance capacity and
    /// `R8` glyph atlas bounds (v1 layout without an RGBA8 image atlas region).
    ///
    /// # Errors
    /// Returns [`ShmRingError::InvalidDimensions`] if any dimension is zero, or
    /// [`ShmRingError::Overflow`] if byte sizes overflow `usize` or Wayland's `u32` `byte_size`.
    pub fn new(
        max_instances: u32,
        atlas_width: u32,
        atlas_max_height: u32,
    ) -> Result<Self, ShmRingError> {
        Self::with_image_region(max_instances, atlas_width, atlas_max_height, 0)
    }

    /// Computes an overflow-checked ring layout with an optional per-slot RGBA8 image atlas delta
    /// region (`image_region_bytes`).
    ///
    /// When `image_region_bytes == 0`, produces a standard v1 header ([`RING_VERSION`]); when
    /// `image_region_bytes > 0`, produces a v2 header ([`RING_VERSION_IMAGES`]).
    ///
    /// # Errors
    /// Returns [`ShmRingError::InvalidDimensions`] if any atlas/instance dimension is zero or
    /// `image_region_bytes` exceeds [`MAX_IMAGE_REGION_BYTES`], or [`ShmRingError::Overflow`] if
    /// byte sizes overflow `usize` or Wayland's `u32` `byte_size`.
    pub fn with_image_region(
        max_instances: u32,
        atlas_width: u32,
        atlas_max_height: u32,
        image_region_bytes: u32,
    ) -> Result<Self, ShmRingError> {
        if max_instances == 0 {
            return Err(ShmRingError::InvalidDimensions {
                reason: "max_instances must be greater than zero",
            });
        }
        if atlas_width == 0 {
            return Err(ShmRingError::InvalidDimensions {
                reason: "atlas_width must be greater than zero",
            });
        }
        if atlas_max_height == 0 {
            return Err(ShmRingError::InvalidDimensions {
                reason: "atlas_max_height must be greater than zero",
            });
        }
        if image_region_bytes > 0 && image_region_bytes < IMAGE_PAYLOAD_HEADER_SIZE as u32 {
            return Err(ShmRingError::InvalidDimensions {
                reason: "non-zero image_region_bytes must be at least IMAGE_PAYLOAD_HEADER_SIZE",
            });
        }
        if image_region_bytes > MAX_IMAGE_REGION_BYTES {
            return Err(ShmRingError::InvalidDimensions {
                reason: "image_region_bytes exceeds MAX_IMAGE_REGION_BYTES",
            });
        }

        let max_instances_usize =
            usize::try_from(max_instances).map_err(|_| ShmRingError::Overflow)?;
        let atlas_width_usize = usize::try_from(atlas_width).map_err(|_| ShmRingError::Overflow)?;
        let atlas_max_height_usize =
            usize::try_from(atlas_max_height).map_err(|_| ShmRingError::Overflow)?;
        let image_region_usize =
            usize::try_from(image_region_bytes).map_err(|_| ShmRingError::Overflow)?;

        let instances_region_bytes = max_instances_usize
            .checked_mul(INSTANCE_BYTE_SIZE)
            .ok_or(ShmRingError::Overflow)?;
        let atlas_region_bytes = atlas_width_usize
            .checked_mul(atlas_max_height_usize)
            .ok_or(ShmRingError::Overflow)?;
        let raw_slot_bytes = instances_region_bytes
            .checked_add(atlas_region_bytes)
            .and_then(|v| v.checked_add(image_region_usize))
            .ok_or(ShmRingError::Overflow)?;
        let slot_stride_bytes = align_up(raw_slot_bytes, SLOT_ALIGNMENT)?;
        let slots_total = slot_stride_bytes
            .checked_mul(RING_SLOTS)
            .ok_or(ShmRingError::Overflow)?;
        let total_byte_size = RING_HEADER_SIZE
            .checked_add(slots_total)
            .ok_or(ShmRingError::Overflow)?;

        // Wayland `attach_ring(memfd, byte_size: uint)` carries a 32-bit byte size.
        let _ = u32::try_from(total_byte_size).map_err(|_| ShmRingError::Overflow)?;

        Ok(Self {
            max_instances,
            atlas_width,
            atlas_max_height,
            instances_region_bytes,
            atlas_region_bytes,
            image_region_bytes: image_region_usize,
            slot_stride_bytes,
            total_byte_size,
        })
    }

    /// Returns the default ring layout ([`DEFAULT_MAX_INSTANCES`], [`DEFAULT_ATLAS_WIDTH`],
    /// [`DEFAULT_ATLAS_MAX_HEIGHT`]).
    #[must_use]
    pub fn default_layout() -> Self {
        let instances_region_bytes = (DEFAULT_MAX_INSTANCES as usize) * INSTANCE_BYTE_SIZE;
        let atlas_region_bytes =
            (DEFAULT_ATLAS_WIDTH as usize) * (DEFAULT_ATLAS_MAX_HEIGHT as usize);
        let raw_slot = instances_region_bytes + atlas_region_bytes;
        let slot_stride_bytes = raw_slot.div_ceil(SLOT_ALIGNMENT) * SLOT_ALIGNMENT;
        let total_byte_size = RING_HEADER_SIZE + slot_stride_bytes * RING_SLOTS;
        Self {
            max_instances: DEFAULT_MAX_INSTANCES,
            atlas_width: DEFAULT_ATLAS_WIDTH,
            atlas_max_height: DEFAULT_ATLAS_MAX_HEIGHT,
            instances_region_bytes,
            atlas_region_bytes,
            image_region_bytes: 0,
            slot_stride_bytes,
            total_byte_size,
        }
    }

    /// Reconstructs and validates a [`RingLayout`] from a decoded [`RingHeader`].
    ///
    /// # Errors
    /// Returns an error if the header dimensions are invalid or its precomputed stride/total sizes
    /// disagree with the recomputed layout.
    pub fn from_header(header: &RingHeader) -> Result<Self, ShmRingError> {
        let layout = Self::with_image_region(
            header.max_instances,
            header.atlas_width,
            header.atlas_max_height,
            header.image_region_bytes,
        )?;
        if header.slot_stride_bytes != layout.slot_stride_bytes as u64 {
            return Err(ShmRingError::InvalidHeader {
                reason: format!(
                    "header slot_stride_bytes {} does not match computed {}",
                    header.slot_stride_bytes, layout.slot_stride_bytes
                ),
            });
        }
        if header.total_byte_size != layout.total_byte_size as u64 {
            return Err(ShmRingError::InvalidHeader {
                reason: format!(
                    "header total_byte_size {} does not match computed {}",
                    header.total_byte_size, layout.total_byte_size
                ),
            });
        }
        Ok(layout)
    }

    /// Builds the [`RingHeader`] describing this layout.
    #[must_use]
    pub const fn to_header(&self) -> RingHeader {
        let version = if self.image_region_bytes > 0 {
            RING_VERSION_IMAGES
        } else {
            RING_VERSION
        };
        RingHeader {
            magic: RING_MAGIC,
            version,
            slots: RING_SLOTS as u32,
            instance_byte_size: INSTANCE_BYTE_SIZE as u32,
            max_instances: self.max_instances,
            atlas_width: self.atlas_width,
            atlas_max_height: self.atlas_max_height,
            slot_stride_bytes: self.slot_stride_bytes as u64,
            total_byte_size: self.total_byte_size as u64,
            image_region_bytes: self.image_region_bytes as u32,
        }
    }

    /// Returns the number of alternating slots in the ring ([`RING_SLOTS`]).
    #[must_use]
    pub const fn slots(&self) -> usize {
        RING_SLOTS
    }

    /// Returns the maximum number of 128-byte Rune instances stored per slot.
    #[must_use]
    pub const fn max_instances(&self) -> u32 {
        self.max_instances
    }

    /// Returns the glyph atlas width in texels (`R8`).
    #[must_use]
    pub const fn atlas_width(&self) -> u32 {
        self.atlas_width
    }

    /// Returns the maximum glyph atlas height in texels (`R8`).
    #[must_use]
    pub const fn atlas_max_height(&self) -> u32 {
        self.atlas_max_height
    }

    /// Returns the per-slot instance region size in bytes.
    #[must_use]
    pub const fn instances_region_bytes(&self) -> usize {
        self.instances_region_bytes
    }

    /// Returns the per-slot `R8` glyph atlas region size in bytes.
    #[must_use]
    pub const fn atlas_region_bytes(&self) -> usize {
        self.atlas_region_bytes
    }

    /// Returns the per-slot RGBA8 image atlas delta region size in bytes (`0` for v1 rings).
    #[must_use]
    pub const fn image_region_bytes(&self) -> usize {
        self.image_region_bytes
    }

    /// Returns the aligned byte stride between consecutive ring slots.
    #[must_use]
    pub const fn slot_stride_bytes(&self) -> usize {
        self.slot_stride_bytes
    }

    /// Returns the total byte length of the backing `memfd`.
    #[must_use]
    pub const fn total_byte_size(&self) -> usize {
        self.total_byte_size
    }

    /// Returns the total byte length as `u32` for Wayland `attach_ring(memfd, byte_size)`.
    #[must_use]
    pub fn total_byte_size_u32(&self) -> u32 {
        u32::try_from(self.total_byte_size).unwrap_or(u32::MAX)
    }

    /// Computes the byte offset of the instance region for `slot_idx`.
    ///
    /// # Errors
    /// Returns [`ShmRingError::SlotOutOfBounds`] if `slot_idx >= RING_SLOTS`.
    pub fn slot_instances_offset(&self, slot_idx: usize) -> Result<u64, ShmRingError> {
        if slot_idx >= RING_SLOTS {
            return Err(ShmRingError::SlotOutOfBounds {
                slot_idx,
                slots: RING_SLOTS,
            });
        }
        let slot_offset = slot_idx
            .checked_mul(self.slot_stride_bytes)
            .and_then(|v| v.checked_add(RING_HEADER_SIZE))
            .ok_or(ShmRingError::Overflow)?;
        u64::try_from(slot_offset).map_err(|_| ShmRingError::Overflow)
    }

    /// Computes the byte offset of the `R8` glyph atlas region for `slot_idx`.
    ///
    /// # Errors
    /// Returns [`ShmRingError::SlotOutOfBounds`] if `slot_idx >= RING_SLOTS`.
    pub fn slot_atlas_offset(&self, slot_idx: usize) -> Result<u64, ShmRingError> {
        let instances_offset = self.slot_instances_offset(slot_idx)?;
        let region_bytes =
            u64::try_from(self.instances_region_bytes).map_err(|_| ShmRingError::Overflow)?;
        instances_offset
            .checked_add(region_bytes)
            .ok_or(ShmRingError::Overflow)
    }

    /// Computes the byte offset of the optional RGBA8 image atlas delta region for `slot_idx`.
    ///
    /// # Errors
    /// Returns [`ShmRingError::SlotOutOfBounds`] if `slot_idx >= RING_SLOTS`.
    pub fn slot_image_offset(&self, slot_idx: usize) -> Result<u64, ShmRingError> {
        let atlas_offset = self.slot_atlas_offset(slot_idx)?;
        let atlas_bytes =
            u64::try_from(self.atlas_region_bytes).map_err(|_| ShmRingError::Overflow)?;
        atlas_offset
            .checked_add(atlas_bytes)
            .ok_or(ShmRingError::Overflow)
    }

    /// Computes `(byte_offset, byte_len)` for the `R8` atlas row slice `y_start..y_end` in
    /// `slot_idx`.
    ///
    /// # Errors
    /// Returns [`ShmRingError::SlotOutOfBounds`] or [`ShmRingError::AtlasRowRangeInvalid`] if any
    /// bound is out of range.
    pub fn slot_atlas_rows_range(
        &self,
        slot_idx: usize,
        y_start: u32,
        y_end: u32,
    ) -> Result<(u64, usize), ShmRingError> {
        if !self.contains_atlas_rows(y_start, y_end) {
            return Err(ShmRingError::AtlasRowRangeInvalid {
                y_start,
                y_end,
                max_height: self.atlas_max_height,
            });
        }
        let atlas_base = self.slot_atlas_offset(slot_idx)?;
        let width_u64 = u64::from(self.atlas_width);
        let start_bytes = u64::from(y_start)
            .checked_mul(width_u64)
            .ok_or(ShmRingError::Overflow)?;
        let offset = atlas_base
            .checked_add(start_bytes)
            .ok_or(ShmRingError::Overflow)?;
        let row_count = usize::try_from(y_end - y_start).map_err(|_| ShmRingError::Overflow)?;
        let width_usize = usize::try_from(self.atlas_width).map_err(|_| ShmRingError::Overflow)?;
        let byte_len = row_count
            .checked_mul(width_usize)
            .ok_or(ShmRingError::Overflow)?;
        Ok((offset, byte_len))
    }

    fn contains_atlas_rows(&self, y_start: u32, y_end: u32) -> bool {
        y_start <= y_end && y_end <= self.atlas_max_height
    }

    /// Validates that a [`FrameCommitMeta`] fits safely within this ring layout.
    ///
    /// # Errors
    /// Returns an error if the slot index, instance count, atlas width, atlas height, or dirty
    /// row range is out of bounds.
    pub fn validate_commit(&self, meta: &FrameCommitMeta) -> Result<(), ShmRingError> {
        let slot_idx = usize::try_from(meta.slot_idx).map_err(|_| ShmRingError::Overflow)?;
        if slot_idx >= RING_SLOTS {
            return Err(ShmRingError::SlotOutOfBounds {
                slot_idx,
                slots: RING_SLOTS,
            });
        }
        if meta.instance_count > self.max_instances {
            return Err(ShmRingError::InstanceCountOutOfBounds {
                count: meta.instance_count as usize,
                max_instances: self.max_instances,
            });
        }
        if meta.atlas_width != 0 && meta.atlas_width != self.atlas_width {
            return Err(ShmRingError::AtlasWidthMismatch {
                expected: self.atlas_width,
                actual: meta.atlas_width,
            });
        }
        if meta.atlas_height > self.atlas_max_height {
            return Err(ShmRingError::AtlasRowRangeInvalid {
                y_start: 0,
                y_end: meta.atlas_height,
                max_height: self.atlas_max_height,
            });
        }
        self.validate_dirty_rows(meta)
    }

    fn validate_dirty_rows(&self, meta: &FrameCommitMeta) -> Result<(), ShmRingError> {
        let has_dirty_rows = meta.atlas_dirty_y_start != meta.atlas_dirty_y_end;
        // Empty ranges need only fit the ring; populated ranges must also fit the frame.
        let in_bounds = self.contains_atlas_rows(meta.atlas_dirty_y_start, meta.atlas_dirty_y_end)
            && (!has_dirty_rows || meta.atlas_dirty_y_end <= meta.atlas_height);
        if !in_bounds {
            return Err(ShmRingError::AtlasRowRangeInvalid {
                y_start: meta.atlas_dirty_y_start,
                y_end: meta.atlas_dirty_y_end,
                max_height: meta.atlas_height.min(self.atlas_max_height),
            });
        }
        if has_dirty_rows && meta.atlas_width != self.atlas_width {
            return Err(ShmRingError::AtlasWidthMismatch {
                expected: self.atlas_width,
                actual: meta.atlas_width,
            });
        }
        Ok(())
    }
}

fn validate_page_index(page_idx: u32, page_count: u32) -> Result<(), ShmRingError> {
    if page_idx >= page_count {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!(
                "image page index {page_idx} out of bounds for page_count {page_count}"
            ),
        });
    }
    Ok(())
}

fn validate_image_pages(
    page_count: u32,
    updates: &[ImagePageUpdate<'_>],
) -> Result<(), ShmRingError> {
    if page_count > MAX_IMAGE_ATLAS_PAGES {
        return Err(ShmRingError::InvalidImagePayload {
            reason: format!("page_count {page_count} exceeds maximum {MAX_IMAGE_ATLAS_PAGES}"),
        });
    }
    for rec in updates {
        validate_page_index(rec.page_idx, page_count)?;
    }
    Ok(())
}

/// Producer handle (`kylver-shell`) for writing Rune instances and dirty `R8` glyph atlas rows
/// into a double-buffered Linux `memfd` ring.
#[derive(Debug)]
pub struct ShmRingWriter {
    file: File,
    layout: RingLayout,
}

impl ShmRingWriter {
    /// Creates a new `memfd`-backed ring with the specified name and [`RingLayout`], sizes the
    /// backing file, and writes the little-endian [`RingHeader`].
    ///
    /// # Errors
    /// Returns an error if `name` contains an interior NUL byte, `memfd_create` fails, sizing
    /// fails, or writing the header fails.
    pub fn create(name: &str, layout: RingLayout) -> Result<Self, ShmRingError> {
        let c_name = CString::new(name).map_err(|_| ShmRingError::InvalidDimensions {
            reason: "memfd name must not contain interior NUL bytes",
        })?;
        let fd = memfd_create(c_name.as_c_str(), MemfdFlags::CLOEXEC)
            .map_err(|err| ShmRingError::MemfdCreate(std::io::Error::from(err)))?;
        let file = File::from(fd);
        file.set_len(layout.total_byte_size() as u64)?;
        let header_bytes = layout.to_header().to_bytes();
        file.write_all_at(&header_bytes, 0)?;
        Ok(Self { file, layout })
    }

    /// Returns the validated [`RingLayout`] of this writer.
    #[must_use]
    pub const fn layout(&self) -> &RingLayout {
        &self.layout
    }

    /// Returns a borrowed file descriptor suitable for `kylver_shell_panel_v1.attach_ring`.
    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }

    /// Duplicates the underlying `memfd` file descriptor into an owned handle.
    ///
    /// # Errors
    /// Returns [`ShmRingError::Io`] if duplicating the descriptor fails.
    pub fn try_clone_fd(&self) -> Result<OwnedFd, ShmRingError> {
        Ok(OwnedFd::from(self.file.try_clone()?))
    }

    /// Returns the total byte length of the `memfd` ring.
    #[must_use]
    pub const fn byte_size(&self) -> usize {
        self.layout.total_byte_size()
    }

    /// Returns the total byte length as `u32` for `kylver_shell_panel_v1.attach_ring`.
    #[must_use]
    pub fn byte_size_u32(&self) -> u32 {
        self.layout.total_byte_size_u32()
    }

    /// Writes tightly packed 128-byte Rune instances into `slot_idx` and returns the instance
    /// count written.
    ///
    /// # Errors
    /// Returns an error if `slot_idx` is out of bounds, `instance_bytes.len()` is not a multiple
    /// of [`INSTANCE_BYTE_SIZE`], the count exceeds `max_instances`, or writing fails.
    pub fn write_slot_instances(
        &self,
        slot_idx: usize,
        instance_bytes: &[u8],
    ) -> Result<u32, ShmRingError> {
        let offset = self.layout.slot_instances_offset(slot_idx)?;
        if !instance_bytes.len().is_multiple_of(INSTANCE_BYTE_SIZE) {
            return Err(ShmRingError::InstanceBytesMisaligned {
                byte_len: instance_bytes.len(),
            });
        }
        let count = instance_bytes.len() / INSTANCE_BYTE_SIZE;
        if count > self.layout.max_instances as usize {
            return Err(ShmRingError::InstanceCountOutOfBounds {
                count,
                max_instances: self.layout.max_instances,
            });
        }
        if !instance_bytes.is_empty() {
            self.file.write_all_at(instance_bytes, offset)?;
        }
        u32::try_from(count).map_err(|_| ShmRingError::Overflow)
    }

    /// Writes `R8` glyph atlas rows `y_start..y_end` into `slot_idx`.
    ///
    /// # Errors
    /// Returns an error if `slot_idx` or `y_start..y_end` is out of bounds, `rows_r8.len()` does
    /// not equal `(y_end - y_start) * atlas_width`, or writing fails.
    pub fn write_slot_atlas_rows(
        &self,
        slot_idx: usize,
        y_start: u32,
        y_end: u32,
        rows_r8: &[u8],
    ) -> Result<(), ShmRingError> {
        let (offset, expected_len) = self
            .layout
            .slot_atlas_rows_range(slot_idx, y_start, y_end)?;
        if rows_r8.len() != expected_len {
            return Err(ShmRingError::AtlasDataLengthMismatch {
                expected: expected_len,
                actual: rows_r8.len(),
            });
        }
        if !rows_r8.is_empty() {
            self.file.write_all_at(rows_r8, offset)?;
        }
        Ok(())
    }

    /// Encodes and writes an RGBA8 image atlas delta payload into `slot_idx`'s image region.
    ///
    /// Always writes at least the 16-byte image delta header when the ring has an image region so
    /// stale payloads from earlier frames in the same ring slot are never re-read.
    ///
    /// # Errors
    /// Returns an error if `slot_idx` is out of bounds, any update record is invalid, the encoded
    /// payload exceeds `layout().image_region_bytes()`, or writing fails.
    pub fn write_slot_image_delta(
        &self,
        slot_idx: usize,
        full_resync: bool,
        page_count: u32,
        updates: &[ImagePageUpdate<'_>],
    ) -> Result<usize, ShmRingError> {
        let base_offset = self.layout.slot_image_offset(slot_idx)?;
        validate_image_pages(page_count, updates)?;
        let required = encoded_image_delta_size(updates)?;
        let capacity = self.layout.image_region_bytes();
        if capacity == 0 {
            let no_image_state = updates.is_empty() && !full_resync && page_count == 0;
            if no_image_state {
                return Ok(0);
            }
            return Err(ShmRingError::ImagePayloadTooLarge { required, capacity });
        }
        if required > capacity {
            return Err(ShmRingError::ImagePayloadTooLarge { required, capacity });
        }

        let payload_len_u32 = u32::try_from(required).map_err(|_| ShmRingError::Overflow)?;
        let record_count_u32 = u32::try_from(updates.len()).map_err(|_| ShmRingError::Overflow)?;
        let flags = if full_resync {
            IMAGE_FLAG_FULL_RESYNC
        } else {
            0
        };

        let mut header = [0_u8; IMAGE_PAYLOAD_HEADER_SIZE];
        header[0..4].copy_from_slice(&payload_len_u32.to_le_bytes());
        header[4..8].copy_from_slice(&flags.to_le_bytes());
        header[8..12].copy_from_slice(&page_count.to_le_bytes());
        header[12..16].copy_from_slice(&record_count_u32.to_le_bytes());

        let mut cursor = base_offset;
        self.file.write_all_at(&header, cursor)?;
        cursor = cursor
            .checked_add(IMAGE_PAYLOAD_HEADER_SIZE as u64)
            .ok_or(ShmRingError::Overflow)?;

        for rec in updates {
            cursor = self.write_image_record(cursor, rec)?;
        }

        Ok(required)
    }

    fn write_image_record(
        &self,
        mut cursor: u64,
        rec: &ImagePageUpdate<'_>,
    ) -> Result<u64, ShmRingError> {
        let rgba_len_u32 = u32::try_from(rec.rgba.len()).map_err(|_| ShmRingError::Overflow)?;
        let mut rec_hdr = [0_u8; IMAGE_PAGE_RECORD_HEADER_SIZE];
        rec_hdr[0..4].copy_from_slice(&rec.page_idx.to_le_bytes());
        rec_hdr[4..8].copy_from_slice(&u32::from(rec.active).to_le_bytes());
        rec_hdr[8..12].copy_from_slice(&rec.width.to_le_bytes());
        rec_hdr[12..16].copy_from_slice(&rec.height.to_le_bytes());
        rec_hdr[16..20].copy_from_slice(&rec.dirty_y_start.to_le_bytes());
        rec_hdr[20..24].copy_from_slice(&rec.dirty_y_end.to_le_bytes());
        rec_hdr[24..28].copy_from_slice(&rgba_len_u32.to_le_bytes());
        // bytes 28..32 reserved = 0
        self.file.write_all_at(&rec_hdr, cursor)?;
        cursor = cursor
            .checked_add(IMAGE_PAGE_RECORD_HEADER_SIZE as u64)
            .ok_or(ShmRingError::Overflow)?;
        if !rec.rgba.is_empty() {
            self.file.write_all_at(rec.rgba, cursor)?;
            cursor = cursor
                .checked_add(u64::from(rgba_len_u32))
                .ok_or(ShmRingError::Overflow)?;
        }
        Ok(cursor)
    }
}

impl AsFd for ShmRingWriter {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

/// Consumer handle (`kylver` compositor / `kylver-gpu`) for reading Rune instances and `R8` glyph
/// atlas rows from a client-attached `memfd` ring.
#[derive(Debug)]
pub struct ShmRingReader {
    file: File,
    layout: RingLayout,
}

impl ShmRingReader {
    /// Adopts an [`OwnedFd`] received from `kylver_shell_panel_v1.attach_ring`, validating its
    /// header and backing length against `declared_byte_size`.
    ///
    /// # Errors
    /// Returns an error if the backing file is shorter than `declared_byte_size`, the header is
    /// malformed, or the header's computed size does not match `declared_byte_size`.
    pub fn from_fd(fd: OwnedFd, declared_byte_size: usize) -> Result<Self, ShmRingError> {
        Self::from_file(File::from(fd), declared_byte_size)
    }

    /// Wraps an already-opened [`File`], validating its header and backing length against
    /// `declared_byte_size`.
    ///
    /// # Errors
    /// Returns an error if the file length or header fails validation.
    pub fn from_file(file: File, declared_byte_size: usize) -> Result<Self, ShmRingError> {
        if declared_byte_size < RING_HEADER_SIZE {
            return Err(ShmRingError::SizeMismatch {
                expected: RING_HEADER_SIZE,
                actual: declared_byte_size,
            });
        }
        let actual_len =
            usize::try_from(file.metadata()?.len()).map_err(|_| ShmRingError::Overflow)?;
        if actual_len < declared_byte_size {
            return Err(ShmRingError::SizeMismatch {
                expected: declared_byte_size,
                actual: actual_len,
            });
        }

        let mut header_bytes = [0_u8; RING_HEADER_SIZE];
        file.read_exact_at(&mut header_bytes, 0)?;
        let header = RingHeader::from_bytes(&header_bytes)?;
        let layout = RingLayout::from_header(&header)?;

        if layout.total_byte_size() != declared_byte_size {
            return Err(ShmRingError::SizeMismatch {
                expected: layout.total_byte_size(),
                actual: declared_byte_size,
            });
        }

        Ok(Self { file, layout })
    }

    /// Returns the validated [`RingLayout`] read from the ring header.
    #[must_use]
    pub const fn layout(&self) -> &RingLayout {
        &self.layout
    }

    /// Returns the total byte length of the ring backing file.
    #[must_use]
    pub const fn byte_size(&self) -> usize {
        self.layout.total_byte_size()
    }

    /// Returns a borrowed file descriptor for the underlying `memfd`.
    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }

    /// Reads `instance_count` 128-byte Rune instances from `slot_idx`, resizing `dst` to the exact
    /// byte length (`instance_count * INSTANCE_BYTE_SIZE`).
    ///
    /// # Errors
    /// Returns an error if `slot_idx` or `instance_count` is out of bounds or reading fails.
    pub fn read_slot_instances(
        &self,
        slot_idx: usize,
        instance_count: u32,
        dst: &mut Vec<u8>,
    ) -> Result<(), ShmRingError> {
        let byte_len = self.checked_instance_byte_len(instance_count)?;
        dst.resize(byte_len, 0);
        self.read_slot_instances_into(slot_idx, instance_count, dst.as_mut_slice())
    }

    /// Reads `instance_count` 128-byte Rune instances from `slot_idx` into a pre-sized slice.
    ///
    /// # Errors
    /// Returns an error if `slot_idx` or `instance_count` is out of bounds, `dst.len()` does not
    /// equal `instance_count * INSTANCE_BYTE_SIZE`, or reading fails.
    pub fn read_slot_instances_into(
        &self,
        slot_idx: usize,
        instance_count: u32,
        dst: &mut [u8],
    ) -> Result<(), ShmRingError> {
        let offset = self.layout.slot_instances_offset(slot_idx)?;
        let expected_len = self.checked_instance_byte_len(instance_count)?;
        if dst.len() != expected_len {
            return Err(ShmRingError::DestinationLengthMismatch {
                expected: expected_len,
                actual: dst.len(),
            });
        }
        if !dst.is_empty() {
            self.file.read_exact_at(dst, offset)?;
        }
        Ok(())
    }

    /// Reads `R8` glyph atlas rows `y_start..y_end` from `slot_idx`, resizing `dst` to the exact
    /// byte length (`(y_end - y_start) * atlas_width`).
    ///
    /// # Errors
    /// Returns an error if `slot_idx` or `y_start..y_end` is out of bounds or reading fails.
    pub fn read_slot_atlas_rows(
        &self,
        slot_idx: usize,
        y_start: u32,
        y_end: u32,
        dst: &mut Vec<u8>,
    ) -> Result<(), ShmRingError> {
        let (_, expected_len) = self
            .layout
            .slot_atlas_rows_range(slot_idx, y_start, y_end)?;
        dst.resize(expected_len, 0);
        self.read_slot_atlas_rows_into(slot_idx, y_start, y_end, dst.as_mut_slice())
    }

    /// Reads `R8` glyph atlas rows `y_start..y_end` from `slot_idx` into a pre-sized slice.
    ///
    /// # Errors
    /// Returns an error if `slot_idx` or `y_start..y_end` is out of bounds, `dst.len()` does not
    /// match `(y_end - y_start) * atlas_width`, or reading fails.
    pub fn read_slot_atlas_rows_into(
        &self,
        slot_idx: usize,
        y_start: u32,
        y_end: u32,
        dst: &mut [u8],
    ) -> Result<(), ShmRingError> {
        let (offset, expected_len) = self
            .layout
            .slot_atlas_rows_range(slot_idx, y_start, y_end)?;
        if dst.len() != expected_len {
            return Err(ShmRingError::DestinationLengthMismatch {
                expected: expected_len,
                actual: dst.len(),
            });
        }
        if !dst.is_empty() {
            self.file.read_exact_at(dst, offset)?;
        }
        Ok(())
    }

    /// Reads and validates the optional per-slot RGBA8 image atlas delta from `slot_idx`.
    ///
    /// Returns `Ok(None)` for v1 rings (no image region) or when the slot has `payload_len == 0`.
    ///
    /// # Errors
    /// Returns an error if `slot_idx` is out of bounds, the encoded header or any page record
    /// fails bounds/consistency validation, or reading from `memfd` fails.
    pub fn read_slot_image_delta(
        &self,
        slot_idx: usize,
    ) -> Result<Option<ImageAtlasDelta>, ShmRingError> {
        let base_offset = self.layout.slot_image_offset(slot_idx)?;
        let capacity = self.layout.image_region_bytes();
        if capacity == 0 {
            return Ok(None);
        }
        let mut header = [0_u8; IMAGE_PAYLOAD_HEADER_SIZE];
        self.file.read_exact_at(&mut header, base_offset)?;
        let Some(delta) = ImageDeltaHeader::decode(&header, capacity)? else {
            return Ok(None);
        };

        let mut body = vec![0_u8; delta.body_len];
        if !body.is_empty() {
            let body_offset = base_offset
                .checked_add(IMAGE_PAYLOAD_HEADER_SIZE as u64)
                .ok_or(ShmRingError::Overflow)?;
            self.file.read_exact_at(&mut body, body_offset)?;
        }
        delta.decode_body(&body).map(Some)
    }

    fn checked_instance_byte_len(&self, instance_count: u32) -> Result<usize, ShmRingError> {
        let count = usize::try_from(instance_count).map_err(|_| ShmRingError::Overflow)?;
        if instance_count > self.layout.max_instances {
            return Err(ShmRingError::InstanceCountOutOfBounds {
                count,
                max_instances: self.layout.max_instances,
            });
        }
        count
            .checked_mul(INSTANCE_BYTE_SIZE)
            .ok_or(ShmRingError::Overflow)
    }
}

impl AsFd for ShmRingReader {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

/// Validated bounds for allocating and decoding one image delta.
struct ImageDeltaHeader {
    body_len: usize,
    full_resync: bool,
    page_count: u32,
    record_count: u32,
}

impl ImageDeltaHeader {
    fn decode(
        header: &[u8; IMAGE_PAYLOAD_HEADER_SIZE],
        capacity: usize,
    ) -> Result<Option<Self>, ShmRingError> {
        let payload_len = read_u32_le_slice(header, 0) as usize;
        if payload_len == 0 {
            return Ok(None);
        }
        if payload_len < IMAGE_PAYLOAD_HEADER_SIZE || payload_len > capacity {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image payload_len {payload_len} out of bounds for capacity {capacity}"
                ),
            });
        }

        let flags = read_u32_le_slice(header, 4);
        if (flags & !IMAGE_FLAG_FULL_RESYNC) != 0 {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!("unsupported image delta flags {flags:#x}"),
            });
        }
        let full_resync = (flags & IMAGE_FLAG_FULL_RESYNC) != 0;
        let page_count = read_u32_le_slice(header, 8);
        if page_count > MAX_IMAGE_ATLAS_PAGES {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image page_count {page_count} exceeds maximum {MAX_IMAGE_ATLAS_PAGES}"
                ),
            });
        }
        let record_count = read_u32_le_slice(header, 12);
        if record_count > MAX_IMAGE_ATLAS_PAGES {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image record_count {record_count} exceeds maximum {MAX_IMAGE_ATLAS_PAGES}"
                ),
            });
        }
        let body_len = payload_len - IMAGE_PAYLOAD_HEADER_SIZE;
        let min_body_len = (record_count as usize)
            .checked_mul(IMAGE_PAGE_RECORD_HEADER_SIZE)
            .ok_or(ShmRingError::Overflow)?;
        if body_len < min_body_len {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image payload body {body_len} bytes too small for {record_count} records"
                ),
            });
        }

        Ok(Some(Self {
            body_len,
            full_resync,
            page_count,
            record_count,
        }))
    }

    fn decode_body(&self, body: &[u8]) -> Result<ImageAtlasDelta, ShmRingError> {
        let mut updates = Vec::with_capacity(self.record_count as usize);
        let mut pos = 0_usize;
        for _ in 0..self.record_count {
            updates.push(self.decode_record(body, &mut pos)?);
        }

        if pos != body.len() {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image payload has {} trailing unparsed bytes",
                    body.len() - pos
                ),
            });
        }

        Ok(ImageAtlasDelta {
            full_resync: self.full_resync,
            page_count: self.page_count,
            updates,
        })
    }

    fn decode_record(
        &self,
        body: &[u8],
        pos: &mut usize,
    ) -> Result<OwnedImagePageUpdate, ShmRingError> {
        let hdr_end = pos
            .checked_add(IMAGE_PAGE_RECORD_HEADER_SIZE)
            .ok_or(ShmRingError::Overflow)?;
        if hdr_end > body.len() {
            return Err(ShmRingError::InvalidImagePayload {
                reason: "truncated image page record header".to_owned(),
            });
        }
        let hdr = &body[*pos..hdr_end];
        *pos = hdr_end;

        let page_idx = read_u32_le_slice(hdr, 0);
        let active_raw = read_u32_le_slice(hdr, 4);
        let width = read_u32_le_slice(hdr, 8);
        let height = read_u32_le_slice(hdr, 12);
        let dirty_y_start = read_u32_le_slice(hdr, 16);
        let dirty_y_end = read_u32_le_slice(hdr, 20);
        let rgba_len = read_u32_le_slice(hdr, 24) as usize;
        let reserved = read_u32_le_slice(hdr, 28);

        if reserved != 0 {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!("non-zero reserved field {reserved} in image page record"),
            });
        }
        if active_raw > 1 {
            return Err(ShmRingError::InvalidImagePayload {
                reason: format!("invalid image page active flag {active_raw}"),
            });
        }
        let active = active_raw == 1;
        validate_page_index(page_idx, self.page_count)?;
        let data_end = pos.checked_add(rgba_len).ok_or(ShmRingError::Overflow)?;
        if data_end > body.len() {
            return Err(ShmRingError::InvalidImagePayload {
                reason: "truncated image page rgba payload".to_owned(),
            });
        }
        let rgba = &body[*pos..data_end];
        *pos = data_end;

        validate_image_update_record(&ImagePageUpdate {
            page_idx,
            active,
            width,
            height,
            dirty_y_start,
            dirty_y_end,
            rgba,
        })?;

        Ok(OwnedImagePageUpdate {
            page_idx,
            active,
            width,
            height,
            dirty_y_start,
            dirty_y_end,
            rgba: rgba.to_vec(),
        })
    }
}

fn align_up(value: usize, align: usize) -> Result<usize, ShmRingError> {
    let rem = value % align;
    if rem == 0 {
        Ok(value)
    } else {
        value.checked_add(align - rem).ok_or(ShmRingError::Overflow)
    }
}

fn read_u32_le_slice(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

fn read_u32_le(buf: &[u8; RING_HEADER_SIZE], offset: usize) -> u32 {
    read_u32_le_slice(buf, offset)
}

fn read_u64_le(buf: &[u8; RING_HEADER_SIZE], offset: usize) -> u64 {
    u64::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
        buf[offset + 4],
        buf[offset + 5],
        buf[offset + 6],
        buf[offset + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pattern_bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i.wrapping_mul(31) & 0xff) as u8))
            .collect()
    }

    #[test]
    fn default_layout_matches_new_and_header_round_trips() {
        let default_layout = RingLayout::default_layout();
        let computed = RingLayout::new(
            DEFAULT_MAX_INSTANCES,
            DEFAULT_ATLAS_WIDTH,
            DEFAULT_ATLAS_MAX_HEIGHT,
        )
        .expect("default ring layout should succeed");
        assert_eq!(default_layout, computed);

        let header = default_layout.to_header();
        let encoded = header.to_bytes();
        let decoded = RingHeader::from_bytes(&encoded).expect("header should decode");
        assert_eq!(decoded, header);

        let rebuilt = RingLayout::from_header(&decoded).expect("layout should rebuild");
        assert_eq!(rebuilt, default_layout);
    }

    #[test]
    fn layout_rejects_zero_dimensions_and_overflow() {
        for (instances, width, height) in [(0, 1024, 256), (64, 0, 256), (64, 1024, 0)] {
            assert!(matches!(
                RingLayout::new(instances, width, height),
                Err(ShmRingError::InvalidDimensions { .. })
            ));
        }
        assert!(matches!(
            RingLayout::new(u32::MAX, 1024, 2048),
            Err(ShmRingError::Overflow)
        ));
    }

    #[test]
    fn memfd_ring_round_trip_instances_and_partial_and_full_atlas_rows() {
        let layout = RingLayout::new(32, 64, 128).expect("layout should be valid");
        let writer = ShmRingWriter::create("kylver-test-ring", layout).expect("create ring");
        let fd = writer.try_clone_fd().expect("clone memfd");
        let reader = ShmRingReader::from_fd(fd, writer.byte_size()).expect("open reader");

        assert_eq!(reader.layout(), writer.layout());
        assert_eq!(reader.byte_size(), writer.byte_size());

        // Write distinct instances into both alternating slots.
        let slot0_instances = make_pattern_bytes(3 * INSTANCE_BYTE_SIZE, 0x10);
        let slot1_instances = make_pattern_bytes(5 * INSTANCE_BYTE_SIZE, 0x80);
        assert_eq!(
            writer
                .write_slot_instances(0, &slot0_instances)
                .expect("write slot 0 instances"),
            3
        );
        assert_eq!(
            writer
                .write_slot_instances(1, &slot1_instances)
                .expect("write slot 1 instances"),
            5
        );

        // Write a full atlas into slot 0, and two non-overlapping partial dirty ranges into slot 1.
        let full_atlas = make_pattern_bytes(64 * 128, 0x22);
        writer
            .write_slot_atlas_rows(0, 0, 128, &full_atlas)
            .expect("write full atlas");

        let partial_top = make_pattern_bytes(64 * 16, 0x44);
        let partial_mid = make_pattern_bytes(64 * 24, 0x66);
        writer
            .write_slot_atlas_rows(1, 0, 16, &partial_top)
            .expect("write partial top atlas");
        writer
            .write_slot_atlas_rows(1, 32, 56, &partial_mid)
            .expect("write partial mid atlas");

        // Verify empty dirty ranges and zero instances work cleanly.
        writer
            .write_slot_atlas_rows(1, 10, 10, &[])
            .expect("empty dirty range write");

        let mut read_buf = Vec::new();
        reader
            .read_slot_instances(0, 3, &mut read_buf)
            .expect("read slot 0 instances");
        assert_eq!(read_buf, slot0_instances);

        reader
            .read_slot_instances(1, 5, &mut read_buf)
            .expect("read slot 1 instances");
        assert_eq!(read_buf, slot1_instances);

        reader
            .read_slot_instances(0, 0, &mut read_buf)
            .expect("read zero instances");
        assert!(read_buf.is_empty());

        reader
            .read_slot_atlas_rows(0, 0, 128, &mut read_buf)
            .expect("read full atlas");
        assert_eq!(read_buf, full_atlas);

        reader
            .read_slot_atlas_rows(1, 0, 16, &mut read_buf)
            .expect("read partial top");
        assert_eq!(read_buf, partial_top);

        reader
            .read_slot_atlas_rows(1, 32, 56, &mut read_buf)
            .expect("read partial mid");
        assert_eq!(read_buf, partial_mid);

        reader
            .read_slot_atlas_rows(1, 10, 10, &mut read_buf)
            .expect("read empty range");
        assert!(read_buf.is_empty());
    }

    fn assert_invalid_instance_writes_rejected(writer: &ShmRingWriter) {
        // Slot out of bounds
        assert!(matches!(
            writer.write_slot_instances(RING_SLOTS, &[0_u8; INSTANCE_BYTE_SIZE]),
            Err(ShmRingError::SlotOutOfBounds { .. })
        ));
        // Misaligned instance bytes
        assert!(matches!(
            writer.write_slot_instances(0, &[0_u8; INSTANCE_BYTE_SIZE + 1]),
            Err(ShmRingError::InstanceBytesMisaligned { .. })
        ));
        // Instance count exceeds capacity (4)
        assert!(matches!(
            writer.write_slot_instances(0, &[0_u8; 5 * INSTANCE_BYTE_SIZE]),
            Err(ShmRingError::InstanceCountOutOfBounds { .. })
        ));
    }

    fn assert_invalid_atlas_writes_rejected(writer: &ShmRingWriter) {
        // Inverted atlas range
        assert!(matches!(
            writer.write_slot_atlas_rows(0, 10, 5, &[]),
            Err(ShmRingError::AtlasRowRangeInvalid { .. })
        ));
        // Atlas end exceeds max_height (64)
        assert!(matches!(
            writer.write_slot_atlas_rows(0, 0, 65, &vec![0_u8; 32 * 65]),
            Err(ShmRingError::AtlasRowRangeInvalid { .. })
        ));
        // Atlas buffer length mismatch
        assert!(matches!(
            writer.write_slot_atlas_rows(0, 0, 4, &[0_u8; 10]),
            Err(ShmRingError::AtlasDataLengthMismatch { .. })
        ));
    }

    #[test]
    fn memfd_ring_enforces_strict_bounds_and_header_validation() {
        let layout = RingLayout::new(4, 32, 64).expect("layout should be valid");
        let writer = ShmRingWriter::create("kylver-bounds-test", layout).expect("create ring");
        assert_invalid_instance_writes_rejected(&writer);
        assert_invalid_atlas_writes_rejected(&writer);

        // Reader rejects wrong declared byte size
        let fd_bad_size = writer.try_clone_fd().expect("clone fd");
        assert!(matches!(
            ShmRingReader::from_fd(fd_bad_size, writer.byte_size() - 1),
            Err(ShmRingError::SizeMismatch { .. })
        ));

        // Reader enforces slot and count bounds
        let fd_ok = writer.try_clone_fd().expect("clone fd");
        let reader = ShmRingReader::from_fd(fd_ok, writer.byte_size()).expect("open reader");
        let mut buf = Vec::new();
        assert!(matches!(
            reader.read_slot_instances(0, 5, &mut buf),
            Err(ShmRingError::InstanceCountOutOfBounds { .. })
        ));
        assert!(matches!(
            reader.read_slot_instances(RING_SLOTS, 1, &mut buf),
            Err(ShmRingError::SlotOutOfBounds { .. })
        ));
        assert!(matches!(
            reader.read_slot_atlas_rows(0, 10, 65, &mut buf),
            Err(ShmRingError::AtlasRowRangeInvalid { .. })
        ));

        // Corrupt header magic is rejected
        let bad_fd = writer.try_clone_fd().expect("clone fd");
        let bad_file = File::from(bad_fd);
        bad_file
            .write_all_at(b"BADMAGIC", 0)
            .expect("overwrite magic");
        assert!(matches!(
            ShmRingReader::from_file(bad_file, writer.byte_size()),
            Err(ShmRingError::InvalidHeader { .. })
        ));
    }

    #[test]
    fn validate_commit_checks_meta_against_layout() {
        let layout = RingLayout::new(16, 1024, 512).expect("layout");
        let valid = FrameCommitMeta {
            slot_idx: 1,
            frame_seq: 42,
            instance_count: 8,
            atlas_dirty_y_start: 16,
            atlas_dirty_y_end: 64,
            atlas_width: 1024,
            atlas_height: 256,
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 220,
            },
            wants_next_frame: true,
        };
        assert!(layout.validate_commit(&valid).is_ok());

        let mut bad_width = valid;
        bad_width.atlas_width = 512;
        assert!(matches!(
            layout.validate_commit(&bad_width),
            Err(ShmRingError::AtlasWidthMismatch { .. })
        ));

        let mut dirty_past_height = valid;
        dirty_past_height.atlas_dirty_y_end = 300;
        assert!(matches!(
            layout.validate_commit(&dirty_past_height),
            Err(ShmRingError::AtlasRowRangeInvalid { .. })
        ));
    }

    #[test]
    fn ring_replacement_handles_capacity_growth_cleanly() {
        // Start with a compact ring, then replace with a larger ring (simulating attach_ring
        // resize when a panel's instance count or glyph atlas grows).
        let small = RingLayout::new(4, 64, 256).expect("small layout");
        let small_writer = ShmRingWriter::create("panel-small", small).expect("small writer");
        let small_reader = ShmRingReader::from_fd(
            small_writer.try_clone_fd().expect("clone"),
            small_writer.byte_size(),
        )
        .expect("small reader");

        let large = RingLayout::new(64, 1024, 512).expect("large layout");
        let large_writer = ShmRingWriter::create("panel-large", large).expect("large writer");
        let large_reader = ShmRingReader::from_fd(
            large_writer.try_clone_fd().expect("clone"),
            large_writer.byte_size(),
        )
        .expect("large reader");

        assert!(large_reader.byte_size() > small_reader.byte_size());
        assert_eq!(large_reader.layout().max_instances(), 64);
        assert_eq!(large_reader.layout().atlas_max_height(), 512);

        let payload = make_pattern_bytes(10 * INSTANCE_BYTE_SIZE, 0x5a);
        assert_eq!(
            large_writer
                .write_slot_instances(1, &payload)
                .expect("write grown instances"),
            10
        );
        let mut dst = vec![0_u8; 10 * INSTANCE_BYTE_SIZE];
        large_reader
            .read_slot_instances_into(1, 10, &mut dst)
            .expect("read grown instances into fixed slice");
        assert_eq!(dst, payload);

        let atlas_rows = make_pattern_bytes(1024 * 64, 0xa5);
        large_writer
            .write_slot_atlas_rows(1, 256, 320, &atlas_rows)
            .expect("write grown atlas rows");
        let mut atlas_dst = vec![0_u8; 1024 * 64];
        large_reader
            .read_slot_atlas_rows_into(1, 256, 320, &mut atlas_dst)
            .expect("read grown atlas rows into fixed slice");
        assert_eq!(atlas_dst, atlas_rows);
    }

    #[test]
    fn header_rejects_bad_version_slots_reserved_and_stride_mismatch() {
        let layout = RingLayout::new(8, 64, 64).expect("layout");
        let base = layout.to_header().to_bytes();

        let mut bad_version = base;
        bad_version[8..12].copy_from_slice(&99_u32.to_le_bytes());
        assert!(matches!(
            RingHeader::from_bytes(&bad_version),
            Err(ShmRingError::InvalidHeader { .. })
        ));

        let mut bad_slots = base;
        bad_slots[12..16].copy_from_slice(&3_u32.to_le_bytes());
        assert!(matches!(
            RingHeader::from_bytes(&bad_slots),
            Err(ShmRingError::InvalidHeader { .. })
        ));

        let mut bad_reserved = base;
        bad_reserved[63] = 1;
        assert!(matches!(
            RingHeader::from_bytes(&bad_reserved),
            Err(ShmRingError::InvalidHeader { .. })
        ));

        let mut bad_stride = layout.to_header();
        bad_stride.slot_stride_bytes += 64;
        assert!(matches!(
            RingLayout::from_header(&bad_stride),
            Err(ShmRingError::InvalidHeader { .. })
        ));
    }

    #[test]
    fn v2_image_delta_round_trips_full_incremental_and_empty_updates() {
        let layout = RingLayout::with_image_region(32, 64, 128, 65_536).expect("v2 layout");
        let header = layout.to_header();
        assert_eq!(header.version, RING_VERSION_IMAGES);
        assert_eq!(header.image_region_bytes, 65_536);

        let decoded_hdr = RingHeader::from_bytes(&header.to_bytes()).expect("decode v2 header");
        assert_eq!(decoded_hdr, header);
        assert_eq!(
            RingLayout::from_header(&decoded_hdr).expect("layout from v2 header"),
            layout
        );

        let writer = ShmRingWriter::create("kylver-v2-img-test", layout).expect("create v2 ring");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone fd"), writer.byte_size())
                .expect("open v2 reader");

        // Fresh slot has zeroed header -> None.
        assert_eq!(reader.read_slot_image_delta(0).expect("empty slot"), None);
        round_trip_full_resync(&writer, &reader);

        // Overwriting slot 0 with an empty delta (0 records) clears stale data cleanly.
        writer
            .write_slot_image_delta(0, false, 2, &[])
            .expect("write empty incremental delta");
        let empty_delta = reader
            .read_slot_image_delta(0)
            .expect("read cleared slot 0")
            .expect("header present");
        assert!(!empty_delta.full_resync);
        assert_eq!(empty_delta.page_count, 2);
        assert!(empty_delta.updates.is_empty());

        round_trip_partial_rows_and_inactive_page(&writer, &reader);
    }

    fn round_trip_full_resync(writer: &ShmRingWriter, reader: &ShmRingReader) {
        let page0_rgba = make_pattern_bytes(16 * 8 * 4, 0x33);
        let page1_rgba = make_pattern_bytes(8 * 4 * 4, 0x99);
        let updates = [
            ImagePageUpdate {
                page_idx: 0,
                active: true,
                width: 16,
                height: 8,
                dirty_y_start: 0,
                dirty_y_end: 8,
                rgba: &page0_rgba,
            },
            ImagePageUpdate {
                page_idx: 1,
                active: true,
                width: 8,
                height: 4,
                dirty_y_start: 0,
                dirty_y_end: 4,
                rgba: &page1_rgba,
            },
        ];
        let written = writer
            .write_slot_image_delta(0, true, 2, &updates)
            .expect("write full resync delta");
        assert_eq!(
            written,
            encoded_image_delta_size(&updates).expect("encoded size")
        );

        let delta = reader
            .read_slot_image_delta(0)
            .expect("read slot 0")
            .expect("some delta");
        assert!(delta.full_resync);
        assert_eq!(delta.page_count, 2);
        let pages = &delta.updates;
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].rgba, page0_rgba);
        assert_eq!(pages[1].rgba, page1_rgba);
    }

    fn round_trip_partial_rows_and_inactive_page(writer: &ShmRingWriter, reader: &ShmRingReader) {
        // Inactive page update + partial dirty rows on slot 1.
        let partial_rows = make_pattern_bytes(16 * 2 * 4, 0x77);
        let inc = [
            ImagePageUpdate {
                page_idx: 0,
                active: true,
                width: 16,
                height: 8,
                dirty_y_start: 2,
                dirty_y_end: 4,
                rgba: &partial_rows,
            },
            ImagePageUpdate {
                page_idx: 1,
                active: false,
                width: 0,
                height: 0,
                dirty_y_start: 0,
                dirty_y_end: 0,
                rgba: &[],
            },
        ];
        writer
            .write_slot_image_delta(1, false, 2, &inc)
            .expect("write incremental delta");
        let read_inc = reader
            .read_slot_image_delta(1)
            .expect("read slot 1")
            .expect("some inc delta");
        assert!(!read_inc.full_resync);
        assert_eq!(read_inc.updates.len(), 2);
        let partial = &read_inc.updates[0];
        assert_eq!(partial.dirty_y_start, 2);
        assert_eq!(partial.dirty_y_end, 4);
        assert_eq!(partial.rgba, partial_rows);
        let inactive = &read_inc.updates[1];
        assert!(!inactive.active);
        assert!(inactive.rgba.is_empty());
    }

    #[test]
    fn v1_ring_returns_none_for_image_delta_and_rejects_oversized_writes() {
        let v1 = RingLayout::new(16, 64, 64).expect("v1 layout");
        assert_eq!(v1.image_region_bytes(), 0);
        assert_eq!(v1.to_header().version, RING_VERSION);

        let writer = ShmRingWriter::create("kylver-v1-img-test", v1).expect("create v1");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone fd"), writer.byte_size())
                .expect("open v1 reader");
        assert_eq!(reader.read_slot_image_delta(0).expect("v1 read"), None);

        let px = [255_u8; 4 * 4 * 4];
        let rec = [ImagePageUpdate {
            page_idx: 0,
            active: true,
            width: 4,
            height: 4,
            dirty_y_start: 0,
            dirty_y_end: 4,
            rgba: &px,
        }];
        assert!(matches!(
            writer.write_slot_image_delta(0, true, 1, &rec),
            Err(ShmRingError::ImagePayloadTooLarge { capacity: 0, .. })
        ));
        // Out-of-bounds slot_idx must still return SlotOutOfBounds on v1 rings.
        assert!(matches!(
            reader.read_slot_image_delta(RING_SLOTS),
            Err(ShmRingError::SlotOutOfBounds {
                slot_idx: RING_SLOTS,
                slots: RING_SLOTS
            })
        ));
    }

    fn assert_undersized_image_regions_rejected() {
        // Non-zero image_region_bytes < IMAGE_PAYLOAD_HEADER_SIZE (16) must be rejected by both
        // RingLayout::with_image_region and RingHeader::from_bytes.
        for tiny in [1_u32, 4, 15] {
            assert!(matches!(
                RingLayout::with_image_region(16, 64, 64, tiny),
                Err(ShmRingError::InvalidDimensions { .. })
            ));
            let mut hdr_bytes = RingLayout::with_image_region(16, 64, 64, 64)
                .expect("valid v2")
                .to_header()
                .to_bytes();
            hdr_bytes[48..52].copy_from_slice(&tiny.to_le_bytes());
            assert!(matches!(
                RingHeader::from_bytes(&hdr_bytes),
                Err(ShmRingError::InvalidHeader { .. })
            ));
        }
    }

    #[test]
    fn v2_ring_rejects_undersized_image_region_and_malformed_oom_payloads() {
        assert_undersized_image_regions_rejected();

        // Crafted 48-byte OOM bomb (width=65536, height=65536, dirty_y=0..0, rgba=[]) and
        // excessive record_count must be rejected by ShmRingReader::read_slot_image_delta.
        let layout = RingLayout::with_image_region(16, 64, 64, 4096).expect("v2 layout");
        let writer = ShmRingWriter::create("kylver-v2-oom-test", layout).expect("create v2");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone fd"), writer.byte_size())
                .expect("open reader");

        let slot0_img = layout.slot_image_offset(0).expect("slot 0 img offset");
        let mut bomb = vec![0_u8; IMAGE_PAYLOAD_HEADER_SIZE + IMAGE_PAGE_RECORD_HEADER_SIZE];
        let payload_len = bomb.len() as u32;
        bomb[0..4].copy_from_slice(&payload_len.to_le_bytes());
        bomb[4..8].copy_from_slice(&IMAGE_FLAG_FULL_RESYNC.to_le_bytes());
        bomb[8..12].copy_from_slice(&1_u32.to_le_bytes()); // page_count = 1
        bomb[12..16].copy_from_slice(&1_u32.to_le_bytes()); // record_count = 1
        // Record: page_idx=0, active=1, width=65536, height=65536, dirty=0..0, rgba_len=0
        bomb[16..20].copy_from_slice(&0_u32.to_le_bytes());
        bomb[20..24].copy_from_slice(&1_u32.to_le_bytes());
        bomb[24..28].copy_from_slice(&65_536_u32.to_le_bytes());
        bomb[28..32].copy_from_slice(&65_536_u32.to_le_bytes());
        writer
            .file
            .write_all_at(&bomb, slot0_img)
            .expect("write bomb");
        assert!(matches!(
            reader.read_slot_image_delta(0),
            Err(ShmRingError::InvalidImagePayload { .. })
        ));

        // Dimension <= MAX_IMAGE_PAGE_DIMENSION (8192x8192) whose full RGBA footprint (256 MiB)
        // exceeds MAX_IMAGE_MIRROR_CPU_BYTES (64 MiB) must also be rejected.
        bomb[24..28].copy_from_slice(&MAX_IMAGE_PAGE_DIMENSION.to_le_bytes());
        bomb[28..32].copy_from_slice(&MAX_IMAGE_PAGE_DIMENSION.to_le_bytes());
        writer
            .file
            .write_all_at(&bomb, slot0_img)
            .expect("write 8192x8192 bomb");
        assert!(matches!(
            reader.read_slot_image_delta(0),
            Err(ShmRingError::InvalidImagePayload { .. })
        ));

        assert_excessive_record_count_rejected(&writer, &reader, slot0_img);
    }

    fn assert_excessive_record_count_rejected(
        writer: &ShmRingWriter,
        reader: &ShmRingReader,
        slot0_img: u64,
    ) {
        // Excessive record_count (> MAX_IMAGE_ATLAS_PAGES) must be rejected by reader & writer.
        let too_many = MAX_IMAGE_ATLAS_PAGES + 1;
        let many_updates: Vec<ImagePageUpdate<'_>> = (0..too_many)
            .map(|_| ImagePageUpdate {
                page_idx: 0,
                active: false,
                width: 0,
                height: 0,
                dirty_y_start: 0,
                dirty_y_end: 0,
                rgba: &[],
            })
            .collect();
        assert!(matches!(
            writer.write_slot_image_delta(0, false, 1, &many_updates),
            Err(ShmRingError::InvalidImagePayload { .. })
        ));

        let fake_payload_len = (IMAGE_PAYLOAD_HEADER_SIZE
            + (too_many as usize) * IMAGE_PAGE_RECORD_HEADER_SIZE)
            as u32;
        let mut many_hdr = [0_u8; IMAGE_PAYLOAD_HEADER_SIZE];
        many_hdr[0..4].copy_from_slice(&fake_payload_len.to_le_bytes());
        many_hdr[8..12].copy_from_slice(&1_u32.to_le_bytes());
        many_hdr[12..16].copy_from_slice(&too_many.to_le_bytes());
        writer
            .file
            .write_all_at(&many_hdr, slot0_img)
            .expect("write excessive record_count");
        assert!(matches!(
            reader.read_slot_image_delta(0),
            Err(ShmRingError::InvalidImagePayload { .. })
        ));
    }
}
