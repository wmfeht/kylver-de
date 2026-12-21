// SPDX-License-Identifier: MIT

use kylver_tokens::{MonitorIdentity, MonitorKey, MonitorSelector, WorkspaceSwitchingMode};

use super::*;
use crate::monitor_identity::{
    SELECTOR_RANK_CONNECTOR, SELECTOR_RANK_EDID_HASH, SELECTOR_RANK_EDID_ID,
    SELECTOR_RANK_MST_PATH, guard_empty_edid, monitor_selector_matches,
    monitor_selector_specificity, resolve_monitor_keys,
};

fn edid_identity(
    connector: &str,
    pnp: &str,
    product: u16,
    serial: &str,
    hash: u64,
    mst_path: Option<&str>,
) -> MonitorIdentity {
    MonitorIdentity {
        pnp_id: pnp.to_owned(),
        product_code: Some(product),
        serial: serial.to_owned(),
        manufacture_week: Some(12),
        manufacture_year: Some(2024),
        edid_hash: Some(hash),
        mst_path: mst_path.map(ToOwned::to_owned),
        connector_name: connector.to_owned(),
        edid_valid: true,
    }
}

fn two_monitor_state() -> (CompositorState, OutputId, OutputId) {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out1 = OutputId(1);
    let out2 = OutputId(2);
    let out2_spec = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1);
    let _ = reduce(&mut state, Action::OutputAdded(out2_spec));
    let _ = reduce(
        &mut state,
        Action::SetOutputMonitorIdentity {
            output: out1,
            identity: Box::new(edid_identity(
                "DP-1",
                "DEL",
                0x1001,
                "SN-A",
                0xAAA1,
                Some("mst-1"),
            )),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetOutputMonitorIdentity {
            output: out2,
            identity: Box::new(edid_identity(
                "DP-2",
                "GSM",
                0x2002,
                "SN-B",
                0xBBB2,
                Some("mst-2"),
            )),
        },
    );
    (state, out1, out2)
}

#[test]
fn monitor_key_cascade_uniqueness_gating_and_empty_edid_guard() {
    let unique_a = edid_identity("DP-1", "DEL", 1, "AAA", 0x11, Some("mst-1"));
    let unique_b = edid_identity("DP-2", "DEL", 1, "BBB", 0x22, Some("mst-2"));
    let keys = resolve_monitor_keys(&[unique_a.clone(), unique_b]);
    assert!(matches!(keys[0], MonitorKey::EdidIdentifier(_)));
    assert!(matches!(keys[1], MonitorKey::EdidIdentifier(_)));
    assert_ne!(keys[0], keys[1]);

    // Identical EDID identifiers & hashes demote both monitors to unique MST paths.
    let dup_1 = edid_identity("DP-1", "DEL", 1, "DUP", 0x99, Some("mst-a"));
    let dup_2 = edid_identity("DP-2", "DEL", 1, "DUP", 0x99, Some("mst-b"));
    let dup_keys = resolve_monitor_keys(&[dup_1, dup_2]);
    assert_eq!(dup_keys[0], MonitorKey::MstPath("mst-a".to_owned()));
    assert_eq!(dup_keys[1], MonitorKey::MstPath("mst-b".to_owned()));

    // Missing/shared MST path demotes all the way to connector name.
    let conn_1 = edid_identity("DP-1", "DEL", 1, "DUP", 0x99, Some("shared"));
    let conn_2 = edid_identity("DP-2", "DEL", 1, "DUP", 0x99, Some("shared"));
    let conn_keys = resolve_monitor_keys(&[conn_1, conn_2]);
    assert_eq!(conn_keys[0], MonitorKey::ConnectorName("DP-1".to_owned()));
    assert_eq!(conn_keys[1], MonitorKey::ConnectorName("DP-2".to_owned()));

    // Transient empty EDID on the same connector preserves prior valid EDID.
    let glitch = MonitorIdentity::connector_only("DP-1");
    let guarded = guard_empty_edid(Some(&unique_a), glitch);
    assert!(guarded.edid_valid);
    assert_eq!(guarded.serial, "AAA");

    // Selector specificity ranks EDID > hash > MST > connector.
    let edid_sel = MonitorSelector {
        pnp_id: Some("DEL".to_owned()),
        serial: Some("AAA".to_owned()),
        ..MonitorSelector::default()
    };
    let hash_sel = MonitorSelector {
        edid_hash: Some(0x11),
        ..MonitorSelector::default()
    };
    let mst_sel = MonitorSelector {
        mst_path: Some("mst-1".to_owned()),
        ..MonitorSelector::default()
    };
    let conn_sel = MonitorSelector::by_connector("DP-1");
    assert!(monitor_selector_matches(&edid_sel, &unique_a, None));
    assert_eq!(
        monitor_selector_specificity(&edid_sel, &unique_a, None),
        Some(SELECTOR_RANK_EDID_ID)
    );
    assert_eq!(
        monitor_selector_specificity(&hash_sel, &unique_a, None),
        Some(SELECTOR_RANK_EDID_HASH)
    );
    assert_eq!(
        monitor_selector_specificity(&mst_sel, &unique_a, None),
        Some(SELECTOR_RANK_MST_PATH)
    );
    assert_eq!(
        monitor_selector_specificity(&conn_sel, &unique_a, None),
        Some(SELECTOR_RANK_CONNECTOR)
    );
}

