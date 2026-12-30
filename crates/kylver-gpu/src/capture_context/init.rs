// SPDX-License-Identifier: MIT

use std::ffi::CStr;

use ash::vk;
use tracing::debug;

use crate::device::extensions::collect_supported_interop_extension_names;
use crate::device::{CompositorQueuePriority, DrmNodeId, VulkanHostContext};
use crate::error::GpuError;

const VK_KHR_GLOBAL_PRIORITY_NAME: &CStr = c"VK_KHR_global_priority";
const VK_EXT_GLOBAL_PRIORITY_NAME: &CStr = c"VK_EXT_global_priority";

pub(super) struct InstanceGuard(pub(super) Option<ash::Instance>);

impl InstanceGuard {
    pub(super) fn disarm(&mut self) -> ash::Instance {
        self.0.take().expect("InstanceGuard disarmed once")
    }
}

impl Drop for InstanceGuard {
    #[expect(
        unsafe_code,
        reason = "destroying a VkInstance on capture context init unwind requires unsafe ash call"
    )]
    fn drop(&mut self) {
        if let Some(instance) = self.0.take() {
            // SAFETY: No child `VkDevice` exists when `InstanceGuard` drops.
            unsafe { instance.destroy_instance(None) };
        }
    }
}

pub(super) struct DeviceGuard(pub(super) Option<ash::Device>);

impl DeviceGuard {
    pub(super) fn disarm(&mut self) -> ash::Device {
        self.0.take().expect("DeviceGuard disarmed once")
    }
}

impl Drop for DeviceGuard {
    #[expect(
        unsafe_code,
        reason = "destroying a VkDevice on capture context init unwind requires unsafe ash call"
    )]
    fn drop(&mut self) {
        if let Some(device) = self.0.take() {
            // SAFETY: All child handles created on this device are already destroyed before unwind.
            unsafe { device.destroy_device(None) };
        }
    }
}

struct SelectedPhysicalDevice {
    physical_device: vk::PhysicalDevice,
    api_version: u32,
    adapter_name: String,
    is_software_rasterizer: bool,
    drm_node: Option<DrmNodeId>,
}

pub(super) struct InitCaptureHandles {
    pub(super) entry: ash::Entry,
    pub(super) instance: ash::Instance,
    pub(super) device: ash::Device,
    pub(super) queue_family_index: u32,
    pub(super) queue: vk::Queue,
    pub(super) adapter_name: String,
    pub(super) is_software_rasterizer: bool,
    pub(super) drm_node: Option<DrmNodeId>,
    pub(super) dedicated_compute_queue: bool,
    pub(super) effective_queue_priority: CompositorQueuePriority,
    pub(super) supports_dmabuf: bool,
    pub(super) supports_drm_modifier: bool,
    pub(super) supports_queue_family_foreign: bool,
    pub(super) supports_sync_fd_semaphore: bool,
    pub(super) supports_sync_fd_fence: bool,
    pub(super) supports_storage_extended_formats: bool,
    pub(super) supports_storage_write_without_format: bool,
    pub(super) memory_properties: vk::PhysicalDeviceMemoryProperties,
    pub(super) command_pool: vk::CommandPool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct HostMatchHint {
    pub(super) drm_node: Option<DrmNodeId>,
    pub(super) allow_software_fallback: bool,
}

#[expect(
    unsafe_code,
    reason = "querying VK_EXT_physical_device_drm on VulkanHostContext's physical device requires unsafe ash call"
)]
pub(super) fn derive_host_match_hint(host: &VulkanHostContext) -> HostMatchHint {
    let drm_node = host.interop().and_then(|interop| {
        if !device_has_extension(
            interop.instance(),
            interop.physical_device(),
            ash::ext::physical_device_drm::NAME,
        ) {
            return None;
        }
        let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
        // SAFETY: `interop.instance()` and `interop.physical_device()` are live >= 1.1 handles
        // and `VK_EXT_physical_device_drm` was verified present.
        unsafe {
            interop
                .instance()
                .get_physical_device_properties2(interop.physical_device(), &mut props2);
        }
        if drm_props.has_render != 0 {
            Some(DrmNodeId::new(
                drm_props.render_major,
                drm_props.render_minor,
            ))
        } else if drm_props.has_primary != 0 {
            Some(DrmNodeId::new(
                drm_props.primary_major,
                drm_props.primary_minor,
            ))
        } else {
            None
        }
    });
    HostMatchHint {
        drm_node: drm_node.or_else(|| host.preferred_drm_node()),
        allow_software_fallback: host.capabilities().is_software_rasterizer,
    }
}

