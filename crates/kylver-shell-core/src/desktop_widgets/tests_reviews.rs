// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::Rect;
use kylver_luau::ManifestSource;
use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopThemeSnapshot, DesktopWidgetInstance,
};
use kylver_luau::ext_manifest::{ArgSchema, IpcReceiveRule};
use tempfile::TempDir;

use super::config::save_config_atomic;
use super::coordinator_types::LiveWidgetInstance;
use super::*;

const MINIMAL_WIDGET_LUA: &str = "return { init = function() return {}, {} end, subscriptions = function() return {} end, update = function(m) return m, {} end, view = function() return { kind = \"scene\", key = \"root\", box = { 0, 0, 100, 100 }, children = {} } end }";

fn test_output(id: &str, ws: &str) -> LogicalOutput {
    LogicalOutput {
        identity: id.to_owned(),
        connector: id.to_owned(),
        is_primary: true,
        mirror_source: None,
        usable_rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
        active_workspace: ws.to_owned(),
    }
}

fn test_widget(id: &str, output: &str) -> DesktopWidgetPlacement {
    DesktopWidgetPlacement {
        id: id.to_owned(),
        plugin: "local.test".to_owned(),
        output: output.to_owned(),
        workspace: "all".to_owned(),
        anchor: ConfigAnchor::TopLeft,
        offset: [40.0, 40.0],
        size: [200.0, 120.0],
        z: 10,
        opacity: 1.0,
        interactive: true,
        enabled: true,
        private: true,
        settings: BTreeMap::new(),
    }
}

fn test_context() -> DesktopContext {
    DesktopContext {
        clock: DesktopClock {
            unix_s: 1_798_828_976,
            time: "18:42".to_owned(),
            weekday: "Friday".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some("UTC".to_owned()),
        },
        theme: DesktopThemeSnapshot::from_snapshot(
            &kylver_tokens::ThemeStore::default().snapshot(),
        ),
        settings: BTreeMap::new(),
        bounds: [0.0, 0.0, 200.0, 120.0],
        scale: 1.0,
        locale: "en-US".to_owned(),
        permissions: BTreeMap::new(),
        snapshots: BTreeMap::new(),
    }
}

fn mount_test_instance(id: &str) -> LiveWidgetInstance {
    let bundle =
        DesktopModuleBundle::compile_from_source("local.test", MINIMAL_WIDGET_LUA).expect("bundle");
    let (inst, _) = DesktopWidgetInstance::mount(id, bundle, test_context(), 100).expect("mount");
    let scene = inst.scene().clone();
    let mut rule_fingerprints = BTreeMap::new();
    rule_fingerprints.insert("set-units".to_owned(), "sha256:normalized-fp-1".to_owned());
    LiveWidgetInstance {
        placement_id: id.to_owned(),
        plugin_id: "local.test".to_owned(),
        output_identity: "DP-1".to_owned(),
        generation: 1,
        source: ManifestSource::Bundled,
        package_digest: "pkg-digest-v1".to_owned(),
        permissions_fingerprint: "perm-v1".to_owned(),
        rule_fingerprints,
        inbound_rules: vec![IpcReceiveRule {
            id: "set-units".to_owned(),
            action: "set-units".to_owned(),
            callers: vec!["kylverctl".to_owned()],
            args: vec![ArgSchema::Enum {
                values: vec!["short".to_owned(), "long".to_owned()],
            }],
            reason: String::new(),
        }],
        instance: inst,
        last_safe_scene: scene,
        health: WidgetHealthRecord::default(),
        fading_out: false,
        needs_fresh_snapshot: false,
    }
}

fn coord_with_widget(cfg_path: Option<std::path::PathBuf>) -> (DesktopWidgetCoordinator, String) {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(test_widget("w1", "DP-1"));
    let digest = cfg_path
        .as_deref()
        .map(|p| save_config_atomic(p, &cfg).expect("save"))
        .unwrap_or_default();
    let mut coord = DesktopWidgetCoordinator::new(
        false,
        cfg,
        digest.clone(),
        CoordinatorPaths {
            config_path: cfg_path,
            grants_path: None,
            bundled_dir: None,
            user_dir: None,
        },
    );
    coord.update_outputs(vec![test_output("DP-1", "1")]);
    coord.insert_live_instance_for_test(mount_test_instance("w1"));
    (coord, digest)
}

