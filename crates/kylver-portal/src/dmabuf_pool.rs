//! Reusable DMA-BUF descriptor plumbing and `memfd`-backed SHM buffer pool for `kylver-portal`.
//!
//! Provides two coordinated capture buffer paths for `ext-image-copy-capture-v1` → PipeWire
//! video streaming:
//!
//! - **DMA-BUF path:** Pure DRM FourCC ↔ `SPA_VIDEO_FORMAT` ↔ `wl_shm::Format` mapping,
//!   DRM format modifier intersection with `DRM_FORMAT_MOD_INVALID` fallback semantics,
//!   `/dev/dri/renderD*` device resolution by `dev_t`, and `zwp_linux_dmabuf_v1` `wl_buffer`
//!   import from supplied DMA-BUF plane descriptors.
//! - **SHM (`memfd`) fallback path:** 3-slot reusable buffer pool ([`DEFAULT_POOL_SLOTS`]) backed
//!   by `CLOEXEC` anonymous `memfd_create` descriptors exported simultaneously as
//!   `wl_shm_pool`/`wl_buffer` to the Wayland compositor and as `dup`ped `CLOEXEC` FDs for
//!   PipeWire `SPA_DATA_MemFd` — zero extra memcpy between capture and PipeWire delivery.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    fs::{self, File},
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::{FileExt, FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

use pipewire::spa::param::video::VideoFormat;
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use thiserror::Error;
use wayland_client::{
    Dispatch, Proxy, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
    },
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};

/// Default number of reusable buffer slots per capture stream.
pub const DEFAULT_POOL_SLOTS: usize = 3;

/// Upper bound on reusable buffer slots permitted in a single [`ShmBufferPool`].
pub const MAX_POOL_SLOTS: usize = 8;

/// Maximum number of DMA-BUF memory planes accepted by `zwp_linux_dmabuf_v1`.
pub const MAX_DMABUF_PLANES: usize = 4;

/// DRM format modifier representing untiled linear memory layout (`DRM_FORMAT_MOD_LINEAR`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// DRM format modifier sentinel representing an implicit or invalid modifier
/// (`DRM_FORMAT_MOD_INVALID = (0xff << 56) | ((1 << 56) - 1)`).
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Constructs a 32-bit DRM FourCC code from four ASCII bytes.
#[must_use]
pub const fn fourcc_code(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

/// DRM FourCC code for 32-bit little-endian `XRGB8888` (`'XR24'`, memory bytes `B, G, R, X`).
pub const DRM_FORMAT_XRGB8888: u32 = fourcc_code(b'X', b'R', b'2', b'4');

/// DRM FourCC code for 32-bit little-endian `ARGB8888` (`'AR24'`, memory bytes `B, G, R, A`).
pub const DRM_FORMAT_ARGB8888: u32 = fourcc_code(b'A', b'R', b'2', b'4');

/// DRM FourCC code for 32-bit little-endian `XBGR8888` (`'XB24'`, memory bytes `R, G, B, X`).
pub const DRM_FORMAT_XBGR8888: u32 = fourcc_code(b'X', b'B', b'2', b'4');

/// DRM FourCC code for 32-bit little-endian `ABGR8888` (`'AB24'`, memory bytes `R, G, B, A`).
pub const DRM_FORMAT_ABGR8888: u32 = fourcc_code(b'A', b'B', b'2', b'4');

/// Default DRM render-node directory scanned when resolving a `dmabuf_device` `dev_t`.
pub const DEFAULT_DRM_DEVICE_DIR: &str = "/dev/dri";

/// Supported 32-bit packed RGB/BGR pixel formats shared between Wayland, DRM, and PipeWire SPA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 32-bit `XRGB8888` (`DRM_FORMAT_XRGB8888`, `wl_shm::Format::Xrgb8888`, `SPA_VIDEO_FORMAT_BGRx`).
    Xrgb8888,
    /// 32-bit `ARGB8888` (`DRM_FORMAT_ARGB8888`, `wl_shm::Format::Argb8888`, `SPA_VIDEO_FORMAT_BGRA`).
    Argb8888,
    /// 32-bit `XBGR8888` (`DRM_FORMAT_XBGR8888`, `wl_shm::Format::Xbgr8888`, `SPA_VIDEO_FORMAT_RGBx`).
    Xbgr8888,
    /// 32-bit `ABGR8888` (`DRM_FORMAT_ABGR8888`, `wl_shm::Format::Abgr8888`, `SPA_VIDEO_FORMAT_RGBA`).
    Abgr8888,
}

impl PixelFormat {
    /// Canonical preference order used during capture format negotiation.
    pub const PREFERRED_ORDER: [Self; 4] = [
        Self::Xrgb8888,
        Self::Argb8888,
        Self::Xbgr8888,
        Self::Abgr8888,
    ];

    /// Converts a DRM FourCC code into a supported [`PixelFormat`].
    #[must_use]
    pub const fn from_fourcc(fourcc: u32) -> Option<Self> {
        match fourcc {
            DRM_FORMAT_XRGB8888 => Some(Self::Xrgb8888),
            DRM_FORMAT_ARGB8888 => Some(Self::Argb8888),
            DRM_FORMAT_XBGR8888 => Some(Self::Xbgr8888),
            DRM_FORMAT_ABGR8888 => Some(Self::Abgr8888),
            _ => None,
        }
    }

    /// Returns the DRM FourCC code corresponding to this pixel format.
    #[must_use]
    pub const fn to_fourcc(self) -> u32 {
        match self {
            Self::Xrgb8888 => DRM_FORMAT_XRGB8888,
            Self::Argb8888 => DRM_FORMAT_ARGB8888,
            Self::Xbgr8888 => DRM_FORMAT_XBGR8888,
            Self::Abgr8888 => DRM_FORMAT_ABGR8888,
        }
    }

    /// Converts a Wayland `wl_shm::Format` into a supported [`PixelFormat`].
    #[must_use]
    pub const fn from_wl_shm(format: wl_shm::Format) -> Option<Self> {
        match format {
            wl_shm::Format::Xrgb8888 => Some(Self::Xrgb8888),
            wl_shm::Format::Argb8888 => Some(Self::Argb8888),
            wl_shm::Format::Xbgr8888 => Some(Self::Xbgr8888),
            wl_shm::Format::Abgr8888 => Some(Self::Abgr8888),
            _ => None,
        }
    }

    /// Returns the Wayland `wl_shm::Format` corresponding to this pixel format.
    #[must_use]
    pub const fn to_wl_shm(self) -> wl_shm::Format {
        match self {
            Self::Xrgb8888 => wl_shm::Format::Xrgb8888,
            Self::Argb8888 => wl_shm::Format::Argb8888,
            Self::Xbgr8888 => wl_shm::Format::Xbgr8888,
            Self::Abgr8888 => wl_shm::Format::Abgr8888,
        }
    }

    /// Converts a PipeWire SPA [`VideoFormat`] into a supported [`PixelFormat`].
    ///
    /// On little-endian Linux (`x86_64` / `aarch64`), DRM/Wayland `XRGB8888` stores bytes
    /// `[B, G, R, X]` in memory (`SPA_VIDEO_FORMAT_BGRx`), `ARGB8888` stores `[B, G, R, A]`
    /// (`SPA_VIDEO_FORMAT_BGRA`), `XBGR8888` stores `[R, G, B, X]` (`SPA_VIDEO_FORMAT_RGBx`),
    /// and `ABGR8888` stores `[R, G, B, A]` (`SPA_VIDEO_FORMAT_RGBA`).
    #[must_use]
    pub const fn from_spa_video_format(format: VideoFormat) -> Option<Self> {
        match format {
            VideoFormat::BGRx => Some(Self::Xrgb8888),
            VideoFormat::BGRA => Some(Self::Argb8888),
            VideoFormat::RGBx => Some(Self::Xbgr8888),
            VideoFormat::RGBA => Some(Self::Abgr8888),
            _ => None,
        }
    }

