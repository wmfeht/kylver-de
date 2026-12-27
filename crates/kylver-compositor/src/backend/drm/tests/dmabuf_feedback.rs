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
    LateForeignBufferContext, LateForeignBufferOutcome, handle_late_foreign_buffer,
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
    assert!(dmabuf_format_allowed_for_import(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_INVALID,
        r,
        d
    ));
    assert!(dmabuf_format_allowed_for_import(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
        r,
        d
    ));
    assert!(dmabuf_format_allowed_for_import(
        DRM_FORMAT_XRGB8888,
        nv_tiled,
        r,
        d
    ));
    assert!(!dmabuf_format_allowed_for_import(
        DRM_FORMAT_XRGB8888,
        unknown_mod,
        r,
        d
    ));
    let _ = display.flush_clients();
}
