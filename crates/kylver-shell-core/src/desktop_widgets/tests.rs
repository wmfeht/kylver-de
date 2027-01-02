// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_core::Rect;
use kylver_luau::ext_manifest::{SettingFieldKind, SettingFieldSchema};
use tempfile::TempDir;

use super::*;

fn sample_output(identity: &str, primary: bool, mirror_source: Option<&str>) -> LogicalOutput {
    LogicalOutput {
        identity: identity.to_owned(),
        connector: identity.to_owned(),
        is_primary: primary,
        mirror_source: mirror_source.map(str::to_owned),
        usable_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        active_workspace: "1".to_owned(),
    }
}

fn sample_widget(id: &str, output: &str, z: i32) -> DesktopWidgetPlacement {
    DesktopWidgetPlacement {
        id: id.to_owned(),
        plugin: "local.tide".to_owned(),
        output: output.to_owned(),
        workspace: "all".to_owned(),
        anchor: ConfigAnchor::TopLeft,
        offset: [96.0, 90.0],
        size: [320.0, 320.0],
        z,
        opacity: 1.0,
        interactive: true,
        enabled: true,
        private: false,
        settings: BTreeMap::new(),
    }
}

#[test]
fn config_defaults_disabled_atomic_save_and_rejects_duplicates() {
    let dir = TempDir::new().expect("tempdir");
    let cfg_path = dir.path().join(DESKTOP_WIDGETS_CONFIG_FILE);

    let missing = load_config(&cfg_path).expect("missing loads default");
    assert!(!missing.exists);
    assert!(missing.config.enabled);
    assert!(missing.config.widgets.is_empty());
    assert_eq!(missing.config.version, 1);

    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    let mut w = sample_widget("tide-1", "primary", 10);
    w.settings.insert(
        "unknown_key".to_owned(),
        toml::Value::String("keep".to_owned()),
    );
    cfg.widgets.push(w);

    let digest = save_config_atomic(&cfg_path, &cfg).expect("save atomic");
    assert!(!digest.is_empty());

    let loaded = load_config(&cfg_path).expect("reload");
    assert!(loaded.exists);
    assert_eq!(loaded.digest, digest);
    assert_eq!(
        loaded.config.widgets[0].settings.get("unknown_key"),
        Some(&toml::Value::String("keep".to_owned()))
    );

    let schema = vec![SettingFieldSchema {
        key: "intensity".to_owned(),
        label: "Intensity".to_owned(),
        description: None,
        section: None,
        kind: SettingFieldKind::Float {
            min: Some(0.0),
            max: Some(1.0),
            step: Some(0.05),
            unit: None,
        },
    }];
    let filtered = filter_settings_for_luau(&loaded.config.widgets[0].settings, &schema);
    assert!(!filtered.contains_key("unknown_key"));

    let mut dup = cfg.clone();
    dup.widgets.push(sample_widget("tide-1", "primary", 11));
    assert!(matches!(
        validate_config(&dup),
        Err(DesktopWidgetConfigError::DuplicateId(_))
    ));
}

#[test]
fn safe_startup_override_checks_flag_and_env() {
    assert!(!is_desktop_widgets_disabled(false, None));
    assert!(!is_desktop_widgets_disabled(false, Some("0")));
    assert!(!is_desktop_widgets_disabled(false, Some("false")));
    assert!(is_desktop_widgets_disabled(false, Some("1")));
    assert!(is_desktop_widgets_disabled(false, Some("true")));
    assert!(is_desktop_widgets_disabled(true, None));
}

fn make_editor_state_with_a() -> PlacementEditorState {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(sample_widget("a", "primary", 10));
    let state = PlacementEditorState::new(cfg, "base".to_owned());
    let (next, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::UpdateOutputs(vec![sample_output("DP-1", true, None)]),
    );
    reduce_placement_editor(next, PlacementEditorAction::EnterEditor).0
}

#[test]
fn placement_reducer_covers_nudge_drag_snap_and_escape() {
    let (next, _) = reduce_placement_editor(
        make_editor_state_with_a(),
        PlacementEditorAction::Nudge {
            id: "a".to_owned(),
            dx: 1,
            dy: 0,
            shift: false,
        },
    );
    assert_eq!(next.draft_config.widgets[0].offset[0], 97.0);
    let (next, _) = reduce_placement_editor(
        next,
        PlacementEditorAction::Nudge {
            id: "a".to_owned(),
            dx: 0,
            dy: 1,
            shift: true,
        },
    );
    assert_eq!(next.draft_config.widgets[0].offset[1], 100.0);
    let (next, _) = reduce_placement_editor(
        next,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [97.0, 100.0],
            },
            pointer: [100.0, 100.0],
        },
    );
    let (next, _) = reduce_placement_editor(
        next,
        PlacementEditorAction::UpdateDrag {
            pointer: [7.0, 100.0],
            alt_held: false,
        },
    );
    assert_eq!(next.draft_config.widgets[0].offset[0], 0.0);
    assert!(!next.snap_guides.is_empty());
    let (next, _) = reduce_placement_editor(
        next,
        PlacementEditorAction::UpdateDrag {
            pointer: [7.0, 100.0],
            alt_held: true,
        },
    );
    assert!(next.snap_guides.is_empty());
    assert_eq!(next.draft_config.widgets[0].offset[0], 4.0);
    let (next, _) = reduce_placement_editor(next, PlacementEditorAction::Escape);
    assert!(next.editing && next.active_gesture.is_none());
    assert_eq!(next.draft_config.widgets[0].offset[0], 97.0);
}