    /// Returns the PipeWire SPA [`VideoFormat`] matching the little-endian memory layout of this
    /// pixel format.
    #[must_use]
    pub const fn to_spa_video_format(self) -> VideoFormat {
        match self {
            Self::Xrgb8888 => VideoFormat::BGRx,
            Self::Argb8888 => VideoFormat::BGRA,
            Self::Xbgr8888 => VideoFormat::RGBx,
            Self::Abgr8888 => VideoFormat::RGBA,
        }
    }

    /// Returns the fixed bytes-per-pixel width (`4`) for all supported 32-bit packed formats.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> u32 {
        4
    }

    /// Converts a raw pixel buffer laid out in `self` with row pitch `stride` into tightly packed
    /// `RGBA8` (`[R, G, B, A]`) bytes suitable for [`image::RgbaImage`] and PNG encoding.
    pub fn convert_to_rgba8(
        self,
        src: &[u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<Vec<u8>, PoolError> {
        if height == 0 {
            return Err(PoolError::InvalidGeometry {
                width,
                height,
                reason: "height must be non-zero",
            });
        }
        let row_bytes = checked_row_bytes(width, self)?;
        if stride < row_bytes {
            return Err(PoolError::InvalidGeometry {
                width,
                height,
                reason: "stride is smaller than width * bytes_per_pixel",
            });
        }
        let stride_usize = usize::try_from(stride).map_err(|_| PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "stride to usize",
        })?;
        let height_usize = usize::try_from(height).map_err(|_| PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "height to usize",
        })?;
        let required_src =
            stride_usize
                .checked_mul(height_usize)
                .ok_or(PoolError::ArithmeticOverflow {
                    width,
                    height,
                    operation: "stride * height",
                })?;
        if src.len() < required_src {
            return Err(PoolError::BufferTooSmall {
                expected: required_src,
                actual: src.len(),
            });
        }

        let row_bytes_usize =
            usize::try_from(row_bytes).map_err(|_| PoolError::ArithmeticOverflow {
                width,
                height,
                operation: "row_bytes to usize",
            })?;
        let out_len =
            row_bytes_usize
                .checked_mul(height_usize)
                .ok_or(PoolError::ArithmeticOverflow {
                    width,
                    height,
                    operation: "row_bytes * height",
                })?;
        let mut rgba = Vec::with_capacity(out_len);

        for y in 0..height_usize {
            let row_start = y * stride_usize;
            let row = &src[row_start..row_start + row_bytes_usize];
            for px in row.as_chunks::<4>().0 {
                match self {
                    Self::Xrgb8888 => rgba.extend_from_slice(&[px[2], px[1], px[0], 0xff]),
                    Self::Argb8888 => rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]),
                    Self::Xbgr8888 => rgba.extend_from_slice(&[px[0], px[1], px[2], 0xff]),
                    Self::Abgr8888 => rgba.extend_from_slice(&[px[0], px[1], px[2], px[3]]),
                }
            }
        }
        Ok(rgba)
    }
}

/// Errors produced during format negotiation, geometry validation, DMA-BUF import, or `memfd`
/// pool operations.
#[derive(Debug, Error)]
pub enum PoolError {
    /// Frame dimensions or stride are invalid (zero, negative, or inconsistent).
    #[error("invalid frame geometry {width}x{height}: {reason}")]
    InvalidGeometry {
        /// Requested frame width in pixels.
        width: u32,
        /// Requested frame height in pixels.
        height: u32,
        /// Human-readable validation failure reason.
        reason: &'static str,
    },
    /// Checked arithmetic overflow occurred while computing stride or buffer byte size.
    #[error("checked arithmetic overflow for {width}x{height} during {operation}")]
    ArithmeticOverflow {
        /// Requested frame width in pixels.
        width: u32,
        /// Requested frame height in pixels.
        height: u32,
        /// Name of the checked operation that overflowed.
        operation: &'static str,
    },
    /// Pool slot count was zero or exceeded [`MAX_POOL_SLOTS`].
    #[error("invalid buffer pool slot count {requested} (valid range: 1..={MAX_POOL_SLOTS})")]
    InvalidSlotCount {
        /// Caller-requested slot count.
        requested: usize,
    },
    /// Buffer slot index was out of range for the pool.
    #[error("buffer slot index {index} out of range (pool has {slot_count} slots)")]
    InvalidSlotIndex {
        /// Requested slot index.
        index: usize,
        /// Current slot count in the pool.
        slot_count: usize,
    },
    /// Buffer slot state transition violated the `Free -> Capturing -> QueuedInPipeWire -> Free`
    /// lifecycle.
    #[error("invalid buffer slot {index} transition from {from:?} to {to:?}")]
    InvalidSlotTransition {
        /// Slot index involved in the transition.
        index: usize,
        /// Current slot state.
        from: BufferSlotState,
        /// Attempted target slot state.
        to: BufferSlotState,
    },
    /// Neither DMA-BUF nor SHM yielded a mutually supported pixel format.
    #[error("no compatible capture pixel format found between compositor and consumer")]
    NoCompatibleFormat,
    /// Provided DMA-BUF descriptor was invalid (empty planes, too many planes, or mismatched
    /// geometry).
    #[error("invalid DMA-BUF descriptor: {0}")]
    InvalidDmabufDescriptor(&'static str),
    /// Supplied byte slice was smaller than required by the frame geometry.
    #[error("buffer too small: expected at least {expected} bytes, got {actual}")]
    BufferTooSmall {
        /// Minimum required byte count.
        expected: usize,
        /// Actual provided byte count.
        actual: usize,
    },
    /// `memfd_create` system call failed.
    #[error("memfd_create failed: {0}")]
    MemfdCreate(#[source] io::Error),
    /// `ftruncate` on a newly allocated `memfd` failed.
    #[error("memfd ftruncate failed: {0}")]
    MemfdTruncate(#[source] io::Error),
    /// Duplicating a buffer FD with `CLOEXEC` failed.
    #[error("failed to duplicate buffer FD with CLOEXEC: {0}")]
    FdDup(#[source] io::Error),
    /// Reading or writing `memfd` buffer bytes failed.
    #[error("memfd I/O failed: {0}")]
    MemfdIo(#[source] io::Error),
    /// `zwp_linux_dmabuf_v1` global version does not support `create_immed` (requires v2+).
    #[error("zwp_linux_dmabuf_v1 version {version} does not support create_immed (requires >= 2)")]
    UnsupportedDmabufVersion {
        /// Bound `zwp_linux_dmabuf_v1` protocol version.
        version: u32,
    },
}

/// Validated byte geometry for a packed single-plane 2D video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameGeometry {
    /// Width in pixels (always `>= 1` and fits in `i32`).
    pub width: u32,
    /// Height in pixels (always `>= 1` and fits in `i32`).
    pub height: u32,
    /// Row stride in bytes (`width * bytes_per_pixel`, always fits in `i32`).
    pub stride: u32,
    /// Total frame size in bytes (`stride * height`, always fits in `i32`, `u32`, and `usize`).
    pub byte_size: usize,
}

impl FrameGeometry {
    /// Returns the width as `i32` for Wayland and PipeWire APIs.
    #[must_use]
    pub fn width_i32(self) -> i32 {
        i32::try_from(self.width).unwrap_or(i32::MAX)
    }

    /// Returns the height as `i32` for Wayland and PipeWire APIs.
    #[must_use]
    pub fn height_i32(self) -> i32 {
        i32::try_from(self.height).unwrap_or(i32::MAX)
    }

    /// Returns the stride as `i32` for Wayland `wl_shm_pool::create_buffer` and `spa_chunk.stride`.
    #[must_use]
    pub fn stride_i32(self) -> i32 {
        i32::try_from(self.stride).unwrap_or(i32::MAX)
    }

    /// Returns the total byte size as `i32` for Wayland `wl_shm::create_pool`.
    #[must_use]
    pub fn byte_size_i32(self) -> i32 {
        i32::try_from(self.byte_size).unwrap_or(i32::MAX)
    }

    /// Returns the total byte size as `u32` for PipeWire `spa_data.maxsize` and `spa_chunk.size`.
    #[must_use]
    pub fn byte_size_u32(self) -> u32 {
        u32::try_from(self.byte_size).unwrap_or(u32::MAX)
    }
}

fn checked_row_bytes(width: u32, format: PixelFormat) -> Result<u32, PoolError> {
    if width == 0 {
        return Err(PoolError::InvalidGeometry {
            width,
            height: 0,
            reason: "width must be non-zero",
        });
    }
    let row_bytes =
        width
            .checked_mul(format.bytes_per_pixel())
            .ok_or(PoolError::ArithmeticOverflow {
                width,
                height: 0,
                operation: "width * bytes_per_pixel",
            })?;
    if i32::try_from(row_bytes).is_err() {
        return Err(PoolError::ArithmeticOverflow {
            width,
            height: 0,
            operation: "stride exceeds i32::MAX",
        });
    }
    Ok(row_bytes)
}

/// Computes and validates tightly packed frame geometry with strict checked arithmetic.
///
/// Guarantees that `width`, `height`, `stride = width * 4`, and `byte_size = stride * height`
/// are non-zero and fit within `i32` (required by `wl_shm::create_pool`,
/// `wl_shm_pool::create_buffer`, and PipeWire `SPA_PARAM_BUFFERS`).
pub fn compute_frame_geometry(
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<FrameGeometry, PoolError> {
    if width == 0 || height == 0 {
        return Err(PoolError::InvalidGeometry {
            width,
            height,
            reason: "width and height must both be non-zero",
        });
    }
    if i32::try_from(width).is_err() || i32::try_from(height).is_err() {
        return Err(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "dimensions exceed i32::MAX",
        });
    }

    let stride =
        width
            .checked_mul(format.bytes_per_pixel())
            .ok_or(PoolError::ArithmeticOverflow {
                width,
                height,
                operation: "width * 4",
            })?;
    if i32::try_from(stride).is_err() {
        return Err(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "stride exceeds i32::MAX",
        });
    }

    let byte_size_u32 = stride
        .checked_mul(height)
        .ok_or(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "stride * height",
        })?;
    if i32::try_from(byte_size_u32).is_err() {
        return Err(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "byte_size exceeds i32::MAX",
        });
    }
    let byte_size = usize::try_from(byte_size_u32).map_err(|_| PoolError::ArithmeticOverflow {
        width,
        height,
        operation: "byte_size to usize",
    })?;

    Ok(FrameGeometry {
        width,
        height,
        stride,
        byte_size,
    })
}

/// A DRM FourCC format paired with its supported DRM format modifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmabufFormatOffer {
    /// DRM FourCC code (e.g. [`DRM_FORMAT_XRGB8888`]).
    pub fourcc: u32,
    /// Supported 64-bit DRM format modifiers in preference order.
    pub modifiers: Vec<u64>,
}

