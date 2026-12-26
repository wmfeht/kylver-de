// SPDX-License-Identifier: MIT

//! Bidirectional Linux DRM FourCC, Wayland `wl_shm`, Vulkan (`vk::Format`), and `wgpu`
//! (`wgpu::TextureFormat`) pixel format table for client buffer ingestion.
//!
//! This module is 100% safe Rust and completely free of Smithay/Wayland server types so
//! `kylver-gpu` stays decoupled from protocol bindings.

use ash::vk;

pub use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888};

/// DRM FourCC for little-endian `B8G8R8X8` (`XR24`, opaque variant of [`DRM_FORMAT_ARGB8888`]).
pub const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

/// DRM FourCC for little-endian `R8G8B8X8` (`XB24`, opaque variant of [`DRM_FORMAT_ABGR8888`]).
pub const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");

/// DRM FourCC for little-endian `A2R10G10B10` (`AR30`).
pub const DRM_FORMAT_ARGB2101010: u32 = u32::from_le_bytes(*b"AR30");

/// DRM FourCC for little-endian `X2R10G10B10` (`XR30`, opaque variant of
/// [`DRM_FORMAT_ARGB2101010`]).
pub const DRM_FORMAT_XRGB2101010: u32 = u32::from_le_bytes(*b"XR30");

/// DRM FourCC for little-endian `A2B10G10R10` (`AB30`).
pub const DRM_FORMAT_ABGR2101010: u32 = u32::from_le_bytes(*b"AB30");

/// DRM FourCC for little-endian `X2B10G10R10` (`XB30`, opaque variant of
/// [`DRM_FORMAT_ABGR2101010`]).
pub const DRM_FORMAT_XBGR2101010: u32 = u32::from_le_bytes(*b"XB30");

/// DRM FourCC for little-endian `R16G16B16A16F` (`AB4H`, 64-bit half-float RGBA).
pub const DRM_FORMAT_ABGR16161616F: u32 = u32::from_le_bytes(*b"AB4H");

/// DRM FourCC for little-endian `R16G16B16X16F` (`XB4H`, opaque variant of
/// [`DRM_FORMAT_ABGR16161616F`]).
pub const DRM_FORMAT_XBGR16161616F: u32 = u32::from_le_bytes(*b"XB4H");

/// Wayland `wl_shm::Format::Argb8888` wire code (`0`).
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;

/// Wayland `wl_shm::Format::Xrgb8888` wire code (`1`).
pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;

/// Bidirectional pixel format metadata for an imported Wayland client buffer (DMA-BUF or
/// `wl_shm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientFormatInfo {
    /// Linux DRM FourCC code (little-endian ASCII bytes, e.g. `AR24`, `XR24`, `AB24`, `XB24`).
    pub fourcc: u32,
    /// Vulkan image format used for `VkImage` creation on DMA-BUF import.
    pub vk_format: vk::Format,
    /// Corresponding `wgpu::TextureFormat` used for `wgpu::Texture` wrapping and shader sampling.
    pub wgpu_format: wgpu::TextureFormat,
    /// Whether the source format carries an undefined `X` channel that the compositor shader must
    /// treat as opaque (`alpha = 1.0`).
    pub is_opaque: bool,
    /// Bytes per pixel for single-plane packed formats.
    pub bytes_per_pixel: u32,
}

impl ClientFormatInfo {
    /// Returns `true` when `wgpu` samples this format through a red/blue-swapped 10-bit view
    /// (`A2R10G10B10_UNORM_PACK32` viewed as `wgpu::TextureFormat::Rgb10a2Unorm` /
    /// `A2B10G10R10_UNORM_PACK32`), indicating the compositor shader should swap R and B channels.
    #[must_use]
    pub const fn swaps_red_blue(&self) -> bool {
        matches!(self.vk_format, vk::Format::A2R10G10B10_UNORM_PACK32)
    }

    /// Returns the DRM FourCC decoded as 4 little-endian ASCII bytes (for diagnostics/logging).
    #[must_use]
    pub const fn fourcc_bytes(&self) -> [u8; 4] {
        self.fourcc.to_le_bytes()
    }
}

/// Complete table of supported little-endian client buffer pixel formats.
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

/// Maps a Linux DRM FourCC code to its [`ClientFormatInfo`], returning `None` for unsupported
/// formats.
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

/// Maps a `(vk::Format, is_opaque)` pair back to its corresponding [`ClientFormatInfo`].
///
/// sRGB Vulkan variants (`B8G8R8A8_SRGB`, `R8G8B8A8_SRGB`) map to the same DRM FourCC family as
/// their linear/UNORM counterparts.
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

/// Maps a `(wgpu::TextureFormat, is_opaque)` pair to its canonical [`ClientFormatInfo`].
///
/// For `Rgb10a2Unorm`, this selects the native Vulkan `A2B10G10R10_UNORM_PACK32` entry
/// (`ABGR2101010` / `XBGR2101010`), which matches `wgpu`'s channel order without red/blue
/// swizzling.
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

/// Maps a `(wgpu::TextureFormat, is_opaque)` pair to its canonical Linux DRM FourCC code.
///
/// Both UNORM and sRGB 8-bit formats map to their corresponding DRM FourCC family (`AR24`/`XR24`
/// for BGRA, `AB24`/`XB24` for RGBA), `Rgb10a2Unorm` maps to `AB30`/`XB30`, and `Rgba16Float` maps
/// to `AB4H`/`XB4H`.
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

/// Supported Wayland `wl_shm` CPU pixel formats for [`crate::ShmTextureCache`] uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShmPixelFormat {
    /// Little-endian `[B, G, R, A]` (`WL_SHM_FORMAT_ARGB8888` / `AR24`).
    Argb8888,
    /// Little-endian `[B, G, R, X]` (`WL_SHM_FORMAT_XRGB8888` / `XR24`, opaque).
    Xrgb8888,
    /// Little-endian `[R, G, B, A]` (`AB24`).
    Abgr8888,
    /// Little-endian `[R, G, B, X]` (`XB24`, opaque).
    Xbgr8888,
    /// Little-endian `R16G16B16A16F` (`AB4H`, 64-bit half-float RGBA).
    Rgba16Float,
}

impl ShmPixelFormat {
    /// Converts a Wayland `wl_shm::Format` raw `u32` code (where `0 = Argb8888`, `1 = Xrgb8888`,
    /// and all other codes equal their DRM FourCC) into a [`ShmPixelFormat`].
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

    /// Converts a Linux DRM FourCC code into a [`ShmPixelFormat`] if supported for SHM uploads.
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

    /// Returns the Linux DRM FourCC corresponding to this SHM pixel format.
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

    /// Returns the full [`ClientFormatInfo`] metadata for this SHM pixel format.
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

    /// Returns `true` if this SHM format ignores the alpha channel (`Xrgb8888` / `Xbgr8888`).
    #[must_use]
    pub const fn is_opaque(self) -> bool {
        matches!(self, Self::Xrgb8888 | Self::Xbgr8888)
    }

    /// Returns the byte width of one pixel.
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
