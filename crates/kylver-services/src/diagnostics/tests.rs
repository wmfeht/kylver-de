// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{DiagnosticRequirement, DiagnosticRunOutcome, DiagnosticStatus};
use tempfile::tempdir;

use super::checks::{
    collect_gpu_vulkan_summary, is_unix_socket, parse_pw_dump_audio,
    parse_rfkill_bluetooth_summary, resolve_polkit_helper,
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
