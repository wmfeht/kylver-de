// SPDX-License-Identifier: MIT

use std::{
    os::fd::OwnedFd,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use kylver_compositor::syncobj::{
    PendingReleaseSync, PendingReleaseSyncQueue, SyncTimelinePoint, SyncobjCommitError,
    SyncobjInitStatus, evaluate_syncobj_readiness, validate_syncobj_commit,
};
use kylver_gpu::{ExplicitSyncPool, GpuError, SyncMode, SyncPoolStats, VulkanHostContext};
use rustix::{fs::MemfdFlags, io::write as rustix_write, pipe::pipe};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncobjWireArgs {
    pub hi: u32,
    pub lo: u32,
    pub same_timeline: bool,
    pub delta: i64,
    pub has_buf: bool,
    pub is_dmabuf: bool,
}

struct TrackedPending {
    write_fd: OwnedFd,
    signal_count: Arc<AtomicUsize>,
    signaled_pipe: bool,
}

pub(super) struct SyncPoolHarness {
    queue: PendingReleaseSyncQueue,
    tracked: Vec<TrackedPending>,
    retired_counters: Vec<Arc<AtomicUsize>>,
    ctx: VulkanHostContext,
    pool: ExplicitSyncPool,
    gpu_lost: bool,
}

impl SyncPoolHarness {
    pub(super) fn new() -> Result<Self, String> {
        let ctx = VulkanHostContext::new_headless_fallback()
            .map_err(|e| format!("VulkanHostContext::new_headless_fallback: {e}"))?;
        let pool = ExplicitSyncPool::with_max_pool_size(&ctx, 4);
        Ok(Self {
            queue: PendingReleaseSyncQueue::new(),
            tracked: Vec::new(),
            retired_counters: Vec::new(),
            ctx,
            pool,
            gpu_lost: false,
        })
    }

    pub(super) fn pending_len(&self) -> usize {
        self.queue.len()
    }

    pub(super) fn enqueue_release(&mut self, pre_signaled: bool) -> Result<(), (String, String)> {
        if self.tracked.len() >= 8 {
            return Ok(());
        }
        let (read_fd, write_fd) = pipe().map_err(|e| ("sync-pipe".to_owned(), e.to_string()))?;
        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let pending = PendingReleaseSync::with_callback(read_fd, move || {
            count_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        if pre_signaled {
            return self.push_pre_signaled(pending, &count);
        }
        self.queue.push(pending);
        self.tracked.push(TrackedPending {
            write_fd,
            signal_count: count,
            signaled_pipe: false,
        });
        self.check_counts()
    }

    fn push_pre_signaled(
        &mut self,
        mut pending: PendingReleaseSync,
        count: &AtomicUsize,
    ) -> Result<(), (String, String)> {
        pending
            .signal_now()
            .map_err(|e| ("sync-pre-signal".to_owned(), e.to_string()))?;
        let before = self.queue.len();
        self.queue.push(pending);
        if self.queue.len() != before || count.load(Ordering::SeqCst) != 1 {
            return Err((
                "sync-already-signaled-ignored".to_owned(),
                "pre-signaled entry mutated queue or count".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn signal_pipe(&mut self, which: u8) -> Result<(), (String, String)> {
        let unsignaled: Vec<usize> = self
            .tracked
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (!t.signaled_pipe).then_some(i))
            .collect();
        if unsignaled.is_empty() {
            return Ok(());
        }
        let pick = match which % 3 {
            0 => unsignaled[0],
            1 => unsignaled[unsignaled.len() / 2],
            _ => unsignaled[unsignaled.len() - 1],
        };
        let entry = &mut self.tracked[pick];
        rustix_write(&entry.write_fd, &[1u8])
            .map_err(|e| ("sync-write-pipe".to_owned(), e.to_string()))?;
        entry.signaled_pipe = true;
        Ok(())
    }

    pub(super) fn poll_queue(&mut self) -> Result<(), (String, String)> {
        let expected_retire = self.tracked.iter().filter(|t| t.signaled_pipe).count();
        let retired = self.queue.poll_completed();
        if retired != expected_retire {
            return Err((
                "sync-poll-retired-exact".to_owned(),
                format!("poll_completed retired {retired}, expected {expected_retire}"),
            ));
        }
        let drained = std::mem::take(&mut self.tracked);
        for item in drained {
            self.reconcile_polled_item(item)?;
        }
        self.check_counts()
    }

    fn reconcile_polled_item(&mut self, item: TrackedPending) -> Result<(), (String, String)> {
        let count = item.signal_count.load(Ordering::SeqCst);
        if item.signaled_pipe {
            if count != 1 {
                return Err((
                    "sync-retired-exact-once".to_owned(),
                    format!("retired entry signaled {count} times"),
                ));
            }
            self.retired_counters.push(item.signal_count);
            return Ok(());
        }
        if count != 0 {
            return Err((
                "sync-unsignaled-not-fired".to_owned(),
                "unsignaled entry callback fired prematurely".to_owned(),
            ));
        }
        self.tracked.push(item);
        Ok(())
    }

    pub(super) fn signal_all_or_drop(&mut self, drop_queue: bool) -> Result<(), (String, String)> {
        if drop_queue {
            drop(std::mem::take(&mut self.queue));
        } else {
            self.queue.signal_all_and_clear();
        }
        for item in self.tracked.drain(..) {
            let c = item.signal_count.load(Ordering::SeqCst);
            if c != 1 {
                return Err((
                    "sync-flush-exact-once".to_owned(),
                    format!("flush/drop signaled entry {c} times"),
                ));
            }
            self.retired_counters.push(item.signal_count);
        }
        if !self.queue.is_empty() {
            return Err((
                "sync-flush-empties".to_owned(),
                format!("queue not empty after flush/drop: len={}", self.queue.len()),
            ));
        }
        self.check_counts()
    }

    pub(super) fn exercise_explicit_sync_pool(
        &mut self,
        trigger_gpu_lost: bool,
    ) -> Result<(), (String, String)> {
        self.reinit_if_lost()?;
        let fd = rustix::fs::memfd_create("tear-sync-fd", MemfdFlags::CLOEXEC)
            .map_err(|e| ("sync-memfd".to_owned(), e.to_string()))?;
        let acq = self
            .pool
            .import_acquire_sync_fd(fd)
            .map_err(|e| ("pool-import".to_owned(), e.to_string()))?;
        let rel = self
            .pool
            .prepare_release_sync()
            .map_err(|e| ("pool-prepare".to_owned(), e.to_string()))?;
        check_fallback_handles(self.pool.mode(), &acq, &rel)?;
        self.pool.retire_in_flight(vec![acq], Some(rel), None);
        let reclaimed = self.pool.reclaim_completed(&self.ctx);
        validate_pool_stats(self.pool.stats(), reclaimed)?;
        if trigger_gpu_lost {
            self.trigger_gpu_lost()?;
        }
        Ok(())
    }

    fn reinit_if_lost(&mut self) -> Result<(), (String, String)> {
        if !self.gpu_lost {
            return Ok(());
        }
        let ctx = VulkanHostContext::new_headless_fallback()
            .map_err(|e| ("gpu-reinit".to_owned(), e.to_string()))?;
        self.pool = ExplicitSyncPool::with_max_pool_size(&ctx, 4);
        self.ctx = ctx;
        self.gpu_lost = false;
        Ok(())
    }

    fn trigger_gpu_lost(&mut self) -> Result<(), (String, String)> {
        self.ctx.mark_lost();
        self.gpu_lost = true;
        if !matches!(
            self.pool.submit_wait_and_signal_batch(&self.ctx, &[], None),
            Err(GpuError::DeviceLost)
        ) {
            return Err((
                "pool-gpu-lost-error".to_owned(),
                "submit_wait_and_signal_batch did not return DeviceLost".to_owned(),
            ));
        }
        self.pool.reset_for_gpu_lost();
        if self.pool.stats().total_allocated != 0 {
            return Err((
                "pool-gpu-lost-resets".to_owned(),
                "reset_for_gpu_lost left allocated slots".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn check_syncobj_wire_rules(
        &self,
        args: SyncobjWireArgs,
    ) -> Result<(), (String, String)> {
        let acq = SyncTimelinePoint::from_wire(1, args.hi, args.lo);
        let expected_pt = (u64::from(args.hi) << 32) | u64::from(args.lo);
        if acq.point != expected_pt {
            return Err((
                "syncobj-wire-point".to_owned(),
                format!("from_wire = {}, expected {expected_pt}", acq.point),
            ));
        }
        let rel = build_release_point(acq.point, args.same_timeline, args.delta);
        let actual = validate_syncobj_commit(args.has_buf, args.is_dmabuf, Some(acq), Some(rel));
        let expected = expected_syncobj_result(args, acq, rel);
        if actual != expected {
            return Err((
                "syncobj-validate-spec".to_owned(),
                format!("validate_syncobj_commit = {actual:?}, expected {expected:?}"),
            ));
        }
        check_readiness_rules()
    }

    fn check_counts(&self) -> Result<(), (String, String)> {
        if self.queue.len() != self.tracked.len() {
            return Err((
                "sync-queue-len-matches".to_owned(),
                format!(
                    "queue.len()={} != tracked={}",
                    self.queue.len(),
                    self.tracked.len()
                ),
            ));
        }
        for c in &self.retired_counters {
            let v = c.load(Ordering::SeqCst);
            if v != 1 {
                return Err((
                    "sync-no-double-signal".to_owned(),
                    format!("retired callback count became {v}"),
                ));
            }
        }
        Ok(())
    }
}

fn check_fallback_handles(
    mode: SyncMode,
    acq: &kylver_gpu::AcquireSyncHandle,
    rel: &kylver_gpu::ReleaseSyncHandle,
) -> Result<(), (String, String)> {
    let both_noop = acq.is_noop() && rel.is_noop();
    if mode == SyncMode::ImplicitFallback && !both_noop {
        return Err((
            "pool-fallback-noop".to_owned(),
            "ImplicitFallback pool returned non-noop sync handles".to_owned(),
        ));
    }
    Ok(())
}

fn validate_pool_stats(stats: SyncPoolStats, reclaimed: usize) -> Result<(), (String, String)> {
    let valid = stats.in_flight_semaphores <= stats.total_allocated
        && stats.idle_semaphores <= stats.total_allocated
        && stats.total_allocated <= stats.max_pool_size;
    if !valid {
        return Err((
            "pool-stats-bounds".to_owned(),
            format!("invalid pool stats {stats:?} after reclaim={reclaimed}"),
        ));
    }
    Ok(())
}

fn build_release_point(acq_pt: u64, same_timeline: bool, delta: i64) -> SyncTimelinePoint {
    let point = if delta >= 0 {
        acq_pt.saturating_add(delta as u64)
    } else {
        acq_pt.saturating_sub(delta.unsigned_abs())
    };
    SyncTimelinePoint {
        timeline_id: if same_timeline { 1 } else { 2 },
        point,
    }
}

fn expected_syncobj_result(
    args: SyncobjWireArgs,
    acq: SyncTimelinePoint,
    rel: SyncTimelinePoint,
) -> Result<(), SyncobjCommitError> {
    if !args.has_buf {
        return Err(SyncobjCommitError::NoBuffer);
    }
    if args.same_timeline && rel.point <= acq.point {
        return Err(SyncobjCommitError::ConflictingPoints);
    }
    if !args.is_dmabuf {
        return Err(SyncobjCommitError::UnsupportedBuffer);
    }
    Ok(())
}

fn check_readiness_rules() -> Result<(), (String, String)> {
    let ok = evaluate_syncobj_readiness(None, false, false)
        == SyncobjInitStatus::SkippedUnsupportedVulkan
        && evaluate_syncobj_readiness(None, true, false) == SyncobjInitStatus::SkippedNoDrmNode
        && evaluate_syncobj_readiness(None, true, true) == SyncobjInitStatus::AlreadyAdvertised;
    if !ok {
        return Err((
            "syncobj-readiness-spec".to_owned(),
            "evaluate_syncobj_readiness returned unexpected status".to_owned(),
        ));
    }
    Ok(())
}
