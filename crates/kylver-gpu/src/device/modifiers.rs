// SPDX-License-Identifier: MIT

use super::{DrmFormatModifier, VulkanHostCapabilities, VulkanInteropHandles};
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
};
use crate::format_table::{
    DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
};
use ash::vk;

pub const DRM_FORMAT_MOD_VENDOR_AMD: u64 = 0x02;
const AMD_FMT_MOD_TILE_VER_GFX9: u8 = 1;
const AMD_FMT_MOD_TILE_VER_GFX12: u8 = 5;
const AMD_FMT_MOD_TILE_VERSION_MASK: u64 = 0xFF;
const AMD_FMT_MOD_TILE_SHIFT: u32 = 8;
const AMD_FMT_MOD_TILE_MASK: u64 = 0x1F;
const AMD_FMT_MOD_DCC_SHIFT: u32 = 13;
const AMD_FMT_MOD_DCC_RETILE_SHIFT: u32 = 14;
const AMD_FMT_MOD_DCC_PIPE_ALIGN_SHIFT: u32 = 15;
const AMD_FMT_MOD_DCC_INDEPENDENT_64B_SHIFT: u32 = 16;
const AMD_FMT_MOD_DCC_INDEPENDENT_128B_SHIFT: u32 = 17;
const AMD_FMT_MOD_DCC_MAX_COMPRESSED_BLOCK_SHIFT: u32 = 18;
const AMD_FMT_MOD_DCC_MAX_COMPRESSED_BLOCK_MASK: u64 = 0x3;
const AMD_FMT_MOD_DCC_CONSTANT_ENCODE_SHIFT: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmdModifierInfo {
    pub tile_version: u8,
    pub tile: u8,
    pub dcc: bool,
    pub dcc_retile: bool,
    pub dcc_pipe_align: bool,
    pub dcc_independent_64b: bool,
    pub dcc_independent_128b: bool,
    pub dcc_max_compressed_block: u8,
    pub dcc_constant_encode: bool,
}

impl AmdModifierInfo {
    // GFX9–GFX11 pipe-aligned DCC without a retiled display surface cannot be scanned out by DCN.
    #[must_use]
    pub const fn is_pipe_aligned_non_displayable(self) -> bool {
        self.tile_version >= AMD_FMT_MOD_TILE_VER_GFX9
            && self.tile_version < AMD_FMT_MOD_TILE_VER_GFX12
            && self.dcc
            && self.dcc_pipe_align
            && !self.dcc_retile
    }
}

#[must_use]
pub const fn decode_amd_modifier(modifier: u64) -> Option<AmdModifierInfo> {
    if (modifier >> 56) != DRM_FORMAT_MOD_VENDOR_AMD {
        return None;
    }
    Some(AmdModifierInfo {
        tile_version: (modifier & AMD_FMT_MOD_TILE_VERSION_MASK) as u8,
        tile: ((modifier >> AMD_FMT_MOD_TILE_SHIFT) & AMD_FMT_MOD_TILE_MASK) as u8,
        dcc: ((modifier >> AMD_FMT_MOD_DCC_SHIFT) & 1) != 0,
        dcc_retile: ((modifier >> AMD_FMT_MOD_DCC_RETILE_SHIFT) & 1) != 0,
        dcc_pipe_align: ((modifier >> AMD_FMT_MOD_DCC_PIPE_ALIGN_SHIFT) & 1) != 0,
        dcc_independent_64b: ((modifier >> AMD_FMT_MOD_DCC_INDEPENDENT_64B_SHIFT) & 1) != 0,
        dcc_independent_128b: ((modifier >> AMD_FMT_MOD_DCC_INDEPENDENT_128B_SHIFT) & 1) != 0,
        dcc_max_compressed_block: ((modifier >> AMD_FMT_MOD_DCC_MAX_COMPRESSED_BLOCK_SHIFT)
            & AMD_FMT_MOD_DCC_MAX_COMPRESSED_BLOCK_MASK) as u8,
        dcc_constant_encode: ((modifier >> AMD_FMT_MOD_DCC_CONSTANT_ENCODE_SHIFT) & 1) != 0,
    })
}

