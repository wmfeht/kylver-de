// SPDX-License-Identifier: MIT

use std::{fs, time::Instant};

use kylver_core::{OutputId, hdr::synthesize_edid_icc_v4};
use kylver_gpu::LutShaperMode;
use kylver_tokens::hdr::OutputHdrPatch;

use super::{CalibrationStatusQuery, HdrConfigStore, is_icc_extension};

fn setup_store() -> (tempfile::TempDir, std::path::PathBuf, HdrConfigStore) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_dir = tmp.path().join("kylver");
    let profiles = config_dir.join("profiles");
    fs::create_dir_all(&profiles).expect("create profiles");
    let store = HdrConfigStore::load_from_path(config_dir.join("hdr.toml"));
    (tmp, profiles, store)
}

#[test]
fn loads_icc_and_icm_profiles_for_sdr_and_hdr_with_primaries_and_caching() {
    let (_tmp, profiles, mut store) = setup_store();
    let p3 = [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06], [0.3127, 0.329]];
    let sdr_bytes = synthesize_edid_icc_v4("Studio P3 SDR", Some(p3), false).expect("synth SDR");
    let hdr_bytes = synthesize_edid_icc_v4("Studio HDR", Some(p3), true).expect("synth HDR");
    fs::write(profiles.join("panel-sdr.icc"), &sdr_bytes).expect("write sdr icc");
    fs::write(profiles.join("panel-hdr.icm"), &hdr_bytes).expect("write hdr icm");
    assert!(is_icc_extension(&profiles.join("panel-sdr.icc")));
    assert!(is_icc_extension(&profiles.join("panel-hdr.icm")));

    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_sdr_profile: Some("profiles/panel-sdr.icc".to_owned()),
                calibration_profile: Some("profiles/panel-hdr.icm".to_owned()),
                calibration_tetrahedral: Some(true),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("upsert");

    let oid = OutputId(10);
    let sdr_res = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), false);
    assert!(sdr_res.error.is_none());
    assert!(sdr_res.active);
    let prim = sdr_res.measured_primaries.expect("extracted primaries");
    assert!((prim[0][0] - 0.68).abs() < 5e-3);

    let sdr_state = store.calibration().active_lut(oid, false).expect("sdr lut");
    assert_eq!(sdr_state.shaper_mode, LutShaperMode::Linear);
    assert_eq!(sdr_state.profile_format, "icc");
    assert_eq!(
        sdr_state.profile_description.as_deref(),
        Some("Studio P3 SDR")
    );
    assert!(sdr_state.output_is_encoded);

    // Reloading again hits the compiled output LUT cache and keeps pointer identity.
    let sdr_lut_ptr = std::sync::Arc::as_ptr(&sdr_state.lut);
    let sdr_res2 = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), false);
    assert!(sdr_res2.error.is_none());
    let sdr_state2 = store
        .calibration()
        .active_lut(oid, false)
        .expect("sdr lut 2");
    assert_eq!(std::sync::Arc::as_ptr(&sdr_state2.lut), sdr_lut_ptr);

    let status = store.calibration().status_for(CalibrationStatusQuery {
        output_id: oid,
        output_name: "DP-1",
        hdr_enabled: false,
        calibration_enabled: true,
        now: Instant::now(),
    });
    let lut_status = status.active_lut.expect("lut status");
    assert_eq!(lut_status.description.as_deref(), Some("Studio P3 SDR"));
    assert_eq!(lut_status.format, Some("icc"));
}

#[test]
fn corrupt_or_missing_icc_falls_back_to_uncalibrated_and_records_error() {
    let (_tmp, profiles, mut store) = setup_store();
    let valid = synthesize_edid_icc_v4("Good SDR", None, false).expect("synth");
    fs::write(profiles.join("panel.icc"), &valid).expect("write good");
    store
        .upsert_output_patch(
            "DP-2",
            Some("SER2"),
            &OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_sdr_profile: Some("profiles/panel.icc".to_owned()),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("upsert");

    let oid = OutputId(11);
    let ok = store.reload_output_calibration_lut(oid, ("DP-2", Some("SER2")), false);
    assert!(ok.active && ok.error.is_none());

    // Overwrite with corrupt ICC -> must fall back to uncalibrated (active = false).
    fs::write(profiles.join("panel.icc"), [0xde, 0xad, 0xbe, 0xef]).expect("write corrupt");
    let bad = store.reload_output_calibration_lut(oid, ("DP-2", Some("SER2")), false);
    assert!(!bad.active);
    assert!(bad.error.is_some());
    assert!(bad.measured_primaries.is_none());
    assert!(store.calibration().active_lut(oid, false).is_none());
    assert!(store.calibration().last_error(oid, false).is_some());

    // Remove the file -> still falls back cleanly and surfaces error.
    fs::remove_file(profiles.join("panel.icc")).expect("remove");
    let missing = store.reload_output_calibration_lut(oid, ("DP-2", Some("SER2")), false);
    assert!(!missing.active);
    assert!(missing.error.is_some());
}
