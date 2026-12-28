// SPDX-License-Identifier: MIT

use super::*;

mod focus_stress;
mod fractional_scale;
mod moving_state;
mod session;
mod snapshots;

fn layout_state(
    name: &str,
    theme_path: Option<PathBuf>,
    active_layout: Option<&str>,
) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("create Wayland display");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let state = KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        active_layout,
        ThemeStore::load_from_paths(None, theme_path),
    )
    .expect("init layout state");
    (display, state)
}

#[test]
fn set_layout_resolves_short_and_full_ids_and_rejects_unknown() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (_display, mut state) = layout_state(
        "kylver-state-set-layout-test",
        Some(tmp.path().join("theme.toml")),
        None,
    );

    // Full ID (case-insensitive / trimmed)
    let res = state
        .set_layout("  kylver.dwindle  ")
        .expect("set full dwindle id");
    assert_eq!(res, "kylver.dwindle");
    assert_eq!(state.core.active_layout_id(), "kylver.dwindle");

    // Direct switch back via short name ("master")
    let res = state.set_layout("master").expect("set short master id");
    assert_eq!(res, "kylver.master");
    assert_eq!(state.core.active_layout_id(), "kylver.master");

    // Short name ("scroll") with uppercase to verify case-insensitive matching
    let res = state.set_layout("SCROLL").expect("set short scroll id");
    assert_eq!(res, "kylver.scroll");
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");

    // Setting the already-active layout succeeds without changing layout or dirtying redraw
    state.needs_redraw = false;
    let res = state
        .set_layout("kylver.scroll")
        .expect("re-set already active scroll id");
    assert_eq!(res, "kylver.scroll");
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");
    assert!(!state.needs_redraw);

    // Unknown and empty IDs return Err and leave active layout untouched
    let err = state
        .set_layout("nonexistent")
        .expect_err("reject unknown layout");
    assert!(err.contains("nonexistent"));
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");

    let empty_err = state.set_layout("   ").expect_err("reject empty layout");
    assert!(empty_err.contains("not registered"));
    assert_eq!(state.core.active_layout_id(), "kylver.scroll");
}

#[test]
fn workspace_layouts_persist_across_restart_and_hotkey_does_not_cycle() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let layouts_toml = tmp.path().join("layouts.toml");

    // Session 1: verify SwitchWorkspace(1) does not cycle layout, CycleWorkspaceLayout &
    // set_layout persist per-workspace selections to `layouts.toml`.
    {
        let (_display, mut state) =
            layout_state("kylver-persist-layouts-1", Some(theme_path.clone()), None);

        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.active_layout_id(), "kylver.master");

        // Repeating Mod+1 (`SwitchWorkspace(1)`) must NOT cycle layout or create layouts.toml.
        state.dispatch(Action::SwitchWorkspace(1));
        assert_eq!(state.core.active_layout_id(), "kylver.master");
        assert!(!layouts_toml.exists());

        // Clicking the workspace bar icon (`CycleWorkspaceLayout`) advances ws 1 -> dwindle
        // and persists `layouts.toml`.
        state.dispatch(Action::CycleWorkspaceLayout);
        assert_eq!(state.core.active_layout_id(), "kylver.dwindle");
        assert!(layouts_toml.is_file());

        // Switch to ws 2 and pick floating -> both ws 1 and ws 2 are persisted.
        state.dispatch(Action::SwitchWorkspace(2));
        let _ = state.set_layout("floating").expect("set ws2 floating");
        assert_eq!(state.core.workspace_layout_id(1), "kylver.dwindle");
        assert_eq!(state.core.workspace_layout_id(2), "kylver.floating");

        let saved = WorkspaceLayoutConfig::load_from_path(&layouts_toml).expect("load saved");
        assert_eq!(
            saved.workspaces.get(&1).map(String::as_str),
            Some("kylver.dwindle")
        );
        assert_eq!(
            saved.workspaces.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
    }

    // Session 2: fresh compositor restores both persisted workspace layouts on startup,
    // and live-reloads external edits to `layouts.toml`.
    {
        let (_display, mut state) =
            layout_state("kylver-persist-layouts-2", Some(theme_path.clone()), None);

        assert_eq!(state.core.active_workspace(), 1);
        assert_eq!(state.core.active_layout_id(), "kylver.dwindle");
        assert_eq!(state.core.workspace_layout_id(2), "kylver.floating");

        // External edit to layouts.toml updates live state via reload_workspace_layouts().
        std::fs::write(
            &layouts_toml,
            "[workspaces]\n1 = \"scroll\"\n3 = \"floating\"\n",
        )
        .expect("write external layouts.toml");
        state.reload_workspace_layouts();
        assert_eq!(state.core.workspace_layout_id(1), "kylver.scroll");
        assert_eq!(state.core.workspace_layout_id(2), "kylver.master");
        assert_eq!(state.core.workspace_layout_id(3), "kylver.floating");
    }

    // Session 3: explicit `--layout` CLI/test override takes precedence on workspace 1 while
    // still restoring other persisted workspaces.
    {
        let (_display, state) = layout_state(
            "kylver-persist-layouts-3",
            Some(theme_path),
            Some("kylver.master"),
        );

        assert_eq!(state.core.workspace_layout_id(1), "kylver.master");
        assert_eq!(state.core.workspace_layout_id(3), "kylver.floating");
    }
}

