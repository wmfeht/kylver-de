// SPDX-License-Identifier: MIT

use crate::wgpu;
mod adapter;
pub(crate) mod extensions;
pub(crate) mod external_image;
mod init;
pub(crate) mod modifiers;

pub use adapter::VulkanAdapterPolicy;
pub use modifiers::{
    AmdModifierInfo, DRM_FORMAT_MOD_VENDOR_AMD, TransferFormatFeatures, decode_amd_modifier,
    describe_drm_modifier,
};

use std::ffi::CStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use rune::render::Gpu;
use tracing::{info, warn};

use crate::capture_readback::{CaptureDmabufFormat, capture_dmabuf_formats_from_modifiers};
use crate::error::GpuError;

static VULKAN_INIT_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
static GPU_TEST: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
thread_local! {
    // NVIDIA 620 can hang when vkDestroyDevice races pipeline creation on another
    // device. Keep normal GPU tests exclusive (write lock), including local resource drops.
    // A libtest thread can create multiple contexts (including during recovery),
    // so acquire once per thread, before taking the shorter-lived init lock.
    static GPU_TEST_GUARD: std::cell::RefCell<Option<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(None) };
    static GPU_TEST_SHARED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct SharedGpuTestScope {
    prev: bool,
}

#[cfg(test)]
impl Drop for SharedGpuTestScope {
    fn drop(&mut self) {
        GPU_TEST_SHARED.with(|flag| flag.set(self.prev));
    }
}

#[cfg(test)]
pub(crate) fn enter_shared_gpu_test_scope() -> SharedGpuTestScope {
    let prev = GPU_TEST_SHARED.with(|flag| flag.replace(true));
    SharedGpuTestScope { prev }
}

// Releases any per-thread write guard and holds a shared read lock across `f` so
// concurrent init/drop stress workers stay exclusive with unrelated GPU tests while
// contending directly on `VULKAN_INIT_LOCK` without self-deadlocking on `join`.
#[cfg(test)]
pub(crate) fn run_with_shared_gpu_test_guard<R>(f: impl FnOnce() -> R) -> R {
    GPU_TEST_GUARD.with(|cell| {
        let _ = cell.borrow_mut().take();
    });
    let _shared = GPU_TEST
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _scope = enter_shared_gpu_test_scope();
    f()
}

