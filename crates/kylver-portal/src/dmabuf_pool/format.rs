// SPDX-License-Identifier: MIT

use super::{PoolError, fourcc_code};
use pipewire::spa::param::video::VideoFormat;
use wayland_client::protocol::wl_shm;

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub const DRM_FORMAT_XRGB8888: u32 = fourcc_code(b'X', b'R', b'2', b'4');

pub const DRM_FORMAT_ARGB8888: u32 = fourcc_code(b'A', b'R', b'2', b'4');

pub const DRM_FORMAT_XBGR8888: u32 = fourcc_code(b'X', b'B', b'2', b'4');

pub const DRM_FORMAT_ABGR8888: u32 = fourcc_code(b'A', b'B', b'2', b'4');

pub const DRM_FORMAT_XBGR2101010: u32 = fourcc_code(b'X', b'B', b'3', b'0');

pub const DRM_FORMAT_ABGR2101010: u32 = fourcc_code(b'A', b'B', b'3', b'0');

pub const DRM_FORMAT_NV12: u32 = fourcc_code(b'N', b'V', b'1', b'2');

pub const DRM_FORMAT_P010: u32 = fourcc_code(b'P', b'0', b'1', b'0');

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    Xrgb8888,
    Argb8888,
    Xbgr8888,
    Abgr8888,
    Xbgr2101010,
    Abgr2101010,
    Nv12,
    P010,
}

impl PixelFormat {
    pub const PREFERRED_ORDER: [Self; 4] = [
        Self::Xrgb8888,
        Self::Argb8888,
        Self::Xbgr8888,
        Self::Abgr8888,
    ];

    pub const HDR_PREFERRED_ORDER: [Self; 3] = [Self::P010, Self::Xbgr2101010, Self::Abgr2101010];

