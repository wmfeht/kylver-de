// SPDX-License-Identifier: MIT

//! Vulkan adapter preference and DRM node probing.
use super::DrmNodeId;
use ash::vk;
use tracing::warn;

/// Primary and render DRM nodes reported for a Vulkan physical device via
/// `VK_EXT_physical_device_drm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AdapterDrmNodes {
    primary: Option<DrmNodeId>,
    render: Option<DrmNodeId>,
}

impl AdapterDrmNodes {
    const fn from_vk_properties(props: &vk::PhysicalDeviceDrmPropertiesEXT<'_>) -> Self {
        let primary = if props.has_primary != 0 {
            Some(DrmNodeId::new(props.primary_major, props.primary_minor))
        } else {
            None
        };
        let render = if props.has_render != 0 {
            Some(DrmNodeId::new(props.render_major, props.render_minor))
        } else {
            None
        };
        Self { primary, render }
    }

    const fn matches(&self, target: DrmNodeId) -> bool {
        let primary_matches = match self.primary {
            Some(node) => node.major == target.major && node.minor == target.minor,
            None => false,
        };
        let render_matches = match self.render {
            Some(node) => node.major == target.major && node.minor == target.minor,
            None => false,
        };
        primary_matches || render_matches
    }
}

pub(super) fn drm_support(adapter: &wgpu_hal::vulkan::Adapter) -> (bool, bool) {
    let caps = adapter.physical_device_capabilities();
    let properties2 = adapter.shared_instance().instance_api_version() >= vk::API_VERSION_1_1
        && caps.properties().api_version >= vk::API_VERSION_1_1;
    let node_match = properties2 && caps.supports_extension(ash::ext::physical_device_drm::NAME);
    (properties2, node_match)
}

impl DrmNodeId {
    /// Returns `true` if this node matches either the primary or render DRM node reported by
    /// `VK_EXT_physical_device_drm`.
    #[must_use]
    pub const fn matches_vulkan_properties(
        &self,
        props: &vk::PhysicalDeviceDrmPropertiesEXT<'_>,
    ) -> bool {
        AdapterDrmNodes::from_vk_properties(props).matches(*self)
    }
}
/// Returns the adapter selection priority key: Discrete > Integrated > Virtual > Other > Cpu.
const fn adapter_device_type_priority(device_type: wgpu::DeviceType) -> u8 {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

/// Pure selection helper returning `(selected_index, matched_drm_node)` from candidate adapter
/// device types and probed `VK_EXT_physical_device_drm` nodes.
fn select_vulkan_adapter_index(
    candidates: &[(wgpu::DeviceType, Option<AdapterDrmNodes>)],
    target_node: Option<DrmNodeId>,
) -> Option<(usize, bool)> {
    if let Some(target) = target_node
        && let Some((idx, _)) = candidates
            .iter()
            .enumerate()
            .filter(|(_, (_, drm))| drm.is_some_and(|nodes| nodes.matches(target)))
            .min_by_key(|(_, (device_type, _))| adapter_device_type_priority(*device_type))
    {
        return Some((idx, true));
    }

    candidates
        .iter()
        .enumerate()
        .min_by_key(|(_, (device_type, _))| adapter_device_type_priority(*device_type))
        .map(|(idx, _)| (idx, false))
}

/// Probes `VK_EXT_physical_device_drm` primary/render node IDs for `adapter` when supported.
#[expect(
    unsafe_code,
    reason = "probing VK_EXT_physical_device_drm requires unsafe adapter.as_hal and vkGetPhysicalDeviceProperties2"
)]
fn probe_adapter_drm_nodes(adapter: &wgpu::Adapter) -> Option<AdapterDrmNodes> {
    // SAFETY: `adapter` is alive for the duration of this guard; we never destroy the HAL adapter.
    let hal_adapter_guard = unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }?;
    let hal_adapter: &wgpu_hal::vulkan::Adapter = &hal_adapter_guard;
    let (_, supports_node_match) = drm_support(hal_adapter);
    if !supports_node_match {
        return None;
    }

    let ash_instance = hal_adapter.shared_instance().raw_instance();
    let physical_device = hal_adapter.raw_physical_device();
    let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
    {
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
        // SAFETY: Both Vulkan instance and physical device are >= 1.1, `VK_EXT_physical_device_drm`
        // is verified supported on `physical_device`, and `drm_props` outlives `props2`.
        unsafe {
            ash_instance.get_physical_device_properties2(physical_device, &mut props2);
        }
    }
    Some(AdapterDrmNodes::from_vk_properties(&drm_props))
}

