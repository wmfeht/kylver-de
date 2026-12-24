// SPDX-License-Identifier: MIT

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use kylver_core::OutputId;
use kylver_gpu::LutShaperMode;
use kylver_protocol::ipc::CalibrationPatchEncoding;
use kylver_tokens::hdr::OutputHdrPatch;
use tempfile::TempDir;

use super::{
    CalibrationProfileMetadata, HdrConfigStore, PatchSetRequest, companion_meta_path,
    load_validated_cube_file, resolve_profile_path, write_profile_meta_atomic,
};

fn valid_cube_17() -> String {
    let n = 17usize;
    let mut out = format!("TITLE \"Test 17\"\nLUT_3D_SIZE {n}\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let rf = r as f32 / (n - 1) as f32;
                let gf = g as f32 / (n - 1) as f32;
                let bf = b as f32 / (n - 1) as f32;
                out.push_str(&format!("{rf:.6} {gf:.6} {bf:.6}\n"));
            }
        }
    }
    out
}

fn setup_store_with_profiles() -> (TempDir, PathBuf, HdrConfigStore) {
    let tmp = TempDir::new().expect("tempdir");
    let profiles = tmp.path().join("profiles");
    fs::create_dir_all(&profiles).expect("mkdir profiles");
    let store = HdrConfigStore::load_from_path(tmp.path().join("hdr.toml"));
    (tmp, profiles, store)
}

fn write_cube(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).expect("write cube");
    path
}

fn sample_meta() -> CalibrationProfileMetadata {
    CalibrationProfileMetadata {
        primaries_xy: Some([
            [0.680, 0.320],
            [0.265, 0.690],
            [0.150, 0.060],
            [0.3127, 0.3290],
        ]),
        white_point_xy: Some([0.3130, 0.3295]),
        peak_nits: Some(987.4),
        min_nits: Some(0.0002),
        avg_de2000: Some(0.62),
        max_de2000: Some(1.84),
        ccss: Some("OLED_QD.ccss".to_owned()),
        argyll_version: Some("3.2.0".to_owned()),
        patch_count: Some(192),
        timestamp: Some("2026-12-22T15:00:00Z".to_owned()),
    }
}

fn patch_req(
    target: (OutputId, bool),
    session_id: u64,
    encoding: CalibrationPatchEncoding,
    now: Instant,
) -> PatchSetRequest {
    let (output_id, hdr_enabled) = target;
    PatchSetRequest {
        output_id,
        output_name: "DP-1".to_owned(),
        hdr_enabled,
        session_id,
        encoding,
        rgb: [0.5, 0.5, 0.5],
        surround_rgb: [0.0, 0.0, 0.0],
        window_area_fraction: 0.10,
        apply_calibration_lut: false,
        ttl_secs: 10,
        now,
    }
}

#[test]
fn resolve_profile_path_rejects_traversal_absolute_and_non_files() {
    let (_tmp, profiles, _store) = setup_store_with_profiles();
    let _ = write_cube(&profiles, "ok.cube", &valid_cube_17());
    fs::create_dir_all(profiles.join("dir.cube")).expect("mkdir dir.cube");

    for bad in [
        "",
        "   ",
        "../hdr.toml",
        "sub/../../etc/passwd",
        "profiles/../secret.cube",
        "/etc/passwd",
        "ok.cube\0bad",
        "dir.cube",
        ".",
    ] {
        assert!(
            resolve_profile_path(&profiles, bad).is_err(),
            "expected rejection for `{bad}`"
        );
    }

    let ok_bare = resolve_profile_path(&profiles, "ok.cube").expect("bare profile");
    let ok_prefixed =
        resolve_profile_path(&profiles, "profiles/ok.cube").expect("prefixed profile");
    assert_eq!(ok_bare, ok_prefixed);
}

#[cfg(unix)]
#[test]
fn symlink_escaping_profiles_dir_is_rejected_for_cube_and_meta() {
    use std::os::unix::fs::symlink;

    let (tmp, profiles, _store) = setup_store_with_profiles();
    let outside_cube = tmp.path().join("outside.cube");
    fs::write(&outside_cube, valid_cube_17()).expect("write outside cube");
    symlink(&outside_cube, profiles.join("escape.cube")).expect("symlink cube");
    assert!(resolve_profile_path(&profiles, "escape.cube").is_err());

    let _ = write_cube(&profiles, "panel.cube", &valid_cube_17());
    let outside_meta = tmp.path().join("outside.meta.json");
    let meta_json = serde_json::to_vec(&sample_meta()).expect("serialize meta");
    fs::write(&outside_meta, meta_json).expect("write outside meta");
    symlink(&outside_meta, profiles.join("panel.meta.json")).expect("symlink meta");

    let loaded = load_validated_cube_file(&profiles, "panel.cube").expect("cube itself is valid");
    assert!(
        loaded.meta.is_none(),
        "escaping meta.json symlink must be ignored"
    );
}

