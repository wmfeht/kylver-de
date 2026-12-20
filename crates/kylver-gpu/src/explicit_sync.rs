// SPDX-License-Identifier: MIT

//! Non-blocking explicit synchronization semaphore and fence pool for Vulkan (`ash`) + `wgpu`.
//!
//! Manages a bounded ring of reusable binary `VkSemaphore`s (with
//! `VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT` support) and completion-tracking `VkFence`s on
//! the single `VkDevice` owned by [`VulkanHostContext`].
//!
//! - On hardware Vulkan drivers supporting `VK_KHR_external_semaphore_fd` and
//!   `VK_KHR_external_fence_fd` with `SYNC_FD` import/export, [`ExplicitSyncPool`] runs in
//!   [`SyncMode::ExplicitSync`]:
//!   - [`ExplicitSyncPool::import_acquire_sync_fd`] borrows an idle `VkSemaphore` (up to
//!     `max_pool_size`) and imports a client `SYNC_FD` using `VK_SEMAPHORE_IMPORT_TEMPORARY_BIT`.
//!   - [`ExplicitSyncPool::prepare_release_sync`] borrows a `SYNC_FD`-exportable `VkSemaphore`
//!     ready to be signaled on GPU submission.
//!   - [`ExplicitSyncPool::submit_wait_and_signal_batch`] submits wait/signal semaphores on
//!     `interop.raw_queue()`, exports the signal `SYNC_FD` via `vkGetSemaphoreFdKHR`, and tracks
//!     submitted semaphores as in-flight via a pooled `VkFence` — **never** calling
//!     `vkQueueWaitIdle`.
//!   - [`ExplicitSyncPool::reclaim_completed`] non-blockingly polls `vkGetFenceStatus` and/or
//!     `wgpu::Device::poll(wgpu::PollType::Poll)` to recycle completed semaphores back into the
//!     idle pool.
//! - On software Vulkan (`llvmpipe`) or headless fallback contexts lacking `SYNC_FD` explicit sync
//!   support, [`ExplicitSyncPool`] transparently operates in [`SyncMode::ImplicitFallback`],
//!   returning graceful no-op handles so compositor callers need no driver-specific branching.
//!
//! # Drop Order Invariant
//!
//! [`ExplicitSyncPool`] holds non-owning cloned `ash::Device` handles borrowed from
//! [`VulkanHostContext`]. Callers **must** drop [`ExplicitSyncPool`] (or call
//! [`ExplicitSyncPool::destroy`] / [`ExplicitSyncPool::reset_for_gpu_lost`]) **before** dropping
//! or calling [`VulkanHostContext::recreate`] on the [`VulkanHostContext`] it was created from.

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

use submission::{SyncBatch, stage_wgpu_queue_semaphores, submit_plain};
use tracker::{AcquireOutcome, InFlightBatch, SemaphorePoolTracker, SlotToken};

/// Default upper bound on simultaneously allocated `VkSemaphore`s in an [`ExplicitSyncPool`].
pub const DEFAULT_MAX_SYNC_POOL_SIZE: usize = 64;

/// Pipeline wait stages applied to imported client acquire `SYNC_FD` semaphores on raw queue
/// submits.
const ACQUIRE_WAIT_STAGE_MASK: vk::PipelineStageFlags = vk::PipelineStageFlags::from_raw(
    vk::PipelineStageFlags::FRAGMENT_SHADER.as_raw()
        | vk::PipelineStageFlags::COMPUTE_SHADER.as_raw()
        | vk::PipelineStageFlags::TRANSFER.as_raw(),
);

/// Pipeline wait stage applied when staging acquire `SYNC_FD` semaphores directly onto a
/// `wgpu::Queue::submit` batch.
///
/// Waiting at `TOP_OF_PIPE` guarantees client acquire semaphores complete strictly before any
/// pre-scene `vkCmdPipelineBarrier` (`srcStageMask = TOP_OF_PIPE`) executes layout transitions or
/// foreign-queue ownership transfers on imported client DMA-BUF images.
const WGPU_ACQUIRE_WAIT_STAGE_MASK: vk::PipelineStageFlags = vk::PipelineStageFlags::TOP_OF_PIPE;

/// Timeout (in nanoseconds) used only during teardown (`Drop` / [`ExplicitSyncPool::destroy`])
/// when draining any still-in-flight Vulkan fences before destroying Vulkan objects.
const TEARDOWN_FENCE_WAIT_TIMEOUT_NS: u64 = 1_000_000_000;

