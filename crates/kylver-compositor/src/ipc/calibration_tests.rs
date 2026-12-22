// SPDX-License-Identifier: MIT

use std::fs;

use kylver_core::{Action, OutputId, Size};
use kylver_gpu::{COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020, LutShaperMode};
use kylver_protocol::ipc::{
    CalibrationPatchEncoding, ControlRequest, ControlResponse, HdrCommand, OutputSummary,
};
use kylver_tokens::hdr::{HdrMetadataMode, OutputHdrPatch};
use smithay::{
    backend::input::{KeyState, Keycode},
    reexports::wayland_server::Display,
};
use tempfile::TempDir;

use crate::{
    backend::scene::probe_calibration_frame_state,
    edid::{EdidChromaticity, EdidCieXy10},
    hdr_store::{CalibrationProfileMetadata, HdrConfigStore, write_profile_meta_atomic},
    ipc::dispatch::{DispatchOutcome, handle_request},
    state::KylverState,
};

const EV_ESC: u32 = 1;
const EV_LEFTSHIFT: u32 = 42;
const EV_LEFTMETA: u32 = 125;

fn is_ok(resp: &ControlResponse) -> bool {
    matches!(resp, ControlResponse::Ok { .. })
}

fn ok_data(resp: ControlResponse) -> serde_json::Value {
    match resp {
        ControlResponse::Ok { data, .. } => data.expect("expected response data"),
        ControlResponse::Err { message } => panic!("expected Ok response, got Err({message})"),
    }
}

fn valid_cube_17() -> String {
    let n = 17usize;
    let mut out = format!("LUT_3D_SIZE {n}\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                out.push_str(&format!(
                    "{:.6} {:.6} {:.6}\n",
                    r as f32 / (n - 1) as f32,
                    g as f32 / (n - 1) as f32,
                    b as f32 / (n - 1) as f32
                ));
            }
        }
    }
    out
}

fn setup_state_with_output(
    hdr_enabled: bool,
) -> (TempDir, Display<KylverState>, KylverState, OutputId) {
    let tmp = TempDir::new().expect("tempdir");
    fs::create_dir_all(tmp.path().join("profiles")).expect("mkdir profiles");
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-cal-ipc-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    state.hdr_store = HdrConfigStore::load_from_path(tmp.path().join("hdr.toml"));
    let oid = state.primary_output().expect("primary output").id;
    let mut info = state.outputs.get(oid).expect("managed").info.clone();
    info.name = "DP-1".to_owned();
    info.serial = "SER123".to_owned();
    info.hdr_capable = true;
    info.hdr_enabled = hdr_enabled;
    state.reconfigure_output(oid, info).expect("configure");
    (tmp, display, state, oid)
}

fn install_profile(tmp: &TempDir, name: &str, meta: Option<&CalibrationProfileMetadata>) {
    let profiles = tmp.path().join("profiles");
    fs::write(profiles.join(name), valid_cube_17()).expect("write cube");
    if let Some(m) = meta {
        let _ = write_profile_meta_atomic(&profiles, name, m).expect("write meta");
    }
}

fn enable_profile(state: &mut KylverState, hdr_enabled: bool, name: &str) {
    let mut patch = OutputHdrPatch {
        calibration_enabled: Some(true),
        ..OutputHdrPatch::default()
    };
    if hdr_enabled {
        patch.hdr_metadata_mode = Some(HdrMetadataMode::AutoEdid);
        patch.calibration_profile = Some(name.to_owned());
    } else {
        patch.calibration_sdr_profile = Some(name.to_owned());
    }
    state
        .hdr_store
        .upsert_output_patch("DP-1", Some("SER123"), &patch, false)
        .expect("patch config");
}

fn sample_edid_chrom() -> EdidChromaticity {
    let xy = |x: f32, y: f32| EdidCieXy10 {
        x_1024: (x * 1024.0).round() as u16,
        y_1024: (y * 1024.0).round() as u16,
    };
    EdidChromaticity {
        red: xy(0.64, 0.33),
        green: xy(0.30, 0.60),
        blue: xy(0.15, 0.06),
        white: xy(0.3127, 0.3290),
    }
}

fn send_hdr(state: &mut KylverState, command: HdrCommand) -> ControlResponse {
    match handle_request(state, ControlRequest::Hdr { command }) {
        DispatchOutcome::Immediate(resp) => resp,
        _ => panic!("expected immediate IPC response"),
    }
}