#[test]
fn placement_reducer_covers_undo_redo_done_fail_cancel_and_duplicate() {
    let (next, _) = reduce_placement_editor(
        make_editor_state_with_a(),
        PlacementEditorAction::Nudge {
            id: "a".to_owned(),
            dx: 0,
            dy: 1,
            shift: true,
        },
    );
    let (next, _) = reduce_placement_editor(next, PlacementEditorAction::Undo);
    assert_eq!(next.draft_config.widgets[0].offset[1], 90.0);
    let (next, _) = reduce_placement_editor(next, PlacementEditorAction::Redo);
    assert_eq!(next.draft_config.widgets[0].offset[1], 100.0);
    let (next, effects) = reduce_placement_editor(next, PlacementEditorAction::Done);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::SaveConfig(_)))
    );
    let (next, _) = reduce_placement_editor(
        next,
        PlacementEditorAction::SaveFailed {
            error: "disk full".to_owned(),
        },
    );
    assert!(next.editing && next.last_error.as_deref() == Some("disk full"));
    let (next, effects) = reduce_placement_editor(next, PlacementEditorAction::Cancel);
    assert!(!next.editing);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RestoreLiveArrangement))
    );
    let (state, _) = reduce_placement_editor(next, PlacementEditorAction::EnterEditor);
    let (state, dup_effects) = reduce_placement_editor(
        state,
        PlacementEditorAction::DuplicateWidget {
            source_id: "a".to_owned(),
        },
    );
    assert_eq!(state.draft_config.widgets.len(), 2);
    assert!(
        dup_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::ZeroGrantsForPlacement { .. }))
    );
}

#[test]
fn layout_resolution_handles_mirrors_disconnected_workspace_and_caps() {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(sample_widget("on-primary", "primary", 1));
    cfg.widgets.push(sample_widget("on-mirror", "HDMI-2", 2));
    cfg.widgets.push(sample_widget("missing", "DP-99", 3));
    let mut ws = sample_widget("ws2", "DP-1", 4);
    ws.workspace = "2".to_owned();
    cfg.widgets.push(ws);

    let outputs = vec![
        sample_output("DP-1", true, None),
        sample_output("HDMI-2", false, Some("DP-1")),
    ];
    let summary = resolve_layout(&cfg, &outputs, 16, 32);
    assert_eq!(summary.active.len(), 1);
    assert_eq!(summary.active[0].id, "on-primary");
    assert_eq!(summary.parked.len(), 3);

    let mut capped = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    for i in 0..20 {
        capped
            .widgets
            .push(sample_widget(&format!("w{i}"), "DP-1", i));
    }
    let cap_summary = resolve_layout(&capped, &outputs, 16, 32);
    assert_eq!(cap_summary.active.len(), 16);
    assert!(
        cap_summary
            .parked
            .iter()
            .any(|p| matches!(p.reason, ParkReason::PerOutputCapExceeded { limit: 16 }))
    );
}

#[test]
fn external_conflict_prompt_reports_conflicting_ids_and_resolves() {
    let mut live = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    live.widgets.push(sample_widget("a", "primary", 1));
    let state = PlacementEditorState::new(live.clone(), "d1".to_owned());
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::EnterEditor);
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::SetOpacity {
            id: "a".to_owned(),
            opacity: 0.5,
        },
    );
    let mut external = live;
    external.widgets[0].opacity = 0.8;
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::ExternalConfigChanged {
            disk_digest: "d2".to_owned(),
            external_config: external,
        },
    );
    let prompt = state.conflict_prompt.as_ref().expect("conflict prompt");
    assert_eq!(prompt.conflicting_ids, vec!["a".to_owned()]);

    let (kept, _) = reduce_placement_editor(
        state.clone(),
        PlacementEditorAction::ResolveConflictKeepDraft,
    );
    assert!(kept.conflict_prompt.is_none());
    assert_eq!(kept.draft_config.widgets[0].opacity, 0.5);

    let (reloaded, _) =
        reduce_placement_editor(state, PlacementEditorAction::ResolveConflictReload);
    assert_eq!(reloaded.draft_config.widgets[0].opacity, 0.8);
}

#[test]
fn export_import_strips_local_fields_and_requires_replace_confirm() {
    let mut w = sample_widget("clock-1", "DP-1", 10);
    w.settings.insert(
        "asset_path".to_owned(),
        toml::Value::String("/home/user/secret.png".to_owned()),
    );
    w.settings.insert(
        "permissions".to_owned(),
        toml::Value::String("all".to_owned()),
    );
    w.settings.insert(
        "theme_mode".to_owned(),
        toml::Value::String("auto".to_owned()),
    );

    let export = sanitize_for_export(&w);
    assert!(!export.settings.contains_key("asset_path"));
    assert!(!export.settings.contains_key("permissions"));
    assert!(export.settings.contains_key("theme_mode"));

    let existing: BTreeSet<String> = ["clock-1".to_owned()].into_iter().collect();
    let preview = preview_import(&export, &existing).expect("preview");
    assert!(preview.replaces_existing_id);

    assert!(matches!(
        apply_import(&export, "primary", &existing, false),
        Err(ExportImportError::ConfirmationRequired(_))
    ));
    let imported = apply_import(&export, "primary", &existing, true).expect("confirmed");
    assert_eq!(imported.output, "primary");
    assert!(!imported.private);
}
