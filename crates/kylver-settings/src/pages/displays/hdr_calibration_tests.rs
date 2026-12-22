// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::Arc;

use kylver_protocol::ipc::{CalibrationPatchEncoding, HdrCommand, HdrPresetTarget};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::calibration::{
    ArgyllToolStatus, CcssEntry, SensorProbeResult, VerificationSummary,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::hdr::{CalibrationTargetMode, HdrContentPatch, OutputHdrPatch, SdrToHdrPatch};
use rune::FontSmoothing;

use super::hdr_calibration::{
    CalibrationEffect, CalibrationEvent, CalibrationLutOption, CalibrationPhase,
    CalibrationReviewData, CalibrationStepKind, CalibrationWindowArea, CalibrationWizardState,
    HardwareAdjustState, SweepProgress, reduce,
};
use crate::host::{
    CalibrationPatchSetRequest, CalibrationPreflightReport, InMemorySettingsHost,
    KylverSettingsHost,
};
use crate::state::{SettingsPage, SettingsState};
use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

fn ok_preflight(hdr_enabled: bool) -> CalibrationPreflightReport {
    CalibrationPreflightReport {
        tools: ArgyllToolStatus {
            spotread: Some("/usr/bin/spotread".into()),
            colprof: Some("/usr/bin/colprof".into()),
            collink: Some("/usr/bin/collink".into()),
        },
        sensor: SensorProbeResult {
            connected: true,
            instrument_name: Some("Calibrite Display Pro HL".to_owned()),
            detail: "Connected".to_owned(),
        },
        ccss_entries: vec![CcssEntry {
            name: "QD_OLED.ccss".to_owned(),
            path: PathBuf::from("/usr/share/color/argyll/ref/QD_OLED.ccss"),
            source_dir: PathBuf::from("/usr/share/color/argyll/ref"),
            technology: Some("OLED".to_owned()),
        }],
        hdr_enabled,
    }
}

fn sample_summary() -> VerificationSummary {
    VerificationSummary {
        avg_de2000: 0.58,
        max_de2000: 1.72,
        p95_de2000: 1.31,
        avg_de_itp: 0.92,
        max_de_itp: 2.15,
        white_point_cct_k: 6492.0,
        white_point_de2000: 0.44,
        peak_nits: 988.5,
        min_nits: 0.0003,
        eotf_max_error_pct: 1.8,
        patches: Vec::new(),
    }
}

fn new_host_and_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, SettingsPage::Displays);
    (host, state)
}

fn has_clear_patch(effects: &[CalibrationEffect], output: &str, session_id: u64) -> bool {
    effects.iter().any(|e| {
        matches!(
            e,
            CalibrationEffect::ClearPatch {
                output: out,
                session_id: sid,
            } if out == output && *sid == session_id
        )
    })
}

fn has_set_patch(effects: &[CalibrationEffect], apply_lut: bool, rgb: Option<[f32; 3]>) -> bool {
    effects.iter().any(|e| match e {
        CalibrationEffect::SetPatch(req) => {
            req.apply_calibration_lut == apply_lut && rgb.is_none_or(|target| req.rgb == target)
        }
        _ => false,
    })
}

fn advance_to_measuring(session_id: u64) -> CalibrationWizardState {
    let (s, _) = reduce(
        CalibrationWizardState::default(),
        CalibrationEvent::Start {
            output: "DP-1".to_owned(),
            hdr_enabled: true,
            session_id,
        },
    );
    let (s, _) = reduce(s, CalibrationEvent::PreflightComplete(ok_preflight(true)));
    let (s, _) = reduce(s, CalibrationEvent::SelectTetrahedral(true));
    let (s, _) = reduce(s, CalibrationEvent::ContinueToHardwareAdjust);
    let (s, effects) = reduce(
        s,
        CalibrationEvent::ConfirmHardwareAdjust { total_patches: 40 },
    );
    assert!(effects.contains(&CalibrationEffect::InhibitIdle(true)));
    assert!(has_set_patch(&effects, false, None));
    s
}

