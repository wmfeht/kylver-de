// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kylver_protocol::ipc::{ControlResponse, HdrCommand};
use kylver_tokens::hdr::{
    CalibrationPresetKind, CalibrationTargetMode, default_calibration_preset,
};

use super::*;

#[derive(Default)]
struct MockState {
    requests: Vec<ControlRequest>,
    cleared: bool,
    probe_args: Vec<Vec<String>>,
    session_args: Vec<Vec<String>>,
    tool_calls: Vec<(String, Vec<String>)>,
}

struct MockIpc {
    state: Arc<Mutex<MockState>>,
    hdr_enabled: bool,
}

impl MockIpc {
    fn new(state: Arc<Mutex<MockState>>, hdr_enabled: bool) -> Self {
        Self { state, hdr_enabled }
    }
}

impl PatchIpc for MockIpc {
    fn send(&mut self, request: &ControlRequest) -> Result<ControlResponse, String> {
        let mut guard = self.state.lock().expect("mock lock");
        guard.requests.push(request.clone());
        match request {
            ControlRequest::Hdr {
                command: HdrCommand::CalibrationStatus { output },
            } => Ok(ControlResponse::ok_data(
                "status",
                serde_json::json!({
                    "output": output.as_deref().unwrap_or("DP-1"),
                    "hdr_enabled": self.hdr_enabled,
                    "calibration_enabled": true,
                }),
            )),
            ControlRequest::Hdr {
                command: HdrCommand::CalibrationPatchClear { .. },
            } => {
                guard.cleared = true;
                Ok(ControlResponse::ok("patch cleared"))
            }
            _ => Ok(ControlResponse::ok("ok")),
        }
    }
}

struct MockSession {
    readings: VecDeque<Result<SpotReading, String>>,
    panic_on_read: bool,
}

impl SpotReadSession for MockSession {
    fn read_next(&mut self, _timeout: Duration) -> Result<SpotReading, String> {
        if self.panic_on_read {
            panic!("simulated sensor panic");
        }
        self.readings
            .pop_front()
            .unwrap_or_else(|| Err("unexpected extra reading".to_owned()))
    }
}

struct MockRunner {
    state: Arc<Mutex<MockState>>,
    probe_result: Result<SpotReading, String>,
    session_readings: VecDeque<Result<SpotReading, String>>,
    panic_on_read: bool,
}

impl ProcessRunner for MockRunner {
    fn start_spotread(&mut self, args: &[String]) -> Result<Box<dyn SpotReadSession>, String> {
        self.state
            .lock()
            .expect("mock lock")
            .session_args
            .push(args.to_vec());
        Ok(Box::new(MockSession {
            readings: std::mem::take(&mut self.session_readings),
            panic_on_read: self.panic_on_read,
        }))
    }

    fn probe_spotread(&mut self, args: &[String]) -> Result<SpotReading, String> {
        self.state
            .lock()
            .expect("mock lock")
            .probe_args
            .push(args.to_vec());
        self.probe_result.clone()
    }

