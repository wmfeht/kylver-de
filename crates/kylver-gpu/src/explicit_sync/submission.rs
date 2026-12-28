// SPDX-License-Identifier: MIT

use std::fmt;
use std::os::fd::OwnedFd;

use ash::vk::{self, Handle};

use super::{
    AcquireSyncHandle, BatchCompletion, ExplicitSyncPool, GpuError, ReleaseSyncHandle, SlotToken,
    VulkanHostContext, WgpuSyncSubmitResult,
};
use crate::wgpu;

type Signal = (SlotToken, vk::Semaphore);

pub(super) struct SyncBatch {
    pub(super) tokens: Vec<SlotToken>,
    pub(super) wait_sems: Vec<vk::Semaphore>,
    pub(super) signal: Option<Signal>,
}

pub(super) struct FenceSubmitErr(wgpu::VkSubmitError);

impl FenceSubmitErr {
    pub(super) const fn is_device_lost(&self) -> bool {
        matches!(self.0, wgpu::VkSubmitError::DeviceLost { .. })
    }

    pub(super) const fn submitted(&self) -> bool {
        matches!(
            self.0,
            wgpu::VkSubmitError::DeviceLost { submitted: true }
                | wgpu::VkSubmitError::QueueSubmitFailed(_)
        )
    }

    pub(super) fn into_gpu_error(self, ctx: &VulkanHostContext) -> GpuError {
        match self.0 {
            wgpu::VkSubmitError::DeviceLost { .. } => {
                ctx.mark_lost();
                GpuError::DeviceLost
            }
            wgpu::VkSubmitError::PreSubmitRejected(msg) => {
                GpuError::SyncObj(format!("Vulkan fence submit rejected: {msg}"))
            }
            wgpu::VkSubmitError::QueueSubmitFailed(code) => {
                GpuError::SyncObj(format!("vkQueueSubmit (fence) failed with VkResult {code}"))
            }
        }
    }
}

impl fmt::Display for FenceSubmitErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[expect(
    unsafe_code,
    reason = "submitting an external VkFence through Rune's Queue::submit_with_vk_sync requires unsafe FFI"
)]
pub(super) fn submit_fence_only(
    ctx: &VulkanHostContext,
    fence: vk::Fence,
) -> Result<wgpu::SubmissionIndex, FenceSubmitErr> {
    // SAFETY: `fence` belongs to `ctx.device()`'s underlying `VkDevice`, is unsignaled, and stays
    // alive until completion or device-idle drain.
    unsafe {
        ctx.queue()
            .submit_with_vk_sync(std::iter::empty(), &[], &[], Some(fence.as_raw()))
    }
    .map_err(FenceSubmitErr)
}

impl ExplicitSyncPool {
    pub(super) fn validate_batch(
        &self,
        waits: &[AcquireSyncHandle],
        signal: Option<&ReleaseSyncHandle>,
    ) -> Result<SyncBatch, GpuError> {
        let mut wait_sems = Vec::with_capacity(waits.len());
        let mut tokens = Vec::with_capacity(waits.len() + usize::from(signal.is_some()));

        for handle in waits {
            let Some((token, sem)) = handle.token.zip(handle.semaphore) else {
                continue;
            };
            if !self.tracker.is_acquired(token) {
                return Err(GpuError::SyncObj(
                    "acquire sync handle is stale, cross-pool, or already submitted".to_owned(),
                ));
            }
            if tokens.contains(&token) {
                return Err(GpuError::SyncObj(
                    "duplicate acquire sync handle in batch".to_owned(),
                ));
            }
            tokens.push(token);
            wait_sems.push(sem);
        }

        let signal = signal.and_then(|handle| handle.token.zip(handle.semaphore));
        if let Some((token, _)) = signal {
            self.validate_signal(token, &tokens)?;
            tokens.push(token);
        }
        Ok(SyncBatch {
            tokens,
            wait_sems,
            signal,
        })
    }