/// Monotonic generator assigning a unique ID to every [`ExplicitSyncPool`] instance so handles
/// from one pool can never be accidentally submitted to another pool.
static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

/// Active synchronization mode selected by [`ExplicitSyncPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncMode {
    /// Hardware Vulkan explicit synchronization (`SYNC_FD` import/export via
    /// `VK_KHR_external_semaphore_fd` and `VK_KHR_external_fence_fd`) is active.
    ExplicitSync,
    /// Graceful implicit-sync fallback (used on software drivers such as `llvmpipe`, headless
    /// `wgpu` fallback contexts, or drivers lacking `SYNC_FD` semaphore support).
    ImplicitFallback,
}

impl SyncMode {
    /// Returns `true` when hardware Vulkan explicit sync is active.
    #[must_use]
    pub const fn is_explicit(self) -> bool {
        matches!(self, Self::ExplicitSync)
    }
}

/// Diagnostic counters describing the current state of an [`ExplicitSyncPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncPoolStats {
    /// Active synchronization mode for this pool.
    pub mode: SyncMode,
    /// Number of idle reusable `VkSemaphore`s currently available in the pool.
    pub idle_semaphores: usize,
    /// Number of `VkSemaphore`s currently in-flight awaiting GPU completion.
    pub in_flight_semaphores: usize,
    /// Total number of `VkSemaphore`s currently allocated and owned by this pool
    /// (idle + checked-out + in-flight).
    pub total_allocated: usize,
    /// Configured upper bound on simultaneously allocated semaphores.
    pub max_pool_size: usize,
}

/// Outcome returned by [`ExplicitSyncPool::reclaim_completed_with_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReclaimReport {
    /// Number of healthy `VkSemaphore`s returned to the idle pool.
    pub reclaimed_semaphores: usize,
    /// Number of completed in-flight batches retired (including auxiliary fence-only batches).
    pub retired_batches: usize,
    /// Whether non-blocking `wgpu::Device::poll(wgpu::PollType::Poll)` ran during this call.
    pub polled_wgpu: bool,
}

/// Classification of the raw file descriptor returned by `vkGetSemaphoreFdKHR` or
/// `vkGetFenceFdKHR` with `VK_EXTERNAL_*_HANDLE_TYPE_SYNC_FD_BIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportedSyncFd {
    /// Vulkan returned `VK_SUCCESS` with `raw_fd == -1`, meaning the payload is already signaled
    /// and no wait FD is required.
    AlreadySignaled,
    /// Valid non-negative `sync_file` descriptor to wrap in [`OwnedFd`].
    Fd(i32),
}

/// Validates and classifies a raw FD returned by a Vulkan `SYNC_FD` export call.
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

/// Handle representing an imported client acquire synchronization fence (`SYNC_FD`) borrowed from
/// [`ExplicitSyncPool::import_acquire_sync_fd`].
///
/// In [`SyncMode::ImplicitFallback`] mode, this handle is a lightweight no-op (`is_noop() == true`).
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

    /// Returns `true` when this handle is an implicit-sync fallback no-op.
    #[must_use]
    pub const fn is_noop(&self) -> bool {
        self.semaphore.is_none()
    }

    /// Returns the underlying `VkSemaphore` when created in [`SyncMode::ExplicitSync`] mode.
    #[must_use]
    pub const fn raw_semaphore(&self) -> Option<vk::Semaphore> {
        self.semaphore
    }
}

/// Handle representing a release synchronization semaphore borrowed from
/// [`ExplicitSyncPool::prepare_release_sync`], ready to be signaled on GPU submission and exported
/// as a Linux `SYNC_FD`.
///
/// In [`SyncMode::ImplicitFallback`] mode, this handle is a lightweight no-op (`is_noop() == true`).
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

    /// Returns `true` when this handle is an implicit-sync fallback no-op.
    #[must_use]
    pub const fn is_noop(&self) -> bool {
        self.semaphore.is_none()
    }

    /// Returns the underlying `VkSemaphore` when created in [`SyncMode::ExplicitSync`] mode.
    #[must_use]
    pub const fn raw_semaphore(&self) -> Option<vk::Semaphore> {
        self.semaphore
    }
}