#[expect(
    unsafe_code,
    reason = "initializing a dedicated ash VkInstance and low-priority compute VkDevice requires unsafe ash calls"
)]
pub(super) fn init_capture_handles(hint: HostMatchHint) -> Result<InitCaptureHandles, GpuError> {
    // SAFETY: Loads the system Vulkan loader library (`libvulkan.so.1`).
    let entry = unsafe { ash::Entry::load() }
        .map_err(|err| GpuError::DeviceInit(format!("failed to load Vulkan loader: {err}")))?;
    let mut instance_guard = InstanceGuard(Some(create_capture_instance(&entry)?));
    let inst = instance_guard.0.as_ref().expect("live instance");

    let selected = select_physical_device(inst, hint)?;
    let (queue_family_index, dedicated_compute_queue) =
        pick_compute_queue_family(inst, selected.physical_device)?;
    let (device_exts, supports_global_priority) =
        collect_capture_device_extensions(inst, selected.physical_device, selected.api_version);

    // SAFETY: `inst` and `selected.physical_device` are valid handles.
    let features = unsafe { inst.get_physical_device_features(selected.physical_device) };
    let supports_storage_extended_formats = features.shader_storage_image_extended_formats != 0;
    let supports_storage_write_without_format =
        features.shader_storage_image_write_without_format != 0;

    let (device, effective_queue_priority) = create_capture_device(
        inst,
        selected.physical_device,
        queue_family_index,
        &device_exts,
        supports_global_priority,
        vk::PhysicalDeviceFeatures::default()
            .shader_storage_image_extended_formats(supports_storage_extended_formats)
            .shader_storage_image_write_without_format(supports_storage_write_without_format),
    )?;
    let mut device_guard = DeviceGuard(Some(device));
    let dev = device_guard.0.as_ref().expect("live device");

    // SAFETY: `queue_family_index` and queue index 0 were requested in `device_info`.
    let queue = unsafe { dev.get_device_queue(queue_family_index, 0) };
    // SAFETY: `inst` and `selected.physical_device` are valid handles.
    let memory_properties =
        unsafe { inst.get_physical_device_memory_properties(selected.physical_device) };
    let (supports_sync_fd_semaphore, supports_sync_fd_fence) =
        probe_sync_fd(inst, selected.physical_device, selected.api_version);
    let command_pool = create_command_pool(dev, queue_family_index)?;

    let supports_dmabuf = device_exts.contains(&ash::khr::external_memory_fd::NAME)
        && device_exts.contains(&ash::ext::external_memory_dma_buf::NAME)
        && !selected.is_software_rasterizer;

    Ok(InitCaptureHandles {
        entry,
        instance: instance_guard.disarm(),
        device: device_guard.disarm(),
        queue_family_index,
        queue,
        adapter_name: selected.adapter_name,
        is_software_rasterizer: selected.is_software_rasterizer,
        drm_node: selected.drm_node,
        dedicated_compute_queue,
        effective_queue_priority,
        supports_dmabuf,
        supports_drm_modifier: device_exts.contains(&ash::ext::image_drm_format_modifier::NAME),
        supports_queue_family_foreign: device_exts.contains(&ash::ext::queue_family_foreign::NAME),
        supports_sync_fd_semaphore,
        supports_sync_fd_fence,
        supports_storage_extended_formats,
        supports_storage_write_without_format,
        memory_properties,
        command_pool,
    })
}