    fn validate_signal(&self, token: SlotToken, waits: &[SlotToken]) -> Result<(), GpuError> {
        if !self.tracker.is_acquired(token) {
            return Err(GpuError::SyncObj(
                "release sync handle is stale, cross-pool, or already submitted".to_owned(),
            ));
        }
        if waits.contains(&token) {
            return Err(GpuError::SyncObj(
                "release sync handle collides with wait handle in batch".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn export_signal(
        &mut self,
        ctx: &VulkanHostContext,
        signal: Option<Signal>,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let Some((token, sem)) = signal else {
            return Ok(None);
        };
        let Some(backend) = self.backend.as_ref() else {
            return Ok(None);
        };
        // A failed export leaves the binary semaphore signaled. Never reuse it.
        backend.export_semaphore_sync_fd(sem).inspect_err(|err| {
            if matches!(err, GpuError::DeviceLost) {
                ctx.mark_lost();
            }
            self.tracker.mark_in_flight_slot_for_destruction(token);
        })
    }
}

pub(super) struct VkSyncSubmitRequest<'a> {
    pub(super) command_buffers: Vec<wgpu::CommandBuffer>,
    pub(super) batch: &'a SyncBatch,
    pub(super) wait_stage_mask: vk::PipelineStageFlags,
    pub(super) cancel_on_pre_submit_reject: bool,
}

struct SubmitFailure<'a> {
    batch: &'a SyncBatch,
    completion_fence: Option<vk::Fence>,
    err: wgpu::VkSubmitError,
    cancel_on_pre_submit_reject: bool,
}

impl ExplicitSyncPool {
    pub(super) fn cancel_handles(
        &mut self,
        waits: Vec<AcquireSyncHandle>,
        signal: Option<ReleaseSyncHandle>,
    ) {
        for handle in waits {
            self.cancel_acquire(handle);
        }
        if let Some(handle) = signal {
            self.cancel_release(handle);
        }
    }

    #[expect(
        unsafe_code,
        reason = "submitting explicit-sync external semaphores and completion fence via Rune's Queue::submit_with_vk_sync requires unsafe FFI"
    )]
    pub(super) fn submit_vk_sync_batch(
        &mut self,
        ctx: &VulkanHostContext,
        req: VkSyncSubmitRequest<'_>,
    ) -> Result<WgpuSyncSubmitResult, GpuError> {
        let VkSyncSubmitRequest {
            command_buffers,
            batch,
            wait_stage_mask,
            cancel_on_pre_submit_reject,
        } = req;
        if self.backend.is_none() {
            return Ok(submit_plain(ctx, command_buffers));
        }
        let completion_fence =
            self.acquire_batch_completion_fence(ctx, batch, cancel_on_pre_submit_reject)?;

        let ext_waits: Vec<wgpu::VkExternalWait> = batch
            .wait_sems
            .iter()
            .map(|&sem| wgpu::VkExternalWait {
                semaphore_raw: sem.as_raw(),
                value: None,
                stage_mask: wait_stage_mask.as_raw(),
            })
            .collect();
        let ext_signal = batch.signal.map(|(_, sem)| wgpu::VkExternalSignal {
            semaphore_raw: sem.as_raw(),
            value: None,
        });
        let fence_raw = completion_fence.map(Handle::as_raw);

        // SAFETY: All semaphores and optional `completion_fence` belong to `ctx.device()`'s
        // underlying `VkDevice`, obey Vulkan binary wait/signal/fence rules, and are retained in
        // `self.tracker` until GPU completion or queue-idle drain.
        let submit_res = unsafe {
            ctx.queue().submit_with_vk_sync(
                command_buffers,
                &ext_waits,
                ext_signal.as_slice(),
                fence_raw,
            )
        };

        match submit_res {
            Ok(submission) => {
                let completion = match completion_fence {
                    Some(fence) => BatchCompletion::VulkanFence(fence),
                    None => BatchCompletion::WgpuSubmission(submission.clone()),
                };
                let _ = self.tracker.mark_in_flight(&batch.tokens, completion);
                let release_sync_fd = self.export_signal(ctx, batch.signal)?;
                Ok(WgpuSyncSubmitResult {
                    submission,
                    release_sync_fd,
                })
            }
            Err(err) => Err(self.handle_submit_error(
                ctx,
                SubmitFailure {
                    batch,
                    completion_fence,
                    err,
                    cancel_on_pre_submit_reject,
                },
            )),
        }
    }

