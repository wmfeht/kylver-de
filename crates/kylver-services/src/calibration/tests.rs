// SPDX-License-Identifier: MIT

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use kylver_core::hdr::{
    ciede2000_xyz_d65, d65_reference_white_xyz, delta_e_itp, linear_to_pq, pq_to_linear,
};
use tempfile::tempdir;

use super::*;

#[tokio::test]
async fn in_memory_transport_covers_discovery_pipeline_and_cancellation() {
    let tools = ArgyllToolStatus {
        spotread: Some(PathBuf::from("/usr/bin/spotread")),
        colprof: Some(PathBuf::from("/usr/bin/colprof")),
        collink: Some(PathBuf::from("/usr/bin/collink")),
    };
    let ccss = vec![CcssEntry {
        name: "OLED_QD.ccss".to_owned(),
        path: PathBuf::from("/usr/share/color/argyll/ref/OLED_QD.ccss"),
        source_dir: PathBuf::from("/usr/share/color/argyll/ref"),
        technology: Some("OLED".to_owned()),
    }];
    let transport = InMemoryCalibrationTransport::new()
        .with_tools(tools.clone())
        .with_sensor(SensorProbeResult {
            connected: true,
            instrument_name: Some("Calibrite Display Plus HL".to_owned()),
            detail: "ok".to_owned(),
        })
        .with_ccss(ccss.clone())
        .with_readings([sample_reading([95.0, 100.0, 108.9])]);
    assert_eq!(
        (
            tools.all_present(),
            tools.missing().is_empty(),
            transport.probe_tools().await.expect("tools"),
            transport.probe_sensor().await.expect("sensor").connected,
            transport.list_ccss().await.expect("ccss"),
        ),
        (true, true, tools, true, ccss)
    );
    verify_in_memory_pipeline(&transport).await;
    verify_in_memory_cancel_and_errors().await;
}

#[tokio::test]
async fn argyll_transport_covers_sessions_cancel_timeout_and_cube_validation() {
    let tmp = tempdir().expect("tempdir");
    verify_persistent_spot_session(tmp.path()).await;
    verify_cancel_and_timeout(tmp.path()).await;
    verify_stuck_exit_is_bounded(tmp.path()).await;
    verify_colprof_and_collink(tmp.path()).await;
}

#[test]
fn calibration_discovery_parsers_args_ti3_icc_and_verification() {
    let tmp = tempdir().expect("tempdir");
    verify_tool_and_ccss_discovery(tmp.path());
    verify_spotread_parsing();
    verify_spotread_error_classification();
    verify_spotread_and_colprof_args();
    verify_collink_args();
    verify_ti3_output(tmp.path());
    verify_synthetic_icc_headers();
    verify_synthetic_icc_pq_scaling();
    verify_verification_summary_hdr();
    verify_verification_summary_sdr_and_errors();
}

async fn verify_in_memory_pipeline(transport: &InMemoryCalibrationTransport) {
    let cancel = CalibrationCancelToken::new();
    let spot = transport
        .measure_spot(SpotMeasureRequest::default(), cancel.clone())
        .await
        .expect("spot");
    let icm = transport
        .run_colprof(
            ColprofRequest {
                out_base: PathBuf::from("/tmp/LG-OLED-27.5-hdr"),
                mode: ColprofMode::XyzClutFallbackMatrix,
            },
            cancel.clone(),
        )
        .await
        .expect("colprof");
    let link = transport
        .run_collink(
            CollinkRequest {
                mode: CollinkMode::Hdr10Pq,
                lut_size: LutSize::Size33,
                source_profile: PathBuf::from("/tmp/src.icm"),
                display_profile: icm.clone(),
                devlink_output: PathBuf::from("/tmp/link.icm"),
            },
            cancel,
        )
        .await
        .expect("collink");
    assert_eq!(
        (spot.xyz, icm, link.lut_size, link.cube_path),
        (
            [95.0, 100.0, 108.9],
            PathBuf::from("/tmp/LG-OLED-27.5-hdr.icm"),
            33,
            PathBuf::from("/tmp/link.cube"),
        )
    );
    assert_eq!(
        (
            transport.spot_calls().len(),
            transport.colprof_calls().len(),
            transport.collink_calls().len(),
        ),
        (1, 1, 1)
    );
}

