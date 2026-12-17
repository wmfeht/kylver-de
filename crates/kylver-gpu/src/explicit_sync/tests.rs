// SPDX-License-Identifier: MIT

mod driver;
mod queue;
use queue::{
    PanickingCmdIter, check_headless_retirement, check_staged_unwind, submit_fence_batches,
};
mod slots;

use std::os::fd::OwnedFd;

use rustix::fs::MemfdFlags;
use std::sync::atomic::Ordering;

use super::submission::remove_unconsumed_wgpu_queue_semaphores;
use super::{
    AcquireOutcome, AcquireSyncHandle, DEFAULT_MAX_SYNC_POOL_SIZE, ExplicitSyncPool,
    ExportedSyncFd, SemaphorePoolTracker, SlotToken, SyncMode, SyncPoolStats,
    classify_exported_sync_fd,
};
use crate::device::VulkanHostContext;
use crate::error::GpuError;

fn dummy_fd(label: &str) -> OwnedFd {
    rustix::fs::memfd_create(label, MemfdFlags::CLOEXEC)
        .expect("create temporary memfd for explicit sync test")
}

#[test]
fn classify_exported_sync_fd_handles_already_signaled_sentinel_and_errors() {
    assert_eq!(
        classify_exported_sync_fd(-1, "vkGetSemaphoreFdKHR")
            .expect("-1 must map to AlreadySignaled"),
        ExportedSyncFd::AlreadySignaled
    );
    assert_eq!(
        classify_exported_sync_fd(0, "vkGetSemaphoreFdKHR").expect("0 is valid fd"),
        ExportedSyncFd::Fd(0)
    );
    assert_eq!(
        classify_exported_sync_fd(42, "vkGetFenceFdKHR").expect("42 is valid fd"),
        ExportedSyncFd::Fd(42)
    );
    assert_invalid_exported_fds();
}

#[test]
fn tracker_state_machine_enforces_cap_fifo_reuse_and_reclaim() {
    let mut tracker = SemaphorePoolTracker::<u64>::new(1, 3);
    assert_eq!(tracker.max_pool_size(), 3);
    slots::assert_tracker_counts(&tracker, 0, 0, 0);

    let [t0, t1, t2] = slots::fill_tracker_to_capacity(&mut tracker);

    slots::submit_tracker_batches(&mut tracker, [t0, t1, t2]);
    assert_eq!(tracker.in_flight_count(), 3);
    assert!(!tracker.is_acquired(t0));

    slots::assert_no_completed_batches(&mut tracker);
    assert_eq!(tracker.in_flight_count(), 3);

    // Reclaim batch 10.
    let outcome = tracker.reclaim_where(|id| *id == 10);
    assert_eq!(outcome.reclaimed_to_idle, 2);
    assert!(outcome.vacated_slot_indices.is_empty());
    assert_eq!(outcome.completions, vec![10]);
    slots::assert_tracker_counts(&tracker, 2, 1, 3);

    // Next acquisition reuses slot 0 (FIFO) with an incremented generation.
    let t0_reused = match tracker.acquire().expect("reuse slot 0") {
        AcquireOutcome::Reused(token) => token,
        AcquireOutcome::AllocateNew { .. } => panic!("expected FIFO reuse of slot 0"),
    };
    slots::assert_new_generation(&tracker, t0, t0_reused);
    assert_eq!(tracker.idle_count(), 1);

    // Returning unused handle moves Acquired -> Idle immediately.
    assert!(tracker.return_to_idle(t0_reused));
    assert!(!tracker.return_to_idle(t0_reused));
    assert_eq!(tracker.idle_count(), 2);

    // Reclaim remaining batch (only batch 20 should remain).
    let outcome = tracker.reclaim_where(|_| true);
    assert_eq!(outcome.reclaimed_to_idle, 1);
    assert_eq!(outcome.completions, vec![20]);
    slots::assert_tracker_counts(&tracker, 3, 0, 3);
}