/// Outcome returned by [`ExplicitSyncPool::submit_wgpu_with_sync`].
#[derive(Debug)]
pub struct WgpuSyncSubmitResult {
    /// `wgpu` submission index tracking the submitted command buffers and any staged explicit-sync
    /// semaphores.
    pub submission: wgpu::SubmissionIndex,
    /// Exported Linux `sync_file` FD when a non-noop [`ReleaseSyncHandle`] was signaled and Vulkan
    /// returned a live descriptor, or `None` when no release handle was provided, operating in
    /// [`SyncMode::ImplicitFallback`], or Vulkan reported sentinel `fd == -1` (already signaled).
    pub release_sync_fd: Option<OwnedFd>,
}

/// Completion tracking mechanism for an in-flight synchronization batch.
enum BatchCompletion {
    /// Immediately reclaimable on the next [`ExplicitSyncPool::reclaim_completed`] call (never
    /// submitted to a raw Vulkan queue by this pool).
    Immediate,
    /// Tracked by a non-exported pooled `VkFence` polled non-blockingly via `vkGetFenceStatus`.
    VulkanFence(vk::Fence),
    /// Tracked by a `wgpu::SubmissionIndex` polled non-blockingly via `wgpu::Device::poll`.
    WgpuSubmission(wgpu::SubmissionIndex),
    /// An exported `VkFence` (reset by `vkGetFenceFdKHR` copy transference) whose queue completion
    /// is tracked by a companion non-exported `VkFence`.
    ExportedFencePair {
        exported: vk::Fence,
        completion: vk::Fence,
    },
    /// An exported `VkFence` whose companion completion fence submission failed. Never reclaimed
    /// via `wgpu::PollStatus::QueueEmpty` (which does not track raw `ash` submits); instead
    /// retried during [`ExplicitSyncPool::reclaim_completed`] or drained via `vkDeviceWaitIdle` on
    /// teardown.
    ExportedFenceUnfenced(vk::Fence),
    /// Consumed semaphores whose `wgpu::Queue::submit` unwound after `wgpu_hal::vulkan::Queue`
    /// already drained them (no `SubmissionIndex` available). Never reclaimed prematurely; drained
    /// via `vkDeviceWaitIdle` on teardown.
    Unfenced,
}

/// Teardown policy for [`VulkanSyncBackend::destroy_all`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeardownMode {
    /// Normal `destroy()` / `Drop`: wait for in-flight fences (or `vkDeviceWaitIdle` if un-fenced
    /// batches exist) and destroy only handles confirmed idle or `ERROR_DEVICE_LOST`.
    DrainAndDestroy,
    /// `GPU_LOST` non-blocking teardown: poll fence statuses without blocking and destroy only
    /// idle handles plus in-flight batches confirmed signaled or `ERROR_DEVICE_LOST`.
    GpuLostNonBlocking,
}

/// Raw Vulkan (`ash`) handles and allocated synchronization objects owned by [`ExplicitSyncPool`].
struct VulkanSyncBackend {
    device: ash::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    ext_fence_fd: ash::khr::external_fence_fd::Device,
    supports_fence_sync_fd_export: bool,
    /// Parallel to `SemaphorePoolTracker::slots`; `None` indicates a vacated slot.
    semaphores: Vec<Option<vk::Semaphore>>,
    /// Reusable non-exported `VkFence`s used to track `vkQueueSubmit` completion non-blockingly.
    idle_fences: Vec<vk::Fence>,
    /// Reusable `SYNC_FD`-exportable `VkFence`s for [`ExplicitSyncPool::export_fence_sync_fd`].
    idle_exportable_fences: Vec<vk::Fence>,
}