async fn verify_in_memory_cancel_and_errors() {
    let transport = InMemoryCalibrationTransport::new()
        .with_delay(Duration::from_secs(5))
        .with_default_reading(sample_reading([1.0, 1.0, 1.0]));
    let cancel = CalibrationCancelToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        trigger.cancel();
    });
    assert_eq!(
        transport
            .measure_spot(SpotMeasureRequest::default(), cancel)
            .await,
        Err(CalibrationError::Cancelled)
    );
    let err_transport = InMemoryCalibrationTransport::new()
        .with_error(CalibrationError::PermissionDenied("udev".to_owned()));
    assert!(
        err_transport
            .probe_sensor()
            .await
            .expect_err("forced error")
            .is_unavailable()
    );
}

async fn verify_persistent_spot_session(root: &Path) {
    let fake_spot = root.join("spotread_stream");
    write_exec_script(
        &fake_spot,
        "for a in \"$@\"; do [ \"$a\" = \"-O\" ] && exit 42; done\n\
         read -r _\n\
         printf 'Result is XYZ: 10.0 20.0 30.0, Yxy: 20.0 0.1667 0.3333\\n'\n\
         read -r _\n\
         printf 'Result is XYZ: 50.0 100.0 110.0\\n'\n\
         sleep 30\n",
    );
    let transport = ArgyllTransport::with_programs(&fake_spot, "colprof", "collink")
        .with_reading_timeout(Duration::from_secs(2));
    let mut session = transport
        .open_spot_session(&SpotSessionConfig::default(), CalibrationCancelToken::new())
        .expect("open session");
    let r1 = session.trigger_reading().await.expect("first reading");
    let r2 = session.trigger_reading().await.expect("second reading");
    session.close().await;
    assert_eq!(
        (r1.xyz, r1.yxy.is_some(), r2.xyz, r2.yxy),
        ([10.0, 20.0, 30.0], true, [50.0, 100.0, 110.0], None)
    );
}

async fn verify_cancel_and_timeout(root: &Path) {
    let pid_file = root.join("child.pid");
    let fake_spot = root.join("spotread_hang");
    write_exec_script(
        &fake_spot,
        &format!("echo $$ > '{}'\nexec sleep 30\n", pid_file.display()),
    );
    let transport = ArgyllTransport::with_programs(&fake_spot, "colprof", "collink")
        .with_reading_timeout(Duration::from_millis(120));
    let cancel = CalibrationCancelToken::new();
    let mut session = transport
        .open_spot_session(&SpotSessionConfig::default(), cancel.clone())
        .expect("open session");
    let waiter = tokio::spawn(async move { session.trigger_reading().await });
    tokio::time::sleep(Duration::from_millis(60)).await;
    cancel.cancel();
    assert_eq!(
        waiter.await.expect("join"),
        Err(CalibrationError::Cancelled)
    );

    let pid = fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("pid");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!Path::new(&format!("/proc/{pid}")).exists());

    let mut slow_session = transport
        .open_spot_session(&SpotSessionConfig::default(), CalibrationCancelToken::new())
        .expect("open slow");
    assert!(matches!(
        slow_session.trigger_reading().await,
        Err(CalibrationError::Timeout { .. })
    ));
}