fn step_16ms(state: &mut KylverState) -> bool {
    state.last_tick = Instant::now()
        .checked_sub(std::time::Duration::from_millis(16))
        .unwrap_or(state.last_tick);
    state.tick_animations()
}

fn settle(state: &mut KylverState) {
    for _ in 0..180 {
        if !step_16ms(state) {
            return;
        }
    }
    panic!("layout springs did not settle");
}

fn assert_idle(state: &mut KylverState) {
    let before = state.decoration_sync_count;
    for _ in 0..5 {
        assert!(!step_16ms(state));
    }
    assert!(!state.decorations_dirty);
    assert_eq!(
        state.decoration_sync_count, before,
        "idle ticks must not re-sync decorations"
    );
}

fn assert_next_tick_syncs_once(state: &mut KylverState) {
    assert!(state.decorations_dirty);
    let before = state.decoration_sync_count;
    let _ = step_16ms(state);
    assert!(!state.decorations_dirty);
    assert_eq!(state.decoration_sync_count, before + 1);
}

fn check_geometry_only_resize(state: &mut KylverState) {
    let count_after_spawn = state.decoration_sync_count;
    // Only the resize dispatch should sync decorations, not the subsequent spring frames.
    state.dispatch(Action::ResizeFocused { dx: 120.0, dy: 0.0 });
    assert!(state.decorations_dirty);
    assert!(step_16ms(state));
    assert!(!state.decorations_dirty);
    let count_after_resize_first_tick = state.decoration_sync_count;
    assert_eq!(count_after_resize_first_tick, count_after_spawn + 1);
    assert!(state.reconciler.is_animating());
    assert!(!state.reconciler.is_scale_animating());

    let mut extra_geometry_frames = 0_usize;
    for _ in 0..120 {
        let animating = step_16ms(state);
        extra_geometry_frames += 1;
        if !animating {
            break;
        }
    }
    assert!(extra_geometry_frames > 1);
    assert_eq!(
        state.decoration_sync_count, count_after_resize_first_tick,
        "pure geometry springs must not needlessly re-sync decorations"
    );
}

fn check_decoration_mutations(state: &mut KylverState, w1: WindowId) {
    state.dispatch(Action::FocusWindow { id: w1 });
    assert_next_tick_syncs_once(state);
    state.set_layout("dwindle").expect("switch layout");
    assert_next_tick_syncs_once(state);
    let _ = state.set_theme_roundness(150);
    assert_next_tick_syncs_once(state);
    let _ = state.reload_theme();
    assert_next_tick_syncs_once(state);
    state.reload_decorations();
    assert_next_tick_syncs_once(state);
    state.dispatch(Action::WindowMetadataChanged {
        id: w1,
        app_id: "com.mitchellh.ghostty".to_owned(),
        title: "Ghostty".to_owned(),
    });
    assert_next_tick_syncs_once(state);
}

fn sync_through_final_scale_frame(state: &mut KylverState) {
    assert!(state.decorations_dirty);
    for _ in 0..240 {
        let scaling = state.reconciler.is_scale_animating();
        let before = state.decoration_sync_count;
        let _ = step_16ms(state);
        if scaling && !state.reconciler.is_scale_animating() {
            assert_eq!(
                state.decoration_sync_count,
                before + 1,
                "final scale frame must sync"
            );
            return;
        }
    }
    panic!("overview scale never settled");
}

fn assert_no_redundant_sync(state: &mut KylverState) {
    let settled = state.decoration_sync_count;
    for _ in 0..5 {
        let _ = step_16ms(state);
    }
    assert_eq!(state.decoration_sync_count, settled);
}

