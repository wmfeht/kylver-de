// SPDX-License-Identifier: MIT

use std::ffi::CStr;

use ash::vk;
use tracing::debug;

use crate::device::DrmNodeId;
use crate::device::extensions::collect_supported_interop_extension_names;
use crate::error::GpuError;

pub(super) struct InstanceGuard(pub(super) Option<ash::Instance>);

impl InstanceGuard {
    pub(super) fn disarm(&mut self) -> ash::Instance {
        self.0.take().expect("InstanceGuard disarmed once")
    }
}

impl Drop for InstanceGuard {
    #[expect(
        unsafe_code,
        reason = "destroying a VkInstance on transfer context init error unwind requires unsafe ash call"
    )]
    fn drop(&mut self) {
        if let Some(instance) = self.0.take() {
            // SAFETY: No live child `VkDevice` exists when `InstanceGuard` drops.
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
        reason = "destroying a VkDevice on transfer context init error unwind requires unsafe ash call"
    )]
    fn drop(&mut self) {
        if let Some(device) = self.0.take() {
            // SAFETY: All child handles created on this device are already destroyed before unwind.
            unsafe { device.destroy_device(None) };
        }
    }
}

pub(super) struct SelectedPhysicalDevice {
    pub(super) physical_device: vk::PhysicalDevice,
    pub(super) api_version: u32,
}

pub(super) struct InitTransferHandles {
    pub(super) entry: ash::Entry,
    pub(super) instance: ash::Instance,
    pub(super) physical_device: vk::PhysicalDevice,
    pub(super) device: ash::Device,
    pub(super) queue_family_index: u32,
    pub(super) queue: vk::Queue,
    pub(super) supports_graphics: bool,
    pub(super) supports_drm_modifier: bool,
    pub(super) supports_queue_family_foreign: bool,
    pub(super) supports_sync_fd_semaphore: bool,
    pub(super) supports_sync_fd_fence: bool,
    pub(super) supports_disjoint_multiplane: bool,
    pub(super) memory_properties: vk::PhysicalDeviceMemoryProperties,
    pub(super) command_pool: vk::CommandPool,
    pub(super) command_buffer: vk::CommandBuffer,
}

#[expect(
    unsafe_code,
    reason = "initializing a dedicated ash VkInstance and VkDevice for cross-GPU transfers requires unsafe ash calls"
)]
pub(super) fn init_transfer_handles(
    target_node: DrmNodeId,
) -> Result<InitTransferHandles, GpuError> {
    // SAFETY: Loads the system Vulkan loader library (`libvulkan.so.1`).
    let entry = unsafe { ash::Entry::load() }
        .map_err(|err| GpuError::DeviceInit(format!("failed to load Vulkan loader: {err}")))?;
    let mut instance_guard = InstanceGuard(Some(create_transfer_instance(&entry)?));
    let inst = instance_guard.0.as_ref().expect("live instance");

    let selected = select_exact_drm_physical_device(inst, target_node)?;
    let (queue_family_index, supports_graphics) =
        pick_transfer_queue_family(inst, selected.physical_device)?;
    let device_exts =
        collect_transfer_device_extensions(inst, selected.physical_device, selected.api_version)?;
    let mut device_guard = DeviceGuard(Some(create_transfer_device(
        inst,
        selected.physical_device,
        queue_family_index,
        &device_exts,
    )?));
    let dev = device_guard.0.as_ref().expect("live device");

    // SAFETY: `queue_family_index` and queue index 0 were requested in `device_info`.
    let queue = unsafe { dev.get_device_queue(queue_family_index, 0) };
    // SAFETY: `inst` and `selected.physical_device` are valid handles.
    let memory_properties =
        unsafe { inst.get_physical_device_memory_properties(selected.physical_device) };
    let (supports_sync_fd_semaphore, supports_sync_fd_fence) =
        probe_transfer_sync_fd(inst, selected.physical_device, selected.api_version);
    let (command_pool, command_buffer) = create_command_pool_and_buffer(dev, queue_family_index)?;

    Ok(InitTransferHandles {
        entry,
        instance: instance_guard.disarm(),
        physical_device: selected.physical_device,
        device: device_guard.disarm(),
        queue_family_index,
        queue,
        supports_graphics,
        supports_drm_modifier: device_exts.contains(&ash::ext::image_drm_format_modifier::NAME),
        supports_queue_family_foreign: device_exts.contains(&ash::ext::queue_family_foreign::NAME),
        supports_sync_fd_semaphore,
        supports_sync_fd_fence,
        supports_disjoint_multiplane: selected.api_version >= vk::API_VERSION_1_1,
        memory_properties,
        command_pool,
        command_buffer,
    })
}

