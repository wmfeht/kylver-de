// SPDX-License-Identifier: MIT

use super::{
    AcquireSyncHandle, BatchCompletion, ExplicitSyncPool, GpuError, ReleaseSyncHandle, SlotToken,
    VulkanHostContext, WGPU_ACQUIRE_WAIT_STAGE_MASK, WgpuSyncSubmitResult,
};
use ash::vk;
use std::os::fd::OwnedFd;

type Signal = (SlotToken, vk::Semaphore);

/// Tokens follow wait order, with the optional signal token last.
pub(super) struct SyncBatch {
    pub(super) tokens: Vec<SlotToken>,
    pub(super) wait_sems: Vec<vk::Semaphore>,
    pub(super) signal: Option<Signal>,
}

impl SyncBatch {
    pub(super) fn signal_sem(&self) -> Option<vk::Semaphore> {
        self.signal.map(|(_, sem)| sem)
    }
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
        signal: Option<Signal>,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let Some((token, sem)) = signal else {
            return Ok(None);
        };
        let Some(backend) = self.backend.as_ref() else {
            return Ok(None);
        };
        // A failed export leaves the binary semaphore signaled. Never reuse it.
        backend.export_semaphore_sync_fd(sem).inspect_err(|_| {
            self.tracker.mark_in_flight_slot_for_destruction(token);
        })
    }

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

    pub(super) fn submit_staged(
        &mut self,
        ctx: &VulkanHostContext,
        command_buffers: impl IntoIterator<Item = wgpu::CommandBuffer>,
        batch: &SyncBatch,
    ) -> Result<WgpuSyncSubmitResult, GpuError> {
        let submission = {
            let mut guard = StagedQueueSemaphoresGuard::new(self, ctx.queue(), batch);
            let submission = ctx.queue().submit(command_buffers);
            guard.disarm();
            submission
        };
        let (consumed_signal, any_unconsumed) =
            self.finish_staged(ctx.queue(), batch, Some(&submission));
        if any_unconsumed {
            self.discard_signal(consumed_signal);
            return Err(if ctx.gpu_lost() {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(
                    "wgpu::Queue::submit did not consume staged explicit-sync semaphores"
                        .to_owned(),
                )
            });
        }

        if ctx.gpu_lost() {
            self.discard_signal(consumed_signal);
            return Err(GpuError::DeviceLost);
        }
        let release_sync_fd = self.export_signal(consumed_signal)?;
        Ok(WgpuSyncSubmitResult {
            submission,
            release_sync_fd,
        })
    }

    pub(super) fn submit_raw_signal(
        &mut self,
        ctx: &VulkanHostContext,
        signal: Option<ReleaseSyncHandle>,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let Some(handle) = signal else {
            return Ok(None);
        };
        self.submit_wait_and_signal_batch(ctx, &[], Some(&handle))
            .inspect_err(|_| self.cancel_release(handle))
    }

    fn discard_signal(&mut self, signal: Option<Signal>) {
        if let Some((token, _)) = signal {
            self.tracker.mark_in_flight_slot_for_destruction(token);
        }
    }

    /// Remove unconsumed semaphores before another submit. On unwind there is no submission
    /// index, so consumed handles must remain unfenced until device teardown.
    fn finish_staged(
        &mut self,
        queue: &wgpu::Queue,
        batch: &SyncBatch,
        submission: Option<&wgpu::SubmissionIndex>,
    ) -> (Option<Signal>, bool) {
        let (removed_waits, removed_signal) =
            remove_unconsumed_wgpu_queue_semaphores(queue, &batch.wait_sems, batch.signal_sem());
        let (mut consumed, mut any_unconsumed) = self.finish_waits(batch, removed_waits);
        let signal = match batch.signal {
            Some((token, _)) if removed_signal => {
                any_unconsumed = true;
                self.cancel_release_token(token);
                None
            }
            Some((token, _)) => {
                consumed.push(token);
                batch.signal
            }
            None => None,
        };
        self.track_consumed(&consumed, submission);
        (signal, any_unconsumed)
    }

    fn finish_waits(
        &mut self,
        batch: &SyncBatch,
        removed_waits: Vec<bool>,
    ) -> (Vec<SlotToken>, bool) {
        let mut consumed = Vec::with_capacity(batch.tokens.len());
        let mut any_unconsumed = false;
        for (&token, removed) in batch.tokens.iter().zip(removed_waits) {
            if removed {
                any_unconsumed = true;
                self.cancel_acquire_token(token);
            } else {
                consumed.push(token);
            }
        }
        (consumed, any_unconsumed)
    }

    fn track_consumed(
        &mut self,
        consumed: &[SlotToken],
        submission: Option<&wgpu::SubmissionIndex>,
    ) {
        if !consumed.is_empty() {
            let completion = match submission {
                Some(index) => BatchCompletion::WgpuSubmission(index.clone()),
                None => BatchCompletion::Unfenced,
            };
            self.tracker.mark_in_flight(consumed, completion);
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

/// RAII guard that removes any unconsumed staged semaphores from `wgpu_hal::vulkan::Queue` (and
/// cleans up their tracker state) if `wgpu::Queue::submit` or its `command_buffers` iterator
/// unwinds before normal post-submit cleanup runs.
pub(super) struct StagedQueueSemaphoresGuard<'a> {
    pool: &'a mut ExplicitSyncPool,
    queue: &'a wgpu::Queue,
    batch: &'a SyncBatch,
    armed: bool,
}

impl<'a> StagedQueueSemaphoresGuard<'a> {
    pub(super) const fn new(
        pool: &'a mut ExplicitSyncPool,
        queue: &'a wgpu::Queue,
        batch: &'a SyncBatch,
    ) -> Self {
        Self {
            pool,
            queue,
            batch,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagedQueueSemaphoresGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (signal, _) = self.pool.finish_staged(self.queue, self.batch, None);
        self.pool.discard_signal(signal);
    }
}

/// Stages binary Vulkan wait and optional signal semaphores directly onto `wgpu_hal::vulkan::Queue`
/// so the immediately following `wgpu::Queue::submit` executes them in the same `vkQueueSubmit`.
#[expect(
    unsafe_code,
    reason = "staging explicit-sync wait/signal semaphores onto wgpu_hal::vulkan::Queue requires unsafe wgpu::Queue::as_hal"
)]
pub(super) fn stage_wgpu_queue_semaphores(
    queue: &wgpu::Queue,
    wait_sems: &[vk::Semaphore],
    signal_sem: Option<vk::Semaphore>,
) -> bool {
    // SAFETY: `queue` is a live `wgpu::Queue` owned by `VulkanHostContext`; we never destroy
    // the underlying HAL queue and only call its mutex-protected semaphore staging methods.
    let Some(hal_queue) = (unsafe { queue.as_hal::<wgpu_hal::api::Vulkan>() }) else {
        return false;
    };
    for &sem in wait_sems {
        hal_queue.add_wait_semaphore(sem, None, WGPU_ACQUIRE_WAIT_STAGE_MASK);
    }
    if let Some(sem) = signal_sem {
        hal_queue.add_signal_semaphore(sem, None);
    }
    true
}

