// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::hdr::OutputHdrPatch;

use super::color_profile_state::{
    COLOR_PROFILE_MODAL_DELAY, ColorProfileEvent, ColorProfileOpKind,
};
use crate::host::{
    CalibrationLutSummarySnapshot, InMemorySettingsHost, KylverSettingsHost,
    OutputCalibrationStatusSnapshot,
};
use crate::state::{SettingsPage, SettingsState};
use crate::{APP_ID, view};

fn new_host_and_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, SettingsPage::Displays);
    (host, state)
}

fn step_frame(rt: &mut CpuPanelRuntime<SettingsState>) {
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("frame");
}

fn has_label(rt: &CpuPanelRuntime<SettingsState>, needle: &str) -> bool {
    rt.runtime().elements().iter().any(|el| {
        !el.exiting
            && (el.text.as_deref().is_some_and(|t| t.contains(needle))
                || el.label.as_deref().is_some_and(|t| t.contains(needle)))
    })
}

#[test]
fn color_profile_card_visible_on_sdr_and_hdr_outputs_and_hidden_when_disabled() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);

    assert!(
        rt.runtime()
            .find("displays-color-profile-section")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-row-color-profile-active-DP-1")
            .is_some()
    );
    assert!(rt.runtime().find("color-profile-select-DP-1").is_some());
    assert!(rt.runtime().find("color-profile-export-DP-1").is_some());
    assert!(rt.runtime().find("color-profile-clear-DP-1").is_some());
    assert!(has_label(&rt, "Default (EDID / sRGB)"));
    assert!(has_label(&rt, "SDR"));
    let export_el = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("color-profile-export-DP-1"))
        .expect("export");
    assert!(
        !export_el.disabled,
        "export must stay enabled when uncalibrated"
    );

    // Flip DP-1 to HDR active -> badge switches to HDR and card stays visible.
    host.mutate_displays(|d| {
        if let Some(out) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            out.hdr_capable = true;
            out.hdr_enabled = true;
            out.hdr_active = true;
        }
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_displays();
        true
    });
    step_frame(&mut rt);
    assert!(
        rt.runtime()
            .find("displays-color-profile-section")
            .is_some()
    );
    assert!(has_label(&rt, "HDR"));

    // Disable DP-1 -> Color Profile card hides.
    host.mutate_displays(|d| {
        if let Some(out) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            out.enabled = false;
        }
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_displays();
        true
    });
    step_frame(&mut rt);
    assert!(
        rt.runtime()
            .find("displays-color-profile-section")
            .is_none()
    );
}

#[test]
fn color_profile_shows_description_vcgt_error_banner_and_ab_toggle() {
    let (_host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    state.update_hdr_output(
        "DP-1",
        OutputHdrPatch {
            calibration_enabled: Some(true),
            calibration_sdr_profile: Some("profiles/DP-1-sdr.icc".to_owned()),
            ..OutputHdrPatch::default()
        },
    );
    state.hdr.calibration_status.insert(
        "DP-1".to_owned(),
        OutputCalibrationStatusSnapshot {
            output: "DP-1".to_owned(),
            hdr_enabled: false,
            calibration_enabled: true,
            active_lut: Some(CalibrationLutSummarySnapshot {
                profile: "profiles/DP-1-sdr.icc".to_owned(),
                path: "/tmp/DP-1-sdr.icc".to_owned(),
                description: Some("Dell U2723QE Calibrated".to_owned()),
                format: Some("icc".to_owned()),
                vcgt_present: true,
                generation: 1,
                lut_3d_size: 33,
                shaper_1d_size: 1024,
                shaper_mode: "linear".to_owned(),
                tetrahedral: true,
                output_is_encoded: true,
                meta: None,
            }),
            active_patch: None,
            last_error: Some("corrupt ICC header".to_owned()),
        },
    );
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);

    assert!(has_label(&rt, "Dell U2723QE Calibrated"));
    assert!(has_label(&rt, "vcgt"));
    assert!(rt.runtime().find("color-profile-error-DP-1").is_some());
    assert!(has_label(&rt, "corrupt ICC header"));

    // A/B toggle disables profile without clearing assigned file.
    let mut cfg_out = None;
    let _ = rt.update_state(|s, _| {
        s.toggle_color_profile_enabled("DP-1", false);
        cfg_out = Some(s.hdr_output_config("DP-1"));
        true
    });
    step_frame(&mut rt);
    let cfg = cfg_out.expect("cfg");
    assert!(!cfg.calibration_enabled);
    assert_eq!(
        cfg.calibration_sdr_profile.as_deref(),
        Some("profiles/DP-1-sdr.icc")
    );
    assert!(has_label(&rt, "Disabled (A/B bypass)"));
}

