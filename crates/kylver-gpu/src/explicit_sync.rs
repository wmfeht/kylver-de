// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};

use ash::vk;
use tracing::{debug, warn};

use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::error::GpuError;

mod backend;
mod reclaim;
mod submission;
mod tracker;

use submission::{SyncBatch, stage_wgpu_queue_semaphores, submit_plain};
use tracker::{AcquireOutcome, InFlightBatch, SemaphorePoolTracker, SlotToken};

pub const DEFAULT_MAX_SYNC_POOL_SIZE: usize = 64;

const ACQUIRE_WAIT_STAGE_MASK: vk::PipelineStageFlags = vk::PipelineStageFlags::from_raw(
    vk::PipelineStageFlags::FRAGMENT_SHADER.as_raw()
        | vk::PipelineStageFlags::COMPUTE_SHADER.as_raw()
        | vk::PipelineStageFlags::TRANSFER.as_raw(),
);

const WGPU_ACQUIRE_WAIT_STAGE_MASK: vk::PipelineStageFlags = vk::PipelineStageFlags::TOP_OF_PIPE;

const TEARDOWN_FENCE_WAIT_TIMEOUT_NS: u64 = 1_000_000_000;

static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncMode {
    ExplicitSync,
    ImplicitFallback,
}

impl SyncMode {
    #[must_use]
    pub const fn is_explicit(self) -> bool {
        matches!(self, Self::ExplicitSync)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncPoolStats {
    pub mode: SyncMode,
    pub idle_semaphores: usize,
    pub in_flight_semaphores: usize,
    pub total_allocated: usize,
    pub max_pool_size: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReclaimReport {
    pub reclaimed_semaphores: usize,
    pub retired_batches: usize,
    pub polled_wgpu: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportedSyncFd {
    AlreadySignaled,
    Fd(i32),
}

fn classify_exported_sync_fd(raw_fd: i32, op_name: &str) -> Result<ExportedSyncFd, GpuError> {
    if raw_fd == -1 {
        Ok(ExportedSyncFd::AlreadySignaled)
    } else if raw_fd < -1 {
        Err(GpuError::SyncObj(format!(
            "{op_name} returned invalid fd {raw_fd}"
        )))
    } else {
        Ok(ExportedSyncFd::Fd(raw_fd))
    }
}

#[derive(Debug)]
pub struct AcquireSyncHandle {
    token: Option<SlotToken>,
    semaphore: Option<vk::Semaphore>,
}

impl AcquireSyncHandle {
    const fn noop() -> Self {
        Self {
            token: None,
            semaphore: None,
        }
    }

    #[must_use]
    pub const fn is_noop(&self) -> bool {
        self.semaphore.is_none()
    }

    #[must_use]
    pub const fn raw_semaphore(&self) -> Option<vk::Semaphore> {
        self.semaphore
    }
}

#[derive(Debug)]
pub struct ReleaseSyncHandle {
    token: Option<SlotToken>,
    semaphore: Option<vk::Semaphore>,
}

impl ReleaseSyncHandle {
    const fn noop() -> Self {
        Self {
            token: None,
            semaphore: None,
        }
    }

    #[must_use]
    pub const fn is_noop(&self) -> bool {
        self.semaphore.is_none()
    }

    #[must_use]
    pub const fn raw_semaphore(&self) -> Option<vk::Semaphore> {
        self.semaphore
    }
}

#[derive(Debug)]
pub struct WgpuSyncSubmitResult {
    pub submission: wgpu::SubmissionIndex,
    pub release_sync_fd: Option<OwnedFd>,
}

enum BatchCompletion {
    Immediate,
    VulkanFence(vk::Fence),
    WgpuSubmission(wgpu::SubmissionIndex),
    ExportedFencePair {
        exported: vk::Fence,
        completion: vk::Fence,
    },
    ExportedFenceUnfenced(vk::Fence),
    Unfenced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeardownMode {
    DrainAndDestroy,
    GpuLostNonBlocking,
}

struct VulkanSyncBackend {
    device: ash::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    ext_fence_fd: ash::khr::external_fence_fd::Device,
    supports_fence_sync_fd_export: bool,
    semaphores: Vec<Option<vk::Semaphore>>,
    idle_fences: Vec<vk::Fence>,
    idle_exportable_fences: Vec<vk::Fence>,
}

pub struct ExplicitSyncPool {
    mode: SyncMode,
    tracker: SemaphorePoolTracker<BatchCompletion>,
    backend: Option<VulkanSyncBackend>,
}

impl std::fmt::Debug for ExplicitSyncPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stats = self.stats();
        f.debug_struct("ExplicitSyncPool")
            .field("mode", &stats.mode)
            .field("idle_semaphores", &stats.idle_semaphores)
            .field("in_flight_semaphores", &stats.in_flight_semaphores)
            .field("total_allocated", &stats.total_allocated)
            .field("max_pool_size", &stats.max_pool_size)
            .finish_non_exhaustive()
    }
}

impl ExplicitSyncPool {
    #[must_use]
    pub fn new(ctx: &VulkanHostContext) -> Self {
        Self::with_max_pool_size(ctx, DEFAULT_MAX_SYNC_POOL_SIZE)
    }

    #[must_use]
    pub fn with_max_pool_size(ctx: &VulkanHostContext, max_pool_size: usize) -> Self {
        let pool_id = NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed);
        let (mode, backend) = init_backend_for_context(ctx);
        debug!(
            pool_id,
            ?mode,
            max_pool_size,
            adapter = %ctx.capabilities().adapter_name,
            "initialized ExplicitSyncPool"
        );
        Self {
            mode,
            tracker: SemaphorePoolTracker::new(pool_id, max_pool_size),
            backend,
        }
    }

    #[must_use]
    pub const fn mode(&self) -> SyncMode {
        self.mode
    }

    #[must_use]
    pub const fn is_explicit(&self) -> bool {
        self.mode.is_explicit()
    }

    #[must_use]
    pub fn supports_fence_sync_fd_export(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.supports_fence_sync_fd_export)
    }

    #[must_use]
    pub fn stats(&self) -> SyncPoolStats {
        SyncPoolStats {
            mode: self.mode,
            idle_semaphores: self.tracker.idle_count(),
            in_flight_semaphores: self.tracker.in_flight_count(),
            total_allocated: self.tracker.total_allocated(),
            max_pool_size: self.tracker.max_pool_size(),
        }
    }

    #[must_use]
    pub fn in_flight_batch_count(&self) -> usize {
        self.tracker.in_flight_batches.len()
    }

    pub fn import_acquire_sync_fd(&mut self, fd: OwnedFd) -> Result<AcquireSyncHandle, GpuError> {
        if self.mode != SyncMode::ExplicitSync {
            drop(fd);
            return Ok(AcquireSyncHandle::noop());
        }

        self.import_acquire_with(|backend, semaphore| backend.import_sync_fd(semaphore, fd))
    }

    fn import_acquire_with(
        &mut self,
        import: impl FnOnce(&VulkanSyncBackend, vk::Semaphore) -> Result<(), GpuError>,
    ) -> Result<AcquireSyncHandle, GpuError> {
        let (token, semaphore) = self.acquire_semaphore_slot()?;
        let import_result = match self.backend.as_ref() {
            Some(backend) => import(backend, semaphore),
            None => Err(GpuError::SyncObj(
                "explicit sync Vulkan backend is not initialized".to_owned(),
            )),
        };

        if let Err(err) = import_result {
            // `vkImportSemaphoreFdKHR` failed so the semaphore's permanent payload is untouched
            // and still clean/unsignaled; return it to the idle pool for reuse.
            let _ = self.tracker.return_to_idle(token);
            return Err(err);
        }

        Ok(AcquireSyncHandle {
            token: Some(token),
            semaphore: Some(semaphore),
        })
    }

    pub fn prepare_release_sync(&mut self) -> Result<ReleaseSyncHandle, GpuError> {
        if self.mode != SyncMode::ExplicitSync {
            return Ok(ReleaseSyncHandle::noop());
        }

        let (token, semaphore) = self.acquire_semaphore_slot()?;
        Ok(ReleaseSyncHandle {
            token: Some(token),
            semaphore: Some(semaphore),
        })
    }

    pub fn submit_wait_and_signal_batch(
        &mut self,
        ctx: &VulkanHostContext,
        waits: &[AcquireSyncHandle],
        signal: Option<&ReleaseSyncHandle>,
    ) -> Result<Option<OwnedFd>, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if self.mode != SyncMode::ExplicitSync {
            return Ok(None);
        }

        let interop = ctx.interop().ok_or_else(|| {
            GpuError::SyncObj("Vulkan interop handles unavailable for explicit sync".to_owned())
        })?;

        let SyncBatch {
            tokens,
            wait_sems,
            signal: signal_entry,
        } = self.validate_batch(waits, signal)?;
        if wait_sems.is_empty() && signal_entry.is_none() {
            return Ok(None);
        }

        let wait_stages = vec![ACQUIRE_WAIT_STAGE_MASK; wait_sems.len()];
        let signal_sem = signal_entry.map(|(_, sem)| sem);
        let signal_slice = signal_sem.as_slice();

        let Some(backend) = self.backend.as_mut() else {
            return Ok(None);
        };
        let fence = backend.acquire_completion_fence()?;

        let submit_info = vk::SubmitInfo::default()
            .wait_semaphores(&wait_sems)
            .wait_dst_stage_mask(&wait_stages)
            .signal_semaphores(signal_slice);

        if let Err(err) = backend.queue_submit(interop.raw_queue(), &[submit_info], fence) {
            // Submission failed; the fence was not submitted and can return to the idle pool.
            backend.idle_fences.push(fence);
            return Err(err);
        }

        // Track immediately after `vkQueueSubmit` succeeds so the fence and semaphores are
        // guaranteed to remain in-flight even if `vkGetSemaphoreFdKHR` fails below.
        let _ = self
            .tracker
            .mark_in_flight(&tokens, BatchCompletion::VulkanFence(fence));

        self.export_signal(signal_entry)
    }