async fn verify_stuck_exit_is_bounded(root: &Path) {
    let ready = root.join("stuck.ready");
    let pid_file = root.join("stuck.pid");
    let stuck_spot = root.join("spotread_stuck_exit");
    write_exec_script(
        &stuck_spot,
        &format!(
            "echo $$ > '{}'\nexec 0<&-\necho 'Error - internal shutter stuck' >&2\n: > '{}'\nexec sleep 30\n",
            pid_file.display(),
            ready.display(),
        ),
    );
    let stuck_transport = ArgyllTransport::with_programs(&stuck_spot, "colprof", "collink")
        .with_reading_timeout(Duration::from_secs(2));
    let mut stuck_session = stuck_transport
        .open_spot_session(&SpotSessionConfig::default(), CalibrationCancelToken::new())
        .expect("open stuck");
    for _ in 0..100 {
        if ready.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let start = tokio::time::Instant::now();
    let err = stuck_session
        .trigger_reading()
        .await
        .expect_err("stuck exit");
    let pid = fs::read_to_string(&pid_file)
        .expect("stuck pid")
        .trim()
        .parse::<u32>()
        .expect("pid");
    assert!(
        matches!(err, CalibrationError::CalibrationCap(_))
            && start.elapsed() < Duration::from_secs(3)
            && !Path::new(&format!("/proc/{pid}")).exists()
    );
}

async fn verify_colprof_and_collink(root: &Path) {
    let cube_text = identity_cube_17();
    let fake_colprof = root.join("colprof_mock");
    let fake_collink = root.join("collink_mock");
    write_exec_script(
        &fake_colprof,
        "for last; do :; done\nprintf 'icc' > \"${last}.icm\"\n",
    );
    write_exec_script(
        &fake_collink,
        &format!(
            "for last; do :; done\nprintf 'devlink' > \"$last\"\nbase=\"${{last%.icm}}\"\ncat <<'EOF' > \"${{base}}.cube\"\n{cube_text}EOF\n"
        ),
    );
    let transport = ArgyllTransport::with_programs("spotread", &fake_colprof, &fake_collink);
    let cancel = CalibrationCancelToken::new();
    let icm = transport
        .run_colprof(
            ColprofRequest {
                out_base: root.join("LG-OLED-27.5-hdr"),
                mode: ColprofMode::XyzClutFallbackMatrix,
            },
            cancel.clone(),
        )
        .await
        .expect("colprof");
    let link = transport
        .run_collink(
            CollinkRequest {
                mode: CollinkMode::Hdr10Pq,
                lut_size: LutSize::Size33,
                source_profile: root.join("src.icm"),
                display_profile: icm.clone(),
                devlink_output: root.join("devlink.icm"),
            },
            cancel.clone(),
        )
        .await
        .expect("collink");
    assert_eq!(
        (icm.clone(), link.lut_size, link.cube_path),
        (
            root.join("LG-OLED-27.5-hdr.icm"),
            17,
            root.join("devlink.cube")
        )
    );

    write_exec_script(
        &fake_collink,
        "for last; do :; done\nbase=\"${last%.icm}\"\nprintf 'LUT_3D_SIZE 17\\nNaN 0 0\\n' > \"${base}.cube\"\n",
    );
    let bad = transport
        .run_collink(
            CollinkRequest {
                mode: CollinkMode::Hdr10Pq,
                lut_size: LutSize::Size33,
                source_profile: root.join("src.icm"),
                display_profile: icm,
                devlink_output: root.join("bad.icm"),
            },
            cancel,
        )
        .await
        .expect_err("corrupt cube");
    assert!(matches!(bad, CalibrationError::InvalidOutput(_)));
}

fn verify_tool_and_ccss_discovery(root: &Path) {
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    write_exec_script(&bin_dir.join("spotread"), "exit 0\n");
    write_exec_script(&bin_dir.join("colprof"), "exit 0\n");
    fs::write(bin_dir.join("collink"), "not executable").expect("write non-exec");

    let status = discover_tools_in_dirs(&[bin_dir]);
    assert_eq!(
        (
            status.spotread.is_some(),
            status.colprof.is_some(),
            status.collink.is_none(),
            status.all_present(),
            status.missing(),
        ),
        (true, true, true, false, vec!["collink"])
    );

    let (ccss_a, ccss_b) = (root.join("ccss_a"), root.join("ccss_b"));
    fs::create_dir_all(&ccss_a).expect("mkdir ccss_a");
    fs::create_dir_all(&ccss_b).expect("mkdir ccss_b");
    let file_a = ccss_a.join("WOLED.CCSS");
    fs::write(&file_a, "CCSS\nTECHNOLOGY \"WOLED\"\n").expect("write ccss");
    fs::write(ccss_a.join("ignore.txt"), "not ccss").expect("write txt");
    std::os::unix::fs::symlink(&file_a, ccss_b.join("WOLED_link.ccss")).expect("symlink");

    let found = list_ccss_in_dirs(&[ccss_a, ccss_b]);
    assert_eq!(
        (
            found.len(),
            found[0].name.as_str(),
            found[0].technology.as_deref()
        ),
        (1, "WOLED.CCSS", Some("WOLED"))
    );
}

fn verify_spotread_parsing() {
    let inline = parse_spotread_output(
        "Result is XYZ: 95.047000 100.000000 108.883000, Yxy: 100.000000 0.312700 0.329000\n",
    )
    .expect("inline");
    let two_line =
        parse_spotread_output("Result is XYZ: 1.5e-2 -0.0001 2.0\nYxy: 0.0001 0.30 0.33\n")
            .expect("two line");
    let xyz_only = parse_spotread_output("Result is XYZ: 10.0 20.0 30.0\n").expect("xyz only");
    assert_eq!(
        (inline.xyz, inline.yxy, two_line.xyz, xyz_only.yxy),
        (
            [95.047, 100.0, 108.883],
            Some([100.0, 0.3127, 0.329]),
            [0.015, -0.0001, 2.0],
            None,
        )
    );
    for bad in [
        "no measurements here\n",
        "Result is XYZ: 10.0 20.0\n",
        "Result is XYZ: 10.0 20.0 30.0 40.0\n",
        "Result is XYZ: 10.0 NaN 30.0\n",
        "Result is XYZ: inf 20.0 30.0\n",
        "Result is XYZ: -inf 20.0 30.0\n",
        "Result is XYZ: 10.0 bad 30.0\n",
        "Result is XYZ: 10.0 20.0 30.0, Yxy: 20.0 NaN 0.3\n",
    ] {
        assert!(matches!(
            parse_spotread_output(bad),
            Err(CalibrationError::InvalidOutput(_))
        ));
    }
}

fn verify_spotread_error_classification() {
    assert_eq!(
        (
            matches!(
                classify_spotread_error("spotread: Error - No instrument found"),
                Some(CalibrationError::NoInstrument(_))
            ),
            matches!(
                classify_spotread_error(
                    "libusb_open() failed with LIBUSB_ERROR_ACCESS (check udev)"
                ),
                Some(CalibrationError::PermissionDenied(_))
            ),
            matches!(
                classify_spotread_error("Error - dark calibration failed, place calibration cap"),
                Some(CalibrationError::CalibrationCap(_))
            ),
            matches!(
                classify_spotread_error("Error - internal shutter stuck"),
                Some(CalibrationError::CalibrationCap(_))
            ),
            classify_spotread_error("Place instrument on spot to be measured"),
        ),
        (true, true, true, true, None)
    );
    let probe_ok = parse_sensor_probe_output(
        "Instrument Type:   X-Rite i1 DisplayPro, ColorMunki Display\n",
        "",
    );
    let probe_missing = parse_sensor_probe_output("", "No instrument found");
    assert_eq!(
        (
            probe_ok.connected,
            probe_ok.instrument_name.as_deref(),
            probe_missing.connected,
            probe_missing.detail.contains("no colorimeter"),
        ),
        (
            true,
            Some("X-Rite i1 DisplayPro, ColorMunki Display"),
            false,
            true,
        )
    );
}

fn verify_spotread_and_colprof_args() {
    let config = SpotSessionConfig {
        display_type: Some("l".to_owned()),
        ccss_path: Some(PathBuf::from("/tmp/oled.ccss")),
        skip_initial_calibration: true,
    };
    let persistent = build_spotread_args(&config).expect("persistent spotread args");
    let one_shot = build_spotread_one_shot_args(&config).expect("one-shot spotread args");
    assert_eq!(
        persistent,
        vec!["-e", "-x", "-N", "-y", "l", "-X", "/tmp/oled.ccss"]
    );
    assert_eq!(
        one_shot,
        vec!["-e", "-O", "-x", "-N", "-y", "l", "-X", "/tmp/oled.ccss"]
    );
    assert!(!persistent.iter().any(|a| a == "-O") && one_shot.iter().any(|a| a == "-O"));
    assert!(
        build_spotread_args(&SpotSessionConfig {
            display_type: Some("-bad".to_owned()),
            ..Default::default()
        })
        .is_err()
    );
    for (mode, expected_flag) in [
        (ColprofMode::XyzClutFallbackMatrix, "-aX"),
        (ColprofMode::XyzClutDiagnostic, "-ax"),
        (ColprofMode::ShaperMatrixSdr, "-as"),
    ] {
        let args = build_colprof_args(&ColprofRequest {
            out_base: PathBuf::from("/tmp/out/display"),
            mode,
        })
        .expect("colprof args");
        assert_eq!(
            args,
            vec![
                "-v",
                "-qh",
                expected_flag,
                "-O",
                "/tmp/out/display.icm",
                "/tmp/out/display"
            ]
        );
        assert!(
            !args
                .iter()
                .any(|a| matches!(a.as_str(), "-am" | "-bn" | "-qu"))
        );
    }
}

fn verify_collink_args() {
    for size in [LutSize::Size33, LutSize::Size65] {
        let hdr = build_collink_args(&CollinkRequest {
            mode: CollinkMode::Hdr10Pq,
            lut_size: size,
            source_profile: PathBuf::from("/tmp/src.icm"),
            display_profile: PathBuf::from("/tmp/disp.icm"),
            devlink_output: PathBuf::from("/tmp/link.icm"),
        })
        .expect("hdr collink");
        let g_idx = hdr.iter().position(|a| a == "-G").expect("-G");
        assert_eq!(
            (
                hdr[g_idx + 1].as_str(),
                hdr[g_idx + 3].as_str(),
                hdr.iter().any(|a| a == "-ir" || a == "-B"),
            ),
            ("-ia", size.as_u32().to_string().as_str(), false)
        );
    }
    let sdr_b = build_collink_args(&CollinkRequest {
        mode: CollinkMode::Sdr {
            bt1886_black_point: true,
        },
        lut_size: LutSize::Size33,
        source_profile: PathBuf::from("/tmp/srgb.icm"),
        display_profile: PathBuf::from("/tmp/disp.icm"),
        devlink_output: PathBuf::from("/tmp/link.icm"),
    })
    .expect("sdr collink");
    let sdr_no_b = build_collink_args(&CollinkRequest {
        mode: CollinkMode::Sdr {
            bt1886_black_point: false,
        },
        lut_size: LutSize::Size65,
        source_profile: PathBuf::from("/tmp/srgb.icm"),
        display_profile: PathBuf::from("/tmp/disp.icm"),
        devlink_output: PathBuf::from("/tmp/link.icm"),
    })
    .expect("sdr no -B");
    let g_idx = sdr_b.iter().position(|a| a == "-G").expect("-G");
    assert_eq!(
        (
            sdr_b[g_idx + 1].as_str(),
            sdr_b.iter().any(|a| a == "-B"),
            sdr_no_b.iter().any(|a| a == "-B"),
        ),
        ("-ir", true, false)
    );
}

fn verify_ti3_output(root: &Path) {
    let doc = Ti3Document::new(
        [950.5, 1000.0, 1088.75],
        vec![
            Ti3Sample {
                rgb: [0.0, 0.0, 0.0],
                xyz: [0.0, 0.5, 0.0],
            },
            Ti3Sample {
                rgb: [0.5, 0.25, 1.0],
                xyz: [120.5, 150.25, 420.0],
            },
        ],
    );
    let text = format_ti3(&doc).expect("format ti3");
    for header in [
        "CTI3\n",
        "DESCRIPTOR \"",
        "ORIGINATOR \"",
        "DEVICE_CLASS \"DISPLAY\"",
        "COLOR_REP \"RGB_XYZ\"",
        "LUMINANCE_XYZ_CDM2 \"950.500000 1000.000000 1088.750000\"",
        "NUMBER_OF_FIELDS 7",
        "SAMPLE_ID RGB_R RGB_G RGB_B XYZ_X XYZ_Y XYZ_Z",
        "NUMBER_OF_SETS 2",
        "1 0.000000 0.000000 0.000000 0.000000 0.500000 0.000000",
        "2 50.000000 25.000000 100.000000 120.500000 150.250000 420.000000",
    ] {
        assert!(text.contains(header), "missing {header:?}");
    }
    let ti3_path = root.join("patches.ti3");
    write_ti3(&ti3_path, &doc).expect("write ti3");
    assert_eq!(fs::read_to_string(&ti3_path).expect("read ti3"), text);

    let (bare_parent, bare_tmp_0) =
        atomic_parent_and_tmp_path(Path::new("patches.ti3"), 0).expect("bare path 0");
    let (_, bare_tmp_1) =
        atomic_parent_and_tmp_path(Path::new("patches.ti3"), 1).expect("bare path 1");
    assert!(bare_parent == Path::new(".") && bare_tmp_0 != bare_tmp_1);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| write_ti3(&ti3_path, &doc).expect("concurrent write ti3"));
        }
    });
    assert_eq!(
        fs::read_to_string(&ti3_path).expect("read ti3 after concurrent writes"),
        text
    );

    let invalid = [
        Ti3Document::new([95.0, 100.0, 108.0], vec![]),
        Ti3Document::new([95.0, 0.0, 108.0], doc.samples.clone()),
        Ti3Document::new(
            [95.0, 100.0, 108.0],
            vec![Ti3Sample {
                rgb: [1.1, 0.0, 0.0],
                xyz: [1.0, 1.0, 1.0],
            }],
        ),
        Ti3Document::new(
            [95.0, 100.0, 108.0],
            vec![Ti3Sample {
                rgb: [0.5, 0.5, 0.5],
                xyz: [1.0, f32::NAN, 1.0],
            }],
        ),
    ];
    assert!(invalid.iter().all(|bad| format_ti3(bad).is_err()));
}

