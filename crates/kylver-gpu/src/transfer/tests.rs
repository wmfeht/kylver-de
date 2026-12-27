// SPDX-License-Identifier: MIT

use std::io::Write;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Barrier};

use ash::vk::{self, Handle};
use kylver_tokens::SecondaryCopyMode;

use super::{
    CopyBarrierTargets, CrossGpuPresentationTier, CrossGpuProbeCaps, CrossGpuStagingRing,
    DamageAgeTracker, STAGING_ROW_PITCH_ALIGN, SlotCopyBarrierPlan, StagingAcquireSpec,
    StagingAllocationSide, StagingFormatRequest, StagingReuseAction, TemporarySemaphoreOutcome,
    TransferCopyMode, TransferRect, VulkanTransferContext, ZeroCopyVariant, align_linear_row_pitch,
    build_linear_staging_plane_layout, choose_cross_gpu_tier, choose_staging_allocation_side,
    evaluate_staging_reuse, handle_temporary_sync_fd_submit, select_staging_fourcc,
    select_transfer_copy_mode, staging_acquire_barrier_on_render,
    staging_release_barrier_on_render,
};
use crate::device::extensions::collect_supported_interop_extension_names;
use crate::device::modifiers::TransferFormatFeatures;
use crate::device::{DrmNodeId, VulkanHostContext};
use crate::format_table::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
};

#[test]
fn linear_row_pitch_aligns_to_256_bytes_with_zero_plane_size() {
    let pitches = [
        (0, 4),
        (1, 4),
        (64, 4),
        (65, 4),
        (1920, 4),
        (1366, 4),
        (1920, 8),
    ]
    .map(|(w, bpp)| align_linear_row_pitch(w, bpp));
    assert_eq!(
        (STAGING_ROW_PITCH_ALIGN, pitches),
        (256, [256, 256, 256, 512, 7680, 5632, 15360])
    );

    let layout = build_linear_staging_plane_layout(align_linear_row_pitch(1366, 4));
    assert_eq!(
        (
            layout.offset,
            layout.size,
            layout.row_pitch,
            layout.array_pitch,
            layout.depth_pitch
        ),
        (0, 0, 5632, 0, 0)
    );
    assert_eq!(
        [true, false].map(choose_staging_allocation_side),
        [
            StagingAllocationSide::RenderLinear,
            StagingAllocationSide::DisplayHostVisible,
        ]
    );
}

#[test]
fn render_barriers_enforce_foreign_queue_and_general_layout() {
    let img = vk::Image::from_raw(0x101);
    let (acq, rel) = (
        staging_acquire_barrier_on_render(img, 0),
        staging_release_barrier_on_render(img, 0),
    );
    assert_eq!(
        (
            acq.old_layout,
            acq.new_layout,
            acq.src_queue_family_index,
            acq.dst_queue_family_index,
            rel.old_layout,
            rel.new_layout,
            rel.src_queue_family_index,
            rel.dst_queue_family_index,
        ),
        (
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            0,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::GENERAL,
            0,
            vk::QUEUE_FAMILY_FOREIGN_EXT,
        )
    );
}

#[test]
fn display_copy_barriers_use_general_on_incremental_updates() {
    let (img, dst) = (vk::Image::from_raw(0x101), vk::Image::from_raw(0x202));
    let plan = |dst_initialized| {
        SlotCopyBarrierPlan::build(
            CopyBarrierTargets {
                src_image: img,
                dst_image: dst,
                dst_initialized,
            },
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            2,
        )
    };
    let (first, inc) = (plan(false), plan(true));
    assert_eq!(
        (
            first.src_acquire.old_layout,
            first.src_acquire.new_layout,
            first.dst_acquire.old_layout,
            first.dst_acquire.new_layout,
            first.src_release.new_layout,
            first.dst_release.new_layout,
            inc.dst_acquire.old_layout,
            inc.dst_acquire.new_layout,
            inc.dst_acquire.src_queue_family_index,
            inc.dst_acquire.dst_queue_family_index,
        ),
        (
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::GENERAL,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            2,
        )
    );
}

