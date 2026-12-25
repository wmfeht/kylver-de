// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::DpmsMode;

#[test]
fn broker_badge_needs_a_current_frame_on_every_enabled_display() {
    let (_display, mut state) = test_state("badge-outputs", Size::new(800, 600));
    let first = state.primary_output().expect("first").id;
    state.set_broker_activity(true);
    let original = state.broker_badge_epoch();
    assert!(original.is_some());
    assert!(!state.broker_badge_presented());
    state.record_broker_badge_frames(|_| original);
    assert!(state.broker_badge_presented());

    let second = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: 800,
        ..state.primary_output_info().expect("summary").clone()
    });
    assert!(!state.broker_badge_presented());
    let current = state.broker_badge_epoch();
    state.record_broker_badge_frames(|id| if id == first { current } else { None });
    assert!(!state.broker_badge_presented());
    state.record_broker_badge_frames(|id| if id == first { original } else { current });
    assert!(!state.broker_badge_presented());
    state.record_broker_badge_frames(|_| current);
    assert!(state.broker_badge_presented());
    state.record_broker_badge_frames(|id| if id == second { current } else { None });
    assert!(!state.broker_badge_presented());

    state.remove_output(second).expect("unplug");
    state.record_broker_badge_frames(|_| current);
    assert!(!state.broker_badge_presented());
    let remaining = state.broker_badge_epoch();
    state.record_broker_badge_frames(|_| remaining);
    assert!(state.broker_badge_presented());
    state.remove_output(first).expect("last unplug");
    let empty = state.broker_badge_epoch();
    state.record_broker_badge_frames(|_| empty);
    assert!(!state.broker_badge_presented());
}

#[test]
fn broker_badge_rejects_late_flips_after_stop_or_reconfiguration() {
    let (_display, mut state) = test_state("badge-stop", Size::new(800, 600));
    state.set_broker_activity(true);
    let queued = state.broker_badge_epoch();
    state.set_broker_activity(false);
    state.record_broker_badge_frames(|_| queued);
    assert!(!state.broker_badge_presented());
    state.set_broker_activity(true);
    state.record_broker_badge_frames(|_| queued);
    assert!(!state.broker_badge_presented());
    let active = state.broker_badge_epoch();
    state.record_broker_badge_frames(|_| active);
    state.set_broker_activity(true);
    assert!(state.broker_badge_presented());

    state.resize_output(Size::new(1024, 768));
    assert!(!state.broker_badge_presented());
    state.record_broker_badge_frames(|_| active);
    assert!(!state.broker_badge_presented());
}

#[test]
fn broker_badge_loses_visibility_on_power_off_and_lock() {
    let (_display, mut state) = test_state("badge-power", Size::new(800, 600));
    state.set_broker_activity(true);
    let first = state.broker_badge_epoch();
    state.record_broker_badge_frames(|_| first);
    assert!(state.broker_badge_presented());
    state.request_dpms(DpmsMode::Off, None);
    assert!(!state.broker_badge_presented());
    state.request_dpms(DpmsMode::On, None);
    let _ = state.take_pending_dpms_apply();
    state.record_broker_badge_frames(|_| first);
    assert!(!state.broker_badge_presented());
    let fresh = state.broker_badge_epoch();
    state.record_broker_badge_frames(|_| fresh);
    assert!(state.broker_badge_presented());
    state.dispatch(Action::LockSession);
    assert!(!state.broker_badge_presented());
    assert!(state.broker_badge_epoch().is_none());
}

#[test]
fn broker_badge_requires_full_size_on_each_logical_and_physical_output() {
    let (_display, mut state) = test_state("badge-size", Size::new(800, 600));
    state.set_broker_activity(true);
    for (width, height, scale_120, transform, expected) in [
        (100, 100, 60, 0, false),
        (200, 100, 240, 0, false),
        (112, 35, 120, 0, false),
        (36, 112, 120, 1, true),
        (112, 36, 120, 1, false),
    ] {
        let output = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 800,
            width,
            height,
            scale_120,
            transform,
            ..state.primary_output_info().expect("summary").clone()
        });
        let epoch = state.broker_badge_epoch();
        state.record_broker_badge_frames(|_| epoch);
        assert_eq!(state.broker_badge_presented(), expected, "{width}x{height}");
        state.remove_output(output).expect("unplug");
    }
}