#[must_use]
pub fn describe_drm_modifier(modifier: u64) -> String {
    match modifier {
        DRM_FORMAT_MOD_LINEAR => return "LINEAR".to_owned(),
        DRM_FORMAT_MOD_INVALID => return "INVALID".to_owned(),
        _ => {}
    }
    if let Some(amd) = decode_amd_modifier(modifier) {
        if amd.dcc {
            return format!(
                "AMD(raw={modifier:#x}, tile_ver={}, tile={}, dcc=1, retile={}, pipe_align={}, indep64b={}, indep128b={}, max_blk={}, const_enc={})",
                amd.tile_version,
                amd.tile,
                u8::from(amd.dcc_retile),
                u8::from(amd.dcc_pipe_align),
                u8::from(amd.dcc_independent_64b),
                u8::from(amd.dcc_independent_128b),
                amd.dcc_max_compressed_block,
                u8::from(amd.dcc_constant_encode),
            );
        }
        return format!(
            "AMD(raw={modifier:#x}, tile_ver={}, tile={}, dcc=0)",
            amd.tile_version, amd.tile,
        );
    }
    let vendor = modifier >> 56;
    let value = modifier & 0x00ff_ffff_ffff_ffff;
    format!("vendor={vendor:#04x} val={value:#x} (raw={modifier:#x})")
}

const PROBED_DRM_FORMATS: &[(vk::Format, &[u32])] = &[
    (
        vk::Format::B8G8R8A8_UNORM,
        &[DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888],
    ),
    (
        vk::Format::R8G8B8A8_UNORM,
        &[DRM_FORMAT_ABGR8888, DRM_FORMAT_XBGR8888],
    ),
    (
        vk::Format::A2R10G10B10_UNORM_PACK32,
        &[DRM_FORMAT_ARGB2101010, DRM_FORMAT_XRGB2101010],
    ),
    (
        vk::Format::A2B10G10R10_UNORM_PACK32,
        &[DRM_FORMAT_ABGR2101010, DRM_FORMAT_XBGR2101010],
    ),
    (
        vk::Format::R16G16B16A16_SFLOAT,
        &[DRM_FORMAT_ABGR16161616F, DRM_FORMAT_XBGR16161616F],
    ),
];

fn is_sampleable_with_linear_filter(features: vk::FormatFeatureFlags) -> bool {
    features.contains(
        vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
    )
}

fn drm_format_modifiers_from_vk_props(
    fourccs: &[u32],
    raw_props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Vec<DrmFormatModifier> {
    let mut out = Vec::new();
    for prop in raw_props {
        let features = prop.drm_format_modifier_tiling_features;
        let sampleable = is_sampleable_with_linear_filter(features);
        let renderable = features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
        if !sampleable && !renderable {
            continue;
        }
        for &fourcc in fourccs {
            out.push(DrmFormatModifier {
                fourcc,
                modifier: prop.drm_format_modifier,
                sampleable,
                renderable,
            });
        }
    }
    out
}

fn linear_drm_format_modifiers_from_features(
    fourccs: &[u32],
    linear_features: vk::FormatFeatureFlags,
) -> Vec<DrmFormatModifier> {
    let sampleable = is_sampleable_with_linear_filter(linear_features);
    let renderable = linear_features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
    if !sampleable && !renderable {
        return Vec::new();
    }
    fourccs
        .iter()
        .map(|&fourcc| DrmFormatModifier {
            fourcc,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable,
            renderable,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransferFormatFeatures {
    pub transfer_src: bool,
    pub transfer_dst: bool,
    pub blit_src: bool,
    pub blit_dst: bool,
}

impl TransferFormatFeatures {
    #[must_use]
    pub const fn from_vk_features(features: vk::FormatFeatureFlags) -> Self {
        Self {
            transfer_src: features.contains(vk::FormatFeatureFlags::TRANSFER_SRC),
            transfer_dst: features.contains(vk::FormatFeatureFlags::TRANSFER_DST),
            blit_src: features.contains(vk::FormatFeatureFlags::BLIT_SRC),
            blit_dst: features.contains(vk::FormatFeatureFlags::BLIT_DST),
        }
    }
}

#[expect(
    unsafe_code,
    reason = "querying Vulkan DRM format modifier properties requires unsafe vkGetPhysicalDeviceFormatProperties2"
)]
pub(crate) fn query_drm_modifier_properties(
    ash_instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    vk_format: vk::Format,
) -> Vec<vk::DrmFormatModifierPropertiesEXT> {
    let count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: Both Vulkan instance and physical device are >= 1.1,
        // `VK_EXT_image_drm_format_modifier` is enabled, and `mod_list` outlives `format_props`.
        unsafe {
            ash_instance.get_physical_device_format_properties2(
                physical_device,
                vk_format,
                &mut format_props,
            );
        }
        usize::try_from(mod_list.drm_format_modifier_count).unwrap_or(0)
    };
    if count == 0 {
        return Vec::new();
    }
    let mut raw_props = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let actual_count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut raw_props);
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `raw_props` has initialized length `count` and stays live and unmoved while
        // mutably borrowed by `mod_list` across the call; `mod_list` outlives `format_props`.
        unsafe {
            ash_instance.get_physical_device_format_properties2(
                physical_device,
                vk_format,
                &mut format_props,
            );
        }
        usize::try_from(mod_list.drm_format_modifier_count)
            .unwrap_or(0)
            .min(raw_props.len())
    };
    raw_props.truncate(actual_count);
    raw_props
}

