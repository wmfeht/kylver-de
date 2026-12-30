// SPDX-License-Identifier: MIT

use crate::wgpu;
use ash::vk;

pub use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888};

pub const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

pub const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");

pub const DRM_FORMAT_ARGB2101010: u32 = u32::from_le_bytes(*b"AR30");

pub const DRM_FORMAT_XRGB2101010: u32 = u32::from_le_bytes(*b"XR30");

pub const DRM_FORMAT_ABGR2101010: u32 = u32::from_le_bytes(*b"AB30");

pub const DRM_FORMAT_XBGR2101010: u32 = u32::from_le_bytes(*b"XB30");

pub const DRM_FORMAT_ABGR16161616F: u32 = u32::from_le_bytes(*b"AB4H");

pub const DRM_FORMAT_XBGR16161616F: u32 = u32::from_le_bytes(*b"XB4H");

pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;

pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;

pub const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");

pub const DRM_FORMAT_P010: u32 = u32::from_le_bytes(*b"P010");

pub const PLANAR_LINEAR_PITCH_ALIGN: u32 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum P010StorageKind {
    Uint16,
    Unorm16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlanarCaptureFormatInfo {
    pub fourcc: u32,
    pub vk_format: vk::Format,
    pub plane0_view_format: vk::Format,
    pub plane1_view_format: vk::Format,
    pub plane_count: u8,
    pub luma_bytes_per_sample: u8,
    pub p010_storage_kind: Option<P010StorageKind>,
}

impl PlanarCaptureFormatInfo {
    #[must_use]
    pub const fn fourcc_bytes(&self) -> [u8; 4] {
        self.fourcc.to_le_bytes()
    }

    #[must_use]
    pub const fn is_hdr(&self) -> bool {
        self.fourcc == DRM_FORMAT_P010
    }

    #[must_use]
    pub const fn format_list(&self) -> [vk::Format; 2] {
        [self.plane0_view_format, self.plane1_view_format]
    }
}

pub const NV12_CAPTURE_FORMAT_INFO: PlanarCaptureFormatInfo = PlanarCaptureFormatInfo {
    fourcc: DRM_FORMAT_NV12,
    vk_format: vk::Format::G8_B8R8_2PLANE_420_UNORM,
    plane0_view_format: vk::Format::R8_UNORM,
    plane1_view_format: vk::Format::R8G8_UNORM,
    plane_count: 2,
    luma_bytes_per_sample: 1,
    p010_storage_kind: None,
};

pub const P010_UINT_CAPTURE_FORMAT_INFO: PlanarCaptureFormatInfo = PlanarCaptureFormatInfo {
    fourcc: DRM_FORMAT_P010,
    vk_format: vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
    plane0_view_format: vk::Format::R16_UINT,
    plane1_view_format: vk::Format::R16G16_UINT,
    plane_count: 2,
    luma_bytes_per_sample: 2,
    p010_storage_kind: Some(P010StorageKind::Uint16),
};

pub const P010_UNORM_CAPTURE_FORMAT_INFO: PlanarCaptureFormatInfo = PlanarCaptureFormatInfo {
    fourcc: DRM_FORMAT_P010,
    vk_format: vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
    plane0_view_format: vk::Format::R16_UNORM,
    plane1_view_format: vk::Format::R16G16_UNORM,
    plane_count: 2,
    luma_bytes_per_sample: 2,
    p010_storage_kind: Some(P010StorageKind::Unorm16),
};

#[must_use]
pub const fn is_planar_capture_fourcc(fourcc: u32) -> bool {
    matches!(fourcc, DRM_FORMAT_NV12 | DRM_FORMAT_P010)
}

#[must_use]
pub const fn fourcc_to_planar_capture_format(
    fourcc: u32,
    p010_kind: P010StorageKind,
) -> Option<PlanarCaptureFormatInfo> {
    match fourcc {
        DRM_FORMAT_NV12 => Some(NV12_CAPTURE_FORMAT_INFO),
        DRM_FORMAT_P010 => match p010_kind {
            P010StorageKind::Uint16 => Some(P010_UINT_CAPTURE_FORMAT_INFO),
            P010StorageKind::Unorm16 => Some(P010_UNORM_CAPTURE_FORMAT_INFO),
        },
        _ => None,
    }
}

#[must_use]
pub const fn planar_capture_plane_dimensions(width: u32, height: u32) -> ((u32, u32), (u32, u32)) {
    ((width, height), (width.div_ceil(2), height.div_ceil(2)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlanarPlaneLayout {
    pub offset: u64,
    pub stride: u32,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlanarBufferLayout {
    pub plane0: PlanarPlaneLayout,
    pub plane1: PlanarPlaneLayout,
    pub total_size: u64,
}

pub const fn align_up_u32(value: u32, align: u32) -> Option<u32> {
    if align == 0 {
        return None;
    }
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

pub fn compute_aliased_linear_planar_layout(
    width: u32,
    height: u32,
    luma_bytes_per_sample: u8,
) -> Result<PlanarBufferLayout, crate::error::GpuError> {
    if width == 0
        || height == 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || !matches!(luma_bytes_per_sample, 1 | 2)
    {
        return Err(crate::error::GpuError::InvalidDimensions { width, height });
    }
    let bpp = u32::from(luma_bytes_per_sample);
    let (_, (chroma_w, chroma_h)) = planar_capture_plane_dimensions(width, height);
    let overflow =
        || crate::error::GpuError::DmabufImport("planar layout size overflow".to_owned());
    let plane0_row = width.checked_mul(bpp).ok_or_else(overflow)?;
    let plane0_stride = align_up_u32(plane0_row, PLANAR_LINEAR_PITCH_ALIGN).ok_or_else(overflow)?;
    let plane1_row = chroma_w
        .checked_mul(2)
        .and_then(|v| v.checked_mul(bpp))
        .ok_or_else(overflow)?;
    let plane1_stride = align_up_u32(plane1_row, PLANAR_LINEAR_PITCH_ALIGN).ok_or_else(overflow)?;
    let plane0_size = u64::from(plane0_stride)
        .checked_mul(u64::from(height))
        .ok_or_else(overflow)?;
    let plane1_size = u64::from(plane1_stride)
        .checked_mul(u64::from(chroma_h))
        .ok_or_else(overflow)?;
    let total_size = plane0_size.checked_add(plane1_size).ok_or_else(overflow)?;
    Ok(PlanarBufferLayout {
        plane0: PlanarPlaneLayout {
            offset: 0,
            stride: plane0_stride,
            size: plane0_size,
        },
        plane1: PlanarPlaneLayout {
            offset: plane0_size,
            stride: plane1_stride,
            size: plane1_size,
        },
        total_size,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientFormatInfo {
    pub fourcc: u32,
    pub vk_format: vk::Format,
    pub wgpu_format: wgpu::TextureFormat,
    pub is_opaque: bool,
    pub bytes_per_pixel: u32,
}

impl ClientFormatInfo {
    #[must_use]
    pub const fn swaps_red_blue(&self) -> bool {
        matches!(self.vk_format, vk::Format::A2R10G10B10_UNORM_PACK32)
    }

    #[must_use]
    pub const fn fourcc_bytes(&self) -> [u8; 4] {
        self.fourcc.to_le_bytes()
    }
}

pub const CLIENT_FORMAT_TABLE: &[ClientFormatInfo] = &[
    ClientFormatInfo {
        fourcc: DRM_FORMAT_ARGB8888,
        vk_format: vk::Format::B8G8R8A8_UNORM,
        wgpu_format: wgpu::TextureFormat::Bgra8Unorm,
        is_opaque: false,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_XRGB8888,
        vk_format: vk::Format::B8G8R8A8_UNORM,
        wgpu_format: wgpu::TextureFormat::Bgra8Unorm,
        is_opaque: true,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_ABGR8888,
        vk_format: vk::Format::R8G8B8A8_UNORM,
        wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
        is_opaque: false,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_XBGR8888,
        vk_format: vk::Format::R8G8B8A8_UNORM,
        wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
        is_opaque: true,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_ARGB2101010,
        vk_format: vk::Format::A2R10G10B10_UNORM_PACK32,
        wgpu_format: wgpu::TextureFormat::Rgb10a2Unorm,
        is_opaque: false,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_XRGB2101010,
        vk_format: vk::Format::A2R10G10B10_UNORM_PACK32,
        wgpu_format: wgpu::TextureFormat::Rgb10a2Unorm,
        is_opaque: true,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_ABGR2101010,
        vk_format: vk::Format::A2B10G10R10_UNORM_PACK32,
        wgpu_format: wgpu::TextureFormat::Rgb10a2Unorm,
        is_opaque: false,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_XBGR2101010,
        vk_format: vk::Format::A2B10G10R10_UNORM_PACK32,
        wgpu_format: wgpu::TextureFormat::Rgb10a2Unorm,
        is_opaque: true,
        bytes_per_pixel: 4,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_ABGR16161616F,
        vk_format: vk::Format::R16G16B16A16_SFLOAT,
        wgpu_format: wgpu::TextureFormat::Rgba16Float,
        is_opaque: false,
        bytes_per_pixel: 8,
    },
    ClientFormatInfo {
        fourcc: DRM_FORMAT_XBGR16161616F,
        vk_format: vk::Format::R16G16B16A16_SFLOAT,
        wgpu_format: wgpu::TextureFormat::Rgba16Float,
        is_opaque: true,
        bytes_per_pixel: 8,
    },
];

#[must_use]
pub const fn fourcc_is_10bit(fourcc: u32) -> bool {
    match fourcc_to_client_format(fourcc) {
        Some(info) => matches!(info.wgpu_format, wgpu::TextureFormat::Rgb10a2Unorm),
        None => false,
    }
}

#[must_use]
pub const fn fourcc_is_opaque(fourcc: u32) -> bool {
    match fourcc_to_client_format(fourcc) {
        Some(info) => info.is_opaque,
        None => false,
    }
}

#[must_use]
pub const fn opaque_companion_fourcc(fourcc: u32) -> u32 {
    match fourcc {
        DRM_FORMAT_ARGB8888 => DRM_FORMAT_XRGB8888,
        DRM_FORMAT_ABGR8888 => DRM_FORMAT_XBGR8888,
        DRM_FORMAT_ARGB2101010 => DRM_FORMAT_XRGB2101010,
        DRM_FORMAT_ABGR2101010 => DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_ABGR16161616F => DRM_FORMAT_XBGR16161616F,
        other => other,
    }
}

#[must_use]
pub const fn fourcc_to_client_format(fourcc: u32) -> Option<ClientFormatInfo> {
    let mut i = 0;
    while i < CLIENT_FORMAT_TABLE.len() {
        let entry = CLIENT_FORMAT_TABLE[i];
        if entry.fourcc == fourcc {
            return Some(entry);
        }
        i += 1;
    }
    None
}

#[must_use]
pub const fn vk_format_to_client_format(
    vk_format: vk::Format,
    is_opaque: bool,
) -> Option<ClientFormatInfo> {
    let normalized = match vk_format {
        vk::Format::B8G8R8A8_SRGB => vk::Format::B8G8R8A8_UNORM,
        vk::Format::R8G8B8A8_SRGB => vk::Format::R8G8B8A8_UNORM,
        other => other,
    };

    let mut i = 0;
    while i < CLIENT_FORMAT_TABLE.len() {
        let entry = CLIENT_FORMAT_TABLE[i];
        if entry.vk_format.as_raw() == normalized.as_raw() && entry.is_opaque == is_opaque {
            return Some(entry);
        }
        i += 1;
    }
    None
}

#[must_use]
pub const fn wgpu_format_to_client_format(
    format: wgpu::TextureFormat,
    is_opaque: bool,
) -> Option<ClientFormatInfo> {
    let fourcc = match wgpu_format_to_fourcc(format, is_opaque) {
        Some(code) => code,
        None => return None,
    };
    fourcc_to_client_format(fourcc)
}

#[must_use]
pub const fn wgpu_format_to_fourcc(format: wgpu::TextureFormat, is_opaque: bool) -> Option<u32> {
    match (format, is_opaque) {
        (wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb, false) => {
            Some(DRM_FORMAT_ARGB8888)
        }
        (wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb, true) => {
            Some(DRM_FORMAT_XRGB8888)
        }
        (wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb, false) => {
            Some(DRM_FORMAT_ABGR8888)
        }
        (wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb, true) => {
            Some(DRM_FORMAT_XBGR8888)
        }
        (wgpu::TextureFormat::Rgb10a2Unorm, false) => Some(DRM_FORMAT_ABGR2101010),
        (wgpu::TextureFormat::Rgb10a2Unorm, true) => Some(DRM_FORMAT_XBGR2101010),
        (wgpu::TextureFormat::Rgba16Float, false) => Some(DRM_FORMAT_ABGR16161616F),
        (wgpu::TextureFormat::Rgba16Float, true) => Some(DRM_FORMAT_XBGR16161616F),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShmPixelFormat {
    Argb8888,
    Xrgb8888,
    Abgr8888,
    Xbgr8888,
    Rgba16Float,
}

impl ShmPixelFormat {
    #[must_use]
    pub const fn from_wl_shm_code(code: u32) -> Option<Self> {
        match code {
            WL_SHM_FORMAT_ARGB8888 | DRM_FORMAT_ARGB8888 => Some(Self::Argb8888),
            WL_SHM_FORMAT_XRGB8888 | DRM_FORMAT_XRGB8888 => Some(Self::Xrgb8888),
            DRM_FORMAT_ABGR8888 => Some(Self::Abgr8888),
            DRM_FORMAT_XBGR8888 => Some(Self::Xbgr8888),
            _ => None,
        }
    }

    #[must_use]
    pub const fn from_fourcc(fourcc: u32) -> Option<Self> {
        match fourcc {
            DRM_FORMAT_ARGB8888 => Some(Self::Argb8888),
            DRM_FORMAT_XRGB8888 => Some(Self::Xrgb8888),
            DRM_FORMAT_ABGR8888 => Some(Self::Abgr8888),
            DRM_FORMAT_XBGR8888 => Some(Self::Xbgr8888),
            DRM_FORMAT_ABGR16161616F => Some(Self::Rgba16Float),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_fourcc(self) -> u32 {
        match self {
            Self::Argb8888 => DRM_FORMAT_ARGB8888,
            Self::Xrgb8888 => DRM_FORMAT_XRGB8888,
            Self::Abgr8888 => DRM_FORMAT_ABGR8888,
            Self::Xbgr8888 => DRM_FORMAT_XBGR8888,
            Self::Rgba16Float => DRM_FORMAT_ABGR16161616F,
        }
    }

    #[must_use]
    pub const fn to_client_format(self) -> ClientFormatInfo {
        match self {
            Self::Argb8888 => ClientFormatInfo {
                fourcc: DRM_FORMAT_ARGB8888,
                vk_format: vk::Format::B8G8R8A8_UNORM,
                wgpu_format: wgpu::TextureFormat::Bgra8Unorm,
                is_opaque: false,
                bytes_per_pixel: 4,
            },
            Self::Xrgb8888 => ClientFormatInfo {
                fourcc: DRM_FORMAT_XRGB8888,
                vk_format: vk::Format::B8G8R8A8_UNORM,
                wgpu_format: wgpu::TextureFormat::Bgra8Unorm,
                is_opaque: true,
                bytes_per_pixel: 4,
            },
            Self::Abgr8888 => ClientFormatInfo {
                fourcc: DRM_FORMAT_ABGR8888,
                vk_format: vk::Format::R8G8B8A8_UNORM,
                wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
                is_opaque: false,
                bytes_per_pixel: 4,
            },
            Self::Xbgr8888 => ClientFormatInfo {
                fourcc: DRM_FORMAT_XBGR8888,
                vk_format: vk::Format::R8G8B8A8_UNORM,
                wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
                is_opaque: true,
                bytes_per_pixel: 4,
            },
            Self::Rgba16Float => ClientFormatInfo {
                fourcc: DRM_FORMAT_ABGR16161616F,
                vk_format: vk::Format::R16G16B16A16_SFLOAT,
                wgpu_format: wgpu::TextureFormat::Rgba16Float,
                is_opaque: false,
                bytes_per_pixel: 8,
            },
        }
    }

    #[must_use]
    pub const fn is_opaque(self) -> bool {
        matches!(self, Self::Xrgb8888 | Self::Xbgr8888)
    }

    #[must_use]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Rgba16Float => 8,
            Self::Argb8888 | Self::Xrgb8888 | Self::Abgr8888 | Self::Xbgr8888 => 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::wgpu;
    use ash::vk;

    use super::{
        CLIENT_FORMAT_TABLE, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F,
        DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010, ShmPixelFormat,
        WL_SHM_FORMAT_ARGB8888, WL_SHM_FORMAT_XRGB8888, fourcc_to_client_format,
        vk_format_to_client_format, wgpu_format_to_client_format, wgpu_format_to_fourcc,
    };

    #[test]
    fn fourcc_table_maps_all_ten_supported_formats_and_opaque_flags() {
        assert_eq!(CLIENT_FORMAT_TABLE.len(), 10);

        let expected = [
            (
                (DRM_FORMAT_ARGB8888, *b"AR24"),
                (DRM_FORMAT_XRGB8888, *b"XR24"),
                vk::Format::B8G8R8A8_UNORM,
                wgpu::TextureFormat::Bgra8Unorm,
                false,
                4,
            ),
            (
                (DRM_FORMAT_ABGR8888, *b"AB24"),
                (DRM_FORMAT_XBGR8888, *b"XB24"),
                vk::Format::R8G8B8A8_UNORM,
                wgpu::TextureFormat::Rgba8Unorm,
                false,
                4,
            ),
            (
                (DRM_FORMAT_ARGB2101010, *b"AR30"),
                (DRM_FORMAT_XRGB2101010, *b"XR30"),
                vk::Format::A2R10G10B10_UNORM_PACK32,
                wgpu::TextureFormat::Rgb10a2Unorm,
                true,
                4,
            ),
            (
                (DRM_FORMAT_ABGR2101010, *b"AB30"),
                (DRM_FORMAT_XBGR2101010, *b"XB30"),
                vk::Format::A2B10G10R10_UNORM_PACK32,
                wgpu::TextureFormat::Rgb10a2Unorm,
                false,
                4,
            ),
            (
                (DRM_FORMAT_ABGR16161616F, *b"AB4H"),
                (DRM_FORMAT_XBGR16161616F, *b"XB4H"),
                vk::Format::R16G16B16A16_SFLOAT,
                wgpu::TextureFormat::Rgba16Float,
                false,
                8,
            ),
        ];
        for (alpha, opaque, vk_fmt, wgpu_fmt, swaps_rb, bpp) in expected {
            for ((fourcc, ascii), is_opaque) in [(alpha, false), (opaque, true)] {
                let info = fourcc_to_client_format(fourcc).expect("format must be in table");
                assert_eq!(info.fourcc, fourcc);
                assert_eq!(info.fourcc_bytes(), ascii);
                assert_eq!(info.vk_format, vk_fmt);
                assert_eq!(info.wgpu_format, wgpu_fmt);
                assert_eq!(info.is_opaque, is_opaque);
                assert_eq!(info.bytes_per_pixel, bpp);
                assert_eq!(info.swaps_red_blue(), swaps_rb);

                // Reverse lookup by (vk::Format, is_opaque) must round-trip cleanly.
                assert_eq!(vk_format_to_client_format(vk_fmt, is_opaque), Some(info));
            }
        }

        // Unsupported FourCCs (e.g. NV12, RGB565, zero) return None cleanly.
        assert_eq!(fourcc_to_client_format(u32::from_le_bytes(*b"NV12")), None);
        assert_eq!(fourcc_to_client_format(u32::from_le_bytes(*b"RG16")), None);
        assert_eq!(fourcc_to_client_format(0), None);
    }

    #[test]
    fn wgpu_and_vk_reverse_lookups_handle_opaque_and_srgb_variants() {
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Bgra8Unorm, false),
            Some(DRM_FORMAT_ARGB8888)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Bgra8Unorm, true),
            Some(DRM_FORMAT_XRGB8888)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Bgra8UnormSrgb, false),
            Some(DRM_FORMAT_ARGB8888)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgba8Unorm, false),
            Some(DRM_FORMAT_ABGR8888)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgba8Unorm, true),
            Some(DRM_FORMAT_XBGR8888)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgba8UnormSrgb, true),
            Some(DRM_FORMAT_XBGR8888)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgb10a2Unorm, false),
            Some(DRM_FORMAT_ABGR2101010)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgb10a2Unorm, true),
            Some(DRM_FORMAT_XBGR2101010)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgba16Float, false),
            Some(DRM_FORMAT_ABGR16161616F)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgba16Float, true),
            Some(DRM_FORMAT_XBGR16161616F)
        );
        assert_eq!(
            wgpu_format_to_fourcc(wgpu::TextureFormat::Rgba32Float, false),
            None
        );

        let info = wgpu_format_to_client_format(wgpu::TextureFormat::Bgra8Unorm, true)
            .expect("Bgra8Unorm opaque maps to XRGB8888");
        assert_eq!(info.fourcc, DRM_FORMAT_XRGB8888);
        assert!(info.is_opaque);

        let fp16_info = wgpu_format_to_client_format(wgpu::TextureFormat::Rgba16Float, true)
            .expect("Rgba16Float opaque maps to XBGR16161616F");
        assert_eq!(fp16_info.fourcc, DRM_FORMAT_XBGR16161616F);
        assert!(fp16_info.is_opaque);
        assert_eq!(fp16_info.bytes_per_pixel, 8);

        assert_eq!(
            vk_format_to_client_format(vk::Format::B8G8R8A8_SRGB, false),
            fourcc_to_client_format(DRM_FORMAT_ARGB8888)
        );
        assert_eq!(
            vk_format_to_client_format(vk::Format::R8G8B8A8_SRGB, true),
            fourcc_to_client_format(DRM_FORMAT_XBGR8888)
        );
        assert_eq!(
            vk_format_to_client_format(vk::Format::R16G16B16A16_SFLOAT, false),
            fourcc_to_client_format(DRM_FORMAT_ABGR16161616F)
        );
        assert_eq!(
            vk_format_to_client_format(vk::Format::R16G16B16A16_SFLOAT, true),
            fourcc_to_client_format(DRM_FORMAT_XBGR16161616F)
        );
        assert_eq!(
            vk_format_to_client_format(vk::Format::R16G16B16A16_UNORM, false),
            None
        );
    }

    #[test]
    fn shm_pixel_format_maps_wayland_codes_and_fourccs_consistently() {
        assert_eq!(
            ShmPixelFormat::from_wl_shm_code(WL_SHM_FORMAT_ARGB8888),
            Some(ShmPixelFormat::Argb8888)
        );
        assert_eq!(
            ShmPixelFormat::from_wl_shm_code(WL_SHM_FORMAT_XRGB8888),
            Some(ShmPixelFormat::Xrgb8888)
        );
        assert_eq!(
            ShmPixelFormat::from_wl_shm_code(DRM_FORMAT_ARGB8888),
            Some(ShmPixelFormat::Argb8888)
        );
        assert_eq!(
            ShmPixelFormat::from_wl_shm_code(DRM_FORMAT_XRGB8888),
            Some(ShmPixelFormat::Xrgb8888)
        );
        assert_eq!(
            ShmPixelFormat::from_wl_shm_code(DRM_FORMAT_ABGR8888),
            Some(ShmPixelFormat::Abgr8888)
        );
        assert_eq!(
            ShmPixelFormat::from_wl_shm_code(DRM_FORMAT_XBGR8888),
            Some(ShmPixelFormat::Xbgr8888)
        );
        assert_eq!(ShmPixelFormat::from_wl_shm_code(0xDEAD_BEEF), None);

        for fmt in [
            ShmPixelFormat::Argb8888,
            ShmPixelFormat::Xrgb8888,
            ShmPixelFormat::Abgr8888,
            ShmPixelFormat::Xbgr8888,
            ShmPixelFormat::Rgba16Float,
        ] {
            assert_eq!(ShmPixelFormat::from_fourcc(fmt.to_fourcc()), Some(fmt));
            let info = fmt.to_client_format();
            assert_eq!(fourcc_to_client_format(fmt.to_fourcc()), Some(info));
            assert_eq!(info.is_opaque, fmt.is_opaque());
            assert_eq!(info.bytes_per_pixel, fmt.bytes_per_pixel());
        }
    }
}