#[expect(
    unsafe_code,
    reason = "creating a dedicated VkInstance requires unsafe ash call"
)]
fn create_capture_instance(entry: &ash::Entry) -> Result<ash::Instance, GpuError> {
    let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
    let instance_info = vk::InstanceCreateInfo::default().application_info(&app_info);
    // SAFETY: `app_info` outlives `instance_info`; loader is valid.
    unsafe { entry.create_instance(&instance_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("capture vkCreateInstance failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating a compute VkDevice with optional global priority requires unsafe ash calls"
)]
fn create_capture_device(
    inst: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    queue_family_index: u32,
    device_exts: &[&'static CStr],
    supports_global_priority: bool,
    enabled_features: vk::PhysicalDeviceFeatures,
) -> Result<(ash::Device, CompositorQueuePriority), GpuError> {
    let ext_ptrs: Vec<*const std::ffi::c_char> = device_exts.iter().map(|n| n.as_ptr()).collect();
    let priorities = [1.0_f32];

    if supports_global_priority {
        let mut global_prio = vk::DeviceQueueGlobalPriorityCreateInfoKHR::default()
            .global_priority(vk::QueueGlobalPriorityKHR::LOW);
        let queue_info = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_index)
            .queue_priorities(&priorities)
            .push_next(&mut global_prio);
        let device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(std::slice::from_ref(&queue_info))
            .enabled_extension_names(&ext_ptrs)
            .enabled_features(&enabled_features);
        // SAFETY: `physical_device` belongs to `inst`, every extension was verified present, and
        // `global_prio` lives on the stack across the call.
        match unsafe { inst.create_device(physical_device, &device_info, None) } {
            Ok(dev) => return Ok((dev, CompositorQueuePriority::Low)),
            Err(
                vk::Result::ERROR_NOT_PERMITTED_KHR
                | vk::Result::ERROR_INITIALIZATION_FAILED
                | vk::Result::ERROR_FEATURE_NOT_PRESENT,
            ) => {
                debug!(
                    "LOW_KHR global queue priority rejected; falling back to default queue priority"
                );
            }
            Err(err) => {
                return Err(GpuError::DeviceInit(format!(
                    "capture vkCreateDevice (LOW_KHR) failed: {err}"
                )));
            }
        }
    }

    let queue_info = vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue_family_index)
        .queue_priorities(&priorities);
    let device_info = vk::DeviceCreateInfo::default()
        .queue_create_infos(std::slice::from_ref(&queue_info))
        .enabled_extension_names(&ext_ptrs)
        .enabled_features(&enabled_features);
    // SAFETY: `physical_device` belongs to `inst` and every extension was verified present.
    let dev = unsafe { inst.create_device(physical_device, &device_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("capture vkCreateDevice failed: {err}")))?;
    Ok((dev, CompositorQueuePriority::Medium))
}

#[expect(
    unsafe_code,
    reason = "creating a command pool requires unsafe ash call"
)]
fn create_command_pool(
    dev: &ash::Device,
    queue_family_index: u32,
) -> Result<vk::CommandPool, GpuError> {
    let pool_info = vk::CommandPoolCreateInfo::default()
        .queue_family_index(queue_family_index)
        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
    // SAFETY: `dev` and `queue_family_index` are valid.
    unsafe { dev.create_command_pool(&pool_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("capture vkCreateCommandPool failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "enumerating physical devices and DRM properties requires unsafe ash calls"
)]
fn select_physical_device(
    instance: &ash::Instance,
    hint: HostMatchHint,
) -> Result<SelectedPhysicalDevice, GpuError> {
    // SAFETY: `instance` is a valid live `VkInstance`.
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(|err| GpuError::DeviceInit(format!("vkEnumeratePhysicalDevices failed: {err}")))?;
    let mut software_candidate = None;

    for physical_device in devices {
        // SAFETY: `physical_device` belongs to `instance`.
        let props = unsafe { instance.get_physical_device_properties(physical_device) };
        if props.api_version < vk::API_VERSION_1_1 {
            continue;
        }
        // SAFETY: Vulkan guarantees null-terminated device name strings.
        let adapter_name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let is_software = props.device_type == vk::PhysicalDeviceType::CPU;
        let drm_node = query_physical_device_drm_node(instance, physical_device);

        if let Some(target) = hint.drm_node {
            if drm_node_matches(instance, physical_device, target) {
                return Ok(SelectedPhysicalDevice {
                    physical_device,
                    api_version: props.api_version,
                    adapter_name,
                    is_software_rasterizer: is_software,
                    drm_node,
                });
            }
        } else if hint.allow_software_fallback && is_software {
            return Ok(SelectedPhysicalDevice {
                physical_device,
                api_version: props.api_version,
                adapter_name,
                is_software_rasterizer: true,
                drm_node,
            });
        }
        if is_software && software_candidate.is_none() {
            software_candidate = Some(SelectedPhysicalDevice {
                physical_device,
                api_version: props.api_version,
                adapter_name,
                is_software_rasterizer: true,
                drm_node,
            });
        }
    }

    if hint.allow_software_fallback
        && let Some(candidate) = software_candidate
    {
        return Ok(candidate);
    }

    Err(GpuError::DeviceInit(format!(
        "no Vulkan physical device matched capture host node {:?}",
        hint.drm_node
    )))
}

#[expect(
    unsafe_code,
    reason = "querying VK_EXT_physical_device_drm requires unsafe ash calls"
)]
fn query_physical_device_drm_node(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Option<DrmNodeId> {
    if !device_has_extension(
        instance,
        physical_device,
        ash::ext::physical_device_drm::NAME,
    ) {
        return None;
    }
    let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
    // SAFETY: Caller verified API >= 1.1 and `VK_EXT_physical_device_drm` presence.
    unsafe { instance.get_physical_device_properties2(physical_device, &mut props2) };
    if drm_props.has_render != 0 {
        Some(DrmNodeId::new(
            drm_props.render_major,
            drm_props.render_minor,
        ))
    } else if drm_props.has_primary != 0 {
        Some(DrmNodeId::new(
            drm_props.primary_major,
            drm_props.primary_minor,
        ))
    } else {
        None
    }
}

#[expect(
    unsafe_code,
    reason = "matching VK_EXT_physical_device_drm requires unsafe ash calls"
)]
fn drm_node_matches(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    target: DrmNodeId,
) -> bool {
    if !device_has_extension(
        instance,
        physical_device,
        ash::ext::physical_device_drm::NAME,
    ) {
        return false;
    }
    let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
    // SAFETY: Caller verified API >= 1.1 and `VK_EXT_physical_device_drm` presence.
    unsafe { instance.get_physical_device_properties2(physical_device, &mut props2) };
    target.matches_vulkan_properties(&drm_props)
}

