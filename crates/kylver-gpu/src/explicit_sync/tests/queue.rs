// SPDX-License-Identifier: MIT

use super::super::reclaim::poll_wgpu_submission_nonblocking;
use super::super::submission::{
    StagedQueueSemaphoresGuard, SyncBatch, remove_unconsumed_wgpu_queue_semaphores,
    stage_wgpu_queue_semaphores,
};
use super::{ExplicitSyncPool, SlotToken, VulkanHostContext, dummy_fd};
use ash::vk;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(super) fn schedule_readback(
    ctx: &VulkanHostContext,
    buffer_label: &str,
    encoder_label: &str,
) -> (wgpu::Buffer, wgpu::SubmissionIndex, Arc<AtomicBool>) {
    let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some(buffer_label),
        size: 64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some(encoder_label),
        });
    let submission = ctx.queue().submit([enc.finish()]);

    let mapped = Arc::new(AtomicBool::new(false));
    let mapped_cb = Arc::clone(&mapped);
    staging
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |res| {
            if res.is_ok() {
                mapped_cb.store(true, Ordering::Release);
            }
        });
    (staging, submission, mapped)
}

pub(super) fn check_headless_retirement(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    // Exercise real non-blocking wgpu::SubmissionIndex polling on the headless context.
    let submission = ctx.queue().submit(std::iter::empty());
    let acquire_2 = pool
        .import_acquire_sync_fd(dummy_fd("kylver-sync-fallback-retire"))
        .expect("import_acquire_sync_fd 2");
    let release_2 = pool.prepare_release_sync().expect("prepare_release_sync 2");
    pool.retire_in_flight(vec![acquire_2], Some(release_2), Some(submission.clone()));
    assert_eq!(pool.reclaim_completed(ctx), 0);

    let mut completed = false;
    for _ in 0..100 {
        if poll_wgpu_submission_nonblocking(ctx.device(), &submission) {
            completed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        completed,
        "empty wgpu submission should complete under non-blocking polling"
    );
}

pub(super) fn check_staged_unwind(ctx: &VulkanHostContext) {
    use ash::vk::Handle;
    let mut pool = ExplicitSyncPool::with_max_pool_size(ctx, 2);
    let dummy_wait = vk::Semaphore::from_raw(0x1111_2222);
    let dummy_signal = vk::Semaphore::from_raw(0x3333_4444);
    let wait_sems = vec![dummy_wait];
    assert!(stage_wgpu_queue_semaphores(
        ctx.queue(),
        &[dummy_wait],
        Some(dummy_signal),
    ));
    let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let batch = SyncBatch {
            tokens: Vec::new(),
            wait_sems,
            signal: Some((
                SlotToken {
                    pool_id: 0,
                    index: 0,
                    generation: 0,
                },
                dummy_signal,
            )),
        };
        let mut guard = StagedQueueSemaphoresGuard::new(&mut pool, ctx.queue(), &batch);
        let _ = ctx.queue().submit(PanickingCmdIter);
        guard.disarm();
    }));
    assert!(unwind_res.is_err(), "PanickingCmdIter must unwind");

    // Guard must already have removed both staged semaphores from `wgpu_hal::vulkan::Queue`.
    let (still_wait, still_signal) =
        remove_unconsumed_wgpu_queue_semaphores(ctx.queue(), &[dummy_wait], Some(dummy_signal));
    assert_eq!(still_wait, vec![false]);
    assert!(!still_signal);

    // Real empty submit on the same queue must succeed cleanly with no lingering handles.
    let sub = ctx.queue().submit(std::iter::empty());
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("queue submit after unwind cleanup must succeed");
}

pub(super) struct PanickingCmdIter;
impl Iterator for PanickingCmdIter {
    type Item = wgpu::CommandBuffer;

    fn next(&mut self) -> Option<Self::Item> {
        panic!("simulated panic while iterating command_buffers");
    }
}

pub(super) fn submit_fence_batches(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    let rel = pool.prepare_release_sync().expect("prepare release sync");
    let fd = pool
        .submit_wait_and_signal_batch(ctx, &[], Some(&rel))
        .expect("submit VulkanFence batch");
    drop(fd);
    if pool.supports_fence_sync_fd_export() {
        let fence_fd = pool
            .export_fence_sync_fd(ctx)
            .expect("submit ExportedFencePair batch");
        drop(fence_fd);
    }
    assert!(
        pool.in_flight_batch_count() >= 1,
        "explicit sync pool must track VulkanFence / ExportedFencePair batch"
    );
}