    fn run_tool(&mut self, program: &str, args: &[String]) -> Result<ToolOutput, String> {
        self.state
            .lock()
            .expect("mock lock")
            .tool_calls
            .push((program.to_owned(), args.to_vec()));
        Ok(ToolOutput {
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    fn sleep(&mut self, _duration: Duration) {}
}

fn synthetic_reading(y: f32) -> SpotReading {
    SpotReading {
        xyz: [y * 0.95047, y, y * 1.08883],
        yxy: Some([y, 0.3127, 0.3290]),
    }
}

fn sample_job(
    out_base: PathBuf,
    source_profile: Option<PathBuf>,
    skip_tools: bool,
) -> CalibrateJob {
    CalibrateJob {
        run: CalibrationRunConfig {
            output: "DP-1".to_owned(),
            mode: CalibrationTargetMode::Hdr10Pq,
            preset_slug: None,
            session_id: 42,
            area_fraction: 0.1,
            ttl_secs: 10,
            settle_ms: 0,
            reading_timeout_secs: 15,
            probe_first: false,
            spotread: SpotSessionConfig {
                display_type: None,
                ccss_path: None,
                skip_initial_calibration: false,
            },
        },
        out_base,
        colprof_mode: ColprofMode::XyzClutFallbackMatrix,
        source_profile,
        lut_size: 33,
        bt1886_black_point: false,
        skip_tools,
    }
}

#[test]
fn spotread_args_and_dotted_stems_match_spec() {
    let cfg = SpotSessionConfig {
        display_type: Some("l".to_owned()),
        ccss_path: Some(PathBuf::from("/usr/share/color/oled.ccss")),
        skip_initial_calibration: false,
    };
    let persistent = build_spotread_persistent_args(&cfg).expect("persistent args");
    let probe = build_spotread_probe_args(&cfg).expect("probe args");
    assert_eq!(
        (persistent, probe),
        (
            vec!["-e", "-x", "-y", "l", "-X", "/usr/share/color/oled.ccss"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            vec![
                "-e",
                "-O",
                "-x",
                "-y",
                "l",
                "-X",
                "/usr/share/color/oled.ccss"
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        )
    );
    let stem = Path::new("/tmp/monitor.v2");
    assert_eq!(
        (
            append_icm_extension(stem),
            append_ti3_extension(stem),
            append_devlink_extension(stem),
        ),
        (
            PathBuf::from("/tmp/monitor.v2.icm"),
            PathBuf::from("/tmp/monitor.v2.ti3"),
            PathBuf::from("/tmp/monitor.v2-devlink.icm"),
        )
    );
}

#[test]
fn colprof_and_collink_builders_match_spec() {
    let colprof = build_colprof_args(ColprofMode::XyzClutFallbackMatrix, Path::new("/tmp/m.v2"))
        .expect("colprof args");
    assert_eq!(
        colprof,
        vec!["-v", "-qh", "-aX", "-O", "/tmp/m.v2.icm", "/tmp/m.v2"]
    );
    assert!(
        ["-am", "-bn", "-qu"]
            .iter()
            .all(|flag| !colprof.contains(&(*flag).to_owned()))
    );

    let hdr_collink = build_collink_args(&CollinkSpec {
        mode: CollinkMode::Hdr10Pq,
        lut_size: 33,
        source_profile: Path::new("/tmp/src.icm"),
        display_profile: Path::new("/tmp/m.v2.icm"),
        devlink_output: Path::new("/tmp/m.v2-devlink.icm"),
    })
    .expect("hdr collink");
    let g_idx = hdr_collink.iter().position(|a| a == "-G").expect("-G");
    assert!(hdr_collink[g_idx + 1] == "-ia" && !hdr_collink.contains(&"-ir".to_owned()));
    assert!(!hdr_collink.contains(&"-B".to_owned()));

    let sdr_collink = build_collink_args(&CollinkSpec {
        mode: CollinkMode::Sdr {
            bt1886_black_point: true,
        },
        lut_size: 65,
        source_profile: Path::new("/tmp/srgb.icm"),
        display_profile: Path::new("/tmp/m.v2.icm"),
        devlink_output: Path::new("/tmp/m.v2-devlink.icm"),
    })
    .expect("sdr collink");
    assert!(sdr_collink.contains(&"-ir".to_owned()) && sdr_collink.contains(&"-B".to_owned()));
    assert!(build_colprof_args(ColprofMode::XyzClutFallbackMatrix, Path::new("-bad")).is_err());
}

#[test]
fn spotread_parser_accepts_valid_and_rejects_malformed_output() {
    let inline = parse_spotread_output(
        "Result is XYZ: 95.047 100.000 108.883, Yxy: 100.000 0.3127 0.3290\n",
    )
    .expect("inline XYZ+Yxy");
    let multiline =
        parse_spotread_output("Result is XYZ: 10.0 20.0 30.0\nYxy: 20.0 0.1667 0.3333\n")
            .expect("multiline XYZ+Yxy");
    let xyz_only = parse_spotread_output("Result is XYZ: 1.0 2.0 3.0\n").expect("XYZ only");
    assert_eq!(
        (inline.yxy, multiline.yxy, xyz_only.yxy),
        (
            Some([100.0, 0.3127, 0.3290]),
            Some([20.0, 0.1667, 0.3333]),
            None,
        )
    );
    let bad_inputs = [
        "no result here\n",
        "Result is XYZ: 1.0 2.0\n",
        "Result is XYZ: 1.0 2.0 3.0 4.0\n",
        "Result is XYZ: NaN 2.0 3.0\n",
        "Result is XYZ: 1.0 inf 3.0\n",
        "Result is XYZ: 1.0 nope 3.0\n",
    ];
    assert!(bad_inputs.iter().all(|s| parse_spotread_output(s).is_err()));
}

#[test]
fn spotread_parser_rejects_malformed_yxy_and_trailing_garbage() {
    let bad_inputs = [
        "Result is XYZ: 1.0 2.0 3.0, garbage\n",
        "Result is XYZ: 1.0 2.0 3.0, \n",
        "Result is XYZ: 1.0 2.0 3.0, Yxy: 2.0 0.3\n",
        "Result is XYZ: 1.0 2.0 3.0, Yxy: inf 0.3 0.3\n",
        "Result is XYZ: 1.0 2.0 3.0\nYxy: NaN 0.3 0.3\n",
    ];
    assert!(bad_inputs.iter().all(|s| parse_spotread_output(s).is_err()));
}

#[test]
fn classify_stderr_maps_known_instrument_errors() {
    assert!(
        classify_stderr("Error - Couldn't find instrument")
            .expect("no instrument")
            .contains("no colorimeter instrument found")
    );
    assert!(
        classify_stderr("libusb_open failed: EACCES")
            .expect("permission denied")
            .contains("USB permission denied")
    );
    assert!(
        classify_stderr("Dark calibration failed - check shutter")
            .expect("sensor calibration")
            .contains("sensor calibration failed")
    );
    assert_eq!(classify_stderr("some unrelated error"), None);
    assert_eq!(classify_stderr("   \n\t "), None);
}

#[test]
fn probe_args_omit_skip_initial_calibration_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut job = sample_job(dir.path().join("panel"), None, true);
    job.run.probe_first = true;
    job.run.spotread.skip_initial_calibration = true;
    let probe = build_spotread_probe_args(&job.run.spotread).expect("probe args");
    let session = build_spotread_persistent_args(&job.run.spotread).expect("session args");
    assert!(probe.contains(&"-O".to_owned()) && !probe.contains(&"-N".to_owned()));
    assert!(!session.contains(&"-O".to_owned()) && session.contains(&"-N".to_owned()));

    let preset = default_calibration_preset(
        CalibrationTargetMode::Hdr10Pq,
        CalibrationPresetKind::Profiling,
    );
    let readings = (0..preset.patches.len())
        .map(|_| Ok(synthetic_reading(100.0)))
        .collect();
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), true);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: readings,
        panic_on_read: false,
    };
    run_calibrate(&job, &mut ipc, &mut runner).expect("calibrate ok");
    let rec = state.lock().expect("mock lock");
    assert!(!rec.probe_args[0].contains(&"-N".to_owned()));
    assert!(rec.session_args[0].contains(&"-N".to_owned()));
}

#[test]
fn resolve_preset_rejects_mismatched_kind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), true);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: VecDeque::new(),
        panic_on_read: false,
    };

    let mut verify_job = sample_job(dir.path().join("x"), None, true);
    verify_job.run.preset_slug = Some("hdr10-verify-standard".to_owned());
    let cal_err = run_calibrate(&verify_job, &mut ipc, &mut runner)
        .expect_err("verify preset rejected by calibrate");
    assert!(cal_err.contains("mismatches requested kind"));

    let mut prof_run = sample_job(dir.path().join("y"), None, true).run;
    prof_run.preset_slug = Some("hdr10-profile-standard".to_owned());
    let ver_err = run_verify(&prof_run, &mut ipc, &mut runner)
        .expect_err("profiling preset rejected by verify");
    assert!(ver_err.contains("mismatches requested kind"));
}