#[test]
fn bad_cube_reload_fails_closed_and_preserves_active_lut() {
    let (_tmp, profiles, mut store) = setup_store_with_profiles();
    let _ = write_cube(&profiles, "panel-hdr.cube", &valid_cube_17());
    let meta = sample_meta();
    let meta_path = write_profile_meta_atomic(&profiles, "panel-hdr.cube", &meta)
        .expect("write meta atomically");
    assert_eq!(
        meta_path,
        companion_meta_path(&profiles.join("panel-hdr.cube"))
    );

    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_profile: Some("profiles/panel-hdr.cube".to_owned()),
                calibration_tetrahedral: Some(true),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("upsert calibration patch");

    let oid = OutputId(1);
    let first = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), true);
    assert!(first.error.is_none());
    assert!(first.active);
    let first_gen = first.generation.expect("lut generation");
    let expected_primaries = meta.measured_primaries();
    assert_eq!(first.measured_primaries, expected_primaries);
    assert_eq!(
        store
            .calibration()
            .active_lut(oid, true)
            .map(|l| l.shaper_mode),
        Some(LutShaperMode::Pq)
    );
    assert_eq!(
        store
            .calibration()
            .active_lut(oid, true)
            .map(|l| l.output_is_encoded),
        Some(true)
    );

    // Overwrite with invalid `.cube` containing NaN and reload; previous valid LUT must remain.
    let _ = write_cube(&profiles, "panel-hdr.cube", "LUT_3D_SIZE 17\nNaN 0.0 0.0\n");
    let failed = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), true);
    assert!(failed.error.is_some());
    assert!(failed.active);
    assert_eq!(failed.generation, Some(first_gen));
    assert_eq!(failed.measured_primaries, expected_primaries);
    assert!(store.calibration().last_error(oid, true).is_some());

    // Disabling calibration unloads the LUT and clears the error.
    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                calibration_enabled: Some(false),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("disable calibration");
    let disabled = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), true);
    assert!(disabled.error.is_none());
    assert!(!disabled.active);
    assert!(disabled.measured_primaries.is_none());
    assert!(store.calibration().active_lut(oid, true).is_none());
    assert!(store.calibration().last_error(oid, true).is_none());
}

#[test]
fn reload_errors_are_isolated_by_hdr_polarity() {
    let (_tmp, profiles, mut store) = setup_store_with_profiles();
    let _ = write_cube(&profiles, "bad-hdr.cube", "LUT_3D_SIZE 17\nNaN 0.0 0.0\n");
    let _ = write_cube(&profiles, "ok-sdr.cube", &valid_cube_17());
    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_profile: Some("bad-hdr.cube".to_owned()),
                calibration_sdr_profile: Some("ok-sdr.cube".to_owned()),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("upsert polarity profiles");

    let oid = OutputId(3);
    let hdr_res = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), true);
    assert!(hdr_res.error.is_some());
    assert!(store.calibration().last_error(oid, true).is_some());
    assert!(store.calibration().last_error(oid, false).is_none());

    let now = Instant::now();
    let sdr_status = store
        .calibration()
        .status_for(super::CalibrationStatusQuery {
            output_id: oid,
            output_name: "DP-1",
            hdr_enabled: false,
            calibration_enabled: true,
            now,
        });
    assert!(sdr_status.last_error.is_none());

    let sdr_res = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), false);
    assert!(sdr_res.error.is_none());
    assert!(store.calibration().last_error(oid, true).is_some());
    assert!(store.calibration().last_error(oid, false).is_none());
}

#[test]
fn oversized_cube_file_is_rejected() {
    let (_tmp, profiles, _store) = setup_store_with_profiles();
    let oversized = vec![b'#'; kylver_core::hdr::MAX_CUBE_FILE_BYTES + 1];
    fs::write(profiles.join("huge.cube"), oversized).expect("write oversized cube");
    let err = load_validated_cube_file(&profiles, "huge.cube").err();
    assert!(
        err.as_deref()
            .is_some_and(|msg| msg.contains("exceeds limit")),
        "expected oversized error, got {err:?}"
    );
}

