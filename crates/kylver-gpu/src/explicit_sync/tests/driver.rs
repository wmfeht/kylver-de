// SPDX-License-Identifier: MIT

use super::{
    AcquireSyncHandle, ExplicitSyncPool, GpuError, OwnedFd, SyncMode, VulkanHostContext,
    assert_reclaimed, dummy_fd,
};
use crate::wgpu;

pub(super) fn exercise_implicit_driver(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    assert_eq!(pool.mode(), SyncMode::ImplicitFallback);
    assert!(
        pool.submit_wait_and_signal_batch(ctx, &[], None)
            .expect("empty batch")
            .is_none()
    );
    let acq = pool
        .import_acquire_sync_fd(dummy_fd("kylver-llvmpipe-fallback"))
        .expect("fallback import");
    let rel = pool.prepare_release_sync().expect("fallback release");
    assert!(acq.is_noop());
    assert!(rel.is_noop());
    assert!(
        pool.submit_wait_and_signal_batch(ctx, &[acq], Some(&rel))
            .expect("fallback submit")
            .is_none()
    );
    assert_eq!(pool.reclaim_completed(ctx), 0);
    assert_eq!(pool.stats().total_allocated, 0);
}

pub(super) fn check_import_rollback(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    // 1. Empty waits + None signal returns Ok(None) without allocating or submitting.
    assert!(
        pool.submit_wait_and_signal_batch(ctx, &[], None)
            .expect("empty batch must succeed without submitting")
            .is_none()
    );
    assert_eq!(pool.stats().total_allocated, 0);

    // 2. Vulkan requires a valid sync_file; some drivers accept a memfd without checking.
    // Inject the import error instead, exercising rollback on a real semaphore slot.
    let invalid_fd_err = pool
        .import_acquire_with(|_, _| Err(GpuError::SyncObj("invalid external handle".to_owned())));
    assert!(matches!(invalid_fd_err, Err(GpuError::SyncObj(_))));
    assert_eq!(pool.stats().total_allocated, 1);
    assert_eq!(pool.stats().idle_semaphores, 1);
}

pub(super) fn reject_foreign_release(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    // 3. Cross-pool handle rejection: a handle from `other_pool` must be rejected by `pool`.
    {
        let mut other_pool = ExplicitSyncPool::with_max_pool_size(ctx, 1);
        let foreign_rel = other_pool
            .prepare_release_sync()
            .expect("prepare foreign release");
        assert!(matches!(
            pool.submit_wait_and_signal_batch(ctx, &[], Some(&foreign_rel)),
            Err(GpuError::SyncObj(_))
        ));
        other_pool.cancel_release(foreign_rel);
    }
}

pub(super) fn submit_release_once(
    pool: &mut ExplicitSyncPool,
    ctx: &VulkanHostContext,
) -> Option<OwnedFd> {
    // 4. Signal batch (reusing the idle slot 0 from step 2) + already-submitted rejection.
    let release = pool
        .prepare_release_sync()
        .expect("reuse idle exportable VkSemaphore");
    assert!(!release.is_noop());
    assert!(release.raw_semaphore().is_some());
    assert_eq!(pool.stats().total_allocated, 1);

    let sync_fd = pool
        .submit_wait_and_signal_batch(ctx, &[], Some(&release))
        .expect("submit signal batch");
    assert_eq!(pool.stats().in_flight_semaphores, 1);

    // Re-submitting an already-submitted handle must fail cleanly with SyncObj error.
    assert!(matches!(
        pool.submit_wait_and_signal_batch(ctx, &[], Some(&release)),
        Err(GpuError::SyncObj(_))
    ));
    sync_fd
}

fn assert_live_acquire(pool: &ExplicitSyncPool, acquire: &AcquireSyncHandle) {
    assert!(!acquire.is_noop());
    assert!(acquire.raw_semaphore().is_some());
    assert_eq!(pool.stats().total_allocated, 2);
}