// Non-reentrant: never drop a VulkanHostContext or VulkanTransferContext inside `f`.
pub(crate) fn with_vulkan_init_lock<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(test)]
    if !GPU_TEST_SHARED.with(std::cell::Cell::get) {
        GPU_TEST_GUARD.with(|cell| {
            let mut guard = cell.borrow_mut();
            if guard.is_none() {
                *guard = Some(
                    GPU_TEST
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
            }
        });
    }
    let _serial = VULKAN_INIT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrmNodeId {
    pub major: i64,
    pub minor: i64,
}

impl DrmNodeId {
    #[must_use]
    pub const fn new(major: i64, minor: i64) -> Self {
        Self { major, minor }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CompositorQueuePriority {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrmFormatModifier {
    pub fourcc: u32,
    pub modifier: u64,
    pub sampleable: bool,
    pub renderable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaptureFormatModifier {
    pub fourcc: u32,
    pub modifier: u64,
    pub sampleable: bool,
    pub renderable: bool,
    pub storage_writable: bool,
    pub p010_storage_kind: Option<crate::format_table::P010StorageKind>,
}

impl From<DrmFormatModifier> for CaptureFormatModifier {
    fn from(value: DrmFormatModifier) -> Self {
        Self {
            fourcc: value.fourcc,
            modifier: value.modifier,
            sampleable: value.sampleable,
            renderable: value.renderable,
            storage_writable: false,
            p010_storage_kind: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VulkanHostCapabilities {
    pub adapter_name: String,
    pub backend: wgpu::Backend,
    pub is_software_rasterizer: bool,
    pub supports_dmabuf_export: bool,
    pub supports_drm_format_modifier: bool,
    pub supports_queue_family_foreign: bool,
    pub supports_explicit_sync: bool,
    pub supports_external_fence_export: bool,
    pub supports_drm_node_match: bool,
    pub compositor_queue_priority: CompositorQueuePriority,
}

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
    #[must_use]
    pub const fn instance(&self) -> &ash::Instance {
        &self.instance
    }

    #[must_use]
    pub const fn device(&self) -> &ash::Device {
        &self.device
    }

    #[must_use]
    pub const fn physical_device(&self) -> vk::PhysicalDevice {
        self.physical_device
    }

    #[must_use]
    pub const fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    #[must_use]
    pub const fn memory_properties(&self) -> &vk::PhysicalDeviceMemoryProperties {
        &self.memory_properties
    }

    #[must_use]
    pub fn enabled_extensions(&self) -> &[&'static CStr] {
        &self.enabled_extensions
    }

    #[must_use]
    pub fn has_extension(&self, extension: &CStr) -> bool {
        self.enabled_extensions.contains(&extension)
    }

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

pub struct VulkanHostContext {
    // Field order is load-bearing: `interop` holds non-owning `ash` handles into `gpu`'s
    // `VkInstance`/`VkDevice`, so `interop` MUST be declared before `gpu` to drop first.
    interop: Option<VulkanInteropHandles>,
    gpu: Option<Gpu>,
    capabilities: VulkanHostCapabilities,
    drm_format_modifiers: Vec<DrmFormatModifier>,
    capture_format_modifiers: Vec<CaptureFormatModifier>,
    preferred_drm_node: Option<DrmNodeId>,
    forced_lost: AtomicBool,
}

impl Drop for VulkanHostContext {
    fn drop(&mut self) {
        if self.interop.is_none() && self.gpu.is_none() {
            return;
        }
        let interop = self.interop.take();
        let gpu = self.gpu.take();
        with_vulkan_init_lock(|| {
            drop(interop);
            drop(gpu);
        });
    }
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
    pub fn new() -> Result<Self, GpuError> {
        Self::new_for_drm_node(None)
    }

    pub fn new_for_drm_node(node: Option<DrmNodeId>) -> Result<Self, GpuError> {
        with_vulkan_init_lock(|| match Self::try_init_vulkan_interop(node) {
            Ok(ctx) => {
                info!(
                    adapter = %ctx.capabilities.adapter_name,
                    software = ctx.capabilities.is_software_rasterizer,
                    dmabuf_export = ctx.capabilities.supports_dmabuf_export,
                    drm_modifier = ctx.capabilities.supports_drm_format_modifier,
                    drm_modifier_count = ctx.drm_format_modifiers.len(),
                    drm_node_match = ctx.capabilities.supports_drm_node_match,
                    explicit_sync = ctx.capabilities.supports_explicit_sync,
                    external_fence_export = ctx.capabilities.supports_external_fence_export,
                    "initialized VulkanHostContext via Rune direct Vulkan backend"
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
        })
    }

    pub fn new_headless_fallback() -> Result<Self, GpuError> {
        with_vulkan_init_lock(|| Self::try_init_headless_fallback_locked(None))
    }

    #[must_use]
    pub const fn gpu(&self) -> &Gpu {
        self.gpu.as_ref().expect("live VulkanHostContext")
    }

    #[must_use]
    pub const fn wgpu_instance(&self) -> &wgpu::Instance {
        &self.gpu().instance
    }

    #[must_use]
    pub const fn device(&self) -> &wgpu::Device {
        &self.gpu().device
    }

    #[must_use]
    pub const fn queue(&self) -> &wgpu::Queue {
        &self.gpu().queue
    }

    #[must_use]
    pub const fn adapter(&self) -> &wgpu::Adapter {
        &self.gpu().adapter
    }

    #[must_use]
    pub fn drm_format_modifiers(&self) -> &[DrmFormatModifier] {
        &self.drm_format_modifiers
    }

    #[must_use]
    pub fn capture_format_modifiers(&self) -> &[CaptureFormatModifier] {
        &self.capture_format_modifiers
    }

    #[must_use]
    pub fn capture_dmabuf_formats_for_size(&self, size: (u32, u32)) -> Vec<CaptureDmabufFormat> {
        crate::capture_readback::capture_dmabuf_formats_from_storage_modifiers(
            &self.capture_format_modifiers,
            self.capabilities.supports_dmabuf_export,
            Some(size),
        )
    }

    #[must_use]
    pub fn query_transfer_features(&self, fourcc: u32, modifier: u64) -> TransferFormatFeatures {
        let Some(interop) = self.interop() else {
            return TransferFormatFeatures::default();
        };
        let Some(info) = crate::format_table::fourcc_to_client_format(fourcc) else {
            return TransferFormatFeatures::default();
        };
        modifiers::query_transfer_format_features(
            interop.instance(),
            interop.physical_device(),
            (info.vk_format, modifier),
            self.capabilities.supports_drm_format_modifier,
        )
    }

    #[must_use]
    pub fn capture_dmabuf_formats(&self) -> Vec<CaptureDmabufFormat> {
        capture_dmabuf_formats_from_modifiers(
            &self.drm_format_modifiers,
            self.capabilities.supports_dmabuf_export,
        )
    }

    #[must_use]
    pub const fn preferred_drm_node(&self) -> Option<DrmNodeId> {
        self.preferred_drm_node
    }

    #[must_use]
    pub const fn capabilities(&self) -> &VulkanHostCapabilities {
        &self.capabilities
    }

    #[must_use]
    pub const fn supports_dmabuf_export(&self) -> bool {
        self.capabilities.supports_dmabuf_export
    }

    #[must_use]
    pub const fn supports_explicit_sync(&self) -> bool {
        self.capabilities.supports_explicit_sync
    }

    #[must_use]
    pub const fn supports_external_fence_export(&self) -> bool {
        self.capabilities.supports_external_fence_export
    }

    #[must_use]
    pub const fn supports_drm_node_match(&self) -> bool {
        self.capabilities.supports_drm_node_match
    }

    #[must_use]
    pub const fn interop(&self) -> Option<&VulkanInteropHandles> {
        self.interop.as_ref()
    }

    #[must_use]
    pub fn gpu_lost(&self) -> bool {
        self.forced_lost.load(Ordering::Acquire)
            || self.gpu().is_lost()
            || self.device().is_hardware_lost()
    }

    pub fn mark_lost(&self) {
        self.forced_lost.store(true, Ordering::Release);
    }

    pub fn recreate(&mut self) -> Result<(), GpuError> {
        let replacement = Self::new_for_drm_node(self.preferred_drm_node)?;
        // Drop the old context outside `new_for_drm_node`'s lock so `Drop` acquires
        // `with_vulkan_init_lock` exactly once without re-entry.
        let old = std::mem::replace(self, replacement);
        drop(old);
        Ok(())
    }

    fn try_init_headless_fallback_locked(target_node: Option<DrmNodeId>) -> Result<Self, GpuError> {
        init::ensure_wgsl_compiler_registered();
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
            supports_external_fence_export: false,
            supports_drm_node_match: false,
            compositor_queue_priority: CompositorQueuePriority::Medium,
        };
        Ok(Self {
            interop: None,
            gpu: Some(gpu),
            capabilities,
            drm_format_modifiers: Vec::new(),
            capture_format_modifiers: Vec::new(),
            preferred_drm_node: target_node,
            forced_lost: AtomicBool::new(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DrmNodeId, VulkanHostContext};
    use crate::wgpu;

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
        assert_eq!(
            ctx.supports_external_fence_export(),
            ctx.capabilities().supports_external_fence_export
        );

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
        assert!(!headless.supports_external_fence_export());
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
