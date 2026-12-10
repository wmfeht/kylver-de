//! Single-device Vulkan (`ash`) + `wgpu-hal` + `rune::render::Gpu` host context.
//!
//! Opens a single Vulkan device via `wgpu_hal::vulkan::Adapter::open_with_callback` so Linux
//! Wayland/DRM interop extensions (`VK_KHR_external_memory_fd`, `VK_EXT_external_memory_dma_buf`,
//! `VK_EXT_image_drm_format_modifier`, `VK_EXT_queue_family_foreign`,
//! `VK_KHR_external_semaphore_fd`, `VK_KHR_external_fence_fd`) live on the exact `VkDevice`
//! adopted by `rune::render::Gpu::try_from_wgpu`.
//!
//! When hardware Vulkan or Linux interop extensions are unavailable (for example on `llvmpipe` or
//! minimal headless CI environments), [`VulkanHostContext::new`] falls back gracefully and reports
//! the exact detected capabilities.

use std::ffi::CStr;
use std::future::Future;
use std::pin::pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use ash::vk;
use rune::render::Gpu;
use tracing::{debug, info, warn};

use crate::error::GpuError;

/// Serializes Vulkan instance/device creation process-wide to prevent loader races when tests run
/// in parallel on software drivers such as Mesa `lavapipe`.
static VULKAN_INIT_LOCK: Mutex<()> = Mutex::new(());

/// Maximum `max_non_sampler_bindings` requested on the Vulkan device (matches Rune's baseline).
const MAX_VIEWS: u32 = 16_384;

/// Capabilities probed on the active [`VulkanHostContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VulkanHostCapabilities {
    /// Human-readable adapter name reported by `wgpu`.
    pub adapter_name: String,
    /// Active `wgpu` backend (typically [`wgpu::Backend::Vulkan`]).
    pub backend: wgpu::Backend,
    /// Whether the chosen adapter is a CPU software rasterizer (e.g. `llvmpipe`).
    pub is_software_rasterizer: bool,
    /// Whether zero-copy Vulkan external-memory DMA-BUF export is enabled and supported.
    pub supports_dmabuf_export: bool,
    /// Whether `VK_EXT_image_drm_format_modifier` is enabled on the device.
    pub supports_drm_format_modifier: bool,
    /// Whether `VK_EXT_queue_family_foreign` is enabled on the device.
    pub supports_queue_family_foreign: bool,
    /// Whether both `VK_KHR_external_semaphore_fd` and `VK_KHR_external_fence_fd` are enabled.
    pub supports_explicit_sync: bool,
}

/// Raw Vulkan (`ash`) handles borrowed from the single `wgpu` device owned by
/// [`VulkanHostContext`].
///
/// Dropping this struct does **not** destroy the underlying `VkInstance` or `VkDevice`; those
/// remain owned by [`rune::render::Gpu`]. [`VulkanHostContext`] declares `interop` before `gpu` so
/// these handles are always dropped before the underlying Vulkan device is torn down.
pub struct VulkanInteropHandles {
    instance: ash::Instance,
    device: ash::Device,
    physical_device: vk::PhysicalDevice,
    queue_family_index: u32,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    enabled_extensions: Vec<&'static CStr>,
}

impl std::fmt::Debug for VulkanInteropHandles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanInteropHandles")
            .field("physical_device", &self.physical_device)
            .field("queue_family_index", &self.queue_family_index)
            .field(
                "memory_type_count",
                &self.memory_properties.memory_type_count,
            )
            .field("enabled_extensions", &self.enabled_extensions)
            .finish_non_exhaustive()
    }
}

impl VulkanInteropHandles {
    /// Returns the underlying `ash::Instance` function table for the shared Vulkan instance.
    #[must_use]
    pub const fn instance(&self) -> &ash::Instance {
        &self.instance
    }

    /// Returns the underlying `ash::Device` function table for the shared Vulkan device.
    #[must_use]
    pub const fn device(&self) -> &ash::Device {
        &self.device
    }

    /// Returns the selected `VkPhysicalDevice`.
    #[must_use]
    pub const fn physical_device(&self) -> vk::PhysicalDevice {
        self.physical_device
    }