#[test]
fn patch_lease_validates_polarity_bounds_and_lut_match() {
    let (_tmp, profiles, mut store) = setup_store_with_profiles();
    let _ = write_cube(&profiles, "panel-hdr.cube", &valid_cube_17());
    let oid = OutputId(7);
    let t0 = Instant::now();

    for (hdr, enc, expected_name) in [
        (true, CalibrationPatchEncoding::SdrRgb, "sdr-rgb"),
        (false, CalibrationPatchEncoding::PqBt2020, "pq-bt2020"),
        (
            false,
            CalibrationPatchEncoding::LinearBt2020Nits,
            "linear-bt2020-nits",
        ),
    ] {
        let err = store
            .calibration_mut()
            .set_patch(patch_req((oid, hdr), 1, enc, t0))
            .expect_err("expected polarity mismatch");
        assert!(err.contains(expected_name), "unexpected error: {err}");
    }

    for bad_val in [1.2, f32::NAN, f32::INFINITY, -0.01] {
        let mut bad_rgb = patch_req((oid, false), 1, CalibrationPatchEncoding::SdrRgb, t0);
        bad_rgb.rgb = [bad_val, 0.0, 0.0];
        assert!(store.calibration_mut().set_patch(bad_rgb).is_err());

        let mut bad_surround = patch_req((oid, false), 1, CalibrationPatchEncoding::SdrRgb, t0);
        bad_surround.surround_rgb = [0.0, bad_val, 0.0];
        assert!(store.calibration_mut().set_patch(bad_surround).is_err());
    }

    let mut bad_nits = patch_req(
        (oid, true),
        1,
        CalibrationPatchEncoding::LinearBt2020Nits,
        t0,
    );
    bad_nits.rgb = [10_500.0, 0.0, 0.0];
    assert!(store.calibration_mut().set_patch(bad_nits).is_err());

    for bad_frac in [f32::NAN, f32::INFINITY] {
        let mut req = patch_req((oid, false), 1, CalibrationPatchEncoding::SdrRgb, t0);
        req.window_area_fraction = bad_frac;
        assert!(store.calibration_mut().set_patch(req).is_err());
    }

    let mut need_lut = patch_req((oid, false), 1, CalibrationPatchEncoding::SdrRgb, t0);
    need_lut.apply_calibration_lut = true;
    assert!(store.calibration_mut().set_patch(need_lut).is_err());

    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                calibration_enabled: Some(true),
                calibration_profile: Some("panel-hdr.cube".to_owned()),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("enable hdr lut");
    let _ = store.reload_output_calibration_lut(oid, ("DP-1", Some("SER1")), true);
    store
        .calibration_mut()
        .set_lut_shaper_mode_for_test(oid, true, LutShaperMode::Linear);
    let mut mismatch = patch_req((oid, true), 1, CalibrationPatchEncoding::PqBt2020, t0);
    mismatch.apply_calibration_lut = true;
    let err = store
        .calibration_mut()
        .set_patch(mismatch)
        .expect_err("expected shaper mismatch");
    assert!(err.contains("does not match"), "unexpected error: {err}");
}

#[test]
fn patch_lease_enforces_exclusivity_renewal_and_ttl_expiry() {
    let (_tmp, _profiles, mut store) = setup_store_with_profiles();
    let oid = OutputId(7);
    let t0 = Instant::now();

    let mut req = patch_req((oid, false), 42, CalibrationPatchEncoding::SdrRgb, t0);
    req.window_area_fraction = 0.001;
    req.ttl_secs = 999;
    let lease = store.calibration_mut().set_patch(req).expect("set patch");
    assert!((lease.window_area_fraction - 0.02).abs() < f32::EPSILON);
    assert_eq!(lease.remaining_ms(t0), 60_000);

    let conflict = patch_req((oid, false), 99, CalibrationPatchEncoding::SdrRgb, t0);
    assert!(store.calibration_mut().set_patch(conflict).is_err());
    assert!(store.calibration_mut().clear_patch(oid, 99, t0).is_err());

    let mut renew = patch_req((oid, false), 42, CalibrationPatchEncoding::SdrRgb, t0);
    renew.ttl_secs = 2;
    let renewed = store
        .calibration_mut()
        .set_patch(renew)
        .expect("renew patch");
    assert!(renewed.revision > lease.revision);

    assert!(
        store
            .prune_expired_calibration_patches(t0 + Duration::from_secs(1))
            .is_empty()
    );
    let expired = store.prune_expired_calibration_patches(t0 + Duration::from_secs(3));
    assert_eq!(expired, vec![oid]);
    assert!(!store.calibration().has_active_patch(oid));
}