#[test]
fn tracker_destroys_poisoned_in_flight_slot_on_reclaim_instead_of_returning_to_idle() {
    let mut tracker = SemaphorePoolTracker::<u64>::new(5, 2);
    let wait_tok = match tracker.acquire().expect("acquire wait") {
        AcquireOutcome::AllocateNew { token, .. } => token,
        AcquireOutcome::Reused(_) => panic!("expected fresh slot"),
    };
    let sig_tok = match tracker.acquire().expect("acquire signal") {
        AcquireOutcome::AllocateNew { token, .. } => token,
        AcquireOutcome::Reused(_) => panic!("expected fresh slot"),
    };

    slots::submit_poisoned_signal(&mut tracker, wait_tok, sig_tok);
    assert_eq!(tracker.total_allocated(), 2);
    assert_eq!(tracker.in_flight_count(), 2);

    // Once the batch completes, wait_tok returns to idle while sig_tok is vacated for
    // destruction so it cannot poison the idle pool.
    let outcome = tracker.reclaim_where(|id| *id == 77);
    assert_eq!(outcome.reclaimed_to_idle, 1);
    assert_eq!(outcome.vacated_slot_indices, vec![sig_tok.index]);
    assert_eq!(outcome.completions, vec![77]);
    slots::assert_tracker_counts(&tracker, 1, 0, 1);

    // Next acquisition reuses idle slot 0; the one after allocates fresh into vacant slot 1.
    assert!(matches!(
        tracker.acquire().expect("reuse idle slot 0"),
        AcquireOutcome::Reused(tok) if tok.index == wait_tok.index
    ));
    assert!(matches!(
        tracker.acquire().expect("reallocate vacant slot 1"),
        AcquireOutcome::AllocateNew {
            token,
            reused_vacant_index: true,
        } if token.index == sig_tok.index
    ));
    assert_eq!(tracker.total_allocated(), 2);
}

#[test]
fn tracker_rejects_cross_pool_tokens_and_preserves_vacate_capacity_bounds() {
    let mut tracker_a = SemaphorePoolTracker::<()>::new(10, 2);
    let mut tracker_b = SemaphorePoolTracker::<()>::new(20, 2);

    // Allocate and immediately roll back slot 0 (simulates vkCreateSemaphore failure).
    let (t0, reused_vacant) = match tracker_a.acquire().expect("acquire 0") {
        AcquireOutcome::AllocateNew {
            token,
            reused_vacant_index,
        } => (token, reused_vacant_index),
        AcquireOutcome::Reused(_) => panic!("expected new allocation"),
    };
    assert_eq!(tracker_a.total_allocated(), 1);
    tracker_a.rollback_new(t0, reused_vacant);
    assert_eq!(tracker_a.total_allocated(), 0);

    // Cross-pool tokens must never match another tracker's slots.
    let a0 = match tracker_a.acquire().expect("acquire a0") {
        AcquireOutcome::AllocateNew { token, .. } => token,
        AcquireOutcome::Reused(_) => panic!("expected new allocation"),
    };
    let b0 = match tracker_b.acquire().expect("acquire b0") {
        AcquireOutcome::AllocateNew { token, .. } => token,
        AcquireOutcome::Reused(_) => panic!("expected new allocation"),
    };
    assert!(!tracker_a.is_acquired(b0));
    slots::assert_foreign_transitions_rejected(&mut tracker_a, b0);

    // Allocate second slot on tracker_a, vacate slot 0 (simulates cancel_acquire destroying
    // semaphore), then confirm a fresh allocation reuses vacant index 0 without growing past
    // capacity.
    let _a1 = match tracker_a.acquire().expect("acquire a1") {
        AcquireOutcome::AllocateNew { token, .. } => token,
        AcquireOutcome::Reused(_) => panic!("expected new allocation"),
    };
    assert_eq!(tracker_a.total_allocated(), 2);
    assert!(tracker_a.vacate_acquired(a0));
    assert_eq!(tracker_a.total_allocated(), 1);

    match tracker_a.acquire().expect("re-acquire vacant slot 0") {
        AcquireOutcome::AllocateNew {
            token,
            reused_vacant_index,
        } => {
            assert!(reused_vacant_index);
            assert_eq!(token.index, 0);
            assert_ne!(token.generation, a0.generation);
        }
        AcquireOutcome::Reused(_) => panic!("vacant slot must request fresh allocation"),
    }
    assert_eq!(tracker_a.total_allocated(), 2);

    // Drain for teardown separates non-in-flight slots from in-flight batches and clears state.
    let (non_in_flight, batches) = tracker_a.drain_for_teardown();
    assert_eq!(non_in_flight, vec![0, 1]);
    assert!(batches.is_empty());
    assert_eq!(tracker_a.total_allocated(), 0);
}