    /// Returns the primary graphics/compute queue family index opened by `wgpu-hal`.
    #[must_use]
    pub const fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    /// Returns cached physical device memory properties for external memory allocation.
    #[must_use]
    pub const fn memory_properties(&self) -> &vk::PhysicalDeviceMemoryProperties {
        &self.memory_properties
    }

    /// Returns the Vulkan device extensions enabled when the device was opened.
    #[must_use]
    pub fn enabled_extensions(&self) -> &[&'static CStr] {
        &self.enabled_extensions
    }

    /// Returns `true` if `extension` is enabled on this Vulkan device.
    #[must_use]
    pub fn has_extension(&self, extension: &CStr) -> bool {
        self.enabled_extensions.contains(&extension)
    }

    /// Finds the first Vulkan memory type index matching `type_bits` and all required `flags`.
    #[must_use]
    pub fn find_memory_type_index(
        &self,
        type_bits: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Option<u32> {
        self.memory_properties
            .memory_types_as_slice()
            .iter()
            .enumerate()
            .find_map(|(idx, mem_type)| {
                let bit = 1_u32.checked_shl(u32::try_from(idx).ok()?)?;
                ((type_bits & bit) != 0 && mem_type.property_flags.contains(flags))
                    .then(|| u32::try_from(idx).ok())
                    .flatten()
            })
    }
}

/// Shared compositor GPU host owning one [`rune::render::Gpu`] and optional Vulkan (`ash`) interop
/// handles on the exact same `VkDevice`.
pub struct VulkanHostContext {
    // Field order is load-bearing: `interop` holds non-owning `ash` handles into `gpu`'s
    // `VkInstance`/`VkDevice`, so `interop` MUST be declared before `gpu` to drop first.
    interop: Option<VulkanInteropHandles>,
    gpu: Gpu,
    capabilities: VulkanHostCapabilities,
    forced_lost: AtomicBool,
}

impl std::fmt::Debug for VulkanHostContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanHostContext")
            .field("capabilities", &self.capabilities)
            .field("has_interop", &self.interop.is_some())
            .field("gpu_lost", &self.gpu_lost())
            .finish_non_exhaustive()
    }
}

