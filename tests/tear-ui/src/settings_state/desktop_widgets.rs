// SPDX-License-Identifier: MIT

use kylver_settings::host::{
    DesktopPermissionAction, DesktopWidgetAuditEntry, DesktopWidgetCatalogEntry,
    DesktopWidgetPermissionRule, DesktopWidgetPlacementSummary, DesktopWidgetsSnapshot,
};
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::collect_search_results;
use kylver_settings::state::IMPORT_DRAFT_KEY;
use kylver_settings::{KylverSettingsHost, SettingsPage, SettingsState};
use rune::TextEdit;
use tear_host::Failure;

use super::SettingsApp;

const INVALID_PLUGIN_IDS: &[&str] = &[
    "",
    ".",
    "..",
    ".hidden",
    "trailing.",
    "a..b",
    "a/b",
    "a\\b",
    "bad id",
];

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

pub(super) fn populated_snapshot() -> DesktopWidgetsSnapshot {
    DesktopWidgetsSnapshot {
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
    }
}

fn permission_action_from_u8(action: u8) -> DesktopPermissionAction {
    match action % 3 {
        0 => DesktopPermissionAction::Grant,
        1 => DesktopPermissionAction::Deny,
        _ => DesktopPermissionAction::Revoke,
    }
}

fn check_opacity_range(opacity: f32) -> bool {
    opacity.is_finite() && (0.0..=1.0).contains(&opacity)
}

fn import_rejection_ok(s: &SettingsState, expected_draft: &str) -> bool {
    let ui = &s.desktop_widgets.ui;
    ui.import_open
        && ui.import_preview.is_none()
        && ui.import_preview_json.is_none()
        && s.save_error
            .as_deref()
            .is_some_and(|e| e.contains("changed"))
        && s.current_import_draft_text() == expected_draft
}

fn import_cleared_ok(s: &SettingsState) -> bool {
    let ui = &s.desktop_widgets.ui;
    !ui.import_open
        && ui.import_preview.is_none()
        && ui.import_preview_json.is_none()
        && ui.import_draft.text.is_empty()
        && !s.draft_edits.contains_key(IMPORT_DRAFT_KEY)
        && s.save_error.is_none()
}

pub(super) fn check_desktop_widgets_state(s: &SettingsState) -> Result<(), Failure> {
    if s.desktop_widgets.ui.import_preview_json.is_some()
        && s.desktop_widgets.ui.import_preview.is_none()
    {
        return Err(Failure::assert(
            "dw-import-preview-consistent",
            "import_preview_json set without import_preview text",
        ));
    }
    for p in &s.desktop_widgets.snapshot.placements {
        if !check_opacity_range(p.requested_opacity) || !check_opacity_range(p.effective_opacity) {
            return Err(Failure::assert(
                "dw-opacity-range",
                format!(
                    "placement `{}` has invalid opacity ({}, {})",
                    p.id, p.requested_opacity, p.effective_opacity
                ),
            ));
        }
    }
    Ok(())
}

impl SettingsApp {
    fn set_dw_err(&mut self, name: &str, msg: impl Into<String>) {
        self.invariant_err = Some((name.to_owned(), msg.into()));
    }

    pub(super) fn dw_seed_fixture(&mut self) {
        self.host.set_desktop_widgets_snapshot(populated_snapshot());
        self.update(|s| {
            s.refresh_desktop_widgets();
        });
        let count = self
            .rt
            .inspect_state(|s| s.desktop_widgets.snapshot.placements.len());
        if count != 2 {
            self.set_dw_err(
                "dw-seed-count",
                format!("expected 2 placements after seed, got {count}"),
            );
        }
    }

    pub(super) fn dw_toggle_catalog(&mut self) {
        let before = self.rt.inspect_state(|s| s.desktop_widgets.ui.catalog_open);
        self.update(|s| {
            s.desktop_widgets.ui.permissions_open = false;
            s.desktop_widgets.ui.catalog_open = !before;
            s.refresh_desktop_widgets();
        });
        let after = self.rt.inspect_state(|s| s.desktop_widgets.ui.catalog_open);
        if after == before {
            self.set_dw_err("dw-toggle-catalog", "catalog_open did not toggle");
        }
    }

    pub(super) fn dw_toggle_permissions(&mut self) {
        self.update(|s| {
            s.navigate_to(SettingsPage::Appearance);
            s.search_query.clear();
            s.desktop_widgets.ui.permissions_open = !s.desktop_widgets.ui.permissions_open;
            s.refresh_desktop_widgets();
        });
        if self
            .rt
            .inspect_state(|s| s.desktop_widgets.ui.permissions_open)
        {
            self.check_rendered_revoke_buttons();
        }
    }

    pub(super) fn dw_set_pause_animations(&mut self, paused: bool) {
        self.update(|s| s.set_desktop_animations_paused(paused));
        let host_val = self.host.desktop_widgets_snapshot().pause_animations;
        let state_val = self
            .rt
            .inspect_state(|s| s.desktop_widgets.snapshot.pause_animations);
        if host_val != paused || state_val != paused {
            self.set_dw_err(
                "dw-pause-animations",
                format!(
                    "expected pause_animations={paused}, got host={host_val} state={state_val}"
                ),
            );
        }
    }