/// Buffer transport mechanism chosen during capture format negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferAllocationKind {
    /// Zero-copy GPU DMA-BUF transport with the negotiated DRM format modifier.
    Dmabuf {
        /// Negotiated 64-bit DRM format modifier (or [`DRM_FORMAT_MOD_INVALID`] for implicit).
        modifier: u64,
    },
    /// Shared-memory `memfd` transport (`wl_shm` + PipeWire `SPA_DATA_MemFd`).
    MemFd,
}

/// Negotiated capture format, geometry, and backing buffer transport for a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedFormat {
    /// Selected pixel format.
    pub format: PixelFormat,
    /// Validated frame geometry (dimensions, stride, byte size).
    pub geometry: FrameGeometry,
    /// Selected backing transport (`Dmabuf` or `MemFd`).
    pub allocation: BufferAllocationKind,
}

/// Computes the ordered intersection of compositor-supported and consumer-supported DRM format
/// modifiers.
///
/// Concrete modifiers (anything other than [`DRM_FORMAT_MOD_INVALID`]) are intersected first in
/// compositor preference order with duplicates removed. If no concrete modifier is shared by both
/// sides, [`DRM_FORMAT_MOD_INVALID`] is returned when both sides accept implicit modifiers
/// (explicitly advertising [`DRM_FORMAT_MOD_INVALID`] or an empty modifier list). Otherwise an
/// empty `Vec` is returned so the caller falls back cleanly to `memfd` SHM.
#[must_use]
pub fn intersect_modifiers(compositor_modifiers: &[u64], consumer_modifiers: &[u64]) -> Vec<u64> {
    let mut shared = Vec::new();
    for &modifier in compositor_modifiers {
        if modifier == DRM_FORMAT_MOD_INVALID {
            continue;
        }
        if consumer_modifiers.contains(&modifier) && !shared.contains(&modifier) {
            shared.push(modifier);
        }
    }
    if !shared.is_empty() {
        return shared;
    }

    let compositor_allows_implicit =
        compositor_modifiers.is_empty() || compositor_modifiers.contains(&DRM_FORMAT_MOD_INVALID);
    let consumer_allows_implicit =
        consumer_modifiers.is_empty() || consumer_modifiers.contains(&DRM_FORMAT_MOD_INVALID);

    if compositor_allows_implicit && consumer_allows_implicit {
        vec![DRM_FORMAT_MOD_INVALID]
    } else {
        Vec::new()
    }
}

/// Negotiates the best capture format and transport (`Dmabuf` vs `MemFd`) between compositor
/// session constraints and consumer offers.
///
/// When `allow_dmabuf` is `true`, prefers a shared DMA-BUF `(fourcc, modifier)` pair — preferring
/// concrete modifiers ahead of [`DRM_FORMAT_MOD_INVALID`]. When DMA-BUF is disabled, unavailable
/// (e.g. `llvmpipe`/headless), or has no compatible modifier intersection, falls back cleanly to
/// `memfd` SHM using the compositor's advertised `wl_shm::Format` list.
pub fn select_capture_format(
    width: u32,
    height: u32,
    compositor_dmabuf: &[DmabufFormatOffer],
    consumer_dmabuf: &[DmabufFormatOffer],
    compositor_shm: &[wl_shm::Format],
    allow_dmabuf: bool,
) -> Result<NegotiatedFormat, PoolError> {
    if allow_dmabuf && !compositor_dmabuf.is_empty() && !consumer_dmabuf.is_empty() {
        let mut implicit_candidate: Option<PixelFormat> = None;

        for format in PixelFormat::PREFERRED_ORDER {
            let fourcc = format.to_fourcc();
            let Some(comp_offer) = compositor_dmabuf.iter().find(|o| o.fourcc == fourcc) else {
                continue;
            };
            let Some(cons_offer) = consumer_dmabuf.iter().find(|o| o.fourcc == fourcc) else {
                continue;
            };
            let shared = intersect_modifiers(&comp_offer.modifiers, &cons_offer.modifiers);
            if let Some(&first_mod) = shared.first() {
                if first_mod != DRM_FORMAT_MOD_INVALID {
                    let geometry = compute_frame_geometry(width, height, format)?;
                    return Ok(NegotiatedFormat {
                        format,
                        geometry,
                        allocation: BufferAllocationKind::Dmabuf {
                            modifier: first_mod,
                        },
                    });
                }
                if implicit_candidate.is_none() {
                    implicit_candidate = Some(format);
                }
            }
        }

        if let Some(format) = implicit_candidate {
            let geometry = compute_frame_geometry(width, height, format)?;
            return Ok(NegotiatedFormat {
                format,
                geometry,
                allocation: BufferAllocationKind::Dmabuf {
                    modifier: DRM_FORMAT_MOD_INVALID,
                },
            });
        }
    }

    for format in PixelFormat::PREFERRED_ORDER {
        if compositor_shm.contains(&format.to_wl_shm()) {
            let geometry = compute_frame_geometry(width, height, format)?;
            return Ok(NegotiatedFormat {
                format,
                geometry,
                allocation: BufferAllocationKind::MemFd,
            });
        }
    }

    Err(PoolError::NoCompatibleFormat)
}

