// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_settings::host::{
    DesktopPermissionAction, DesktopWidgetAuditEntry, DesktopWidgetCatalogEntry,
    DesktopWidgetPermissionRule, DesktopWidgetPlacementSummary, DesktopWidgetsSnapshot,
};
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::collect_search_results;
use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, SettingsPage, SettingsState, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::ThemeOverride;

fn sample_catalog() -> Vec<DesktopWidgetCatalogEntry> {
    vec![
        DesktopWidgetCatalogEntry {
            id: "kylver.tide".to_owned(),
            name: "Tide".to_owned(),
            version: "1.0.0".to_owned(),
            description: "Frameless local clock with a slowly shifting mesh dial".to_owned(),
            source: "Bundled".to_owned(),
            overrides_bundled: false,
            missing_permissions: Vec::new(),
        },
        DesktopWidgetCatalogEntry {
            id: "kylver.desktop-monitor".to_owned(),
            name: "CPU Monitor".to_owned(),
            version: "1.0.0".to_owned(),
            description: "60-second CPU history".to_owned(),
            source: "Bundled".to_owned(),
            overrides_bundled: false,
            missing_permissions: vec!["service:system.cpu".to_owned()],
        },
    ]
}

fn sample_placements() -> Vec<DesktopWidgetPlacementSummary> {
    vec![
        DesktopWidgetPlacementSummary {
            id: "tide-1".to_owned(),
            plugin: "kylver.tide".to_owned(),
            output: "HDMI-1".to_owned(),
            workspace: "all".to_owned(),
            z: 10,
            requested_opacity: 1.0,
            effective_opacity: 0.7,
            requested_size: [320.0, 320.0],
            effective_size: [280.0, 280.0],
            interactive: true,
            enabled: true,
            private: false,
            parked: true,
            parked_reason: Some("OutputDisconnected".to_owned()),
            health_status: "healthy".to_owned(),
            last_error: None,
        },
        DesktopWidgetPlacementSummary {
            id: "monitor-1".to_owned(),
            plugin: "kylver.desktop-monitor".to_owned(),
            output: "DP-1".to_owned(),
            workspace: "all".to_owned(),
            z: 11,
            requested_opacity: 1.0,
            effective_opacity: 1.0,
            requested_size: [320.0, 140.0],
            effective_size: [320.0, 140.0],
            interactive: true,
            enabled: true,
            private: false,
            parked: false,
            parked_reason: None,
            health_status: "quarantined".to_owned(),
            last_error: Some("3 faults in 30s".to_owned()),
        },
    ]
}

fn populated_host() -> Arc<InMemorySettingsHost> {
    let host = Arc::new(InMemorySettingsHost::new());
    host.set_desktop_widgets_snapshot(DesktopWidgetsSnapshot {
        available: true,
        enabled: true,
        pause_animations: false,
        plane_mode: "accelerated".to_owned(),
        editing: false,
        primary_output: Some("DP-1".to_owned()),
        catalog: sample_catalog(),
        placements: sample_placements(),
        permission_rules: vec![DesktopWidgetPermissionRule {
            placement_id: "monitor-1".to_owned(),
            rule_id: "system.cpu".to_owned(),
            decision: "pending".to_owned(),
            grant_revision: 0,
            origin: "Bundled".to_owned(),
            detail: "Read service snapshot `system.cpu`".to_owned(),
        }],
        audit_entries: vec![DesktopWidgetAuditEntry {
            placement_id: "monitor-1".to_owned(),
            rule_id: "system.cpu".to_owned(),
            outcome: "Allowed".to_owned(),
            timing_ms: 4,
            byte_count: 128,
        }],
        error: None,
    });
    host
}

#[test]
fn desktop_widgets_search_hits_cover_controls_and_placements() {
    let host = populated_host();
    let state = SettingsState::new(host, SettingsPage::Appearance);

    for (needle, expected_id) in [
        (
            "pause desktop animations",
            "desktop-widgets-pause-animations",
        ),
        ("edit desktop widgets", "desktop-widgets-edit"),
        ("desktop widget permissions", "desktop-widgets-permissions"),
        ("add desktop widget", "desktop-widgets-add"),
        ("TIDE", "desktop-widget-tide-1"),
        ("tide-1", "desktop-widget-tide-1"),
    ] {
        let hits = collect_search_results(&state, &SearchQuery::parse(needle));
        assert!(
            hits.iter().any(|h| h.id == expected_id),
            "expected search hit `{expected_id}` for `{needle}`, got: {hits:?}"
        );
    }
}