impl VulkanHostContext {
    /// Initializes a single-device Vulkan host context with Linux DMA-BUF and explicit-sync
    /// extensions enabled whenever supported by the driver, adopting the `wgpu` device into
    /// [`rune::render::Gpu::try_from_wgpu`].
    ///
    /// Automatically falls back to [`rune::render::Gpu::try_new`] (standard headless `wgpu`) when
    /// Vulkan interop initialization is unavailable.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] only if both the Vulkan interop path and the headless
    /// `wgpu` fallback fail to acquire any usable GPU adapter/device.
    pub fn new() -> Result<Self, GpuError> {
        let _serial = VULKAN_INIT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match Self::try_init_vulkan_interop() {
            Ok(ctx) => {
                info!(
                    adapter = %ctx.capabilities.adapter_name,
                    software = ctx.capabilities.is_software_rasterizer,
                    dmabuf_export = ctx.capabilities.supports_dmabuf_export,
                    drm_modifier = ctx.capabilities.supports_drm_format_modifier,
                    explicit_sync = ctx.capabilities.supports_explicit_sync,
                    "initialized VulkanHostContext via wgpu-hal interop bridge"
                );
                Ok(ctx)
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "Vulkan interop init unavailable; falling back to headless wgpu Gpu"
                );
                Self::try_init_headless_fallback_locked()
            }
        }
    }

    /// Creates a [`VulkanHostContext`] directly using Rune's standard headless `wgpu` path without
    /// custom Vulkan extension injection.
    ///
    /// Useful for testing fallback behavior and software offscreen rendering paths explicitly.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] if no headless `wgpu` adapter/device can be created.
    pub fn new_headless_fallback() -> Result<Self, GpuError> {
        let _serial = VULKAN_INIT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::try_init_headless_fallback_locked()
    }

    /// Returns a reference to the adopted [`rune::render::Gpu`].
    #[must_use]
    pub const fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Returns the shared `wgpu::Device`.
    #[must_use]
    pub const fn device(&self) -> &wgpu::Device {
        &self.gpu.device
    }

    /// Returns the shared `wgpu::Queue`.
    #[must_use]
    pub const fn queue(&self) -> &wgpu::Queue {
        &self.gpu.queue
    }

    /// Returns the active `wgpu::Adapter`.
    #[must_use]
    pub const fn adapter(&self) -> &wgpu::Adapter {
        &self.gpu.adapter
    }

    /// Returns probed adapter and Vulkan interop capabilities.
    #[must_use]
    pub const fn capabilities(&self) -> &VulkanHostCapabilities {
        &self.capabilities
    }

    /// Returns `true` when zero-copy Vulkan external-memory DMA-BUF export is supported.
    #[must_use]
    pub const fn supports_dmabuf_export(&self) -> bool {
        self.capabilities.supports_dmabuf_export
    }

    /// Returns `true` when both `VK_KHR_external_semaphore_fd` and `VK_KHR_external_fence_fd` are
    /// enabled on the underlying Vulkan device.
    #[must_use]
    pub const fn supports_explicit_sync(&self) -> bool {
        self.capabilities.supports_explicit_sync
    }

    /// Returns the raw Vulkan (`ash`) handles when initialized on the Vulkan interop path.
    #[must_use]
    pub const fn interop(&self) -> Option<&VulkanInteropHandles> {
        self.interop.as_ref()
    }

    /// Returns `true` if the underlying GPU device has reported loss (or been flagged lost via
    /// [`Self::mark_lost`]).
    #[must_use]
    pub fn gpu_lost(&self) -> bool {
        self.forced_lost.load(Ordering::Acquire) || self.gpu.is_lost()
    }

    /// Marks this host context as lost so callers trigger `GPU_LOST` recovery via
    /// [`Self::recreate`].
    pub fn mark_lost(&self) {
        self.forced_lost.store(true, Ordering::Release);
    }

    /// Recreates the underlying Vulkan/`wgpu` device in place for `GPU_LOST` recovery.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] if a replacement GPU device cannot be opened.
    pub fn recreate(&mut self) -> Result<(), GpuError> {
        let replacement = Self::new()?;
        *self = replacement;
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "wgpu-hal Vulkan interop requires unsafe open_with_callback, create_device_from_hal, and ash memory property queries"
    )]
    fn try_init_vulkan_interop() -> Result<Self, GpuError> {
        // Reuse Rune's process-wide cached `wgpu::Instance` (serialized by Rune's own loader lock)
        // so concurrent callers never race `vkCreateInstance` inside `libvulkan.so`.
        let instance = Gpu::instance();

        let adapters = block_on_ready(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = pick_best_vulkan_adapter(adapters)
            .ok_or_else(|| GpuError::DeviceInit("no Vulkan adapter enumerated".to_owned()))?;

        let adapter_info = adapter.get_info();
        let adapter_features = adapter.features();
        let wanted_features = wgpu::Features::DUAL_SOURCE_BLENDING
            | wgpu::Features::TIMESTAMP_QUERY
            | wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
        let required_features = adapter_features & wanted_features;
        let required_limits = rune_compatible_limits(&adapter.limits());
        let memory_hints = wgpu::MemoryHints::MemoryUsage;

        // SAFETY: `adapter` is alive for the duration of this guard and belongs to `instance`.
        // We never destroy the underlying `wgpu_hal::vulkan::Adapter`.
        let hal_adapter_guard =
            unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
                GpuError::DeviceInit("adapter is not backed by wgpu-hal Vulkan".to_owned())
            })?;
        let hal_adapter: &wgpu_hal::vulkan::Adapter = &hal_adapter_guard;

        let extra_extensions = collect_supported_interop_extensions(hal_adapter);
        debug!(
            adapter = %adapter_info.name,
            extensions = ?extra_extensions,
            "opening Vulkan device via wgpu-hal open_with_callback"
        );

        let callback_exts = extra_extensions.clone();
        // SAFETY:
        // - `required_features` is masked against `adapter.features()` and `required_limits` is
        //   clamped to `adapter.limits()`.
        // - Every extension appended in the callback was checked with
        //   `hal_adapter.supports_extension(...)` (including dependency extensions), and the
        //   callback never removes any extension or feature requested by `wgpu-hal`.
        let open_device = unsafe {
            hal_adapter.open_with_callback(
                required_features,
                &required_limits,
                &memory_hints,
                Some(Box::new(move |args| {
                    for ext in &callback_exts {
                        if !args.extensions.contains(ext) {
                            args.extensions.push(ext);
                        }
                    }
                })),
            )
        }
        .map_err(|err| GpuError::DeviceInit(format!("open_with_callback failed: {err}")))?;

        let ash_instance = open_device.device.shared_instance().raw_instance().clone();
        let ash_device = open_device.device.raw_device().clone();
        let physical_device = open_device.device.raw_physical_device();
        let queue_family_index = open_device.device.queue_family_index();
        let enabled_extensions = open_device.device.enabled_device_extensions().to_vec();

        // SAFETY: `ash_instance` and `physical_device` are valid Vulkan handles owned by the live
        // `wgpu::Instance` / `wgpu_hal::vulkan::Device`.
        let memory_properties =
            unsafe { ash_instance.get_physical_device_memory_properties(physical_device) };

        drop(hal_adapter_guard);

        let device_desc = wgpu::DeviceDescriptor {
            label: Some("kylver-gpu-vulkan-host"),
            required_features,
            required_limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints,
            trace: wgpu::Trace::Off,
        };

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

        let has_ext = |name: &CStr| enabled_extensions.contains(&name);
        let is_software_rasterizer = adapter_info.device_type == wgpu::DeviceType::Cpu;
        let has_dmabuf_exts = has_ext(ash::khr::external_memory_fd::NAME)
            && has_ext(ash::ext::external_memory_dma_buf::NAME);
        let supports_drm_format_modifier = has_ext(ash::ext::image_drm_format_modifier::NAME);
        let supports_queue_family_foreign = has_ext(ash::ext::queue_family_foreign::NAME);
        let supports_explicit_sync = has_ext(ash::khr::external_semaphore_fd::NAME)
            && has_ext(ash::khr::external_fence_fd::NAME);

        let capabilities = VulkanHostCapabilities {
            adapter_name: adapter_info.name,
            backend: adapter_info.backend,
            is_software_rasterizer,
            // Software Vulkan drivers (e.g. llvmpipe) do not back images with DRM/GEM DMA-BUFs
            // importable by a GLES display backend; route them through the Offscreen pixel path.
            supports_dmabuf_export: has_dmabuf_exts && !is_software_rasterizer,
            supports_drm_format_modifier,
            supports_queue_family_foreign,
            supports_explicit_sync,
        };

        let interop = VulkanInteropHandles {
            instance: ash_instance,
            device: ash_device,
            physical_device,
            queue_family_index,
            memory_properties,
            enabled_extensions,
        };

        Ok(Self {
            interop: Some(interop),
            gpu,
            capabilities,
            forced_lost: AtomicBool::new(false),
        })
    }

    fn try_init_headless_fallback_locked() -> Result<Self, GpuError> {
        let gpu = Gpu::try_new(Gpu::instance(), None)
            .map_err(|err| GpuError::DeviceInit(format!("headless Gpu fallback failed: {err}")))?;
        let info = gpu.adapter.get_info();
        let capabilities = VulkanHostCapabilities {
            adapter_name: info.name,
            backend: info.backend,
            is_software_rasterizer: info.device_type == wgpu::DeviceType::Cpu,
            supports_dmabuf_export: false,
            supports_drm_format_modifier: false,
            supports_queue_family_foreign: false,
            supports_explicit_sync: false,
        };
        Ok(Self {
            interop: None,
            gpu,
            capabilities,
            forced_lost: AtomicBool::new(false),
        })
    }
}

