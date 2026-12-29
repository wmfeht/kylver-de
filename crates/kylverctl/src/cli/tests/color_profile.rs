// SPDX-License-Identifier: MIT

use std::fs;
use std::path::PathBuf;

use kylver_core::hdr::{MAX_ICC_SUPPORTED_BYTES, parse_icc_metadata, synthesize_edid_icc_v4};

use super::*;

#[test]
fn parses_hdr_profile_get_and_set_subcommands() {
    let get = parse(&["hdr", "profile", "get", "DP-1"]).expect("profile get");
    assert!(matches!(
        get.command,
        Command::Hdr {
            command: HdrSubcommand::Profile {
                command: HdrProfileSubcommand::Get {
                    output: Some(ref name),
                }
            }
        } if name == "DP-1"
    ));

    let set = parse(&[
        "hdr",
        "profile",
        "set",
        "DP-1",
        "/tmp/panel.icc",
        "--slot",
        "sdr",
        "--disabled",
    ])
    .expect("profile set");
    assert!(matches!(
        set.command,
        Command::Hdr {
            command: HdrSubcommand::Profile {
                command: HdrProfileSubcommand::Set {
                    ref output,
                    ref path,
                    slot: Some(ColorProfileSlotArg::Sdr),
                    disabled: true,
                }
            }
        } if output == "DP-1" && path == &PathBuf::from("/tmp/panel.icc")
    ));
}

#[test]
fn parses_hdr_profile_clear_and_export_subcommands() {
    let clear =
        parse(&["hdr", "profile", "clear", "HDMI-A-1", "--slot", "hdr"]).expect("profile clear");
    assert!(matches!(
        clear.command,
        Command::Hdr {
            command: HdrSubcommand::Profile {
                command: HdrProfileSubcommand::Clear {
                    ref output,
                    slot: Some(ColorProfileSlotArg::Hdr),
                }
            }
        } if output == "HDMI-A-1"
    ));

    let export = parse(&[
        "hdr",
        "profile",
        "export",
        "DP-1",
        "/tmp/out.icc",
        "--slot",
        "hdr",
    ])
    .expect("profile export");
    assert!(matches!(
        export.command,
        Command::Hdr {
            command: HdrSubcommand::Profile {
                command: HdrProfileSubcommand::Export {
                    ref output,
                    ref dest,
                    slot: Some(ColorProfileSlotArg::Hdr),
                }
            }
        } if output == "DP-1" && dest == &PathBuf::from("/tmp/out.icc")
    ));
}

#[test]
fn cli_imports_validates_and_exports_profiles_safely() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let src_dir = tmp.path().join("src");
    let profiles_dir = tmp.path().join("profiles");
    fs::create_dir_all(&src_dir).expect("mkdir src");

    let valid = synthesize_edid_icc_v4("CLI Monitor", None, false).expect("synth ICC");
    let icc_path = src_dir.join("monitor.icc");
    fs::write(&icc_path, &valid).expect("write icc");

    let imported = import_profile_file(&icc_path, &profiles_dir, "DP-1", ColorProfileSlotArg::Sdr)
        .expect("import");
    assert_eq!(imported.spec, "profiles/DP-1-sdr.icc");
    assert_eq!(imported.description.as_deref(), Some("CLI Monitor"));
    assert_eq!(fs::read(&imported.dest_path).expect("read"), valid);

    // Reject oversized ICC (> 4 MiB) and bad extension.
    let huge = src_dir.join("huge.icc");
    fs::write(&huge, vec![0u8; MAX_ICC_SUPPORTED_BYTES + 1]).expect("write huge");
    assert!(import_profile_file(&huge, &profiles_dir, "DP-1", ColorProfileSlotArg::Sdr).is_err());

    let txt = src_dir.join("bad.txt");
    fs::write(&txt, b"nope").expect("write txt");
    assert!(import_profile_file(&txt, &profiles_dir, "DP-1", ColorProfileSlotArg::Sdr).is_err());

    // Export active profile verbatim.
    let export_active = tmp.path().join("active.icc");
    let src = export_profile_file(
        &ProfileExportSpec {
            output_name: "DP-1",
            slot: ColorProfileSlotArg::Sdr,
            active_spec: Some(&imported.spec),
            profiles_dir: Some(&profiles_dir),
        },
        &export_active,
    )
    .expect("export active");
    assert_eq!(src, "active");
    assert_eq!(fs::read(&export_active).expect("read"), valid);

    // Export uncalibrated synthesizes EDID ICC v4.
    let export_synth = tmp.path().join("synth.icc");
    let synth_src = export_profile_file(
        &ProfileExportSpec {
            output_name: "DP-1",
            slot: ColorProfileSlotArg::Sdr,
            active_spec: Some("../escape.icc"),
            profiles_dir: Some(&profiles_dir),
        },
        &export_synth,
    )
    .expect("export synth");
    assert_eq!(synth_src, "synthesized-edid-v4");
    let meta = parse_icc_metadata(&fs::read(&export_synth).expect("read")).expect("valid synth");
    assert_eq!(meta.description.as_deref(), Some("DP-1 (EDID)"));

    let sdr_patch = build_set_patch(ColorProfileSlotArg::Sdr, imported.spec.clone(), true);
    assert_eq!(sdr_patch.calibration_enabled, Some(true));
    assert_eq!(
        sdr_patch.calibration_sdr_profile.as_deref(),
        Some("profiles/DP-1-sdr.icc")
    );
    assert!(sdr_patch.calibration_profile.is_none());

    let hdr_patch = build_set_patch(
        ColorProfileSlotArg::Hdr,
        "profiles/DP-1-hdr.icc".to_owned(),
        false,
    );
    assert_eq!(hdr_patch.calibration_enabled, Some(false));
    assert_eq!(
        hdr_patch.calibration_profile.as_deref(),
        Some("profiles/DP-1-hdr.icc")
    );
    assert!(hdr_patch.calibration_sdr_profile.is_none());
}

#[test]
fn extracts_profile_spec_from_wrapped_config_and_flat_payload() {
    let wrapped = serde_json::json!({
        "config": {
            "calibration_sdr_profile": "profiles/DP-1-sdr.icc",
            "calibration_profile": "profiles/DP-1-hdr.icm",
        },
        "hdr_enabled": true,
    });
    assert_eq!(
        extract_profile_spec(Some(&wrapped), ColorProfileSlotArg::Sdr).as_deref(),
        Some("profiles/DP-1-sdr.icc")
    );
    assert_eq!(
        extract_profile_spec(Some(&wrapped), ColorProfileSlotArg::Hdr).as_deref(),
        Some("profiles/DP-1-hdr.icm")
    );

    let flat = serde_json::json!({
        "calibration_sdr_profile": "profiles/flat.icc",
    });
    assert_eq!(
        extract_profile_spec(Some(&flat), ColorProfileSlotArg::Sdr).as_deref(),
        Some("profiles/flat.icc")
    );
    assert_eq!(
        extract_profile_spec(Some(&flat), ColorProfileSlotArg::Hdr),
        None
    );
}
