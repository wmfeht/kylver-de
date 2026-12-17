// SPDX-License-Identifier: MIT

//! Open the selected HAL adapter and hand its device to wgpu and Rune.
use std::ffi::CStr;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::AtomicBool;
use std::task::{Context, Poll, Waker};

use super::adapter::{drm_support, pick_vulkan_adapter_for_drm_node};
use super::extensions::collect_supported_interop_extensions;
use super::modifiers::query_drm_format_modifiers;
use super::{DrmNodeId, GpuError, VulkanHostCapabilities, VulkanHostContext, VulkanInteropHandles};
use rune::render::Gpu;
use tracing::debug;
/// Maximum `max_non_sampler_bindings` requested on the Vulkan device (matches Rune's baseline).
const MAX_VIEWS: u32 = 16_384;

impl VulkanHostContext {
    #[expect(
        unsafe_code,
        reason = "wgpu-hal Vulkan interop requires unsafe open_with_callback, create_device_from_hal, and ash memory property queries"
    )]
    pub(super) fn try_init_vulkan_interop(
        target_node: Option<DrmNodeId>,
    ) -> Result<Self, GpuError> {
        // Reuse Rune's process-wide cached `wgpu::Instance` (serialized by Rune's own loader lock)
        // so concurrent callers never race `vkCreateInstance` inside `libvulkan.so`.
        let instance = Gpu::instance();

        let mut adapters = block_on_ready(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = pick_vulkan_adapter_for_drm_node(&mut adapters, target_node)
            .ok_or_else(|| GpuError::DeviceInit("no Vulkan adapter enumerated".to_owned()))?;

        let adapter_info = adapter.get_info();
        let device_desc = device_descriptor(&adapter);
        // SAFETY: `adapter` is alive for the duration of this guard and belongs to `instance`.
        // We never destroy the underlying `wgpu_hal::vulkan::Adapter`.
        let hal_adapter_guard =
            unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
                GpuError::DeviceInit("adapter is not backed by wgpu-hal Vulkan".to_owned())
            })?;
        let hal_adapter: &wgpu_hal::vulkan::Adapter = &hal_adapter_guard;
        let (has_vk_1_1_props2, supports_drm_node_match) = drm_support(hal_adapter);

        let extra_extensions = device_extensions(hal_adapter, &adapter_info);

        let callback_exts = extra_extensions.clone();
        // SAFETY:
        // - `required_features` is masked against `adapter.features()` and `required_limits` is
        //   clamped to `adapter.limits()`.
        // - Every extension appended in the callback was checked with
        //   `hal_adapter.supports_extension(...)` (including dependency extensions), and the
        //   callback never removes any extension or feature requested by `wgpu-hal`.
        let open_device = unsafe {
            hal_adapter.open_with_callback(
                device_desc.required_features,
                &device_desc.required_limits,
                &device_desc.memory_hints,
                Some(Box::new(move |args| {
                    append_extensions(args.extensions, &callback_exts);
                })),
            )
        }
        .map_err(|err| GpuError::DeviceInit(format!("open_with_callback failed: {err}")))?;

        let ash_instance = open_device.device.shared_instance().raw_instance().clone();
        let ash_device = open_device.device.raw_device().clone();
        let physical_device = open_device.device.raw_physical_device();
        let queue_family_index = open_device.device.queue_family_index();
        let raw_queue = open_device.device.raw_queue();
        let enabled_extensions = open_device.device.enabled_device_extensions().to_vec();

        // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles owned by the live
        // `wgpu::Instance` / `wgpu_hal::vulkan::Device`.
        let memory_properties =
            unsafe { ash_instance.get_physical_device_memory_properties(physical_device) };

        drop(hal_adapter_guard);

        // SAFETY: `open_device` was opened directly from `adapter`'s internal Vulkan HAL adapter
        // with the exact `required_features`, `required_limits`, and `memory_hints` passed in
        // `device_desc`.
        let (device, queue) = unsafe {
            adapter.create_device_from_hal::<wgpu_hal::api::Vulkan>(open_device, &device_desc)
        }
        .map_err(|err| GpuError::DeviceInit(format!("create_device_from_hal failed: {err}")))?;

        let gpu = Gpu::try_from_wgpu(instance, adapter, device, queue).map_err(|err| {
            GpuError::DeviceInit(format!("Rune Gpu::try_from_wgpu failed: {err}"))
        })?;

        let interop = VulkanInteropHandles {
            instance: ash_instance,
            device: ash_device,
            physical_device,
            queue_family_index,
            raw_queue,
            memory_properties,
            enabled_extensions,
        };

        let capabilities = host_capabilities(adapter_info, &interop, supports_drm_node_match);
        let drm_format_modifiers =
            query_drm_format_modifiers(&interop, &capabilities, has_vk_1_1_props2);
        Ok(Self {
            interop: Some(interop),
            gpu,
            capabilities,
            drm_format_modifiers,
            preferred_drm_node: target_node,
            forced_lost: AtomicBool::new(false),
        })
    }
}
fn device_extensions(
    adapter: &wgpu_hal::vulkan::Adapter,
    info: &wgpu::AdapterInfo,
) -> Vec<&'static CStr> {
    let extensions = collect_supported_interop_extensions(adapter);
    debug!(
        adapter = %info.name,
        extensions = ?extensions,
        "opening Vulkan device via wgpu-hal open_with_callback"
    );
    extensions
}