#[test]
fn reducer_guards_nan_opacity_empty_workspace_drag_escape_and_resize_snap() {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(test_widget("a", "DP-1"));
    let mut inactive = test_widget("b", "DP-1");
    inactive.workspace = "2".to_owned();
    inactive.offset = [250.0, 40.0];
    cfg.widgets.push(inactive);
    let state = PlacementEditorState::new(cfg, "base".to_owned());
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::UpdateOutputs(vec![test_output("DP-1", "1")]),
    );
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::EnterEditor);
    assert!(state.neighbor_rects("a", "DP-1").is_empty());

    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::SetOpacity {
            id: "a".to_owned(),
            opacity: f32::NAN,
        },
    );
    assert!(state.last_error.is_some());
    assert_eq!(state.draft_config.widgets[0].opacity, 1.0);

    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::SetWorkspace {
            id: "a".to_owned(),
            workspace: "   ".to_owned(),
        },
    );
    assert!(state.last_error.is_some());

    // No-op drag click must not push onto undo stack.
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Resize {
                start_size: [200.0, 120.0],
                min_size: [150.0, 100.0],
            },
            pointer: [240.0, 160.0],
        },
    );
    assert!(state.undo_stack.is_empty());
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::UpdateDrag {
            pointer: [140.0, 100.0],
            alt_held: false,
        },
    );
    assert_eq!(state.draft_config.widgets[0].size, [150.0, 100.0]);
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::Escape);
    assert_eq!(state.draft_config.widgets[0].size, [200.0, 120.0]);
    assert!(state.redo_stack.is_empty());
}

#[test]
fn reducer_defers_grant_teardown_until_save_succeeded() {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(test_widget("a", "DP-1"));
    let state = PlacementEditorState::new(cfg, "d1".to_owned());
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::EnterEditor);
    let (state, rm_effects) = reduce_placement_editor(
        state,
        PlacementEditorAction::RemoveWidget { id: "a".to_owned() },
    );
    assert!(
        !rm_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. }))
    );
    let (canceled, _) = reduce_placement_editor(state.clone(), PlacementEditorAction::Cancel);
    assert_eq!(canceled.live_config.widgets.len(), 1);

    let (_, save_effects) = reduce_placement_editor(
        state,
        PlacementEditorAction::SaveSucceeded {
            saved_digest: "d2".to_owned(),
        },
    );
    assert!(save_effects.iter().any(|e| matches!(
        e,
        PlacementEditorEffect::RemoveGrantsForPlacement { placement_id } if placement_id == "a"
    )));
    assert!(
        save_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RecomputeLayout))
    );
}

#[test]
fn coordinator_grant_fingerprint_unlock_restore_and_inbound_delivery() {
    let (mut coord, _) = coord_with_widget(None);
    let grant_args = vec!["w1".to_owned(), "set-units".to_owned()];
    let bad_args = vec!["w1".to_owned(), "nonexistent".to_owned()];
    assert!(
        coord
            .handle_control_command(ControlCommand {
                target: "desktop-widgets",
                action: "grant",
                args: &bad_args,
                now_ms: 100,
                peer_authenticated: true,
            })
            .is_err()
    );
    coord
        .handle_control_command(ControlCommand {
            target: "desktop-widgets",
            action: "grant",
            args: &grant_args,
            now_ms: 100,
            peer_authenticated: true,
        })
        .expect("grant");
    assert_eq!(
        coord
            .grant_record_for_test("w1", "set-units")
            .expect("grant record")
            .normalized_rule_fingerprint,
        "sha256:normalized-fp-1"
    );

    let call_args = vec!["short".to_owned()];
    assert!(
        coord
            .handle_control_command(ControlCommand {
                target: "desktop.w1",
                action: "set-units",
                args: &call_args,
                now_ms: 500,
                peer_authenticated: false,
            })
            .is_err()
    );
    coord
        .handle_control_command(ControlCommand {
            target: "desktop.w1",
            action: "set-units",
            args: &call_args,
            now_ms: 500,
            peer_authenticated: true,
        })
        .expect("inbound accepted");
    assert_eq!(coord.queued_len_for_test("w1"), Some(1));

    coord.set_locked(true);
    coord.set_locked(false);
    assert!(coord.needs_fresh_snapshot_for_test("w1"));
    assert!(coord.has_inbound_action_for_test("w1", "set-units"));
}