fn patch_cmd(
    output: &str,
    session_id: u64,
    encoding: CalibrationPatchEncoding,
    apply_lut: bool,
) -> HdrCommand {
    HdrCommand::CalibrationPatchSet {
        output: output.to_owned(),
        session_id,
        encoding,
        rgb: [0.5, 0.5, 0.5],
        surround_rgb: [0.0, 0.0, 0.0],
        window_area_fraction: 0.10,
        apply_calibration_lut: apply_lut,
        ttl_secs: 10,
    }
}

#[test]
fn ipc_calibration_reload_sets_measured_primaries_and_clears_on_remove() {
    let (tmp, _display, mut state, oid) = setup_state_with_output(true);
    let measured = [[0.70, 0.29], [0.17, 0.79], [0.13, 0.04], [0.3127, 0.3290]];
    install_profile(
        &tmp,
        "hdr.cube",
        Some(&CalibrationProfileMetadata {
            primaries_xy: Some(measured),
            ..CalibrationProfileMetadata::default()
        }),
    );
    state
        .color_management
        .set_output_edid_primaries(oid, Some(sample_edid_chrom()));
    enable_profile(&mut state, true, "hdr.cube");

    let reload = send_hdr(
        &mut state,
        HdrCommand::CalibrationReload {
            output: Some("DP-1".to_owned()),
        },
    );
    assert!(is_ok(&reload), "reload failed: {reload:?}");
    assert_eq!(
        state.color_management.output_measured_primaries(oid),
        Some(measured)
    );
    assert_eq!(
        state
            .output_color_description(oid, 2, None)
            .target_primaries,
        measured
    );

    let _ = state.remove_output(oid);
    assert!(state.color_management.output_edid_primaries(oid).is_none());
    assert!(
        state
            .color_management
            .output_measured_primaries(oid)
            .is_none()
    );
    assert!(
        state
            .hdr_store
            .calibration()
            .active_lut(oid, true)
            .is_none()
    );
}

#[test]
fn ipc_patch_set_enforces_exclusivity_status_and_clear() {
    let (tmp, _display, mut state, oid) = setup_state_with_output(true);
    install_profile(&tmp, "hdr.cube", None);
    enable_profile(&mut state, true, "hdr.cube");
    assert!(is_ok(&send_hdr(
        &mut state,
        HdrCommand::CalibrationReload { output: None },
    )));

    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 7, CalibrationPatchEncoding::PqBt2020, true),
    )));
    assert!(state.hdr_store.calibration().has_active_patch(oid));
    assert!(!is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 8, CalibrationPatchEncoding::PqBt2020, false),
    )));

    let status = send_hdr(
        &mut state,
        HdrCommand::CalibrationStatus {
            output: Some("DP-1".to_owned()),
        },
    );
    let data = ok_data(status);
    assert_eq!(data["active_patch"]["session_id"], 7);
    assert_eq!(data["active_lut"]["shaper_mode"], "pq");

    assert!(is_ok(&send_hdr(
        &mut state,
        HdrCommand::CalibrationPatchClear {
            output: "DP-1".to_owned(),
            session_id: 7,
        },
    )));
    assert!(!state.hdr_store.calibration().has_active_patch(oid));
}

#[test]
fn patch_teardown_on_lock_rename_hdr_drop_and_super_shift_escape() {
    let (_tmp, _display, mut state, oid) = setup_state_with_output(true);
    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 1, CalibrationPatchEncoding::PqBt2020, false),
    )));
    state.enforce_lock_entry_lockdown();
    assert!(!state.hdr_store.calibration().has_active_patch(oid));

    state.dispatch(Action::LockSession);
    assert!(!is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 1, CalibrationPatchEncoding::PqBt2020, false),
    )));
    state.dispatch(Action::SessionUnlocked);

    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 1, CalibrationPatchEncoding::PqBt2020, false),
    )));
    let mut renamed: OutputSummary = state.outputs.get(oid).expect("out").info.clone();
    renamed.name = "DP-2".to_owned();
    state.reconfigure_output(oid, renamed).expect("rename");
    assert!(!state.hdr_store.calibration().has_active_patch(oid));

    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-2", 1, CalibrationPatchEncoding::PqBt2020, false),
    )));
    let mut sdr_info = state.outputs.get(oid).expect("out").info.clone();
    sdr_info.hdr_enabled = false;
    state.reconfigure_output(oid, sdr_info).expect("drop hdr");
    assert!(!state.hdr_store.calibration().has_active_patch(oid));

    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-2", 1, CalibrationPatchEncoding::SdrRgb, false),
    )));
    press_super_shift_escape(&mut state);
    assert!(!state.hdr_store.calibration().has_active_patch(oid));
}

