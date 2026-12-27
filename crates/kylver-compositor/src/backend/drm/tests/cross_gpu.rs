// SPDX-License-Identifier: MIT

use super::super::cross_gpu::{
    CrossGpuOutputState, DisplayFencePollAction, WaitTargetKind, classify_display_poll_outcome,
    classify_display_wait_target_kind, select_cross_gpu_wait_target,
};
use kylver_gpu::{TransferCopyMode, TransferRect};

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
    let mut state = CrossGpuOutputState::new();
    let r = TransferRect {
        x: 0,
        y: 0,
        width: 32,
        height: 32,
    };
    state.damage_age.record_write(7, &[r]);
    let (full_before, _) = state
        .damage_age
        .plan_copy_rects((7, true), &[r], (640, 480));
    state.last_copy_mode = Some(TransferCopyMode::CopyImage);
    state.clear();
    let (full_after, _) = state
        .damage_age
        .plan_copy_rects((7, true), &[r], (640, 480));
    assert_eq!(
        (full_before, state.last_copy_mode, full_after),
        (false, None, true)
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