#[test]
fn coordinator_import_replace_and_submit_draft_conflict() {
    let dir = TempDir::new().expect("tempdir");
    let cfg_path = dir.path().join(DESKTOP_WIDGETS_CONFIG_FILE);
    let (mut coord, _) = coord_with_widget(Some(cfg_path.clone()));

    let mut replacement = test_widget("w1", "DP-1");
    replacement.opacity = 0.6;
    let export_json = serde_json::to_string(&sanitize_for_export(&replacement)).expect("json");
    let import_args = vec![export_json, "confirm".to_owned()];
    let res = coord
        .handle_control_command(ControlCommand {
            target: "desktop-widgets",
            action: "import",
            args: &import_args,
            now_ms: 200,
            peer_authenticated: true,
        })
        .expect("confirmed import replace");
    assert_eq!(res["replaced"], true);

    let mut external = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    let mut ext_w = test_widget("w1", "DP-1");
    ext_w.opacity = 0.2;
    external.widgets.push(ext_w);
    save_config_atomic(&cfg_path, &external).expect("external write");

    let mut draft = external.clone();
    draft.widgets[0].opacity = 0.9;
    let draft_json = serde_json::to_string(&draft).expect("draft json");
    assert!(
        coord
            .handle_control_command(ControlCommand {
                target: "desktop-widgets",
                action: "submit-draft",
                args: std::slice::from_ref(&draft_json),
                now_ms: 300,
                peer_authenticated: true,
            })
            .is_err()
    );
    let keep_args = vec![draft_json, "keep_draft".to_owned()];
    assert!(
        coord
            .handle_control_command(ControlCommand {
                target: "desktop-widgets",
                action: "submit-draft",
                args: &keep_args,
                now_ms: 301,
                peer_authenticated: true,
            })
            .is_ok()
    );
}

#[test]
fn coordinator_swap_stops_on_package_digest_change_and_reports_mount_failure() {
    let (mut coord, _) = coord_with_widget(None);
    let bad_bundle =
        DesktopModuleBundle::compile_from_source("local.test", "return {}").expect("compile");
    let outcome = coord.swap_candidate_generation(
        SwapCandidate {
            placement_id: "w1",
            bundle: bad_bundle,
            new_source: ManifestSource::Bundled,
            new_package_digest: "pkg-digest-v2",
            new_permissions_fingerprint: "perm-v1",
        },
        test_context(),
        400,
    );
    assert!(matches!(
        outcome,
        SwapOutcome::StoppedTrustChangedMountFailed { .. }
    ));
}

#[test]
fn replace_widget_same_plugin_revokes_grants_on_save_and_guards_non_finite_drag() {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(test_widget("a", "DP-1"));
    let state = PlacementEditorState::new(cfg, "d1".to_owned());
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::EnterEditor);

    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [40.0, 40.0],
            },
            pointer: [f32::NAN, 10.0],
        },
    );
    assert!(state.active_gesture.is_none());
    assert!(state.undo_stack.is_empty());

    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [40.0, 40.0],
            },
            pointer: [50.0, 50.0],
        },
    );
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::UpdateDrag {
            pointer: [f32::INFINITY, 60.0],
            alt_held: false,
        },
    );
    assert_eq!(state.draft_config.widgets[0].offset, [40.0, 40.0]);
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::Escape);

    let mut same_plugin = test_widget("a", "DP-1");
    same_plugin.opacity = 0.4;
    let (state, _) =
        reduce_placement_editor(state, PlacementEditorAction::ReplaceWidget(same_plugin));
    let (_, effects) = reduce_placement_editor(
        state,
        PlacementEditorAction::SaveSucceeded {
            saved_digest: "d2".to_owned(),
        },
    );
    assert!(effects.iter().any(|e| matches!(
        e,
        PlacementEditorEffect::RemoveGrantsForPlacement { placement_id } if placement_id == "a"
    )));
}

#[test]
fn submit_draft_rejects_removed_external_config_unless_keep_draft() {
    let dir = TempDir::new().expect("tempdir");
    let cfg_path = dir.path().join(DESKTOP_WIDGETS_CONFIG_FILE);
    let (mut coord, _) = coord_with_widget(Some(cfg_path.clone()));
    std::fs::remove_file(&cfg_path).expect("remove config");

    let mut draft = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    draft.widgets.push(test_widget("w1", "DP-1"));
    let draft_json = serde_json::to_string(&draft).expect("draft json");
    assert!(
        coord
            .handle_control_command(ControlCommand {
                target: "desktop-widgets",
                action: "submit-draft",
                args: std::slice::from_ref(&draft_json),
                now_ms: 500,
                peer_authenticated: true,
            })
            .is_err()
    );
    let keep_args = vec![draft_json, "keep_draft".to_owned()];
    assert!(
        coord
            .handle_control_command(ControlCommand {
                target: "desktop-widgets",
                action: "submit-draft",
                args: &keep_args,
                now_ms: 501,
                peer_authenticated: true,
            })
            .is_ok()
    );
}