fn press_super_shift_escape(state: &mut KylverState) {
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, 12);
    state.handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Released, 13);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 14);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 15);
}

#[test]
fn super_shift_escape_cancels_in_overview_and_forwards_when_idle() {
    let (_tmp, _display, mut state, oid) = setup_state_with_output(false);

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 1);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 2);
    state.handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, 3);
    assert!(!state.is_key_suppressed(Keycode::new(EV_ESC + 8)));
    state.handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Released, 4);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 5);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 6);

    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 3, CalibrationPatchEncoding::SdrRgb, false),
    )));
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, 12);
    assert!(state.is_key_suppressed(Keycode::new(EV_ESC + 8)));
    assert!(!state.hdr_store.calibration().has_active_patch(oid));
    state.handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Released, 13);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 14);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 15);
}

#[test]
fn calibrated_sdr_flag_capture_exclusion_and_global_hash_mixing() {
    let (tmp, _display, mut state, oid) = setup_state_with_output(false);
    install_profile(&tmp, "sdr.cube", None);
    enable_profile(&mut state, false, "sdr.cube");

    let base = probe_calibration_frame_state(&state, oid, false);
    assert!(!base.uses_hdr_scene && !base.has_calibration);

    assert!(is_ok(&send_hdr(
        &mut state,
        HdrCommand::CalibrationReload { output: None },
    )));
    let cal = probe_calibration_frame_state(&state, oid, false);
    assert!(cal.uses_hdr_scene && cal.calibrated_sdr_active);
    assert_eq!(cal.shaper_mode, Some(LutShaperMode::SdrElectrical));
    assert_ne!(cal.hdr_global_hash, base.hdr_global_hash);
    assert_ne!(
        cal.chrome_color_flags & COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020,
        0
    );
    assert_ne!(
        cal.surface_color_flags & COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020,
        0
    );
    assert!((cal.dither_scale - (1.0 / 255.0)).abs() < 1e-6);

    assert!(is_ok(&send_hdr(
        &mut state,
        patch_cmd("DP-1", 5, CalibrationPatchEncoding::SdrRgb, true),
    )));
    let patch = probe_calibration_frame_state(&state, oid, false);
    assert_ne!(patch.hdr_global_hash, cal.hdr_global_hash);
    let cap = probe_calibration_frame_state(&state, oid, true);
    assert!(!cap.uses_hdr_scene && !cap.calibrated_sdr_active && !cap.has_calibration);
}

#[test]
fn scanout_and_hw_cursor_gate_on_lut_and_patch_for_hdr_and_sdr() {
    for hdr_enabled in [false, true] {
        let (tmp, _display, mut state, oid) = setup_state_with_output(hdr_enabled);
        let profile = if hdr_enabled { "hdr.cube" } else { "sdr.cube" };
        install_profile(&tmp, profile, None);
        assert!(
            !crate::backend::drm::cursor_sync_suppresses_hw_cursor_for_test(
                &state,
                oid,
                hdr_enabled,
            )
        );

        enable_profile(&mut state, hdr_enabled, profile);
        assert!(is_ok(&send_hdr(
            &mut state,
            HdrCommand::CalibrationReload { output: None },
        )));
        assert!(
            crate::backend::drm::cursor_sync_suppresses_hw_cursor_for_test(
                &state,
                oid,
                hdr_enabled,
            )
        );
        assert!(
            crate::backend::drm::scanout_override_for_calibration_for_test(
                &state,
                oid,
                hdr_enabled,
            )
        );

        let disable = OutputHdrPatch {
            calibration_enabled: Some(false),
            ..OutputHdrPatch::default()
        };
        state
            .hdr_store
            .upsert_output_patch("DP-1", Some("SER123"), &disable, false)
            .expect("disable lut");
        assert!(is_ok(&send_hdr(
            &mut state,
            HdrCommand::CalibrationReload { output: None },
        )));
        assert!(
            !crate::backend::drm::cursor_sync_suppresses_hw_cursor_for_test(
                &state,
                oid,
                hdr_enabled,
            )
        );

        let enc = if hdr_enabled {
            CalibrationPatchEncoding::PqBt2020
        } else {
            CalibrationPatchEncoding::SdrRgb
        };
        assert!(is_ok(&send_hdr(
            &mut state,
            patch_cmd("DP-1", 9, enc, false)
        )));
        assert!(
            crate::backend::drm::scanout_override_for_calibration_for_test(
                &state,
                oid,
                hdr_enabled,
            )
        );
    }
}
