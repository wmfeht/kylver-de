// SPDX-License-Identifier: MIT

use super::{CaptureCropRect, CaptureDmabufFormat};
use crate::client_import::MAX_DMABUF_PLANES;
use crate::device::DrmFormatModifier;
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
};
use crate::error::GpuError;
use crate::format_table::{
    ClientFormatInfo, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, fourcc_to_client_format,
};
use crate::scanout_target::ScanoutDmabufDesc;

const CAPTURE_DMABUF_FOURCCS: [u32; 8] = [
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XRGB8888,
    DRM_FORMAT_ABGR8888,
    DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_ABGR16161616F,
    DRM_FORMAT_XBGR16161616F,
];

#[must_use]
pub fn capture_dmabuf_formats_from_modifiers(
    modifiers: &[DrmFormatModifier],
    supports_dmabuf_export: bool,
) -> Vec<CaptureDmabufFormat> {
    if !supports_dmabuf_export {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(CAPTURE_DMABUF_FOURCCS.len());
    for fourcc in CAPTURE_DMABUF_FOURCCS {
        let supported_mods = renderable_modifiers(fourcc, modifiers);
        if !supported_mods.is_empty() {
            out.push(CaptureDmabufFormat {
                fourcc,
                modifiers: supported_mods,
            });
        }
    }
    out
}

fn renderable_modifiers(fourcc: u32, modifiers: &[DrmFormatModifier]) -> Vec<u64> {
    let mut supported_mods: Vec<u64> = Vec::new();
    let mut has_linear = false;
    let renderable = modifiers
        .iter()
        .filter(|entry| entry.fourcc == fourcc && entry.renderable);
    for entry in renderable {
        if entry.modifier == DRM_FORMAT_MOD_LINEAR {
            has_linear = true;
        } else if !supported_mods.contains(&entry.modifier) {
            supported_mods.push(entry.modifier);
        }
    }
    if has_linear {
        supported_mods.insert(0, DRM_FORMAT_MOD_LINEAR);
    }
    supported_mods
}

#[must_use]
pub const fn is_hdr_capture_dmabuf_fourcc(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_XBGR2101010
            | DRM_FORMAT_ABGR2101010
            | DRM_FORMAT_ABGR16161616F
            | DRM_FORMAT_XBGR16161616F
    )
}

#[must_use]
pub const fn is_supported_capture_dmabuf_fourcc(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888
    ) || is_hdr_capture_dmabuf_fourcc(fourcc)
}

pub fn validate_capture_dmabuf_desc(
    desc: &ScanoutDmabufDesc<'_>,
    crop: CaptureCropRect,
    max_texture_dimension_2d: u32,
) -> Result<ClientFormatInfo, GpuError> {
    validate_destination_size(desc, crop, max_texture_dimension_2d)?;
    let format_info = capture_destination_format(desc.fourcc)?;
    validate_capture_planes(desc)?;
    validate_row_stride(desc, format_info.bytes_per_pixel)?;
    Ok(format_info)
}

fn capture_destination_format(fourcc: u32) -> Result<ClientFormatInfo, GpuError> {
    if !is_supported_capture_dmabuf_fourcc(fourcc) {
        return Err(GpuError::DmabufImport(format!(
            "unsupported capture destination DRM FourCC {fourcc:#010x} ({:?})",
            fourcc.to_le_bytes()
        )));
    }
    fourcc_to_client_format(fourcc).ok_or_else(|| {
        GpuError::DmabufImport(format!(
            "capture destination DRM FourCC {fourcc:#010x} missing from format table"
        ))
    })
}

fn validate_destination_size(
    desc: &ScanoutDmabufDesc<'_>,
    crop: CaptureCropRect,
    max_texture_dimension_2d: u32,
) -> Result<(), GpuError> {
    let empty = desc.width == 0 || desc.height == 0;
    if empty || exceeds_texture_limit(desc, max_texture_dimension_2d) {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }
    if desc.width != crop.width || desc.height != crop.height {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }
    Ok(())
}

fn exceeds_texture_limit(desc: &ScanoutDmabufDesc<'_>, limit: u32) -> bool {
    desc.width > limit || desc.height > limit
}

fn validate_capture_planes(desc: &ScanoutDmabufDesc<'_>) -> Result<(), GpuError> {
    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::DmabufImport(format!(
            "invalid capture DMA-BUF plane count {} (expected 1..={MAX_DMABUF_PLANES})",
            desc.planes.len()
        )));
    }

    if let Some(idx) = desc.planes.iter().position(|plane| plane.stride == 0) {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF plane {idx} has zero stride"
        )));
    }
    Ok(())
}

fn validate_row_stride(desc: &ScanoutDmabufDesc<'_>, bytes_per_pixel: u32) -> Result<(), GpuError> {
    let min_row_bytes = desc
        .width
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| GpuError::DmabufImport("capture row byte size overflow".to_owned()))?;
    let check_stride = matches!(
        desc.modifier,
        DRM_FORMAT_MOD_LINEAR | DRM_FORMAT_MOD_INVALID
    );
    if check_stride && desc.planes[0].stride < min_row_bytes {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF plane 0 stride {} is smaller than width * bpp ({min_row_bytes})",
            desc.planes[0].stride
        )));
    }
    Ok(())
}
