// SPDX-License-Identifier: MIT

mod barriers;
mod blit;
mod context;
mod context_images;
mod context_init;
mod damage;
mod foreign_copy;
mod image_caches;
mod probe;
mod staging;
mod staging_alloc;

pub use barriers::{
    CopyBarrierTargets, SlotCopyBarrierPlan, encode_staging_acquire_on_render,
    encode_staging_release_on_render, resolve_external_queue_family,
    staging_acquire_barrier_on_render, staging_release_barrier_on_render,
};
pub use blit::{
    CopyExecutionRequest, TemporarySemaphoreOutcome, TransferCopyMode,
    handle_temporary_sync_fd_submit, select_transfer_copy_mode, wait_sync_fd_blocking,
};
pub use context::{
    ExportedLinearImage, ImportedScanoutImage, LinearImageSpec, TransferDmabufDesc,
    VulkanTransferContext,
};
pub use damage::{DamageAgeTracker, TransferRect};
pub use foreign_copy::{
    ForeignCopyError, ForeignCopyRequest, ForeignCopyResult, select_foreign_copy_linear_pitch,
};
pub use probe::{
    CrossGpuPresentationTier, CrossGpuProbeCaps, ZeroCopyVariant, choose_cross_gpu_tier,
};
pub use staging::{
    CrossGpuStagingRing, CrossGpuStagingSlot, STAGING_ROW_PITCH_ALIGN, StagingAcquireSpec,
    StagingAllocationSide, StagingFormatChoice, StagingFormatRequest, StagingReuseAction,
    StagingSlotLease, SyncFdPollStatus, align_linear_row_pitch, build_linear_staging_plane_layout,
    build_linear_staging_plane_layout_with_offset, choose_staging_allocation_side,
    evaluate_staging_reuse, poll_sync_fd_status, select_staging_fourcc,
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_foreign_copy;
#[cfg(test)]
mod tests_hw;