    pub(super) fn dw_add_widget(&mut self, plugin_id: &str) {
        self.update(|s| {
            s.desktop_widgets.ui.catalog_open = true;
            s.add_desktop_widget(plugin_id);
        });
        let (catalog_open, has_plugin) = self.rt.inspect_state(|s| {
            (
                s.desktop_widgets.ui.catalog_open,
                s.desktop_widgets
                    .snapshot
                    .placements
                    .iter()
                    .any(|p| p.plugin == plugin_id),
            )
        });
        if catalog_open || !has_plugin {
            self.set_dw_err(
                "dw-add-widget",
                format!(
                    "add `{plugin_id}` left catalog_open={catalog_open}, has_plugin={has_plugin}"
                ),
            );
        }
    }

    pub(super) fn dw_set_enabled(&mut self, placement_id: &str, enabled: bool) {
        let existed = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .any(|p| p.id == placement_id)
        });
        self.update(|s| s.set_desktop_widget_enabled(placement_id, enabled));
        let ok = self.rt.inspect_state(|s| {
            let entry = s
                .desktop_widgets
                .snapshot
                .placements
                .iter()
                .find(|p| p.id == placement_id);
            if existed {
                entry.is_some_and(|p| p.enabled == enabled) && s.save_error.is_none()
            } else {
                entry.is_none() && s.save_error.is_some()
            }
        });
        if !ok {
            self.set_dw_err(
                "dw-set-enabled",
                format!(
                    "unexpected result toggling `{placement_id}` -> {enabled} (existed={existed})"
                ),
            );
        }
    }

    pub(super) fn dw_remove_widget(&mut self, placement_id: &str) {
        let existed = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .any(|p| p.id == placement_id)
        });
        self.update(|s| s.remove_desktop_widget(placement_id));
        let still_there = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .any(|p| p.id == placement_id)
        });
        let has_err = self.rt.inspect_state(|s| s.save_error.is_some());
        let ok = !still_there && (existed != has_err);
        if !ok {
            self.set_dw_err(
                "dw-remove-widget",
                format!(
                    "remove `{placement_id}` inconsistent: existed={existed}, still_there={still_there}, has_err={has_err}"
                ),
            );
        }
    }

    pub(super) fn dw_move_to_output(&mut self, placement_id: &str) {
        let existed = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .any(|p| p.id == placement_id)
        });
        if !existed {
            return;
        }
        let target = self
            .rt
            .inspect_state(|s| s.desktop_widgets.snapshot.primary_output.clone())
            .unwrap_or_else(|| "primary".to_owned());
        self.update(|s| s.move_desktop_widget_to_current_output(placement_id));
        let ok = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .find(|p| p.id == placement_id)
                .is_some_and(|p| !p.parked && p.parked_reason.is_none() && p.output == target)
        });
        if !ok {
            self.set_dw_err(
                "dw-move-to-output",
                format!("placement `{placement_id}` did not unpark onto `{target}`"),
            );
        }
    }

    pub(super) fn dw_retry_widget(&mut self, placement_id: &str) {
        let existed = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .any(|p| p.id == placement_id)
        });
        if !existed {
            return;
        }
        self.update(|s| s.retry_desktop_widget(placement_id));
        let ok = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .placements
                .iter()
                .find(|p| p.id == placement_id)
                .is_some_and(|p| p.health_status == "healthy" && p.last_error.is_none())
        });
        if !ok {
            self.set_dw_err(
                "dw-retry-widget",
                format!("retry did not restore `{placement_id}` to healthy"),
            );
        }
    }

    pub(super) fn dw_set_permission(&mut self, placement_id: &str, rule_id: &str, action: u8) {
        if !self.has_permission_rule(placement_id, rule_id) {
            return;
        }
        let act = permission_action_from_u8(action);
        let rev_before = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .permission_rules
                .iter()
                .find(|r| r.placement_id == placement_id && r.rule_id == rule_id)
                .map(|r| r.grant_revision)
        });
        self.update(|s| {
            s.navigate_to(SettingsPage::Appearance);
            s.search_query.clear();
            s.desktop_widgets.ui.permissions_open = true;
            s.set_desktop_widget_permission(placement_id, rule_id, act);
        });
        let after = self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .permission_rules
                .iter()
                .find(|r| r.placement_id == placement_id && r.rule_id == rule_id)
                .map(|r| (r.decision.clone(), r.grant_revision))
        });
        let Some((decision, rev_after)) = after else {
            self.set_dw_err("dw-perm-missing", "permission rule vanished after update");
            return;
        };
        if decision != act.decision_label() || rev_before.is_some_and(|b| rev_after <= b) {
            self.set_dw_err(
                "dw-perm-transition",
                format!(
                    "expected decision={} with rev>{rev_before:?}, got {decision} rev={rev_after}",
                    act.decision_label()
                ),
            );
            return;
        }
        self.check_rendered_revoke_buttons();
    }

    fn has_permission_rule(&mut self, placement_id: &str, rule_id: &str) -> bool {
        self.rt.inspect_state(|s| {
            s.desktop_widgets
                .snapshot
                .permission_rules
                .iter()
                .any(|r| r.placement_id == placement_id && r.rule_id == rule_id)
        })
    }

    fn check_rendered_revoke_buttons(&mut self) {
        let rules = self
            .rt
            .inspect_state(|s| s.desktop_widgets.snapshot.permission_rules.clone());
        if rules.is_empty() {
            return;
        }
        let glass = self.rt.inspect_state(|s| s.glass_spec());
        if let Err(err) = self.rt.step_frame(0.016, glass) {
            self.set_dw_err("dw-perm-render", format!("step_frame failed: {err}"));
            return;
        }
        for rule in &rules {
            let key = format!("desktop-perm-revoke-{}-{}", rule.placement_id, rule.rule_id);
            let expected_disabled = rule.decision != "granted";
            let found = self
                .rt
                .runtime()
                .elements()
                .iter()
                .find(|el| !el.exiting && el.key.as_deref() == Some(key.as_str()))
                .map(|el| el.disabled);
            if found != Some(expected_disabled) {
                self.set_dw_err(
                    "dw-revoke-disabled-mismatch",
                    format!(
                        "rule `{key}` decision=`{}` expected disabled={expected_disabled}, got {found:?}",
                        rule.decision
                    ),
                );
                return;
            }
        }
    }

    pub(super) fn dw_import_divergence_and_clear(&mut self) {
        let first = r#"{"version":1,"id":"tide-a"}"#;
        let second = r#"{"version":1,"id":"tide-b"}"#;
        self.update(|s| {
            s.desktop_widgets.ui.import_open = true;
            s.draft_edits
                .insert(IMPORT_DRAFT_KEY.to_owned(), TextEdit::new(first));
            s.preview_import_desktop_widget();
        });
        if !self.rt.inspect_state(|s| s.import_preview_matches_draft()) {
            self.set_dw_err(
                "dw-import-preview",
                "preview did not match draft after preview",
            );
            return;
        }
        self.update(|s| {
            s.draft_edits
                .insert(IMPORT_DRAFT_KEY.to_owned(), TextEdit::new(second));
            s.confirm_import_desktop_widget();
        });
        if !self.rt.inspect_state(|s| import_rejection_ok(s, second)) {
            self.set_dw_err(
                "dw-import-divergence-not-rejected",
                "confirm after draft divergence did not reject and clear preview",
            );
            return;
        }
        self.update(|s| {
            s.preview_import_desktop_widget();
            s.confirm_import_desktop_widget();
        });
        if !self.rt.inspect_state(|s| import_cleared_ok(s)) {
            self.set_dw_err(
                "dw-import-not-cleared",
                "successful confirm did not clear import draft and preview state",
            );
        }
    }

    pub(super) fn dw_invalid_plugin_ids(&mut self) {
        let opens_before = self.host.recorded_editor_opens().len();
        for bad_id in INVALID_PLUGIN_IDS {
            self.update(|s| {
                s.save_error = None;
                s.open_desktop_widget_source(bad_id);
            });
            let rejected = self.rt.inspect_state(|s| {
                s.save_error
                    .as_deref()
                    .is_some_and(|e| e.contains("Invalid desktop widget plugin ID"))
            });
            if !rejected {
                self.set_dw_err(
                    "dw-invalid-plugin-id-accepted",
                    format!("plugin ID `{bad_id}` was not rejected"),
                );
                return;
            }
        }
        let opens_after = self.host.recorded_editor_opens().len();
        if opens_after != opens_before {
            self.set_dw_err(
                "dw-invalid-plugin-id-opened",
                format!(
                    "invalid plugin IDs triggered {opens_after} editor opens (was {opens_before})"
                ),
            );
        }
    }

    pub(super) fn dw_search_routes(&mut self) {
        let mut probe = SettingsState::new(self.host.clone(), SettingsPage::Appearance);
        probe.desktop_widgets.snapshot = populated_snapshot();
        let cases = [
            ("PAUSE animations", "desktop-widgets-pause-animations"),
            ("edit widgets", "desktop-widgets-edit"),
            ("desktop permissions", "desktop-widgets-permissions"),
            ("desktop widget add", "desktop-widgets-add"),
            ("export settings", "desktop-widgets-import-export"),
            ("TIDE", "desktop-widget-tide-1"),
            ("hdmi-1 tide", "desktop-widget-tide-1"),
            ("monitor quarantined", "desktop-widget-monitor-1"),
        ];
        for (raw, expected_id) in cases {
            let query = SearchQuery::parse(raw);
            probe.search_query.replace_text(raw);
            if !probe.matching_pages().contains(&SettingsPage::Appearance) {
                self.set_dw_err(
                    "dw-search-page-missing",
                    format!("query `{raw}` did not reveal Appearance page"),
                );
                return;
            }
            let hits = collect_search_results(&probe, &query);
            if !hits.iter().any(|h| h.id == expected_id) {
                self.set_dw_err(
                    "dw-search-hit-missing",
                    format!("query `{raw}` missed expected hit `{expected_id}`"),
                );
                return;
            }
        }
    }
}
