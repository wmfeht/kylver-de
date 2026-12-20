// SPDX-License-Identifier: MIT

use super::{
    ClientFormatInfo, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, GpuError, MAX_DMABUF_PLANES,
    ScanoutDmabufDesc, ScanoutModifierCaps,
};
use crate::format_table::fourcc_to_client_format;
use ash::vk;

pub(super) fn validate_nonempty(width: u32, height: u32) -> Result<(), GpuError> {
    if width == 0 || height == 0 {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    Ok(())
}

pub(super) fn validate_dimensions(width: u32, height: u32, max_dim: u32) -> Result<(), GpuError> {
    validate_nonempty(width, height)?;
    if width > max_dim || height > max_dim {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    Ok(())
}

/// Validates a requested `(modifier, plane_count, is_disjoint)` tuple against driver-reported
/// `VkDrmFormatModifierPropertiesEXT` entries for a scanout render target format.
///
/// Requires `VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT`, exact `drmFormatModifierPlaneCount` match,
/// and `VK_FORMAT_FEATURE_DISJOINT_BIT` when `is_disjoint` is `true`. Reports optional
/// `SAMPLED_IMAGE | SAMPLED_IMAGE_FILTER_LINEAR` and `TRANSFER_SRC` capabilities in
/// [`ScanoutModifierCaps`].
///
/// # Errors
/// Returns [`GpuError::ScanoutTarget`] if the modifier is unsupported, lacks
/// `COLOR_ATTACHMENT`, mismatches `plane_count`, or lacks `DISJOINT` for disjoint planes.
pub fn validate_scanout_modifier_props(
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
    props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Result<ScanoutModifierCaps, GpuError> {
    let entry = props
        .iter()
        .find(|prop| prop.drm_format_modifier == modifier)
        .ok_or_else(|| {
            GpuError::ScanoutTarget(format!(
                "DRM format modifier {modifier:#x} is not supported by the active Vulkan driver"
            ))
        })?;

    let features = entry.drm_format_modifier_tiling_features;
    if !features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT) {
        return Err(GpuError::ScanoutTarget(format!(
            "DRM format modifier {modifier:#x} does not support VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT"
        )));
    }

    let expected_planes = usize::try_from(entry.drm_format_modifier_plane_count).unwrap_or(0);
    if plane_count != expected_planes {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout DMA-BUF plane count {plane_count} does not match driver drmFormatModifierPlaneCount {expected_planes} for modifier {modifier:#x}"
        )));
    }

    if is_disjoint && !features.contains(vk::FormatFeatureFlags::DISJOINT) {
        return Err(GpuError::ScanoutTarget(format!(
            "disjoint scanout DMA-BUF planes requested for modifier {modifier:#x}, but driver lacks VK_FORMAT_FEATURE_DISJOINT_BIT"
        )));
    }

    let required_sample_features =
        vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    Ok(ScanoutModifierCaps {
        supports_sampled: features.contains(required_sample_features),
        supports_transfer_src: features.contains(vk::FormatFeatureFlags::TRANSFER_SRC),
    })
}

/// Validates a [`ScanoutDmabufDesc`] purely on the CPU before touching Vulkan.
///
/// Red/blue-swapped 10-bit formats (`XR30`/`AR30`) are accepted only when `allow_swap_rb` is
/// `true` (for HDR encode passes that perform the channel swap explicitly in shader code).
pub(super) fn validate_scanout_desc(
    desc: &ScanoutDmabufDesc<'_>,
    max_texture_dimension_2d: u32,
    allow_swap_rb: bool,
) -> Result<ClientFormatInfo, GpuError> {
    validate_dimensions(desc.width, desc.height, max_texture_dimension_2d)?;

    let format_info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::ScanoutTarget(format!(
            "unsupported scanout DRM FourCC {:#010x} ({:?})",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        ))
    })?;

    if format_info.swaps_red_blue() && !allow_swap_rb {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout DRM FourCC {:#010x} ({:?}) requires red/blue channel swizzle unsupported for direct wgpu color attachment rendering",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        )));
    }

    validate_planes(desc, format_info.bytes_per_pixel)?;
    Ok(format_info)
}

fn validate_planes(desc: &ScanoutDmabufDesc<'_>, bytes_per_pixel: u32) -> Result<(), GpuError> {
    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::ScanoutTarget(format!(
            "invalid scanout DMA-BUF plane count {} (expected 1..={MAX_DMABUF_PLANES})",
            desc.planes.len()
        )));
    }

    for (idx, plane) in desc.planes.iter().enumerate() {
        if plane.stride == 0 {
            return Err(GpuError::ScanoutTarget(format!(
                "scanout DMA-BUF plane {idx} has zero stride"
            )));
        }
    }

    let min_row_bytes = desc
        .width
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| GpuError::ScanoutTarget("scanout row byte size overflow".to_owned()))?;
    let linear_or_implicit =
        desc.modifier == DRM_FORMAT_MOD_LINEAR || desc.modifier == DRM_FORMAT_MOD_INVALID;
    if linear_or_implicit && desc.planes[0].stride < min_row_bytes {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout DMA-BUF plane 0 stride {} is smaller than width * bpp ({min_row_bytes})",
            desc.planes[0].stride
        )));
    }

    Ok(())
}