    pub fn submit_wgpu_with_sync<I>(
        &mut self,
        ctx: &VulkanHostContext,
        command_buffers: I,
        waits: Vec<AcquireSyncHandle>,
        signal: Option<ReleaseSyncHandle>,
    ) -> Result<WgpuSyncSubmitResult, GpuError>
    where
        I: IntoIterator<Item = wgpu::CommandBuffer>,
    {
        if ctx.gpu_lost() {
            self.cancel_handles(waits, signal);
            return Err(GpuError::DeviceLost);
        }
        if !self.is_explicit() {
            return Ok(submit_plain(ctx, command_buffers));
        }
        let batch = match self.validate_batch(&waits, signal.as_ref()) {
            Ok(batch) => batch,
            Err(err) => {
                self.cancel_handles(waits, signal);
                return Err(err);
            }
        };
        if batch.tokens.is_empty() {
            return Ok(submit_plain(ctx, command_buffers));
        }
        if !stage_wgpu_queue_semaphores(ctx.queue(), &batch.wait_sems, batch.signal_sem()) {
            // Non-Vulkan HAL: bracket the wgpu submission with raw queue submits.
            if !batch.wait_sems.is_empty()
                && let Err(err) = self.submit_wait_and_signal_batch(ctx, &waits, None)
            {
                self.cancel_handles(waits, signal);
                return Err(err);
            }
            let submission = ctx.queue().submit(command_buffers);
            let release_sync_fd = self.submit_raw_signal(ctx, signal)?;
            return Ok(WgpuSyncSubmitResult {
                submission,
                release_sync_fd,
            });
        }
        self.submit_staged(ctx, command_buffers, &batch)
    }

