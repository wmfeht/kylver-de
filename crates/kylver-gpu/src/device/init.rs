// SPDX-License-Identifier: MIT

use std::ffi::CStr;
use std::future::Future;
use std::pin::pin;
use std::sync::Once;
use std::sync::atomic::AtomicBool;
use std::task::{Context, Poll, Waker};

use ash::vk::{self, Handle};
use rune::render::Gpu;
use tracing::debug;

use super::adapter::{VulkanAdapterPolicy, pick_vulkan_adapter_for_drm_node};
use super::modifiers::query_drm_format_modifiers;
use super::{DrmNodeId, GpuError, VulkanHostCapabilities, VulkanHostContext, VulkanInteropHandles};
use crate::wgpu;

const MAX_VIEWS: u32 = 16_384;

pub(super) fn ensure_wgsl_compiler_registered() {
    static WGSL_INIT: Once = Once::new();
    WGSL_INIT.call_once(wgpu::register_wgsl_compiler);
}

impl VulkanHostContext {
    pub(super) fn try_init_vulkan_interop(
        target_node: Option<DrmNodeId>,
    ) -> Result<Self, GpuError> {
        ensure_wgsl_compiler_registered();

        // Reuse Rune's process-wide cached `Instance` (serialized by Rune's own loader lock)
        // so concurrent callers never race `vkCreateInstance` inside `libvulkan.so`.
        let instance = Gpu::instance();

        let mut adapters = block_on_ready(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let policy = target_node.map(|target| VulkanAdapterPolicy::PreferDrmNode {
            target,
            prefer_integrated_fallback: true,
        });
        let adapter = pick_vulkan_adapter_for_drm_node(&mut adapters, policy)
            .ok_or_else(|| GpuError::DeviceInit("no Vulkan adapter enumerated".to_owned()))?;

        let adapter_info = adapter.get_info();
        let supports_drm_node_match = adapter.drm_node_ids().is_some();
        let device_desc = device_descriptor(&adapter);

        debug!(
            adapter = %adapter_info.name,
            drm_node_match = supports_drm_node_match,
            "opening direct Vulkan device via Rune Adapter::request_device"
        );
        let (device, queue) = block_on_ready(adapter.request_device(&device_desc))
            .map_err(|err| GpuError::DeviceInit(format!("request_device failed: {err}")))?;

        let gpu = Gpu::try_from_wgpu(instance, adapter, device, queue).map_err(|err| {
            GpuError::DeviceInit(format!("Rune Gpu::try_from_wgpu failed: {err}"))
        })?;

        let interop = bind_ash_interop(&gpu.device);
        let has_vk_1_1_props2 = gpu.device.instance_api_version() >= vk::API_VERSION_1_1
            && gpu.device.raw_vk_device_api_version() >= vk::API_VERSION_1_1;
        let capabilities = host_capabilities(adapter_info, &gpu.device, supports_drm_node_match);
        let drm_format_modifiers =
            query_drm_format_modifiers(&interop, &capabilities, has_vk_1_1_props2);
        let capture_format_modifiers = super::modifiers::query_capture_format_modifiers(
            &interop,
            &capabilities,
            has_vk_1_1_props2,
        );

        Ok(Self {
            interop: Some(interop),
            gpu: Some(gpu),
            capabilities,
            drm_format_modifiers,
            capture_format_modifiers,
            preferred_drm_node: target_node,
            forced_lost: AtomicBool::new(false),
        })
    }
}

#[expect(
    unsafe_code,
    reason = "binding non-owning ash Instance/Device handles to Rune's live Vulkan device via vkGetInstanceProcAddr requires unsafe FFI calls"
)]
fn bind_ash_interop(device: &wgpu::Device) -> VulkanInteropHandles {
    let gipa = device.raw_vk_get_instance_proc_addr();
    // SAFETY: `rune_vk_ffi::PFN_vkGetInstanceProcAddr` and `ash::vk::PFN_vkGetInstanceProcAddr`
    // share the exact Vulkan C ABI (`extern "system" fn(VkInstance, *const c_char) -> PFN_vkVoidFunction`).
    let ash_gipa: vk::PFN_vkGetInstanceProcAddr = unsafe { std::mem::transmute(gipa) };
    let static_fn = ash::StaticFn {
        get_instance_proc_addr: ash_gipa,
    };
    let raw_instance = vk::Instance::from_raw(device.raw_vk_instance().handle().as_raw());
    let raw_device = vk::Device::from_raw(device.raw_vk_device().handle().as_raw());
    let physical_device = vk::PhysicalDevice::from_raw(device.raw_physical_device().as_raw());
    let queue_family_index = device.graphics_queue_family();

    // SAFETY: `raw_instance` and `ash_gipa` belong to Rune's live `Device` / `Instance`, which
    // outlives `VulkanInteropHandles` per `VulkanHostContext`'s field drop order.
    let ash_instance = unsafe { ash::Instance::load(&static_fn, raw_instance) };
    // SAFETY: `raw_device` is a live `VkDevice` created on `raw_instance` and outlives this handle.
    let ash_device = unsafe { ash::Device::load(ash_instance.fp_v1_0(), raw_device) };
    // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles owned by Rune.
    let memory_properties =
        unsafe { ash_instance.get_physical_device_memory_properties(physical_device) };

    VulkanInteropHandles {
        instance: ash_instance,
        device: ash_device,
        physical_device,
        queue_family_index,
        memory_properties,
        enabled_extensions: enabled_interop_extensions(device),
    }
}