#[test]
fn reducer_preflight_to_measuring_transitions() {
    let (s, fx) = reduce(
        CalibrationWizardState::default(),
        CalibrationEvent::Start {
            output: "DP-1".to_owned(),
            hdr_enabled: true,
            session_id: 1,
        },
    );
    assert_eq!(s.step_kind(), CalibrationStepKind::PreflightCheck);
    assert!(matches!(
        fx.as_slice(),
        [CalibrationEffect::RunPreflight { output }] if output == "DP-1"
    ));

    let (s, _) = reduce(s, CalibrationEvent::PreflightComplete(ok_preflight(true)));
    assert_eq!(s.step_kind(), CalibrationStepKind::SelectCorrection);

    let (s, _) = reduce(s, CalibrationEvent::SelectDisplayType(Some("Q".to_owned())));
    let (s, _) = reduce(
        s,
        CalibrationEvent::SelectCcss {
            name: Some("QD_OLED.ccss".to_owned()),
            path: Some(PathBuf::from("/usr/share/color/argyll/ref/QD_OLED.ccss")),
        },
    );
    let (s, _) = reduce(
        s,
        CalibrationEvent::SelectWindowArea(CalibrationWindowArea::Pct18),
    );
    let (s, _) = reduce(
        s,
        CalibrationEvent::SelectLutSize(CalibrationLutOption::Size65),
    );
    let (s, _) = reduce(s, CalibrationEvent::SelectTetrahedral(true));
    let (s, fx) = reduce(s, CalibrationEvent::ContinueToHardwareAdjust);
    assert_eq!(s.step_kind(), CalibrationStepKind::HardwareAdjust);
    assert!(has_set_patch(&fx, false, None));

    let (s, _) = reduce(
        s,
        CalibrationEvent::HardwareReading(HardwareAdjustState {
            rgb_gain_balance: Some([1.0, 0.99, 0.98]),
            cct_k: Some(6510.0),
            luminance_nits: Some(990.0),
            dtm_warning: false,
            ..HardwareAdjustState::default()
        }),
    );
    let (s, fx) = reduce(
        s,
        CalibrationEvent::ConfirmHardwareAdjust { total_patches: 50 },
    );
    assert!(
        s.step_kind() == CalibrationStepKind::Measuring
            && s.is_mutation_locked(Some("DP-1"))
            && !s.is_mutation_locked(Some("eDP-1"))
    );
    assert!(fx.contains(&CalibrationEffect::InhibitIdle(true)));
}

#[test]
fn reducer_measuring_to_review_and_activate_transitions() {
    let s = advance_to_measuring(1);
    let (s, fx) = reduce(
        s,
        CalibrationEvent::MeasureProgress(SweepProgress {
            completed: 10,
            total: 50,
            current_patch_id: "gray-05".to_owned(),
            target_rgb: [0.5, 0.5, 0.5],
            last_measured_xyz: Some([48.0, 50.0, 54.0]),
            eta_secs: 45,
        }),
    );
    assert!(has_set_patch(&fx, false, Some([0.5, 0.5, 0.5])));

    let (s, fx) = reduce(
        s,
        CalibrationEvent::MeasureComplete {
            stage: "Running colprof".to_owned(),
        },
    );
    assert_eq!(s.step_kind(), CalibrationStepKind::Computing);
    assert!(!s.is_mutation_locked(Some("DP-1")));
    assert!(has_clear_patch(&fx, "DP-1", 1));

    let (s, fx) = reduce(
        s,
        CalibrationEvent::ComputeComplete {
            total_verify_patches: 36,
        },
    );
    assert!(s.step_kind() == CalibrationStepKind::Verifying && s.is_mutation_locked(Some("DP-1")));
    assert!(has_set_patch(&fx, true, None));

    let (s, fx) = reduce(
        s,
        CalibrationEvent::VerifyComplete(CalibrationReviewData {
            profile_path: "profiles/dp1-hdr.cube".to_owned(),
            lut_size: 65,
            before: None,
            after: sample_summary(),
        }),
    );
    assert!(
        s.step_kind() == CalibrationStepKind::ReviewAndActivate
            && !s.is_mutation_locked(None)
            && has_clear_patch(&fx, "DP-1", 1)
    );
    assert!(fx.contains(&CalibrationEffect::InhibitIdle(false)));

    let (s, fx) = reduce(s, CalibrationEvent::ActivateProfile);
    assert_eq!(s.step_kind(), CalibrationStepKind::Idle);
    assert!(has_clear_patch(&fx, "DP-1", 1));
    assert!(fx.contains(&CalibrationEffect::ReloadCalibration {
        output: "DP-1".to_owned(),
    }));
}

#[test]
fn reducer_unconditionally_clears_patch_on_abort_events() {
    let cases = [
        CalibrationEvent::Cancel,
        CalibrationEvent::WindowClosed,
        CalibrationEvent::OutputDisconnected {
            output: "DP-1".to_owned(),
        },
        CalibrationEvent::DiscardProfile,
        CalibrationEvent::DismissError,
    ];
    for event in cases {
        let measuring = advance_to_measuring(7);
        let (next, fx) = reduce(measuring, event.clone());
        let ok = next.step_kind() == CalibrationStepKind::Idle
            && has_clear_patch(&fx, "DP-1", 7)
            && fx.contains(&CalibrationEffect::InhibitIdle(false));
        assert!(ok, "abort failed for event={event:?}");
    }

    let measuring = advance_to_measuring(7);
    let (same, fx) = reduce(
        measuring,
        CalibrationEvent::OutputDisconnected {
            output: "eDP-1".to_owned(),
        },
    );
    assert!(same.step_kind() == CalibrationStepKind::Measuring && fx.is_empty());
}

