// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
};

use kylver_gpu::{
    AcquireSyncHandle, ClientBufferId, CrossGpuPresentationTier, CrossGpuStagingRing,
    DamageAgeTracker, ExplicitSyncPool, TransferCopyMode, VulkanTransferContext,
};
use smithay::backend::drm::{DrmNode, gbm::GbmFramebuffer};
use tracing::{info, warn};

use super::{
    cross_gpu_submit::render_gpu_blit_cross_gpu_frame,
    cross_gpu_zero_copy::render_zero_copy_cross_gpu_frame,
    formats::drm_node_id_from_drm_node,
    gpu_state::DrmGpuSlot,
    render::CompositedRenderContext,
    runtime::{CompositedFrameError, DrmOutputSlot, DrmRuntime},
};

pub(super) use super::cross_gpu_probe::{
    probe_all_active_secondary_gpu_tiers, probe_and_attach_secondary_gpu_tier,
};

pub(super) struct CrossGpuOutputState<T = Arc<GbmFramebuffer>> {
    pub(super) staging_ring: CrossGpuStagingRing,
    pub(super) render_fb_cache: HashMap<u64, T>,
    pub(super) damage_age: DamageAgeTracker,
    pub(super) last_copy_mode: Option<TransferCopyMode>,
    pub(super) pending_scanout_cache_clear: bool,
    pub(super) pending_foreign_acquire_waits: Vec<AcquireSyncHandle>,
    pub(super) pending_foreign_copy_sync_fds: Vec<OwnedFd>,
    pub(super) pending_foreign_r_done_targets: Vec<(u64, usize)>,
    pub(super) last_foreign_commits: HashMap<u64, (ClientBufferId, Option<u64>)>,
    pub(super) logged_late_foreign_buffers: HashSet<ClientBufferId>,
}

impl<T> CrossGpuOutputState<T> {
    pub(super) fn new() -> Self {
        Self {
            staging_ring: CrossGpuStagingRing::default(),
            render_fb_cache: HashMap::new(),
            damage_age: DamageAgeTracker::new(),
            last_copy_mode: None,
            pending_scanout_cache_clear: false,
            pending_foreign_acquire_waits: Vec::new(),
            pending_foreign_copy_sync_fds: Vec::new(),
            pending_foreign_r_done_targets: Vec::new(),
            last_foreign_commits: HashMap::new(),
            logged_late_foreign_buffers: HashSet::new(),
        }
    }

    pub(super) fn mark_scanout_swapchain_reset(&mut self) {
        self.render_fb_cache.clear();
        self.pending_scanout_cache_clear = true;
        self.damage_age.invalidate_all();
    }

    pub(super) fn clear(&mut self) {
        let _ = self.clear_with_transfer(None);
    }

    pub(super) fn clear_with_transfer(
        &mut self,
        transfer_ctx: Option<&mut VulkanTransferContext>,
    ) -> Vec<u64> {
        let evicted_foreign_keys = if let Some(tctx) = transfer_ctx {
            let keys = tctx.clear_foreign_copy_pool();
            self.staging_ring.clear_with_transfer(Some(tctx));
            keys
        } else {
            self.staging_ring.clear_with_transfer(None);
            Vec::new()
        };
        self.render_fb_cache.clear();
        self.damage_age.invalidate_all();
        self.last_copy_mode = None;
        self.pending_scanout_cache_clear = true;
        self.pending_foreign_acquire_waits.clear();
        self.pending_foreign_copy_sync_fds.clear();
        self.pending_foreign_r_done_targets.clear();
        self.last_foreign_commits.clear();
        self.logged_late_foreign_buffers.clear();
        evicted_foreign_keys
    }

    pub(super) fn evict_foreign_surface_state(&mut self, pool_key: u64) {
        self.last_foreign_commits.remove(&pool_key);
        self.pending_foreign_r_done_targets
            .retain(|&(k, _)| k != pool_key);
    }

    pub(super) fn prune_logged_late_foreign_buffers(&mut self, evicted: &[ClientBufferId]) {
        for id in evicted {
            self.logged_late_foreign_buffers.remove(id);
        }
    }

    pub(super) fn prune_render_fb_cache(&mut self) {
        let ring = &self.staging_ring;
        self.render_fb_cache
            .retain(|&key, _| ring.contains_staging_key(key));
    }
}

