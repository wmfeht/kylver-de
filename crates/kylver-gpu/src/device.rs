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

use crate::capture_readback::{CaptureDmabufFormat, capture_dmabuf_formats_from_modifiers};
use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;

/// Serializes Vulkan instance/device creation process-wide to prevent loader races when tests run
/// in parallel on software drivers such as Mesa `lavapipe`.
static VULKAN_INIT_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
thread_local! {
    // NVIDIA 620 can hang when vkDestroyDevice races pipeline creation on another
    // device. Keep the whole GPU test exclusive, including local resource drops.
    // A libtest thread can create multiple contexts (including during recovery),
    // so acquire once per thread, before taking the shorter-lived init lock.
    static GPU_TEST_GUARD: std::sync::MutexGuard<'static, ()> = {
        static GPU_TEST: Mutex<()> = Mutex::new(());
        GPU_TEST.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    };
}

/// Maximum `max_non_sampler_bindings` requested on the Vulkan device (matches Rune's baseline).
const MAX_VIEWS: u32 = 16_384;

/// DRM FourCC for little-endian `B8G8R8X8` (`XR24`, opaque variant of `ARGB8888`).
const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
/// DRM FourCC for little-endian `R8G8B8X8` (`XB24`, opaque variant of `ABGR8888`).
const DRM_FORMAT_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");
/// DRM FourCC for little-endian `A2R10G10B10` (`AR30`).
const DRM_FORMAT_ARGB2101010: u32 = u32::from_le_bytes(*b"AR30");
/// DRM FourCC for little-endian `X2R10G10B10` (`XR30`, opaque variant of `ARGB2101010`).
const DRM_FORMAT_XRGB2101010: u32 = u32::from_le_bytes(*b"XR30");
/// DRM FourCC for little-endian `A2B10G10R10` (`AB30`).
const DRM_FORMAT_ABGR2101010: u32 = u32::from_le_bytes(*b"AB30");
/// DRM FourCC for little-endian `X2B10G10R10` (`XB30`, opaque variant of `ABGR2101010`).
const DRM_FORMAT_XBGR2101010: u32 = u32::from_le_bytes(*b"XB30");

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
];

/// Linux DRM device node major/minor identifier matching `/dev/dri/card*` or `/dev/dri/renderD*`
/// and Vulkan `VK_EXT_physical_device_drm` properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrmNodeId {
    /// Linux device major number (typically `226` for DRM devices).
    pub major: i64,
    /// Linux device minor number (e.g. `0` for `card0`, `128` for `renderD128`).
    pub minor: i64,
}

impl DrmNodeId {
    /// Creates a [`DrmNodeId`] from Linux device `major` and `minor` numbers.
    #[must_use]
    pub const fn new(major: i64, minor: i64) -> Self {
        Self { major, minor }
    }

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

/// A driver-supported Linux DRM `(fourcc, modifier)` pair queried on the active Vulkan physical
/// device at initialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrmFormatModifier {
    /// Linux DRM FourCC pixel format code (e.g. `AR24`, `XR24`, `AB24`, `XB24`).
    pub fourcc: u32,
    /// Linux DRM format modifier (e.g. `0` for `DRM_FORMAT_MOD_LINEAR`).
    pub modifier: u64,
    /// Whether images with this `(fourcc, modifier)` pair can be sampled in shaders
    /// (`VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT`), suitable for client `zwp_linux_dmabuf_v1` import.
    pub sampleable: bool,
    /// Whether images with this `(fourcc, modifier)` pair can be rendered to as color attachments
    /// (`VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT`), suitable for DRM scanout swapchains.
    pub renderable: bool,
}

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
    /// Whether `VK_EXT_physical_device_drm` is supported on the selected physical device,
    /// enabling exact DRM node matching via [`VulkanHostContext::new_for_drm_node`].
    pub supports_drm_node_match: bool,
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
    raw_queue: vk::Queue,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    enabled_extensions: Vec<&'static CStr>,
}

impl std::fmt::Debug for VulkanInteropHandles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanInteropHandles")
            .field("physical_device", &self.physical_device)
            .field("queue_family_index", &self.queue_family_index)
            .field("raw_queue", &self.raw_queue)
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

    /// Returns the raw Vulkan `VkQueue` opened by `wgpu-hal` on [`Self::queue_family_index`].
    #[must_use]
    pub const fn raw_queue(&self) -> vk::Queue {
        self.raw_queue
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
    drm_format_modifiers: Vec<DrmFormatModifier>,
    preferred_drm_node: Option<DrmNodeId>,
    forced_lost: AtomicBool,
}

