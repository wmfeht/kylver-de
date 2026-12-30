// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_core::{DmabufFormatPair, SurfaceOverlayState};
use kylver_gpu::{
    ClientBufferId, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    DrmFormatModifier, ScanoutFormatModifier,
};
use smithay::reexports::wayland_server::Display;
use wayland_client::Proxy;

use super::super::dmabuf_feedback_sync::{
    SurfaceFeedbackCacheKey, hash_scanout_formats, logical_output_for_slot,
    resolve_feedback_output_device, resolve_feedback_output_device_ids,
};
use super::super::foreign_surface_sync::{
    LateForeignBufferContext, LateForeignBufferOutcome, MAX_LOGGED_LATE_FOREIGN_BUFFERS,
    ReverseCopyReleaseAction, handle_late_foreign_buffer, plan_reverse_copy_finalization,
    record_late_foreign_buffer_log, should_run_foreign_reverse_copy,
};
use super::wayland_harness::{ConnectedTestClient, create_two_output_capture_state};
use crate::{
    state::KylverState,
    syncobj::{
        SecondaryFeedbackContext, SurfaceSyncPoints, build_feedback_from_plan,
        dmabuf_format_allowed_for_import, plan_secondary_scanout_feedback,
    },
};

#[test]
fn late_foreign_buffer_revokes_logs_once_and_retains_last_good() {
    let (mut display, mut state, _primary_id, _secondary_id) = create_two_output_capture_state();
    let mut client = ConnectedTestClient::connect(&mut display, &mut state);
    let (_file, _pool, buf) = client.create_shm_buffer(c"late-foreign");
    let (surf, _xdg, _tl) = client.create_mapped_toplevel(&buf, "late-foreign");
    client.pump(&mut display, &mut state);
    let wl_surface = state
        .windows
        .values()
        .find_map(|w| w.wl_surface())
        .expect("mapped server wl_surface");
    let default_fourccs: HashSet<u32> = [DRM_FORMAT_XRGB8888].into_iter().collect();
    let sampleable = [DmabufFormatPair::new(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let plan = plan_secondary_scanout_feedback(&SecondaryFeedbackContext {
        render_device: 0xE280,
        output_device: 0xE280,
        is_fullscreen: false,
        overlay_state: SurfaceOverlayState::None,
        render_sampleable_formats: &sampleable,
        output_primary_plane_formats: &[],
        default_fourccs: &default_fourccs,
    });
    let default_fb = build_feedback_from_plan(&plan);
    let mut logged = HashSet::new();
    let buf_id = ClientBufferId(77);
    let empty = SurfaceSyncPoints::default();

    let first = handle_late_foreign_buffer(
        LateForeignBufferContext {
            surface: &wl_surface,
            buffer_id: buf_id,
            default_feedback: default_fb.as_ref(),
            sync_points: &empty,
        },
        &mut logged,
    );
    assert_eq!(
        first,
        LateForeignBufferOutcome::RetainLastGood {
            revoked_feedback: default_fb.is_some(),
            signaled_release: false,
            logged_warning: true,
        }
    );

    let second = handle_late_foreign_buffer(
        LateForeignBufferContext {
            surface: &wl_surface,
            buffer_id: buf_id,
            default_feedback: default_fb.as_ref(),
            sync_points: &empty,
        },
        &mut logged,
    );
    assert_eq!(
        second,
        LateForeignBufferOutcome::RetainLastGood {
            revoked_feedback: default_fb.is_some(),
            signaled_release: false,
            logged_warning: false,
        }
    );
    let _ = surf.id();
    let _ = display.flush_clients();
}

#[test]
fn dmabuf_imported_validation_keeps_invalid_and_accepts_union_of_r_and_d() {
    let nv_tiled = 0x0300_0000_0060_6014_u64;
    let unknown_mod = 0x0F00_0000_0000_0001_u64;
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-dmabuf-import-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    let mods = [DrmFormatModifier {
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        sampleable: true,
        renderable: true,
    }];
    let d_scanout = [ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, nv_tiled)];
    assert!(state.init_dmabuf_from_vulkan(&mods, None, Some(0xE280)));
    state.set_allowed_secondary_scanout_formats(d_scanout.to_vec());

    let r = state.render_sampleable_formats();
    let d = state.allowed_secondary_scanout_formats();
    let actual = [
        DRM_FORMAT_MOD_INVALID,
        DRM_FORMAT_MOD_LINEAR,
        nv_tiled,
        unknown_mod,
    ]
    .map(|modifier| dmabuf_format_allowed_for_import(DRM_FORMAT_XRGB8888, modifier, r, d));
    assert_eq!(actual, [true, true, true, false]);
    let _ = display.flush_clients();
}

#[test]
fn resolve_feedback_output_device_skips_dumb_only_and_inactive_secondary_gpus() {
    let render_r = 0xE280_u64;
    let card_d = 0xE201_u64;
    let render_d = 0xE281_u64;
    let resolved = [
        resolve_feedback_output_device_ids(render_r, card_d, card_d, true),
        resolve_feedback_output_device_ids(render_r, card_d, render_d, false),
        resolve_feedback_output_device(render_r, None, true),
        resolve_feedback_output_device_ids(render_r, card_d, render_d, true),
    ];
    assert_eq!(resolved, [render_r, render_r, render_r, render_d]);
}

#[test]
fn logical_output_resolves_mirror_source_for_feedback() {
    let source = kylver_core::OutputId(1);
    let mirror = kylver_core::OutputId(2);
    assert_eq!(logical_output_for_slot(source, None), source);
    assert_eq!(logical_output_for_slot(mirror, Some(source)), source);
}

#[test]
fn reverse_copy_finalization_never_releases_prematurely_after_submit() {
    let ok = plan_reverse_copy_finalization(true, true);
    assert!(!ok.revoke_feedback);
    assert_eq!(
        ok.release_action,
        ReverseCopyReleaseAction::AttachSubmittedSyncFd
    );

    let import_failed_after_submit = plan_reverse_copy_finalization(true, false);
    assert!(import_failed_after_submit.revoke_feedback);
    assert_eq!(
        import_failed_after_submit.release_action,
        ReverseCopyReleaseAction::AttachSubmittedSyncFd
    );

    let pre_submit_failed = plan_reverse_copy_finalization(false, false);
    assert!(pre_submit_failed.revoke_feedback);
    assert_eq!(
        pre_submit_failed.release_action,
        ReverseCopyReleaseAction::SignalImmediately
    );
}

#[test]
fn reused_wl_buffer_with_new_commit_reruns_reverse_copy() {
    let buf = ClientBufferId(42);
    let results = [
        should_run_foreign_reverse_copy(None, buf, Some(1), true),
        should_run_foreign_reverse_copy(Some((buf, Some(1))), buf, Some(2), true),
        should_run_foreign_reverse_copy(Some((buf, Some(1))), buf, None, true),
        should_run_foreign_reverse_copy(Some((buf, Some(1))), buf, Some(1), false),
        should_run_foreign_reverse_copy(Some((buf, Some(1))), buf, Some(1), true),
    ];
    assert_eq!(results, [true, true, true, true, false]);
}

#[test]
fn logged_late_foreign_buffers_is_bounded_and_feedback_cache_key_tracks_inputs() {
    let mut logged = HashSet::new();
    for i in 1..=(MAX_LOGGED_LATE_FOREIGN_BUFFERS as u64) {
        assert!(record_late_foreign_buffer_log(
            &mut logged,
            ClientBufferId(i)
        ));
    }
    let dup = record_late_foreign_buffer_log(&mut logged, ClientBufferId(1));
    let overflow = record_late_foreign_buffer_log(
        &mut logged,
        ClientBufferId(MAX_LOGGED_LATE_FOREIGN_BUFFERS as u64 + 1),
    );
    assert_eq!((dup, overflow, logged.len()), (false, true, 1));

    let node = smithay::backend::drm::DrmNode::from_dev_id(0xE201).expect("node");
    let fmt_a = [ScanoutFormatModifier::new(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let base = SurfaceFeedbackCacheKey {
        output_id: kylver_core::OutputId(1),
        gpu_node: node,
        output_device: 0xE281,
        is_fullscreen: true,
        has_shader_override: false,
        has_active_capture: false,
        capture_tap_supported: false,
        in_structural_transition: false,
        overlay_state: SurfaceOverlayState::None,
        modifiers_gen: 1,
        plane_formats_hash: hash_scanout_formats(&fmt_a),
    };
    let changed_gen = SurfaceFeedbackCacheKey {
        modifiers_gen: 2,
        ..base
    };
    assert_eq!(base, base);
    assert_ne!(base, changed_gen);
}