fn verify_synthetic_icc_headers() {
    for profile in [
        SyntheticSourceProfile::Rec2020St2084Pq {
            peak_nits: 10_000.0,
        },
        SyntheticSourceProfile::Srgb,
        SyntheticSourceProfile::Rec709Gamma22,
    ] {
        let bytes = build_synthetic_icc(profile).expect("build icc");
        assert_eq!(
            (
                icc_u32_be(&bytes, 0) as usize,
                icc_u32_be(&bytes, 8),
                &bytes[12..24],
                &bytes[36..40],
                &bytes[84..100],
            ),
            (
                bytes.len(),
                0x0240_0000,
                b"mntrRGB XYZ ".as_slice(),
                b"acsp".as_slice(),
                [0_u8; 16].as_slice(),
            )
        );
        for sig in [
            b"desc", b"cprt", b"wtpt", b"bkpt", b"lumi", b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC",
            b"gTRC", b"bTRC",
        ] {
            assert!(icc_find_tag(&bytes, sig).is_some(), "missing tag {sig:?}");
        }
        let (r, g, b, wtpt) = (
            icc_xyz_tag(&bytes, b"rXYZ"),
            icc_xyz_tag(&bytes, b"gXYZ"),
            icc_xyz_tag(&bytes, b"bXYZ"),
            icc_xyz_tag(&bytes, b"wtpt"),
        );
        let d50 = [0.9642_f32, 1.0, 0.8249];
        let d65 = d65_reference_white_xyz(1.0);
        for axis in 0..3 {
            assert_close((r[axis] + g[axis] + b[axis], d50[axis]), 1e-3);
            assert_close((wtpt[axis], d65[axis]), 1e-3);
        }
    }
}