#[test]
fn write_ti3_file_replaces_atomically_and_cleans_temp_on_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("panel.ti3");
    write_ti3_file(&path, "first").expect("initial write");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "first");
    write_ti3_file(&path, "second").expect("atomic replace");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "second");
    let nested = path.parent().expect("parent");
    assert!(
        std::fs::read_dir(nested)
            .expect("read_dir")
            .filter_map(Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp"))
    );

    let dir_target = dir.path().join("existing_dir");
    std::fs::create_dir(&dir_target).expect("create dir");
    assert!(write_ti3_file(&dir_target, "data").is_err());
    assert!(
        std::fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp"))
    );
}

#[test]
fn mocked_calibrate_runs_probe_sweep_ti3_and_argyll() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_base = dir.path().join("panel.v2");
    let src_icc = dir.path().join("Rec2020_ST2084_PQ.icm");
    let preset = default_calibration_preset(
        CalibrationTargetMode::Hdr10Pq,
        CalibrationPresetKind::Profiling,
    );
    let readings = (0..preset.patches.len())
        .map(|i| Ok(synthetic_reading(if i == 0 { 0.01 } else { 200.0 })))
        .collect();
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), true);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: readings,
        panic_on_read: false,
    };
    let mut job = sample_job(out_base.clone(), Some(src_icc), false);
    job.run.probe_first = true;
    let report = run_calibrate(&job, &mut ipc, &mut runner).expect("calibrate ok");
    let ti3 = std::fs::read_to_string(&report.ti3_path).expect("read ti3");
    let expected_icm = format!("{}.icm", out_base.display());
    assert!(ti3.contains("CTI3") && ti3.contains("NUMBER_OF_FIELDS 7"));

    let rec = state.lock().expect("mock lock");
    assert!(rec.cleared && rec.probe_args[0].contains(&"-O".to_owned()));
    assert!(!rec.session_args[0].contains(&"-O".to_owned()));
    assert_eq!(rec.tool_calls[0].0, "colprof");
    assert!(rec.tool_calls[1].1.contains(&expected_icm));
    assert_eq!(report.cube_profile, Some(append_cube_extension(&out_base)));
}

