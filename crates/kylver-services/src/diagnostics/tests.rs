// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{DiagnosticRequirement, DiagnosticRunOutcome, DiagnosticStatus};
use tempfile::tempdir;

use super::checks::{
    OPTIONAL_HELPERS, RfkillBluetoothFlags, build_probes, classify_bluez, classify_helpers,
    classify_kylver_portal, classify_polkit, classify_pw_dump_result, classify_screencast,
    classify_session_portal, classify_wireplumber, collect_gpu_vulkan_summary, is_unix_socket,
    parse_pw_dump_audio, parse_rfkill_bluetooth_summary, pipewire_socket_only_outcome,
    resolve_polkit_helper,
};
use super::probe::{VersionFormat, parse_version_line};
use super::{
    DiagnosticsOptions, ProbeOutcome, ProbeSpec, RegisteredProbe, run_probes_concurrently,
};

fn test_spec(id: &'static str, requirement: DiagnosticRequirement) -> ProbeSpec {
    ProbeSpec {
        id,
        category: "test",
        name: id,
        requirement,
        timeout_hint: "timed out hint",
    }
}

#[tokio::test]
async fn concurrent_probes_timeout_without_stalling_fast_checks() {
    let started = Instant::now();
    let probes = vec![
        RegisteredProbe::new(test_spec("fast", DiagnosticRequirement::Required), async {
            ProbeOutcome::ok("fast ok")
        }),
        RegisteredProbe::new(test_spec("hung", DiagnosticRequirement::Optional), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            ProbeOutcome::ok("never reached")
        }),
        RegisteredProbe::new(
            test_spec("also_fast", DiagnosticRequirement::Optional),
            async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                ProbeOutcome::with_status(DiagnosticStatus::Missing, "missing tool")
            },
        ),
    ];

    let report = run_probes_concurrently(probes, Duration::from_millis(120)).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(1000),
        "probes must run concurrently and time out promptly, took {elapsed:?}"
    );
    assert_eq!(report.outcome, DiagnosticRunOutcome::Partial);
    assert_eq!(report.checks.len(), 3);
    assert_eq!(report.checks[0].id, "fast");
    assert_eq!(report.checks[0].status, DiagnosticStatus::Ok);
    assert_eq!(report.checks[1].id, "hung");
    assert_eq!(report.checks[1].status, DiagnosticStatus::TimedOut);
    assert_eq!(
        report.checks[1].remediation.as_deref(),
        Some("timed out hint")
    );
    assert_eq!(report.checks[2].id, "also_fast");
    assert_eq!(report.checks[2].status, DiagnosticStatus::Missing);
}

#[test]
fn parse_pw_dump_counts_sinks_sources_and_wireplumber() {
    let raw = r#"[
        {"info":{"props":{"media.class":"Audio/Sink"}}},
        {"info":{"props":{"media.class":"Audio/Sink"}}},
        {"info":{"props":{"media.class":"Audio/Source"}}},
        {"info":{"props":{"application.name":"WirePlumber"}}}
    ]"#;
    let summary = parse_pw_dump_audio(raw).expect("valid pw-dump JSON");
    assert_eq!(summary.sinks, 2);
    assert_eq!(summary.sources, 1);
    assert!(summary.has_wireplumber);
    assert!(parse_pw_dump_audio("not-json").is_err());
}

#[test]
fn parse_rfkill_detects_bluetooth_block_flags() {
    let tmp = tempdir().expect("tempdir");
    let bt_dir = tmp.path().join("class/rfkill/rfkill0");
    std::fs::create_dir_all(&bt_dir).expect("mkdir");
    std::fs::write(bt_dir.join("type"), "bluetooth\n").expect("write type");
    std::fs::write(bt_dir.join("soft"), "1\n").expect("write soft");
    std::fs::write(bt_dir.join("hard"), "0\n").expect("write hard");

    let summary = parse_rfkill_bluetooth_summary(tmp.path()).expect("rfkill summary");
    assert!(summary.contains("soft_blocked=true"), "{summary}");
    assert!(summary.contains("hard_blocked=false"), "{summary}");
}

#[test]
fn resolve_polkit_helper_prefers_executable_override() {
    let tmp = tempdir().expect("tempdir");
    let helper = tmp.path().join("polkit-agent-helper-1");
    std::fs::write(&helper, "#!/bin/sh\n").expect("write helper");
    let mut perms = std::fs::metadata(&helper).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&helper, perms).expect("chmod");

    assert_eq!(
        resolve_polkit_helper(Some(&helper), &[]),
        Some(helper.clone())
    );
    assert_eq!(
        resolve_polkit_helper(Some(&tmp.path().join("nonexistent")), &[]),
        None
    );
}

