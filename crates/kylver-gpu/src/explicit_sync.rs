// SPDX-License-Identifier: MIT

use crate::wgpu;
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

use submission::submit_plain;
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
    UnfencedFence(vk::Fence),
    Unfenced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeardownMode {
    DrainAndDestroy,
    GpuLostNonBlocking,
}

struct VulkanSyncBackend {
    queue: wgpu::Queue,
    device: ash::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    ext_fence_fd: ash::khr::external_fence_fd::Device,
    uses_timeline_semaphore: bool,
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
        let batch = self.validate_batch(waits, signal)?;
        if batch.tokens.is_empty() {
            return Ok(None);
        }
        self.submit_vk_sync_batch(
            ctx,
            submission::VkSyncSubmitRequest {
                command_buffers: Vec::new(),
                batch: &batch,
                wait_stage_mask: ACQUIRE_WAIT_STAGE_MASK,
                cancel_on_pre_submit_reject: false,
            },
        )
        .map(|res| res.release_sync_fd)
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
        let cbs = {
            let mut guard = submission::PendingHandlesGuard::new(self, waits, signal);
            let collected: Vec<wgpu::CommandBuffer> = command_buffers.into_iter().collect();
            guard.disarm();
            collected
        };
        self.submit_vk_sync_batch(
            ctx,
            submission::VkSyncSubmitRequest {
                command_buffers: cbs,
                batch: &batch,
                wait_stage_mask: WGPU_ACQUIRE_WAIT_STAGE_MASK,
                cancel_on_pre_submit_reject: true,
            },
        )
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
        let Some((export_fence, completion_fence)) = self.acquire_export_fence_pair()? else {
            return Ok(None);
        };
        if let Err(err) = submission::submit_fence_only(ctx, export_fence) {
            self.recover_failed_export_fence(export_fence, completion_fence, err.submitted());
            return Err(err.into_gpu_error(ctx));
        }

        // Export `SYNC_FD` immediately after queue submission (copy transference resets
        // `export_fence`'s payload, so we track completion with `completion_fence`).
        let exported_res = self
            .backend
            .as_ref()
            .expect("explicit-sync backend checked in acquire_export_fence_pair")
            .export_fence_sync_fd(export_fence);
        if matches!(exported_res, Err(GpuError::DeviceLost)) {
            ctx.mark_lost();
        }

        self.submit_companion_completion_fence(ctx, export_fence, completion_fence);
        exported_res
    }

    fn acquire_export_fence_pair(&mut self) -> Result<Option<(vk::Fence, vk::Fence)>, GpuError> {
        let Some(backend) = self.backend.as_mut() else {
            return Ok(None);
        };
        if !backend.supports_fence_sync_fd_export || !backend.uses_timeline_semaphore {
            return Err(GpuError::SyncObj(
                "Vulkan device does not support SYNC_FD fence export".to_owned(),
            ));
        }
        let export_fence = backend.acquire_exportable_fence()?;
        match backend.acquire_completion_fence() {
            Ok(completion_fence) => Ok(Some((export_fence, completion_fence))),
            Err(err) => {
                backend.idle_exportable_fences.push(export_fence);
                Err(err)
            }
        }
    }

    fn recover_failed_export_fence(
        &mut self,
        export_fence: vk::Fence,
        completion_fence: vk::Fence,
        submitted: bool,
    ) {
        if let Some(backend) = self.backend.as_mut() {
            backend.idle_fences.push(completion_fence);
            if !submitted {
                backend.idle_exportable_fences.push(export_fence);
                return;
            }
        }
        self.tracker
            .push_auxiliary_batch(BatchCompletion::ExportedFenceUnfenced(export_fence));
    }

    fn submit_companion_completion_fence(
        &mut self,
        ctx: &VulkanHostContext,
        export_fence: vk::Fence,
        completion_fence: vk::Fence,
    ) {
        // Submit companion completion fence on the same FIFO queue so we know when `export_fence`
        // is safe to reuse or destroy.
        let Err(err) = submission::submit_fence_only(ctx, completion_fence) else {
            self.tracker
                .push_auxiliary_batch(BatchCompletion::ExportedFencePair {
                    exported: export_fence,
                    completion: completion_fence,
                });
            return;
        };
        warn!(
            error = %err,
            "companion completion fence submit failed; deferring exported fence reclamation"
        );
        if err.is_device_lost() {
            ctx.mark_lost();
        }
        if err.submitted() {
            self.tracker
                .push_auxiliary_batch(BatchCompletion::UnfencedFence(completion_fence));
        } else if let Some(backend) = self.backend.as_mut() {
            backend.idle_fences.push(completion_fence);
        }
        self.tracker
            .push_auxiliary_batch(BatchCompletion::ExportedFenceUnfenced(export_fence));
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

    let (sem_import_export, fence_export) = probe_sync_fd_capabilities(ctx, interop);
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
    let uses_timeline_semaphore = ctx.device().uses_timeline_semaphore();
    let supports_fence_sync_fd_export =
        fence_export && ctx.supports_external_fence_export() && uses_timeline_semaphore;

    (
        SyncMode::ExplicitSync,
        Some(VulkanSyncBackend {
            queue: ctx.queue().clone(),
            device,
            ext_sem_fd,
            ext_fence_fd,
            uses_timeline_semaphore,
            supports_fence_sync_fd_export,
            semaphores: Vec::new(),
            idle_fences: Vec::new(),
            idle_exportable_fences: Vec::new(),
        }),
    )
}

#[expect(
    unsafe_code,
    reason = "probing Vulkan 1.1 SYNC_FD external semaphore/fence capabilities requires unsafe vkGetPhysicalDeviceExternalSemaphoreProperties / vkGetPhysicalDeviceExternalFenceProperties"
)]
fn probe_sync_fd_capabilities(
    ctx: &VulkanHostContext,
    interop: &VulkanInteropHandles,
) -> (bool, bool) {
    let instance_version = ctx.device().instance_api_version();
    let device_version = ctx.device().raw_vk_device_api_version();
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