#[test]
fn damage_age_tracker_unions_damage_across_swapchain_slots() {
    let mut tracker = DamageAgeTracker::new();
    let extent = (1920, 1080);
    let r1 = TransferRect {
        x: 0,
        y: 0,
        width: 100,
        height: 100,
    };
    let r2 = TransferRect {
        x: 200,
        y: 300,
        width: 50,
        height: 60,
    };
    let r3 = TransferRect {
        x: 500,
        y: 400,
        width: 40,
        height: 40,
    };

    assert_eq!(
        tracker.plan_copy_rects((1, false), &[r1], extent),
        (true, vec![TransferRect::full(1920, 1080)])
    );
    tracker.record_write(1, &[r1]);
    tracker.record_write(2, &[r2]);
    assert_eq!(
        tracker.plan_copy_rects((1, true), &[r3], extent),
        (false, vec![r2.union(r3)])
    );
    tracker.invalidate_slot(1);
    assert_eq!(
        (
            tracker.plan_copy_rects((1, true), &[r3], extent).0,
            tracker.plan_copy_rects((1, true), &[], extent).0
        ),
        (true, true)
    );
}

#[test]
fn ten_bit_channel_matching_and_opaque_blit_safety() {
    assert_eq!(
        [
            select_transfer_copy_mode(DRM_FORMAT_XRGB2101010, DRM_FORMAT_XRGB2101010, false).ok(),
            select_transfer_copy_mode(DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR2101010, false).ok(),
            select_transfer_copy_mode(DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR2101010, false).ok(),
            select_transfer_copy_mode(DRM_FORMAT_XRGB2101010, DRM_FORMAT_XBGR2101010, true).ok(),
            select_transfer_copy_mode(DRM_FORMAT_XRGB2101010, DRM_FORMAT_XBGR2101010, false).ok(),
            select_transfer_copy_mode(DRM_FORMAT_XRGB2101010, DRM_FORMAT_ABGR2101010, true).ok(),
            select_transfer_copy_mode(DRM_FORMAT_XRGB2101010, DRM_FORMAT_ARGB2101010, true).ok(),
        ],
        [
            Some(TransferCopyMode::CopyImage),
            Some(TransferCopyMode::CopyImage),
            Some(TransferCopyMode::CopyImage),
            Some(TransferCopyMode::BlitImage {
                force_opaque_alpha: true,
            }),
            None,
            None,
            None,
        ]
    );
}

#[test]
fn staging_fourcc_selection_prefers_non_swapped_and_validates_mutable_transfer_src() {
    let both = [
        DRM_FORMAT_XRGB2101010,
        DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_ABGR2101010,
    ];
    let choice = select_staging_fourcc(
        StagingFormatRequest {
            render_fourccs: &both,
            display_fourccs: &both,
            hdr_enabled: true,
            supports_graphics_blit: true,
        },
        |_| true,
    )
    .expect("HDR format");
    let xr30_only = [DRM_FORMAT_XRGB2101010];
    let xr30_req = StagingFormatRequest {
        render_fourccs: &xr30_only,
        display_fourccs: &xr30_only,
        hdr_enabled: true,
        supports_graphics_blit: true,
    };
    let xr30_missing_pair = select_staging_fourcc(xr30_req, |f| f == DRM_FORMAT_XRGB2101010);
    let xr30_ok = select_staging_fourcc(xr30_req, |_| true).expect("XR30 with both transfer_src");
    let sdr = [
        DRM_FORMAT_ARGB8888,
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_ABGR8888,
    ];
    let sdr_choice = select_staging_fourcc(
        StagingFormatRequest {
            render_fourccs: &sdr,
            display_fourccs: &sdr,
            hdr_enabled: false,
            supports_graphics_blit: true,
        },
        |_| true,
    )
    .expect("SDR format");
    assert_eq!(
        (
            choice.render_fourcc,
            choice.needs_mutable_format,
            xr30_missing_pair.is_none(),
            xr30_ok.needs_mutable_format,
            sdr_choice.render_fourcc,
            sdr_choice.needs_mutable_format,
        ),
        (
            DRM_FORMAT_XBGR2101010,
            false,
            true,
            true,
            DRM_FORMAT_XRGB8888,
            false
        )
    );
}