    #[must_use]
    pub const fn from_fourcc(fourcc: u32) -> Option<Self> {
        match fourcc {
            DRM_FORMAT_XRGB8888 => Some(Self::Xrgb8888),
            DRM_FORMAT_ARGB8888 => Some(Self::Argb8888),
            DRM_FORMAT_XBGR8888 => Some(Self::Xbgr8888),
            DRM_FORMAT_ABGR8888 => Some(Self::Abgr8888),
            DRM_FORMAT_XBGR2101010 => Some(Self::Xbgr2101010),
            DRM_FORMAT_ABGR2101010 => Some(Self::Abgr2101010),
            DRM_FORMAT_NV12 => Some(Self::Nv12),
            DRM_FORMAT_P010 => Some(Self::P010),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_fourcc(self) -> u32 {
        match self {
            Self::Xrgb8888 => DRM_FORMAT_XRGB8888,
            Self::Argb8888 => DRM_FORMAT_ARGB8888,
            Self::Xbgr8888 => DRM_FORMAT_XBGR8888,
            Self::Abgr8888 => DRM_FORMAT_ABGR8888,
            Self::Xbgr2101010 => DRM_FORMAT_XBGR2101010,
            Self::Abgr2101010 => DRM_FORMAT_ABGR2101010,
            Self::Nv12 => DRM_FORMAT_NV12,
            Self::P010 => DRM_FORMAT_P010,
        }
    }

    #[must_use]
    pub const fn from_wl_shm(format: wl_shm::Format) -> Option<Self> {
        match format {
            wl_shm::Format::Xrgb8888 => Some(Self::Xrgb8888),
            wl_shm::Format::Argb8888 => Some(Self::Argb8888),
            wl_shm::Format::Xbgr8888 => Some(Self::Xbgr8888),
            wl_shm::Format::Abgr8888 => Some(Self::Abgr8888),
            wl_shm::Format::Xbgr2101010 => Some(Self::Xbgr2101010),
            wl_shm::Format::Abgr2101010 => Some(Self::Abgr2101010),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_wl_shm(self) -> wl_shm::Format {
        match self {
            Self::Xrgb8888 => wl_shm::Format::Xrgb8888,
            Self::Argb8888 => wl_shm::Format::Argb8888,
            Self::Xbgr8888 => wl_shm::Format::Xbgr8888,
            Self::Abgr8888 => wl_shm::Format::Abgr8888,
            Self::Xbgr2101010 => wl_shm::Format::Xbgr2101010,
            Self::Abgr2101010 => wl_shm::Format::Abgr2101010,
            // Kept total for callers matching against compositor-advertised packed SHM lists.
            Self::Nv12 => wl_shm::Format::Nv12,
            Self::P010 => wl_shm::Format::P010,
        }
    }

    #[must_use]
    pub const fn try_to_wl_shm(self) -> Option<wl_shm::Format> {
        if self.is_planar_yuv() {
            None
        } else {
            Some(self.to_wl_shm())
        }
    }

    #[must_use]
    pub const fn from_spa_video_format(format: VideoFormat) -> Option<Self> {
        match format {
            VideoFormat::BGRx => Some(Self::Xrgb8888),
            VideoFormat::BGRA => Some(Self::Argb8888),
            VideoFormat::RGBx => Some(Self::Xbgr8888),
            VideoFormat::RGBA => Some(Self::Abgr8888),
            VideoFormat::xBGR_210LE => Some(Self::Xbgr2101010),
            VideoFormat::ABGR_210LE => Some(Self::Abgr2101010),
            VideoFormat::NV12 => Some(Self::Nv12),
            VideoFormat::P010_10LE => Some(Self::P010),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_spa_video_format(self) -> VideoFormat {
        match self {
            Self::Xrgb8888 => VideoFormat::BGRx,
            Self::Argb8888 => VideoFormat::BGRA,
            Self::Xbgr8888 => VideoFormat::RGBx,
            Self::Abgr8888 => VideoFormat::RGBA,
            Self::Xbgr2101010 => VideoFormat::xBGR_210LE,
            Self::Abgr2101010 => VideoFormat::ABGR_210LE,
            Self::Nv12 => VideoFormat::NV12,
            Self::P010 => VideoFormat::P010_10LE,
        }
    }

    #[must_use]
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::P010 | Self::Xbgr2101010 | Self::Abgr2101010)
    }

    #[must_use]
    pub const fn is_planar_yuv(self) -> bool {
        matches!(self, Self::Nv12 | Self::P010)
    }

    #[must_use]
    pub const fn supports_dimensions(self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        if self.is_planar_yuv() {
            width.is_multiple_of(2) && height.is_multiple_of(2)
        } else {
            true
        }
    }

    #[must_use]
    pub const fn is_packed_rgb8(self) -> bool {
        matches!(
            self,
            Self::Xrgb8888 | Self::Argb8888 | Self::Xbgr8888 | Self::Abgr8888
        )
    }

    #[must_use]
    pub const fn plane_count(self) -> usize {
        if self.is_planar_yuv() { 2 } else { 1 }
    }

    #[must_use]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Nv12 => 1,
            Self::P010 => 2,
            Self::Xrgb8888
            | Self::Argb8888
            | Self::Xbgr8888
            | Self::Abgr8888
            | Self::Xbgr2101010
            | Self::Abgr2101010 => 4,
        }
    }
}

pub(super) struct SourceFrame {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) stride: u32,
    pub(super) format: PixelFormat,
}

impl SourceFrame {
    pub(super) fn convert_to_rgba8(&self, src: &[u8]) -> Result<Vec<u8>, PoolError> {
        if !self.format.is_packed_rgb8() {
            return Err(PoolError::UnsupportedCpuConversion {
                format: self.format,
            });
        }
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
                let swizzled = match self.format {
                    PixelFormat::Xrgb8888 => [px[2], px[1], px[0], 0xff],
                    PixelFormat::Argb8888 => [px[2], px[1], px[0], px[3]],
                    PixelFormat::Xbgr8888 => [px[0], px[1], px[2], 0xff],
                    PixelFormat::Abgr8888 => [px[0], px[1], px[2], px[3]],
                    PixelFormat::Xbgr2101010
                    | PixelFormat::Abgr2101010
                    | PixelFormat::Nv12
                    | PixelFormat::P010 => {
                        return Err(PoolError::UnsupportedCpuConversion {
                            format: self.format,
                        });
                    }
                };
                rgba.extend_from_slice(&swizzled);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlaneGeometry {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub byte_size: usize,
}

impl PlaneGeometry {
    #[must_use]
    pub const fn size(self) -> usize {
        self.byte_size
    }

    #[must_use]
    pub fn stride_i32(self) -> i32 {
        i32::try_from(self.stride).unwrap_or(i32::MAX)
    }

    #[must_use]
    pub fn byte_size_u32(self) -> u32 {
        u32::try_from(self.byte_size).unwrap_or(u32::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameGeometry {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub byte_size: usize,
    pub plane_count: usize,
    pub planes: [PlaneGeometry; super::MAX_DMABUF_PLANES],
}

impl FrameGeometry {
    pub fn from_planes(
        width: u32,
        height: u32,
        active: &[PlaneGeometry],
    ) -> Result<Self, PoolError> {
        if width == 0 || height == 0 {
            return Err(PoolError::InvalidGeometry {
                width,
                height,
                reason: "width and height must both be non-zero",
            });
        }
        if active.is_empty() || active.len() > super::MAX_DMABUF_PLANES {
            return Err(PoolError::InvalidGeometry {
                width,
                height,
                reason: "plane count must be in 1..=4",
            });
        }
        let mut planes = [PlaneGeometry::default(); super::MAX_DMABUF_PLANES];
        let mut total_size = 0_usize;
        for (idx, &plane) in active.iter().enumerate() {
            if plane.width == 0 || plane.height == 0 || plane.stride == 0 {
                return Err(PoolError::InvalidGeometry {
                    width,
                    height,
                    reason: "plane width, height, and stride must be non-zero",
                });
            }
            total_size =
                total_size
                    .checked_add(plane.byte_size)
                    .ok_or(PoolError::ArithmeticOverflow {
                        width,
                        height,
                        operation: "sum of plane byte sizes",
                    })?;
            planes[idx] = plane;
        }
        Ok(Self {
            width,
            height,
            stride: active[0].stride,
            byte_size: total_size,
            plane_count: active.len(),
            planes,
        })
    }

    #[must_use]
    pub fn active_planes(&self) -> &[PlaneGeometry] {
        &self.planes[..self.plane_count]
    }

    #[must_use]
    pub fn plane(&self, idx: usize) -> Option<PlaneGeometry> {
        (idx < self.plane_count).then_some(self.planes[idx])
    }

    #[must_use]
    pub fn byte_size_for_plane(&self, idx: usize) -> Option<usize> {
        self.plane(idx).map(PlaneGeometry::size)
    }

    #[must_use]
    pub const fn size(self) -> usize {
        self.byte_size
    }

    #[must_use]
    pub const fn is_multi_plane(self) -> bool {
        self.plane_count > 1
    }

    #[must_use]
    pub fn width_i32(self) -> i32 {
        i32::try_from(self.width).unwrap_or(i32::MAX)
    }

    #[must_use]
    pub fn height_i32(self) -> i32 {
        i32::try_from(self.height).unwrap_or(i32::MAX)
    }

    #[must_use]
    pub fn stride_i32(self) -> i32 {
        i32::try_from(self.stride).unwrap_or(i32::MAX)
    }

    #[must_use]
    pub fn byte_size_i32(self) -> i32 {
        i32::try_from(self.byte_size).unwrap_or(i32::MAX)
    }

    #[must_use]
    pub fn byte_size_u32(self) -> u32 {
        u32::try_from(self.byte_size).unwrap_or(u32::MAX)
    }
}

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

    if format.is_planar_yuv() {
        return compute_planar_yuv_geometry(width, height, format);
    }

    let stride = checked_plane_stride(width, height, format.bytes_per_pixel())?;
    let byte_size = checked_plane_byte_size(width, height, stride, height)?;

    FrameGeometry::from_planes(
        width,
        height,
        &[PlaneGeometry {
            width,
            height,
            stride,
            byte_size,
        }],
    )
}

fn checked_plane_stride(width: u32, height: u32, bytes_per_sample: u32) -> Result<u32, PoolError> {
    let stride = width
        .checked_mul(bytes_per_sample)
        .ok_or(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "width * bytes_per_pixel",
        })?;
    if i32::try_from(stride).is_err() {
        return Err(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "stride exceeds i32::MAX",
        });
    }
    Ok(stride)
}

fn checked_plane_byte_size(
    width: u32,
    height: u32,
    stride: u32,
    plane_height: u32,
) -> Result<usize, PoolError> {
    let byte_size_u32 = stride
        .checked_mul(plane_height)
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
    usize::try_from(byte_size_u32).map_err(|_| PoolError::ArithmeticOverflow {
        width,
        height,
        operation: "byte_size to usize",
    })
}

fn compute_planar_yuv_geometry(
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<FrameGeometry, PoolError> {
    if !format.supports_dimensions(width, height) {
        return Err(PoolError::InvalidGeometry {
            width,
            height,
            reason: "planar YUV formats require even width and height",
        });
    }
    let y_stride = checked_plane_stride(width, height, format.bytes_per_pixel())?;
    let y_byte_size = checked_plane_byte_size(width, height, y_stride, height)?;
    let uv_width = width / 2;
    let uv_height = height / 2;
    let uv_byte_size = checked_plane_byte_size(width, height, y_stride, uv_height)?;
    let total_size =
        y_byte_size
            .checked_add(uv_byte_size)
            .ok_or(PoolError::ArithmeticOverflow {
                width,
                height,
                operation: "sum of planar YUV byte sizes",
            })?;
    if i32::try_from(total_size).is_err() {
        return Err(PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "byte_size exceeds i32::MAX",
        });
    }
    FrameGeometry::from_planes(
        width,
        height,
        &[
            PlaneGeometry {
                width,
                height,
                stride: y_stride,
                byte_size: y_byte_size,
            },
            PlaneGeometry {
                width: uv_width,
                height: uv_height,
                stride: y_stride,
                byte_size: uv_byte_size,
            },
        ],
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmabufFormatOffer {
    pub fourcc: u32,
    pub modifiers: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferAllocationKind {
    Dmabuf { modifier: u64 },
    MemFd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedFormat {
    pub format: PixelFormat,
    pub geometry: FrameGeometry,
    pub allocation: BufferAllocationKind,
}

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