/// Decodes a native-endian Linux `dev_t` payload received from
/// `ext_image_copy_capture_session_v1::dmabuf_device`.
///
/// Accepts both 8-byte (`u64`, Linux x86_64/aarch64 glibc/musl) and 4-byte (`u32`) `dev_t` arrays.
#[must_use]
pub fn decode_dmabuf_dev_t(bytes: &[u8]) -> Option<u64> {
    if let Ok(arr) = <[u8; 8]>::try_from(bytes) {
        Some(u64::from_ne_bytes(arr))
    } else if let Ok(arr) = <[u8; 4]>::try_from(bytes) {
        Some(u64::from(u32::from_ne_bytes(arr)))
    } else {
        None
    }
}

/// Decodes a native-endian array of 64-bit DRM format modifiers from
/// `ext_image_copy_capture_session_v1::dmabuf_format`.
#[must_use]
pub fn decode_dmabuf_modifiers(bytes: &[u8]) -> Vec<u64> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect()
}

/// Resolves `/dev/dri/renderD*` (or `card*` fallback) matching the given `dev_t` from
/// `ext_image_copy_capture_session_v1::dmabuf_device`.
#[must_use]
pub fn resolve_render_node_for_dev_t(dev_t: u64) -> Option<PathBuf> {
    resolve_render_node_in_dir(Path::new(DEFAULT_DRM_DEVICE_DIR), dev_t)
}

/// Resolves a DRM render node inside `dir` whose `st_rdev` matches `dev_t`.
///
/// Prefers `renderD*` entries over `card*` entries when both exist.
#[must_use]
pub fn resolve_render_node_in_dir(dir: &Path, dev_t: u64) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut card_fallback: Option<PathBuf> = None;

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let is_render = name.starts_with("renderD");
        let is_card = name.starts_with("card");
        if !is_render && !is_card {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.file_type().is_char_device() {
            continue;
        }
        if meta.rdev() == dev_t {
            if is_render {
                return Some(entry.path());
            }
            if card_fallback.is_none() {
                card_fallback = Some(entry.path());
            }
        }
    }

    card_fallback
}

/// Single memory plane of an externally allocated DMA-BUF object.
#[derive(Debug)]
pub struct DmabufPlane {
    /// Prime DMA-BUF file descriptor (`CLOEXEC`).
    pub fd: OwnedFd,
    /// Zero-based plane index (`0..MAX_DMABUF_PLANES`).
    pub plane_idx: u32,
    /// Byte offset of this plane within `fd`.
    pub offset: u32,
    /// Row stride of this plane in bytes.
    pub stride: u32,
}

/// Descriptor for an externally allocated DMA-BUF ready for `zwp_linux_dmabuf_v1` import and
/// PipeWire `SPA_DATA_DmaBuf` sharing.
#[derive(Debug)]
pub struct DmabufDescriptor {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format matching the DRM FourCC of the DMA-BUF.
    pub format: PixelFormat,
    /// 64-bit DRM format modifier.
    pub modifier: u64,
    /// Ordered plane descriptors (`1..=MAX_DMABUF_PLANES`).
    pub planes: Vec<DmabufPlane>,
}

impl DmabufDescriptor {
    /// Validates descriptor dimensions, plane count, unique plane indices, and per-plane stride
    /// bounds.
    pub fn validate(&self) -> Result<FrameGeometry, PoolError> {
        if self.planes.is_empty() {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor must contain at least one plane",
            ));
        }
        if self.planes.len() > MAX_DMABUF_PLANES {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor exceeds maximum plane count (4)",
            ));
        }
        let geom = compute_frame_geometry(self.width, self.height, self.format)?;
        let mut seen_planes = [false; MAX_DMABUF_PLANES];
        for plane in &self.planes {
            let idx = usize::try_from(plane.plane_idx).unwrap_or(usize::MAX);
            if idx >= MAX_DMABUF_PLANES {
                return Err(PoolError::InvalidDmabufDescriptor(
                    "DMA-BUF plane index exceeds maximum plane count",
                ));
            }
            if seen_planes[idx] {
                return Err(PoolError::InvalidDmabufDescriptor(
                    "DMA-BUF descriptor contains duplicate plane index",
                ));
            }
            seen_planes[idx] = true;
            if i32::try_from(plane.stride).is_err() {
                return Err(PoolError::ArithmeticOverflow {
                    width: self.width,
                    height: self.height,
                    operation: "DMA-BUF plane stride exceeds i32::MAX",
                });
            }
            if plane.stride < geom.stride {
                return Err(PoolError::InvalidDmabufDescriptor(
                    "DMA-BUF plane stride is smaller than minimum row bytes",
                ));
            }
        }
        Ok(geom)
    }

    /// Duplicates plane 0's FD with `CLOEXEC` for sharing into PipeWire `SPA_DATA_DmaBuf`.
    pub fn dup_primary_plane_fd(&self) -> Result<OwnedFd, PoolError> {
        let primary = self
            .planes
            .first()
            .ok_or(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor has no primary plane",
            ))?;
        primary.fd.try_clone().map_err(PoolError::FdDup)
    }
}

/// Imports a validated [`DmabufDescriptor`] into the Wayland compositor as a `wl_buffer` via
/// `zwp_linux_dmabuf_v1::create_params` + `zwp_linux_buffer_params_v1::create_immed`.
///
/// The temporary `zwp_linux_buffer_params_v1` object is destroyed immediately after `create_immed`.
pub fn import_dmabuf_wl_buffer<D, PU, BU>(
    dmabuf_global: &ZwpLinuxDmabufV1,
    desc: &DmabufDescriptor,
    qh: &QueueHandle<D>,
    params_udata: PU,
    buffer_udata: BU,
) -> Result<WlBuffer, PoolError>
where
    D: Dispatch<ZwpLinuxBufferParamsV1, PU> + Dispatch<WlBuffer, BU> + 'static,
    PU: Send + Sync + 'static,
    BU: Send + Sync + 'static,
{
    let version = dmabuf_global.version();
    if version < 2 {
        return Err(PoolError::UnsupportedDmabufVersion { version });
    }
    let geom = desc.validate()?;
    let modifier_hi = (desc.modifier >> 32) as u32;
    let modifier_lo = desc.modifier as u32;

    let params = dmabuf_global.create_params(qh, params_udata);
    for plane in &desc.planes {
        params.add(
            plane.fd.as_fd(),
            plane.plane_idx,
            plane.offset,
            plane.stride,
            modifier_hi,
            modifier_lo,
        );
    }

    let buffer = params.create_immed(
        geom.width_i32(),
        geom.height_i32(),
        desc.format.to_fourcc(),
        zwp_linux_buffer_params_v1::Flags::empty(),
        qh,
        buffer_udata,
    );
    params.destroy();
    Ok(buffer)
}