#[must_use]
pub(super) fn choose_compute_queue_family(
    families: &[vk::QueueFamilyProperties],
) -> Option<(u32, bool)> {
    let dedicated = families.iter().position(|fam| {
        fam.queue_count > 0
            && fam.queue_flags.contains(vk::QueueFlags::COMPUTE)
            && !fam.queue_flags.contains(vk::QueueFlags::GRAPHICS)
    });
    if let Some(idx) = dedicated {
        return Some((u32::try_from(idx).unwrap_or(0), true));
    }
    families
        .iter()
        .position(|fam| fam.queue_count > 0 && fam.queue_flags.contains(vk::QueueFlags::COMPUTE))
        .map(|idx| (u32::try_from(idx).unwrap_or(0), false))
}

#[expect(
    unsafe_code,
    reason = "enumerating Vulkan queue family properties requires unsafe ash call"
)]
fn pick_compute_queue_family(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Result<(u32, bool), GpuError> {
    // SAFETY: `instance` and `physical_device` are valid handles.
    let families = unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
    choose_compute_queue_family(&families).ok_or_else(|| {
        GpuError::DeviceInit(
            "Vulkan physical device exposes no COMPUTE-capable queue family".to_owned(),
        )
    })
}

#[expect(
    unsafe_code,
    reason = "enumerating Vulkan device extensions requires unsafe ash call"
)]
fn device_has_extension(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    name: &'static CStr,
) -> bool {
    // SAFETY: `instance` and `physical_device` are valid handles.
    unsafe { instance.enumerate_device_extension_properties(physical_device) }
        .ok()
        .is_some_and(|exts| {
            exts.iter().any(|ext| {
                // SAFETY: Vulkan guarantees null-terminated C strings in `extension_name`.
                unsafe { CStr::from_ptr(ext.extension_name.as_ptr()) == name }
            })
        })
}

fn collect_capture_device_extensions(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    api_version: u32,
) -> (Vec<&'static CStr>, bool) {
    let mut exts = collect_supported_interop_extension_names(api_version, |name| {
        device_has_extension(instance, physical_device, name)
    });
    if device_has_extension(
        instance,
        physical_device,
        ash::ext::physical_device_drm::NAME,
    ) && !exts.contains(&ash::ext::physical_device_drm::NAME)
    {
        exts.push(ash::ext::physical_device_drm::NAME);
    }
    let has_khr_prio = device_has_extension(instance, physical_device, VK_KHR_GLOBAL_PRIORITY_NAME);
    let has_ext_prio = device_has_extension(instance, physical_device, VK_EXT_GLOBAL_PRIORITY_NAME);
    if has_khr_prio {
        exts.push(VK_KHR_GLOBAL_PRIORITY_NAME);
    } else if has_ext_prio {
        exts.push(VK_EXT_GLOBAL_PRIORITY_NAME);
    }
    (exts, has_khr_prio || has_ext_prio)
}

#[expect(
    unsafe_code,
    reason = "querying SYNC_FD external semaphore/fence properties requires unsafe ash calls"
)]
fn probe_sync_fd(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    api_version: u32,
) -> (bool, bool) {
    if api_version < vk::API_VERSION_1_1 {
        return (false, false);
    }
    let sem_info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    let mut sem_props = vk::ExternalSemaphoreProperties::default();
    // SAFETY: API version >= 1.1 and `instance` / `physical_device` are valid.
    unsafe {
        instance.get_physical_device_external_semaphore_properties(
            physical_device,
            &sem_info,
            &mut sem_props,
        );
    }
    let sem_ok = sem_props.external_semaphore_features.contains(
        vk::ExternalSemaphoreFeatureFlags::IMPORTABLE
            | vk::ExternalSemaphoreFeatureFlags::EXPORTABLE,
    );
    let fence_info = vk::PhysicalDeviceExternalFenceInfo::default()
        .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
    let mut fence_props = vk::ExternalFenceProperties::default();
    // SAFETY: API version >= 1.1 and `instance` / `physical_device` are valid.
    unsafe {
        instance.get_physical_device_external_fence_properties(
            physical_device,
            &fence_info,
            &mut fence_props,
        );
    }
    let fence_ok = fence_props
        .external_fence_features
        .contains(vk::ExternalFenceFeatureFlags::EXPORTABLE);
    (sem_ok, fence_ok)
}
