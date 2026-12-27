// SPDX-License-Identifier: MIT

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Instant};

use kylver_gpu::{ClientBufferId, PanelId};
use smithay::{
    backend::{
        allocator::gbm::GbmDevice,
        drm::{
            DrmDevice, DrmDeviceFd, DrmNode, exporter::gbm::GbmFramebufferExporter,
            gbm::GbmFramebuffer,
        },
    },
    reexports::calloop::{LoopHandle, RegistrationToken},
};

use super::{
    buffers::ClientFramebufferCache,
    gpu_lifecycle::{
        GpuEffect, GpuEvent, GpuLifecyclePhase, GpuLifecyclePolicy, GpuLifecycleState, reduce,
    },
    runtime::CachedOverlayFb,
};
use crate::presentation::DrmAsyncFlipCaps;

#[derive(Debug, Clone)]
pub(super) struct DrmGpuMetadata {
    pub(super) primary_node: DrmNode,
    pub(super) render_node: DrmNode,
    pub(super) card_path: PathBuf,
    pub(super) pci_bus_id: Option<String>,
    pub(super) driver: String,
    pub(super) boot_vga: bool,
    pub(super) gpu_class: Option<kylver_core::GpuClass>,
}

pub(super) struct DrmGpuSlot {
    pub(super) meta: DrmGpuMetadata,
    pub(super) state: DrmGpuLifecycle,
}

impl DrmGpuSlot {
    pub(super) const fn active(&self) -> Option<&ActiveDrmGpu> {
        match &self.state {
            DrmGpuLifecycle::Active(gpu) => Some(gpu),
            DrmGpuLifecycle::Dormant { .. } => None,
        }
    }

    pub(super) const fn active_mut(&mut self) -> Option<&mut ActiveDrmGpu> {
        match &mut self.state {
            DrmGpuLifecycle::Active(gpu) => Some(gpu),
            DrmGpuLifecycle::Dormant { .. } => None,
        }
    }

    pub(super) const fn is_active(&self) -> bool {
        matches!(self.state, DrmGpuLifecycle::Active(_))
    }

    pub(super) const fn is_dormant(&self) -> bool {
        matches!(self.state, DrmGpuLifecycle::Dormant { .. })
    }

    pub(super) fn lifecycle_state(
        &self,
        policy: GpuLifecyclePolicy,
        connected_outputs: usize,
    ) -> GpuLifecycleState {
        let phase = match &self.state {
            DrmGpuLifecycle::Dormant {
                last_disconnected_at,
                suppressed_non_desktop_count,
            } => GpuLifecyclePhase::Dormant {
                last_disconnected_at: *last_disconnected_at,
                suppressed_non_desktop_count: *suppressed_non_desktop_count,
            },
            DrmGpuLifecycle::Active(gpu) => GpuLifecyclePhase::Active {
                connected_outputs,
                empty_since: gpu.empty_since,
                debounce_armed: gpu.debounce_timer_token.is_some(),
            },
        };
        GpuLifecycleState { policy, phase }
    }
}

pub(super) enum DrmGpuLifecycle {
    Dormant {
        last_disconnected_at: Option<Instant>,
        suppressed_non_desktop_count: Option<usize>,
    },
    Active(Box<ActiveDrmGpu>),
}

pub(super) struct ActiveDrmGpu {
    // Drop order is load-bearing: transfer_ctx & FB caches drop before exporter, gbm, drm, and drm_fd.
    pub(super) transfer_ctx: Option<kylver_gpu::VulkanTransferContext>,
    pub(super) presentation_tier: kylver_gpu::CrossGpuPresentationTier,
    pub(super) client_fb_cache: ClientFramebufferCache<Arc<GbmFramebuffer>>,
    pub(super) overlay_fb_cache: HashMap<PanelId, CachedOverlayFb>,
    pub(super) exporter: Option<GbmFramebufferExporter<DrmDeviceFd>>,
    pub(super) gbm: Option<GbmDevice<DrmDeviceFd>>,
    pub(super) drm: DrmDevice,
    pub(super) drm_fd: DrmDeviceFd,
    pub(super) notifier_token: Option<RegistrationToken>,
    pub(super) async_flip_caps: DrmAsyncFlipCaps,
    pub(super) presentation_clk_id: u32,
    pub(super) empty_since: Option<Instant>,
    pub(super) debounce_timer_token: Option<RegistrationToken>,
}

impl ActiveDrmGpu {
    pub(super) const fn is_dumb_only(&self) -> bool {
        self.gbm.is_none()
    }

    pub(super) fn clear_fb_caches(&mut self) {
        self.client_fb_cache.clear();
        self.overlay_fb_cache.clear();
    }