pub(super) fn round_trip_sync_fd(
    pool: &mut ExplicitSyncPool,
    ctx: &VulkanHostContext,
    fd: OwnedFd,
) {
    // Test cancel_acquire: import, verify total_allocated == 2, cancel_acquire, verify
    // total_allocated drops back to 1 (slot vacated rather than returned to idle).
    let dup_fd = rustix::io::fcntl_dupfd_cloexec(&fd, 0).expect("dup exported sync_fd");
    let cancelled_acq = pool
        .import_acquire_sync_fd(dup_fd)
        .expect("import dup sync_fd for cancel_acquire");
    assert_eq!(pool.stats().total_allocated, 2);
    pool.cancel_acquire(cancelled_acq);
    assert_eq!(pool.stats().total_allocated, 1);

    // Re-import original SYNC_FD into vacated slot 1.
    let acquire = pool
        .import_acquire_sync_fd(fd)
        .expect("import exported SYNC_FD into pooled VkSemaphore");
    assert_live_acquire(pool, &acquire);

    // Pool capacity cap (2) must reject a 3rd simultaneous semaphore.
    assert!(matches!(
        pool.prepare_release_sync(),
        Err(GpuError::SyncObj(_))
    ));

    // Duplicate wait handle in the same batch must be rejected before vkQueueSubmit.
    let dup_pair = [
        AcquireSyncHandle {
            token: acquire.token,
            semaphore: acquire.semaphore,
        },
        AcquireSyncHandle {
            token: acquire.token,
            semaphore: acquire.semaphore,
        },
    ];
    assert!(matches!(
        pool.submit_wait_and_signal_batch(ctx, &dup_pair, None),
        Err(GpuError::SyncObj(_))
    ));

    // Submit the valid acquire wait batch and expect both semaphores to reclaim.
    assert!(
        pool.submit_wait_and_signal_batch(ctx, &[acquire], None)
            .expect("submit wait batch")
            .is_none()
    );
}