#[test]
fn reducer_mode_change_errors_and_retry_increments_session() {
    let measuring = advance_to_measuring(7);
    let (err_state, fx) = reduce(
        measuring,
        CalibrationEvent::OutputModeChanged {
            output: "DP-1".to_owned(),
            hdr_enabled: false,
        },
    );
    let err_ok = err_state.step_kind() == CalibrationStepKind::Error
        && has_clear_patch(&fx, "DP-1", 7)
        && fx.contains(&CalibrationEffect::InhibitIdle(false));
    assert!(err_ok);

    let (retried, fx) = reduce(err_state, CalibrationEvent::Retry);
    assert!(
        retried.step_kind() == CalibrationStepKind::PreflightCheck
            && retried.session_id == 8
            && has_clear_patch(&fx, "DP-1", 7)
    );
}

#[test]
fn reducer_preflight_failures_and_target_mode_preset_switching() {
    let (s, _) = reduce(
        CalibrationWizardState::default(),
        CalibrationEvent::Start {
            output: "DP-1".to_owned(),
            hdr_enabled: true,
            session_id: 2,
        },
    );
    let mut missing_tools = ok_preflight(true);
    missing_tools.tools.collink = None;
    let (err, fx) = reduce(
        s.clone(),
        CalibrationEvent::PreflightComplete(missing_tools),
    );
    assert!(err.step_kind() == CalibrationStepKind::Error && has_clear_patch(&fx, "DP-1", 2));

    let mut no_sensor = ok_preflight(true);
    no_sensor.sensor.connected = false;
    no_sensor.sensor.detail = "No instrument found".to_owned();
    let (err, fx) = reduce(s.clone(), CalibrationEvent::PreflightComplete(no_sensor));
    assert!(err.step_kind() == CalibrationStepKind::Error && has_clear_patch(&fx, "DP-1", 2));

    let (sel_state, _) = reduce(s, CalibrationEvent::PreflightComplete(ok_preflight(true)));
    let (sdr_state, _) = reduce(
        sel_state,
        CalibrationEvent::SelectTargetMode(CalibrationTargetMode::SdrRgb),
    );
    match sdr_state.phase {
        CalibrationPhase::SelectCorrection { selection, .. } => {
            assert!(
                selection.patch_preset_slug == "sdr-profile-standard"
                    && selection.verify_preset_slug == "sdr-verify-standard"
                    && selection.patch_encoding() == CalibrationPatchEncoding::SdrRgb
            );
        }
        other => panic!("expected SelectCorrection, got {other:?}"),
    }
}

#[test]
fn conflicting_hdr_mutations_are_blocked_during_measuring_and_verifying() {
    let (host, mut state) = new_host_and_state();
    state.start_hdr_calibration("DP-1", true);
    state.dispatch_calibration_event(CalibrationEvent::ContinueToHardwareAdjust);
    state.dispatch_calibration_event(CalibrationEvent::ConfirmHardwareAdjust { total_patches: 20 });
    assert!(
        state.is_calibration_mutation_locked(Some("DP-1"))
            && !state.is_calibration_mutation_locked(Some("eDP-1"))
    );

    let before_cmds = host.recorded_hdr_commands().len();
    state.update_hdr_output(
        "DP-1",
        OutputHdrPatch {
            global_hdr_luminance_scale: Some(0.5),
            ..OutputHdrPatch::default()
        },
    );
    state.update_hdr_defaults_sdr(SdrToHdrPatch {
        sdr_white_nits: Some(300.0),
        ..SdrToHdrPatch::default()
    });
    state.update_hdr_defaults_hdr(HdrContentPatch {
        exposure_ev: Some(0.5),
        ..HdrContentPatch::default()
    });
    state.apply_hdr_preset(
        HdrPresetTarget::Output {
            name: "DP-1".to_owned(),
        },
        "cinema",
    );
    state.reload_hdr_config();
    assert_eq!(host.recorded_hdr_commands().len(), before_cmds);
    assert!(state.save_error.is_some());

    state.update_hdr_output(
        "eDP-1",
        OutputHdrPatch {
            global_hdr_luminance_scale: Some(0.75),
            ..OutputHdrPatch::default()
        },
    );
    assert!(state.save_error.is_none());

    state.cancel_hdr_calibration();
    assert!(!state.is_calibration_mutation_locked(None));
    assert!(host.recorded_hdr_commands().iter().any(|c| matches!(
        c,
        HdrCommand::CalibrationPatchClear { output, .. } if output == "DP-1"
    )));
}