#[test]
fn delayed_progress_modal_renders_after_120ms_and_cancel_discards_stale() {
    let (_host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    let t0 = Instant::now();
    state.dispatch_color_profile_event(ColorProfileEvent::Start {
        output: "DP-1".to_owned(),
        kind: ColorProfileOpKind::Import,
        stage: "Validating ICC profile".to_owned(),
        now: t0,
    });
    let job_id = state
        .hardware_ops
        .color_profile_ui
        .active_job
        .as_ref()
        .expect("job")
        .job_id;
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);
    assert!(rt.runtime().find("color-profile-progress-modal").is_none());

    let _ = rt.update_state(|s, _| {
        s.dispatch_color_profile_event(ColorProfileEvent::Progress {
            job_id,
            output: "DP-1".to_owned(),
            stage: "Building 3D color LUT".to_owned(),
            fraction: 0.6,
            now: t0 + COLOR_PROFILE_MODAL_DELAY + Duration::from_millis(10),
        });
        true
    });
    step_frame(&mut rt);
    assert!(rt.runtime().find("color-profile-progress-modal").is_some());
    assert!(has_label(&rt, "Building 3D color LUT"));
    assert!(has_label(&rt, "60%"));

    // Verify 0% and 100% boundary rendering cleanly.
    for frac in [0.0_f32, 1.0_f32] {
        let _ = rt.update_state(|s, _| {
            s.dispatch_color_profile_event(ColorProfileEvent::Progress {
                job_id,
                output: "DP-1".to_owned(),
                stage: "Checking bounds".to_owned(),
                fraction: frac,
                now: t0 + COLOR_PROFILE_MODAL_DELAY + Duration::from_millis(20),
            });
            true
        });
        step_frame(&mut rt);
        assert!(rt.runtime().find("color-profile-progress-modal").is_some());
    }
    assert!(has_label(&rt, "100%"));

    let mut notice = None;
    let _ = rt.update_state(|s, _| {
        s.cancel_color_profile_op();
        s.dispatch_color_profile_event(ColorProfileEvent::Complete {
            job_id,
            output: "DP-1".to_owned(),
            notice: Some("stale".to_owned()),
        });
        notice = s.hardware_ops.color_profile_ui.status_notice.clone();
        true
    });
    step_frame(&mut rt);
    assert!(rt.runtime().find("color-profile-progress-modal").is_none());
    assert!(notice.is_none());
}

fn seed_mismatched_sdr_status(state: &mut SettingsState) {
    state.hdr.calibration_status.insert(
        "DP-1".to_owned(),
        OutputCalibrationStatusSnapshot {
            output: "DP-1".to_owned(),
            hdr_enabled: false,
            calibration_enabled: true,
            active_lut: Some(CalibrationLutSummarySnapshot {
                profile: "profiles/DP-1-sdr.icc".to_owned(),
                path: "/tmp/DP-1-sdr.icc".to_owned(),
                description: Some("WRONG SDR DESC".to_owned()),
                format: Some("icc".to_owned()),
                vcgt_present: true,
                generation: 1,
                lut_3d_size: 33,
                shaper_1d_size: 1024,
                shaper_mode: "linear".to_owned(),
                tetrahedral: true,
                output_is_encoded: true,
                meta: None,
            }),
            active_patch: None,
            last_error: Some("stale SDR error".to_owned()),
        },
    );
}

#[test]
fn slot_and_status_follow_hdr_enabled_not_hdr_active() {
    let (host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    host.mutate_displays(|d| {
        if let Some(out) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            out.hdr_capable = true;
            out.hdr_enabled = true;
            out.hdr_active = false;
        }
    });
    state.refresh_displays();
    state.update_hdr_output(
        "DP-1",
        OutputHdrPatch {
            calibration_enabled: Some(true),
            calibration_profile: Some("profiles/DP-1-hdr.icc".to_owned()),
            calibration_sdr_profile: Some("profiles/DP-1-sdr.icc".to_owned()),
            ..OutputHdrPatch::default()
        },
    );
    seed_mismatched_sdr_status(&mut state);

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (960.0, 720.0), 1.0).expect("runtime");
    step_frame(&mut rt);
    assert!(has_label(&rt, "HDR"));
    assert!(has_label(&rt, "DP-1-hdr.icc"));
    assert!(!has_label(&rt, "WRONG SDR DESC"));
    assert!(!has_label(&rt, "vcgt"));
    assert!(!has_label(&rt, "stale SDR error"));
    assert!(rt.runtime().find("color-profile-error-DP-1").is_none());
}

#[test]
fn color_profile_buttons_stay_within_narrow_620px_viewport() {
    let (_host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (620.0, 560.0), 1.0).expect("runtime");
    step_frame(&mut rt);

    for key in [
        "color-profile-select-DP-1",
        "color-profile-export-DP-1",
        "color-profile-clear-DP-1",
    ] {
        let el = rt
            .runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing `{key}`"));
        assert!(
            el.rect[0] + el.rect[2] <= 620.0,
            "`{key}` overflowed narrow viewport: {:?}",
            el.rect
        );
    }
}
