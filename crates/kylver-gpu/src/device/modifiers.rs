// SPDX-License-Identifier: MIT

//! DRM format advertisement for the selected Vulkan device.
use super::{DrmFormatModifier, VulkanHostCapabilities, VulkanInteropHandles};
use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};
use crate::format_table::{
    DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
};
use ash::vk;

/// Core compositor Vulkan formats and their corresponding Linux DRM FourCC codes queried at
/// device initialization for `zwp_linux_dmabuf_v1` advertisement and DRM scanout swapchains.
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

/// Converts raw Vulkan `VkDrmFormatModifierPropertiesEXT` entries into usable
/// [`DrmFormatModifier`] descriptors for all `fourccs` backed by the queried `vk::Format`.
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

/// Builds linear-only [`DrmFormatModifier`] descriptors from Vulkan linear tiling features when a
/// hardware driver exposes `VK_EXT_external_memory_dma_buf` without
/// `VK_EXT_image_drm_format_modifier`.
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

/// Queries driver-supported Linux DRM `(fourcc, modifier)` pairs on `physical_device`.
///
/// Returns an empty list gracefully on software rasterizers (`llvmpipe`) or drivers lacking Linux
/// DMA-BUF external memory support.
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
            let count = {
                let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
                let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
                // SAFETY: Both Vulkan instance and physical device are >= 1.1,
                // `VK_EXT_image_drm_format_modifier` is enabled, and `mod_list` outlives
                // `format_props`.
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
                continue;
            }

            let mut raw_props = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
            let actual_count = {
                let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default()
                    .drm_format_modifier_properties(&mut raw_props);
                let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
                // SAFETY: `raw_props` is a `Vec` with initialized length `count` whose heap
                // backing buffer remains live and unmoved while mutably borrowed by `mod_list`
                // across the `vkGetPhysicalDeviceFormatProperties2` call, and `mod_list` outlives
                // `format_props`.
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

            modifiers.extend(drm_format_modifiers_from_vk_props(
                fourccs,
                &raw_props[..actual_count],
            ));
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
}