#[expect(
    unsafe_code,
    reason = "querying transfer/blit format features requires unsafe vkGetPhysicalDeviceFormatProperties2 / vkGetPhysicalDeviceFormatProperties"
)]
pub(crate) fn query_transfer_format_features(
    ash_instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    format_and_modifier: (vk::Format, u64),
    has_drm_modifier_ext: bool,
) -> TransferFormatFeatures {
    let (vk_format, modifier) = format_and_modifier;
    if has_drm_modifier_ext && modifier != DRM_FORMAT_MOD_INVALID {
        let props = query_drm_modifier_properties(ash_instance, physical_device, vk_format);
        return props
            .into_iter()
            .find(|p| p.drm_format_modifier == modifier)
            .map(|p| {
                TransferFormatFeatures::from_vk_features(p.drm_format_modifier_tiling_features)
            })
            .unwrap_or_default();
    }
    // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles.
    let props =
        unsafe { ash_instance.get_physical_device_format_properties(physical_device, vk_format) };
    let features = if modifier == DRM_FORMAT_MOD_LINEAR {
        props.linear_tiling_features
    } else {
        props.optimal_tiling_features
    };
    TransferFormatFeatures::from_vk_features(features)
}

fn append_missing_linear_modifiers(
    modifiers: &mut Vec<DrmFormatModifier>,
    fourccs: &[u32],
    linear_features: vk::FormatFeatureFlags,
) {
    for candidate in linear_drm_format_modifiers_from_features(fourccs, linear_features) {
        let exists = modifiers.iter().any(|existing| {
            existing.fourcc == candidate.fourcc && existing.modifier == DRM_FORMAT_MOD_LINEAR
        });
        if !exists {
            modifiers.push(candidate);
        }
    }
}

#[expect(
    unsafe_code,
    reason = "querying Vulkan DRM format modifier properties requires unsafe vkGetPhysicalDeviceFormatProperties2 / vkGetPhysicalDeviceFormatProperties"
)]
pub(super) fn query_drm_format_modifiers(
    interop: &VulkanInteropHandles,
    capabilities: &VulkanHostCapabilities,
    has_vk_1_1_props2: bool,
) -> Vec<DrmFormatModifier> {
    if !capabilities.supports_dmabuf_export {
        return Vec::new();
    }
    let ash_instance = interop.instance();
    let physical_device = interop.physical_device();

    let mut modifiers = Vec::new();
    if capabilities.supports_drm_format_modifier && has_vk_1_1_props2 {
        for &(vk_format, fourccs) in PROBED_DRM_FORMATS {
            let raw_props = query_drm_modifier_properties(ash_instance, physical_device, vk_format);
            modifiers.extend(drm_format_modifiers_from_vk_props(fourccs, &raw_props));
            // Ensure DRM_FORMAT_MOD_LINEAR is advertised whenever the driver supports linear
            // sampling, so PRIME/offloaded clients can fall back to R-sampleable linear buffers.
            if vk_format != vk::Format::R16G16B16A16_SFLOAT {
                // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles.
                let props = unsafe {
                    ash_instance.get_physical_device_format_properties(physical_device, vk_format)
                };
                append_missing_linear_modifiers(
                    &mut modifiers,
                    fourccs,
                    props.linear_tiling_features,
                );
            }
        }
    } else {
        for &(vk_format, fourccs) in PROBED_DRM_FORMATS {
            // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles.
            let props = unsafe {
                ash_instance.get_physical_device_format_properties(physical_device, vk_format)
            };
            modifiers.extend(linear_drm_format_modifiers_from_features(
                fourccs,
                props.linear_tiling_features,
            ));
        }
    }

    modifiers
}