pub(super) fn cancel_pending_foreign_acquire_waits(
    explicit_sync: &mut ExplicitSyncPool,
    waits: &mut Vec<AcquireSyncHandle>,
) {
    for handle in waits.drain(..) {
        explicit_sync.cancel_acquire(handle);
    }
}

pub(super) fn drain_and_wait_foreign_copy_sync_fds(fds: &mut Vec<OwnedFd>) {
    for fd in fds.drain(..) {
        if let Err(err) = kylver_gpu::wait_sync_fd_blocking(fd.as_fd(), Some(500)) {
            warn!(
                error = %err,
                "failed waiting on foreign copy completion sync_fd before render fallback"
            );
        }
    }
}

#[derive(Debug)]
pub(super) enum CrossGpuWaitTarget {
    AttachInFence(OwnedFd),
    WaitDisplayFence(OwnedFd),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitTargetKind {
    AttachInFence,
    WaitDisplayFence,
    None,
}

impl CrossGpuWaitTarget {
    #[cfg(test)]
    pub(super) const fn kind(&self) -> WaitTargetKind {
        match self {
            Self::AttachInFence(_) => WaitTargetKind::AttachInFence,
            Self::WaitDisplayFence(_) => WaitTargetKind::WaitDisplayFence,
            Self::None => WaitTargetKind::None,
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisplayFencePollAction {
    Proceed,
    WaitDisplayFence,
}

pub(super) const fn classify_display_wait_target_kind(
    slot_supports_in_fence: bool,
    is_modeset_commit: bool,
    is_legacy_async_flip: bool,
    has_fence: bool,
) -> WaitTargetKind {
    if !has_fence {
        return WaitTargetKind::None;
    }
    let can_attach = slot_supports_in_fence && !is_modeset_commit;
    if can_attach && !is_legacy_async_flip {
        WaitTargetKind::AttachInFence
    } else {
        WaitTargetKind::WaitDisplayFence
    }
}

// Always wait on D's completion fence when IN_FENCE_FD cannot be attached; never call wait_wgpu_idle(rt).
pub(super) fn select_cross_gpu_wait_target(
    slot_supports_in_fence: bool,
    is_modeset_commit: bool,
    is_legacy_async_flip: bool,
    d_done_sync_fd: Option<OwnedFd>,
) -> CrossGpuWaitTarget {
    let kind = classify_display_wait_target_kind(
        slot_supports_in_fence,
        is_modeset_commit,
        is_legacy_async_flip,
        d_done_sync_fd.is_some(),
    );
    match (kind, d_done_sync_fd) {
        (WaitTargetKind::AttachInFence, Some(fd)) => CrossGpuWaitTarget::AttachInFence(fd),
        (WaitTargetKind::WaitDisplayFence, Some(fd)) => CrossGpuWaitTarget::WaitDisplayFence(fd),
        _ => CrossGpuWaitTarget::None,
    }
}

#[cfg(test)]
pub(super) const fn classify_display_poll_outcome(
    poll_ready: Result<bool, ()>,
) -> DisplayFencePollAction {
    match poll_ready {
        Ok(true) => DisplayFencePollAction::Proceed,
        Ok(false) | Err(()) => DisplayFencePollAction::WaitDisplayFence,
    }
}

pub(super) fn evict_secondary_staging_ordered<C>(
    ctx: &mut C,
    evict_display_staging: impl FnOnce(&mut C),
    clear_render_staging: impl FnOnce(&mut C),
) {
    // Strictly drain D's transfers and destroy D's imported staging VkImages before dropping R's textures.
    evict_display_staging(ctx);
    clear_render_staging(ctx);
}

// Primary GPU_LOST must drain D's transfers and evict D's imported staging VkImages
// strictly BEFORE dropping R's staging textures and calling rt.scene.reset_for_gpu_lost.
pub(super) fn evict_secondary_staging_for_primary_gpu_lost(rt: &mut DrmRuntime) {
    let primary_node = rt.primary_node;
    evict_secondary_staging_ordered(
        rt,
        |rt| {
            for (&gpu_node, gpu_slot) in &mut rt.gpus {
                if gpu_node == primary_node {
                    continue;
                }
                if let Some(tctx) = gpu_slot
                    .active_mut()
                    .and_then(|active| active.transfer_ctx.as_mut())
                {
                    tctx.evict_staging_images();
                }
            }
        },
        |rt| {
            let mut evicted_keys = Vec::new();
            let outputs = &mut rt.outputs;
            let gpus = &mut rt.gpus;
            for slot in outputs.values_mut().filter(|s| s.gpu_node != primary_node) {
                let tctx = gpus
                    .get_mut(&slot.gpu_node)
                    .and_then(DrmGpuSlot::active_mut)
                    .and_then(|active| active.transfer_ctx.as_mut());
                evicted_keys.extend(slot.cross_gpu.clear_with_transfer(tctx));
            }
            if !evicted_keys.is_empty() {
                let _ = rt.scene.dmabuf_cache.evict_foreign_staging(&evicted_keys);
            }
        },
    );
}

fn clear_outputs_for_gpu(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    let mut evicted_keys = Vec::new();
    let outputs = &mut rt.outputs;
    let gpus = &mut rt.gpus;
    let explicit_sync = &mut rt.explicit_sync;
    for slot in outputs.values_mut().filter(|s| s.gpu_node == gpu_node) {
        cancel_pending_foreign_acquire_waits(
            explicit_sync,
            &mut slot.cross_gpu.pending_foreign_acquire_waits,
        );
        let tctx = gpus
            .get_mut(&gpu_node)
            .and_then(DrmGpuSlot::active_mut)
            .and_then(|active| active.transfer_ctx.as_mut());
        evicted_keys.extend(slot.cross_gpu.clear_with_transfer(tctx));
        slot.damage_tracker.invalidate_full();
    }
    if !evicted_keys.is_empty() {
        let _ = rt.scene.dmabuf_cache.evict_foreign_staging(&evicted_keys);
    }
}

pub(super) fn recover_secondary_gpu_device_lost(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    if gpu_node == rt.primary_node {
        return;
    }
    warn!(
        ?gpu_node,
        "secondary GPU VulkanTransferContext DEVICE_LOST; running isolated secondary recovery"
    );
    clear_outputs_for_gpu(rt, gpu_node);
    let Some(meta) = rt.gpu_meta(gpu_node).cloned() else {
        return;
    };
    let Some(active) = rt.gpu_active_mut(gpu_node) else {
        return;
    };
    if let Some(mut old) = active.transfer_ctx.take() {
        old.mark_device_lost();
        let evicted = old.clear_imported_caches();
        drop(old);
        if !evicted.is_empty() {
            let _ = rt.scene.dmabuf_cache.evict_foreign_staging(&evicted);
        }
    }
    let Some(active) = rt.gpu_active_mut(gpu_node) else {
        return;
    };
    let node_id = drm_node_id_from_drm_node(meta.render_node);
    match kylver_gpu::VulkanTransferContext::new_for_drm_node(node_id) {
        Ok(fresh) => {
            active.transfer_ctx = Some(fresh);
            active.presentation_tier = CrossGpuPresentationTier::GpuBlit;
            info!(
                ?gpu_node,
                "recreated secondary VulkanTransferContext cleanly"
            );
        }
        Err(err) => {
            warn!(
                ?gpu_node,
                error = %err,
                "failed to recreate secondary VulkanTransferContext; falling back to CpuFallback"
            );
            active.presentation_tier = CrossGpuPresentationTier::CpuFallback;
        }
    }
    super::gpu_telemetry::sync_gpu_telemetry_and_notify(rt);
}

pub(super) fn render_composited_cross_gpu_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<(), CompositedFrameError> {
    let tier = rt
        .gpu_active(slot.gpu_node)
        .map_or(CrossGpuPresentationTier::CpuFallback, |g| {
            g.presentation_tier
        });
    match tier {
        CrossGpuPresentationTier::ZeroCopy(variant) => {
            render_zero_copy_cross_gpu_frame(rt, slot, variant, ctx)
        }
        CrossGpuPresentationTier::GpuBlit => render_gpu_blit_cross_gpu_frame(rt, slot, ctx),
        CrossGpuPresentationTier::CpuFallback => Err(CompositedFrameError::FallbackToCpu(
            "secondary GPU selected CpuFallback tier".to_owned(),
        )),
    }
}
