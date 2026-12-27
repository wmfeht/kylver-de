// SPDX-License-Identifier: MIT

use super::super::{
    cross_gpu::{
        CrossGpuOutputState, DisplayFencePollAction, WaitTargetKind, classify_display_poll_outcome,
        classify_display_wait_target_kind, evict_secondary_staging_ordered,
        select_cross_gpu_wait_target,
    },
    cross_gpu_probe::display_transfer_features_supported,
    cross_gpu_submit::{
        StagingReleaseAction, classify_staging_release_action, compute_modeset_post_state,
    },
};
use kylver_gpu::{TransferCopyMode, TransferFormatFeatures, TransferRect};

#[test]
fn non_in_fence_paths_wait_on_display_sync_fd_never_render_wgpu_idle() {
    let cases = [
        ((true, false, false, true), WaitTargetKind::AttachInFence),
        ((true, true, false, true), WaitTargetKind::WaitDisplayFence),
        (
            (false, false, false, true),
            WaitTargetKind::WaitDisplayFence,
        ),
        ((true, false, true, true), WaitTargetKind::WaitDisplayFence),
        ((true, false, false, false), WaitTargetKind::None),
    ];
    let kinds: Vec<_> = cases
        .iter()
        .map(|&((in_f, modeset, legacy, has_f), _)| {
            classify_display_wait_target_kind(in_f, modeset, legacy, has_f)
        })
        .collect();
    let expected: Vec<_> = cases.iter().map(|&(_, exp)| exp).collect();
    assert_eq!(kinds, expected);

    let selected: Vec<_> = [
        (false, false, false),
        (true, true, false),
        (true, false, true),
        (true, false, false),
    ]
    .into_iter()
    .map(|(in_f, modeset, legacy)| {
        let (r_fd, _w_fd) = std::io::pipe().expect("pipe");
        select_cross_gpu_wait_target(in_f, modeset, legacy, Some(r_fd.into())).kind()
    })
    .collect();
    assert_eq!(
        selected,
        vec![
            WaitTargetKind::WaitDisplayFence,
            WaitTargetKind::WaitDisplayFence,
            WaitTargetKind::WaitDisplayFence,
            WaitTargetKind::AttachInFence,
        ]
    );

    assert_eq!(
        [Ok(true), Ok(false), Err(())].map(classify_display_poll_outcome),
        [
            DisplayFencePollAction::Proceed,
            DisplayFencePollAction::WaitDisplayFence,
            DisplayFencePollAction::WaitDisplayFence,
        ]
    );
}

#[test]
fn cross_gpu_output_state_clear_resets_staging_and_damage_age() {
    let mut state: CrossGpuOutputState<u64> = CrossGpuOutputState::new();
    let r = TransferRect {
        x: 0,
        y: 0,
        width: 32,
        height: 32,
    };
    state.damage_age.record_write(7, &[r], (640, 480));
    let (full_before, _) = state
        .damage_age
        .plan_copy_rects((7, true), &[r], (640, 480));
    state.last_copy_mode = Some(TransferCopyMode::CopyImage);
    state.pending_scanout_cache_clear = false;
    state.clear();
    let (full_after, _) = state
        .damage_age
        .plan_copy_rects((7, true), &[r], (640, 480));
    assert_eq!(
        (
            full_before,
            state.last_copy_mode,
            full_after,
            state.pending_scanout_cache_clear
        ),
        (false, None, true, true)
    );
}

#[test]
fn mark_scanout_swapchain_reset_clears_render_fb_cache_and_invalidates_damage() {
    let mut state: CrossGpuOutputState<u64> = CrossGpuOutputState::new();
    let r = TransferRect {
        x: 0,
        y: 0,
        width: 16,
        height: 16,
    };
    state.render_fb_cache.insert(11, 99);
    state.damage_age.record_write(7, &[r], (640, 480));
    state.pending_scanout_cache_clear = false;

    state.mark_scanout_swapchain_reset();
    let (full_after, _) = state
        .damage_age
        .plan_copy_rects((7, true), &[r], (640, 480));
    assert!(state.render_fb_cache.is_empty());
    assert!(state.pending_scanout_cache_clear);
    assert!(full_after);
}

