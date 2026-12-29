// SPDX-License-Identifier: MIT

use super::*;

fn sample_check(
    id: &str,
    requirement: DiagnosticRequirement,
    status: DiagnosticStatus,
) -> DiagnosticCheck {
    DiagnosticCheck {
        id: id.to_owned(),
        category: "audio".to_owned(),
        name: id.to_owned(),
        requirement,
        status,
        version: Some("1.2.3".to_owned()),
        summary: "sample summary".to_owned(),
        detail: None,
        remediation: None,
        duration_ms: 12,
    }
}

#[test]
fn diagnostics_enums_serialize_kebab_case_and_round_trip() {
    assert_wire_string(DiagnosticRequirement::Required, "required");
    assert_wire_string(DiagnosticRequirement::Optional, "optional");
    assert_wire_string(DiagnosticStatus::Ok, "ok");
    assert_wire_string(DiagnosticStatus::Degraded, "degraded");
    assert_wire_string(DiagnosticStatus::NotRunning, "not-running");
    assert_wire_string(DiagnosticStatus::Missing, "missing");
    assert_wire_string(DiagnosticStatus::TimedOut, "timed-out");
    assert_wire_string(DiagnosticRunOutcome::Clean, "clean");
    assert_wire_string(DiagnosticRunOutcome::Issues, "issues");
    assert_wire_string(DiagnosticRunOutcome::Partial, "partial");

    let report = DiagnosticReport::from_checks(
        vec![
            sample_check("a", DiagnosticRequirement::Required, DiagnosticStatus::Ok),
            sample_check(
                "b",
                DiagnosticRequirement::Optional,
                DiagnosticStatus::Missing,
            ),
            sample_check(
                "c",
                DiagnosticRequirement::Optional,
                DiagnosticStatus::TimedOut,
            ),
        ],
        1804,
    );
    assert_round_trip(&report);
    assert_round_trip(&ControlRequest::Diagnostics);
}

#[test]
fn diagnostics_report_distinguishes_clean_issues_and_partial() {
    let clean = DiagnosticReport::from_checks(
        vec![sample_check(
            "audio.pipewire",
            DiagnosticRequirement::Required,
            DiagnosticStatus::Ok,
        )],
        42,
    );
    assert_eq!(clean.outcome, DiagnosticRunOutcome::Clean);
    assert!(clean.is_clean());
    assert!(!clean.is_partial());
    assert!(clean.summary_line().contains("Clean run"));

    let issues = DiagnosticReport::from_checks(
        vec![
            sample_check(
                "audio.pipewire",
                DiagnosticRequirement::Required,
                DiagnosticStatus::Ok,
            ),
            sample_check(
                "bluetooth.bluez",
                DiagnosticRequirement::Optional,
                DiagnosticStatus::NotRunning,
            ),
        ],
        110,
    );
    assert_eq!(issues.outcome, DiagnosticRunOutcome::Issues);
    assert!(!issues.is_clean());
    assert!(!issues.is_partial());
    assert_eq!(issues.counts().required_issues, 0);
    assert_eq!(issues.counts().optional_issues, 1);

    let partial = DiagnosticReport::from_checks(
        vec![
            sample_check(
                "audio.pipewire",
                DiagnosticRequirement::Required,
                DiagnosticStatus::Ok,
            ),
            sample_check(
                "network.manager",
                DiagnosticRequirement::Optional,
                DiagnosticStatus::TimedOut,
            ),
        ],
        1801,
    );
    assert_eq!(partial.outcome, DiagnosticRunOutcome::Partial);
    assert!(partial.is_partial());
    assert!(partial.summary_line().contains("Partial run"));
    assert!(partial.summary_line().contains("1 timed out"));
}

