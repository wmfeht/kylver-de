// SPDX-License-Identifier: MIT

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::super::reclaim::poll_wgpu_submission_nonblocking;
use super::{ExplicitSyncPool, VulkanHostContext, dummy_fd};
use crate::wgpu;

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

#[expect(
    unsafe_code,
    reason = "verifying Rune's Queue::submit_with_vk_sync pre-submit rejection requires unsafe call"
)]
pub(super) fn check_pre_submit_rejection_and_batch_count(ctx: &VulkanHostContext) {
    let before = ctx.queue().submitted_batch_count();
    let bad_wait = wgpu::VkExternalWait {
        semaphore_raw: 0,
        value: None,
        stage_mask: ash::vk::PipelineStageFlags::ALL_COMMANDS.as_raw(),
    };
    // SAFETY: Passing a null semaphore handle exercises pre-submit validation before vkQueueSubmit.
    let err = unsafe {
        ctx.queue()
            .submit_with_vk_sync(std::iter::empty(), &[bad_wait], &[], None)
    }
    .expect_err("null external wait semaphore must be rejected pre-submit");
    assert!(matches!(err, wgpu::VkSubmitError::PreSubmitRejected(_)));
    assert_eq!(
        ctx.queue().submitted_batch_count(),
        before,
        "pre-submit rejection must not increment submitted_batch_count"
    );

    let sub = ctx.queue().submit(std::iter::empty());
    assert_eq!(ctx.queue().submitted_batch_count(), before + 1);
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("empty queue submit after pre-submit rejection must succeed");
}

pub(super) fn check_intervening_upload_does_not_steal_wait(ctx: &VulkanHostContext) {
    let mut pool = ExplicitSyncPool::with_max_pool_size(ctx, 4);
    if !pool.is_explicit() {
        return;
    }

    let rel_1 = pool.prepare_release_sync().expect("prepare release 1");
    let res_1 = pool
        .submit_wgpu_with_sync(ctx, std::iter::empty(), Vec::new(), Some(rel_1))
        .expect("first sync-only submit");
    let Some(sync_fd) = res_1.release_sync_fd else {
        return;
    };
    let acq = pool
        .import_acquire_sync_fd(sync_fd)
        .expect("import acquire sync fd");
    let rel_2 = pool.prepare_release_sync().expect("prepare release 2");

    // Stage an intervening buffer write before `submit_wgpu_with_sync`; Rune must bind the
    // external wait/signal strictly to the explicit batch without stealing it on upload flush.
    let upload_buf = ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("kylver-sync-intervening-upload"),
        size: 256,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    ctx.queue().write_buffer(&upload_buf, 0, &[7u8; 256]);

    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-sync-after-upload"),
        });
    let batches_before = ctx.queue().submitted_batch_count();
    let res_2 = pool
        .submit_wgpu_with_sync(ctx, [enc.finish()], vec![acq], Some(rel_2))
        .expect("submit after intervening upload must succeed");
    assert!(
        ctx.queue().submitted_batch_count() > batches_before,
        "submit_wgpu_with_sync must record a Vulkan batch"
    );
    drop(res_2.release_sync_fd);

    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(res_2.submission),
            timeout: None,
        })
        .expect("wait for second explicit sync batch");
    ctx.queue().wait_idle().expect("Queue::wait_idle");
    let _ = pool.reclaim_completed(ctx);
    pool.destroy();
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