    fn acquire_batch_completion_fence(
        &mut self,
        ctx: &VulkanHostContext,
        batch: &SyncBatch,
        cancel_on_pre_submit_reject: bool,
    ) -> Result<Option<vk::Fence>, GpuError> {
        // On timeline-semaphore devices, sibling `pSignalSemaphores` are unordered with respect to
        // each other, whereas `vkQueueSubmit`'s fence parameter is strictly ordered after all
        // `pSignalSemaphores` (`VUID-vkDestroySemaphore-semaphore-05149`).
        let Some(backend) = self.backend.as_mut() else {
            return Ok(None);
        };
        if batch.signal.is_none() || !backend.uses_timeline_semaphore {
            return Ok(None);
        }
        match backend.acquire_completion_fence() {
            Ok(fence) => Ok(Some(fence)),
            Err(err) => {
                if matches!(err, GpuError::DeviceLost) {
                    ctx.mark_lost();
                }
                if cancel_on_pre_submit_reject {
                    self.cancel_batch_tokens(batch);
                }
                Err(err)
            }
        }
    }

    fn handle_submit_error(
        &mut self,
        ctx: &VulkanHostContext,
        failure: SubmitFailure<'_>,
    ) -> GpuError {
        let SubmitFailure {
            batch,
            completion_fence,
            err,
            cancel_on_pre_submit_reject,
        } = failure;
        match err {
            wgpu::VkSubmitError::PreSubmitRejected(msg) => {
                self.return_unused_fence(completion_fence);
                if cancel_on_pre_submit_reject {
                    self.cancel_batch_tokens(batch);
                }
                GpuError::SyncObj(format!("Vulkan submit rejected before submit: {msg}"))
            }
            wgpu::VkSubmitError::DeviceLost { submitted: false } => {
                ctx.mark_lost();
                self.return_unused_fence(completion_fence);
                if cancel_on_pre_submit_reject {
                    self.cancel_batch_tokens(batch);
                }
                GpuError::DeviceLost
            }
            wgpu::VkSubmitError::DeviceLost { submitted: true } => {
                ctx.mark_lost();
                self.track_failed_submitted_batch(batch, completion_fence);
                GpuError::DeviceLost
            }
            wgpu::VkSubmitError::QueueSubmitFailed(code) => {
                self.track_failed_submitted_batch(batch, completion_fence);
                GpuError::SyncObj(format!("vkQueueSubmit failed with VkResult {code}"))
            }
        }
    }

    fn return_unused_fence(&mut self, fence: Option<vk::Fence>) {
        if let (Some(fence), Some(backend)) = (fence, self.backend.as_mut()) {
            backend.idle_fences.push(fence);
        }
    }

    fn cancel_batch_tokens(&mut self, batch: &SyncBatch) {
        let signal_token = batch.signal.map(|(token, _)| token);
        for &token in &batch.tokens {
            if signal_token == Some(token) {
                self.cancel_release_token(token);
            } else {
                self.cancel_acquire_token(token);
            }
        }
    }

    fn track_failed_submitted_batch(
        &mut self,
        batch: &SyncBatch,
        completion_fence: Option<vk::Fence>,
    ) {
        let completion = match completion_fence {
            Some(fence) => BatchCompletion::UnfencedFence(fence),
            None => BatchCompletion::Unfenced,
        };
        let _ = self.tracker.mark_in_flight(&batch.tokens, completion);
        if let Some((token, _)) = batch.signal {
            self.tracker.mark_in_flight_slot_for_destruction(token);
        }
    }
}

pub(super) fn submit_plain(
    ctx: &VulkanHostContext,
    command_buffers: impl IntoIterator<Item = wgpu::CommandBuffer>,
) -> WgpuSyncSubmitResult {
    WgpuSyncSubmitResult {
        submission: ctx.queue().submit(command_buffers),
        release_sync_fd: None,
    }
}

pub(super) struct PendingHandlesGuard<'a> {
    pool: &'a mut ExplicitSyncPool,
    waits: Vec<AcquireSyncHandle>,
    signal: Option<ReleaseSyncHandle>,
    armed: bool,
}

impl<'a> PendingHandlesGuard<'a> {
    pub(super) const fn new(
        pool: &'a mut ExplicitSyncPool,
        waits: Vec<AcquireSyncHandle>,
        signal: Option<ReleaseSyncHandle>,
    ) -> Self {
        Self {
            pool,
            waits,
            signal,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingHandlesGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let waits = std::mem::take(&mut self.waits);
        let signal = self.signal.take();
        self.pool.cancel_handles(waits, signal);
    }
}
