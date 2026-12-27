// SPDX-License-Identifier: MIT

use kylver_gpu::{
    CrossGpuPresentationTier, CrossGpuProbeCaps, CrossGpuStagingRing, ScanoutSwapchain,
    StagingAcquireSpec, TransferFormatFeatures, VulkanHostContext, VulkanTransferContext,
    choose_cross_gpu_tier,
};
use kylver_tokens::SecondaryCopyMode;
use smithay::backend::{
    allocator::gbm::{GbmBufferFlags, GbmDevice},
    drm::{DrmDeviceFd, DrmNode, gbm::framebuffer_from_dmabuf},
};
use tracing::{info, warn};

use super::{
    buffers::import_dmabuf_into_scanout_swapchain,
    formats::{drm_node_id_from_drm_node, smithay_dmabuf_from_exported},
    gpu_state::{ActiveDrmGpu, DrmGpuMetadata},
    runtime::DrmRuntime,
};

const PROBE_SIZE: u32 = 64;

const TRANSFER_PROBE_FOURCCS: [u32; 3] = [
    kylver_gpu::DRM_FORMAT_XRGB8888,
    kylver_gpu::DRM_FORMAT_ARGB8888,
    kylver_gpu::DRM_FORMAT_XBGR8888,
];

fn set_secondary_cpu_fallback(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    if let Some(active) = rt.gpu_active_mut(gpu_node) {
        active.presentation_tier = CrossGpuPresentationTier::CpuFallback;
        active.transfer_ctx = None;
    }
}

fn can_attempt_probe(
    copy_mode: SecondaryCopyMode,
    render_ctx: &VulkanHostContext,
    active: &ActiveDrmGpu,
) -> bool {
    if copy_mode == SecondaryCopyMode::Cpu {
        return false;
    }
    render_ctx.supports_dmabuf_export() && !active.is_dumb_only()
}

fn probe_zero_copy_pair(
    copy_mode: SecondaryCopyMode,
    render_ctx: &VulkanHostContext,
    active: &ActiveDrmGpu,
    render_gpu_node: DrmNode,
) -> (bool, bool) {
    if !matches!(
        copy_mode,
        SecondaryCopyMode::Auto | SecondaryCopyMode::ZeroCopy
    ) {
        return (false, false);
    }
    let Some(gbm) = active.gbm.as_ref() else {
        return (false, false);
    };
    if probe_zero_copy_display_allocated(render_ctx, gbm) {
        return (true, false);
    }
    let zc_render =
        probe_zero_copy_render_allocated(render_ctx, gbm, &active.drm_fd, render_gpu_node);
    (false, zc_render)
}

pub(super) const fn display_transfer_features_supported(
    has_sync_fd_sem: bool,
    supports_graphics_blit: bool,
    linear: TransferFormatFeatures,
    optimal: TransferFormatFeatures,
) -> bool {
    let dst_supported = optimal.transfer_dst || (supports_graphics_blit && optimal.blit_dst);
    has_sync_fd_sem && linear.transfer_src && dst_supported
}

fn display_transfer_supported(tctx: &VulkanTransferContext) -> bool {
    if !tctx.supports_sync_fd_semaphore() {
        return false;
    }
    let has_graphics = tctx.supports_graphics_blit();
    TRANSFER_PROBE_FOURCCS.iter().copied().any(|fourcc| {
        let linear = tctx.query_transfer_features(fourcc, kylver_gpu::DRM_FORMAT_MOD_LINEAR);
        let optimal = tctx.query_transfer_features(fourcc, kylver_gpu::DRM_FORMAT_MOD_INVALID);
        display_transfer_features_supported(true, has_graphics, linear, optimal)
    })
}

fn try_probe_transfer_context(
    gpu_node: DrmNode,
    meta: &DrmGpuMetadata,
    copy_mode: SecondaryCopyMode,
) -> Option<VulkanTransferContext> {
    if !matches!(
        copy_mode,
        SecondaryCopyMode::Auto | SecondaryCopyMode::GpuBlit
    ) {
        return None;
    }
    let display_node_id = drm_node_id_from_drm_node(meta.render_node);
    match VulkanTransferContext::new_for_drm_node(display_node_id) {
        Ok(tctx) => display_transfer_supported(&tctx).then_some(tctx),
        Err(err) => {
            warn!(
                ?gpu_node,
                driver = %meta.driver,
                error = %err,
                "failed to initialize secondary VulkanTransferContext; falling back to CpuFallback"
            );
            None
        }
    }
}