impl std::fmt::Debug for VulkanHostContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VulkanHostContext")
            .field("capabilities", &self.capabilities)
            .field(
                "drm_format_modifier_count",
                &self.drm_format_modifiers.len(),
            )
            .field("preferred_drm_node", &self.preferred_drm_node)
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
    /// Equivalent to [`Self::new_for_drm_node`]`(None)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] only if both the Vulkan interop path and the headless
    /// `wgpu` fallback fail to acquire any usable GPU adapter/device.
    pub fn new() -> Result<Self, GpuError> {
        Self::new_for_drm_node(None)
    }

    /// Initializes a single-device Vulkan host context, preferring the Vulkan physical device
    /// matching `node` via `VK_EXT_physical_device_drm` when `node` is `Some`.
    ///
    /// When `node` is `None`, or when no enumerated Vulkan adapter exposes a matching primary or
    /// render DRM node, falls back cleanly to selecting the highest-priority Vulkan adapter
    /// (Discrete > Integrated > Virtual > Other > Cpu), and finally to Rune's headless `wgpu`
    /// fallback if Vulkan interop initialization is unavailable.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] only if both the Vulkan interop path and the headless
    /// `wgpu` fallback fail to acquire any usable GPU adapter/device.
    pub fn new_for_drm_node(node: Option<DrmNodeId>) -> Result<Self, GpuError> {
        #[cfg(test)]
        GPU_TEST_GUARD.with(|_| ());
        let _serial = VULKAN_INIT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        match Self::try_init_vulkan_interop(node) {
            Ok(ctx) => {
                info!(
                    adapter = %ctx.capabilities.adapter_name,
                    software = ctx.capabilities.is_software_rasterizer,
                    dmabuf_export = ctx.capabilities.supports_dmabuf_export,
                    drm_modifier = ctx.capabilities.supports_drm_format_modifier,
                    drm_modifier_count = ctx.drm_format_modifiers.len(),
                    drm_node_match = ctx.capabilities.supports_drm_node_match,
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
                Self::try_init_headless_fallback_locked(node)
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
        #[cfg(test)]
        GPU_TEST_GUARD.with(|_| ());
        let _serial = VULKAN_INIT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::try_init_headless_fallback_locked(None)
    }

    /// Returns a reference to the adopted [`rune::render::Gpu`].
    #[must_use]
    pub const fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// Returns the shared `wgpu::Instance` backing this host context (for creating nested
    /// `wgpu::Surface` presentation targets).
    #[must_use]
    pub const fn wgpu_instance(&self) -> &wgpu::Instance {
        &self.gpu.instance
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

    /// Returns the raw Vulkan `VkQueue` opened by `wgpu-hal` when initialized on the Vulkan
    /// interop path.
    #[must_use]
    pub fn raw_queue(&self) -> Option<vk::Queue> {
        self.interop.as_ref().map(VulkanInteropHandles::raw_queue)
    }

    /// Returns the Linux DRM `(fourcc, modifier)` pairs probed on the active Vulkan physical
    /// device (empty on software rasterizers or headless fallback).
    #[must_use]
    pub fn drm_format_modifiers(&self) -> &[DrmFormatModifier] {
        &self.drm_format_modifiers
    }

    /// Returns renderable/copyable 8-bit Linux DRM `(fourcc, modifiers)` capture formats
    /// (`ARGB8888`, `XRGB8888`, `ABGR8888`, `XBGR8888`) supported for zero-copy GPU-to-DMA-BUF
    /// screen capture via [`crate::DmabufCaptureBlitter`].
    ///
    /// Returns an empty vector on software Vulkan (`llvmpipe`) or headless fallback contexts so
    /// Wayland capture protocols cleanly advertise `wl_shm` only.
    #[must_use]
    pub fn capture_dmabuf_formats(&self) -> Vec<CaptureDmabufFormat> {
        capture_dmabuf_formats_from_modifiers(
            &self.drm_format_modifiers,
            self.capabilities.supports_dmabuf_export,
        )
    }

    /// Returns the optional DRM node requested when this context was initialized.
    #[must_use]
    pub const fn preferred_drm_node(&self) -> Option<DrmNodeId> {
        self.preferred_drm_node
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

    /// Returns `true` when `VK_EXT_physical_device_drm` is supported on the selected physical
    /// device, enabling exact DRM node matching.
    #[must_use]
    pub const fn supports_drm_node_match(&self) -> bool {
        self.capabilities.supports_drm_node_match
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

    /// Recreates the underlying Vulkan/`wgpu` device in place for `GPU_LOST` recovery, preserving
    /// any originally requested [`DrmNodeId`].
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] if a replacement GPU device cannot be opened.
    pub fn recreate(&mut self) -> Result<(), GpuError> {
        let replacement = Self::new_for_drm_node(self.preferred_drm_node)?;
        *self = replacement;
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "wgpu-hal Vulkan interop requires unsafe open_with_callback, create_device_from_hal, and ash memory property queries"
    )]
    fn try_init_vulkan_interop(target_node: Option<DrmNodeId>) -> Result<Self, GpuError> {
        // Reuse Rune's process-wide cached `wgpu::Instance` (serialized by Rune's own loader lock)
        // so concurrent callers never race `vkCreateInstance` inside `libvulkan.so`.
        let instance = Gpu::instance();

        let mut adapters = block_on_ready(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = pick_vulkan_adapter_for_drm_node(&mut adapters, target_node)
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
        let hal_caps = hal_adapter.physical_device_capabilities();
        let has_vk_1_1_props2 = hal_adapter.shared_instance().instance_api_version()
            >= vk::API_VERSION_1_1
            && hal_caps.properties().api_version >= vk::API_VERSION_1_1;
        let supports_drm_node_match =
            has_vk_1_1_props2 && hal_caps.supports_extension(ash::ext::physical_device_drm::NAME);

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
        let raw_queue = open_device.device.raw_queue();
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

        let drm_format_modifiers = query_drm_format_modifiers(
            &ash_instance,
            physical_device,
            has_vk_1_1_props2,
            supports_drm_format_modifier,
            has_dmabuf_exts,
            is_software_rasterizer,
        );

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
            supports_drm_node_match,
        };

        let interop = VulkanInteropHandles {
            instance: ash_instance,
            device: ash_device,
            physical_device,
            queue_family_index,
            raw_queue,
            memory_properties,
            enabled_extensions,
        };

        Ok(Self {
            interop: Some(interop),
            gpu,
            capabilities,
            drm_format_modifiers,
            preferred_drm_node: target_node,
            forced_lost: AtomicBool::new(false),
        })
    }

    fn try_init_headless_fallback_locked(target_node: Option<DrmNodeId>) -> Result<Self, GpuError> {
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
            supports_drm_node_match: false,
        };
        Ok(Self {
            interop: None,
            gpu,
            capabilities,
            drm_format_modifiers: Vec::new(),
            preferred_drm_node: target_node,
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
    let caps = hal_adapter.physical_device_capabilities();
    if hal_adapter.shared_instance().instance_api_version() < vk::API_VERSION_1_1
        || caps.properties().api_version < vk::API_VERSION_1_1
        || !caps.supports_extension(ash::ext::physical_device_drm::NAME)
    {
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
fn pick_vulkan_adapter_for_drm_node(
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

/// Converts raw Vulkan `VkDrmFormatModifierPropertiesEXT` entries into usable
/// [`DrmFormatModifier`] descriptors for all `fourccs` backed by the queried `vk::Format`.
fn drm_format_modifiers_from_vk_props(
    fourccs: &[u32],
    raw_props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Vec<DrmFormatModifier> {
    let mut out = Vec::new();
    for prop in raw_props {
        let features = prop.drm_format_modifier_tiling_features;
        let sampleable = features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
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
    let sampleable = linear_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE);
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
fn query_drm_format_modifiers(
    ash_instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    has_vk_1_1_props2: bool,
    supports_drm_format_modifier: bool,
    has_dmabuf_exts: bool,
    is_software_rasterizer: bool,
) -> Vec<DrmFormatModifier> {
    if is_software_rasterizer || !has_dmabuf_exts {
        return Vec::new();
    }

    let mut modifiers = Vec::new();
    if supports_drm_format_modifier && has_vk_1_1_props2 {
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

#[cfg(test)]
mod tests {
    use ash::vk;

    use super::{
        AdapterDrmNodes, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR,
        DRM_FORMAT_XRGB8888, DrmFormatModifier, DrmNodeId, VulkanHostContext,
        drm_format_modifiers_from_vk_props, linear_drm_format_modifiers_from_features,
        select_vulkan_adapter_index,
    };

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

    #[test]
    fn drm_format_modifiers_from_vk_props_filters_unusable_and_expands_fourccs() {
        let tiled_modifier = 0x0100_0000_0000_0001_u64;
        let raw_props = [
            // Unusable modifier (neither sampleable nor renderable): must be skipped.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(0xDEAD_BEEF)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::TRANSFER_SRC),
            // Linear: both sampleable and renderable.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(
                    vk::FormatFeatureFlags::SAMPLED_IMAGE
                        | vk::FormatFeatureFlags::COLOR_ATTACHMENT,
                ),
            // Tiled: sampleable only.
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(tiled_modifier)
                .drm_format_modifier_plane_count(2)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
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
    }

    #[test]
    fn new_for_drm_node_none_and_unmatched_fallback_expose_stage_b_accessors() {
        let ctx = VulkanHostContext::new_for_drm_node(None)
            .expect("VulkanHostContext::new_for_drm_node(None) must succeed");
        assert_eq!(ctx.preferred_drm_node(), None);

        // Verify read-only wgpu/Vulkan accessors are consistent with capabilities.
        let _instance: &wgpu::Instance = ctx.wgpu_instance();
        let _adapter: &wgpu::Adapter = ctx.adapter();
        let _device: &wgpu::Device = ctx.device();
        let _queue: &wgpu::Queue = ctx.queue();
        assert_eq!(
            ctx.supports_drm_node_match(),
            ctx.capabilities().supports_drm_node_match
        );

        if let Some(interop) = ctx.interop() {
            assert_eq!(ctx.raw_queue(), Some(interop.raw_queue()));
            assert_ne!(interop.raw_queue(), vk::Queue::null());
        } else {
            assert_eq!(ctx.raw_queue(), None);
        }

        // Software rasterizer / llvmpipe must gracefully report an empty DRM modifier list, while
        // hardware Vulkan drivers with DRM format modifier support must only report valid entries.
        let modifiers = ctx.drm_format_modifiers();
        if ctx.capabilities().is_software_rasterizer {
            assert!(
                modifiers.is_empty(),
                "software rasterizer should report empty DRM format modifier list"
            );
        } else {
            for entry in modifiers {
                assert!(
                    entry.sampleable || entry.renderable,
                    "every reported DrmFormatModifier must be sampleable or renderable"
                );
            }
        }

        // Requesting an impossible DRM node must fall back cleanly instead of failing.
        let unmatched_node = DrmNodeId::new(999_999, 999_999);
        let fallback_ctx = VulkanHostContext::new_for_drm_node(Some(unmatched_node))
            .expect("unmatched DRM node must fall back gracefully");
        assert_eq!(fallback_ctx.preferred_drm_node(), Some(unmatched_node));

        // Headless fallback path must report no DRM modifiers and no DRM node match capability.
        let headless = VulkanHostContext::new_headless_fallback().expect("headless fallback");
        assert!(headless.drm_format_modifiers().is_empty());
        assert!(!headless.supports_drm_node_match());
        assert_eq!(headless.raw_queue(), None);
    }

    #[test]
    fn mark_lost_and_recreate_preserves_preferred_drm_node() {
        let target_node = DrmNodeId::new(226, 0);
        let mut ctx = VulkanHostContext::new_for_drm_node(Some(target_node))
            .expect("new_for_drm_node(Some((226, 0))) must succeed");
        assert_eq!(ctx.preferred_drm_node(), Some(target_node));
        assert!(!ctx.gpu_lost());

        ctx.mark_lost();
        assert!(ctx.gpu_lost());

        ctx.recreate()
            .expect("recreate after mark_lost must succeed");
        assert!(!ctx.gpu_lost());
        assert_eq!(
            ctx.preferred_drm_node(),
            Some(target_node),
            "recreate must preserve preferred_drm_node across GPU_LOST recovery"
        );
    }
}