/// Bounded non-blocking explicit-sync semaphore and fence pool on a [`VulkanHostContext`].
///
/// # Drop Order
///
/// Must be dropped (or explicitly torn down via [`Self::destroy`] / [`Self::reset_for_gpu_lost`])
/// **before** the [`VulkanHostContext`] it was initialized from is dropped or recreated.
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
    /// Creates an [`ExplicitSyncPool`] using [`DEFAULT_MAX_SYNC_POOL_SIZE`] for `ctx`.
    ///
    /// Automatically selects [`SyncMode::ExplicitSync`] when `ctx.supports_explicit_sync()` is
    /// `true`, `ctx.interop()` is available, and the physical device supports `SYNC_FD` external
    /// semaphore import and export; otherwise falls back cleanly to [`SyncMode::ImplicitFallback`].
    #[must_use]
    pub fn new(ctx: &VulkanHostContext) -> Self {
        Self::with_max_pool_size(ctx, DEFAULT_MAX_SYNC_POOL_SIZE)
    }

    /// Creates an [`ExplicitSyncPool`] with an explicit upper bound `max_pool_size` on
    /// simultaneously allocated `VkSemaphore`s.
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

    /// Returns the active [`SyncMode`] of this pool.
    #[must_use]
    pub const fn mode(&self) -> SyncMode {
        self.mode
    }

    /// Returns `true` when hardware Vulkan explicit sync is active.
    #[must_use]
    pub const fn is_explicit(&self) -> bool {
        self.mode.is_explicit()
    }

    /// Returns `true` when [`Self::export_fence_sync_fd`] (`VK_KHR_external_fence_fd` with
    /// `SYNC_FD`) is supported by the active Vulkan physical device.
    #[must_use]
    pub fn supports_fence_sync_fd_export(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.supports_fence_sync_fd_export)
    }

    /// Returns a snapshot of current pool allocation and occupancy statistics.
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

    /// Returns the number of tracked in-flight submission batches (including auxiliary
    /// fence-only batches) currently awaiting completion.
    #[must_use]
    pub fn in_flight_batch_count(&self) -> usize {
        self.tracker.in_flight_batches.len()
    }

    /// Imports a client acquire `SYNC_FD` (obtained from `linux-drm-syncobj-v1` or
    /// `DMA_BUF_IOCTL_EXPORT_SYNC_FILE`) into a pooled binary `VkSemaphore`.
    ///
    /// - In [`SyncMode::ExplicitSync`] mode, borrows an idle semaphore (or allocates a new one up
    ///   to `max_pool_size`) and calls `vkImportSemaphoreFdKHR` with
    ///   `VK_SEMAPHORE_IMPORT_TEMPORARY_BIT`. File descriptor ownership transfers to Vulkan on
    ///   success and is closed cleanly on error with zero FD leaks or double-closes.
    /// - In [`SyncMode::ImplicitFallback`] mode, closes `fd` cleanly and returns a no-op
    ///   [`AcquireSyncHandle`].
    ///
    /// # Errors
    /// Returns [`GpuError::SyncObj`] if the pool has reached `max_pool_size`, semaphore creation
    /// fails, or `vkImportSemaphoreFdKHR` fails, or [`GpuError::DeviceLost`] if the Vulkan device
    /// reports `VK_ERROR_DEVICE_LOST`.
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

    /// Borrows a `SYNC_FD`-exportable binary `VkSemaphore` ready to be signaled on GPU submission.
    ///
    /// In [`SyncMode::ImplicitFallback`] mode, returns a graceful no-op [`ReleaseSyncHandle`].
    ///
    /// # Errors
    /// Returns [`GpuError::SyncObj`] if the pool has reached `max_pool_size` or semaphore creation
    /// fails, or [`GpuError::DeviceLost`] if the Vulkan device reports `VK_ERROR_DEVICE_LOST`.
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

    /// Submits wait/signal semaphores on `ctx`'s Vulkan queue (`interop.raw_queue()`), exports the
    /// signal `SYNC_FD` via `vkGetSemaphoreFdKHR` when `signal` is `Some`, and tracks all used
    /// semaphores as in-flight via a pooled `VkFence` with **zero** `vkQueueWaitIdle` calls.
    ///
    /// Callers must not invoke this concurrently with `wgpu::Queue::submit` from another thread
    /// (Vulkan external queue synchronization rule).
    ///
    /// Returns `Ok(None)` when:
    /// - operating in [`SyncMode::ImplicitFallback`] mode,
    /// - `signal` is `None` (or both `waits` is empty and `signal` is `None`), or
    /// - `vkGetSemaphoreFdKHR` returns `VK_SUCCESS` with sentinel `fd == -1`, indicating the
    ///   signaled payload has already completed and requires no wait FD.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true` or Vulkan reports
    /// `VK_ERROR_DEVICE_LOST`, or [`GpuError::SyncObj`] if any handle is stale/duplicated/from a
    /// different pool, queue submission fails, or `vkGetSemaphoreFdKHR` fails (in which case the
    /// signaled semaphore is marked for destruction on completion rather than returning to the
    /// idle pool).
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

        let interop = ctx.interop().ok_or_else(|| {
            GpuError::SyncObj("Vulkan interop handles unavailable for explicit sync".to_owned())
        })?;

        let SyncBatch {
            tokens,
            wait_sems,
            signal: signal_entry,
        } = self.validate_batch(waits, signal)?;
        if wait_sems.is_empty() && signal_entry.is_none() {
            return Ok(None);
        }

        let wait_stages = vec![ACQUIRE_WAIT_STAGE_MASK; wait_sems.len()];
        let signal_sem = signal_entry.map(|(_, sem)| sem);
        let signal_slice = signal_sem.as_slice();

        let Some(backend) = self.backend.as_mut() else {
            return Ok(None);
        };
        let fence = backend.acquire_completion_fence()?;

        let submit_info = vk::SubmitInfo::default()
            .wait_semaphores(&wait_sems)
            .wait_dst_stage_mask(&wait_stages)
            .signal_semaphores(signal_slice);

        if let Err(err) = backend.queue_submit(interop.raw_queue(), &[submit_info], fence) {
            // Submission failed; the fence was not submitted and can return to the idle pool.
            backend.idle_fences.push(fence);
            return Err(err);
        }

        // Track immediately after `vkQueueSubmit` succeeds so the fence and semaphores are
        // guaranteed to remain in-flight even if `vkGetSemaphoreFdKHR` fails below.
        let _ = self
            .tracker
            .mark_in_flight(&tokens, BatchCompletion::VulkanFence(fence));

        self.export_signal(signal_entry)
    }

    /// Submits `command_buffers` through `ctx.queue().submit(...)` with `waits` staged as Vulkan
    /// wait semaphores (`TOP_OF_PIPE`) and optional `signal` staged as a Vulkan signal semaphore
    /// inside the **same** `vkQueueSubmit` call via `wgpu_hal::vulkan::Queue`.
    ///
    /// This eliminates the two extra raw `vkQueueSubmit`s (and extra completion `VkFence`s) per
    /// composited frame while preserving strict Vulkan ordering:
    /// 1. Client acquire `SYNC_FD` wait semaphores complete before `TOP_OF_PIPE` (strictly before
    ///    pre-scene `vkCmdPipelineBarrier` acquire transitions).
    /// 2. All submitted command buffers (`[pre_barrier?, scene_cmd, post_barrier?]`) execute.
    /// 3. The release semaphore signals after all command buffers finish and is immediately
    ///    exported via `vkGetSemaphoreFdKHR` as a `SYNC_FD` for client release timelines and KMS
    ///    `IN_FENCE_FD`.
    /// 4. Consumed semaphores are retired against the returned [`wgpu::SubmissionIndex`] and
    ///    reclaimed non-blockingly by [`Self::reclaim_completed`].
    ///
    /// On any error before submission, every owned [`AcquireSyncHandle`] / [`ReleaseSyncHandle`]
    /// passed in is cancelled cleanly so callers cannot leak pooled semaphores.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true` or Vulkan reports
    /// `VK_ERROR_DEVICE_LOST`, or [`GpuError::SyncObj`] if any handle is stale/duplicated/from a
    /// different pool, `wgpu::Queue::submit` did not consume staged semaphores, or
    /// `vkGetSemaphoreFdKHR` fails.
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
        if !stage_wgpu_queue_semaphores(ctx.queue(), &batch.wait_sems, batch.signal_sem()) {
            // Non-Vulkan HAL: bracket the wgpu submission with raw queue submits.
            if !batch.wait_sems.is_empty()
                && let Err(err) = self.submit_wait_and_signal_batch(ctx, &waits, None)
            {
                self.cancel_handles(waits, signal);
                return Err(err);
            }
            let submission = ctx.queue().submit(command_buffers);
            let release_sync_fd = self.submit_raw_signal(ctx, signal)?;
            return Ok(WgpuSyncSubmitResult {
                submission,
                release_sync_fd,
            });
        }
        self.submit_staged(ctx, command_buffers, &batch)
    }

    /// Submits a `SYNC_FD`-exportable `VkFence` on `ctx`'s Vulkan queue and exports its Linux
    /// `sync_file` FD via `vkGetFenceFdKHR`, suitable for DRM/KMS atomic commit `IN_FENCE_FD`
    /// handoff after a `wgpu::Queue::submit`.
    ///
    /// Completion of the submitted fence is tracked non-blockingly via a companion completion
    /// fence so the exported fence is recycled safely on [`Self::reclaim_completed`].
    ///
    /// Returns `Ok(None)` in [`SyncMode::ImplicitFallback`] mode or when `vkGetFenceFdKHR`
    /// returns `VK_SUCCESS` with sentinel `fd == -1` (already signaled).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true` or Vulkan reports
    /// `VK_ERROR_DEVICE_LOST`, or [`GpuError::SyncObj`] if `SYNC_FD` fence export is unsupported
    /// or `vkQueueSubmit` / `vkGetFenceFdKHR` fails.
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

        let interop = ctx.interop().ok_or_else(|| {
            GpuError::SyncObj("Vulkan interop handles unavailable for fence export".to_owned())
        })?;
        let Some(backend) = self.backend.as_mut() else {
            return Ok(None);
        };
        if !backend.supports_fence_sync_fd_export {
            return Err(GpuError::SyncObj(
                "Vulkan physical device does not support SYNC_FD fence export".to_owned(),
            ));
        }

        let export_fence = backend.acquire_exportable_fence()?;
        let completion_fence = match backend.acquire_completion_fence() {
            Ok(fence) => fence,
            Err(err) => {
                backend.idle_exportable_fences.push(export_fence);
                return Err(err);
            }
        };

        if let Err(err) = backend.queue_submit(interop.raw_queue(), &[], export_fence) {
            backend.idle_exportable_fences.push(export_fence);
            backend.idle_fences.push(completion_fence);
            return Err(err);
        }

        // Export `SYNC_FD` immediately after queue submission (copy transference resets
        // `export_fence`'s payload, so we track completion with `completion_fence`).
        let exported_res = backend.export_fence_sync_fd(export_fence);

        // Submit companion completion fence on the same FIFO queue so we know when `export_fence`
        // is safe to reuse or destroy. If this fails, hold `export_fence` as unfenced (never
        // relying on `wgpu::PollStatus::QueueEmpty`) and retry on `reclaim_completed` or drain on
        // teardown.
        if let Err(err) = backend.queue_submit(interop.raw_queue(), &[], completion_fence) {
            warn!(
                error = %err,
                "companion completion fence submit failed; deferring exported fence reclamation"
            );
            backend.idle_fences.push(completion_fence);
            self.tracker
                .push_auxiliary_batch(BatchCompletion::ExportedFenceUnfenced(export_fence));
        } else {
            self.tracker
                .push_auxiliary_batch(BatchCompletion::ExportedFencePair {
                    exported: export_fence,
                    completion: completion_fence,
                });
        }

        exported_res
    }

    /// Marks `waits` and optional `signal` as in-flight, tagged with an optional
    /// [`wgpu::SubmissionIndex`] so [`Self::reclaim_completed`] recycles them without blocking
    /// once the submission finishes.
    ///
    /// Handles that were already transitioned to in-flight by
    /// [`Self::submit_wait_and_signal_batch`] or [`Self::submit_wgpu_with_sync`] (or no-op handles
    /// in [`SyncMode::ImplicitFallback`]) are safely ignored so callers cannot double-track a
    /// semaphore.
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

    /// Cancels an unsubmitted [`AcquireSyncHandle`], destroying its semaphore so any unwaited
    /// temporary `SYNC_FD` payload cannot leak into a subsequent release semaphore.
    ///
    /// Has no effect in [`SyncMode::ImplicitFallback`] mode or if the handle was already
    /// submitted/retired.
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

    /// Cancels an unsubmitted [`ReleaseSyncHandle`], returning its clean unsignaled semaphore back
    /// to the idle pool immediately.
    ///
    /// Has no effect in [`SyncMode::ImplicitFallback`] mode or if the handle was already
    /// submitted/retired.
    pub fn cancel_release(&mut self, handle: ReleaseSyncHandle) {
        if let Some(token) = handle.token {
            self.cancel_release_token(token);
        }
    }

    fn cancel_release_token(&mut self, token: SlotToken) {
        let _ = self.tracker.return_to_idle(token);
    }

    /// Non-blockingly polls GPU completion and moves completed in-flight semaphores (and fences)
    /// back into the idle pool.
    ///
    /// Also drives one non-blocking `wgpu::Device::poll(wgpu::PollType::Poll)` whenever
    /// `!ctx.gpu_lost()` — even when no `BatchCompletion::WgpuSubmission` batches are currently
    /// tracked (for example when `VulkanFence` / `ExportedFencePair` is active or after surfaces
    /// and panels close with 0 in-flight explicit-sync batches) — so `wgpu-core` continuously
    /// retires completed submissions and frees deferred GPU resource drops without stalling VSync.
    ///
    /// Semaphores that could not be reset after signaling (for example after a failed
    /// `vkGetSemaphoreFdKHR`) are destroyed and vacated on completion rather than returned to the
    /// idle pool.
    ///
    /// Never calls `vkQueueWaitIdle` or blocks waiting for GPU work. Returns the number of
    /// healthy semaphores reclaimed into the idle pool.
    pub fn reclaim_completed(&mut self, ctx: &VulkanHostContext) -> usize {
        self.reclaim_completed_with_report(ctx).reclaimed_semaphores
    }

    /// Tears down stale Vulkan semaphores and fences without blocking on in-flight GPU work in
    /// response to a `GPU_LOST` event, switching this pool to [`SyncMode::ImplicitFallback`]
    /// until recreated via [`Self::new`] / [`Self::with_max_pool_size`].
    ///
    /// Non-blockingly polls in-flight fence statuses so handles that are idle, signaled, or
    /// confirmed `VK_ERROR_DEVICE_LOST` are destroyed immediately, while any handle still
    /// executing on a live device (such as after a synthetic [`VulkanHostContext::mark_lost`]) is
    /// skipped rather than destroyed while in-use.
    ///
    /// Call this **before** calling [`VulkanHostContext::recreate`] so handles are destroyed
    /// while the lost `VkDevice` handle is still valid. Calling [`Self::reset_for_gpu_lost`]
    /// multiple times is safe and idempotent.
    pub fn reset_for_gpu_lost(&mut self) {
        self.teardown(TeardownMode::GpuLostNonBlocking);
    }

    /// Explicitly drains any in-flight work (waiting on fences, or `vkDeviceWaitIdle` if un-fenced
    /// batches exist) and destroys all Vulkan semaphores and fences confirmed safe to destroy.
    ///
    /// Safe and idempotent to call before dropping [`VulkanHostContext`]; [`Drop`] also invokes
    /// this automatically if not already called.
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