pub(super) fn check_submission_and_fence_retirement(
    pool: &mut ExplicitSyncPool,
    ctx: &VulkanHostContext,
) {
    // 6. Exercise wgpu::SubmissionIndex-based retirement on a real semaphore handle.
    let wgpu_rel = pool
        .prepare_release_sync()
        .expect("reuse idle semaphore for wgpu retirement");
    let submission = ctx.queue().submit(std::iter::empty());
    pool.retire_in_flight(Vec::new(), Some(wgpu_rel), Some(submission));
    assert_eq!(pool.stats().in_flight_semaphores, 1);

    assert_reclaimed(pool, ctx, 1);

    // 7. Exercise optional fence SYNC_FD export (accepting both Some(fd) and None for -1).
    if pool.supports_fence_sync_fd_export() {
        let fence_fd = pool
            .export_fence_sync_fd(ctx)
            .expect("export_fence_sync_fd must succeed");
        drop(fence_fd);
        for _ in 0..200 {
            let _ = pool.reclaim_completed(ctx);
            if pool.tracker.in_flight_batches.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(pool.tracker.in_flight_batches.is_empty());
    }
}

pub(super) fn exercise_in_flight_teardown(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    // 8. Exercise teardown with in-flight VulkanFence and WgpuSubmission batches.
    let inflight_rel = pool
        .prepare_release_sync()
        .expect("prepare in-flight teardown release");
    let _ = pool
        .submit_wait_and_signal_batch(ctx, &[], Some(&inflight_rel))
        .expect("submit in-flight teardown batch");
    pool.destroy();
    pool.destroy();
    assert_eq!(pool.stats().total_allocated, 0);
    assert_eq!(pool.mode(), SyncMode::ImplicitFallback);

    // 9. Exercise Drop with an in-flight WgpuSubmission batch (drains via device_wait_idle).
    {
        let mut drop_pool = ExplicitSyncPool::with_max_pool_size(ctx, 2);
        let rel = drop_pool
            .prepare_release_sync()
            .expect("prepare drop_pool release");
        let sub = ctx.queue().submit(std::iter::empty());
        drop_pool.retire_in_flight(Vec::new(), Some(rel), Some(sub));
        assert_eq!(drop_pool.stats().in_flight_semaphores, 1);
    }

    // 10. Exercise reset_for_gpu_lost with an in-flight batch + ctx.gpu_lost() error check.
    let mut lost_pool = ExplicitSyncPool::with_max_pool_size(ctx, 2);
    let lost_rel = lost_pool
        .prepare_release_sync()
        .expect("prepare lost_pool release");
    let _ = lost_pool
        .submit_wait_and_signal_batch(ctx, &[], Some(&lost_rel))
        .expect("submit lost_pool batch");
    ctx.mark_lost();
    assert!(matches!(
        lost_pool.submit_wait_and_signal_batch(ctx, &[], None),
        Err(GpuError::DeviceLost)
    ));
    lost_pool.reset_for_gpu_lost();
    assert_eq!(lost_pool.stats().total_allocated, 0);
    assert_eq!(lost_pool.mode(), SyncMode::ImplicitFallback);
}

pub(super) fn exercise_default_wgpu_submission() {
    // 2. Default Vulkan context path: exercise real staged semaphore submission when supported.
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 4);
    if !pool.is_explicit() {
        let acq = pool
            .import_acquire_sync_fd(dummy_fd("kylver-wgpu-sync-implicit-acq"))
            .expect("implicit acquire");
        let rel = pool.prepare_release_sync().expect("implicit release");
        let res = pool
            .submit_wgpu_with_sync(&ctx, std::iter::empty(), vec![acq], Some(rel))
            .expect("implicit submit_wgpu_with_sync");
        assert!(res.release_sync_fd.is_none());
        assert_eq!(pool.stats().total_allocated, 0);
        return;
    }

    // Cross-pool handle rejection must cancel valid handles in the same batch without leaking.
    {
        let mut other_pool = ExplicitSyncPool::with_max_pool_size(&ctx, 2);
        let foreign_rel = other_pool
            .prepare_release_sync()
            .expect("prepare foreign release");
        assert!(matches!(
            pool.submit_wgpu_with_sync(&ctx, std::iter::empty(), Vec::new(), Some(foreign_rel)),
            Err(GpuError::SyncObj(_))
        ));
        assert_eq!(pool.stats().in_flight_semaphores, 0);
        other_pool.destroy();
    }

    // Real staged release signal on wgpu::Queue::submit + export SYNC_FD + round-trip wait +
    // signal on a second single-submit wgpu::Queue::submit!
    let rel_1 = pool.prepare_release_sync().expect("prepare release 1");
    let enc_1 = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-staged-sync-1"),
        });
    let res_1 = pool
        .submit_wgpu_with_sync(&ctx, [enc_1.finish()], Vec::new(), Some(rel_1))
        .expect("staged release submit_wgpu_with_sync");
    assert_eq!(pool.stats().in_flight_semaphores, 1);

    let mut expected_reclaims = 1_usize;
    if let Some(fd) = res_1.release_sync_fd {
        let acq = pool
            .import_acquire_sync_fd(fd)
            .expect("import exported SYNC_FD from staged wgpu submit");
        let rel_2 = pool.prepare_release_sync().expect("prepare release 2");
        let enc_2 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-staged-sync-2"),
            });
        let res_2 = pool
            .submit_wgpu_with_sync(&ctx, [enc_2.finish()], vec![acq], Some(rel_2))
            .expect("staged wait+signal submit_wgpu_with_sync");
        drop(res_2.release_sync_fd);
        expected_reclaims += 2;
    }

    assert_reclaimed(&mut pool, &ctx, expected_reclaims);

    // GPU_LOST must cancel owned handles cleanly instead of leaving them acquired.
    let lost_rel = pool.prepare_release_sync().expect("prepare lost_rel");
    ctx.mark_lost();
    assert!(matches!(
        pool.submit_wgpu_with_sync(&ctx, std::iter::empty(), Vec::new(), Some(lost_rel)),
        Err(GpuError::DeviceLost)
    ));
    assert_eq!(pool.stats().in_flight_semaphores, 0);
    pool.reset_for_gpu_lost();
}