    pub fn export_fence_sync_fd(
        &mut self,
        ctx: &VulkanHostContext,
    ) -> Result<Option<OwnedFd>, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if self.mode != SyncMode::ExplicitSync {
            return Ok(None);
        }

        let interop = ctx.interop().ok_or_else(|| {
            GpuError::SyncObj("Vulkan interop handles unavailable for fence export".to_owned())
        })?;
        let Some(backend) = self.backend.as_mut() else {
            return Ok(None);
        };
        if !backend.supports_fence_sync_fd_export {
            return Err(GpuError::SyncObj(
                "Vulkan physical device does not support SYNC_FD fence export".to_owned(),
            ));
        }

        let export_fence = backend.acquire_exportable_fence()?;
        let completion_fence = match backend.acquire_completion_fence() {
            Ok(fence) => fence,
            Err(err) => {
                backend.idle_exportable_fences.push(export_fence);
                return Err(err);
            }
        };

        if let Err(err) = backend.queue_submit(interop.raw_queue(), &[], export_fence) {
            backend.idle_exportable_fences.push(export_fence);
            backend.idle_fences.push(completion_fence);
            return Err(err);
        }

        // Export `SYNC_FD` immediately after queue submission (copy transference resets
        // `export_fence`'s payload, so we track completion with `completion_fence`).
        let exported_res = backend.export_fence_sync_fd(export_fence);