#[test]
fn desktop_widgets_actions_route_exclusively_through_host() {
    let host = populated_host();
    let mut state = SettingsState::new(host.clone(), SettingsPage::Appearance);

    state.set_desktop_animations_paused(true);
    assert!(state.desktop_widgets.snapshot.pause_animations);

    state.move_desktop_widget_to_current_output("tide-1");
    assert!(!state.desktop_widgets.snapshot.placements[0].parked);
    assert_eq!(state.desktop_widgets.snapshot.placements[0].output, "DP-1");

    state.retry_desktop_widget("monitor-1");
    assert_eq!(
        state.desktop_widgets.snapshot.placements[1].health_status,
        "healthy"
    );

    state.set_desktop_widget_permission("monitor-1", "system.cpu", DesktopPermissionAction::Grant);
    assert_eq!(
        state.desktop_widgets.snapshot.permission_rules[0].decision,
        "granted"
    );
    state.set_desktop_widget_permission("monitor-1", "system.cpu", DesktopPermissionAction::Deny);
    assert_eq!(
        state.desktop_widgets.snapshot.permission_rules[0].decision,
        "denied"
    );
    state.set_desktop_widget_permission("monitor-1", "system.cpu", DesktopPermissionAction::Revoke);
    assert_eq!(
        state.desktop_widgets.snapshot.permission_rules[0].decision,
        "revoked"
    );

    let recorded = host.desktop_widget_commands();
    assert!(recorded.iter().any(|(a, _)| a == "set-pause-animations"));
    assert!(recorded.iter().any(|(a, _)| a == "move-to-output"));
    assert!(recorded.iter().any(|(a, _)| a == "retry"));
    assert!(recorded.iter().any(|(a, _)| a == "grant"));
    assert!(recorded.iter().any(|(a, _)| a == "deny"));
    assert!(recorded.iter().any(|(a, _)| a == "revoke"));

    state.draft_edits.insert(
        kylver_settings::state::IMPORT_DRAFT_KEY.to_owned(),
        rune::TextEdit::new(r#"{"version":1,"id":"tide-2"}"#),
    );
    state.preview_import_desktop_widget();
    assert!(state.import_preview_matches_draft());
    state.draft_edits.insert(
        kylver_settings::state::IMPORT_DRAFT_KEY.to_owned(),
        rune::TextEdit::new(r#"{"version":1,"id":"tide-3"}"#),
    );
    assert!(!state.import_preview_matches_draft());
    state.preview_import_desktop_widget();
    state.confirm_import_desktop_widget();
    assert!(
        !state
            .draft_edits
            .contains_key(kylver_settings::state::IMPORT_DRAFT_KEY)
    );
    assert!(!state.desktop_widgets.ui.import_open);
}

#[test]
fn desktop_widgets_renders_across_widths_roundness_and_subview_states() {
    let empty_host = Arc::new(InMemorySettingsHost::new());
    let empty_state = SettingsState::new(empty_host, SettingsPage::Appearance);
    let mut rt = CpuPanelRuntime::new(
        "org.kylver.Settings.desktop-empty",
        empty_state,
        view,
        (1200.0, 760.0),
        1.0,
    )
    .expect("create empty desktop widgets panel");
    let glass = rt.inspect_state(|s| s.glass_spec());
    let _ = rt.step_frame(0.016, glass).expect("render empty state");

    let host = populated_host();
    for (w, h) in [
        (1440.0, 940.0),
        (1200.0, 760.0),
        (860.0, 640.0),
        (620.0, 560.0),
    ] {
        let mut state = SettingsState::new(host.clone(), SettingsPage::Appearance);
        state.desktop_widgets.ui.catalog_open = true;
        let mut panel = CpuPanelRuntime::new(
            format!("org.kylver.Settings.desktop-widgets-{w}x{h}"),
            state,
            view,
            (w, h),
            1.0,
        )
        .expect("create desktop widgets panel");
        for roundness in [0.0_f32, 0.6, 1.0, 2.0] {
            host.patch_theme(&ThemeOverride {
                roundness: Some(roundness),
                ..ThemeOverride::default()
            })
            .expect("patch roundness");
            let _ = panel.update_state(|s, _tx| {
                s.refresh_from_host();
                true
            });
            let glass = panel.inspect_state(|s| s.glass_spec());
            let _ = panel
                .step_frame(0.016, glass)
                .expect("render populated state");
        }
    }

    let mut perm_state = SettingsState::new(host, SettingsPage::Appearance);
    perm_state.desktop_widgets.ui.permissions_open = true;
    perm_state.desktop_widgets.ui.import_open = true;
    let mut perm_panel = CpuPanelRuntime::new(
        "org.kylver.Settings.desktop-widgets-perms",
        perm_state,
        view,
        (860.0, 640.0),
        1.0,
    )
    .expect("create permissions panel");
    let glass = perm_panel.inspect_state(|s| s.glass_spec());
    let _ = perm_panel
        .step_frame(0.016, glass)
        .expect("render permissions and import subview");
}
