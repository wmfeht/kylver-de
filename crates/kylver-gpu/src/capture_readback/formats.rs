// SPDX-License-Identifier: MIT

use super::{CaptureCropRect, CaptureDmabufFormat};
use crate::client_import::MAX_DMABUF_PLANES;
use crate::device::{CaptureFormatModifier, DrmFormatModifier};
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
};
use crate::error::GpuError;
use crate::format_table::{
    ClientFormatInfo, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_NV12,
    DRM_FORMAT_P010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F,
    DRM_FORMAT_XRGB8888, P010StorageKind, PlanarCaptureFormatInfo, fourcc_to_client_format,
    fourcc_to_planar_capture_format, is_planar_capture_fourcc,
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

const PLANAR_CAPTURE_DMABUF_FOURCCS: [u32; 2] = [DRM_FORMAT_NV12, DRM_FORMAT_P010];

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

#[must_use]
pub fn capture_dmabuf_formats_from_storage_modifiers(
    modifiers: &[CaptureFormatModifier],
    supports_dmabuf_export: bool,
    target_size: Option<(u32, u32)>,
) -> Vec<CaptureDmabufFormat> {
    if !supports_dmabuf_export {
        return Vec::new();
    }
    let allow_planar = target_size
        .is_none_or(|(w, h)| w > 0 && h > 0 && w.is_multiple_of(2) && h.is_multiple_of(2));

    let mut out =
        Vec::with_capacity(CAPTURE_DMABUF_FOURCCS.len() + PLANAR_CAPTURE_DMABUF_FOURCCS.len());
    for fourcc in CAPTURE_DMABUF_FOURCCS {
        let supported_mods = preferred_capture_modifiers(fourcc, modifiers);
        if !supported_mods.is_empty() {
            out.push(CaptureDmabufFormat {
                fourcc,
                modifiers: supported_mods,
            });
        }
    }
    if allow_planar {
        for fourcc in PLANAR_CAPTURE_DMABUF_FOURCCS {
            let supported_mods = storage_only_modifiers(fourcc, modifiers);
            if !supported_mods.is_empty() {
                out.push(CaptureDmabufFormat {
                    fourcc,
                    modifiers: supported_mods,
                });
            }
        }
    }
    out
}

fn preferred_capture_modifiers(fourcc: u32, modifiers: &[CaptureFormatModifier]) -> Vec<u64> {
    let mut storage_mods = Vec::new();
    let mut render_only_mods = Vec::new();
    let mut has_linear_storage = false;
    let mut has_linear_render = false;
    for entry in modifiers.iter().filter(|entry| entry.fourcc == fourcc) {
        if entry.storage_writable {
            if entry.modifier == DRM_FORMAT_MOD_LINEAR {
                has_linear_storage = true;
            } else if !storage_mods.contains(&entry.modifier) {
                storage_mods.push(entry.modifier);
            }
        } else if entry.renderable {
            if entry.modifier == DRM_FORMAT_MOD_LINEAR {
                has_linear_render = true;
            } else if !render_only_mods.contains(&entry.modifier) {
                render_only_mods.push(entry.modifier);
            }
        }
    }
    let mut out = Vec::with_capacity(storage_mods.len() + render_only_mods.len() + 1);
    if has_linear_storage {
        out.push(DRM_FORMAT_MOD_LINEAR);
    }
    out.extend(storage_mods);
    if has_linear_render && !has_linear_storage {
        out.push(DRM_FORMAT_MOD_LINEAR);
    }
    for modifier in render_only_mods {
        if !out.contains(&modifier) {
            out.push(modifier);
        }
    }
    out
}

fn storage_only_modifiers(fourcc: u32, modifiers: &[CaptureFormatModifier]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut has_linear = false;
    for entry in modifiers
        .iter()
        .filter(|entry| entry.fourcc == fourcc && entry.storage_writable)
    {
        if entry.modifier == DRM_FORMAT_MOD_LINEAR {
            has_linear = true;
        } else if !out.contains(&entry.modifier) {
            out.push(entry.modifier);
        }
    }
    if has_linear {
        out.insert(0, DRM_FORMAT_MOD_LINEAR);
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
            | DRM_FORMAT_P010
    )
}

#[must_use]
pub const fn is_supported_capture_dmabuf_fourcc(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_ARGB8888
            | DRM_FORMAT_XRGB8888
            | DRM_FORMAT_ABGR8888
            | DRM_FORMAT_XBGR8888
            | DRM_FORMAT_NV12
    ) || is_hdr_capture_dmabuf_fourcc(fourcc)
}