/// Ownership state of a single slot inside [`ShmBufferPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferSlotState {
    /// Slot is idle and available for the next Wayland capture frame.
    Free,
    /// Slot is currently attached to an in-flight `ext_image_copy_capture_frame_v1`.
    Capturing,
    /// Slot has been handed to PipeWire (`SPA_DATA_MemFd`) and awaits consumer release.
    QueuedInPipeWire,
}

/// Summary count of buffer slots in each [`BufferSlotState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSlotCounts {
    /// Number of slots currently [`BufferSlotState::Free`].
    pub free: usize,
    /// Number of slots currently [`BufferSlotState::Capturing`].
    pub capturing: usize,
    /// Number of slots currently [`BufferSlotState::QueuedInPipeWire`].
    pub queued_in_pipewire: usize,
}

/// A single `memfd`-backed shared-memory capture buffer slot.
///
/// Backed by an anonymous `CLOEXEC` `memfd` sized to `geometry.byte_size`, lazily bound as a
/// Wayland `wl_shm_pool`/`wl_buffer` pair and exportable via [`Self::dup_cloexec_fd`] directly
/// into PipeWire `SPA_DATA_MemFd`.
#[derive(Debug)]
pub struct ShmBufferSlot {
    index: usize,
    file: File,
    geometry: FrameGeometry,
    format: PixelFormat,
    state: BufferSlotState,
    wl_pool: Option<WlShmPool>,
    wl_buffer: Option<WlBuffer>,
}

impl ShmBufferSlot {
    fn allocate(
        index: usize,
        geometry: FrameGeometry,
        format: PixelFormat,
    ) -> Result<Self, PoolError> {
        let name = format!("kylver-portal-shm-{index}");
        let owned_fd = memfd_create(name, MemfdFlags::CLOEXEC)
            .map_err(|err| PoolError::MemfdCreate(io::Error::from(err)))?;
        let byte_size_u64 =
            u64::try_from(geometry.byte_size).map_err(|_| PoolError::ArithmeticOverflow {
                width: geometry.width,
                height: geometry.height,
                operation: "byte_size to u64",
            })?;
        ftruncate(&owned_fd, byte_size_u64)
            .map_err(|err| PoolError::MemfdTruncate(io::Error::from(err)))?;

        Ok(Self {
            index,
            file: File::from(owned_fd),
            geometry,
            format,
            state: BufferSlotState::Free,
            wl_pool: None,
            wl_buffer: None,
        })
    }

    /// Returns this slot's zero-based pool index.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Returns the validated frame geometry of this slot.
    #[must_use]
    pub const fn geometry(&self) -> FrameGeometry {
        self.geometry
    }

    /// Returns the pixel format of this slot.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Returns the current lifecycle state of this slot.
    #[must_use]
    pub const fn state(&self) -> BufferSlotState {
        self.state
    }

    /// Returns a `CLOEXEC`-duplicated [`OwnedFd`] pointing to the underlying `memfd`, suitable
    /// for zero-copy export into PipeWire `SPA_DATA_MemFd`.
    pub fn dup_cloexec_fd(&self) -> Result<OwnedFd, PoolError> {
        self.file
            .as_fd()
            .try_clone_to_owned()
            .map_err(PoolError::FdDup)
    }

    /// Reads the raw pixel bytes from offset `0` of this slot's `memfd` into `out`.
    pub fn read_bytes(&self, out: &mut [u8]) -> Result<(), PoolError> {
        if out.len() < self.geometry.byte_size {
            return Err(PoolError::BufferTooSmall {
                expected: self.geometry.byte_size,
                actual: out.len(),
            });
        }
        self.file
            .read_exact_at(&mut out[..self.geometry.byte_size], 0)
            .map_err(PoolError::MemfdIo)
    }

    /// Reads this slot's `memfd` pixels and converts them into tightly packed `RGBA8` bytes.
    pub fn read_rgba8(&self) -> Result<Vec<u8>, PoolError> {
        let mut raw = vec![0_u8; self.geometry.byte_size];
        self.read_bytes(&mut raw)?;
        self.format.convert_to_rgba8(
            &raw,
            self.geometry.width,
            self.geometry.height,
            self.geometry.stride,
        )
    }

    /// Writes raw pixel bytes at offset `0` of this slot's `memfd`.
    pub fn write_bytes(&self, data: &[u8]) -> Result<(), PoolError> {
        if data.len() > self.geometry.byte_size {
            return Err(PoolError::BufferTooSmall {
                expected: data.len(),
                actual: self.geometry.byte_size,
            });
        }
        self.file.write_all_at(data, 0).map_err(PoolError::MemfdIo)
    }

    /// Creates (or returns the cached) Wayland `wl_buffer` backed by this slot's `memfd`.
    pub fn ensure_wl_buffer<D, PU, BU>(
        &mut self,
        shm: &WlShm,
        qh: &QueueHandle<D>,
        pool_udata: PU,
        buffer_udata: BU,
    ) -> WlBuffer
    where
        D: Dispatch<WlShmPool, PU> + Dispatch<WlBuffer, BU> + 'static,
        PU: Send + Sync + 'static,
        BU: Send + Sync + 'static,
    {
        if let Some(ref buffer) = self.wl_buffer
            && buffer.is_alive()
        {
            return buffer.clone();
        }
        self.destroy_wayland();

        let pool = shm.create_pool(
            self.file.as_fd(),
            self.geometry.byte_size_i32(),
            qh,
            pool_udata,
        );
        let buffer = pool.create_buffer(
            0,
            self.geometry.width_i32(),
            self.geometry.height_i32(),
            self.geometry.stride_i32(),
            self.format.to_wl_shm(),
            qh,
            buffer_udata,
        );
        self.wl_pool = Some(pool);
        self.wl_buffer = Some(buffer.clone());
        buffer
    }

    /// Destroys any attached Wayland `wl_buffer` and `wl_shm_pool` proxies.
    pub fn destroy_wayland(&mut self) {
        if let Some(buffer) = self.wl_buffer.take() {
            buffer.destroy();
        }
        if let Some(pool) = self.wl_pool.take() {
            pool.destroy();
        }
    }
}

impl Drop for ShmBufferSlot {
    fn drop(&mut self) {
        self.destroy_wayland();
    }
}

/// Reusable multi-slot `memfd` SHM buffer pool for a single screen or window capture stream.
#[derive(Debug)]
pub struct ShmBufferPool {
    slots: Vec<ShmBufferSlot>,
    geometry: FrameGeometry,
    format: PixelFormat,
    generation: u64,
}