#[test]
fn independent_vs_linked_switching_and_per_monitor_layout_cycling() {
    let (mut state, out1, out2) = two_monitor_state();
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                "kylver.master".to_owned(),
                "kylver.dwindle".to_owned(),
                "kylver.scroll".to_owned(),
            ],
            default_layout: "kylver.master".to_owned(),
        },
    );

    // Independent mode: switching out2 does not change out1.
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: out2,
            workspace: 3,
        },
    );
    assert_eq!(state.output(out1).expect("out1").active_workspace, 1);
    assert_eq!(state.output(out2).expect("out2").active_workspace, 3);

    // Enabling Linked mode snaps all monitors to focused monitor's active index (out1 = 1).
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceSwitching(WorkspaceSwitchingMode::Linked),
    );
    assert_eq!(state.workspace_switching(), WorkspaceSwitchingMode::Linked);
    assert_eq!(state.output(out1).expect("out1").active_workspace, 1);
    assert_eq!(state.output(out2).expect("out2").active_workspace, 1);

    // Switching workspace in Linked mode moves both monitors simultaneously.
    let _ = reduce(&mut state, Action::SwitchWorkspace(4));
    assert_eq!(state.output(out1).expect("out1").active_workspace, 4);
    assert_eq!(state.output(out2).expect("out2").active_workspace, 4);

    // Layout cycling stays strictly per-monitor even in Linked mode.
    let _ = reduce(
        &mut state,
        Action::CycleWorkspaceLayoutOnOutput { output: out2 },
    );
    assert_eq!(state.workspace_layout_id_on(out1, 4), "kylver.master");
    assert_eq!(state.workspace_layout_id_on(out2, 4), "kylver.dwindle");

    // Previous workspace in Linked mode moves both monitors back to 1.
    let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_eq!(state.output(out1).expect("out1").active_workspace, 1);
    assert_eq!(state.output(out2).expect("out2").active_workspace, 1);
}

#[test]
fn model_a_disconnect_reconnect_bookmarks_wipe_and_linked_sync() {
    let (mut state, out1, out2) = two_monitor_state();
    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let w_keep = state.allocate_window_id();
    let w_wipe = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_keep });
    let _ = reduce(&mut state, Action::WindowAdded { id: w_wipe });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w_keep,
            rect: Rect::new(1920.0 + 128.0, 72.0, 640.0, 360.0),
        },
    );

    // Disconnect out2 -> both merge into (out1, 3) with return-home bookmarks.
    let _ = reduce(&mut state, Action::OutputRemoved { id: out2 });
    assert_eq!(state.output_for_window(w_keep), Some(out1));
    assert_eq!(state.window(w_keep).expect("w_keep").workspace, 3);
    assert!(state.return_home_bookmarks().contains_key(&w_keep));
    assert!(state.return_home_bookmarks().contains_key(&w_wipe));

    // User move wipes bookmark on w_wipe.
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let _ = reduce(&mut state, Action::FocusWindow { id: w_wipe });
    let _ = reduce(&mut state, Action::MoveFocusedToWorkspace(2));
    assert!(!state.return_home_bookmarks().contains_key(&w_wipe));
    assert!(state.return_home_bookmarks().contains_key(&w_keep));

    // Enable Linked mode and switch out1 to WS 4 before reconnecting out2 at larger size.
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceSwitching(WorkspaceSwitchingMode::Linked),
    );
    let _ = reduce(&mut state, Action::SwitchWorkspace(4));

    let out2_re = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 2560.0, 1440.0), 1);
    let _ = reduce(&mut state, Action::OutputAdded(out2_re));
    let _ = reduce(
        &mut state,
        Action::SetOutputMonitorIdentity {
            output: out2,
            identity: Box::new(edid_identity(
                "DP-2",
                "GSM",
                0x2002,
                "SN-B",
                0xBBB2,
                Some("mst-2"),
            )),
        },
    );

    // w_keep returns to (out2, 3) with proportionally scaled floating rect; w_wipe stays on out1.
    assert_eq!(state.output_for_window(w_keep), Some(out2));
    assert_eq!(state.window(w_keep).expect("w_keep").workspace, 3);
    assert_eq!(state.output_for_window(w_wipe), Some(out1));
    let restored = state
        .window(w_keep)
        .expect("w_keep")
        .floating_rect
        .expect("rect");
    assert!((restored.x - (1920.0 + 256.0)).abs() <= 1.0, "{restored:?}");
    assert!((restored.y - 144.0).abs() <= 1.0, "{restored:?}");
    assert!((restored.width - 1280.0).abs() <= 1.0, "{restored:?}");
    assert!((restored.height - 720.0).abs() <= 1.0, "{restored:?}");

    // Linked mode displays out1's active index (4) on reconnected out2 immediately.
    assert_eq!(state.output(out2).expect("out2").active_workspace, 4);
}