#[test]
fn mocked_calibrate_synthesizes_peak_matched_source_icc_when_omitted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_base = dir.path().join("auto-panel");
    let preset = default_calibration_preset(
        CalibrationTargetMode::Hdr10Pq,
        CalibrationPresetKind::Profiling,
    );
    let readings = (0..preset.patches.len())
        .map(|i| Ok(synthetic_reading(if i == 0 { 0.01 } else { 560.0 })))
        .collect();
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), true);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: readings,
        panic_on_read: false,
    };
    let job = sample_job(out_base.clone(), None, false);
    let report = run_calibrate(&job, &mut ipc, &mut runner).expect("calibrate auto icc");
    let expected_src = append_source_icc_extension(&out_base);
    assert!(expected_src.is_file());
    let icc_bytes = std::fs::read(&expected_src).expect("read auto icc");
    assert_eq!(&icc_bytes[36..40], b"acsp");
    let rec = state.lock().expect("mock lock");
    assert_eq!(rec.tool_calls.len(), 2);
    assert_eq!(rec.tool_calls[1].0, "collink");
    assert!(
        rec.tool_calls[1]
            .1
            .contains(&expected_src.display().to_string())
    );
    assert_eq!(report.cube_profile, Some(append_cube_extension(&out_base)));
}

#[test]
fn sweep_interleaves_dark_and_bright_and_uses_white_patch_lumi() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_base = dir.path().join("abl-panel");
    let preset = default_calibration_preset(
        CalibrationTargetMode::Hdr10Pq,
        CalibrationPresetKind::Profiling,
    );
    // Interleaved order visits dark[0] first, then white (1,1,1) second; give white 570 nits
    // and all subsequent patches 620 nits to confirm white patch controls source ICC lumi.
    let readings = (0..preset.patches.len())
        .map(|step| {
            let y = match step {
                0 => 0.001,
                1 => 570.0,
                _ => 620.0,
            };
            Ok(synthetic_reading(y))
        })
        .collect();
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), true);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: readings,
        panic_on_read: false,
    };
    let job = sample_job(out_base.clone(), None, false);
    let report = run_calibrate(&job, &mut ipc, &mut runner).expect("calibrate abl ok");
    assert!((report.peak_nits - 570.0).abs() < 1e-2);
    assert_eq!(report.samples.len(), preset.patches.len());
    assert_eq!(report.samples[0].id, preset.patches[0].id);

    let patch_rgbs: Vec<[f32; 3]> = state
        .lock()
        .expect("mock lock")
        .requests
        .iter()
        .filter_map(|req| match req {
            ControlRequest::Hdr {
                command: HdrCommand::CalibrationPatchSet { rgb, .. },
            } => Some(*rgb),
            _ => None,
        })
        .collect();
    // Pre-spawn black patch + step 0 black patch + step 1 white (1,1,1) patch.
    assert_eq!(patch_rgbs[0], [0.0, 0.0, 0.0]);
    assert_eq!(patch_rgbs[1], [0.0, 0.0, 0.0]);
    assert!(patch_rgbs[2].iter().all(|&c| (c - 1.0).abs() <= 1e-4));
}