#[expect(
    unsafe_code,
    reason = "probing planar DMA-BUF storage support requires unsafe vkGetPhysicalDeviceImageFormatProperties2"
)]
pub(super) fn query_capture_format_modifiers(
    interop: &VulkanInteropHandles,
    capabilities: &VulkanHostCapabilities,
    has_vk_1_1_props2: bool,
) -> Vec<super::CaptureFormatModifier> {
    if !capabilities.supports_dmabuf_export {
        return Vec::new();
    }
    let ash_instance = interop.instance();
    let physical_device = interop.physical_device();
    let mut out = Vec::new();

    for &(vk_format, fourccs) in PROBED_DRM_FORMATS {
        if capabilities.supports_drm_format_modifier && has_vk_1_1_props2 {
            let raw_props = query_drm_modifier_properties(ash_instance, physical_device, vk_format);
            append_packed_capture_modifiers(&mut out, fourccs, &raw_props);
            if vk_format != vk::Format::R16G16B16A16_SFLOAT {
                // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles.
                let props = unsafe {
                    ash_instance.get_physical_device_format_properties(physical_device, vk_format)
                };
                append_missing_linear_capture_modifiers(
                    &mut out,
                    fourccs,
                    props.linear_tiling_features,
                );
            }
        } else {
            // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles.
            let props = unsafe {
                ash_instance.get_physical_device_format_properties(physical_device, vk_format)
            };
            append_missing_linear_capture_modifiers(
                &mut out,
                fourccs,
                props.linear_tiling_features,
            );
        }
    }

    if capabilities.supports_drm_format_modifier && has_vk_1_1_props2 {
        probe_planar_capture_modifiers(ash_instance, physical_device, &mut out);
    }

    out
}

fn append_packed_capture_modifiers(
    out: &mut Vec<super::CaptureFormatModifier>,
    fourccs: &[u32],
    raw_props: &[vk::DrmFormatModifierPropertiesEXT],
) {
    for prop in raw_props {
        let features = prop.drm_format_modifier_tiling_features;
        let sampleable = is_sampleable_with_linear_filter(features);
        let renderable = features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
        let storage_writable = features.contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
        if !sampleable && !renderable && !storage_writable {
            continue;
        }
        for &fourcc in fourccs {
            out.push(super::CaptureFormatModifier {
                fourcc,
                modifier: prop.drm_format_modifier,
                sampleable,
                renderable,
                storage_writable,
                p010_storage_kind: None,
            });
        }
    }
}

fn append_missing_linear_capture_modifiers(
    out: &mut Vec<super::CaptureFormatModifier>,
    fourccs: &[u32],
    linear_features: vk::FormatFeatureFlags,
) {
    let sampleable = is_sampleable_with_linear_filter(linear_features);
    let renderable = linear_features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
    let storage_writable = linear_features.contains(vk::FormatFeatureFlags::STORAGE_IMAGE);
    if !sampleable && !renderable && !storage_writable {
        return;
    }
    for &fourcc in fourccs {
        let exists = out
            .iter()
            .any(|entry| entry.fourcc == fourcc && entry.modifier == DRM_FORMAT_MOD_LINEAR);
        if !exists {
            out.push(super::CaptureFormatModifier {
                fourcc,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable,
                renderable,
                storage_writable,
                p010_storage_kind: None,
            });
        }
    }
}

