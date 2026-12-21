// SPDX-License-Identifier: MIT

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

mod adapter;
mod extensions;
mod init;
mod modifiers;

pub use modifiers::{
    AmdModifierInfo, DRM_FORMAT_MOD_VENDOR_AMD, decode_amd_modifier, describe_drm_modifier,
};

use std::ffi::CStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use rune::render::Gpu;
use tracing::{info, warn};

use crate::capture_readback::{CaptureDmabufFormat, capture_dmabuf_formats_from_modifiers};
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

#[cfg(test)]
mod tests {
    use ash::vk;

    use super::{DrmNodeId, VulkanHostContext};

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
