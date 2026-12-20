// SPDX-License-Identifier: MIT

//! Pixel layout, checked geometry and capture format negotiation.
use super::{PoolError, fourcc_code};
use pipewire::spa::param::video::VideoFormat;
use wayland_client::protocol::wl_shm;

/// DRM format modifier representing untiled linear memory layout (`DRM_FORMAT_MOD_LINEAR`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// DRM format modifier sentinel representing an implicit or invalid modifier
/// (`DRM_FORMAT_MOD_INVALID = (0xff << 56) | ((1 << 56) - 1)`).
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// DRM FourCC code for 32-bit little-endian `XRGB8888` (`'XR24'`, memory bytes `B, G, R, X`).
pub const DRM_FORMAT_XRGB8888: u32 = fourcc_code(b'X', b'R', b'2', b'4');

/// DRM FourCC code for 32-bit little-endian `ARGB8888` (`'AR24'`, memory bytes `B, G, R, A`).
pub const DRM_FORMAT_ARGB8888: u32 = fourcc_code(b'A', b'R', b'2', b'4');

/// DRM FourCC code for 32-bit little-endian `XBGR8888` (`'XB24'`, memory bytes `R, G, B, X`).
pub const DRM_FORMAT_XBGR8888: u32 = fourcc_code(b'X', b'B', b'2', b'4');

/// DRM FourCC code for 32-bit little-endian `ABGR8888` (`'AB24'`, memory bytes `R, G, B, A`).
pub const DRM_FORMAT_ABGR8888: u32 = fourcc_code(b'A', b'B', b'2', b'4');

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
}

/// Unvalidated input may include padding at the end of each row.
pub(super) struct SourceFrame {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) stride: u32,
    pub(super) format: PixelFormat,
}

impl SourceFrame {
    pub(super) fn convert_to_rgba8(&self, src: &[u8]) -> Result<Vec<u8>, PoolError> {
        let Self { stride, height, .. } = *self;
        let row_bytes = self.checked_source_row()?;
        let stride_usize = usize::try_from(stride).map_err(|_| self.overflow("stride to usize"))?;
        let height_usize = usize::try_from(height).map_err(|_| self.overflow("height to usize"))?;
        let required_src = stride_usize
            .checked_mul(height_usize)
            .ok_or(self.overflow("stride * height"))?;
        if src.len() < required_src {
            return Err(PoolError::BufferTooSmall {
                expected: required_src,
                actual: src.len(),
            });
        }

        let row_bytes_usize =
            usize::try_from(row_bytes).map_err(|_| self.overflow("row_bytes to usize"))?;
        let out_len = row_bytes_usize
            .checked_mul(height_usize)
            .ok_or(self.overflow("row_bytes * height"))?;
        let mut rgba = Vec::with_capacity(out_len);

        for y in 0..height_usize {
            let row_start = y * stride_usize;
            let row = &src[row_start..row_start + row_bytes_usize];
            for px in row.as_chunks::<4>().0 {
                match self.format {
                    PixelFormat::Xrgb8888 => rgba.extend_from_slice(&[px[2], px[1], px[0], 0xff]),
                    PixelFormat::Argb8888 => rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]),
                    PixelFormat::Xbgr8888 => rgba.extend_from_slice(&[px[0], px[1], px[2], 0xff]),
                    PixelFormat::Abgr8888 => rgba.extend_from_slice(&[px[0], px[1], px[2], px[3]]),
                }
            }
        }
        Ok(rgba)
    }

    fn overflow(&self, operation: &'static str) -> PoolError {
        PoolError::ArithmeticOverflow {
            width: self.width,
            height: self.height,
            operation,
        }
    }

    fn checked_source_row(&self) -> Result<u32, PoolError> {
        let Self {
            width,
            height,
            stride,
            ..
        } = *self;
        if height == 0 {
            return Err(PoolError::InvalidGeometry {
                width,
                height,
                reason: "height must be non-zero",
            });
        }
        let row_bytes = self.packed_row_bytes()?;
        if stride < row_bytes {
            return Err(PoolError::InvalidGeometry {
                width,
                height,
                reason: "stride is smaller than width * bytes_per_pixel",
            });
        }
        Ok(row_bytes)
    }

    fn packed_row_bytes(&self) -> Result<u32, PoolError> {
        let Self { width, format, .. } = *self;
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

    let compositor_allows_implicit = allows_implicit(compositor_modifiers);
    let consumer_allows_implicit = allows_implicit(consumer_modifiers);
    if compositor_allows_implicit && consumer_allows_implicit {
        vec![DRM_FORMAT_MOD_INVALID]
    } else {
        Vec::new()
    }
}

fn allows_implicit(modifiers: &[u64]) -> bool {
    modifiers.is_empty() || modifiers.contains(&DRM_FORMAT_MOD_INVALID)
}

fn shared_modifier(
    format: PixelFormat,
    compositor: &[DmabufFormatOffer],
    consumer: &[DmabufFormatOffer],
) -> Option<u64> {
    let fourcc = format.to_fourcc();
    let comp = compositor.iter().find(|o| o.fourcc == fourcc)?;
    let cons = consumer.iter().find(|o| o.fourcc == fourcc)?;
    intersect_modifiers(&comp.modifiers, &cons.modifiers)
        .first()
        .copied()
}

pub(super) fn preferred_dmabuf(
    compositor: &[DmabufFormatOffer],
    consumer: &[DmabufFormatOffer],
) -> Option<(PixelFormat, BufferAllocationKind)> {
    if compositor.is_empty() || consumer.is_empty() {
        return None;
    }
    let mut implicit = None;
    for format in PixelFormat::PREFERRED_ORDER {
        let Some(modifier) = shared_modifier(format, compositor, consumer) else {
            continue;
        };
        let candidate = (format, BufferAllocationKind::Dmabuf { modifier });
        if modifier != DRM_FORMAT_MOD_INVALID {
            return Some(candidate);
        }
        implicit.get_or_insert(candidate);
    }
    implicit
}