#[test]
fn decorations_dirty_skips_idle_and_geometry_ticks_and_tracks_all_mutations_and_overview_scale() {
    let (_display, mut state) = layout_state("kylver-state-deco-dirty-test", None, None);
    assert_eq!(state.decoration_sync_count, 0);
    assert_next_tick_syncs_once(&mut state);
    assert_idle(&mut state);

    // Add two windows and settle their spawn scale pop-in.
    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    assert!(state.decorations_dirty);

    settle(&mut state);
    assert!(!state.reconciler.is_animating());
    assert!(!state.reconciler.is_scale_animating());
    assert!(!state.decorations_dirty);
    assert_idle(&mut state);
    check_geometry_only_resize(&mut state);
    check_decoration_mutations(&mut state, w1);
    settle(&mut state);

    state.dispatch(Action::OpenOverview);
    sync_through_final_scale_frame(&mut state);
    assert_no_redundant_sync(&mut state);

    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    sync_through_final_scale_frame(&mut state);
    assert_eq!(state.reconciler.visual_scale(w1), Some(1.0));
    assert_no_redundant_sync(&mut state);
}

fn tabbed_column_with_sibling(state: &mut KylverState) -> [WindowId; 3] {
    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    let w3 = state.core.allocate_window_id();

    // Each non-skipped action refreshes `tab_badge_cache` exactly ONCE (not twice!).
    let before = state.tab_badge_refresh_count;
    state.dispatch(Action::WindowAdded { id: w1 });
    assert_eq!(state.tab_badge_refresh_count, before + 1);
    state.dispatch(Action::WindowAdded { id: w2 });
    assert_eq!(state.tab_badge_refresh_count, before + 2);
    state.dispatch(Action::WindowAdded { id: w3 });
    assert_eq!(state.tab_badge_refresh_count, before + 3);

    // Combine w1 and w2 into a tabbed column.
    state.dispatch(Action::FocusWindow { id: w2 });
    let before_tab_ops = state.tab_badge_refresh_count;
    state.dispatch(Action::LayoutCommand {
        command: "consume_or_expel_left".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    assert_eq!(state.tab_badge_refresh_count, before_tab_ops + 1);
    state.dispatch(Action::LayoutCommand {
        command: "toggle_column_tabbed_display".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    assert_eq!(state.tab_badge_refresh_count, before_tab_ops + 2);
    [w1, w2, w3]
}

#[test]
fn dispatch_trims_tab_badge_cache_refreshes_while_preserving_overview_badges() {
    let (_display, mut state) =
        layout_state("kylver-tab-badge-trim-test", None, Some("kylver.scroll"));
    let [w1, w2, w3] = tabbed_column_with_sibling(&mut state);
    // High-frequency / focus-only actions MUST skip `refresh_tab_badge_cache()` completely.
    let count_before_skips = state.tab_badge_refresh_count;
    state.dispatch(Action::FocusWindow { id: w3 });
    state.dispatch(Action::FocusWindow { id: w1 });
    state.dispatch(Action::UpdateGrab {
        pointer: (100.0, 100.0),
    });
    state.dispatch(Action::WindowCommittedSize {
        id: w1,
        size: Size::new(640, 700),
    });
    state.dispatch(Action::LayoutGesture {
        phase: GesturePhase::Update,
        fingers: 3,
        dx: 12.0,
        dy: 0.0,
        vx: 50.0,
        vy: 0.0,
    });
    assert_eq!(
        state.tab_badge_refresh_count, count_before_skips,
        "focus-only and high-frequency actions must not scan tab badges"
    );

    // Entering overview snapshots `tab_badge_cache` exactly ONCE and keeps badges accurate!
    state.dispatch(Action::OpenOverview);
    assert_eq!(
        state.tab_badge_refresh_count,
        count_before_skips + 1,
        "entering overview must snapshot tab badges once before stripping tab_strip"
    );
    assert_eq!(
        state.overview_badge_for_window(w1).as_deref(),
        Some("Tab 1/2")
    );
    assert_eq!(
        state.overview_badge_for_window(w2).as_deref(),
        Some("Tab 2/2")
    );
    assert_eq!(state.overview_badge_for_window(w3), None);

    // Overview hover/pan/filter actions also skip `refresh_tab_badge_cache()`.
    let count_in_overview = state.tab_badge_refresh_count;
    state.dispatch(Action::OverviewHoverWindow(Some(w1)));
    state.dispatch(Action::OverviewPanCamera(24.0));
    state.dispatch(Action::OverviewFilterAppend("a".to_owned()));
    state.dispatch(Action::OverviewFilterPop);
    state.dispatch(Action::OverviewFilterPopWord);
    state.dispatch(Action::OverviewFilterClear);
    state.dispatch(Action::OverviewSetFilter("test".to_owned()));
    assert_eq!(state.tab_badge_refresh_count, count_in_overview);
}

#[test]
fn per_output_layout_persist_preserves_global_and_edid_entries_and_matches_saved_id() {
    use crate::monitors::{MonitorConfigStore, SavedMonitorConfig};
    use kylver_protocol::ipc::OutputSummary;
    use kylver_tokens::MonitorIdentity;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let layouts_toml = tmp.path().join("layouts.toml");
    let monitors_toml = tmp.path().join("monitors.toml");

    std::fs::write(
        &layouts_toml,
        r#"[workspaces]
1 = "kylver.master"
2 = "kylver.scroll"

[[outputs]]
monitor = { pnp_id = "DEL", product_code = 4097, serial = "SN-DEL", manufacture_week = 12, manufacture_year = 2024 }
[outputs.workspaces]
1 = "kylver.floating"

[[outputs]]
monitor = "desk-left"
[outputs.workspaces]
2 = "kylver.dwindle"
"#,
    )
    .expect("write layouts.toml");

    let (_display, mut state) = layout_state("kylver-persist-outputs", Some(theme_path), None);
    let mut store = MonitorConfigStore::load_from_path(&monitors_toml);
    store
        .upsert_and_save(SavedMonitorConfig {
            name: "DP-2".to_owned(),
            id: Some("desk-left".to_owned()),
            serial: Some("SN-LEFT".to_owned()),
            ..SavedMonitorConfig::default()
        })
        .expect("save monitor id");
    state.monitor_store = store;

    let out1 = state.primary_output().expect("primary").id;
    state.dispatch(Action::SetOutputMonitorIdentity {
        output: out1,
        identity: Box::new(MonitorIdentity {
            pnp_id: "DEL".to_owned(),
            product_code: Some(4097),
            serial: "SN-DEL".to_owned(),
            manufacture_week: Some(12),
            manufacture_year: Some(2024),
            edid_hash: Some(0x1111),
            connector_name: "kylver-0".to_owned(),
            edid_valid: true,
            ..MonitorIdentity::default()
        }),
    });
    let out2 = state.add_output_with_identity(
        OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        },
        MonitorIdentity {
            pnp_id: "GSM".to_owned(),
            product_code: Some(8194),
            serial: "SN-LEFT".to_owned(),
            manufacture_week: Some(10),
            manufacture_year: Some(2023),
            edid_hash: Some(0x2222),
            connector_name: "DP-2".to_owned(),
            edid_valid: true,
            ..MonitorIdentity::default()
        },
    );

    state.reload_workspace_layouts();
    assert_eq!(
        state.core.workspace_layout_id_on(out1, 1),
        "kylver.floating"
    );
    assert_eq!(state.core.workspace_layout_id_on(out2, 2), "kylver.dwindle");

    // Mutate layout on out1 via output-specific action; must update EDID entry in place without
    // overwriting global [workspaces] or duplicating/removing unrelated [[outputs]] entries.
    let _ = state
        .set_layout_on_output(out1, "scroll")
        .expect("set out1 scroll");
    let saved = WorkspaceLayoutConfig::load_from_path(&layouts_toml).expect("reload saved");
    assert_eq!(
        saved.workspaces.get(&1).map(String::as_str),
        Some("kylver.master")
    );
    assert_eq!(
        saved.workspaces.get(&2).map(String::as_str),
        Some("kylver.scroll")
    );
    assert_eq!(saved.outputs.len(), 2);
    assert_eq!(saved.outputs[0].monitor.serial.as_deref(), Some("SN-DEL"));
    assert_eq!(
        saved.outputs[0].workspaces.get(&1).map(String::as_str),
        Some("kylver.scroll")
    );
    assert_eq!(saved.outputs[1].monitor.id.as_deref(), Some("desk-left"));
    assert_eq!(
        saved.outputs[1].workspaces.get(&2).map(String::as_str),
        Some("kylver.dwindle")
    );
}

#[test]
fn global_layout_actions_update_matching_output_entry_in_place() {
    use kylver_protocol::ipc::OutputSummary;
    use kylver_tokens::MonitorIdentity;

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    let layouts_toml = tmp.path().join("layouts.toml");

    std::fs::write(
        &layouts_toml,
        r#"[workspaces]
1 = "kylver.master"
2 = "kylver.master"

[[outputs]]
monitor = { pnp_id = "DEL", product_code = 4097, serial = "SN-DEL", manufacture_week = 12, manufacture_year = 2024 }
[outputs.workspaces]
1 = "kylver.floating"

[[outputs]]
monitor = { pnp_id = "GSM", product_code = 8194, serial = "SN-OTHER", manufacture_week = 10, manufacture_year = 2023 }
[outputs.workspaces]
1 = "kylver.dwindle"
"#,
    )
    .expect("write layouts.toml");

    let (_display, mut state) = layout_state("kylver-global-persist-entry", Some(theme_path), None);
    let out1 = state.primary_output().expect("primary").id;
    state.dispatch(Action::SetOutputMonitorIdentity {
        output: out1,
        identity: Box::new(MonitorIdentity {
            pnp_id: "DEL".to_owned(),
            product_code: Some(4097),
            serial: "SN-DEL".to_owned(),
            manufacture_week: Some(12),
            manufacture_year: Some(2024),
            edid_hash: Some(0x1111),
            connector_name: "kylver-0".to_owned(),
            edid_valid: true,
            ..MonitorIdentity::default()
        }),
    });
    let out2 = state.add_output_with_identity(
        OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        },
        MonitorIdentity {
            pnp_id: "GSM".to_owned(),
            product_code: Some(8194),
            serial: "SN-OTHER".to_owned(),
            manufacture_week: Some(10),
            manufacture_year: Some(2023),
            edid_hash: Some(0x2222),
            connector_name: "DP-2".to_owned(),
            edid_valid: true,
            ..MonitorIdentity::default()
        },
    );

    state.reload_workspace_layouts();
    assert_eq!(
        state.core.workspace_layout_id_on(out1, 1),
        "kylver.floating"
    );
    assert_eq!(state.core.workspace_layout_id_on(out2, 1), "kylver.dwindle");

    state.dispatch(Action::FocusOutput { id: out1 });
    let _ = state.set_layout("scroll").expect("set global scroll");
    state.reload_workspace_layouts();
    assert_eq!(state.core.workspace_layout_id_on(out1, 1), "kylver.scroll");
    assert_eq!(state.core.workspace_layout_id_on(out2, 1), "kylver.dwindle");

    state.dispatch(Action::CycleWorkspaceLayout);
    let cycled = state.core.workspace_layout_id_on(out1, 1).to_owned();
    assert_ne!(cycled, "kylver.scroll");
    state.reload_workspace_layouts();
    assert_eq!(state.core.workspace_layout_id_on(out1, 1), cycled);
    assert_eq!(state.core.workspace_layout_id_on(out2, 1), "kylver.dwindle");

    let saved = WorkspaceLayoutConfig::load_from_path(&layouts_toml).expect("load layouts.toml");
    assert_eq!(
        saved.workspaces.get(&1).map(String::as_str),
        Some("kylver.master")
    );
    assert_eq!(
        saved.outputs[0].workspaces.get(&1).map(String::as_str),
        Some(cycled.as_str())
    );
    assert_eq!(
        saved.outputs[1].workspaces.get(&1).map(String::as_str),
        Some("kylver.dwindle")
    );
}

#[test]
fn focus_window_and_ipc_layout_command_target_output_correctly() {
    use kylver_protocol::ipc::{ControlResponse, OutputSummary};

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (_display, mut state) = layout_state(
        "kylver-focus-win-multi",
        Some(tmp.path().join("theme.toml")),
        None,
    );
    let out1 = state.primary_output().expect("primary").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    state.dispatch(Action::FocusOutput { id: out2 });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 3,
    });
    let w_out2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w_out2 });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 2,
    });
    let _ = state
        .set_layout_on_output(out2, "scroll")
        .expect("set out2 scroll");

    state.dispatch(Action::FocusOutput { id: out1 });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out1,
        workspace: 1,
    });
    let _ = state
        .set_layout_on_output(out1, "dwindle")
        .expect("set out1 dwindle");

    let resp = crate::ipc::layout::command(
        &mut state,
        "noop",
        std::collections::BTreeMap::new(),
        Some("DP-2"),
    );
    assert_eq!(state.core.focused_output(), out1);
    let ControlResponse::Ok {
        data: Some(data), ..
    } = resp
    else {
        panic!("expected Ok response with data, got {resp:?}");
    };
    assert_eq!(
        data.get("active_layout")
            .and_then(serde_json::Value::as_str),
        Some("kylver.scroll")
    );
    assert_eq!(
        data.get("active_workspace")
            .and_then(serde_json::Value::as_u64),
        Some(2)
    );

    assert!(state.focus_window(w_out2));
    assert_eq!(state.core.focused_output(), out2);
    assert_eq!(state.core.active_workspace_on(out2), 3);
    assert_eq!(state.core.focused_window(), Some(w_out2));
}