#[test]
fn staging_reuse_guard_handles_ready_pending_and_poller_hangup() {
    let (ready_r, mut ready_w) = std::io::pipe().expect("pipe");
    ready_w.write_all(b"1").expect("write");
    let (pend_r, _pend_w) = std::io::pipe().expect("pipe");
    let (hup_r, hup_w) = std::io::pipe().expect("pipe");
    drop(hup_w);
    let outcomes = [
        (None, false),
        (None, true),
        (Some(OwnedFd::from(ready_r)), false),
        (Some(OwnedFd::from(pend_r)), false),
        (Some(OwnedFd::from(hup_r)), false),
    ]
    .map(|(fd, lost)| match evaluate_staging_reuse(fd, lost) {
        StagingReuseAction::ReadyToOverwrite => 0,
        StagingReuseAction::WaitInExplicitSync(_) => 1,
        StagingReuseAction::InvalidateSlot => 2,
    });
    assert_eq!(outcomes, [0, 2, 0, 1, 2]);
}

#[test]
fn temporary_sync_fd_semaphore_is_destroyed_on_submit_failure() {
    let (mut destroyed, mut pooled) = (Vec::new(), Vec::new());
    let (err_res, err_outcome) = handle_temporary_sync_fd_submit(
        Err("simulated VK_ERROR_OUT_OF_DEVICE_MEMORY"),
        42_u64,
        |s| destroyed.push(s),
        |s| pooled.push(s),
    );
    let (ok_res, ok_outcome) = handle_temporary_sync_fd_submit::<u64, &str>(
        Ok(()),
        7,
        |s| destroyed.push(s),
        |s| pooled.push(s),
    );
    assert_eq!(
        (
            err_res.is_err(),
            err_outcome,
            ok_res.is_ok(),
            ok_outcome,
            destroyed,
            pooled,
        ),
        (
            true,
            TemporarySemaphoreOutcome::DestroyedAfterSubmitFailure,
            true,
            TemporarySemaphoreOutcome::ReturnedToPool,
            vec![42],
            vec![7],
        )
    );
}

#[test]
fn tier_probe_policy_respects_secondary_copy_mode() {
    let full = CrossGpuProbeCaps {
        render_supports_dmabuf_export: true,
        display_is_dumb_only: false,
        zero_copy_display_allocated: true,
        zero_copy_render_allocated: true,
        gpu_blit_supported: true,
    };
    let blit_only = CrossGpuProbeCaps {
        zero_copy_display_allocated: false,
        zero_copy_render_allocated: false,
        ..full
    };
    let render_zc = CrossGpuProbeCaps {
        zero_copy_display_allocated: false,
        zero_copy_render_allocated: true,
        ..full
    };
    let dumb = CrossGpuProbeCaps {
        display_is_dumb_only: true,
        ..full
    };
    let actual = [
        choose_cross_gpu_tier(SecondaryCopyMode::Auto, &full),
        choose_cross_gpu_tier(SecondaryCopyMode::GpuBlit, &full),
        choose_cross_gpu_tier(SecondaryCopyMode::Cpu, &full),
        choose_cross_gpu_tier(SecondaryCopyMode::Auto, &blit_only),
        choose_cross_gpu_tier(SecondaryCopyMode::ZeroCopy, &blit_only),
        choose_cross_gpu_tier(SecondaryCopyMode::Auto, &render_zc),
        choose_cross_gpu_tier(SecondaryCopyMode::Auto, &dumb),
    ];
    assert_eq!(
        actual,
        [
            CrossGpuPresentationTier::ZeroCopy(ZeroCopyVariant::DisplayAllocated),
            CrossGpuPresentationTier::GpuBlit,
            CrossGpuPresentationTier::CpuFallback,
            CrossGpuPresentationTier::GpuBlit,
            CrossGpuPresentationTier::CpuFallback,
            CrossGpuPresentationTier::ZeroCopy(ZeroCopyVariant::RenderAllocated),
            CrossGpuPresentationTier::CpuFallback,
        ]
    );
}