        // Submit companion completion fence on the same FIFO queue so we know when `export_fence`
        // is safe to reuse or destroy. If this fails, hold `export_fence` as unfenced (never
        // relying on `wgpu::PollStatus::QueueEmpty`) and retry on `reclaim_completed` or drain on
        // teardown.
        if let Err(err) = backend.queue_submit(interop.raw_queue(), &[], completion_fence) {
            warn!(
                error = %err,
                "companion completion fence submit failed; deferring exported fence reclamation"
            );
            backend.idle_fences.push(completion_fence);
            self.tracker
                .push_auxiliary_batch(BatchCompletion::ExportedFenceUnfenced(export_fence));
        } else {
            self.tracker
                .push_auxiliary_batch(BatchCompletion::ExportedFencePair {
                    exported: export_fence,
                    completion: completion_fence,
                });
        }

        exported_res
    }

    pub fn retire_in_flight(
        &mut self,
        waits: Vec<AcquireSyncHandle>,
        signal: Option<ReleaseSyncHandle>,
        submission: Option<wgpu::SubmissionIndex>,
    ) {
        if self.mode != SyncMode::ExplicitSync {
            return;
        }

        let mut tokens = Vec::with_capacity(waits.len() + usize::from(signal.is_some()));
        for handle in waits {
            if let Some(token) = handle
                .token
                .filter(|&token| self.tracker.is_acquired(token))
            {
                tokens.push(token);
            }
        }
        if let Some(token) = signal
            .and_then(|handle| handle.token)
            .filter(|&token| self.tracker.is_acquired(token))
        {
            tokens.push(token);
        }

        if tokens.is_empty() {
            return;
        }

        let completion = match submission {
            Some(idx) => BatchCompletion::WgpuSubmission(idx),
            None => BatchCompletion::Immediate,
        };
        let _ = self.tracker.mark_in_flight(&tokens, completion);
    }

    pub fn cancel_acquire(&mut self, handle: AcquireSyncHandle) {
        if let Some(token) = handle.token {
            self.cancel_acquire_token(token);
        }
    }

    fn cancel_acquire_token(&mut self, token: SlotToken) {
        if self.tracker.vacate_acquired(token)
            && let Some(backend) = self.backend.as_mut()
        {
            backend.destroy_slot(token.index);
        }
    }

    pub fn cancel_release(&mut self, handle: ReleaseSyncHandle) {
        if let Some(token) = handle.token {
            self.cancel_release_token(token);
        }
    }

    fn cancel_release_token(&mut self, token: SlotToken) {
        let _ = self.tracker.return_to_idle(token);
    }

    pub fn reclaim_completed(&mut self, ctx: &VulkanHostContext) -> usize {
        self.reclaim_completed_with_report(ctx).reclaimed_semaphores
    }

    pub fn reset_for_gpu_lost(&mut self) {
        self.teardown(TeardownMode::GpuLostNonBlocking);
    }

    pub fn destroy(&mut self) {
        self.teardown(TeardownMode::DrainAndDestroy);
    }

    fn teardown(&mut self, mode: TeardownMode) {
        let (non_in_flight_slots, in_flight_batches) = self.tracker.drain_for_teardown();
        if let Some(mut backend) = self.backend.take() {
            backend.destroy_all(non_in_flight_slots, &in_flight_batches, mode);
            // Release submission markers before dropping the Vulkan backend.
            drop(in_flight_batches);
        }
        self.mode = SyncMode::ImplicitFallback;
    }

    fn acquire_semaphore_slot(&mut self) -> Result<(SlotToken, vk::Semaphore), GpuError> {
        let outcome = self.tracker.acquire()?;
        let Some(backend) = self.backend.as_mut() else {
            match outcome {
                AcquireOutcome::Reused(token) => {
                    let _ = self.tracker.return_to_idle(token);
                }
                AcquireOutcome::AllocateNew {
                    token,
                    reused_vacant_index,
                } => {
                    self.tracker.rollback_new(token, reused_vacant_index);
                }
            }
            return Err(GpuError::SyncObj(
                "explicit sync Vulkan backend is not initialized".to_owned(),
            ));
        };

        match outcome {
            AcquireOutcome::Reused(token) => {
                let sem = backend
                    .semaphores
                    .get(token.index)
                    .and_then(|entry| *entry)
                    .ok_or_else(|| {
                        GpuError::SyncObj(format!(
                            "internal pool invariant violated: idle slot {} has no VkSemaphore",
                            token.index
                        ))
                    })?;
                Ok((token, sem))
            }
            AcquireOutcome::AllocateNew {
                token,
                reused_vacant_index,
            } => match backend.create_exportable_semaphore() {
                Ok(sem) => {
                    if token.index == backend.semaphores.len() {
                        backend.semaphores.push(Some(sem));
                    } else {
                        backend.semaphores[token.index] = Some(sem);
                    }
                    Ok((token, sem))
                }
                Err(err) => {
                    self.tracker.rollback_new(token, reused_vacant_index);
                    Err(err)
                }
            },
        }
    }
}