#[test]
fn headless_fallback_pool_handles_edge_cases_cancel_and_gpu_lost() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    assert!(!ctx.supports_explicit_sync());

    let mut pool = ExplicitSyncPool::new(&ctx);
    assert_fallback_mode(&pool);
    assert_eq!(
        pool.stats(),
        SyncPoolStats {
            mode: SyncMode::ImplicitFallback,
            idle_semaphores: 0,
            in_flight_semaphores: 0,
            total_allocated: 0,
            max_pool_size: DEFAULT_MAX_SYNC_POOL_SIZE,
        }
    );

    exercise_fallback_handles(&mut pool, &ctx);

    check_headless_retirement(&mut pool, &ctx);

    // GPU_LOST must be surfaced as Err(GpuError::DeviceLost) on submission/export APIs.
    ctx.mark_lost();
    assert!(matches!(
        pool.submit_wait_and_signal_batch(&ctx, &[], None),
        Err(GpuError::DeviceLost)
    ));
    assert!(matches!(
        pool.export_fence_sync_fd(&ctx),
        Err(GpuError::DeviceLost)
    ));

    pool.reset_for_gpu_lost();
    assert_eq!(pool.mode(), SyncMode::ImplicitFallback);
    assert_eq!(pool.stats().total_allocated, 0);
}

fn assert_reclaimed(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext, expected: usize) {
    let mut reclaimed = 0;
    for _ in 0..200 {
        reclaimed += pool.reclaim_completed(ctx);
        if reclaimed >= expected {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(reclaimed, expected);
    assert_eq!(pool.stats().in_flight_semaphores, 0);
}

#[test]
fn default_context_pool_matches_driver_capabilities_and_exercises_real_vulkan_when_supported() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 2);

    if !ctx.supports_explicit_sync() || pool.mode() == SyncMode::ImplicitFallback {
        driver::exercise_implicit_driver(&mut pool, &ctx);
        return;
    }

    // Hardware / SYNC_FD-capable Vulkan driver path: exercise real VkSemaphore allocation,
    // edge cases, release SYNC_FD export (including -1 sentinel compatibility), import error
    // recovery, cancel_acquire/cancel_release, pool capping, wgpu submission retirement,
    // non-blocking reclaim, optional fence SYNC_FD export, and in-flight teardown before `ctx`
    // drops.
    assert_eq!(pool.mode(), SyncMode::ExplicitSync);
    assert!(pool.is_explicit());

    driver::check_import_rollback(&mut pool, &ctx);

    driver::reject_foreign_release(&mut pool, &ctx);

    let sync_fd = driver::submit_release_once(&mut pool, &ctx);

    // 5. If Vulkan exported a real SYNC_FD (rather than -1 already-signaled sentinel),
    //    exercise duplicate wait rejection, cancel_acquire vacation, pool cap, and round-trip.
    let mut expected_reclaims = 1_usize;
    if let Some(fd) = sync_fd {
        driver::round_trip_sync_fd(&mut pool, &ctx, fd);
        expected_reclaims = 2;
    } else {
        // Even when Mesa returns `-1` (already signaled), verify pool capacity cap (2).
        let second_rel = pool
            .prepare_release_sync()
            .expect("allocate 2nd semaphore up to cap");
        assert_eq!(pool.stats().total_allocated, 2);
        assert!(matches!(
            pool.prepare_release_sync(),
            Err(GpuError::SyncObj(_))
        ));
        pool.cancel_release(second_rel);
    }

    // Wait non-blockingly for the submitted batch(es) to complete.
    assert_reclaimed(&mut pool, &ctx, expected_reclaims);

    driver::check_submission_and_fence_retirement(&mut pool, &ctx);

    driver::exercise_in_flight_teardown(&mut pool, &ctx);
}