/// Removes any staged semaphores that were NOT consumed by the preceding `wgpu::Queue::submit`,
/// returning `(removed_waits, removed_signal)` where `true` indicates a semaphore remained queued
/// and was removed cleanly.
#[expect(
    unsafe_code,
    reason = "checking and removing unconsumed explicit-sync semaphores from wgpu_hal::vulkan::Queue requires unsafe wgpu::Queue::as_hal"
)]
pub(super) fn remove_unconsumed_wgpu_queue_semaphores(
    queue: &wgpu::Queue,
    wait_sems: &[vk::Semaphore],
    signal_sem: Option<vk::Semaphore>,
) -> (Vec<bool>, bool) {
    // SAFETY: `queue` is a live `wgpu::Queue` owned by `VulkanHostContext`; we never destroy
    // the underlying HAL queue and only call its mutex-protected semaphore removal methods.
    let Some(hal_queue) = (unsafe { queue.as_hal::<wgpu_hal::api::Vulkan>() }) else {
        return (vec![false; wait_sems.len()], false);
    };
    let removed_waits = wait_sems
        .iter()
        .map(|&sem| hal_queue.remove_wait_semaphore(sem))
        .collect();
    let removed_signal = signal_sem.is_some_and(|sem| hal_queue.remove_signal_semaphore(sem));
    (removed_waits, removed_signal)
}