#[test]
fn in_memory_host_calibration_round_trip_and_validation() {
    let (host, _state) = new_host_and_state();
    host.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.hdr_enabled = true;
        }
    });

    let preflight = host.hdr_calibration_preflight("DP-1").expect("preflight");
    assert!(preflight.tools.all_present() && preflight.sensor.connected && preflight.hdr_enabled);

    let polarity_err = host
        .hdr_calibration_patch_set(&CalibrationPatchSetRequest {
            output: "DP-1".to_owned(),
            session_id: 1,
            encoding: CalibrationPatchEncoding::SdrRgb,
            rgb: [0.5, 0.5, 0.5],
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: 0.10,
            apply_calibration_lut: false,
            ttl_secs: 10,
        })
        .expect_err("HDR output must reject SDR patch encoding");
    assert!(polarity_err.contains("polarity"));

    let nan_err = host
        .hdr_calibration_patch_set(&CalibrationPatchSetRequest {
            output: "DP-1".to_owned(),
            session_id: 1,
            encoding: CalibrationPatchEncoding::PqBt2020,
            rgb: [f32::NAN, 0.0, 0.0],
            surround_rgb: [0.0, 0.0, 0.0],
            window_area_fraction: 0.10,
            apply_calibration_lut: false,
            ttl_secs: 10,
        })
        .expect_err("non-finite RGB must be rejected");
    assert!(nan_err.contains("finite"));

    host.hdr_calibration_patch_set(&CalibrationPatchSetRequest {
        output: "DP-1".to_owned(),
        session_id: 3,
        encoding: CalibrationPatchEncoding::PqBt2020,
        rgb: [0.5, 0.5, 0.5],
        surround_rgb: [0.0, 0.0, 0.0],
        window_area_fraction: 0.10,
        apply_calibration_lut: false,
        ttl_secs: 10,
    })
    .expect("valid HDR patch");
    assert!(
        host.hdr_calibration_status(Some("DP-1")).expect("status")[0]
            .active_patch
            .is_some()
    );

    host.hdr_calibration_patch_clear("DP-1", 3)
        .expect("clear patch");
    assert!(
        host.hdr_calibration_status(Some("DP-1"))
            .expect("status after clear")[0]
            .active_patch
            .is_none()
    );

    host.hdr_calibration_reload(Some("DP-1")).expect("reload");
    assert_eq!(host.hdr_reload_calls(), 1);
}

#[test]
fn wizard_ui_renders_gpu_free_across_active_steps() {
    let (_host, mut state) = new_host_and_state();
    state.select_display("DP-1");
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("idle frame");
    assert!(
        rt.font_smoothing() == FontSmoothing::Off
            && rt.runtime().find("hdr-cal-start-DP-1").is_some()
    );

    let _ = rt.update_state(|s, _| {
        s.start_hdr_calibration("DP-1", true);
        true
    });
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("correction frame");
    assert!(
        rt.runtime().find("hdr-cal-step-indicator").is_some()
            && rt.runtime().find("hdr-cal-cancel").is_some()
            && rt.runtime().find("hdr-cal-continue-adjust").is_some()
    );

    let _ = rt.update_state(|s, _| {
        s.dispatch_calibration_event(CalibrationEvent::ContinueToHardwareAdjust);
        s.dispatch_calibration_event(CalibrationEvent::ConfirmHardwareAdjust { total_patches: 10 });
        true
    });
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("measuring frame");
    assert!(
        rt.runtime()
            .find("settings-row-hdr-calibration-lock-DP-1")
            .is_some()
            && rt
                .runtime()
                .find("settings-row-hdr-cal-sweep-progress")
                .is_some()
    );

    let _ = rt.update_state(|s, _| {
        s.dispatch_calibration_event(CalibrationEvent::MeasureComplete {
            stage: "colprof".to_owned(),
        });
        s.dispatch_calibration_event(CalibrationEvent::ComputeComplete {
            total_verify_patches: 36,
        });
        s.dispatch_calibration_event(CalibrationEvent::VerifyComplete(CalibrationReviewData {
            profile_path: "profiles/dp1-hdr.cube".to_owned(),
            lut_size: 33,
            before: None,
            after: sample_summary(),
        }));
        true
    });
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("review frame");
    assert!(
        rt.font_smoothing() == FontSmoothing::Off
            && rt.runtime().find("hdr-cal-review").is_some()
            && rt.runtime().find("hdr-cal-activate").is_some()
            && rt.runtime().find("hdr-cal-discard").is_some()
    );
}