/// Picks the best Vulkan adapter, preferring one matching `target_node` via
/// `VK_EXT_physical_device_drm` when `target_node` is `Some`, and falling back to
/// [`pick_best_vulkan_adapter`] priority otherwise.
pub(super) fn pick_vulkan_adapter_for_drm_node(
    adapters: &mut Vec<wgpu::Adapter>,
    target_node: Option<DrmNodeId>,
) -> Option<wgpu::Adapter> {
    if target_node.is_none() {
        return pick_best_vulkan_adapter(std::mem::take(adapters));
    }

    let candidates: Vec<(wgpu::DeviceType, Option<AdapterDrmNodes>)> = adapters
        .iter()
        .map(|adapter| {
            (
                adapter.get_info().device_type,
                probe_adapter_drm_nodes(adapter),
            )
        })
        .collect();
    let (idx, matched) = select_vulkan_adapter_index(&candidates, target_node)?;
    if !matched && let Some(target) = target_node {
        warn!(
            major = target.major,
            minor = target.minor,
            "no Vulkan adapter matched requested DRM node via VK_EXT_physical_device_drm; falling back to best Vulkan adapter"
        );
    }
    Some(adapters.swap_remove(idx))
}

/// Picks the highest-priority Vulkan adapter: Discrete > Integrated > Virtual > Other > Cpu.
fn pick_best_vulkan_adapter(adapters: Vec<wgpu::Adapter>) -> Option<wgpu::Adapter> {
    adapters
        .into_iter()
        .min_by_key(|adapter| adapter_device_type_priority(adapter.get_info().device_type))
}

#[cfg(test)]
mod tests {
    use ash::vk;

    use super::{AdapterDrmNodes, DrmNodeId, select_vulkan_adapter_index};

    #[test]
    fn drm_node_id_matches_primary_and_render_properties() {
        let props = vk::PhysicalDeviceDrmPropertiesEXT {
            has_primary: vk::TRUE,
            primary_major: 226,
            primary_minor: 1,
            has_render: vk::TRUE,
            render_major: 226,
            render_minor: 129,
            ..Default::default()
        };

        assert!(DrmNodeId::new(226, 1).matches_vulkan_properties(&props));
        assert!(DrmNodeId::new(226, 129).matches_vulkan_properties(&props));
        assert!(!DrmNodeId::new(226, 0).matches_vulkan_properties(&props));
        assert!(!DrmNodeId::new(226, 128).matches_vulkan_properties(&props));
        assert!(!DrmNodeId::new(10, 1).matches_vulkan_properties(&props));

        // Disabled primary/render flags must never match even if major/minor numbers happen to match.
        let disabled = vk::PhysicalDeviceDrmPropertiesEXT {
            has_primary: vk::FALSE,
            primary_major: 226,
            primary_minor: 1,
            has_render: vk::FALSE,
            render_major: 226,
            render_minor: 129,
            ..Default::default()
        };

        assert!(!DrmNodeId::new(226, 1).matches_vulkan_properties(&disabled));
        assert!(!DrmNodeId::new(226, 129).matches_vulkan_properties(&disabled));
    }

    #[test]
    fn select_vulkan_adapter_index_prefers_matching_drm_node_and_falls_back_cleanly() {
        let igpu_nodes = AdapterDrmNodes {
            primary: Some(DrmNodeId::new(226, 0)),
            render: Some(DrmNodeId::new(226, 128)),
        };
        let dgpu_nodes = AdapterDrmNodes {
            primary: Some(DrmNodeId::new(226, 1)),
            render: Some(DrmNodeId::new(226, 129)),
        };
        let candidates = [
            (wgpu::DeviceType::Cpu, None),
            (wgpu::DeviceType::IntegratedGpu, Some(igpu_nodes)),
            (wgpu::DeviceType::DiscreteGpu, Some(dgpu_nodes)),
        ];

        // None => highest-priority adapter (DiscreteGpu at index 2).
        assert_eq!(
            select_vulkan_adapter_index(&candidates, None),
            Some((2, false))
        );

        // Explicit match on IntegratedGpu primary or render node beats DiscreteGpu priority.
        assert_eq!(
            select_vulkan_adapter_index(&candidates, Some(DrmNodeId::new(226, 0))),
            Some((1, true))
        );
        assert_eq!(
            select_vulkan_adapter_index(&candidates, Some(DrmNodeId::new(226, 128))),
            Some((1, true))
        );

        // Explicit match on DiscreteGpu render node.
        assert_eq!(
            select_vulkan_adapter_index(&candidates, Some(DrmNodeId::new(226, 129))),
            Some((2, true))
        );

        // Unmatched DRM node falls back gracefully to best Vulkan adapter.
        assert_eq!(
            select_vulkan_adapter_index(&candidates, Some(DrmNodeId::new(226, 99))),
            Some((2, false))
        );

        // Empty adapter list returns None.
        assert_eq!(
            select_vulkan_adapter_index(&[], Some(DrmNodeId::new(226, 0))),
            None
        );
    }
}