#[test]
fn broker_badge_rejects_enabled_mirrors_even_with_current_frames() {
    let (_display, mut state) = test_state("badge-mirror", Size::new(3840, 2160));
    let source = state.primary_output_info().expect("source").clone();
    state.set_broker_activity(true);
    for enabled in [true, false] {
        let mirror = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 320,
            height: 180,
            scale_120: 120,
            enabled,
            mirror_of: Some(source.name.clone()),
            ..source.clone()
        });
        let epoch = state.broker_badge_epoch();
        state.record_broker_badge_frames(|_| epoch);
        assert_eq!(state.broker_badge_presented(), !enabled);
        state.remove_output(mirror).expect("unplug");
    }
}

#[cfg(debug_assertions)]
#[test]
fn drm_badge_proof_requires_a_fresh_clear_flip_on_each_presented_output() {
    let (_display, mut state) = test_state("drm-badge", Size::new(800, 600));
    let first = state.primary_output().expect("first").id;
    let second = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: -800,
        ..state.primary_output_info().expect("summary").clone()
    });
    state.set_broker_activity(true);
    let epoch = state.broker_badge_epoch().expect("epoch");
    state.record_broker_badge_frames(|id| (id == first).then_some(epoch));
    assert!(state.drm_badge_presentation().is_none());
    state.record_broker_badge_frames(|_| Some(epoch));
    let proof = state.drm_badge_presentation().expect("presented");
    assert!(state.drm_badge_presentation().is_none());
    assert_eq!(proof["event"], "presented");
    assert_eq!(proof["epoch"], epoch.get());
    assert_eq!(proof["outputs"].as_array().expect("outputs").len(), 2);
    assert_eq!(
        proof["outputs"][1],
        serde_json::json!({
            "id": second.0, "name":"HDMI-A-1", "width":800,"height":600,
            "x":-800,"y":0,"scale_120":120,"transform":0
        })
    );
    state.pointer_location = (-400., 26.).into();
    assert_eq!(
        state.drm_badge_click().expect("click"),
        serde_json::json!({
            "event":"click","id":second.0,"epoch":epoch.get()
        })
    );
    assert!(state.drm_badge_clear_epoch().is_none());
    assert!(state.drm_badge_clear(|_| Some(epoch)).is_none());
    state.set_broker_activity(false);
    assert!(state.drm_badge_click().is_none());
    let stamp = state.drm_badge_clear_epoch();
    assert_eq!(stamp, Some(epoch));
    assert!(state.drm_badge_clear(|_| None).is_none());
    assert!(
        state
            .drm_badge_clear(|id| if id == first { stamp } else { None })
            .is_none()
    );
    let stale = std::num::NonZeroU64::new(epoch.get() + 1);
    assert!(
        state
            .drm_badge_clear(|id| if id == first { stale } else { stamp })
            .is_none()
    );
    let cleared = state.drm_badge_clear(|_| stamp).expect("cleared");
    assert_eq!(cleared["event"], "cleared");
    assert_eq!(cleared["epoch"], proof["epoch"]);
    assert_eq!(cleared["outputs"], proof["outputs"]);
    assert!(state.drm_badge_clear_epoch().is_none());
    assert!(state.drm_badge_clear(|_| stamp).is_none());
}

#[cfg(debug_assertions)]
#[test]
fn drm_badge_proof_rejects_reconfiguration_and_session_loss() {
    for case in 0..3 {
        let (_display, mut state) = test_state("drm-badge-stale", Size::new(800, 600));
        let second = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 800,
            ..state.primary_output_info().expect("summary").clone()
        });
        state.set_broker_activity(true);
        let epoch = state.broker_badge_epoch();
        state.record_broker_badge_frames(|_| epoch);
        assert!(state.drm_badge_presentation().is_some());
        state.set_broker_activity(false);
        let stamp = state.drm_badge_clear_epoch();
        assert_eq!(stamp, epoch);
        match case {
            0 => {
                state.remove_output(second).expect("unplug");
            }
            1 => state.invalidate_broker_badge(),
            _ => state.resize_output(Size::new(1024, 768)),
        }
        assert!(state.drm_badge_clear_epoch().is_none());
        assert!(state.drm_badge_clear(|_| stamp).is_none());
    }
}