fn verify_synthetic_icc_pq_scaling() {
    let bytes = build_synthetic_icc(SyntheticSourceProfile::Rec2020St2084Pq { peak_nits: 1_000.0 })
        .expect("build pq icc");
    let (trc_off, trc_len) = icc_find_tag(&bytes, b"rTRC").expect("rTRC");
    let count = icc_u32_be(&bytes, trc_off + 8) as usize;
    let first = u16::from_be_bytes([bytes[trc_off + 12], bytes[trc_off + 13]]);
    let last = u16::from_be_bytes([
        bytes[trc_off + 12 + (count - 1) * 2],
        bytes[trc_off + 12 + (count - 1) * 2 + 1],
    ]);
    assert_eq!(
        (&bytes[trc_off..trc_off + 4], count, trc_len, first, last),
        (b"curv".as_slice(), 4096, 12 + 4096 * 2, 0, 65535)
    );
    assert_close((icc_xyz_tag(&bytes, b"lumi")[1], 1_000.0), 1e-2);
    let idx = (linear_to_pq(1_000.0 / 10_000.0) * 4095.0).round() as usize;
    let sample = u16::from_be_bytes([
        bytes[trc_off + 12 + idx * 2],
        bytes[trc_off + 12 + idx * 2 + 1],
    ]);
    assert!(sample >= 65_000 && pq_to_linear(1.0) > 0.99);
    assert!(
        build_synthetic_icc(SyntheticSourceProfile::Rec2020St2084Pq { peak_nits: 0.0 }).is_err()
            && build_synthetic_icc(SyntheticSourceProfile::Rec2020St2084Pq {
                peak_nits: f32::NAN
            })
            .is_err()
            && build_synthetic_icc(SyntheticSourceProfile::Rec2020St2084Pq {
                peak_nits: 10_000.1
            })
            .is_err()
            && build_synthetic_icc(SyntheticSourceProfile::Rec2020St2084Pq {
                peak_nits: f32::INFINITY
            })
            .is_err()
    );
}