#[test]
fn submit_wgpu_with_sync_handles_fallback_explicit_sync_validation_and_reclaim() {
    // 1. Headless fallback path: submits command buffers cleanly with zero semaphore overhead
    //    and surfaces GPU_LOST as DeviceLost.
    let fallback_ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut fallback_pool = ExplicitSyncPool::new(&fallback_ctx);
    let fallback_enc =
        fallback_ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-fallback-sync-submit"),
            });
    let fallback_res = fallback_pool
        .submit_wgpu_with_sync(&fallback_ctx, [fallback_enc.finish()], Vec::new(), None)
        .expect("fallback submit_wgpu_with_sync must succeed");
    assert!(fallback_res.release_sync_fd.is_none());
    fallback_ctx.mark_lost();
    assert!(matches!(
        fallback_pool.submit_wgpu_with_sync(&fallback_ctx, std::iter::empty(), Vec::new(), None),
        Err(GpuError::DeviceLost)
    ));

    driver::exercise_default_wgpu_submission();
}

#[test]
fn submit_wgpu_with_sync_unwinds_safely_on_panicking_command_buffer_iterator() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");

    // 1. On any Vulkan queue (including `llvmpipe`), verify `StagedQueueSemaphoresGuard`
    //    removes staged raw `vk::Semaphore` handles on unwind so the queue is never poisoned
    //    with dangling handles (a subsequent real `queue.submit` + `poll(Wait)` would fail if
    //    any dummy semaphore remained staged on `wgpu_hal::vulkan::Queue`).
    if ctx.interop().is_some() {
        check_staged_unwind(&ctx);
    }

    // 2. End-to-end `ExplicitSyncPool::submit_wgpu_with_sync` under `catch_unwind` with real
    //    pooled semaphores when hardware explicit sync is available.
    let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 4);
    let rel = pool
        .prepare_release_sync()
        .expect("prepare release sync before panicking submit");
    let raw_rel = rel.raw_semaphore();
    let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = pool.submit_wgpu_with_sync(&ctx, PanickingCmdIter, Vec::new(), Some(rel));
    }));
    assert!(
        unwind_res.is_err(),
        "submit_wgpu_with_sync must propagate panic"
    );

    if let Some(raw_sem) = raw_rel {
        let (_, still_staged) =
            remove_unconsumed_wgpu_queue_semaphores(ctx.queue(), &[], Some(raw_sem));
        assert!(
            !still_staged,
            "staged release VkSemaphore must be removed from wgpu_hal::vulkan::Queue on unwind"
        );
        assert_eq!(pool.stats().in_flight_semaphores, 0);
        assert_eq!(pool.stats().idle_semaphores, 1);
    }

    // Destroying the pool and submitting again must be completely UAF-free.
    pool.destroy();
    let sub = ctx.queue().submit(std::iter::empty());
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("queue submit after pool destroy must succeed");
}

#[test]
fn reclaim_completed_with_report_always_polls_wgpu_even_without_wgpu_submission_batches() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut pool = ExplicitSyncPool::new(&ctx);
    assert_eq!(pool.in_flight_batch_count(), 0);

    // 1. With 0 in-flight explicit-sync batches, submit real wgpu work + schedule a
    //    `map_async` callback that ONLY fires when `wgpu::Device::poll(PollType::Poll)` runs.
    let (staging, _sub, mapped) = queue::schedule_readback(
        &ctx,
        "kylver-test-wgpu-poll-maintenance-staging",
        "kylver-test-wgpu-poll-maintenance-enc",
    );

    let mut polled_any = false;
    for _ in 0..200 {
        let report = pool.reclaim_completed_with_report(&ctx);
        assert!(
            report.polled_wgpu,
            "reclaim_completed_with_report must poll wgpu even with 0 in-flight batches"
        );
        assert_eq!(report.reclaimed_semaphores, 0);
        assert_eq!(report.retired_batches, 0);
        polled_any = true;
        if mapped.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(polled_any);
    assert!(
        mapped.load(Ordering::Acquire),
        "non-blocking wgpu poll via reclaim_completed_with_report must retire completed submissions and fire deferred callbacks"
    );
    staging.unmap();
    drop(staging);

    // 2. Even with a non-WgpuSubmission batch tracked (`VulkanFence` / `Immediate`),
    //    `reclaim_completed_with_report` must STILL run non-blocking `wgpu::Device::poll`.
    pool.tracker
        .push_auxiliary_batch(super::BatchCompletion::Immediate);
    assert_eq!(pool.in_flight_batch_count(), 1);
    let report_aux = pool.reclaim_completed_with_report(&ctx);
    assert!(
        report_aux.polled_wgpu,
        "reclaim_completed_with_report must poll wgpu when non-WgpuSubmission batches are active"
    );
    assert_eq!(report_aux.retired_batches, 1);
    assert_eq!(pool.in_flight_batch_count(), 0);

    // 3. When `ctx.gpu_lost()` is true, `reclaim_completed_with_report` must skip polling the
    //    lost wgpu device and report `polled_wgpu = false`.
    ctx.mark_lost();
    let report_lost = pool.reclaim_completed_with_report(&ctx);
    assert!(!report_lost.polled_wgpu);
    assert_eq!(report_lost.reclaimed_semaphores, 0);
    assert_eq!(report_lost.retired_batches, 0);
}