#[expect(
    unsafe_code,
    reason = "creating a dedicated VkInstance requires unsafe ash call"
)]
fn create_transfer_instance(entry: &ash::Entry) -> Result<ash::Instance, GpuError> {
    let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
    let instance_info = vk::InstanceCreateInfo::default().application_info(&app_info);
    // SAFETY: `app_info` outlives `instance_info`; loader is valid.
    unsafe { entry.create_instance(&instance_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("transfer vkCreateInstance failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating a Vulkan logical device requires unsafe ash call"
)]
fn create_transfer_device(
    inst: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    queue_family_index: u32,
    device_exts: &[&'static CStr],
) -> Result<ash::Device, GpuError> {
    let ext_ptrs: Vec<*const std::ffi::c_char> = device_exts.iter().map(|n| n.as_ptr()).collect();
    let priorities = [1.0_f32];
    let queue_info = vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue_family_index)
        .queue_priorities(&priorities);
    let device_info = vk::DeviceCreateInfo::default()
        .queue_create_infos(std::slice::from_ref(&queue_info))
        .enabled_extension_names(&ext_ptrs);
    // SAFETY: `physical_device` belongs to `inst` and every extension was verified present.
    unsafe { inst.create_device(physical_device, &device_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("transfer vkCreateDevice failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating a command pool and primary command buffer requires unsafe ash calls"
)]
fn create_command_pool_and_buffer(
    dev: &ash::Device,
    queue_family_index: u32,
) -> Result<(vk::CommandPool, vk::CommandBuffer), GpuError> {
    let pool_info = vk::CommandPoolCreateInfo::default()
        .queue_family_index(queue_family_index)
        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
    // SAFETY: `dev` and `queue_family_index` are valid.
    let command_pool = unsafe { dev.create_command_pool(&pool_info, None) }.map_err(|err| {
        GpuError::DeviceInit(format!("transfer vkCreateCommandPool failed: {err}"))
    })?;
    let alloc_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    // SAFETY: `command_pool` was just created on `dev`.
    let buffers = unsafe { dev.allocate_command_buffers(&alloc_info) }.map_err(|err| {
        // SAFETY: Destroy pool before unwind.
        unsafe { dev.destroy_command_pool(command_pool, None) };
        GpuError::DeviceInit(format!("transfer vkAllocateCommandBuffers failed: {err}"))
    })?;
    Ok((command_pool, buffers[0]))
}

#[expect(
    unsafe_code,
    reason = "enumerating physical devices and querying VK_EXT_physical_device_drm requires unsafe ash calls"
)]
fn select_exact_drm_physical_device(
    instance: &ash::Instance,
    target_node: DrmNodeId,
) -> Result<SelectedPhysicalDevice, GpuError> {
    // SAFETY: `instance` is a valid live `VkInstance`.
    let devices = unsafe { instance.enumerate_physical_devices() }
        .map_err(|err| GpuError::DeviceInit(format!("vkEnumeratePhysicalDevices failed: {err}")))?;
    for physical_device in devices {
        if let Some(selected) = check_physical_device_match(instance, physical_device, target_node)
        {
            return Ok(selected);
        }
    }
    Err(GpuError::DeviceInit(format!(
        "no Vulkan physical device matched exact DRM node ({}, {})",
        target_node.major, target_node.minor
    )))
}

#[expect(
    unsafe_code,
    reason = "querying physical device DRM properties requires unsafe ash calls"
)]
fn check_physical_device_match(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    target_node: DrmNodeId,
) -> Option<SelectedPhysicalDevice> {
    // SAFETY: `physical_device` belongs to `instance`.
    let props = unsafe { instance.get_physical_device_properties(physical_device) };
    if props.api_version < vk::API_VERSION_1_1 {
        return None;
    }
    if !device_has_extension(
        instance,
        physical_device,
        ash::ext::physical_device_drm::NAME,
    ) {
        return None;
    }
    let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
    // SAFETY: API version >= 1.1 and `VK_EXT_physical_device_drm` is verified present.
    unsafe { instance.get_physical_device_properties2(physical_device, &mut props2) };
    if !target_node.matches_vulkan_properties(&drm_props) {
        return None;
    }
    debug!(
        major = target_node.major,
        minor = target_node.minor,
        "matched exact physical device for VulkanTransferContext"
    );
    Some(SelectedPhysicalDevice {
        physical_device,
        api_version: props.api_version,
    })
}

#[expect(
    unsafe_code,
    reason = "enumerating Vulkan queue family properties requires unsafe ash call"
)]
fn pick_transfer_queue_family(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Result<(u32, bool), GpuError> {
    // SAFETY: `instance` and `physical_device` are valid handles.
    let families = unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
    let graphics_idx = families.iter().position(|fam| {
        fam.queue_count > 0
            && fam
                .queue_flags
                .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::TRANSFER)
    });
    if let Some(idx) = graphics_idx {
        return Ok((u32::try_from(idx).unwrap_or(0), true));
    }
    let transfer_idx = families
        .iter()
        .position(|fam| fam.queue_count > 0 && fam.queue_flags.contains(vk::QueueFlags::TRANSFER));
    if let Some(idx) = transfer_idx {
        return Ok((u32::try_from(idx).unwrap_or(0), false));
    }
    Err(GpuError::DeviceInit(
        "Vulkan physical device exposes no TRANSFER-capable queue family".to_owned(),
    ))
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

fn collect_transfer_device_extensions(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    api_version: u32,
) -> Result<Vec<&'static CStr>, GpuError> {
    let mut exts = collect_supported_interop_extension_names(api_version, |name| {
        device_has_extension(instance, physical_device, name)
    });
    let has_mem = exts.contains(&ash::khr::external_memory_fd::NAME)
        && exts.contains(&ash::ext::external_memory_dma_buf::NAME);
    if !has_mem {
        return Err(GpuError::DeviceInit(
            "transfer GPU lacks VK_KHR_external_memory_fd / VK_EXT_external_memory_dma_buf"
                .to_owned(),
        ));
    }
    let has_sync = exts.contains(&ash::khr::external_semaphore_fd::NAME)
        && exts.contains(&ash::khr::external_fence_fd::NAME);
    if !has_sync {
        return Err(GpuError::DeviceInit(
            "transfer GPU lacks VK_KHR_external_semaphore_fd / VK_KHR_external_fence_fd".to_owned(),
        ));
    }
    if !exts.contains(&ash::ext::physical_device_drm::NAME) {
        exts.push(ash::ext::physical_device_drm::NAME);
    }
    Ok(exts)
}

#[expect(
    unsafe_code,
    reason = "querying SYNC_FD external semaphore/fence properties requires unsafe ash calls"
)]
fn probe_transfer_sync_fd(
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