/// Collects all supported Linux Wayland/DRM interop device extensions for `hal_adapter`,
/// respecting Vulkan extension dependency rules so `vkCreateDevice` never rejects a missing
/// prerequisite.
fn collect_supported_interop_extensions(
    hal_adapter: &wgpu_hal::vulkan::Adapter,
) -> Vec<&'static CStr> {
    let caps = hal_adapter.physical_device_capabilities();
    let api_version = caps.properties().api_version;
    let is_vk_1_1 = api_version >= vk::API_VERSION_1_1;
    let is_vk_1_2 = api_version >= vk::API_VERSION_1_2;

    let mut exts = Vec::new();
    let mut push_unique = |ext: &'static CStr| {
        if !exts.contains(&ext) {
            exts.push(ext);
        }
    };

    let has_external_memory_core =
        is_vk_1_1 || caps.supports_extension(ash::khr::external_memory::NAME);
    if has_external_memory_core && caps.supports_extension(ash::khr::external_memory_fd::NAME) {
        if !is_vk_1_1 {
            push_unique(ash::khr::external_memory::NAME);
        }
        push_unique(ash::khr::external_memory_fd::NAME);

        if caps.supports_extension(ash::ext::external_memory_dma_buf::NAME) {
            push_unique(ash::ext::external_memory_dma_buf::NAME);
        }
    }

    if is_vk_1_1 && caps.supports_extension(ash::ext::image_drm_format_modifier::NAME) {
        if is_vk_1_2 {
            push_unique(ash::ext::image_drm_format_modifier::NAME);
        } else if caps.supports_extension(ash::khr::image_format_list::NAME) {
            push_unique(ash::khr::image_format_list::NAME);
            push_unique(ash::ext::image_drm_format_modifier::NAME);
        }
    }

    if has_external_memory_core && caps.supports_extension(ash::ext::queue_family_foreign::NAME) {
        if !is_vk_1_1 {
            push_unique(ash::khr::external_memory::NAME);
        }
        push_unique(ash::ext::queue_family_foreign::NAME);
    }

    let has_external_semaphore_core =
        is_vk_1_1 || caps.supports_extension(ash::khr::external_semaphore::NAME);
    if has_external_semaphore_core && caps.supports_extension(ash::khr::external_semaphore_fd::NAME)
    {
        if !is_vk_1_1 {
            push_unique(ash::khr::external_semaphore::NAME);
        }
        push_unique(ash::khr::external_semaphore_fd::NAME);
    }

    let has_external_fence_core =
        is_vk_1_1 || caps.supports_extension(ash::khr::external_fence::NAME);
    if has_external_fence_core && caps.supports_extension(ash::khr::external_fence_fd::NAME) {
        if !is_vk_1_1 {
            push_unique(ash::khr::external_fence::NAME);
        }
        push_unique(ash::khr::external_fence_fd::NAME);
    }

    exts
}