fn verify_verification_summary_hdr() {
    let white_1000 = d65_reference_white_xyz(1000.0);
    let white_100 = d65_reference_white_xyz(100.0);
    let shifted_100 = [
        white_100[0] * 1.02,
        white_100[1] * 1.02,
        white_100[2] * 0.98,
    ];
    let inputs = vec![
        VerificationPatchInput {
            id: "black".to_owned(),
            target_xyz: [0.0, 0.0, 0.0],
            measured_xyz: [0.0, 0.0005, 0.0],
            is_neutral: true,
            is_white_point: false,
        },
        VerificationPatchInput {
            id: "mid".to_owned(),
            target_xyz: white_100,
            measured_xyz: shifted_100,
            is_neutral: true,
            is_white_point: false,
        },
        VerificationPatchInput {
            id: "white".to_owned(),
            target_xyz: white_1000,
            measured_xyz: white_1000,
            is_neutral: true,
            is_white_point: true,
        },
    ];
    let summary = compute_verification_summary(&inputs, 1000.0).expect("summary");
    assert_close(
        (
            summary.patches[1].de2000,
            ciede2000_xyz_d65(white_100, shifted_100, white_1000),
        ),
        1e-6,
    );
    assert_close(
        (
            summary.patches[1].de_itp,
            delta_e_itp(white_100, shifted_100),
        ),
        1e-6,
    );
    assert_close((summary.peak_nits, 1000.0), 1e-3);
    assert_close((summary.min_nits, 0.0005), 1e-6);
    assert_close((summary.eotf_max_error_pct, 2.0), 1e-3);
    assert_close((summary.white_point_cct_k, 6505.0), 15.0);
    assert!(
        summary.white_point_de2000 < 1e-5
            && summary.p95_de2000 >= summary.avg_de2000
            && summary.max_de2000 >= summary.p95_de2000
    );
}