#[test]
fn reclaim_completed_with_report_polls_wgpu_with_vulkan_fence_and_exported_fence_batches() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 4);

    // Exercise real VulkanFence + ExportedFencePair batches when hardware explicit sync is
    // available, verifying wgpu callbacks still complete via `reclaim_completed_with_report`
    // even with zero `WgpuSubmission` batches in `in_flight_batches`.
    if pool.is_explicit() {
        submit_fence_batches(&mut pool, &ctx);
    }

    let (staging, _sub, mapped) = queue::schedule_readback(
        &ctx,
        "kylver-test-vk-fence-wgpu-poll-staging",
        "kylver-test-vk-fence-wgpu-poll-enc",
    );

    for _ in 0..200 {
        let report = pool.reclaim_completed_with_report(&ctx);
        assert!(report.polled_wgpu);
        if mapped.load(Ordering::Acquire) && pool.in_flight_batch_count() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    assert!(
        mapped.load(Ordering::Acquire),
        "wgpu maintenance poll must complete even when only VulkanFence/ExportedFencePair batches are active"
    );
    assert_eq!(pool.in_flight_batch_count(), 0);
    assert_eq!(pool.stats().in_flight_semaphores, 0);
    staging.unmap();
    drop(staging);
    pool.destroy();
}

fn assert_invalid_exported_fds() {
    assert!(matches!(
        classify_exported_sync_fd(-2, "vkGetSemaphoreFdKHR"),
        Err(GpuError::SyncObj(_))
    ));
    assert!(matches!(
        classify_exported_sync_fd(i32::MIN, "vkGetFenceFdKHR"),
        Err(GpuError::SyncObj(_))
    ));
}

fn assert_fallback_mode(pool: &ExplicitSyncPool) {
    assert_eq!(pool.mode(), SyncMode::ImplicitFallback);
    assert!(!pool.is_explicit());
    assert!(!pool.supports_fence_sync_fd_export());
}

fn exercise_fallback_handles(pool: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    // Empty waits + None signal returns Ok(None) cleanly.
    assert!(
        pool.submit_wait_and_signal_batch(ctx, &[], None)
            .expect("empty batch in ImplicitFallback")
            .is_none()
    );

    // cancel_acquire and cancel_release in ImplicitFallback are clean no-ops.
    let cancel_acq = pool
        .import_acquire_sync_fd(dummy_fd("kylver-sync-fallback-cancel-acq"))
        .expect("import for cancel_acquire");
    assert!(cancel_acq.is_noop());
    pool.cancel_acquire(cancel_acq);
    let cancel_rel = pool
        .prepare_release_sync()
        .expect("prepare for cancel_release");
    assert!(cancel_rel.is_noop());
    pool.cancel_release(cancel_rel);
    assert_eq!(pool.stats().total_allocated, 0);

    let acquire = pool
        .import_acquire_sync_fd(dummy_fd("kylver-sync-fallback-test"))
        .expect("import_acquire_sync_fd must succeed as no-op in ImplicitFallback");
    assert!(acquire.is_noop());
    assert_eq!(acquire.raw_semaphore(), None);

    let release = pool
        .prepare_release_sync()
        .expect("prepare_release_sync must succeed as no-op in ImplicitFallback");
    assert!(release.is_noop());
    assert_eq!(release.raw_semaphore(), None);

    let exported = pool
        .submit_wait_and_signal_batch(ctx, &[acquire], Some(&release))
        .expect("submit_wait_and_signal_batch must succeed as no-op in ImplicitFallback");
    assert!(exported.is_none());

    let fence_fd = pool
        .export_fence_sync_fd(ctx)
        .expect("export_fence_sync_fd must succeed as no-op in ImplicitFallback");
    assert!(fence_fd.is_none());
}
