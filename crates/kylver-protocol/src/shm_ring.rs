//! Zero-`unsafe` double-buffered Linux `memfd` ring for streaming CPU-rasterized Rune instances
//! and incremental `R8` glyph atlas strips from `kylver-shell` to `kylver`.
//!
//! # Binary Layout
//!
//! ```text
//! [0 .. 64)                   RingHeader (64 bytes, little-endian)
//! [64 + s * slot_stride ..)   Slot s (s in 0..RING_SLOTS):
//!     [0 .. instances_bytes)              max_instances * 128 bytes
//!     [instances_bytes .. +atlas_bytes)   atlas_width * atlas_max_height bytes (R8)
//!     [.. slot_stride)                    64-byte alignment padding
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

/// Current binary ring header format version.
pub const RING_VERSION: u32 = 1;

/// Fixed size in bytes of the little-endian [`RingHeader`] at offset `0`.
pub const RING_HEADER_SIZE: usize = 64;

const SLOT_ALIGNMENT: usize = 64;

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
    /// Creating the Linux `memfd` failed.
    #[error("failed to create memfd: {0}")]
    MemfdCreate(#[source] std::io::Error),
    /// Underlying file I/O error.
    #[error("shm ring I/O error: {0}")]
    Io(#[from] std::io::Error),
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
    /// Header format version ([`RING_VERSION`]).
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
        if version != RING_VERSION {
            return Err(ShmRingError::InvalidHeader {
                reason: format!("unsupported ring version {version}, expected {RING_VERSION}"),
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

        if buf[48..RING_HEADER_SIZE].iter().any(|&b| b != 0) {
            return Err(ShmRingError::InvalidHeader {
                reason: "non-zero reserved header bytes".to_owned(),
            });
        }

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
        })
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
    /// `R8` glyph atlas bounds.
    ///
    /// # Errors
    /// Returns [`ShmRingError::InvalidDimensions`] if any dimension is zero, or
    /// [`ShmRingError::Overflow`] if byte sizes overflow `usize` or Wayland's `u32` `byte_size`.
    pub fn new(
        max_instances: u32,
        atlas_width: u32,
        atlas_max_height: u32,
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

        let max_instances_usize =
            usize::try_from(max_instances).map_err(|_| ShmRingError::Overflow)?;
        let atlas_width_usize = usize::try_from(atlas_width).map_err(|_| ShmRingError::Overflow)?;
        let atlas_max_height_usize =
            usize::try_from(atlas_max_height).map_err(|_| ShmRingError::Overflow)?;

        let instances_region_bytes = max_instances_usize
            .checked_mul(INSTANCE_BYTE_SIZE)
            .ok_or(ShmRingError::Overflow)?;
        let atlas_region_bytes = atlas_width_usize
            .checked_mul(atlas_max_height_usize)
            .ok_or(ShmRingError::Overflow)?;
        let raw_slot_bytes = instances_region_bytes
            .checked_add(atlas_region_bytes)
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
        let layout = Self::new(
            header.max_instances,
            header.atlas_width,
            header.atlas_max_height,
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
        RingHeader {
            magic: RING_MAGIC,
            version: RING_VERSION,
            slots: RING_SLOTS as u32,
            instance_byte_size: INSTANCE_BYTE_SIZE as u32,
            max_instances: self.max_instances,
            atlas_width: self.atlas_width,
            atlas_max_height: self.atlas_max_height,
            slot_stride_bytes: self.slot_stride_bytes as u64,
            total_byte_size: self.total_byte_size as u64,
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
        if y_start > y_end || y_end > self.atlas_max_height {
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
        let has_dirty_rows = meta.atlas_dirty_y_start != meta.atlas_dirty_y_end;
        if meta.atlas_dirty_y_start > meta.atlas_dirty_y_end
            || meta.atlas_dirty_y_end > self.atlas_max_height
            || (has_dirty_rows && meta.atlas_dirty_y_end > meta.atlas_height)
        {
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

fn align_up(value: usize, align: usize) -> Result<usize, ShmRingError> {
    let rem = value % align;
    if rem == 0 {
        Ok(value)
    } else {
        value.checked_add(align - rem).ok_or(ShmRingError::Overflow)
    }
}

fn read_u32_le(buf: &[u8; RING_HEADER_SIZE], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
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
        assert!(matches!(
            RingLayout::new(0, 1024, 256),
            Err(ShmRingError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            RingLayout::new(64, 0, 256),
            Err(ShmRingError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            RingLayout::new(64, 1024, 0),
            Err(ShmRingError::InvalidDimensions { .. })
        ));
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

    #[test]
    fn memfd_ring_enforces_strict_bounds_and_header_validation() {
        let layout = RingLayout::new(4, 32, 64).expect("layout should be valid");
        let writer = ShmRingWriter::create("kylver-bounds-test", layout).expect("create ring");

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
}