fn verify_verification_summary_sdr_and_errors() {
    let white_203 = d65_reference_white_xyz(203.0);
    let exact_sdr = compute_verification_summary(
        &[VerificationPatchInput {
            id: "w".to_owned(),
            target_xyz: white_203,
            measured_xyz: white_203,
            is_neutral: true,
            is_white_point: true,
        }],
        203.0,
    )
    .expect("sdr exact");
    assert_eq!(
        (
            exact_sdr.avg_de2000,
            exact_sdr.avg_de_itp,
            exact_sdr.eotf_max_error_pct,
        ),
        (0.0, 0.0, 0.0)
    );
    let bad_patch = [VerificationPatchInput {
        id: "bad".to_owned(),
        target_xyz: [f32::NAN, 1.0, 1.0],
        measured_xyz: [1.0, 1.0, 1.0],
        is_neutral: false,
        is_white_point: false,
    }];
    assert_eq!(
        (
            compute_verification_summary(&[], 1000.0).is_err(),
            compute_verification_summary(&bad_patch, 0.0).is_err(),
            compute_verification_summary(&bad_patch, f32::NAN).is_err(),
            compute_verification_summary(&bad_patch, 1000.0).is_err(),
        ),
        (true, true, true, true)
    );
}

fn write_exec_script(path: &Path, body: &str) {
    let mut script = String::from("#!/bin/sh\n");
    script.push_str(body);
    fs::write(path, script).expect("write script");
    let mut perms = fs::metadata(path).expect("script meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod script");
}

