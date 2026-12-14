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

use std::collections::VecDeque;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ash::vk;
use tracing::{debug, warn};

use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::error::GpuError;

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

/// Generational slot token identifying a semaphore slot inside a specific [`SemaphorePoolTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SlotToken {
    pool_id: u64,
    index: usize,
    generation: u64,
}

/// Lifecycle state of a single semaphore slot in [`SemaphorePoolTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    /// Sitting in the idle FIFO ring ready for reuse.
    Idle,
    /// Checked out via [`AcquireSyncHandle`] or [`ReleaseSyncHandle`], awaiting submission or
    /// cancellation.
    Acquired,
    /// Submitted to the GPU and awaiting completion before returning to [`Self::Idle`] (or
    /// [`Self::Vacant`] if flagged for destruction on reclaim).
    InFlight,
    /// Destroyed/vacated slot whose `VkSemaphore` was discarded (for example after cancelling an
    /// unwaited imported `SYNC_FD` semaphore or after a failed `vkGetSemaphoreFdKHR`) and may be
    /// recreated on future acquisition.
    Vacant,
}

/// Metadata tracked per slot in [`SemaphorePoolTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SlotMeta {
    generation: u64,
    state: SlotState,
}

/// Outcome of requesting a semaphore slot from [`SemaphorePoolTracker::acquire`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcquireOutcome {
    /// Reused an existing allocated `VkSemaphore` from the idle ring.
    Reused(SlotToken),
    /// Reserved a brand-new or vacated slot; caller must allocate a fresh `VkSemaphore` for
    /// `token.index` (and roll back via [`SemaphorePoolTracker::rollback_new`] on failure).
    AllocateNew {
        token: SlotToken,
        reused_vacant_index: bool,
    },
}

/// Entry tracked inside an [`InFlightBatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InFlightSlot {
    token: SlotToken,
    /// When `true`, the semaphore cannot be returned to `idle` upon completion (for example
    /// because `vkGetSemaphoreFdKHR` failed after signaling it) and must be destroyed and vacated
    /// once its GPU submission finishes.
    destroy_on_reclaim: bool,
}

/// In-flight submission batch associating zero or more semaphore slots with a completion marker.
#[derive(Debug)]
struct InFlightBatch<C> {
    slots: Vec<InFlightSlot>,
    completion: C,
}

/// Result returned by [`SemaphorePoolTracker::reclaim_where`].
#[derive(Debug)]
struct ReclaimOutcome<C> {
    /// Number of healthy semaphores returned to the `idle` ring.
    reclaimed_to_idle: usize,
    /// Slot indices whose semaphores were flagged `destroy_on_reclaim` and transitioned to
    /// `Vacant`; caller must call `vkDestroySemaphore` for each index.
    vacated_slot_indices: Vec<usize>,
    /// Completion markers belonging to the finished batches.
    completions: Vec<C>,
}

/// Pure, zero-`unsafe` bounded ring and state-machine tracker for pooled semaphore slots.
///
/// Enforces strict state transitions (`Idle` → `Acquired` → `InFlight` → `Idle` / `Vacant`, plus
/// `Acquired` → `Idle` / `Vacant` on cancellation), cross-pool handle isolation via `pool_id`,
/// and a hard `max_pool_size` allocation cap.
#[derive(Debug)]
struct SemaphorePoolTracker<C> {
    pool_id: u64,
    max_pool_size: usize,
    slots: Vec<SlotMeta>,
    idle: VecDeque<usize>,
    vacant: VecDeque<usize>,
    in_flight_batches: VecDeque<InFlightBatch<C>>,
    in_flight_semaphores: usize,
    total_allocated: usize,
}

impl<C> SemaphorePoolTracker<C> {
    fn new(pool_id: u64, max_pool_size: usize) -> Self {
        Self {
            pool_id,
            max_pool_size,
            slots: Vec::new(),
            idle: VecDeque::new(),
            vacant: VecDeque::new(),
            in_flight_batches: VecDeque::new(),
            in_flight_semaphores: 0,
            total_allocated: 0,
        }
    }

    const fn max_pool_size(&self) -> usize {
        self.max_pool_size
    }

    fn idle_count(&self) -> usize {
        self.idle.len()
    }

    const fn in_flight_count(&self) -> usize {
        self.in_flight_semaphores
    }

    const fn total_allocated(&self) -> usize {
        self.total_allocated
    }

    fn acquire(&mut self) -> Result<AcquireOutcome, GpuError> {
        if let Some(index) = self.idle.pop_front() {
            let meta = &mut self.slots[index];
            debug_assert_eq!(meta.state, SlotState::Idle);
            meta.generation = meta.generation.wrapping_add(1).max(1);
            meta.state = SlotState::Acquired;
            return Ok(AcquireOutcome::Reused(SlotToken {
                pool_id: self.pool_id,
                index,
                generation: meta.generation,
            }));
        }

        if self.total_allocated >= self.max_pool_size {
            return Err(GpuError::SyncObj(format!(
                "explicit sync semaphore pool exhausted (allocated {}/{})",
                self.total_allocated, self.max_pool_size
            )));
        }

        if let Some(index) = self.vacant.pop_front() {
            let meta = &mut self.slots[index];
            debug_assert_eq!(meta.state, SlotState::Vacant);
            meta.generation = meta.generation.wrapping_add(1).max(1);
            meta.state = SlotState::Acquired;
            self.total_allocated += 1;
            return Ok(AcquireOutcome::AllocateNew {
                token: SlotToken {
                    pool_id: self.pool_id,
                    index,
                    generation: meta.generation,
                },
                reused_vacant_index: true,
            });
        }

        let index = self.slots.len();
        self.slots.push(SlotMeta {
            generation: 1,
            state: SlotState::Acquired,
        });
        self.total_allocated += 1;
        Ok(AcquireOutcome::AllocateNew {
            token: SlotToken {
                pool_id: self.pool_id,
                index,
                generation: 1,
            },
            reused_vacant_index: false,
        })
    }

    fn rollback_new(&mut self, token: SlotToken, reused_vacant_index: bool) {
        if token.pool_id != self.pool_id {
            return;
        }
        let is_last = token.index + 1 == self.slots.len();
        if let Some(meta) = self.slots.get_mut(token.index)
            && meta.generation == token.generation
            && meta.state == SlotState::Acquired
        {
            self.total_allocated = self.total_allocated.saturating_sub(1);
            if !reused_vacant_index && is_last {
                self.slots.pop();
            } else {
                meta.generation = meta.generation.wrapping_add(1).max(1);
                meta.state = SlotState::Vacant;
                self.vacant.push_back(token.index);
            }
        }
    }

    fn is_acquired(&self, token: SlotToken) -> bool {
        token.pool_id == self.pool_id
            && self.slots.get(token.index).is_some_and(|meta| {
                meta.generation == token.generation && meta.state == SlotState::Acquired
            })
    }

    fn return_to_idle(&mut self, token: SlotToken) -> bool {
        if token.pool_id != self.pool_id {
            return false;
        }
        let Some(meta) = self.slots.get_mut(token.index) else {
            return false;
        };
        if meta.generation != token.generation || meta.state != SlotState::Acquired {
            return false;
        }
        meta.generation = meta.generation.wrapping_add(1).max(1);
        meta.state = SlotState::Idle;
        self.idle.push_back(token.index);
        true
    }

    fn vacate_acquired(&mut self, token: SlotToken) -> bool {
        if token.pool_id != self.pool_id {
            return false;
        }
        let Some(meta) = self.slots.get_mut(token.index) else {
            return false;
        };
        if meta.generation != token.generation || meta.state != SlotState::Acquired {
            return false;
        }
        meta.generation = meta.generation.wrapping_add(1).max(1);
        meta.state = SlotState::Vacant;
        self.total_allocated = self.total_allocated.saturating_sub(1);
        self.vacant.push_back(token.index);
        true
    }