pub fn validate_capture_dmabuf_desc(
    desc: &ScanoutDmabufDesc<'_>,
    crop: CaptureCropRect,
    max_texture_dimension_2d: u32,
) -> Result<ClientFormatInfo, GpuError> {
    validate_capture_dmabuf_desc_scalable(desc, crop, max_texture_dimension_2d, false)
}

pub fn validate_capture_dmabuf_desc_scalable(
    desc: &ScanoutDmabufDesc<'_>,
    crop: CaptureCropRect,
    max_texture_dimension_2d: u32,
    allow_scale: bool,
) -> Result<ClientFormatInfo, GpuError> {
    validate_destination_size(desc, crop, max_texture_dimension_2d, allow_scale)?;
    if is_planar_capture_fourcc(desc.fourcc) {
        return Err(GpuError::DmabufImport(format!(
            "planar capture DRM FourCC {:#010x} requires validate_planar_capture_dmabuf_desc",
            desc.fourcc
        )));
    }
    let format_info = capture_destination_format(desc.fourcc)?;
    validate_capture_planes(desc)?;
    validate_row_stride(desc, format_info.bytes_per_pixel)?;
    Ok(format_info)
}

pub fn validate_planar_capture_dmabuf_desc(
    desc: &ScanoutDmabufDesc<'_>,
    max_texture_dimension_2d: u32,
    p010_kind: P010StorageKind,
) -> Result<PlanarCaptureFormatInfo, GpuError> {
    let empty = desc.width == 0 || desc.height == 0;
    let odd = !desc.width.is_multiple_of(2) || !desc.height.is_multiple_of(2);
    if empty || odd || exceeds_texture_limit(desc, max_texture_dimension_2d) {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }
    let info = fourcc_to_planar_capture_format(desc.fourcc, p010_kind).ok_or_else(|| {
        GpuError::DmabufImport(format!(
            "unsupported planar capture DRM FourCC {:#010x}",
            desc.fourcc
        ))
    })?;
    if desc.planes.is_empty() || desc.planes.len() > 2 {
        return Err(GpuError::DmabufImport(format!(
            "invalid planar capture DMA-BUF plane count {} (expected 1 or 2)",
            desc.planes.len()
        )));
    }
    if let Some(idx) = desc.planes.iter().position(|plane| plane.stride == 0) {
        return Err(GpuError::DmabufImport(format!(
            "planar capture DMA-BUF plane {idx} has zero stride"
        )));
    }
    validate_row_stride(desc, u32::from(info.luma_bytes_per_sample))?;
    if desc.planes.len() == 2
        && matches!(
            desc.modifier,
            DRM_FORMAT_MOD_LINEAR | DRM_FORMAT_MOD_INVALID
        )
    {
        let min_uv_bytes = desc
            .width
            .div_ceil(2)
            .checked_mul(2)
            .and_then(|v| v.checked_mul(u32::from(info.luma_bytes_per_sample)))
            .ok_or_else(|| GpuError::DmabufImport("planar chroma row overflow".to_owned()))?;
        if desc.planes[1].stride < min_uv_bytes {
            return Err(GpuError::DmabufImport(format!(
                "planar capture DMA-BUF plane 1 stride {} is smaller than minimum ({min_uv_bytes})",
                desc.planes[1].stride
            )));
        }
    }
    Ok(info)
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
    allow_scale: bool,
) -> Result<(), GpuError> {
    let empty = desc.width == 0 || desc.height == 0;
    if empty || exceeds_texture_limit(desc, max_texture_dimension_2d) {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }
    if !allow_scale && (desc.width != crop.width || desc.height != crop.height) {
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