impl Drop for ExplicitSyncPool {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn init_backend_for_context(ctx: &VulkanHostContext) -> (SyncMode, Option<VulkanSyncBackend>) {
    if !ctx.supports_explicit_sync() {
        return (SyncMode::ImplicitFallback, None);
    }
    let Some(interop) = ctx.interop() else {
        return (SyncMode::ImplicitFallback, None);
    };

    let (sem_import_export, fence_export) = probe_sync_fd_capabilities(ctx.adapter(), interop);
    if !sem_import_export {
        warn!(
            adapter = %ctx.capabilities().adapter_name,
            "Vulkan device enables external semaphore extensions but lacks SYNC_FD import/export; using ImplicitFallback"
        );
        return (SyncMode::ImplicitFallback, None);
    }

    let device = interop.device().clone();
    let ext_sem_fd = ash::khr::external_semaphore_fd::Device::new(interop.instance(), &device);
    let ext_fence_fd = ash::khr::external_fence_fd::Device::new(interop.instance(), &device);

    (
        SyncMode::ExplicitSync,
        Some(VulkanSyncBackend {
            device,
            ext_sem_fd,
            ext_fence_fd,
            supports_fence_sync_fd_export: fence_export,
            semaphores: Vec::new(),
            idle_fences: Vec::new(),
            idle_exportable_fences: Vec::new(),
        }),
    )
}

#[expect(
    unsafe_code,
    reason = "probing Vulkan 1.1 SYNC_FD external semaphore/fence capabilities requires unsafe adapter.as_hal and vkGetPhysicalDeviceExternalSemaphoreProperties / vkGetPhysicalDeviceExternalFenceProperties"
)]
fn probe_sync_fd_capabilities(
    adapter: &wgpu::Adapter,
    interop: &VulkanInteropHandles,
) -> (bool, bool) {
    // SAFETY: `adapter` is alive for the duration of this guard and belongs to `VulkanHostContext`.
    let Some(hal_adapter_guard) = (unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }) else {
        return (false, false);
    };
    let hal_adapter: &wgpu_hal::vulkan::Adapter = &hal_adapter_guard;
    let instance_version = hal_adapter.shared_instance().instance_api_version();
    let device_version = hal_adapter
        .physical_device_capabilities()
        .properties()
        .api_version;
    drop(hal_adapter_guard);

    if instance_version < vk::API_VERSION_1_1 || device_version < vk::API_VERSION_1_1 {
        return (false, false);
    }

    let instance = interop.instance();
    let physical_device = interop.physical_device();

    let sem_info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
    let mut sem_props = vk::ExternalSemaphoreProperties::default();
    // SAFETY: Both Vulkan instance and physical device are verified >= 1.1 above, `instance` and
    // `physical_device` are live handles owned by `VulkanHostContext`, and `sem_info` / `sem_props`
    // have no dangling `pNext` pointers.
    unsafe {
        instance.get_physical_device_external_semaphore_properties(
            physical_device,
            &sem_info,
            &mut sem_props,
        );
    }
    let sem_ok = sem_props.external_semaphore_features.contains(
        vk::ExternalSemaphoreFeatureFlags::EXPORTABLE
            | vk::ExternalSemaphoreFeatureFlags::IMPORTABLE,
    );

    let fence_info = vk::PhysicalDeviceExternalFenceInfo::default()
        .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
    let mut fence_props = vk::ExternalFenceProperties::default();
    // SAFETY: Both Vulkan instance and physical device are verified >= 1.1 above, `instance` and
    // `physical_device` are live handles owned by `VulkanHostContext`, and `fence_info` /
    // `fence_props` have no dangling `pNext` pointers.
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

#[cfg(test)]
mod tests;