#[test]
fn interop_extensions_use_ext_queue_family_foreign_and_version_deps() {
    let vk10 = collect_supported_interop_extension_names(vk::API_VERSION_1_0, |_| true);
    let vk11 = collect_supported_interop_extension_names(vk::API_VERSION_1_1, |_| true);
    let vk11_no_list = collect_supported_interop_extension_names(vk::API_VERSION_1_1, |ext| {
        ext != ash::khr::image_format_list::NAME
    });
    assert_eq!(
        (
            vk10.contains(&ash::khr::external_memory::NAME),
            vk10.contains(&ash::ext::queue_family_foreign::NAME),
            vk10.contains(&ash::ext::image_drm_format_modifier::NAME),
            vk11.contains(&ash::khr::image_format_list::NAME),
            vk11.contains(&ash::ext::image_drm_format_modifier::NAME),
            vk11_no_list.contains(&ash::ext::image_drm_format_modifier::NAME),
        ),
        (true, true, false, true, true, false)
    );
    let features = TransferFormatFeatures::from_vk_features(
        vk::FormatFeatureFlags::TRANSFER_SRC | vk::FormatFeatureFlags::BLIT_DST,
    );
    assert_eq!(
        features,
        TransferFormatFeatures {
            transfer_src: true,
            transfer_dst: false,
            blit_src: false,
            blit_dst: true,
        }
    );
}

#[test]
fn transfer_context_exact_node_never_falls_back() {
    assert!(VulkanTransferContext::new_for_drm_node(DrmNodeId::new(999_999, 999_999)).is_err());
}

fn find_hardware_drm_node() -> Option<DrmNodeId> {
    let ctx = VulkanHostContext::new().ok()?;
    if ctx.capabilities().is_software_rasterizer || !ctx.supports_dmabuf_export() {
        return None;
    }
    let interop = ctx.interop()?;
    if !interop.has_extension(ash::ext::physical_device_drm::NAME) {
        return None;
    }
    (128..=131)
        .map(|minor| DrmNodeId::new(226, minor))
        .find(|&candidate| VulkanTransferContext::new_for_drm_node(candidate).is_ok())
}

#[test]
fn transfer_context_attach_detach_cycles_do_not_disturb_host_context() {
    let host = VulkanHostContext::new().expect("host context");
    let Some(node) = find_hardware_drm_node() else {
        return;
    };
    for _ in 0..3 {
        let mut transfer = VulkanTransferContext::new_for_drm_node(node)
            .expect("dedicated transfer context on matched node");
        assert_eq!(transfer.target_node(), node);
        let _ = transfer.query_transfer_features(DRM_FORMAT_XRGB8888, 0);
        transfer.clear_imported_caches();
        drop(transfer);
    }
    let lost_ctx = VulkanTransferContext::new_for_drm_node(node).expect("transfer context");
    lost_ctx.mark_device_lost();
    assert!(lost_ctx.is_device_lost() && !host.gpu_lost());
}

#[test]
fn concurrent_host_and_transfer_init_drop_stress() {
    let Some(node) = find_hardware_drm_node() else {
        return;
    };
    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        for _ in 0..2 {
            let mut ctx = VulkanHostContext::new_for_drm_node(Some(node)).expect("host ctx");
            ctx.mark_lost();
            ctx.recreate().expect("recreate");
        }
    });
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        for _ in 0..2 {
            let ctx = VulkanTransferContext::new_for_drm_node(node).expect("transfer ctx");
            assert_eq!(ctx.target_node(), node);
        }
    });
    t1.join().expect("host thread");
    t2.join().expect("transfer thread");

    let host = VulkanHostContext::new_for_drm_node(Some(node)).expect("host ctx");
    if host.supports_dmabuf_export() {
        let mut ring = CrossGpuStagingRing::new(2);
        let spec = StagingAcquireSpec {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            d_device_lost: false,
        };
        if let Ok(lease) = ring.acquire_slot(&host, spec, None) {
            let slot = ring.slot(lease.slot_index).expect("allocated slot");
            assert_eq!(slot.row_pitch() % STAGING_ROW_PITCH_ALIGN, 0);
        }
        ring.clear();
    }
}