impl ShmBufferPool {
    /// Allocates a new `memfd` buffer pool with `slot_count` slots (`1..=MAX_POOL_SLOTS`).
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        slot_count: usize,
    ) -> Result<Self, PoolError> {
        if slot_count == 0 || slot_count > MAX_POOL_SLOTS {
            return Err(PoolError::InvalidSlotCount {
                requested: slot_count,
            });
        }
        let geometry = compute_frame_geometry(width, height, format)?;
        let mut slots = Vec::with_capacity(slot_count);
        for index in 0..slot_count {
            slots.push(ShmBufferSlot::allocate(index, geometry, format)?);
        }
        Ok(Self {
            slots,
            geometry,
            format,
            generation: 1,
        })
    }

    /// Allocates a new `memfd` buffer pool with [`DEFAULT_POOL_SLOTS`] (`3`) reusable slots.
    pub fn new_default(width: u32, height: u32, format: PixelFormat) -> Result<Self, PoolError> {
        Self::new(width, height, format, DEFAULT_POOL_SLOTS)
    }

    /// Returns the number of slots in this pool.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` when the pool contains zero slots (always `false` for valid pools).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Returns the current validated frame geometry.
    #[must_use]
    pub const fn geometry(&self) -> FrameGeometry {
        self.geometry
    }

    /// Returns the current pixel format.
    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Returns the monotonic generation counter incremented on every [`Self::resize`].
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns counts of slots in each [`BufferSlotState`].
    #[must_use]
    pub fn counts(&self) -> PoolSlotCounts {
        let mut free = 0;
        let mut capturing = 0;
        let mut queued_in_pipewire = 0;
        for slot in &self.slots {
            match slot.state {
                BufferSlotState::Free => free += 1,
                BufferSlotState::Capturing => capturing += 1,
                BufferSlotState::QueuedInPipeWire => queued_in_pipewire += 1,
            }
        }
        PoolSlotCounts {
            free,
            capturing,
            queued_in_pipewire,
        }
    }

    /// Returns an immutable reference to slot `index`, if in range.
    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&ShmBufferSlot> {
        self.slots.get(index)
    }

    /// Returns a mutable reference to slot `index`, if in range.
    #[must_use]
    pub fn slot_mut(&mut self, index: usize) -> Option<&mut ShmBufferSlot> {
        self.slots.get_mut(index)
    }

    /// Borrows the first [`BufferSlotState::Free`] slot, transitioning it to
    /// [`BufferSlotState::Capturing`].
    ///
    /// Returns `None` if all slots are currently busy capturing or queued in PipeWire.
    pub fn acquire_for_capture(&mut self) -> Option<usize> {
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.state == BufferSlotState::Free)?;
        slot.state = BufferSlotState::Capturing;
        Some(slot.index)
    }

    /// Transitions slot `index` from [`BufferSlotState::Capturing`] to
    /// [`BufferSlotState::QueuedInPipeWire`] once Wayland capture completes and the FD is handed
    /// off to PipeWire.
    pub fn mark_queued_in_pipewire(&mut self, index: usize) -> Result<(), PoolError> {
        let slot_count = self.slots.len();
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(PoolError::InvalidSlotIndex { index, slot_count })?;
        if slot.state != BufferSlotState::Capturing {
            return Err(PoolError::InvalidSlotTransition {
                index,
                from: slot.state,
                to: BufferSlotState::QueuedInPipeWire,
            });
        }
        slot.state = BufferSlotState::QueuedInPipeWire;
        Ok(())
    }

    /// Returns slot `index` back to [`BufferSlotState::Free`] after capture failure, one-shot
    /// completion, or PipeWire buffer release.
    pub fn release_slot(&mut self, index: usize) -> Result<(), PoolError> {
        let slot_count = self.slots.len();
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(PoolError::InvalidSlotIndex { index, slot_count })?;
        if slot.state == BufferSlotState::Free {
            return Err(PoolError::InvalidSlotTransition {
                index,
                from: slot.state,
                to: BufferSlotState::Free,
            });
        }
        slot.state = BufferSlotState::Free;
        Ok(())
    }

    /// Reallocates all slots for a new `(width, height, format)`, cleanly destroying all previous
    /// Wayland proxies and `memfd` descriptors and advancing [`Self::generation`].
    ///
    /// If the new geometry is invalid or allocation fails, the existing pool remains intact.
    pub fn resize(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<(), PoolError> {
        let new_geometry = compute_frame_geometry(width, height, format)?;
        if new_geometry == self.geometry && format == self.format {
            return Ok(());
        }

        let slot_count = self.slots.len();
        let mut new_slots = Vec::with_capacity(slot_count);
        for index in 0..slot_count {
            new_slots.push(ShmBufferSlot::allocate(index, new_geometry, format)?);
        }

        for slot in &mut self.slots {
            slot.destroy_wayland();
        }
        self.slots = new_slots;
        self.geometry = new_geometry;
        self.format = format;
        self.generation = self.generation.saturating_add(1);
        Ok(())
    }

    /// Explicitly destroys Wayland proxies across all slots before disconnecting.
    pub fn destroy_wayland(&mut self) {
        for slot in &mut self.slots {
            slot.destroy_wayland();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use pipewire::spa::param::video::VideoFormat;
    use wayland_client::protocol::wl_shm;

    use super::{
        BufferAllocationKind, BufferSlotState, DEFAULT_POOL_SLOTS, DRM_FORMAT_ABGR8888,
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888,
        DRM_FORMAT_XRGB8888, DmabufFormatOffer, MAX_POOL_SLOTS, PixelFormat, PoolError,
        PoolSlotCounts, ShmBufferPool, compute_frame_geometry, decode_dmabuf_dev_t,
        decode_dmabuf_modifiers, intersect_modifiers, select_capture_format,
    };

    #[test]
    fn fourcc_spa_and_wl_shm_round_trips() {
        let cases = [
            (
                PixelFormat::Xrgb8888,
                DRM_FORMAT_XRGB8888,
                wl_shm::Format::Xrgb8888,
                VideoFormat::BGRx,
            ),
            (
                PixelFormat::Argb8888,
                DRM_FORMAT_ARGB8888,
                wl_shm::Format::Argb8888,
                VideoFormat::BGRA,
            ),
            (
                PixelFormat::Xbgr8888,
                DRM_FORMAT_XBGR8888,
                wl_shm::Format::Xbgr8888,
                VideoFormat::RGBx,
            ),
            (
                PixelFormat::Abgr8888,
                DRM_FORMAT_ABGR8888,
                wl_shm::Format::Abgr8888,
                VideoFormat::RGBA,
            ),
        ];

        for (fmt, fourcc, wl_fmt, spa_fmt) in cases {
            assert_eq!(fmt.to_fourcc(), fourcc);
            assert_eq!(PixelFormat::from_fourcc(fourcc), Some(fmt));
            assert_eq!(fmt.to_wl_shm(), wl_fmt);
            assert_eq!(PixelFormat::from_wl_shm(wl_fmt), Some(fmt));
            assert_eq!(fmt.to_spa_video_format(), spa_fmt);
            assert_eq!(PixelFormat::from_spa_video_format(spa_fmt), Some(fmt));
        }

        assert_eq!(PixelFormat::from_fourcc(0x1234_5678), None);
        assert_eq!(PixelFormat::from_wl_shm(wl_shm::Format::Nv12), None);
        assert_eq!(PixelFormat::from_spa_video_format(VideoFormat::NV12), None);
    }

    #[test]
    fn pixel_format_to_rgba8_swizzles_channels_correctly() {
        // 1x1 pixel with R=0x11, G=0x22, B=0x33, A=0x44
        let xrgb_bytes = [0x33, 0x22, 0x11, 0x00];
        assert_eq!(
            PixelFormat::Xrgb8888
                .convert_to_rgba8(&xrgb_bytes, 1, 1, 4)
                .expect("convert XRGB8888"),
            vec![0x11, 0x22, 0x33, 0xff]
        );

        let argb_bytes = [0x33, 0x22, 0x11, 0x44];
        assert_eq!(
            PixelFormat::Argb8888
                .convert_to_rgba8(&argb_bytes, 1, 1, 4)
                .expect("convert ARGB8888"),
            vec![0x11, 0x22, 0x33, 0x44]
        );

        let xbgr_bytes = [0x11, 0x22, 0x33, 0x00];
        assert_eq!(
            PixelFormat::Xbgr8888
                .convert_to_rgba8(&xbgr_bytes, 1, 1, 4)
                .expect("convert XBGR8888"),
            vec![0x11, 0x22, 0x33, 0xff]
        );

        let abgr_bytes = [0x11, 0x22, 0x33, 0x44];
        assert_eq!(
            PixelFormat::Abgr8888
                .convert_to_rgba8(&abgr_bytes, 1, 1, 4)
                .expect("convert ABGR8888"),
            vec![0x11, 0x22, 0x33, 0x44]
        );
    }

    #[test]
    fn modifier_intersection_and_invalid_fallback() {
        const TILED_A: u64 = 0x0100_0000_0000_0001;
        const TILED_B: u64 = 0x0100_0000_0000_0002;

        // Concrete intersection preserves compositor preference order and deduplicates.
        let shared = intersect_modifiers(
            &[TILED_B, TILED_A, DRM_FORMAT_MOD_LINEAR, TILED_A],
            &[DRM_FORMAT_MOD_LINEAR, TILED_A, DRM_FORMAT_MOD_INVALID],
        );
        assert_eq!(shared, vec![TILED_A, DRM_FORMAT_MOD_LINEAR]);

        // Concrete modifiers take precedence over DRM_FORMAT_MOD_INVALID.
        let concrete_over_invalid = intersect_modifiers(
            &[DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR],
            &[DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR],
        );
        assert_eq!(concrete_over_invalid, vec![DRM_FORMAT_MOD_LINEAR]);

        // When no concrete modifier overlaps, both sides accepting INVALID yields INVALID.
        let invalid_fallback = intersect_modifiers(
            &[TILED_A, DRM_FORMAT_MOD_INVALID],
            &[TILED_B, DRM_FORMAT_MOD_INVALID],
        );
        assert_eq!(invalid_fallback, vec![DRM_FORMAT_MOD_INVALID]);

        // Empty modifier list also permits implicit modifier fallback if peer accepts it.
        assert_eq!(
            intersect_modifiers(&[], &[DRM_FORMAT_MOD_INVALID]),
            vec![DRM_FORMAT_MOD_INVALID]
        );

        // Disjoint concrete modifiers without INVALID produce an empty intersection (SHM fallback).
        assert!(intersect_modifiers(&[TILED_A], &[TILED_B]).is_empty());
    }

    #[test]
    fn select_capture_format_prefers_dmabuf_and_falls_back_to_memfd() {
        const TILED: u64 = 0x0100_0000_0000_0007;

        let comp_dmabuf = vec![
            DmabufFormatOffer {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![TILED, DRM_FORMAT_MOD_LINEAR],
            },
            DmabufFormatOffer {
                fourcc: DRM_FORMAT_ARGB8888,
                modifiers: vec![DRM_FORMAT_MOD_INVALID],
            },
        ];
        let cons_dmabuf = vec![
            DmabufFormatOffer {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            },
            DmabufFormatOffer {
                fourcc: DRM_FORMAT_ARGB8888,
                modifiers: vec![DRM_FORMAT_MOD_INVALID],
            },
        ];
        let comp_shm = [wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888];

        // Prefers concrete DMA-BUF modifier when available.
        let selected =
            select_capture_format(1920, 1080, &comp_dmabuf, &cons_dmabuf, &comp_shm, true)
                .expect("select concrete DMA-BUF");
        assert_eq!(selected.format, PixelFormat::Xrgb8888);
        assert_eq!(
            selected.allocation,
            BufferAllocationKind::Dmabuf {
                modifier: DRM_FORMAT_MOD_LINEAR
            }
        );
        assert_eq!(selected.geometry.stride, 1920 * 4);

        // Disabling DMA-BUF (e.g. llvmpipe/headless) cleanly selects MemFd.
        let shm_only =
            select_capture_format(1920, 1080, &comp_dmabuf, &cons_dmabuf, &comp_shm, false)
                .expect("select MemFd when dmabuf disabled");
        assert_eq!(shm_only.format, PixelFormat::Xrgb8888);
        assert_eq!(shm_only.allocation, BufferAllocationKind::MemFd);

        // Incompatible DMA-BUF modifiers cleanly fall back to MemFd.
        let mismatched_cons = vec![DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![0xdead_beef],
        }];
        let fallback = select_capture_format(
            1280,
            720,
            &comp_dmabuf,
            &mismatched_cons,
            &[wl_shm::Format::Argb8888],
            true,
        )
        .expect("fall back to MemFd");
        assert_eq!(fallback.format, PixelFormat::Argb8888);
        assert_eq!(fallback.allocation, BufferAllocationKind::MemFd);
    }

    #[test]
    fn checked_geometry_rejects_zero_and_stride_overflow() {
        assert!(matches!(
            compute_frame_geometry(0, 100, PixelFormat::Xrgb8888),
            Err(PoolError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_frame_geometry(100, 0, PixelFormat::Xrgb8888),
            Err(PoolError::InvalidGeometry { .. })
        ));
        // width * 4 overflows u32
        assert!(matches!(
            compute_frame_geometry(u32::MAX / 2, 1, PixelFormat::Xrgb8888),
            Err(PoolError::ArithmeticOverflow { .. })
        ));
        // stride fits in u32 but exceeds i32::MAX
        assert!(matches!(
            compute_frame_geometry((i32::MAX as u32) / 4 + 1, 1, PixelFormat::Xrgb8888),
            Err(PoolError::ArithmeticOverflow { .. })
        ));
        // stride * height overflows i32::MAX
        assert!(matches!(
            compute_frame_geometry(65_536, 16_384, PixelFormat::Xrgb8888),
            Err(PoolError::ArithmeticOverflow { .. })
        ));
    }

    #[test]
    fn memfd_shm_pool_allocation_borrow_return_and_resize_lifecycle() {
        let mut pool = ShmBufferPool::new_default(64, 32, PixelFormat::Argb8888)
            .expect("allocate 3-slot memfd pool");
        assert_eq!(pool.len(), DEFAULT_POOL_SLOTS);
        assert_eq!(pool.generation(), 1);
        assert_eq!(pool.geometry().stride, 256);
        assert_eq!(pool.geometry().byte_size, 64 * 32 * 4);
        assert_eq!(
            pool.counts(),
            PoolSlotCounts {
                free: 3,
                capturing: 0,
                queued_in_pipewire: 0,
            }
        );

        // Acquire all 3 slots; 4th acquire must return None.
        let s0 = pool.acquire_for_capture().expect("slot 0");
        let s1 = pool.acquire_for_capture().expect("slot 1");
        let s2 = pool.acquire_for_capture().expect("slot 2");
        assert_eq!((s0, s1, s2), (0, 1, 2));
        assert_eq!(pool.acquire_for_capture(), None);

        // Write BGRA pixels into slot 0 and verify dup_cloexec_fd + RGBA8 conversion.
        let mut bgra = vec![0_u8; pool.geometry().byte_size];
        bgra[0..4].copy_from_slice(&[0x10, 0x20, 0x30, 0xff]);
        pool.slot(s0)
            .expect("slot 0 ref")
            .write_bytes(&bgra)
            .expect("write slot 0");
        let dup_fd = pool
            .slot(s0)
            .expect("slot 0 ref")
            .dup_cloexec_fd()
            .expect("dup CLOEXEC fd");
        assert!(dup_fd.as_raw_fd() >= 0);

        let rgba = pool
            .slot(s0)
            .expect("slot 0 ref")
            .read_rgba8()
            .expect("read RGBA8");
        assert_eq!(&rgba[0..4], &[0x30, 0x20, 0x10, 0xff]);

        // Transition slot 0: Capturing -> QueuedInPipeWire -> Free.
        pool.mark_queued_in_pipewire(s0)
            .expect("mark slot 0 queued");
        assert_eq!(
            pool.slot(s0).expect("slot 0").state(),
            BufferSlotState::QueuedInPipeWire
        );
        // Double transition to QueuedInPipeWire must fail.
        assert!(matches!(
            pool.mark_queued_in_pipewire(s0),
            Err(PoolError::InvalidSlotTransition { .. })
        ));

        pool.release_slot(s0).expect("release slot 0");
        assert_eq!(
            pool.counts(),
            PoolSlotCounts {
                free: 1,
                capturing: 2,
                queued_in_pipewire: 0,
            }
        );
        // Releasing an already-free slot must fail.
        assert!(matches!(
            pool.release_slot(s0),
            Err(PoolError::InvalidSlotTransition { .. })
        ));

        // Resize reallocates fresh slots and increments generation.
        pool.resize(128, 64, PixelFormat::Xrgb8888)
            .expect("resize pool");
        assert_eq!(pool.generation(), 2);
        assert_eq!(pool.geometry().width, 128);
        assert_eq!(pool.geometry().height, 64);
        assert_eq!(pool.geometry().stride, 512);
        assert_eq!(pool.format(), PixelFormat::Xrgb8888);
        assert_eq!(
            pool.counts(),
            PoolSlotCounts {
                free: 3,
                capturing: 0,
                queued_in_pipewire: 0,
            }
        );

        // Invalid resize preserves existing pool state.
        assert!(pool.resize(0, 64, PixelFormat::Xrgb8888).is_err());
        assert_eq!(pool.generation(), 2);
        assert_eq!(pool.geometry().width, 128);

        // Invalid slot count rejected.
        assert!(matches!(
            ShmBufferPool::new(64, 64, PixelFormat::Xrgb8888, 0),
            Err(PoolError::InvalidSlotCount { requested: 0 })
        ));
        assert!(matches!(
            ShmBufferPool::new(64, 64, PixelFormat::Xrgb8888, MAX_POOL_SLOTS + 1),
            Err(PoolError::InvalidSlotCount { .. })
        ));
    }

    #[test]
    fn decode_dmabuf_dev_t_and_modifiers() {
        let dev: u64 = 0x0000_0000_0000_e280;
        assert_eq!(decode_dmabuf_dev_t(&dev.to_ne_bytes()), Some(dev));
        let dev32: u32 = 0x0000_e280;
        assert_eq!(
            decode_dmabuf_dev_t(&dev32.to_ne_bytes()),
            Some(u64::from(dev32))
        );
        assert_eq!(decode_dmabuf_dev_t(&[1, 2, 3]), None);

        let mut mod_bytes = Vec::new();
        mod_bytes.extend_from_slice(&DRM_FORMAT_MOD_LINEAR.to_ne_bytes());
        mod_bytes.extend_from_slice(&DRM_FORMAT_MOD_INVALID.to_ne_bytes());
        assert_eq!(
            decode_dmabuf_modifiers(&mod_bytes),
            vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
        );
    }

    #[test]
    fn dmabuf_descriptor_validation_and_render_node_lookup() {
        use std::path::Path;

        use super::{DmabufDescriptor, DmabufPlane, resolve_render_node_in_dir};

        // Empty planes rejected.
        let empty = DmabufDescriptor {
            width: 64,
            height: 64,
            format: PixelFormat::Xrgb8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: Vec::new(),
        };
        assert!(matches!(
            empty.validate(),
            Err(PoolError::InvalidDmabufDescriptor(_))
        ));

        // Valid 1-plane descriptor backed by a real memfd.
        let pool = ShmBufferPool::new(64, 32, PixelFormat::Xrgb8888, 1).expect("temp fd pool");
        let fd = pool
            .slot(0)
            .expect("slot 0")
            .dup_cloexec_fd()
            .expect("dup fd");
        let valid = DmabufDescriptor {
            width: 64,
            height: 32,
            format: PixelFormat::Xrgb8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: vec![DmabufPlane {
                fd,
                plane_idx: 0,
                offset: 0,
                stride: 256,
            }],
        };
        let geom = valid.validate().expect("valid dmabuf descriptor");
        assert_eq!(geom.stride, 256);
        let dup = valid.dup_primary_plane_fd().expect("dup primary plane fd");
        assert!(dup.as_raw_fd() >= 0);

        // Stride smaller than row bytes rejected.
        let bad_stride = DmabufDescriptor {
            width: 64,
            height: 32,
            format: PixelFormat::Xrgb8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: vec![DmabufPlane {
                fd: dup,
                plane_idx: 0,
                offset: 0,
                stride: 128,
            }],
        };
        assert!(matches!(
            bad_stride.validate(),
            Err(PoolError::InvalidDmabufDescriptor(_))
        ));

        // Duplicate plane_idx rejected.
        let fd_a = pool
            .slot(0)
            .expect("slot 0")
            .dup_cloexec_fd()
            .expect("dup a");
        let fd_b = pool
            .slot(0)
            .expect("slot 0")
            .dup_cloexec_fd()
            .expect("dup b");
        let dup_plane = DmabufDescriptor {
            width: 64,
            height: 32,
            format: PixelFormat::Xrgb8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: vec![
                DmabufPlane {
                    fd: fd_a,
                    plane_idx: 0,
                    offset: 0,
                    stride: 256,
                },
                DmabufPlane {
                    fd: fd_b,
                    plane_idx: 0,
                    offset: 0,
                    stride: 256,
                },
            ],
        };
        assert!(matches!(
            dup_plane.validate(),
            Err(PoolError::InvalidDmabufDescriptor(_))
        ));

        // Stride exceeding i32::MAX rejected.
        let fd_ovf = pool
            .slot(0)
            .expect("slot 0")
            .dup_cloexec_fd()
            .expect("dup ovf");
        let huge_stride = DmabufDescriptor {
            width: 64,
            height: 32,
            format: PixelFormat::Xrgb8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: vec![DmabufPlane {
                fd: fd_ovf,
                plane_idx: 0,
                offset: 0,
                stride: (i32::MAX as u32) + 1,
            }],
        };
        assert!(matches!(
            huge_stride.validate(),
            Err(PoolError::ArithmeticOverflow { .. })
        ));

        // Non-existent DRM directory returns None safely.
        assert_eq!(
            resolve_render_node_in_dir(Path::new("/nonexistent/kylver-dri-test"), 0x1234),
            None
        );

        // Padded row stride (stride > width * 4) skips padding bytes cleanly, and height == 0 fails.
        let padded_2x2_xrgb = [
            // Row 0: 2 pixels + 4 bytes padding (stride = 12)
            0x33, 0x22, 0x11, 0x00, 0x66, 0x55, 0x44, 0x00, 0xde, 0xad, 0xbe, 0xef,
            // Row 1: 2 pixels + 4 bytes padding (stride = 12)
            0x99, 0x88, 0x77, 0x00, 0xcc, 0xbb, 0xaa, 0x00, 0xfe, 0xed, 0xfa, 0xce,
        ];
        assert_eq!(
            PixelFormat::Xrgb8888
                .convert_to_rgba8(&padded_2x2_xrgb, 2, 2, 12)
                .expect("convert padded XRGB8888"),
            vec![
                0x11, 0x22, 0x33, 0xff, 0x44, 0x55, 0x66, 0xff, 0x77, 0x88, 0x99, 0xff, 0xaa, 0xbb,
                0xcc, 0xff,
            ]
        );
        assert!(matches!(
            PixelFormat::Xrgb8888.convert_to_rgba8(&padded_2x2_xrgb, 2, 0, 8),
            Err(PoolError::InvalidGeometry { .. })
        ));
    }
}