#[test]
fn gpu_vulkan_summary_classifies_missing_degraded_and_ok() {
    let tmp = tempdir().expect("tempdir");
    let mut opts = DiagnosticsOptions {
        dri_dir: tmp.path().join("dri"),
        vulkan_icd_dirs: vec![tmp.path().join("icd.d")],
        vk_icd_filenames: None,
        ..DiagnosticsOptions::from_env()
    };

    let (status, _, _, _) = collect_gpu_vulkan_summary(&opts);
    assert_eq!(status, DiagnosticStatus::Missing);

    std::fs::create_dir_all(&opts.dri_dir).expect("mkdir dri");
    std::fs::write(opts.dri_dir.join("renderD128"), "").expect("write renderD128");
    std::fs::write(opts.dri_dir.join("card0"), "").expect("write card0");
    let (status, _, _, _) = collect_gpu_vulkan_summary(&opts);
    assert_eq!(status, DiagnosticStatus::Degraded);

    let icd_dir = opts.vulkan_icd_dirs[0].clone();
    std::fs::create_dir_all(&icd_dir).expect("mkdir icd");
    std::fs::write(icd_dir.join("mesa.json"), "{}").expect("write icd");
    opts.vk_icd_filenames = None;
    let (status, summary, _, _) = collect_gpu_vulkan_summary(&opts);
    assert_eq!(status, DiagnosticStatus::Ok);
    assert!(summary.contains("1 render node"), "{summary}");
    assert!(summary.contains("1 Vulkan ICD"), "{summary}");
}

#[test]
fn parse_version_line_extracts_real_versions_and_skips_banners() {
    let vulkan = "\
==========\n\
VULKANINFO\n\
==========\n\
\n\
Vulkan Instance Version: 1.3.275\n";
    assert_eq!(
        parse_version_line(vulkan, VersionFormat::Prefixed("Vulkan Instance Version:")),
        Some("1.3.275".to_owned())
    );

    let pipewire = "\
pipewire\n\
Compiled with libpipewire 1.2.7\n\
Linked with libpipewire 1.2.7\n";
    assert_eq!(
        parse_version_line(pipewire, VersionFormat::WithDigits),
        Some("Linked with libpipewire 1.2.7".to_owned())
    );

    let wireplumber = "\
wireplumber\n\
Compiled with libwireplumber 0.5.7\n\
Linked with libwireplumber 0.5.7\n";
    assert_eq!(
        parse_version_line(wireplumber, VersionFormat::WithDigits),
        Some("Linked with libwireplumber 0.5.7".to_owned())
    );

    let banner_only = "=====\n-----\nddcutil 2.1.4\n";
    assert_eq!(
        parse_version_line(banner_only, VersionFormat::FirstMeaningful),
        Some("ddcutil 2.1.4".to_owned())
    );
}

