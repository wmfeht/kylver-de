// SPDX-License-Identifier: MIT

use super::{
    BatchCompletion, ExplicitSyncPool, ReclaimReport, VulkanHostContext, VulkanSyncBackend,
};
use crate::wgpu;
use ash::vk;
use std::time::Duration;
use tracing::warn;

impl ExplicitSyncPool {
    pub fn reclaim_completed_with_report(&mut self, ctx: &VulkanHostContext) -> ReclaimReport {
        let gpu_lost = ctx.gpu_lost();

        // Always execute one non-blocking `wgpu::Device::poll(PollType::Poll)` when the device is
        // live so Rune's Vulkan backend retires completed submissions and frees deferred resource
        // drops even when `in_flight_batches` is empty or only contains `VulkanFence` /
        // `ExportedFencePair`.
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
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        let mut unfenced_fences = Vec::new();
        for batch in &mut self.tracker.in_flight_batches {
            let BatchCompletion::ExportedFenceUnfenced(exported) = batch.completion else {
                continue;
            };
            match retry_single_companion_fence(ctx, backend, exported) {
                CompanionRetry::Paired(completion) => {
                    batch.completion = BatchCompletion::ExportedFencePair {
                        exported,
                        completion,
                    };
                }
                CompanionRetry::DeferredSubmitted(fence) => unfenced_fences.push(fence),
                CompanionRetry::DeferredUnsent => {}
                CompanionRetry::AllocFailed => break,
            }
        }
        for fence in unfenced_fences {
            self.tracker
                .push_auxiliary_batch(BatchCompletion::UnfencedFence(fence));
        }
    }
}

enum CompanionRetry {
    Paired(vk::Fence),
    DeferredSubmitted(vk::Fence),
    DeferredUnsent,
    AllocFailed,
}

fn acquire_companion_fence_for_retry(
    ctx: &VulkanHostContext,
    backend: &mut VulkanSyncBackend,
) -> Option<vk::Fence> {
    match backend.acquire_completion_fence() {
        Ok(fence) => Some(fence),
        Err(err) => {
            if matches!(err, crate::error::GpuError::DeviceLost) {
                ctx.mark_lost();
            }
            warn!(
                error = %err,
                "failed to allocate companion completion fence during reclaim retry"
            );
            None
        }
    }
}

fn retry_single_companion_fence(
    ctx: &VulkanHostContext,
    backend: &mut VulkanSyncBackend,
    _exported: vk::Fence,
) -> CompanionRetry {
    let Some(completion) = acquire_companion_fence_for_retry(ctx, backend) else {
        return CompanionRetry::AllocFailed;
    };
    let Err(err) = super::submission::submit_fence_only(ctx, completion) else {
        return CompanionRetry::Paired(completion);
    };
    if err.is_device_lost() {
        ctx.mark_lost();
    }
    warn!(
        error = %err,
        "retry of companion completion fence submit failed; keeping exported fence deferred"
    );
    if err.submitted() {
        CompanionRetry::DeferredSubmitted(completion)
    } else {
        backend.idle_fences.push(completion);
        CompanionRetry::DeferredUnsent
    }
}

impl VulkanSyncBackend {
    fn recycle_batch(&mut self, completion: BatchCompletion) {
        match completion {
            BatchCompletion::Immediate
            | BatchCompletion::WgpuSubmission(_)
            | BatchCompletion::ExportedFenceUnfenced(_)
            | BatchCompletion::UnfencedFence(_)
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
            BatchCompletion::ExportedFenceUnfenced(_)
            | BatchCompletion::UnfencedFence(_)
            | BatchCompletion::Unfenced => false,
            BatchCompletion::WgpuSubmission(submission_idx) => {
                queue_empty
                    || live_ctx.is_some_and(|ctx| {
                        poll_wgpu_submission_nonblocking(ctx.device(), submission_idx)
                    })
            }
        }
    }
}

fn poll_fence_nonblocking(backend: &VulkanSyncBackend, fence: vk::Fence) -> bool {
    match backend.is_fence_signaled(fence) {
        Ok(signaled) => signaled,
        Err(err) => {
            warn!(error = %err, "vkGetFenceStatus failed during non-blocking explicit sync poll");
            false
        }
    }
}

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