fn probe_planar_capture_modifiers(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    out: &mut Vec<super::CaptureFormatModifier>,
) {
    use crate::format_table::{
        NV12_CAPTURE_FORMAT_INFO, P010_UINT_CAPTURE_FORMAT_INFO, P010_UNORM_CAPTURE_FORMAT_INFO,
    };

    let nv12_mods = query_drm_modifier_properties(
        instance,
        physical_device,
        NV12_CAPTURE_FORMAT_INFO.vk_format,
    );
    for prop in collect_planar_candidate_modifiers(&nv12_mods) {
        if probe_planar_storage_modifier(
            instance,
            physical_device,
            NV12_CAPTURE_FORMAT_INFO,
            prop.drm_format_modifier,
        ) {
            out.push(super::CaptureFormatModifier {
                fourcc: NV12_CAPTURE_FORMAT_INFO.fourcc,
                modifier: prop.drm_format_modifier,
                sampleable: is_sampleable_with_linear_filter(
                    prop.drm_format_modifier_tiling_features,
                ),
                renderable: false,
                storage_writable: true,
                p010_storage_kind: None,
            });
        }
    }

    let p010_mods = query_drm_modifier_properties(
        instance,
        physical_device,
        P010_UINT_CAPTURE_FORMAT_INFO.vk_format,
    );
    for prop in collect_planar_candidate_modifiers(&p010_mods) {
        let kind = if probe_planar_storage_modifier(
            instance,
            physical_device,
            P010_UINT_CAPTURE_FORMAT_INFO,
            prop.drm_format_modifier,
        ) {
            Some(crate::format_table::P010StorageKind::Uint16)
        } else if probe_planar_storage_modifier(
            instance,
            physical_device,
            P010_UNORM_CAPTURE_FORMAT_INFO,
            prop.drm_format_modifier,
        ) {
            Some(crate::format_table::P010StorageKind::Unorm16)
        } else {
            None
        };
        if let Some(p010_kind) = kind {
            out.push(super::CaptureFormatModifier {
                fourcc: P010_UINT_CAPTURE_FORMAT_INFO.fourcc,
                modifier: prop.drm_format_modifier,
                sampleable: is_sampleable_with_linear_filter(
                    prop.drm_format_modifier_tiling_features,
                ),
                renderable: false,
                storage_writable: true,
                p010_storage_kind: Some(p010_kind),
            });
        }
    }
}

