// SPDX-License-Identifier: MIT

use super::super::{
    CLOCK_MONOTONIC_ID, CLOCK_REALTIME_ID, DrmContentTypeController, DrmContentTypeEnumValues,
    DrmPrimaryPlaneAsyncProps, compose_presentation_flags, compute_presentation_refresh,
    drm_event_metadata_to_timestamp, mode_frame_interval, submit_drm_async_page_flip,
};
use super::MockDrmDevice;
use smithay::{
    backend::drm::{DrmEventMetadata, DrmEventTime as DrmTime},
    reexports::{
        drm::control::{
            AtomicCommitFlags, PageFlipFlags, connector, crtc, framebuffer, plane, property,
        },
        wayland_protocols::wp::{
            content_type::v1::server::wp_content_type_v1,
            presentation_time::server::wp_presentation_feedback,
        },
    },
    wayland::presentation::Refresh,
};
use std::{
    num::NonZeroU32,
    os::fd::AsFd,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn test_connector() -> connector::Handle {
    connector::Handle::from(NonZeroU32::new(11).expect("non-zero connector"))
}

fn test_crtc() -> crtc::Handle {
    crtc::Handle::from(NonZeroU32::new(22).expect("non-zero crtc"))
}

fn test_plane() -> plane::Handle {
    plane::Handle::from(NonZeroU32::new(33).expect("non-zero plane"))
}

fn test_fb() -> framebuffer::Handle {
    framebuffer::Handle::from(NonZeroU32::new(44).expect("non-zero fb"))
}

fn test_prop(n: u32) -> property::Handle {
    property::Handle::from(NonZeroU32::new(n).expect("non-zero prop"))
}

#[test]
fn drm_content_type_controller_maps_enums_deduplicates_and_recovers_from_errors() {
    let drm = MockDrmDevice::new();
    let conn = test_connector();
    let prop = test_prop(88);
    let enums = DrmContentTypeEnumValues {
        no_data: Some(0),
        graphics: Some(1),
        photo: Some(2),
        cinema: Some(3),
        game: Some(4),
    };

    // Unsupported controller is a strict zero-ioctl no-op.
    let mut unsupported = DrmContentTypeController::unsupported();
    assert!(!unsupported.supported());
    assert!(
        !unsupported
            .apply(&drm, conn, wp_content_type_v1::Type::Game)
            .expect("unsupported apply")
    );
    unsupported.reset(&drm, conn);
    assert!(drm.state.borrow().set_calls.is_empty());

    // Probed controller starts at initial kernel value 0 ("No Data").
    let mut ctrl = DrmContentTypeController::from_probed_for_test(prop, enums, Some(0));
    assert!(ctrl.supported());
    assert_eq!(ctrl.property(), Some(prop));
    assert_eq!(ctrl.applied_raw_value(), Some(0));

    // Mapping: None -> Graphics (1), Photo -> Photo (2), Video -> Cinema (3), Game -> Game (4).
    assert!(
        ctrl.apply(&drm, conn, wp_content_type_v1::Type::None)
            .expect("apply None")
    );
    assert_eq!(ctrl.applied_raw_value(), Some(1));
    assert_eq!(drm.state.borrow().set_calls.len(), 1);

    // Steady-state deduplication: repeated identical apply issues 0 ioctls.
    assert!(
        ctrl.apply(&drm, conn, wp_content_type_v1::Type::None)
            .expect("dedup None")
    );
    assert_eq!(drm.state.borrow().set_calls.len(), 1);

    for (kind, context) in [
        (wp_content_type_v1::Type::Photo, "apply Photo"),
        (wp_content_type_v1::Type::Video, "apply Video"),
        (wp_content_type_v1::Type::Game, "apply Game"),
        (wp_content_type_v1::Type::Game, "dedup Game"),
    ] {
        assert!(ctrl.apply(&drm, conn, kind).expect(context));
    }
    assert_eq!(
        drm.state.borrow().set_calls,
        vec![(11, 88, 1), (11, 88, 2), (11, 88, 3), (11, 88, 4)]
    );

    check_content_type_recovery(&mut ctrl, &drm, conn);
    check_missing_graphics_fallback();
}

fn check_content_type_recovery(
    ctrl: &mut DrmContentTypeController,
    drm: &MockDrmDevice,
    conn: connector::Handle,
) {
    // Failed set_property invalidates cached dedup state so the next call retries.
    drm.state.borrow_mut().fail_set_property = true;
    assert!(
        ctrl.apply(drm, conn, wp_content_type_v1::Type::Photo)
            .is_err()
    );
    assert_eq!(ctrl.applied_raw_value(), None);

    drm.state.borrow_mut().fail_set_property = false;
    assert!(
        ctrl.apply(drm, conn, wp_content_type_v1::Type::Game)
            .expect("retry Game after error")
    );
    assert_eq!(ctrl.applied_raw_value(), Some(4));

    // Reset restores "No Data" (0) and clears cached dedup state for VT resume.
    ctrl.reset(drm, conn);
    assert_eq!(ctrl.applied_raw_value(), None);
    assert_eq!(drm.state.borrow().set_calls.last(), Some(&(11, 88, 0)));
}

fn check_missing_graphics_fallback() {
    // Fallback mapping when "Graphics" is absent uses "No Data".
    let minimal = DrmContentTypeEnumValues {
        no_data: Some(0),
        graphics: None,
        photo: None,
        cinema: Some(3),
        game: None,
    };
    for (kind, expected) in [
        (wp_content_type_v1::Type::None, 0),
        (wp_content_type_v1::Type::Photo, 0),
        (wp_content_type_v1::Type::Video, 3),
        (wp_content_type_v1::Type::Game, 0),
    ] {
        assert_eq!(minimal.resolve(kind), Some(expected), "{kind:?}");
    }
}

#[test]
fn presentation_flags_refresh_and_vblank_metadata_conversion() {
    check_sync_frame_flags();
    check_async_and_fallback_flags();
    check_refresh_intervals();
    assert_eq!(
        compute_presentation_refresh(Duration::ZERO, false),
        Refresh::Unknown
    );

    // Monotonic and Realtime metadata conversion with matching clock domains.
    let mono_meta = DrmEventMetadata {
        time: DrmTime::Monotonic(Duration::new(123, 456_789_000)),
        sequence: 9001,
    };
    assert_eq!(
        drm_event_metadata_to_timestamp(Some(mono_meta), CLOCK_MONOTONIC_ID),
        (Duration::new(123, 456_789_000), 9001, true)
    );

    let rt_meta = DrmEventMetadata {
        time: DrmTime::Realtime(UNIX_EPOCH + Duration::new(1_700_000_000, 123_000)),
        sequence: 42,
    };
    assert_eq!(
        drm_event_metadata_to_timestamp(Some(rt_meta), CLOCK_REALTIME_ID),
        (Duration::new(1_700_000_000, 123_000), 42, true)
    );

    // Clock-domain mismatches must fall back cleanly with has_hw_metadata = false and seq = 0.
    let (_, mismatch_mono_seq, mismatch_mono_hw) =
        drm_event_metadata_to_timestamp(Some(mono_meta), CLOCK_REALTIME_ID);
    assert_eq!(mismatch_mono_seq, 0);
    assert!(!mismatch_mono_hw);

    let (_, mismatch_rt_seq, mismatch_rt_hw) =
        drm_event_metadata_to_timestamp(Some(rt_meta), CLOCK_MONOTONIC_ID);
    assert_eq!(mismatch_rt_seq, 0);
    assert!(!mismatch_rt_hw);

    let (fallback_ts, fallback_seq, fallback_hw) =
        drm_event_metadata_to_timestamp(None, CLOCK_MONOTONIC_ID);
    assert_eq!(fallback_seq, 0);
    assert!(!fallback_hw);
    assert!(fallback_ts > Duration::ZERO || SystemTime::now() >= UNIX_EPOCH);
}

fn check_sync_frame_flags() {
    // Sync composited DRM frame with HW metadata.
    assert_eq!(
        compose_presentation_flags(true, false, false),
        wp_presentation_feedback::Kind::HwClock
            | wp_presentation_feedback::Kind::HwCompletion
            | wp_presentation_feedback::Kind::Vsync
    );
    // Sync Direct Scanout DRM frame with HW metadata.
    assert_eq!(
        compose_presentation_flags(true, true, false),
        wp_presentation_feedback::Kind::HwClock
            | wp_presentation_feedback::Kind::HwCompletion
            | wp_presentation_feedback::Kind::Vsync
            | wp_presentation_feedback::Kind::ZeroCopy
    );
}

fn check_async_and_fallback_flags() {
    // Async Direct Scanout DRM frame with HW metadata (no Vsync flag!).
    assert_eq!(
        compose_presentation_flags(true, true, true),
        wp_presentation_feedback::Kind::HwClock
            | wp_presentation_feedback::Kind::HwCompletion
            | wp_presentation_feedback::Kind::ZeroCopy
    );
    // Missing HW metadata drops HwClock | HwCompletion.
    assert_eq!(
        compose_presentation_flags(false, false, false),
        wp_presentation_feedback::Kind::Vsync
    );
}

fn check_refresh_intervals() {
    let interval_144 = mode_frame_interval(144_000);
    assert_eq!(interval_144, Duration::from_nanos(6_944_444));
    assert_eq!(
        compute_presentation_refresh(interval_144, false),
        Refresh::fixed(interval_144)
    );
    assert_eq!(
        compute_presentation_refresh(interval_144, true),
        Refresh::variable(interval_144)
    );
}

#[test]
fn submit_drm_async_page_flip_uses_expected_atomic_and_legacy_flags() {
    let drm = MockDrmDevice::new();
    let props = DrmPrimaryPlaneAsyncProps {
        fb_id: Some(test_prop(10)),
        in_fence_fd: Some(test_prop(11)),
    };

    // Atomic async flip sets NONBLOCK | PAGE_FLIP_EVENT | PAGE_FLIP_ASYNC.
    submit_drm_async_page_flip(
        &drm,
        false,
        test_crtc(),
        test_plane(),
        props,
        test_fb(),
        Some(drm.dummy_fd.as_fd()),
    )
    .expect("atomic async flip");
    let expected_atomic = (AtomicCommitFlags::NONBLOCK
        | AtomicCommitFlags::PAGE_FLIP_EVENT
        | AtomicCommitFlags::PAGE_FLIP_ASYNC)
        .bits();
    assert_eq!(drm.state.borrow().atomic_commits, vec![expected_atomic]);

    // Missing FB_ID prop returns clean Unsupported error.
    assert!(
        submit_drm_async_page_flip(
            &drm,
            false,
            test_crtc(),
            test_plane(),
            DrmPrimaryPlaneAsyncProps::default(),
            test_fb(),
            None,
        )
        .is_err()
    );

    // Legacy async flip sets EVENT | ASYNC and rejects IN_FENCE_FD.
    assert!(
        submit_drm_async_page_flip(
            &drm,
            true,
            test_crtc(),
            test_plane(),
            props,
            test_fb(),
            Some(drm.dummy_fd.as_fd()),
        )
        .is_err()
    );
    submit_drm_async_page_flip(
        &drm,
        true,
        test_crtc(),
        test_plane(),
        props,
        test_fb(),
        None,
    )
    .expect("legacy async flip");
    let expected_legacy = (PageFlipFlags::EVENT | PageFlipFlags::ASYNC).bits();
    assert_eq!(
        drm.state.borrow().legacy_flips,
        vec![(22, 44, expected_legacy)]
    );
}