#[test]
fn mocked_verify_applies_lut_and_clears_patch() {
    let preset = default_calibration_preset(
        CalibrationTargetMode::Hdr10Pq,
        CalibrationPresetKind::Verification,
    );
    let readings = (0..preset.patches.len())
        .map(|_| Ok(synthetic_reading(250.0)))
        .collect();
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), true);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: readings,
        panic_on_read: false,
    };
    let run = sample_job(PathBuf::from("/tmp/unused"), None, true).run;
    let report = run_verify(&run, &mut ipc, &mut runner).expect("verify ok");
    let rec = state.lock().expect("mock lock");
    let applied_lut = rec.requests.iter().any(|r| {
        matches!(
            r,
            ControlRequest::Hdr {
                command: HdrCommand::CalibrationPatchSet {
                    apply_calibration_lut: true,
                    ..
                }
            }
        )
    });
    assert!(rec.cleared && applied_lut && report.patch_count == preset.patches.len());
    assert!(
        format_verify_report(&report, true)
            .expect("verify json")
            .contains("eotf_max_error_pct")
    );
}

#[test]
fn polarity_mismatch_stops_before_spawning_spotread() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = sample_job(dir.path().join("x"), None, true);
    let state = Arc::new(Mutex::new(MockState::default()));
    let mut ipc = MockIpc::new(Arc::clone(&state), false);
    let mut runner = MockRunner {
        state: Arc::clone(&state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: VecDeque::new(),
        panic_on_read: false,
    };
    assert!(run_calibrate(&job, &mut ipc, &mut runner).is_err());
    assert!(state.lock().expect("mock lock").session_args.is_empty());
}

#[test]
fn drop_guard_clears_patch_on_error_and_unwind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = sample_job(dir.path().join("x"), None, true);

    let err_state = Arc::new(Mutex::new(MockState::default()));
    let mut err_ipc = MockIpc::new(Arc::clone(&err_state), true);
    let mut err_runner = MockRunner {
        state: Arc::clone(&err_state),
        probe_result: Ok(synthetic_reading(100.0)),
        session_readings: VecDeque::from([Err("malformed spotread XYZ".to_owned())]),
        panic_on_read: false,
    };
    let err = run_calibrate(&job, &mut err_ipc, &mut err_runner).expect_err("should fail");
    assert!(err.contains("malformed spotread") && err_state.lock().expect("mock lock").cleared);

    let panic_state = Arc::new(Mutex::new(MockState::default()));
    let panic_ref = Arc::clone(&panic_state);
    let result = std::panic::catch_unwind(move || {
        let mut pipc = MockIpc::new(Arc::clone(&panic_ref), true);
        let mut prunner = MockRunner {
            state: panic_ref,
            probe_result: Ok(synthetic_reading(100.0)),
            session_readings: VecDeque::new(),
            panic_on_read: true,
        };
        let _ = run_calibrate(&job, &mut pipc, &mut prunner);
    });
    assert!(result.is_err() && panic_state.lock().expect("mock lock").cleared);
}