/// Initializes the Vulkan explicit sync backend when supported by `ctx`, or selects
/// [`SyncMode::ImplicitFallback`].
fn init_backend_for_context(ctx: &VulkanHostContext) -> (SyncMode, Option<VulkanSyncBackend>) {
    if !ctx.supports_explicit_sync() {
        return (SyncMode::ImplicitFallback, None);
    }
    let Some(interop) = ctx.interop() else {
        return (SyncMode::ImplicitFallback, None);
    };

    let (sem_import_export, fence_export) = probe_sync_fd_capabilities(ctx.adapter(), interop);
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

    (
        SyncMode::ExplicitSync,
        Some(VulkanSyncBackend {
            device,
            ext_sem_fd,
            ext_fence_fd,
            supports_fence_sync_fd_export: fence_export,
            semaphores: Vec::new(),
            idle_fences: Vec::new(),
            idle_exportable_fences: Vec::new(),
        }),
    )
}

/// Probes whether the physical device supports Vulkan 1.1+ `SYNC_FD` external semaphore
/// import/export and `SYNC_FD` external fence export.
#[expect(
    unsafe_code,
    reason = "probing Vulkan 1.1 SYNC_FD external semaphore/fence capabilities requires unsafe adapter.as_hal and vkGetPhysicalDeviceExternalSemaphoreProperties / vkGetPhysicalDeviceExternalFenceProperties"
)]
fn probe_sync_fd_capabilities(
    adapter: &wgpu::Adapter,
    interop: &VulkanInteropHandles,
) -> (bool, bool) {
    // SAFETY: `adapter` is alive for the duration of this guard and belongs to `VulkanHostContext`.
    let Some(hal_adapter_guard) = (unsafe { adapter.as_hal::<wgpu_hal::api::Vulkan>() }) else {
        return (false, false);
    };
    let hal_adapter: &wgpu_hal::vulkan::Adapter = &hal_adapter_guard;
    let instance_version = hal_adapter.shared_instance().instance_api_version();
    let device_version = hal_adapter
        .physical_device_capabilities()
        .properties()
        .api_version;
    drop(hal_adapter_guard);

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