    pub(super) fn disarm_debounce_timer<D: 'static>(
        &mut self,
        loop_handle: &LoopHandle<'static, D>,
    ) {
        if let Some(token) = self.debounce_timer_token.take() {
            loop_handle.remove(token);
        }
    }

    pub(super) fn unregister_notifier<D: 'static>(&mut self, loop_handle: &LoopHandle<'static, D>) {
        // Dropping a calloop RegistrationToken does NOT unregister the DrmDeviceNotifier.
        if let Some(token) = self.notifier_token.take() {
            loop_handle.remove(token);
        }
    }

    pub(super) fn prepare_for_drop<D: 'static>(
        &mut self,
        loop_handle: &LoopHandle<'static, D>,
    ) -> Vec<u64> {
        self.disarm_debounce_timer(loop_handle);
        self.unregister_notifier(loop_handle);
        let evicted_staging_ids = self.transfer_ctx.as_mut().map_or_else(
            Vec::new,
            kylver_gpu::VulkanTransferContext::clear_imported_caches,
        );
        self.transfer_ctx = None;
        self.clear_fb_caches();
        evicted_staging_ids
    }
}

#[derive(Clone, Copy)]
pub(super) struct DebounceExpiryInput {
    pub(super) policy: GpuLifecyclePolicy,
    pub(super) connected_outputs: usize,
    pub(super) now: Instant,
}

pub(super) fn step_debounce_expiry<T>(
    input: DebounceExpiryInput,
    empty_since: &mut Option<Instant>,
    debounce_timer_token: &mut Option<T>,
) -> (GpuLifecyclePhase, Vec<GpuEffect>) {
    // Capture `debounce_armed` before clearing the fired one-shot token.
    let state = GpuLifecycleState {
        policy: input.policy,
        phase: GpuLifecyclePhase::Active {
            connected_outputs: input.connected_outputs,
            empty_since: *empty_since,
            debounce_armed: debounce_timer_token.is_some(),
        },
    };
    *debounce_timer_token = None;
    let (next, effects) = reduce(state, GpuEvent::DebounceExpired { now: input.now });
    if let GpuLifecyclePhase::Active {
        empty_since: next_empty_since,
        ..
    } = next.phase
    {
        *empty_since = next_empty_since;
    }
    (next.phase, effects)
}

#[derive(Clone, Copy)]
pub(super) struct GpuEvictionBatch<'a> {
    pub(super) evicted_client_buffers: &'a [ClientBufferId],
    pub(super) removed_panel_ids: &'a [PanelId],
    pub(super) evicted_foreign_copy_windows: &'a [u64],
}

pub(super) fn drain_cache_pair_evictions<T, O>(
    client_fb_cache: &mut ClientFramebufferCache<T>,
    overlay_fb_cache: &mut HashMap<PanelId, O>,
    batch: GpuEvictionBatch<'_>,
    mut is_panel_live: impl FnMut(PanelId) -> bool,
) -> (bool, Vec<ClientBufferId>) {
    let mut evicted_any = false;
    if !batch.evicted_client_buffers.is_empty() {
        client_fb_cache.evict(batch.evicted_client_buffers);
        evicted_any = true;
    }
    let dead_ids = client_fb_cache.prune_dead();
    if !dead_ids.is_empty() {
        evicted_any = true;
    }
    for &removed_id in batch.removed_panel_ids {
        if overlay_fb_cache.remove(&removed_id).is_some() {
            evicted_any = true;
        }
    }
    overlay_fb_cache.retain(|panel_id, _| is_panel_live(*panel_id));
    (evicted_any, dead_ids)
}

fn evict_transfer_ctx_entries(
    transfer_ctx: Option<&mut kylver_gpu::VulkanTransferContext>,
    client_keys: &[u64],
    foreign_copy_windows: &[u64],
    staging_keys_out: &mut Vec<u64>,
) -> bool {
    let Some(tctx) = transfer_ctx else {
        return false;
    };
    let mut evicted_any =
        !client_keys.is_empty() && tctx.evict_foreign_client_images(client_keys) > 0;
    for &pool_key in foreign_copy_windows {
        let keys = tctx.evict_foreign_copy_surface(pool_key);
        if !keys.is_empty() {
            evicted_any = true;
            staging_keys_out.extend(keys);
        }
    }
    evicted_any
}

pub(super) fn drain_gpu_evictions(
    gpus: &mut HashMap<DrmNode, DrmGpuSlot>,
    batch: GpuEvictionBatch<'_>,
    mut is_panel_live: impl FnMut(PanelId) -> bool,
) -> (bool, Vec<ClientBufferId>, Vec<u64>) {
    let mut evicted_any = false;
    let mut all_dead_ids = Vec::new();
    let mut evicted_foreign_staging_keys = Vec::new();
    let client_keys: Vec<u64> = batch.evicted_client_buffers.iter().map(|id| id.0).collect();
    for slot in gpus.values_mut() {
        let Some(active) = slot.active_mut() else {
            continue;
        };
        let (gpu_evicted, dead_ids) = drain_cache_pair_evictions(
            &mut active.client_fb_cache,
            &mut active.overlay_fb_cache,
            batch,
            &mut is_panel_live,
        );
        evicted_any |= gpu_evicted
            || evict_transfer_ctx_entries(
                active.transfer_ctx.as_mut(),
                &client_keys,
                batch.evicted_foreign_copy_windows,
                &mut evicted_foreign_staging_keys,
            );
        all_dead_ids.extend(dead_ids);
    }
    (evicted_any, all_dead_ids, evicted_foreign_staging_keys)
}