    /// Transitions all `tokens` currently in [`SlotState::Acquired`] to [`SlotState::InFlight`]
    /// and records an in-flight batch tagged with `completion`.
    ///
    /// Stale, cross-pool, or already-in-flight tokens are ignored. If no tokens transitioned, no
    /// batch is enqueued and `0` is returned.
    fn mark_in_flight(&mut self, tokens: &[SlotToken], completion: C) -> usize {
        let mut accepted = Vec::with_capacity(tokens.len());
        for &token in tokens {
            if token.pool_id != self.pool_id {
                continue;
            }
            let Some(meta) = self.slots.get_mut(token.index) else {
                continue;
            };
            if meta.generation == token.generation && meta.state == SlotState::Acquired {
                meta.state = SlotState::InFlight;
                accepted.push(InFlightSlot {
                    token,
                    destroy_on_reclaim: false,
                });
            }
        }
        let count = accepted.len();
        if count == 0 {
            return 0;
        }
        self.in_flight_semaphores += count;
        self.in_flight_batches.push_back(InFlightBatch {
            slots: accepted,
            completion,
        });
        count
    }

    /// Flags an already in-flight semaphore slot to be destroyed and vacated (rather than
    /// returned to `idle`) once its submission finishes.
    ///
    /// Used when `vkGetSemaphoreFdKHR` fails after `vkQueueSubmit` already signaled the semaphore,
    /// preventing a permanently signaled binary semaphore from poisoning the idle pool.
    fn mark_in_flight_slot_for_destruction(&mut self, target: SlotToken) -> bool {
        if target.pool_id != self.pool_id {
            return false;
        }
        for batch in self.in_flight_batches.iter_mut().rev() {
            for slot in &mut batch.slots {
                if slot.token == target {
                    slot.destroy_on_reclaim = true;
                    return true;
                }
            }
        }
        false
    }

    /// Tracks an auxiliary completion item (such as an exported fence pair) with zero associated
    /// semaphores.
    fn push_auxiliary_batch(&mut self, completion: C) {
        self.in_flight_batches.push_back(InFlightBatch {
            slots: Vec::new(),
            completion,
        });
    }

    /// Reclaims every in-flight batch for which `is_complete` returns `true`, moving healthy
    /// semaphores back to [`SlotState::Idle`] and vacating any slots flagged `destroy_on_reclaim`.
    fn reclaim_where(&mut self, mut is_complete: impl FnMut(&mut C) -> bool) -> ReclaimOutcome<C> {
        let mut reclaimed_to_idle = 0;
        let mut vacated_slot_indices = Vec::new();
        let mut completions = Vec::new();
        let batch_count = self.in_flight_batches.len();

        for _ in 0..batch_count {
            let Some(mut batch) = self.in_flight_batches.pop_front() else {
                break;
            };
            if is_complete(&mut batch.completion) {
                for entry in batch.slots {
                    let token = entry.token;
                    if token.pool_id == self.pool_id
                        && let Some(meta) = self.slots.get_mut(token.index)
                        && meta.generation == token.generation
                        && meta.state == SlotState::InFlight
                    {
                        meta.generation = meta.generation.wrapping_add(1).max(1);
                        self.in_flight_semaphores = self.in_flight_semaphores.saturating_sub(1);
                        if entry.destroy_on_reclaim {
                            meta.state = SlotState::Vacant;
                            self.total_allocated = self.total_allocated.saturating_sub(1);
                            self.vacant.push_back(token.index);
                            vacated_slot_indices.push(token.index);
                        } else {
                            meta.state = SlotState::Idle;
                            self.idle.push_back(token.index);
                            reclaimed_to_idle += 1;
                        }
                    }
                }
                completions.push(batch.completion);
            } else {
                self.in_flight_batches.push_back(batch);
            }
        }

        ReclaimOutcome {
            reclaimed_to_idle,
            vacated_slot_indices,
            completions,
        }
    }

    /// Extracts all non-in-flight (`Idle` / `Acquired`) slot indices and all in-flight batches
    /// for teardown, then clears the tracker.
    fn drain_for_teardown(&mut self) -> (Vec<usize>, Vec<InFlightBatch<C>>) {
        let non_in_flight_slots: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, meta)| {
                matches!(meta.state, SlotState::Idle | SlotState::Acquired).then_some(idx)
            })
            .collect();
        let batches: Vec<InFlightBatch<C>> = self.in_flight_batches.drain(..).collect();
        self.clear();
        (non_in_flight_slots, batches)
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.idle.clear();
        self.vacant.clear();
        self.in_flight_batches.clear();
        self.in_flight_semaphores = 0;
        self.total_allocated = 0;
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