#[test]
fn clamshell_disable_reenable_and_zero_output_limbo_preserve_ownership() {
    let (mut state, out1, out2) = two_monitor_state();
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    // Clamshell close: logically disable out1 -> w1 migrates to (out2, 1) with bookmark.
    let mut out1_disabled = state.output(out1).expect("out1").clone();
    out1_disabled.enabled = false;
    let _ = reduce(&mut state, Action::OutputUpdated(out1_disabled));
    assert_eq!(state.output_for_window(w1), Some(out2));
    assert_eq!(state.window(w1).expect("w1").workspace, 1);
    assert!(state.return_home_bookmarks().contains_key(&w1));

    // Re-open lid: out1 re-enables -> w1 returns to (out1, 1).
    let mut out1_enabled = state.output(out1).expect("out1").clone();
    out1_enabled.enabled = true;
    let _ = reduce(&mut state, Action::OutputUpdated(out1_enabled));
    assert_eq!(state.output_for_window(w1), Some(out1));
    assert_eq!(state.window(w1).expect("w1").workspace, 1);

    // Zero-output limbo: remove both monitors, then reconnect out2 and out1.
    let _ = reduce(&mut state, Action::OutputRemoved { id: out2 });
    let _ = reduce(&mut state, Action::OutputRemoved { id: out1 });
    assert!(state.is_zero_output_limbo());
    assert_eq!(state.windows.len(), 2);

    let re1 = make_output(1, "DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1);
    let _ = reduce(&mut state, Action::OutputAdded(re1));
    let _ = reduce(
        &mut state,
        Action::SetOutputMonitorIdentity {
            output: out1,
            identity: Box::new(edid_identity(
                "DP-1",
                "DEL",
                0x1001,
                "SN-A",
                0xAAA1,
                Some("mst-1"),
            )),
        },
    );
    assert!(!state.is_zero_output_limbo());
    assert_eq!(state.output_for_window(w1), Some(out1));
    assert_eq!(state.window(w1).expect("w1").workspace, 1);
}

#[test]
fn overview_groups_by_workspace_with_focused_monitor_first_and_badges() {
    let (mut state, out1, out2) = two_monitor_state();
    // Place w1 on (out1, 1), w2 on (out2, 1).
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    // Focus out1 and open overview -> within WS 1 section, w1 (DP-1) appears before w2 (DP-2).
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = reduce(&mut state, Action::OpenOverview);
    let ws1_idx = state
        .overview()
        .sections
        .iter()
        .position(|s| {
            matches!(
                s.kind,
                crate::overview::OverviewSectionKind::Workspace { workspace: 1, .. }
            )
        })
        .expect("WS 1 section");
    let ws1_cards: Vec<_> = state
        .overview()
        .cards
        .iter()
        .filter(|c| c.section_idx == ws1_idx)
        .collect();
    let order: Vec<WindowId> = ws1_cards.iter().filter_map(|c| c.window_id()).collect();
    assert_eq!(order, vec![w1, w2]);
    let badges: Vec<Option<&str>> = ws1_cards
        .iter()
        .map(|c| c.origin_badge.as_deref())
        .collect();
    assert_eq!(badges, vec![Some("WS 1 · output-1"), Some("WS 1 · DP-2")]);

    // Confirming w2 switches focus to out2; Pulling w2 from out2 to out1 moves it to out1.
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert_eq!(state.focused_output(), out1);
    assert_eq!(state.output_for_window(w2), Some(out1));
    assert_eq!(state.window(w2).expect("w2").workspace, 1);
}