fn enabled_interop_extensions(device: &wgpu::Device) -> Vec<&'static CStr> {
    let mut exts = Vec::with_capacity(6);
    if device.has_external_memory_dma_buf() {
        exts.push(ash::khr::external_memory_fd::NAME);
        exts.push(ash::ext::external_memory_dma_buf::NAME);
    }
    if device.has_image_drm_format_modifier() {
        exts.push(ash::ext::image_drm_format_modifier::NAME);
        if device.raw_vk_device_api_version() < vk::API_VERSION_1_2 {
            exts.push(ash::khr::image_format_list::NAME);
        }
    }
    if device.has_queue_family_foreign() {
        exts.push(ash::ext::queue_family_foreign::NAME);
    }
    if device.has_external_semaphore_fd() {
        exts.push(ash::khr::external_semaphore_fd::NAME);
    }
    if device.has_external_fence_fd() {
        exts.push(ash::khr::external_fence_fd::NAME);
    }
    exts
}

fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<wgpu::Label<'static>> {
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
    device: &wgpu::Device,
    supports_drm_node_match: bool,
) -> VulkanHostCapabilities {
    let is_software_rasterizer = adapter_info.device_type == wgpu::DeviceType::Cpu;
    let supports_dmabuf_export = device.has_external_memory_dma_buf() && !is_software_rasterizer;
    let supports_drm_format_modifier = device.has_image_drm_format_modifier();
    let supports_queue_family_foreign = device.has_queue_family_foreign();
    let supports_explicit_sync = device.has_external_semaphore_fd();
    let supports_external_fence_export =
        device.has_external_fence_fd() && device.uses_timeline_semaphore();

    VulkanHostCapabilities {
        adapter_name: adapter_info.name,
        backend: adapter_info.backend,
        is_software_rasterizer,
        supports_dmabuf_export,
        supports_drm_format_modifier,
        supports_queue_family_foreign,
        supports_explicit_sync,
        supports_external_fence_export,
        supports_drm_node_match,
        compositor_queue_priority: super::CompositorQueuePriority::Medium,
    }
}

fn needs_downlevel_limits(adapter_limits: &wgpu::Limits, defaults: &wgpu::Limits) -> bool {
    adapter_limits.max_inter_stage_shader_variables < defaults.max_inter_stage_shader_variables
        || adapter_limits.max_color_attachments < defaults.max_color_attachments
        || adapter_limits.max_compute_workgroup_storage_size
            < defaults.max_compute_workgroup_storage_size
        || adapter_limits.max_uniform_buffer_binding_size < defaults.max_uniform_buffer_binding_size
}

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