#[test]
fn staging_release_barrier_handles_both_asymmetric_none_cases() {
    let actions = [(true, true), (true, false), (false, true), (false, false)]
        .map(|(has_cmd, has_sig)| classify_staging_release_action(has_cmd, has_sig));
    assert_eq!(
        actions,
        [
            StagingReleaseAction::SubmitBarrierAndSignal,
            StagingReleaseAction::SubmitBarrierOnly,
            StagingReleaseAction::SubmitEmptyAndSignal,
            StagingReleaseAction::KeepFallback,
        ]
    );
}

#[test]
fn display_transfer_support_requires_strict_conjunction() {
    let none = TransferFormatFeatures::default();
    let src = TransferFormatFeatures {
        transfer_src: true,
        ..none
    };
    let dst = TransferFormatFeatures {
        transfer_dst: true,
        ..none
    };
    let blit = TransferFormatFeatures {
        blit_dst: true,
        ..none
    };
    assert_eq!(
        [
            display_transfer_features_supported(true, true, none, none),
            display_transfer_features_supported(false, true, src, dst),
            display_transfer_features_supported(true, true, src, none),
            display_transfer_features_supported(true, true, none, dst),
            display_transfer_features_supported(true, false, src, blit),
            display_transfer_features_supported(true, true, src, blit),
            display_transfer_features_supported(true, false, src, dst),
        ],
        [false, false, false, false, false, true, true]
    );
}

#[test]
fn evict_secondary_staging_runs_display_evict_before_render_clear() {
    let mut order = Vec::new();
    evict_secondary_staging_ordered(
        &mut order,
        |log| log.push("evict_display"),
        |log| log.push("clear_render"),
    );
    assert_eq!(order, vec!["evict_display", "clear_render"]);

    let cross_gpu_src = include_str!("../cross_gpu.rs");
    let fn_start = cross_gpu_src
        .find("fn evict_secondary_staging_for_primary_gpu_lost")
        .expect("evict function");
    let body = &cross_gpu_src[fn_start..];
    let evict_pos = body
        .find("tctx.evict_staging_images()")
        .expect("evict_staging_images call");
    let clear_pos = body
        .find("slot.cross_gpu.clear_with_transfer(tctx)")
        .expect("clear_with_transfer call");
    assert!(evict_pos < clear_pos);
}

#[test]
fn modeset_post_state_matches_primary_render_composited_parity() {
    assert_eq!(
        [
            compute_modeset_post_state(true, false),
            compute_modeset_post_state(true, true),
            compute_modeset_post_state(false, false),
            compute_modeset_post_state(false, true),
        ],
        [
            (true, true, true),
            (true, true, true),
            (false, false, false),
            (false, true, false),
        ]
    );
}

#[test]
fn variant_1b_probe_and_runtime_stamp_render_gpu_node() {
    let probe_src = include_str!("../cross_gpu_probe.rs");
    assert!(probe_src.contains("let render_gpu_node = rt.render_node;"));
    assert!(
        probe_src.contains("smithay_dmabuf_from_exported(slot.exported_dmabuf(), render_gpu_node)")
    );

    let zc_src = include_str!("../cross_gpu_zero_copy.rs");
    assert!(
        zc_src.contains(
            "ZeroCopyVariant::RenderAllocated => render_zero_copy_render_allocated_frame"
        )
    );
    assert!(
        zc_src.contains(
            "smithay_dmabuf_from_exported(staging_slot.exported_dmabuf(), rt.render_node)"
        )
    );
}

#[test]
fn active_drm_gpu_field_drop_order_puts_transfer_ctx_first() {
    // Rust drops struct fields in source declaration order (not repr(Rust) memory offset).
    let src = include_str!("../gpu_state.rs");
    let start = src
        .find("pub(super) struct ActiveDrmGpu {")
        .expect("ActiveDrmGpu definition");
    let body = &src[start..];
    let fields = [
        "transfer_ctx",
        "client_fb_cache",
        "overlay_fb_cache",
        "exporter",
        "gbm",
        "drm",
        "drm_fd",
    ];
    let positions: Vec<usize> = fields
        .iter()
        .map(|f| {
            body.find(&format!("pub(super) {f}:"))
                .unwrap_or_else(|| panic!("missing field {f}"))
        })
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]));

    let render_src = include_str!("../render.rs");
    let evict_pos = render_src
        .find("evict_secondary_staging_for_primary_gpu_lost(rt)")
        .expect("evict call in recover_drm_gpu_lost");
    let reset_pos = render_src
        .find("rt.scene.reset_for_gpu_lost(&mut rt.panel_host)")
        .expect("reset_for_gpu_lost call");
    assert!(evict_pos < reset_pos);
}