#[test]
fn sanitize_redacts_home_user_ssid_mac_and_ips() {
    let ctx = RedactionContext {
        home_dir: Some("/home/alice".to_owned()),
        username: Some("alice".to_owned()),
    };
    let raw = "config=/home/alice/.config/kylver user=alice other=/Users/bob/file \
               SSID: \"HomeFiber 5G\", mac=AA:BB:CC:DD:EE:FF alt=11-22-33-44-55-66 \
               ip4=192.168.1.42 ip6=fe80::1a2b:3c4d:5e6f ver=1.2.3 time=12:34:56";
    let safe = sanitize_diagnostic_text(raw, &ctx);

    assert!(safe.contains("~/.config/kylver"), "safe={safe}");
    assert!(!safe.contains("alice"), "safe={safe}");
    assert!(!safe.contains("/Users/bob"), "safe={safe}");
    assert!(!safe.contains("HomeFiber 5G"), "safe={safe}");
    assert!(!safe.contains("AA:BB:CC:DD:EE:FF"), "safe={safe}");
    assert!(!safe.contains("11-22-33-44-55-66"), "safe={safe}");
    assert!(!safe.contains("192.168.1.42"), "safe={safe}");
    assert!(!safe.contains("fe80::1a2b:3c4d:5e6f"), "safe={safe}");
    assert!(safe.contains("[SSID]"), "safe={safe}");
    assert!(safe.contains("[MAC]"), "safe={safe}");
    assert!(safe.contains("[IP]"), "safe={safe}");
    assert!(safe.contains("ver=1.2.3"), "safe={safe}");
    assert!(safe.contains("time=12:34:56"), "safe={safe}");
}

#[test]
fn sanitize_preserves_rust_paths_handles_bssid_and_home_boundaries() {
    let ctx = RedactionContext {
        home_dir: Some("/home/alice".to_owned()),
        username: Some("alice".to_owned()),
    };
    let raw = "std::fs systemd::dbus foo::bar crate::diagnostics \
               loopback=::1 link=fe80::1%wlan0 bracket=[::1]:8080 \
               bssid=AA:BB:CC:DD:EE:FF ssid=MyWifi, other=/home/alice2/file \
               mine=/home/alice/.config/kylver";
    let safe = sanitize_diagnostic_text(raw, &ctx);

    for intact in [
        "std::fs",
        "systemd::dbus",
        "foo::bar",
        "crate::diagnostics",
        "bssid=[MAC]",
        "ssid=[SSID]",
        "loopback=[IP]",
        "link=[IP]%wlan0",
        "bracket=[[IP]]:8080",
        "other=/home/[USER]/file",
        "mine=~/.config/kylver",
    ] {
        assert!(safe.contains(intact), "expected `{intact}` in `{safe}`");
    }
    assert!(!safe.contains("~2"), "safe={safe}");
    assert!(!safe.contains("bssid=[SSID]"), "safe={safe}");
    assert!(!safe.contains("MyWifi"), "safe={safe}");
    assert!(!safe.contains("AA:BB:CC:DD:EE:FF"), "safe={safe}");
}

#[test]
fn markdown_export_includes_status_hints_and_redacts_details() {
    let ctx = RedactionContext {
        home_dir: Some("/home/alice".to_owned()),
        username: Some("alice".to_owned()),
    };
    let mut check = sample_check(
        "network.manager",
        DiagnosticRequirement::Optional,
        DiagnosticStatus::TimedOut,
    );
    check.name = "NetworkManager".to_owned();
    check.detail = Some("socket=/home/alice/nm.sock ip=10.0.0.9".to_owned());
    check.remediation = Some("Start NetworkManager via your service manager.".to_owned());
    let report = DiagnosticReport::from_checks(vec![check], 1800);

    let md = report.to_sanitized_markdown(&ctx);
    assert!(md.contains("## Kylver Diagnostics"));
    assert!(md.contains("Partial run"));
    assert!(md.contains("Timed out"));
    assert!(md.contains("~/nm.sock"));
    assert!(md.contains("[IP]"));
    assert!(!md.contains("alice"));
    assert!(!md.contains("10.0.0.9"));
    assert!(md.contains("Start NetworkManager via your service manager."));
}
