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
    gpu_lifecycle::{GpuLifecyclePhase, GpuLifecyclePolicy, GpuLifecycleState},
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
            } => GpuLifecyclePhase::Dormant {
                last_disconnected_at: *last_disconnected_at,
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
    },
    Active(Box<ActiveDrmGpu>),
}

pub(super) struct ActiveDrmGpu {
    // Drop order is load-bearing: FB caches drop before exporter, gbm, drm, and drm_fd.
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

    pub(super) fn prepare_for_drop<D: 'static>(&mut self, loop_handle: &LoopHandle<'static, D>) {
        self.disarm_debounce_timer(loop_handle);
        self.unregister_notifier(loop_handle);
        self.clear_fb_caches();
    }
}

#[derive(Clone, Copy)]
pub(super) struct GpuEvictionBatch<'a> {
    pub(super) evicted_client_buffers: &'a [ClientBufferId],
    pub(super) removed_panel_ids: &'a [PanelId],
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

pub(super) fn drain_gpu_evictions(
    gpus: &mut HashMap<DrmNode, DrmGpuSlot>,
    batch: GpuEvictionBatch<'_>,
    mut is_panel_live: impl FnMut(PanelId) -> bool,
) -> (bool, Vec<ClientBufferId>) {
    let mut evicted_any = false;
    let mut all_dead_ids = Vec::new();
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
        evicted_any |= gpu_evicted;
        all_dead_ids.extend(dead_ids);
    }
    (evicted_any, all_dead_ids)
}