impl VulkanSyncBackend {
    #[expect(
        unsafe_code,
        reason = "creating a SYNC_FD-exportable VkSemaphore requires unsafe ash::Device::create_semaphore"
    )]
    fn create_exportable_semaphore(&self) -> Result<vk::Semaphore, GpuError> {
        let mut export_info = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let create_info = vk::SemaphoreCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled on `self.device`, `SYNC_FD` support
        // was probed at pool initialization, and `export_info` stays live on the stack across the
        // `vkCreateSemaphore` call.
        unsafe { self.device.create_semaphore(&create_info, None) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkCreateSemaphore failed: {err}"))
            }
        })
    }

    #[expect(
        unsafe_code,
        reason = "destroying a VkSemaphore requires unsafe ash::Device::destroy_semaphore"
    )]
    fn destroy_semaphore(&self, semaphore: vk::Semaphore) {
        // SAFETY: `semaphore` was created on `self.device` and is guaranteed not to be referenced
        // by any pending GPU submission (either idle/acquired, drained via fence/device wait, or
        // the device reported `VK_ERROR_DEVICE_LOST`).
        unsafe { self.device.destroy_semaphore(semaphore, None) };
    }

    #[expect(
        unsafe_code,
        reason = "creating a completion-tracking VkFence requires unsafe ash::Device::create_fence"
    )]
    fn acquire_completion_fence(&mut self) -> Result<vk::Fence, GpuError> {
        if let Some(fence) = self.idle_fences.pop() {
            return Ok(fence);
        }
        let create_info = vk::FenceCreateInfo::default();
        // SAFETY: `self.device` is live and `create_info` has no dangling pointers.
        unsafe { self.device.create_fence(&create_info, None) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkCreateFence failed: {err}"))
            }
        })
    }

    #[expect(
        unsafe_code,
        reason = "creating a SYNC_FD-exportable VkFence requires unsafe ash::Device::create_fence"
    )]
    fn acquire_exportable_fence(&mut self) -> Result<vk::Fence, GpuError> {
        if let Some(fence) = self.idle_exportable_fences.pop() {
            return Ok(fence);
        }
        let mut export_info = vk::ExportFenceCreateInfo::default()
            .handle_types(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
        let create_info = vk::FenceCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `VK_KHR_external_fence_fd` is enabled on `self.device`, `SYNC_FD` fence export
        // was verified supported, and `export_info` lives on the stack across `vkCreateFence`.
        unsafe { self.device.create_fence(&create_info, None) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkCreateFence (exportable) failed: {err}"))
            }
        })
    }

    #[expect(
        unsafe_code,
        reason = "checking VkFence completion status requires unsafe ash::Device::get_fence_status"
    )]
    fn is_fence_signaled(&self, fence: vk::Fence) -> Result<bool, vk::Result> {
        // SAFETY: `fence` is a valid `VkFence` created on `self.device`.
        unsafe { self.device.get_fence_status(fence) }
    }

    #[expect(
        unsafe_code,
        reason = "resetting a completed VkFence for pool reuse requires unsafe ash::Device::reset_fences"
    )]
    fn recycle_completion_fence(&mut self, fence: vk::Fence) {
        // SAFETY: `fence` is a valid `VkFence` on `self.device` whose queue submission has
        // already completed.
        if let Err(err) = unsafe { self.device.reset_fences(&[fence]) } {
            warn!(error = %err, "vkResetFences failed; destroying completion fence");
            self.destroy_fence(fence);
        } else {
            self.idle_fences.push(fence);
        }
    }

    #[expect(
        unsafe_code,
        reason = "resetting a completed exportable VkFence for pool reuse requires unsafe ash::Device::reset_fences"
    )]
    fn recycle_exportable_fence(&mut self, fence: vk::Fence) {
        // SAFETY: `fence` is a valid `VkFence` on `self.device` whose queue submission has
        // already completed.
        if let Err(err) = unsafe { self.device.reset_fences(&[fence]) } {
            warn!(error = %err, "vkResetFences failed; destroying exportable fence");
            self.destroy_fence(fence);
        } else {
            self.idle_exportable_fences.push(fence);
        }
    }

    #[expect(
        unsafe_code,
        reason = "destroying a VkFence requires unsafe ash::Device::destroy_fence"
    )]
    fn destroy_fence(&self, fence: vk::Fence) {
        // SAFETY: `fence` was created on `self.device` and is guaranteed not to be referenced by
        // any pending GPU submission (either idle, signaled/drained, or `VK_ERROR_DEVICE_LOST`).
        unsafe { self.device.destroy_fence(fence, None) };
    }

    #[expect(
        unsafe_code,
        reason = "waiting on in-flight fences during pool teardown requires unsafe ash::Device::wait_for_fences"
    )]
    fn wait_fences_for_teardown(&self, fences: &[vk::Fence]) -> Result<(), vk::Result> {
        if fences.is_empty() {
            return Ok(());
        }
        // SAFETY: Every fence in `fences` is a valid `VkFence` created on `self.device`.
        unsafe {
            self.device
                .wait_for_fences(fences, true, TEARDOWN_FENCE_WAIT_TIMEOUT_NS)
        }
    }

    #[expect(
        unsafe_code,
        reason = "draining un-fenced in-flight batches during pool teardown requires unsafe ash::Device::device_wait_idle"
    )]
    fn device_wait_idle_for_teardown(&self) -> Result<(), vk::Result> {
        // SAFETY: `self.device` is a live `VkDevice` handle owned by `VulkanHostContext` (which
        // outlives `ExplicitSyncPool` per the drop-order invariant).
        unsafe { self.device.device_wait_idle() }
    }

    #[expect(
        unsafe_code,
        reason = "importing a SYNC_FD into a VkSemaphore requires unsafe vkImportSemaphoreFdKHR and OwnedFd::from_raw_fd on error"
    )]
    fn import_sync_fd(&self, semaphore: vk::Semaphore, fd: OwnedFd) -> Result<(), GpuError> {
        let raw_fd = fd.into_raw_fd();
        let import_info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(semaphore)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .fd(raw_fd);

        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled on `self.device`, `semaphore` is an
        // idle `VkSemaphore` owned by this pool, and `raw_fd` is an open owned file descriptor
        // whose ownership transfers to Vulkan if and only if `vkImportSemaphoreFdKHR` succeeds.
        let result = unsafe { self.ext_sem_fd.import_semaphore_fd(&import_info) };
        if let Err(err) = result {
            // SAFETY: `vkImportSemaphoreFdKHR` failed, so Vulkan did not take ownership of
            // `raw_fd`; re-wrapping it in `OwnedFd` closes the descriptor once on drop without
            // leaking or double-closing.
            let _closed = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            return Err(if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkImportSemaphoreFdKHR failed: {err}"))
            });
        }
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "exporting a SYNC_FD from a signaled VkSemaphore requires unsafe vkGetSemaphoreFdKHR and OwnedFd::from_raw_fd"
    )]
    fn export_semaphore_sync_fd(
        &self,
        semaphore: vk::Semaphore,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let get_info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);

        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled on `self.device`, `semaphore` was
        // created with `ExportSemaphoreCreateInfo(SYNC_FD)`, and a queue submission signaling
        // `semaphore` has just been submitted.
        let raw_fd = unsafe { self.ext_sem_fd.get_semaphore_fd(&get_info) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkGetSemaphoreFdKHR failed: {err}"))
            }
        })?;

        match classify_exported_sync_fd(raw_fd, "vkGetSemaphoreFdKHR")? {
            ExportedSyncFd::AlreadySignaled => Ok(None),
            ExportedSyncFd::Fd(valid_fd) => {
                // SAFETY: `valid_fd` is a freshly exported, non-negative, caller-owned Linux
                // `sync_file` descriptor returned by `vkGetSemaphoreFdKHR`.
                Ok(Some(unsafe { OwnedFd::from_raw_fd(valid_fd) }))
            }
        }
    }

    #[expect(
        unsafe_code,
        reason = "exporting a SYNC_FD from a submitted VkFence requires unsafe vkGetFenceFdKHR and OwnedFd::from_raw_fd"
    )]
    fn export_fence_sync_fd(&self, fence: vk::Fence) -> Result<Option<OwnedFd>, GpuError> {
        let get_info = vk::FenceGetFdInfoKHR::default()
            .fence(fence)
            .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);

        // SAFETY: `VK_KHR_external_fence_fd` is enabled on `self.device`, `fence` was created
        // with `ExportFenceCreateInfo(SYNC_FD)`, and a queue submission signaling `fence` has
        // just been submitted.
        let raw_fd = unsafe { self.ext_fence_fd.get_fence_fd(&get_info) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkGetFenceFdKHR failed: {err}"))
            }
        })?;

        match classify_exported_sync_fd(raw_fd, "vkGetFenceFdKHR")? {
            ExportedSyncFd::AlreadySignaled => Ok(None),
            ExportedSyncFd::Fd(valid_fd) => {
                // SAFETY: `valid_fd` is a freshly exported, non-negative, caller-owned Linux
                // `sync_file` descriptor returned by `vkGetFenceFdKHR`.
                Ok(Some(unsafe { OwnedFd::from_raw_fd(valid_fd) }))
            }
        }
    }

    #[expect(
        unsafe_code,
        reason = "submitting explicit sync wait/signal semaphores and fences requires unsafe ash::Device::queue_submit"
    )]
    fn queue_submit(
        &self,
        raw_queue: vk::Queue,
        submits: &[vk::SubmitInfo<'_>],
        fence: vk::Fence,
    ) -> Result<(), GpuError> {
        // SAFETY: `raw_queue` belongs to `self.device`, all semaphores in `submits` and `fence`
        // are valid handles created on `self.device`, and callers externally synchronize queue
        // submissions on the compositor render thread.
        unsafe { self.device.queue_submit(raw_queue, submits, fence) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkQueueSubmit failed: {err}"))
            }
        })
    }

    fn destroy_batch_handles(&mut self, batch: &InFlightBatch<BatchCompletion>) {
        match batch.completion {
            BatchCompletion::Immediate
            | BatchCompletion::WgpuSubmission(_)
            | BatchCompletion::Unfenced => {}
            BatchCompletion::VulkanFence(fence) => {
                self.destroy_fence(fence);
            }
            BatchCompletion::ExportedFencePair {
                exported,
                completion,
            } => {
                self.destroy_fence(exported);
                self.destroy_fence(completion);
            }
            BatchCompletion::ExportedFenceUnfenced(exported) => {
                self.destroy_fence(exported);
            }
        }
        for entry in &batch.slots {
            if let Some(slot) = self.semaphores.get_mut(entry.token.index)
                && let Some(sem) = slot.take()
            {
                self.destroy_semaphore(sem);
            }
        }
    }

    fn fence_safe_to_destroy_nonblocking(&self, fence: vk::Fence) -> bool {
        matches!(
            self.is_fence_signaled(fence),
            Ok(true) | Err(vk::Result::ERROR_DEVICE_LOST)
        )
    }

    fn destroy_all(
        &mut self,
        non_in_flight_slots: Vec<usize>,
        in_flight_batches: Vec<InFlightBatch<BatchCompletion>>,
        mode: TeardownMode,
    ) {
        // Step 1: Always destroy idle fences and non-in-flight (`Idle` / `Acquired`) semaphores;
        // none of these are referenced by any pending GPU submission.
        for fence in std::mem::take(&mut self.idle_fences) {
            self.destroy_fence(fence);
        }
        for fence in std::mem::take(&mut self.idle_exportable_fences) {
            self.destroy_fence(fence);
        }
        for idx in non_in_flight_slots {
            if let Some(slot) = self.semaphores.get_mut(idx)
                && let Some(sem) = slot.take()
            {
                self.destroy_semaphore(sem);
            }
        }

        if in_flight_batches.is_empty() {
            self.semaphores.clear();
            return;
        }

        // Step 2: Drain / check in-flight batches and only destroy handles confirmed finished or
        // belonging to a truly lost device (`VK_ERROR_DEVICE_LOST`).
        match mode {
            TeardownMode::DrainAndDestroy => {
                let has_unfenced = in_flight_batches.iter().any(|batch| {
                    matches!(
                        batch.completion,
                        BatchCompletion::WgpuSubmission(_)
                            | BatchCompletion::ExportedFenceUnfenced(_)
                            | BatchCompletion::Unfenced
                    )
                });

                if has_unfenced {
                    match self.device_wait_idle_for_teardown() {
                        Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST) => {
                            for batch in &in_flight_batches {
                                self.destroy_batch_handles(batch);
                            }
                        }
                        Err(err) => {
                            warn!(
                                error = %err,
                                batch_count = in_flight_batches.len(),
                                "vkDeviceWaitIdle failed during ExplicitSyncPool teardown; skipping destruction of still-in-flight handles"
                            );
                        }
                    }
                } else {
                    let wait_fences: Vec<vk::Fence> = in_flight_batches
                        .iter()
                        .filter_map(|batch| match batch.completion {
                            BatchCompletion::VulkanFence(fence) => Some(fence),
                            BatchCompletion::ExportedFencePair { completion, .. } => {
                                Some(completion)
                            }
                            BatchCompletion::Immediate
                            | BatchCompletion::WgpuSubmission(_)
                            | BatchCompletion::ExportedFenceUnfenced(_)
                            | BatchCompletion::Unfenced => None,
                        })
                        .collect();

                    match self.wait_fences_for_teardown(&wait_fences) {
                        Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST) => {
                            for batch in &in_flight_batches {
                                self.destroy_batch_handles(batch);
                            }
                        }
                        Err(err) => {
                            warn!(
                                error = %err,
                                fence_count = wait_fences.len(),
                                "vkWaitForFences did not complete during ExplicitSyncPool teardown; destroying only finished batches"
                            );
                            for batch in &in_flight_batches {
                                let safe = match batch.completion {
                                    BatchCompletion::Immediate => true,
                                    BatchCompletion::VulkanFence(fence) => {
                                        self.fence_safe_to_destroy_nonblocking(fence)
                                    }
                                    BatchCompletion::ExportedFencePair { completion, .. } => {
                                        self.fence_safe_to_destroy_nonblocking(completion)
                                    }
                                    BatchCompletion::WgpuSubmission(_)
                                    | BatchCompletion::ExportedFenceUnfenced(_)
                                    | BatchCompletion::Unfenced => false,
                                };
                                if safe {
                                    self.destroy_batch_handles(batch);
                                }
                            }
                        }
                    }
                }
            }
            TeardownMode::GpuLostNonBlocking => {
                let mut skipped_batches = 0_usize;
                for batch in &in_flight_batches {
                    let safe = match batch.completion {
                        BatchCompletion::Immediate => true,
                        BatchCompletion::VulkanFence(fence) => {
                            self.fence_safe_to_destroy_nonblocking(fence)
                        }
                        BatchCompletion::ExportedFencePair { completion, .. } => {
                            self.fence_safe_to_destroy_nonblocking(completion)
                        }
                        BatchCompletion::WgpuSubmission(_)
                        | BatchCompletion::ExportedFenceUnfenced(_)
                        | BatchCompletion::Unfenced => false,
                    };
                    if safe {
                        self.destroy_batch_handles(batch);
                    } else {
                        skipped_batches += 1;
                    }
                }
                if skipped_batches > 0 {
                    warn!(
                        skipped_batches,
                        "skipped destroying still-in-flight Vulkan sync handles during non-blocking reset_for_gpu_lost"
                    );
                }
            }
        }

        self.semaphores.clear();
    }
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

        let (token, semaphore) = self.acquire_semaphore_slot()?;
        let import_result = match self.backend.as_ref() {
            Some(backend) => backend.import_sync_fd(semaphore, fd),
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

        let mut wait_sems = Vec::with_capacity(waits.len());
        let mut tokens = Vec::with_capacity(waits.len() + usize::from(signal.is_some()));

        for handle in waits {
            if let (Some(token), Some(sem)) = (handle.token, handle.semaphore) {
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
        }

        let signal_entry = if let Some(handle) = signal {
            match (handle.token, handle.semaphore) {
                (Some(token), Some(sem)) => {
                    if !self.tracker.is_acquired(token) {
                        return Err(GpuError::SyncObj(
                            "release sync handle is stale, cross-pool, or already submitted"
                                .to_owned(),
                        ));
                    }
                    if tokens.contains(&token) {
                        return Err(GpuError::SyncObj(
                            "release sync handle collides with wait handle in batch".to_owned(),
                        ));
                    }
                    tokens.push(token);
                    Some((token, sem))
                }
                _ => None,
            }
        } else {
            None
        };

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

        if let Some((sig_token, sem)) = signal_entry {
            match backend.export_semaphore_sync_fd(sem) {
                Ok(exported_fd) => Ok(exported_fd),
                Err(err) => {
                    // Export failed after `vkQueueSubmit` already signaled `sem`; transference did
                    // not reset it back to unsignaled, so mark it for destruction upon fence
                    // completion instead of returning it to `idle`.
                    let _ = self.tracker.mark_in_flight_slot_for_destruction(sig_token);
                    Err(err)
                }
            }
        } else {
            Ok(None)
        }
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
            for handle in waits {
                self.cancel_acquire(handle);
            }
            if let Some(handle) = signal {
                self.cancel_release(handle);
            }
            return Err(GpuError::DeviceLost);
        }

        if self.mode != SyncMode::ExplicitSync {
            let submission = ctx.queue().submit(command_buffers);
            return Ok(WgpuSyncSubmitResult {
                submission,
                release_sync_fd: None,
            });
        }

        // Validate all non-noop handles before staging anything onto `wgpu_hal::vulkan::Queue`.
        let mut wait_entries: Vec<(SlotToken, vk::Semaphore)> = Vec::with_capacity(waits.len());
        let mut seen_tokens: Vec<SlotToken> =
            Vec::with_capacity(waits.len() + usize::from(signal.is_some()));

        let mut validation_error: Option<String> = None;
        for handle in &waits {
            if let (Some(token), Some(sem)) = (handle.token, handle.semaphore) {
                if !self.tracker.is_acquired(token) {
                    validation_error = Some(
                        "acquire sync handle is stale, cross-pool, or already submitted".to_owned(),
                    );
                    break;
                }
                if seen_tokens.contains(&token) {
                    validation_error = Some("duplicate acquire sync handle in batch".to_owned());
                    break;
                }
                seen_tokens.push(token);
                wait_entries.push((token, sem));
            }
        }

        let mut signal_entry: Option<(SlotToken, vk::Semaphore)> = None;
        if validation_error.is_none()
            && let Some(ref handle) = signal
            && let (Some(token), Some(sem)) = (handle.token, handle.semaphore)
        {
            if !self.tracker.is_acquired(token) {
                validation_error = Some(
                    "release sync handle is stale, cross-pool, or already submitted".to_owned(),
                );
            } else if seen_tokens.contains(&token) {
                validation_error =
                    Some("release sync handle collides with wait handle in batch".to_owned());
            } else {
                seen_tokens.push(token);
                signal_entry = Some((token, sem));
            }
        }

        if let Some(msg) = validation_error {
            for handle in waits {
                self.cancel_acquire(handle);
            }
            if let Some(handle) = signal {
                self.cancel_release(handle);
            }
            return Err(GpuError::SyncObj(msg));
        }

        if wait_entries.is_empty() && signal_entry.is_none() {
            let submission = ctx.queue().submit(command_buffers);
            return Ok(WgpuSyncSubmitResult {
                submission,
                release_sync_fd: None,
            });
        }

        let wait_sems: Vec<vk::Semaphore> = wait_entries.iter().map(|&(_, sem)| sem).collect();
        let signal_sem = signal_entry.map(|(_, sem)| sem);

        if !stage_wgpu_queue_semaphores(ctx.queue(), &wait_sems, signal_sem) {
            // Non-Vulkan-HAL queue fallback: preserve ordering with explicit raw submits.
            if !wait_entries.is_empty()
                && let Err(err) = self.submit_wait_and_signal_batch(ctx, &waits, None)
            {
                for handle in waits {
                    self.cancel_acquire(handle);
                }
                if let Some(handle) = signal {
                    self.cancel_release(handle);
                }
                return Err(err);
            }
            let submission = ctx.queue().submit(command_buffers);
            let release_sync_fd = if let Some(ref sig_handle) = signal {
                match self.submit_wait_and_signal_batch(ctx, &[], Some(sig_handle)) {
                    Ok(fd) => fd,
                    Err(err) => {
                        if let Some(handle) = signal {
                            self.cancel_release(handle);
                        }
                        return Err(err);
                    }
                }
            } else {
                None
            };
            return Ok(WgpuSyncSubmitResult {
                submission,
                release_sync_fd,
            });
        }

        // Arm an RAII guard before `ctx.queue().submit(command_buffers)` so any panic inside the
        // `command_buffers` iterator or `wgpu` immediately removes unconsumed semaphores from
        // `wgpu_hal::vulkan::Queue` (preventing UAF if `ExplicitSyncPool` drops during unwind).
        let submission = {
            let mut staged_guard = StagedQueueSemaphoresGuard::new(
                self,
                ctx.queue(),
                &wait_entries,
                &wait_sems,
                signal_entry,
            );
            // Execute the single `vkQueueSubmit` carrying staged wait semaphores, all command
            // buffers, and the optional staged release signal semaphore.
            let submission = ctx.queue().submit(command_buffers);
            staged_guard.disarm();
            submission
        };

        // Verify `wgpu-core` actually reached `wgpu_hal::vulkan::Queue::submit` and consumed all
        // staged semaphores; remove and cancel any unconsumed handle so it never leaks onto a
        // subsequent submission.
        let (removed_waits, removed_signal) =
            remove_unconsumed_wgpu_queue_semaphores(ctx.queue(), &wait_sems, signal_sem);

        let mut consumed_tokens: Vec<SlotToken> = Vec::with_capacity(seen_tokens.len());
        let mut any_unconsumed = false;

        for (&(token, _), was_removed) in wait_entries.iter().zip(removed_waits) {
            if was_removed {
                any_unconsumed = true;
                self.cancel_acquire_token(token);
            } else {
                consumed_tokens.push(token);
            }
        }

        let consumed_signal = if let Some((sig_token, sig_sem)) = signal_entry {
            if removed_signal {
                any_unconsumed = true;
                self.cancel_release_token(sig_token);
                None
            } else {
                consumed_tokens.push(sig_token);
                Some((sig_token, sig_sem))
            }
        } else {
            None
        };

        if !consumed_tokens.is_empty() {
            let _ = self.tracker.mark_in_flight(
                &consumed_tokens,
                BatchCompletion::WgpuSubmission(submission.clone()),
            );
        }

        if any_unconsumed {
            if let Some((sig_token, _)) = consumed_signal {
                // `sig_token` was consumed by `vkQueueSubmit` (potentially signaled) but we are
                // returning before `vkGetSemaphoreFdKHR` can reset it via temporary transference;
                // destroy it on reclaim rather than returning a signaled semaphore to `idle`.
                let _ = self.tracker.mark_in_flight_slot_for_destruction(sig_token);
            }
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
            if let Some((sig_token, _)) = consumed_signal {
                let _ = self.tracker.mark_in_flight_slot_for_destruction(sig_token);
            }
            return Err(GpuError::DeviceLost);
        }

        let release_sync_fd = if let Some((sig_token, sig_sem)) = consumed_signal {
            if let Some(backend) = self.backend.as_ref() {
                match backend.export_semaphore_sync_fd(sig_sem) {
                    Ok(exported_fd) => exported_fd,
                    Err(err) => {
                        // Export failed after `vkQueueSubmit` already signaled `sig_sem`; mark it
                        // for destruction on submission completion rather than returning to idle.
                        let _ = self.tracker.mark_in_flight_slot_for_destruction(sig_token);
                        return Err(err);
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        Ok(WgpuSyncSubmitResult {
            submission,
            release_sync_fd,
        })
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
            if let Some(token) = handle.token
                && self.tracker.is_acquired(token)
            {
                tokens.push(token);
            }
        }
        if let Some(handle) = signal
            && let Some(token) = handle.token
            && self.tracker.is_acquired(token)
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
            && let Some(slot) = backend.semaphores.get_mut(token.index)
            && let Some(sem) = slot.take()
        {
            backend.destroy_semaphore(sem);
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
    /// `!ctx.gpu_lost()` — even when no [`BatchCompletion::WgpuSubmission`] batches are currently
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
        if !gpu_lost
            && let Some(interop) = ctx.interop()
            && let Some(backend) = self.backend.as_mut()
        {
            for batch in &mut self.tracker.in_flight_batches {
                if let BatchCompletion::ExportedFenceUnfenced(exported) = batch.completion {
                    match backend.acquire_completion_fence() {
                        Ok(completion) => {
                            if let Err(err) =
                                backend.queue_submit(interop.raw_queue(), &[], completion)
                            {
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
                        Err(err) => {
                            warn!(
                                error = %err,
                                "failed to allocate companion completion fence during reclaim retry"
                            );
                            break;
                        }
                    }
                }
            }
        }

        let backend_ref = self.backend.as_ref();
        let outcome = self.tracker.reclaim_where(|completion| match completion {
            BatchCompletion::Immediate => true,
            BatchCompletion::VulkanFence(fence) => backend_ref
                .map(|backend| poll_fence_nonblocking(backend, *fence))
                .unwrap_or(true),
            BatchCompletion::ExportedFencePair { completion, .. } => backend_ref
                .map(|backend| poll_fence_nonblocking(backend, *completion))
                .unwrap_or(true),
            BatchCompletion::ExportedFenceUnfenced(_) | BatchCompletion::Unfenced => false,
            BatchCompletion::WgpuSubmission(submission_idx) => {
                if queue_empty {
                    true
                } else if gpu_lost {
                    false
                } else {
                    poll_wgpu_submission_nonblocking(ctx.device(), submission_idx)
                }
            }
        });

        let retired_batches = outcome.completions.len();

        if let Some(backend) = self.backend.as_mut() {
            for slot_idx in outcome.vacated_slot_indices {
                if let Some(slot) = backend.semaphores.get_mut(slot_idx)
                    && let Some(sem) = slot.take()
                {
                    backend.destroy_semaphore(sem);
                }
            }

            for completion in outcome.completions {
                match completion {
                    BatchCompletion::Immediate
                    | BatchCompletion::WgpuSubmission(_)
                    | BatchCompletion::ExportedFenceUnfenced(_)
                    | BatchCompletion::Unfenced => {}
                    BatchCompletion::VulkanFence(fence) => {
                        backend.recycle_completion_fence(fence);
                    }
                    BatchCompletion::ExportedFencePair {
                        exported,
                        completion,
                    } => {
                        backend.recycle_exportable_fence(exported);
                        backend.recycle_completion_fence(completion);
                    }
                }
            }
        }

        ReclaimReport {
            reclaimed_semaphores: outcome.reclaimed_to_idle,
            retired_batches,
            polled_wgpu,
        }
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
        let (non_in_flight_slots, in_flight_batches) = self.tracker.drain_for_teardown();
        if let Some(mut backend) = self.backend.take() {
            backend.destroy_all(
                non_in_flight_slots,
                in_flight_batches,
                TeardownMode::GpuLostNonBlocking,
            );
        }
        self.mode = SyncMode::ImplicitFallback;
    }

    /// Explicitly drains any in-flight work (waiting on fences, or `vkDeviceWaitIdle` if un-fenced
    /// batches exist) and destroys all Vulkan semaphores and fences confirmed safe to destroy.
    ///
    /// Safe and idempotent to call before dropping [`VulkanHostContext`]; [`Drop`] also invokes
    /// this automatically if not already called.
    pub fn destroy(&mut self) {
        let (non_in_flight_slots, in_flight_batches) = self.tracker.drain_for_teardown();
        if let Some(mut backend) = self.backend.take() {
            backend.destroy_all(
                non_in_flight_slots,
                in_flight_batches,
                TeardownMode::DrainAndDestroy,
            );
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

/// RAII guard that removes any unconsumed staged semaphores from `wgpu_hal::vulkan::Queue` (and
/// cleans up their tracker state) if `wgpu::Queue::submit` or its `command_buffers` iterator
/// unwinds before normal post-submit cleanup runs.
struct StagedQueueSemaphoresGuard<'a> {
    pool: &'a mut ExplicitSyncPool,
    queue: &'a wgpu::Queue,
    wait_entries: &'a [(SlotToken, vk::Semaphore)],
    wait_sems: &'a [vk::Semaphore],
    signal_entry: Option<(SlotToken, vk::Semaphore)>,
    armed: bool,
}

impl<'a> StagedQueueSemaphoresGuard<'a> {
    const fn new(
        pool: &'a mut ExplicitSyncPool,
        queue: &'a wgpu::Queue,
        wait_entries: &'a [(SlotToken, vk::Semaphore)],
        wait_sems: &'a [vk::Semaphore],
        signal_entry: Option<(SlotToken, vk::Semaphore)>,
    ) -> Self {
        Self {
            pool,
            queue,
            wait_entries,
            wait_sems,
            signal_entry,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagedQueueSemaphoresGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let signal_sem = self.signal_entry.map(|(_, sem)| sem);
        let (removed_waits, removed_signal) =
            remove_unconsumed_wgpu_queue_semaphores(self.queue, self.wait_sems, signal_sem);

        let mut consumed_tokens =
            Vec::with_capacity(self.wait_entries.len() + usize::from(self.signal_entry.is_some()));
        for (&(token, _), was_removed) in self.wait_entries.iter().zip(removed_waits) {
            if was_removed {
                self.pool.cancel_acquire_token(token);
            } else {
                consumed_tokens.push(token);
            }
        }
        let mut consumed_signal_token = None;
        if let Some((sig_token, _)) = self.signal_entry {
            if removed_signal {
                self.pool.cancel_release_token(sig_token);
            } else {
                consumed_tokens.push(sig_token);
                consumed_signal_token = Some(sig_token);
            }
        }
        if !consumed_tokens.is_empty() {
            let _ = self
                .pool
                .tracker
                .mark_in_flight(&consumed_tokens, BatchCompletion::Unfenced);
            if let Some(sig_token) = consumed_signal_token {
                let _ = self
                    .pool
                    .tracker
                    .mark_in_flight_slot_for_destruction(sig_token);
            }
        }
    }
}

/// Stages binary Vulkan wait and optional signal semaphores directly onto `wgpu_hal::vulkan::Queue`
/// so the immediately following `wgpu::Queue::submit` executes them in the same `vkQueueSubmit`.
#[expect(
    unsafe_code,
    reason = "staging explicit-sync wait/signal semaphores onto wgpu_hal::vulkan::Queue requires unsafe wgpu::Queue::as_hal"
)]
fn stage_wgpu_queue_semaphores(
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
fn remove_unconsumed_wgpu_queue_semaphores(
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
fn poll_wgpu_submission_nonblocking(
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
mod tests {
    use std::os::fd::OwnedFd;

    use ash::vk;
    use rustix::fs::MemfdFlags;

    use super::{
        AcquireOutcome, AcquireSyncHandle, DEFAULT_MAX_SYNC_POOL_SIZE, ExplicitSyncPool,
        ExportedSyncFd, SemaphorePoolTracker, SlotToken, StagedQueueSemaphoresGuard, SyncMode,
        SyncPoolStats, classify_exported_sync_fd, poll_wgpu_submission_nonblocking,
        remove_unconsumed_wgpu_queue_semaphores, stage_wgpu_queue_semaphores,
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
        assert!(matches!(
            classify_exported_sync_fd(-2, "vkGetSemaphoreFdKHR"),
            Err(GpuError::SyncObj(_))
        ));
        assert!(matches!(
            classify_exported_sync_fd(i32::MIN, "vkGetFenceFdKHR"),
            Err(GpuError::SyncObj(_))
        ));
    }

    #[test]
    fn tracker_state_machine_enforces_cap_fifo_reuse_and_reclaim() {
        let mut tracker = SemaphorePoolTracker::<u64>::new(1, 3);
        assert_eq!(tracker.max_pool_size(), 3);
        assert_eq!(tracker.idle_count(), 0);
        assert_eq!(tracker.in_flight_count(), 0);
        assert_eq!(tracker.total_allocated(), 0);

        // Allocate up to capacity (3 slots).
        let t0 = match tracker.acquire().expect("acquire slot 0") {
            AcquireOutcome::AllocateNew {
                token,
                reused_vacant_index,
            } => {
                assert!(!reused_vacant_index);
                assert_eq!(token.index, 0);
                token
            }
            AcquireOutcome::Reused(_) => panic!("expected fresh allocation for slot 0"),
        };
        let t1 = match tracker.acquire().expect("acquire slot 1") {
            AcquireOutcome::AllocateNew { token, .. } => {
                assert_eq!(token.index, 1);
                token
            }
            AcquireOutcome::Reused(_) => panic!("expected fresh allocation for slot 1"),
        };
        let t2 = match tracker.acquire().expect("acquire slot 2") {
            AcquireOutcome::AllocateNew { token, .. } => {
                assert_eq!(token.index, 2);
                token
            }
            AcquireOutcome::Reused(_) => panic!("expected fresh allocation for slot 2"),
        };

        assert_eq!(tracker.total_allocated(), 3);
        assert_eq!(tracker.idle_count(), 0);
        assert_eq!(tracker.in_flight_count(), 0);
        assert!(tracker.is_acquired(t0));
        assert!(tracker.is_acquired(t1));
        assert!(tracker.is_acquired(t2));

        // 4th acquisition must fail cleanly without exceeding max_pool_size.
        assert!(matches!(tracker.acquire(), Err(GpuError::SyncObj(_))));
        assert_eq!(tracker.total_allocated(), 3);

        // Mark batch 1 (t0, t1) and batch 2 (t2) as in-flight.
        assert_eq!(tracker.mark_in_flight(&[t0, t1], 10), 2);
        // Double-marking already-in-flight tokens must be a safe no-op and enqueue nothing.
        assert_eq!(tracker.mark_in_flight(&[t0, t1], 99), 0);
        assert_eq!(tracker.mark_in_flight(&[t2], 20), 1);
        assert_eq!(tracker.in_flight_count(), 3);
        assert!(!tracker.is_acquired(t0));

        // Non-blocking reclaim where nothing is complete yet reclaims 0.
        let outcome = tracker.reclaim_where(|id| *id < 10);
        assert_eq!(outcome.reclaimed_to_idle, 0);
        assert!(outcome.vacated_slot_indices.is_empty());
        assert!(outcome.completions.is_empty());
        assert_eq!(tracker.in_flight_count(), 3);

        // Reclaim batch 10.
        let outcome = tracker.reclaim_where(|id| *id == 10);
        assert_eq!(outcome.reclaimed_to_idle, 2);
        assert!(outcome.vacated_slot_indices.is_empty());
        assert_eq!(outcome.completions, vec![10]);
        assert_eq!(tracker.idle_count(), 2);
        assert_eq!(tracker.in_flight_count(), 1);
        assert_eq!(tracker.total_allocated(), 3);

        // Next acquisition reuses slot 0 (FIFO) with an incremented generation.
        let t0_reused = match tracker.acquire().expect("reuse slot 0") {
            AcquireOutcome::Reused(token) => token,
            AcquireOutcome::AllocateNew { .. } => panic!("expected FIFO reuse of slot 0"),
        };
        assert_eq!(t0_reused.index, 0);
        assert_ne!(t0_reused.generation, t0.generation);
        assert!(!tracker.is_acquired(t0));
        assert!(tracker.is_acquired(t0_reused));
        assert_eq!(tracker.idle_count(), 1);

        // Returning unused handle moves Acquired -> Idle immediately.
        assert!(tracker.return_to_idle(t0_reused));
        assert!(!tracker.return_to_idle(t0_reused));
        assert_eq!(tracker.idle_count(), 2);

        // Reclaim remaining batch (only batch 20 should remain).
        let outcome = tracker.reclaim_where(|_| true);
        assert_eq!(outcome.reclaimed_to_idle, 1);
        assert_eq!(outcome.completions, vec![20]);
        assert_eq!(tracker.idle_count(), 3);
        assert_eq!(tracker.in_flight_count(), 0);
        assert_eq!(tracker.total_allocated(), 3);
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

        assert_eq!(tracker.mark_in_flight(&[wait_tok, sig_tok], 77), 2);
        assert!(tracker.mark_in_flight_slot_for_destruction(sig_tok));
        assert_eq!(tracker.total_allocated(), 2);
        assert_eq!(tracker.in_flight_count(), 2);

        // Once the batch completes, wait_tok returns to idle while sig_tok is vacated for
        // destruction so it cannot poison the idle pool.
        let outcome = tracker.reclaim_where(|id| *id == 77);
        assert_eq!(outcome.reclaimed_to_idle, 1);
        assert_eq!(outcome.vacated_slot_indices, vec![sig_tok.index]);
        assert_eq!(outcome.completions, vec![77]);
        assert_eq!(tracker.idle_count(), 1);
        assert_eq!(tracker.in_flight_count(), 0);
        assert_eq!(tracker.total_allocated(), 1);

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
        assert!(!tracker_a.return_to_idle(b0));
        assert!(!tracker_a.vacate_acquired(b0));
        assert_eq!(tracker_a.mark_in_flight(&[b0], ()), 0);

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
        assert_eq!(pool.mode(), SyncMode::ImplicitFallback);
        assert!(!pool.is_explicit());
        assert!(!pool.supports_fence_sync_fd_export());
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

        // Empty waits + None signal returns Ok(None) cleanly.
        assert!(
            pool.submit_wait_and_signal_batch(&ctx, &[], None)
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
            .submit_wait_and_signal_batch(&ctx, &[acquire], Some(&release))
            .expect("submit_wait_and_signal_batch must succeed as no-op in ImplicitFallback");
        assert!(exported.is_none());

        let fence_fd = pool
            .export_fence_sync_fd(&ctx)
            .expect("export_fence_sync_fd must succeed as no-op in ImplicitFallback");
        assert!(fence_fd.is_none());

        // Exercise real non-blocking wgpu::SubmissionIndex polling on the headless context.
        let submission = ctx.queue().submit(std::iter::empty());
        let acquire_2 = pool
            .import_acquire_sync_fd(dummy_fd("kylver-sync-fallback-retire"))
            .expect("import_acquire_sync_fd 2");
        let release_2 = pool.prepare_release_sync().expect("prepare_release_sync 2");
        pool.retire_in_flight(vec![acquire_2], Some(release_2), Some(submission.clone()));
        assert_eq!(pool.reclaim_completed(&ctx), 0);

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

    #[test]
    fn default_context_pool_matches_driver_capabilities_and_exercises_real_vulkan_when_supported() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 2);

        if !ctx.supports_explicit_sync() || pool.mode() == SyncMode::ImplicitFallback {
            assert_eq!(pool.mode(), SyncMode::ImplicitFallback);
            assert!(
                pool.submit_wait_and_signal_batch(&ctx, &[], None)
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
                pool.submit_wait_and_signal_batch(&ctx, &[acq], Some(&rel))
                    .expect("fallback submit")
                    .is_none()
            );
            assert_eq!(pool.reclaim_completed(&ctx), 0);
            assert_eq!(pool.stats().total_allocated, 0);
            return;
        }

        // Hardware / SYNC_FD-capable Vulkan driver path: exercise real VkSemaphore allocation,
        // edge cases, release SYNC_FD export (including -1 sentinel compatibility), import error
        // recovery, cancel_acquire/cancel_release, pool capping, wgpu submission retirement,
        // non-blocking reclaim, optional fence SYNC_FD export, and in-flight teardown before `ctx`
        // drops.
        assert_eq!(pool.mode(), SyncMode::ExplicitSync);
        assert!(pool.is_explicit());

        // 1. Empty waits + None signal returns Ok(None) without allocating or submitting.
        assert!(
            pool.submit_wait_and_signal_batch(&ctx, &[], None)
                .expect("empty batch must succeed without submitting")
                .is_none()
        );
        assert_eq!(pool.stats().total_allocated, 0);

        // 2. import_acquire_sync_fd error path: passing a non-sync_file memfd must fail with
        //    SyncObj, close the FD cleanly, and keep the semaphore reusable in idle.
        let invalid_fd_err = pool.import_acquire_sync_fd(dummy_fd("kylver-invalid-sync-fd"));
        assert!(matches!(invalid_fd_err, Err(GpuError::SyncObj(_))));
        assert_eq!(pool.stats().total_allocated, 1);
        assert_eq!(pool.stats().idle_semaphores, 1);

        // 3. Cross-pool handle rejection: a handle from `other_pool` must be rejected by `pool`.
        {
            let mut other_pool = ExplicitSyncPool::with_max_pool_size(&ctx, 1);
            let foreign_rel = other_pool
                .prepare_release_sync()
                .expect("prepare foreign release");
            assert!(matches!(
                pool.submit_wait_and_signal_batch(&ctx, &[], Some(&foreign_rel)),
                Err(GpuError::SyncObj(_))
            ));
            other_pool.cancel_release(foreign_rel);
        }

        // 4. Signal batch (reusing the idle slot 0 from step 2) + already-submitted rejection.
        let release = pool
            .prepare_release_sync()
            .expect("reuse idle exportable VkSemaphore");
        assert!(!release.is_noop());
        assert!(release.raw_semaphore().is_some());
        assert_eq!(pool.stats().total_allocated, 1);

        let sync_fd = pool
            .submit_wait_and_signal_batch(&ctx, &[], Some(&release))
            .expect("submit signal batch");
        assert_eq!(pool.stats().in_flight_semaphores, 1);

        // Re-submitting an already-submitted handle must fail cleanly with SyncObj error.
        assert!(matches!(
            pool.submit_wait_and_signal_batch(&ctx, &[], Some(&release)),
            Err(GpuError::SyncObj(_))
        ));

        // 5. If Vulkan exported a real SYNC_FD (rather than -1 already-signaled sentinel),
        //    exercise duplicate wait rejection, cancel_acquire vacation, pool cap, and round-trip.
        let mut expected_reclaims = 1_usize;
        if let Some(fd) = sync_fd {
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
            assert!(!acquire.is_noop());
            assert!(acquire.raw_semaphore().is_some());
            assert_eq!(pool.stats().total_allocated, 2);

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
                pool.submit_wait_and_signal_batch(&ctx, &dup_pair, None),
                Err(GpuError::SyncObj(_))
            ));

            // Submit the valid acquire wait batch and expect both semaphores to reclaim.
            assert!(
                pool.submit_wait_and_signal_batch(&ctx, &[acquire], None)
                    .expect("submit wait batch")
                    .is_none()
            );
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
        let mut reclaimed = 0;
        for _ in 0..200 {
            reclaimed += pool.reclaim_completed(&ctx);
            if reclaimed >= expected_reclaims {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(reclaimed, expected_reclaims);
        assert_eq!(pool.stats().in_flight_semaphores, 0);

        // 6. Exercise wgpu::SubmissionIndex-based retirement on a real semaphore handle.
        let wgpu_rel = pool
            .prepare_release_sync()
            .expect("reuse idle semaphore for wgpu retirement");
        let submission = ctx.queue().submit(std::iter::empty());
        pool.retire_in_flight(Vec::new(), Some(wgpu_rel), Some(submission));
        assert_eq!(pool.stats().in_flight_semaphores, 1);

        let mut reclaimed_wgpu = 0;
        for _ in 0..200 {
            reclaimed_wgpu += pool.reclaim_completed(&ctx);
            if reclaimed_wgpu >= 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(reclaimed_wgpu, 1);

        // 7. Exercise optional fence SYNC_FD export (accepting both Some(fd) and None for -1).
        if pool.supports_fence_sync_fd_export() {
            let fence_fd = pool
                .export_fence_sync_fd(&ctx)
                .expect("export_fence_sync_fd must succeed");
            drop(fence_fd);
            for _ in 0..200 {
                let _ = pool.reclaim_completed(&ctx);
                if pool.tracker.in_flight_batches.is_empty() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(pool.tracker.in_flight_batches.is_empty());
        }

        // 8. Exercise teardown with in-flight VulkanFence and WgpuSubmission batches.
        let inflight_rel = pool
            .prepare_release_sync()
            .expect("prepare in-flight teardown release");
        let _ = pool
            .submit_wait_and_signal_batch(&ctx, &[], Some(&inflight_rel))
            .expect("submit in-flight teardown batch");
        pool.destroy();
        pool.destroy();
        assert_eq!(pool.stats().total_allocated, 0);
        assert_eq!(pool.mode(), SyncMode::ImplicitFallback);

        // 9. Exercise Drop with an in-flight WgpuSubmission batch (drains via device_wait_idle).
        {
            let mut drop_pool = ExplicitSyncPool::with_max_pool_size(&ctx, 2);
            let rel = drop_pool
                .prepare_release_sync()
                .expect("prepare drop_pool release");
            let sub = ctx.queue().submit(std::iter::empty());
            drop_pool.retire_in_flight(Vec::new(), Some(rel), Some(sub));
            assert_eq!(drop_pool.stats().in_flight_semaphores, 1);
        }

        // 10. Exercise reset_for_gpu_lost with an in-flight batch + ctx.gpu_lost() error check.
        let mut lost_pool = ExplicitSyncPool::with_max_pool_size(&ctx, 2);
        let lost_rel = lost_pool
            .prepare_release_sync()
            .expect("prepare lost_pool release");
        let _ = lost_pool
            .submit_wait_and_signal_batch(&ctx, &[], Some(&lost_rel))
            .expect("submit lost_pool batch");
        ctx.mark_lost();
        assert!(matches!(
            lost_pool.submit_wait_and_signal_batch(&ctx, &[], None),
            Err(GpuError::DeviceLost)
        ));
        lost_pool.reset_for_gpu_lost();
        assert_eq!(lost_pool.stats().total_allocated, 0);
        assert_eq!(lost_pool.mode(), SyncMode::ImplicitFallback);
    }

    #[test]
    fn submit_wgpu_with_sync_handles_fallback_explicit_sync_validation_and_reclaim() {
        // 1. Headless fallback path: submits command buffers cleanly with zero semaphore overhead
        //    and surfaces GPU_LOST as DeviceLost.
        let fallback_ctx =
            VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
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
            fallback_pool.submit_wgpu_with_sync(
                &fallback_ctx,
                std::iter::empty(),
                Vec::new(),
                None
            ),
            Err(GpuError::DeviceLost)
        ));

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

        let mut reclaimed = 0;
        for _ in 0..200 {
            reclaimed += pool.reclaim_completed(&ctx);
            if reclaimed >= expected_reclaims {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(reclaimed, expected_reclaims);
        assert_eq!(pool.stats().in_flight_semaphores, 0);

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

    #[test]
    fn submit_wgpu_with_sync_unwinds_safely_on_panicking_command_buffer_iterator() {
        use ash::vk::Handle;

        struct PanickingCmdIter;
        impl Iterator for PanickingCmdIter {
            type Item = wgpu::CommandBuffer;

            fn next(&mut self) -> Option<Self::Item> {
                panic!("simulated panic while iterating command_buffers");
            }
        }

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");

        // 1. On any Vulkan queue (including `llvmpipe`), verify `StagedQueueSemaphoresGuard`
        //    removes staged raw `vk::Semaphore` handles on unwind so the queue is never poisoned
        //    with dangling handles (a subsequent real `queue.submit` + `poll(Wait)` would fail if
        //    any dummy semaphore remained staged on `wgpu_hal::vulkan::Queue`).
        if ctx.interop().is_some() {
            let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 2);
            let dummy_wait = vk::Semaphore::from_raw(0x1111_2222);
            let dummy_signal = vk::Semaphore::from_raw(0x3333_4444);
            assert!(stage_wgpu_queue_semaphores(
                ctx.queue(),
                &[dummy_wait],
                Some(dummy_signal),
            ));
            let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let wait_entries = [];
                let wait_sems = [dummy_wait];
                let mut guard = StagedQueueSemaphoresGuard::new(
                    &mut pool,
                    ctx.queue(),
                    &wait_entries,
                    &wait_sems,
                    Some((
                        SlotToken {
                            pool_id: 0,
                            index: 0,
                            generation: 0,
                        },
                        dummy_signal,
                    )),
                );
                let _ = ctx.queue().submit(PanickingCmdIter);
                guard.disarm();
            }));
            assert!(unwind_res.is_err(), "PanickingCmdIter must unwind");

            // Guard must already have removed both staged semaphores from `wgpu_hal::vulkan::Queue`.
            let (still_wait, still_signal) = remove_unconsumed_wgpu_queue_semaphores(
                ctx.queue(),
                &[dummy_wait],
                Some(dummy_signal),
            );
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
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut pool = ExplicitSyncPool::new(&ctx);
        assert_eq!(pool.in_flight_batch_count(), 0);

        // 1. With 0 in-flight explicit-sync batches, submit real wgpu work + schedule a
        //    `map_async` callback that ONLY fires when `wgpu::Device::poll(PollType::Poll)` runs.
        let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-test-wgpu-poll-maintenance-staging"),
            size: 64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-wgpu-poll-maintenance-enc"),
            });
        let _sub = ctx.queue().submit([enc.finish()]);

        let mapped = Arc::new(AtomicBool::new(false));
        let mapped_cb = Arc::clone(&mapped);
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                if res.is_ok() {
                    mapped_cb.store(true, Ordering::Release);
                }
            });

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
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pool = ExplicitSyncPool::with_max_pool_size(&ctx, 4);

        // Exercise real VulkanFence + ExportedFencePair batches when hardware explicit sync is
        // available, verifying wgpu callbacks still complete via `reclaim_completed_with_report`
        // even with zero `WgpuSubmission` batches in `in_flight_batches`.
        if pool.is_explicit() {
            let rel = pool.prepare_release_sync().expect("prepare release sync");
            let fd = pool
                .submit_wait_and_signal_batch(&ctx, &[], Some(&rel))
                .expect("submit VulkanFence batch");
            drop(fd);
            if pool.supports_fence_sync_fd_export() {
                let fence_fd = pool
                    .export_fence_sync_fd(&ctx)
                    .expect("submit ExportedFencePair batch");
                drop(fence_fd);
            }
            assert!(
                pool.in_flight_batch_count() >= 1,
                "explicit sync pool must track VulkanFence / ExportedFencePair batch"
            );
        }

        let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-test-vk-fence-wgpu-poll-staging"),
            size: 64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-vk-fence-wgpu-poll-enc"),
            });
        let _sub = ctx.queue().submit([enc.finish()]);

        let mapped = Arc::new(AtomicBool::new(false));
        let mapped_cb = Arc::clone(&mapped);
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                if res.is_ok() {
                    mapped_cb.store(true, Ordering::Release);
                }
            });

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
}
