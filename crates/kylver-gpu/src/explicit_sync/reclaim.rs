// SPDX-License-Identifier: MIT

use super::{
    BatchCompletion, ExplicitSyncPool, ReclaimReport, VulkanHostContext, VulkanSyncBackend,
};
use ash::vk;
use std::time::Duration;
use tracing::warn;

impl ExplicitSyncPool {
    /// Like [`Self::reclaim_completed`], returning a [`ReclaimReport`] detailing how many
    /// semaphores and batches were retired and whether non-blocking
    /// `wgpu::Device::poll(wgpu::PollType::Poll)` executed (allowing callers such as DRM render
    /// ticks to avoid redundant double-polling in the same frame).
    pub fn reclaim_completed_with_report(&mut self, ctx: &VulkanHostContext) -> ReclaimReport {
        let gpu_lost = ctx.gpu_lost();

        // Always execute one non-blocking `wgpu::Device::poll(PollType::Poll)` when the device is
        // live so `wgpu-core` retires completed submissions and frees deferred resource drops even
        // when `in_flight_batches` is empty or only contains `VulkanFence` / `ExportedFencePair`.
        let (polled_wgpu, queue_empty) = if gpu_lost {
            (false, false)
        } else {
            let empty = match ctx.device().poll(wgpu::PollType::Poll) {
                Ok(wgpu::PollStatus::QueueEmpty) => true,
                Ok(_) => false,
                Err(err) => {
                    warn!(error = %err, "non-blocking wgpu poll failed during explicit sync reclaim");
                    false
                }
            };
            (true, empty)
        };

        if self.tracker.in_flight_batches.is_empty() {
            return ReclaimReport {
                reclaimed_semaphores: 0,
                retired_batches: 0,
                polled_wgpu,
            };
        }

        // Retry attaching a companion completion fence to any unfenced exported fence so it can
        // complete non-blockingly without relying on `wgpu::PollStatus::QueueEmpty`.
        if !gpu_lost {
            self.retry_companion_fences(ctx);
        }
        let backend = self.backend.as_ref();
        let live_ctx = (!gpu_lost).then_some(ctx);
        let outcome = self
            .tracker
            .reclaim_where(|completion| completion.is_complete(live_ctx, backend, queue_empty));
        let retired_batches = outcome.completions.len();

        if let Some(backend) = self.backend.as_mut() {
            for slot_idx in outcome.vacated_slot_indices {
                backend.destroy_slot(slot_idx);
            }
            for completion in outcome.completions {
                backend.recycle_batch(completion);
            }
        }

        ReclaimReport {
            reclaimed_semaphores: outcome.reclaimed_to_idle,
            retired_batches,
            polled_wgpu,
        }
    }

    fn retry_companion_fences(&mut self, ctx: &VulkanHostContext) {
        let Some(interop) = ctx.interop() else {
            return;
        };
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        for batch in &mut self.tracker.in_flight_batches {
            let BatchCompletion::ExportedFenceUnfenced(exported) = batch.completion else {
                continue;
            };
            let completion = match backend.acquire_completion_fence() {
                Ok(fence) => fence,
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to allocate companion completion fence during reclaim retry"
                    );
                    break;
                }
            };
            if let Err(err) = backend.queue_submit(interop.raw_queue(), &[], completion) {
                backend.idle_fences.push(completion);
                warn!(
                    error = %err,
                    "retry of companion completion fence submit failed; keeping exported fence deferred"
                );
            } else {
                batch.completion = BatchCompletion::ExportedFencePair {
                    exported,
                    completion,
                };
            }
        }
    }
}

impl VulkanSyncBackend {
    fn recycle_batch(&mut self, completion: BatchCompletion) {
        match completion {
            BatchCompletion::Immediate
            | BatchCompletion::WgpuSubmission(_)
            | BatchCompletion::ExportedFenceUnfenced(_)
            | BatchCompletion::Unfenced => {}
            BatchCompletion::VulkanFence(fence) => {
                self.recycle_completion_fence(fence);
            }
            BatchCompletion::ExportedFencePair {
                exported,
                completion,
            } => {
                self.recycle_exportable_fence(exported);
                self.recycle_completion_fence(completion);
            }
        }
    }
}

impl BatchCompletion {
    fn is_complete(
        &self,
        live_ctx: Option<&VulkanHostContext>,
        backend_ref: Option<&VulkanSyncBackend>,
        queue_empty: bool,
    ) -> bool {
        match self {
            BatchCompletion::Immediate => true,
            BatchCompletion::VulkanFence(fence) => backend_ref
                .map(|backend| poll_fence_nonblocking(backend, *fence))
                .unwrap_or(true),
            BatchCompletion::ExportedFencePair { completion, .. } => backend_ref
                .map(|backend| poll_fence_nonblocking(backend, *completion))
                .unwrap_or(true),
            BatchCompletion::ExportedFenceUnfenced(_) | BatchCompletion::Unfenced => false,
            BatchCompletion::WgpuSubmission(submission_idx) => {
                queue_empty
                    || live_ctx.is_some_and(|ctx| {
                        poll_wgpu_submission_nonblocking(ctx.device(), submission_idx)
                    })
            }
        }
    }
}

/// Checks whether a pooled Vulkan fence has signaled without blocking.
fn poll_fence_nonblocking(backend: &VulkanSyncBackend, fence: vk::Fence) -> bool {
    match backend.is_fence_signaled(fence) {
        Ok(signaled) => signaled,
        Err(err) => {
            warn!(error = %err, "vkGetFenceStatus failed during non-blocking explicit sync poll");
            false
        }
    }
}

/// Checks whether a specific [`wgpu::SubmissionIndex`] has completed without blocking.
pub(super) fn poll_wgpu_submission_nonblocking(
    device: &wgpu::Device,
    submission_idx: &wgpu::SubmissionIndex,
) -> bool {
    match device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission_idx.clone()),
        timeout: Some(Duration::ZERO),
    }) {
        Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => true,
        Ok(wgpu::PollStatus::Poll) | Err(wgpu::PollError::Timeout) => false,
        Err(err) => {
            warn!(
                error = %err,
                "non-blocking wgpu submission poll returned error during explicit sync reclaim"
            );
            false
        }
    }
}