fn assert_close(pair: (f32, f32), tol: f32) {
    let (actual, expected) = pair;
    assert!(
        (actual - expected).abs() < tol,
        "expected {expected}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

fn identity_cube_17() -> String {
    let size = 17_usize;
    let denom = (size - 1) as f32;
    let mut out = String::with_capacity(size * size * size * 20 + 64);
    let _ = writeln!(out, "LUT_3D_SIZE {size}");
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let _ = writeln!(
                    out,
                    "{:.6} {:.6} {:.6}",
                    r as f32 / denom,
                    g as f32 / denom,
                    b as f32 / denom
                );
            }
        }
    }
    out
}

fn sample_reading(xyz: [f32; 3]) -> SpotReading {
    let sum = xyz[0] + xyz[1] + xyz[2];
    SpotReading {
        xyz,
        yxy: Some([xyz[1], xyz[0] / sum, xyz[1] / sum]),
    }
}

fn icc_u32_be(bytes: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

fn icc_xyz_tag(bytes: &[u8], sig: &[u8; 4]) -> [f32; 3] {
    let (off, size) = icc_find_tag(bytes, sig).expect("tag present");
    assert_eq!((size, &bytes[off..off + 4]), (20, b"XYZ ".as_slice()));
    let s15 = |o: usize| {
        i32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]) as f32 / 65536.0
    };
    [s15(off + 8), s15(off + 12), s15(off + 16)]
}

fn icc_find_tag(bytes: &[u8], sig: &[u8; 4]) -> Option<(usize, usize)> {
    (0..icc_u32_be(bytes, 128) as usize).find_map(|i| {
        let base = 132 + i * 12;
        (&bytes[base..base + 4] == sig).then(|| {
            (
                icc_u32_be(bytes, base + 4) as usize,
                icc_u32_be(bytes, base + 8) as usize,
            )
        })
    })
}