fn probe_secondary_target(
    meta: &DrmGpuMetadata,
    copy_mode: SecondaryCopyMode,
    render: (&VulkanHostContext, DrmNode),
    active: &ActiveDrmGpu,
) -> (CrossGpuPresentationTier, Option<VulkanTransferContext>) {
    let (render_ctx, render_gpu_node) = render;
    let gpu_node = meta.primary_node;
    let (zc_display, zc_render) =
        probe_zero_copy_pair(copy_mode, render_ctx, active, render_gpu_node);
    let probed_tctx = if zc_display || zc_render {
        None
    } else {
        try_probe_transfer_context(gpu_node, meta, copy_mode)
    };
    let tier = choose_cross_gpu_tier(
        copy_mode,
        &CrossGpuProbeCaps {
            render_supports_dmabuf_export: render_ctx.supports_dmabuf_export(),
            display_is_dumb_only: active.is_dumb_only(),
            zero_copy_display_allocated: zc_display,
            zero_copy_render_allocated: zc_render,
            gpu_blit_supported: probed_tctx.is_some(),
        },
    );
    info!(
        ?gpu_node,
        driver = %meta.driver,
        ?copy_mode,
        tier = tier.as_str(),
        zc_display,
        zc_render,
        "selected cross-GPU presentation tier for secondary DRM GPU"
    );
    (tier, tier.is_gpu_blit().then_some(probed_tctx).flatten())
}

pub(super) fn probe_all_active_secondary_gpu_tiers(rt: &mut DrmRuntime) {
    let primary = rt.primary_node;
    for gpu_node in rt.active_gpu_nodes() {
        if gpu_node != primary {
            probe_and_attach_secondary_gpu_tier(rt, gpu_node);
        }
    }
}

pub(super) fn probe_and_attach_secondary_gpu_tier(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    if gpu_node == rt.primary_node {
        return;
    }
    let copy_mode = rt.secondary_copy_mode;
    let render_gpu_node = rt.render_node;
    let render_ctx = rt.panel_host.context();
    let Some(gpu_slot) = rt.gpus.get(&gpu_node) else {
        return;
    };
    let meta = gpu_slot.meta.clone();
    let Some(active) = gpu_slot.active() else {
        return;
    };
    if !can_attempt_probe(copy_mode, render_ctx, active) {
        set_secondary_cpu_fallback(rt, gpu_node);
        return;
    }
    let (tier, transfer_ctx) =
        probe_secondary_target(&meta, copy_mode, (render_ctx, render_gpu_node), active);
    if let Some(active_mut) = rt.gpu_active_mut(gpu_node) {
        active_mut.presentation_tier = tier;
        active_mut.transfer_ctx = transfer_ctx;
    }
}

fn probe_zero_copy_display_allocated(
    render_ctx: &VulkanHostContext,
    display_gbm: &GbmDevice<DrmDeviceFd>,
) -> bool {
    use smithay::backend::allocator::{Allocator, Modifier, dmabuf::AsDmabuf, gbm::GbmAllocator};
    let mut allocator = GbmAllocator::new(
        display_gbm.clone(),
        GbmBufferFlags::SCANOUT | GbmBufferFlags::LINEAR,
    );
    let Ok(bo) = allocator.create_buffer(
        PROBE_SIZE,
        PROBE_SIZE,
        smithay::backend::allocator::Fourcc::Xrgb8888,
        &[Modifier::Linear],
    ) else {
        return false;
    };
    let Ok(dmabuf) = bo.export() else {
        return false;
    };
    let mut swapchain = ScanoutSwapchain::new();
    let ok =
        import_dmabuf_into_scanout_swapchain(&mut swapchain, render_ctx, 1, &dmabuf, false).is_ok();
    swapchain.clear();
    ok
}

fn probe_zero_copy_render_allocated(
    render_ctx: &VulkanHostContext,
    display_gbm: &GbmDevice<DrmDeviceFd>,
    display_drm_fd: &DrmDeviceFd,
    render_gpu_node: DrmNode,
) -> bool {
    let mut ring = CrossGpuStagingRing::new(2);
    let spec = StagingAcquireSpec {
        width: PROBE_SIZE,
        height: PROBE_SIZE,
        fourcc: kylver_gpu::DRM_FORMAT_XRGB8888,
        d_device_lost: false,
    };
    let Ok(lease) = ring.acquire_slot(render_ctx, spec, None) else {
        return false;
    };
    let Some(slot) = ring.slot(lease.slot_index) else {
        return false;
    };
    let Some(dmabuf) = smithay_dmabuf_from_exported(slot.exported_dmabuf(), render_gpu_node) else {
        return false;
    };
    let ok = framebuffer_from_dmabuf(display_drm_fd, display_gbm, &dmabuf, false, true).is_ok();
    ring.clear();
    ok
}