#[test]
fn undo_after_replace_widget_skips_grant_revocation_on_save() {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(test_widget("a", "DP-1"));
    let state = PlacementEditorState::new(cfg, "d1".to_owned());
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::EnterEditor);

    let mut replaced = test_widget("a", "DP-1");
    replaced.opacity = 0.4;
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::ReplaceWidget(replaced));
    assert!(state.replaced_ids.contains("a"));

    let (undone, _) = reduce_placement_editor(state, PlacementEditorAction::Undo);
    assert!(!undone.replaced_ids.contains("a"));
    assert_eq!(undone.draft_config.widgets[0].opacity, 1.0);

    let (_, save_undone_effects) = reduce_placement_editor(
        undone.clone(),
        PlacementEditorAction::SaveSucceeded {
            saved_digest: "d2".to_owned(),
        },
    );
    assert!(
        !save_undone_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. }))
    );

    let (redone, _) = reduce_placement_editor(undone, PlacementEditorAction::Redo);
    assert!(redone.replaced_ids.contains("a"));
    let (_, save_redone_effects) = reduce_placement_editor(
        redone,
        PlacementEditorAction::SaveSucceeded {
            saved_digest: "d3".to_owned(),
        },
    );
    assert!(save_redone_effects.iter().any(|e| matches!(
        e,
        PlacementEditorEffect::RemoveGrantsForPlacement { placement_id } if placement_id == "a"
    )));
}

#[test]
fn escape_during_drag_preserves_redo_stack() {
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    cfg.widgets.push(test_widget("a", "DP-1"));
    let state = PlacementEditorState::new(cfg, "d1".to_owned());
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::EnterEditor);
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::SetOffset {
            id: "a".to_owned(),
            offset: [120.0, 80.0],
        },
    );
    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::Undo);
    assert_eq!(state.draft_config.widgets[0].offset, [40.0, 40.0]);
    assert_eq!(state.redo_stack.len(), 1);
    let expected_redo = state.redo_stack.clone();

    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [40.0, 40.0],
            },
            pointer: [50.0, 50.0],
        },
    );
    let (state, _) = reduce_placement_editor(
        state,
        PlacementEditorAction::UpdateDrag {
            pointer: [90.0, 70.0],
            alt_held: true,
        },
    );
    assert_eq!(state.draft_config.widgets[0].offset, [80.0, 60.0]);

    let (state, _) = reduce_placement_editor(state, PlacementEditorAction::Escape);
    assert_eq!(state.draft_config.widgets[0].offset, [40.0, 40.0]);
    assert!(state.undo_stack.is_empty());
    assert_eq!(state.redo_stack, expected_redo);

    let (redone, _) = reduce_placement_editor(state, PlacementEditorAction::Redo);
    assert_eq!(redone.draft_config.widgets[0].offset, [120.0, 80.0]);
}

#[test]
fn retry_placement_reregisters_granted_inbound_rules() {
    let (mut coord, _) = coord_with_widget(None);
    let grant_args = vec!["w1".to_owned(), "set-units".to_owned()];
    coord
        .handle_control_command(ControlCommand {
            target: "desktop-widgets",
            action: "grant",
            args: &grant_args,
            now_ms: 100,
            peer_authenticated: true,
        })
        .expect("grant");
    assert!(coord.has_inbound_action_for_test("w1", "set-units"));

    assert!(!coord.record_instance_fault("w1", "e1", 1_000));
    assert!(!coord.record_instance_fault("w1", "e2", 2_000));
    assert!(coord.record_instance_fault("w1", "e3", 3_000));
    assert!(!coord.has_inbound_action_for_test("w1", "set-units"));

    coord.set_locked(true);
    assert!(coord.retry_placement("w1"));
    assert!(!coord.has_inbound_action_for_test("w1", "set-units"));

    coord.set_locked(false);
    assert!(coord.has_inbound_action_for_test("w1", "set-units"));

    assert!(!coord.record_instance_fault("w1", "e4", 40_000));
    assert!(!coord.record_instance_fault("w1", "e5", 41_000));
    assert!(coord.record_instance_fault("w1", "e6", 42_000));
    assert!(!coord.has_inbound_action_for_test("w1", "set-units"));

    assert!(coord.retry_placement("w1"));
    assert!(coord.has_inbound_action_for_test("w1", "set-units"));
    let call_args = vec!["short".to_owned()];
    coord
        .handle_control_command(ControlCommand {
            target: "desktop.w1",
            action: "set-units",
            args: &call_args,
            now_ms: 50_000,
            peer_authenticated: true,
        })
        .expect("inbound accepted after retry");
}