pub(crate) fn collect_planar_candidate_modifiers(
    raw_props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Vec<vk::DrmFormatModifierPropertiesEXT> {
    let mut out = Vec::new();
    for &prop in raw_props {
        if prop.drm_format_modifier_plane_count == 1 || prop.drm_format_modifier_plane_count == 2 {
            out.push(prop);
        }
    }
    if !out
        .iter()
        .any(|p| p.drm_format_modifier == DRM_FORMAT_MOD_LINEAR)
    {
        out.insert(
            0,
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
                .drm_format_modifier_plane_count(2),
        );
    }
    out
}

#[expect(
    unsafe_code,
    reason = "probing planar storage modifier support requires unsafe vkGetPhysicalDeviceImageFormatProperties2"
)]
pub(crate) fn probe_planar_storage_modifier(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    info: crate::format_table::PlanarCaptureFormatInfo,
    modifier: u64,
) -> bool {
    let format_list = info.format_list();
    let mut list_info = vk::ImageFormatListCreateInfo::default().view_formats(&format_list);
    let mut drm_mod_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut ext_mem_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let format_info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(info.vk_format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::STORAGE)
        .flags(vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE)
        .push_next(&mut drm_mod_info)
        .push_next(&mut list_info)
        .push_next(&mut ext_mem_info);

    let mut ext_mem_props = vk::ExternalImageFormatProperties::default();
    let mut props2 = vk::ImageFormatProperties2::default().push_next(&mut ext_mem_props);
    // SAFETY: `instance` and `physical_device` are live >= 1.1 handles with
    // `VK_EXT_image_drm_format_modifier` enabled, and all `pNext` structs live on the stack across
    // the call.
    let res = unsafe {
        instance.get_physical_device_image_format_properties2(
            physical_device,
            &format_info,
            &mut props2,
        )
    };
    res.is_ok()
        && ext_mem_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probed_drm_formats_include_fp16_hdr_fourccs() {
        assert!(PROBED_DRM_FORMATS.contains(&(
            vk::Format::R16G16B16A16_SFLOAT,
            &[DRM_FORMAT_ABGR16161616F, DRM_FORMAT_XBGR16161616F],
        )));
    }

    #[test]
    fn drm_format_modifiers_from_vk_props_filters_unusable_and_expands_fourccs() {
        let tiled_modifier = 0x0100_0000_0000_0001_u64;
        let no_linear_filter_mod = 0x0100_0000_0000_0002_u64;
        let raw_props = [
            // Unusable modifier (neither sampleable nor renderable): must be skipped.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(0xDEAD_BEEF)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::TRANSFER_SRC),
            // SAMPLED_IMAGE without SAMPLED_IMAGE_FILTER_LINEAR: must be skipped.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(0xDEAD_0001)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
            // Linear: both sampleable (with linear filter) and renderable.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(
                    vk::FormatFeatureFlags::SAMPLED_IMAGE
                        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
                        | vk::FormatFeatureFlags::COLOR_ATTACHMENT,
                ),
            // Tiled: sampleable (with linear filter) only.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(tiled_modifier)
                .drm_format_modifier_plane_count(2)
                .drm_format_modifier_tiling_features(
                    vk::FormatFeatureFlags::SAMPLED_IMAGE
                        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
                ),
            // SAMPLED_IMAGE + COLOR_ATTACHMENT without linear filter: renderable only.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(no_linear_filter_mod)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(
                    vk::FormatFeatureFlags::SAMPLED_IMAGE
                        | vk::FormatFeatureFlags::COLOR_ATTACHMENT,
                ),
        ];

        let parsed = drm_format_modifiers_from_vk_props(
            &[DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888],
            &raw_props,
        );
        assert_eq!(
            parsed,
            vec![
                DrmFormatModifier {
                    fourcc: DRM_FORMAT_ARGB8888,
                    modifier: DRM_FORMAT_MOD_LINEAR,
                    sampleable: true,
                    renderable: true,
                },
                DrmFormatModifier {
                    fourcc: DRM_FORMAT_XRGB8888,
                    modifier: DRM_FORMAT_MOD_LINEAR,
                    sampleable: true,
                    renderable: true,
                },
                DrmFormatModifier {
                    fourcc: DRM_FORMAT_ARGB8888,
                    modifier: tiled_modifier,
                    sampleable: true,
                    renderable: false,
                },
                DrmFormatModifier {
                    fourcc: DRM_FORMAT_XRGB8888,
                    modifier: tiled_modifier,
                    sampleable: true,
                    renderable: false,
                },
                DrmFormatModifier {
                    fourcc: DRM_FORMAT_ARGB8888,
                    modifier: no_linear_filter_mod,
                    sampleable: false,
                    renderable: true,
                },
                DrmFormatModifier {
                    fourcc: DRM_FORMAT_XRGB8888,
                    modifier: no_linear_filter_mod,
                    sampleable: false,
                    renderable: true,
                },
            ]
        );
    }

    #[test]
    fn linear_drm_format_modifiers_from_features_handles_renderable_and_empty_flags() {
        assert!(
            linear_drm_format_modifiers_from_features(
                &[DRM_FORMAT_ABGR8888],
                vk::FormatFeatureFlags::TRANSFER_DST,
            )
            .is_empty()
        );
        assert!(
            linear_drm_format_modifiers_from_features(
                &[DRM_FORMAT_ABGR8888],
                vk::FormatFeatureFlags::SAMPLED_IMAGE,
            )
            .is_empty()
        );

        let linear = linear_drm_format_modifiers_from_features(
            &[DRM_FORMAT_ABGR8888],
            vk::FormatFeatureFlags::COLOR_ATTACHMENT,
        );
        assert_eq!(
            linear,
            vec![DrmFormatModifier {
                fourcc: DRM_FORMAT_ABGR8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: false,
                renderable: true,
            }]
        );

        let sample_linear = linear_drm_format_modifiers_from_features(
            &[DRM_FORMAT_ABGR8888],
            vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        );
        assert_eq!(
            sample_linear,
            vec![DrmFormatModifier {
                fourcc: DRM_FORMAT_ABGR8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: false,
            }]
        );
    }

    #[test]
    fn decode_amd_modifier_extracts_dcc_and_tile_flags() {
        let amd = |val: u64| (DRM_FORMAT_MOD_VENDOR_AMD << 56) | val;
        // GFX11 displayable DCC with retile + independent 128B + constant encode + max_blk=1.
        let gfx11_retiled = amd(4_u64
            | (31 << 8)
            | (1 << AMD_FMT_MOD_DCC_SHIFT)
            | (1 << AMD_FMT_MOD_DCC_RETILE_SHIFT)
            | (1 << AMD_FMT_MOD_DCC_INDEPENDENT_128B_SHIFT)
            | (1 << AMD_FMT_MOD_DCC_MAX_COMPRESSED_BLOCK_SHIFT)
            | (1 << AMD_FMT_MOD_DCC_CONSTANT_ENCODE_SHIFT));
        let info = decode_amd_modifier(gfx11_retiled).expect("AMD modifier");
        assert_eq!(
            info,
            AmdModifierInfo {
                tile_version: 4,
                tile: 31,
                dcc: true,
                dcc_retile: true,
                dcc_pipe_align: false,
                dcc_independent_64b: false,
                dcc_independent_128b: true,
                dcc_max_compressed_block: 1,
                dcc_constant_encode: true,
            }
        );
        assert!(!info.is_pipe_aligned_non_displayable());
        let desc = describe_drm_modifier(gfx11_retiled);
        assert!(desc.contains("dcc=1"));
        assert!(desc.contains("retile=1"));
        assert!(desc.contains("tile_ver=4"));

        // Reserved tile_version == 0 (GFX8 and older) must not be classified as GFX9-GFX11 pipe-aligned DCC.
        let tile_ver_zero =
            amd((1 << AMD_FMT_MOD_DCC_SHIFT) | (1 << AMD_FMT_MOD_DCC_PIPE_ALIGN_SHIFT));
        assert!(
            !decode_amd_modifier(tile_ver_zero)
                .expect("tile_ver 0 modifier")
                .is_pipe_aligned_non_displayable()
        );

        // GFX9 (tile_version == 1) pipe-aligned DCC without retile is non-displayable.
        let gfx9_pipe_only =
            amd(1_u64 | (1 << AMD_FMT_MOD_DCC_SHIFT) | (1 << AMD_FMT_MOD_DCC_PIPE_ALIGN_SHIFT));
        assert!(
            decode_amd_modifier(gfx9_pipe_only)
                .expect("GFX9 modifier")
                .is_pipe_aligned_non_displayable()
        );

        // GFX11 pipe-aligned DCC without retile is non-displayable.
        let gfx11_pipe_only = amd(4_u64
            | (31 << 8)
            | (1 << AMD_FMT_MOD_DCC_SHIFT)
            | (1 << AMD_FMT_MOD_DCC_PIPE_ALIGN_SHIFT));
        let pipe_info = decode_amd_modifier(gfx11_pipe_only).expect("AMD modifier");
        assert!(pipe_info.is_pipe_aligned_non_displayable());

        // GFX12 has no DCC_RETILE requirement even if pipe_align bit were set.
        let gfx12_dcc = amd(5_u64
            | (3 << 8)
            | (1 << AMD_FMT_MOD_DCC_SHIFT)
            | (1 << AMD_FMT_MOD_DCC_PIPE_ALIGN_SHIFT));
        assert!(
            !decode_amd_modifier(gfx12_dcc)
                .expect("GFX12 modifier")
                .is_pipe_aligned_non_displayable()
        );

        assert_eq!(decode_amd_modifier(DRM_FORMAT_MOD_LINEAR), None);
        assert_eq!(decode_amd_modifier(DRM_FORMAT_MOD_INVALID), None);
        assert_eq!(decode_amd_modifier(0x0100_0000_0000_0001), None);
        assert_eq!(describe_drm_modifier(DRM_FORMAT_MOD_LINEAR), "LINEAR");
        assert_eq!(describe_drm_modifier(DRM_FORMAT_MOD_INVALID), "INVALID");
        assert!(describe_drm_modifier(amd(4)).contains("dcc=0"));
        assert!(describe_drm_modifier(0x0300_0000_0000_0010).contains("vendor=0x03"));
    }
}