/// Picks the highest-priority Vulkan adapter: Discrete > Integrated > Virtual > Other > Cpu.
fn pick_best_vulkan_adapter(adapters: Vec<wgpu::Adapter>) -> Option<wgpu::Adapter> {
    adapters
        .into_iter()
        .min_by_key(|adapter| match adapter.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 0_u8,
            wgpu::DeviceType::IntegratedGpu => 1_u8,
            wgpu::DeviceType::VirtualGpu => 2_u8,
            wgpu::DeviceType::Other => 3_u8,
            wgpu::DeviceType::Cpu => 4_u8,
        })
}

/// Computes `wgpu::Limits` compatible with `rune::render::Gpu::try_from_wgpu` and clamped to
/// `adapter_limits`.
fn rune_compatible_limits(adapter_limits: &wgpu::Limits) -> wgpu::Limits {
    let defaults = wgpu::Limits::default();
    let base = if adapter_limits.max_inter_stage_shader_variables
        < defaults.max_inter_stage_shader_variables
        || adapter_limits.max_color_attachments < defaults.max_color_attachments
        || adapter_limits.max_compute_workgroup_storage_size
            < defaults.max_compute_workgroup_storage_size
        || adapter_limits.max_uniform_buffer_binding_size < defaults.max_uniform_buffer_binding_size
    {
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
