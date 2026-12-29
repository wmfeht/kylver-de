// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{
    DiagnosticCheck, DiagnosticReport, DiagnosticRequirement, DiagnosticRunOutcome,
    DiagnosticStatus,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{DiagnosticsRunState, SettingsPage, SettingsState};
use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

fn partial_report() -> DiagnosticReport {
    DiagnosticReport::from_checks(
        vec![
            DiagnosticCheck {
                id: "audio.pipewire".to_owned(),
                category: "audio".to_owned(),
                name: "PipeWire".to_owned(),
                requirement: DiagnosticRequirement::Required,
                status: DiagnosticStatus::Ok,
                version: Some("1.2.0".to_owned()),
                summary: "PipeWire reachable (1 sink(s), 1 source(s))".to_owned(),
                detail: None,
                remediation: None,
                duration_ms: 12,
            },
            DiagnosticCheck {
                id: "network.manager".to_owned(),
                category: "network".to_owned(),
                name: "NetworkManager".to_owned(),
                requirement: DiagnosticRequirement::Optional,
                status: DiagnosticStatus::TimedOut,
                version: None,
                summary: "NetworkManager did not respond within 1800 ms".to_owned(),
                detail: Some("ip=192.168.1.50 mac=AA:BB:CC:DD:EE:FF".to_owned()),
                remediation: Some("Check NetworkManager service health.".to_owned()),
                duration_ms: 1800,
            },
        ],
        1802,
    )
}

#[test]
fn diagnostics_start_sparse_and_copy_stays_disabled_until_report_exists() {
    let mem = Arc::new(InMemorySettingsHost::new());
    let host: Arc<dyn KylverSettingsHost> = mem.clone();
    let mut state = SettingsState::new(host, SettingsPage::System);

    assert_eq!(mem.diagnostics_run_calls(), 0);
    assert_eq!(*state.system_diagnostics_state(), DiagnosticsRunState::Idle);
    assert!(state.system_diagnostics_report().is_none());
    assert!(!state.copy_system_diagnostics_report());
    assert!(state.take_pending_clipboard_copy().is_none());
}

#[test]
fn running_diagnostics_populates_report_and_copies_sanitized_markdown() {
    let mem = Arc::new(InMemorySettingsHost::new());
    mem.set_diagnostics_report_override(Some(partial_report()));
    let host: Arc<dyn KylverSettingsHost> = mem.clone();
    let mut state = SettingsState::new(host, SettingsPage::System);

    state.run_system_diagnostics();
    assert_eq!(mem.diagnostics_run_calls(), 1);
    let report = state
        .system_diagnostics_report()
        .expect("report after running diagnostics");
    assert_eq!(report.outcome, DiagnosticRunOutcome::Partial);

    assert!(state.copy_system_diagnostics_report());
    assert!(state.is_system_diagnostics_report_copied());
    let copied = state
        .take_pending_clipboard_copy()
        .expect("markdown queued on clipboard");
    assert!(copied.contains("## Kylver Diagnostics"));
    assert!(copied.contains("Partial run"));
    assert!(copied.contains("[IP]"));
    assert!(copied.contains("[MAC]"));
    assert!(!copied.contains("192.168.1.50"));
    assert!(!copied.contains("AA:BB:CC:DD:EE:FF"));
}

#[test]
fn async_diagnostics_run_exposes_running_state_then_completes_on_poll() {
    let mem = Arc::new(InMemorySettingsHost::new());
    mem.set_diagnostics_report_override(Some(partial_report()));
    let host: Arc<dyn KylverSettingsHost> = mem;
    let mut state = SettingsState::new(host, SettingsPage::System);
    state.set_force_diagnostics_async(true);

    state.run_system_diagnostics();
    assert!(state.has_pending_diagnostics_run());
    assert!(!state.copy_system_diagnostics_report());

    let deadline = Instant::now() + Duration::from_secs(2);
    while state.has_pending_diagnostics_run() && Instant::now() < deadline {
        let _ = state.drain_diagnostics_completions();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state.has_pending_diagnostics_run());
    assert_eq!(
        state.system_diagnostics_report().map(|r| r.outcome),
        Some(DiagnosticRunOutcome::Partial)
    );
}

#[test]
fn headless_runtime_renders_idle_running_clean_and_partial_states() {
    for run_state in [
        DiagnosticsRunState::Idle,
        DiagnosticsRunState::Running,
        DiagnosticsRunState::Completed(DiagnosticReport::from_checks(
            vec![DiagnosticCheck {
                id: "audio.pipewire".to_owned(),
                category: "audio".to_owned(),
                name: "PipeWire".to_owned(),
                requirement: DiagnosticRequirement::Required,
                status: DiagnosticStatus::Ok,
                version: Some("1.2.0".to_owned()),
                summary: "PipeWire reachable".to_owned(),
                detail: None,
                remediation: None,
                duration_ms: 4,
            }],
            4,
        )),
        DiagnosticsRunState::Completed(partial_report()),
    ] {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::System);
        state.set_system_diagnostics_state(run_state);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime");
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step frame")
            .expect("frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
}

#[test]
fn search_matches_dependency_diagnostics_keywords() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let state = SettingsState::new(host, SettingsPage::System);
    for kw in [
        "diagnostics",
        "pipewire",
        "bluez",
        "polkit",
        "portal",
        "timed out",
        "copy report",
    ] {
        assert!(
            matches_query(&state, &SearchQuery::parse(kw)),
            "expected System diagnostics search to match `{kw}`"
        );
    }
}