#[test]
fn is_unix_socket_rejects_regular_files_dirs_and_dangling_symlinks() {
    let tmp = tempdir().expect("tempdir");
    let sock_path = tmp.path().join("seatd.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock_path).expect("bind unix socket");
    assert!(is_unix_socket(&sock_path));

    let regular = tmp.path().join("regular");
    std::fs::write(&regular, "not a socket").expect("write file");
    assert!(!is_unix_socket(&regular));

    let dir = tmp.path().join("dir");
    std::fs::create_dir(&dir).expect("mkdir");
    assert!(!is_unix_socket(&dir));

    let dangling = tmp.path().join("dangling.sock");
    std::os::unix::fs::symlink(tmp.path().join("missing"), &dangling).expect("symlink");
    assert!(!is_unix_socket(&dangling));
}

pub(super) fn assert_names_in_summary_and_remediation(outcome: &ProbeOutcome, needles: &[&str]) {
    assert!(!outcome.status.is_healthy(), "expected non-OK outcome");
    let remediation = outcome
        .remediation
        .as_deref()
        .expect("non-OK outcome must have remediation");
    for needle in needles {
        assert!(
            outcome.summary.contains(needle),
            "summary {:?} should name {needle:?}",
            outcome.summary
        );
        assert!(
            remediation.contains(needle),
            "remediation {remediation:?} should name {needle:?}"
        );
    }
}

#[test]
fn screencast_non_ok_outcomes_name_each_missing_component() {
    let ok = classify_screencast(true, true);
    assert_eq!(ok.status, DiagnosticStatus::Ok);

    let missing_portal = classify_screencast(true, false);
    assert_eq!(missing_portal.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&missing_portal, &["xdg-desktop-portal"]);
    assert!(
        !missing_portal
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("PipeWire")
    );

    let missing_pw = classify_screencast(false, true);
    assert_eq!(missing_pw.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&missing_pw, &["PipeWire"]);
    assert!(
        !missing_pw
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("xdg-desktop-portal")
    );

    let missing_both = classify_screencast(false, false);
    assert_eq!(missing_both.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&missing_both, &["PipeWire", "xdg-desktop-portal"]);
}

#[test]
fn helpers_non_ok_outcomes_name_every_missing_binary() {
    let ok = classify_helpers(OPTIONAL_HELPERS, &[], OPTIONAL_HELPERS.len());
    assert_eq!(ok.status, DiagnosticStatus::Ok);

    let partial = classify_helpers(
        &["wl-copy", "wl-paste", "slurp", "wf-recorder"],
        &["grim"],
        OPTIONAL_HELPERS.len(),
    );
    assert_eq!(partial.status, DiagnosticStatus::Degraded);
    assert!(partial.summary.contains("4/5"), "{}", partial.summary);
    assert_names_in_summary_and_remediation(&partial, &["grim"]);

    let multi = classify_helpers(
        &["wl-copy", "wl-paste"],
        &["grim", "slurp", "wf-recorder"],
        OPTIONAL_HELPERS.len(),
    );
    assert_eq!(multi.status, DiagnosticStatus::Degraded);
    assert!(multi.summary.contains("2/5"), "{}", multi.summary);
    assert_names_in_summary_and_remediation(&multi, &["grim", "slurp", "wf-recorder"]);

    let none = classify_helpers(&[], OPTIONAL_HELPERS, OPTIONAL_HELPERS.len());
    assert_eq!(none.status, DiagnosticStatus::Missing);
    assert_names_in_summary_and_remediation(&none, OPTIONAL_HELPERS);
}

#[test]
fn pipewire_and_wireplumber_non_ok_outcomes_name_missing_components() {
    let no_socket = pipewire_socket_only_outcome(false, None);
    assert_eq!(no_socket.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&no_socket, &["PipeWire"]);

    let dump_failed = classify_pw_dump_result(Err("boom".to_owned()), true, None);
    assert_eq!(dump_failed.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&dump_failed, &["PipeWire", "pw-dump"]);

    let daemon_down = classify_pw_dump_result(Err("boom".to_owned()), false, None);
    assert_eq!(daemon_down.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&daemon_down, &["PipeWire"]);

    let bad_json = classify_pw_dump_result(Ok("not-json".to_owned()), true, None);
    assert_eq!(bad_json.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&bad_json, &["PipeWire", "pw-dump"]);

    let no_nodes = classify_pw_dump_result(Ok("[]".to_owned()), true, None);
    assert_eq!(no_nodes.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&no_nodes, &["WirePlumber"]);

    let wp_no_pulse = classify_wireplumber(true, false, None, None);
    assert_eq!(wp_no_pulse.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&wp_no_pulse, &["PulseAudio", "pulse/native"]);

    let wp_down_with_pulse = classify_wireplumber(false, true, None, None);
    assert_eq!(wp_down_with_pulse.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&wp_down_with_pulse, &["WirePlumber"]);

    let wp_down_no_pulse = classify_wireplumber(false, false, None, None);
    assert_eq!(wp_down_no_pulse.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&wp_down_no_pulse, &["WirePlumber", "pulse/native"]);
}

#[test]
fn portal_and_polkit_non_ok_outcomes_name_missing_components() {
    let portal_missing = classify_session_portal("xdg-desktop-portal", false, Ok(false));
    assert_eq!(portal_missing.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&portal_missing, &["xdg-desktop-portal"]);
    assert!(portal_missing.summary.contains("not installed"));

    let kylver_missing = classify_kylver_portal(false, false, false);
    assert_eq!(kylver_missing.status, DiagnosticStatus::Missing);
    assert_names_in_summary_and_remediation(&kylver_missing, &["xdg-desktop-portal-kylver"]);

    let kylver_picker_only = classify_kylver_portal(false, false, true);
    assert_eq!(kylver_picker_only.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&kylver_picker_only, &["xdg-desktop-portal-kylver"]);

    let polkit_no_helper = classify_polkit(Ok(true), false, Some(true), None);
    assert_eq!(polkit_no_helper.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&polkit_no_helper, &["polkit-agent-helper-1"]);

    let polkit_no_agent = classify_polkit(Ok(true), true, Some(false), None);
    assert_eq!(polkit_no_agent.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&polkit_no_agent, &["polkit agent"]);

    let polkit_both = classify_polkit(Ok(true), false, Some(false), None);
    assert_eq!(polkit_both.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(
        &polkit_both,
        &["polkit-agent-helper-1", "polkit agent"],
    );

    let polkit_down_no_helper = classify_polkit(Ok(false), false, None, None);
    assert_eq!(polkit_down_no_helper.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(
        &polkit_down_no_helper,
        &["polkitd", "polkit-agent-helper-1"],
    );
}

#[test]
fn bluez_and_gpu_non_ok_outcomes_name_missing_components() {
    let bt_soft = classify_bluez(
        Some(1),
        Some(RfkillBluetoothFlags {
            soft_blocked: true,
            hard_blocked: false,
        }),
        String::new(),
    );
    assert_eq!(bt_soft.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&bt_soft, &["Bluetooth"]);
    assert!(bt_soft.summary.contains("soft-blocked"));
    assert!(
        bt_soft
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("rfkill")
    );

    let bt_hard = classify_bluez(
        Some(1),
        Some(RfkillBluetoothFlags {
            soft_blocked: false,
            hard_blocked: true,
        }),
        String::new(),
    );
    assert_eq!(bt_hard.status, DiagnosticStatus::Degraded);
    assert!(bt_hard.summary.contains("hard-blocked"));
    assert!(
        bt_hard
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("hardware")
    );

    let tmp = tempdir().expect("tempdir");
    let opts = DiagnosticsOptions {
        dri_dir: tmp.path().join("dri"),
        vulkan_icd_dirs: vec![tmp.path().join("icd.d")],
        vk_icd_filenames: None,
        ..DiagnosticsOptions::from_env()
    };
    let (status, summary, _, remediation) = collect_gpu_vulkan_summary(&opts);
    assert_eq!(status, DiagnosticStatus::Missing);
    assert!(summary.contains("/dev/dri"), "{summary}");
    assert!(remediation.expect("remediation").contains("/dev/dri"));

    std::fs::create_dir_all(&opts.dri_dir).expect("mkdir dri");
    std::fs::write(opts.dri_dir.join("renderD128"), "").expect("write renderD128");
    let (status, summary, _, remediation) = collect_gpu_vulkan_summary(&opts);
    assert_eq!(status, DiagnosticStatus::Degraded);
    assert!(summary.contains("Vulkan ICD"), "{summary}");
    assert!(remediation.expect("remediation").contains("Vulkan ICD"));
}

#[test]
fn all_probe_timeout_hints_name_their_component() {
    let opts = std::sync::Arc::new(DiagnosticsOptions::from_env().with_shell_state(true, None));
    let expected: &[(&str, &[&str])] = &[
        ("audio.pipewire", &["PipeWire"]),
        ("audio.wireplumber", &["WirePlumber"]),
        ("audio.rtkit", &["RTKit", "org.freedesktop.RealtimeKit1"]),
        ("network.manager", &["NetworkManager"]),
        ("bluetooth.bluez", &["BlueZ"]),
        ("portal.desktop", &["xdg-desktop-portal"]),
        ("portal.kylver", &["xdg-desktop-portal-kylver"]),
        ("portal.screencast", &["PipeWire", "xdg-desktop-portal"]),
        ("auth.polkit", &["Polkit"]),
        ("session.manager", &["systemd-logind", "seatd"]),
        ("power.upower", &["UPower"]),
        ("power.profiles", &["power-profiles-daemon", "tuned-ppd"]),
        ("display.brightness", &["backlight", "ddcutil"]),
        ("display.gpu_vulkan", &["/dev/dri", "vulkaninfo"]),
        ("display.xwayland", &["Xwayland"]),
        ("helpers.clipboard_screenshot", OPTIONAL_HELPERS),
        ("shell.connection", &["kylver-shell"]),
    ];
    let probes = build_probes(opts);
    assert_eq!(probes.len(), expected.len());
    for (probe, (id, needles)) in probes.iter().zip(expected) {
        assert_eq!(probe.spec.id, *id);
        for needle in *needles {
            assert!(
                probe.spec.timeout_hint.contains(needle),
                "timeout_hint for {id} ({:?}) should name {needle:?}",
                probe.spec.timeout_hint
            );
        }
    }
}