fn append_extensions(enabled: &mut Vec<&'static CStr>, extensions: &[&'static CStr]) {
    for ext in extensions {
        if !enabled.contains(ext) {
            enabled.push(ext);
        }
    }
}

fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    let adapter_features = adapter.features();
    let wanted_features = wgpu::Features::DUAL_SOURCE_BLENDING
        | wgpu::Features::TIMESTAMP_QUERY
        | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
    let required_features = adapter_features & wanted_features;
    let required_limits = rune_compatible_limits(&adapter.limits());
    let memory_hints = wgpu::MemoryHints::MemoryUsage;

    wgpu::DeviceDescriptor {
        label: Some("kylver-gpu-vulkan-host"),
        required_features,
        required_limits,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        memory_hints,
        trace: wgpu::Trace::Off,
    }
}

fn host_capabilities(
    adapter_info: wgpu::AdapterInfo,
    interop: &VulkanInteropHandles,
    supports_drm_node_match: bool,
) -> VulkanHostCapabilities {
    let has_ext = |name: &CStr| interop.has_extension(name);
    let is_software_rasterizer = adapter_info.device_type == wgpu::DeviceType::Cpu;
    let has_dmabuf_exts = has_ext(ash::khr::external_memory_fd::NAME)
        && has_ext(ash::ext::external_memory_dma_buf::NAME);
    let supports_drm_format_modifier = has_ext(ash::ext::image_drm_format_modifier::NAME);
    let supports_queue_family_foreign = has_ext(ash::ext::queue_family_foreign::NAME);
    let supports_explicit_sync = has_ext(ash::khr::external_semaphore_fd::NAME)
        && has_ext(ash::khr::external_fence_fd::NAME);

    VulkanHostCapabilities {
        adapter_name: adapter_info.name,
        backend: adapter_info.backend,
        is_software_rasterizer,
        // Software Vulkan drivers (e.g. llvmpipe) do not back images with DRM/GEM DMA-BUFs
        // importable by a GLES display backend; route them through the Offscreen pixel path.
        supports_dmabuf_export: has_dmabuf_exts && !is_software_rasterizer,
        supports_drm_format_modifier,
        supports_queue_family_foreign,
        supports_explicit_sync,
        supports_drm_node_match,
    }
}

fn needs_downlevel_limits(adapter_limits: &wgpu::Limits, defaults: &wgpu::Limits) -> bool {
    adapter_limits.max_inter_stage_shader_variables < defaults.max_inter_stage_shader_variables
        || adapter_limits.max_color_attachments < defaults.max_color_attachments
        || adapter_limits.max_compute_workgroup_storage_size
            < defaults.max_compute_workgroup_storage_size
        || adapter_limits.max_uniform_buffer_binding_size < defaults.max_uniform_buffer_binding_size
}

/// Computes `wgpu::Limits` compatible with `rune::render::Gpu::try_from_wgpu` and clamped to
/// `adapter_limits`.
fn rune_compatible_limits(adapter_limits: &wgpu::Limits) -> wgpu::Limits {
    let defaults = wgpu::Limits::default();
    let base = if needs_downlevel_limits(adapter_limits, &defaults) {
        wgpu::Limits::downlevel_defaults()
    } else {
        defaults
    };
    wgpu::Limits {
        max_non_sampler_bindings: MAX_VIEWS.min(adapter_limits.max_non_sampler_bindings),
        max_buffer_size: adapter_limits.max_buffer_size,
        max_storage_buffer_binding_size: adapter_limits.max_storage_buffer_binding_size,
        ..base
            .using_resolution(adapter_limits.clone())
            .using_alignment(adapter_limits.clone())
            .or_worse_values_from(adapter_limits)
    }
}

/// Synchronously drives a local `wgpu` initialization future (which completes immediately on
/// `wgpu-core`) to completion without pulling in an async runtime.
fn block_on_ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}
