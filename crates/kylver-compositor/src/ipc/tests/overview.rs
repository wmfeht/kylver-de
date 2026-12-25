// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::StashSuspendState;
use kylver_protocol::ipc::{AppCatalogWireEntry, OverviewSnapshot, WindowSummary};

#[test]
fn overview_and_layout_command_ipc_handlers_update_state_and_snapshot() {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w1,
        app_id: "org.mozilla.firefox".to_owned(),
        title: "Firefox Browser".to_owned(),
    });
    state.dispatch(Action::WindowAdded { id: w2 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w2,
        app_id: "code-oss".to_owned(),
        title: "kylver-de — Code".to_owned(),
    });

    open_overview(&mut state, w1, w2);
    filter_windows(&mut state, w1, w2);
    close_overview(&mut state);
    layout_command(&mut state);
}

fn open_overview(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    // Initially inactive: snapshot.overview is None and SetFilter returns an error.
    assert_eq!(state.compositor_snapshot().overview, None);
    let DispatchOutcome::Immediate(inactive_err) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: "fire".to_owned(),
            },
        },
    ) else {
        panic!("expected immediate Err response for SetFilter while overview is inactive");
    };
    assert!(matches!(inactive_err, ControlResponse::Err { .. }));

    // Open overview via IPC and verify both IPC payload and compositor_snapshot().overview.
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    ) else {
        panic!("expected immediate Ok response for Overview::Open");
    };
    assert_eq!(message.as_deref(), Some("Overview opened"));
    let open_data = data.expect("overview open data");
    for (field, expected) in [
        ("active", json!(true)),
        ("workspace", json!(1)),
        ("selected_window_id", json!(w2.0)),
        ("window_ids", json!([w1.0, w2.0])),
        ("filter_query", json!("")),
        ("total_window_count", json!(2)),
    ] {
        assert_eq!(open_data[field], expected, "{field}");
    }
    let open_ov = state.compositor_snapshot().overview.expect("open overview");
    assert!(open_ov.active);
    assert_eq!(open_ov.workspace, 1);
    assert_eq!(open_ov.selected_window_id, Some(w2.0));
    assert_eq!(open_ov.window_ids, vec![w1.0, w2.0]);
    assert!(open_ov.filter_query.is_empty());
    assert_eq!(open_ov.total_window_count, 2);
    assert_no_ghosts(&open_ov);

    assert_eq!(open_ov.stashed_window_count, 0);
}

fn filter_windows(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    // SetFilter narrows visible window_ids while preserving total_window_count.
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: "firefox".to_owned(),
            },
        },
    ) else {
        panic!("expected immediate Ok response for Overview::SetFilter");
    };
    assert_eq!(message.as_deref(), Some("Overview filter updated"));
    let filtered_data = data.expect("overview filtered data");
    for (field, expected) in [
        ("active", json!(true)),
        ("selected_window_id", json!(w1.0)),
        ("window_ids", json!([w1.0])),
        ("filter_query", json!("firefox")),
        ("total_window_count", json!(2)),
    ] {
        assert_eq!(filtered_data[field], expected, "{field}");
    }
    let filt_ov = state
        .compositor_snapshot()
        .overview
        .expect("filtered overview");
    assert!(filt_ov.active);
    assert_eq!(filt_ov.workspace, 1);
    assert_eq!(filt_ov.selected_window_id, Some(w1.0));
    assert_eq!(filt_ov.window_ids, vec![w1.0]);
    assert_eq!(filt_ov.filter_query, "firefox");
    assert_eq!(filt_ov.total_window_count, 2);
    assert_no_ghosts(&filt_ov);

    // Clearing filter via empty/whitespace SetFilter restores all windows.
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: "   ".to_owned(),
            },
        },
    ) else {
        panic!("expected immediate Ok response for Overview::SetFilter clear");
    };
    assert_eq!(message.as_deref(), Some("Cleared overview filter"));
    let cleared_data = data.expect("overview cleared data");
    for (field, expected) in [
        ("window_ids", json!([w1.0, w2.0])),
        ("filter_query", json!("")),
        ("total_window_count", json!(2)),
    ] {
        assert_eq!(cleared_data[field], expected, "{field}");
    }
}

fn close_overview(state: &mut KylverState) {
    // Toggle closes overview and must clear selected_window_id / window_ids / filter fields.
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::Toggle,
        },
    ) else {
        panic!("expected immediate Ok response for Overview::Toggle");
    };
    assert_eq!(message.as_deref(), Some("Overview closed"));
    let closed_data = data.expect("overview closed data");
    for (field, expected) in [
        ("active", json!(false)),
        ("selected_window_id", json!(null)),
        ("window_ids", json!([])),
        ("filter_query", json!("")),
        ("total_window_count", json!(0)),
    ] {
        assert_eq!(closed_data[field], expected, "{field}");
    }
    assert_eq!(state.compositor_snapshot().overview, None);

    // Open then explicitly close with confirm = false (cancel).
    let _ = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    );
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::Close { confirm: false },
        },
    ) else {
        panic!("expected immediate Ok response for Overview::Close");
    };
    assert_eq!(message.as_deref(), Some("Overview cancelled"));
    let cancel_data = data.expect("overview cancel data");
    for (field, expected) in [
        ("active", json!(false)),
        ("selected_window_id", json!(null)),
        ("window_ids", json!([])),
    ] {
        assert_eq!(cancel_data[field], expected, "{field}");
    }
    assert_eq!(state.compositor_snapshot().overview, None);
}

fn layout_command(state: &mut KylverState) {
    // Valid LayoutCommand dispatches cleanly and returns metadata.
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::LayoutCommand {
            command: "set_column_width".to_owned(),
            args: BTreeMap::from([("spec".to_owned(), json!("+10%"))]),
            output: None,
        },
    ) else {
        panic!("expected immediate Ok response for valid LayoutCommand");
    };
    assert_eq!(
        message.as_deref(),
        Some("Dispatched layout command set_column_width")
    );
    let cmd_data = data.expect("layout command data");
    assert_eq!(cmd_data["command"], json!("set_column_width"));
    assert_eq!(cmd_data["active_workspace"], json!(1));

    // Empty/whitespace LayoutCommand is rejected cleanly with Err.
    let DispatchOutcome::Immediate(err_resp) = handle_request(
        state,
        ControlRequest::LayoutCommand {
            command: "   ".to_owned(),
            args: BTreeMap::new(),
            output: None,
        },
    ) else {
        panic!("expected immediate Err response for empty LayoutCommand");
    };
    assert!(matches!(err_resp, ControlResponse::Err { .. }));
}

#[test]
fn stash_unstash_and_overview_v2_ipc_actions_and_snapshot_roundtrip() {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    let display: Display<KylverState> = Display::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-stash-v2-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("create state");

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w1,
        app_id: "firefox".to_owned(),
        title: "Firefox".to_owned(),
    });
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w2 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w2,
        app_id: "foot".to_owned(),
        title: "Terminal".to_owned(),
    });
    state.dispatch(Action::SwitchWorkspace(2));
    let w3 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w3 });
    state.dispatch(Action::WindowMetadataChanged {
        id: w3,
        app_id: "code".to_owned(),
        title: "Editor".to_owned(),
    });
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w2 });

    stash_windows(&mut state, w2, w3);
    navigate_overview(&mut state);
    select_ghost(&mut state);
    confirm_pull(&mut state, w1);
}

fn stash_windows(state: &mut KylverState, w2: WindowId, w3: WindowId) {
    // 1. StashWindow { id: None } stashes the focused window (w2).
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) =
        handle_request(state, ControlRequest::StashWindow { id: None })
    else {
        panic!("expected Ok for StashWindow focused");
    };
    assert!(state.core.is_window_stashed(w2));
    assert_eq!(state.core.stash_len(), 1);

    // Reflect frozen suspend state and verify WindowList & CompositorSnapshot expose it.
    state.dispatch(Action::WindowSuspendStateChanged {
        id: w2,
        state: StashSuspendState::ProcessFrozen,
    });
    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) =
        handle_request(state, ControlRequest::WindowList)
    else {
        panic!("expected Ok for WindowList");
    };
    let summaries: Vec<WindowSummary> =
        serde_json::from_value(data.expect("window list data")).expect("parse WindowSummary");
    let stashed_summary = summaries
        .iter()
        .find(|w| w.id == w2.0)
        .expect("stashed window included in WindowList");
    assert!(stashed_summary.stashed);
    assert_eq!(stashed_summary.suspend_state, "process_frozen");

    // 2. StashWindow { id: Some(w3) } stashes w3 as most recently stashed.
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) =
        handle_request(state, ControlRequest::StashWindow { id: Some(w3.0) })
    else {
        panic!("expected Ok for StashWindow explicit");
    };
    assert!(state.core.is_window_stashed(w3));
    assert_eq!(state.core.stash_len(), 2);

    // 3. UnstashWindow { id: None } unstashes the most recently stashed window (w3) into
    //    active_workspace (1).
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) =
        handle_request(state, ControlRequest::UnstashWindow { id: None })
    else {
        panic!("expected Ok for UnstashWindow most-recent");
    };
    assert!(!state.core.is_window_stashed(w3));
    assert_eq!(state.core.window(w3).expect("w3").workspace, 1);
    assert_eq!(state.core.stash_len(), 1);
}

fn navigate_overview(state: &mut KylverState) {
    // 4. Overview v2 actions: MoveSelection, Scroll, SetFilter -> Ghost cards, ConfirmPull.
    state.on_shell_app_catalog_sync(vec![AppCatalogWireEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: "GIMP".to_owned(),
        generic_name: "Image Editor".to_owned(),
        app_id: "gimp".to_owned(),
        keywords: vec!["photo".to_owned()],
        exec_basename: "gimp".to_owned(),
        icon_name: "gimp".to_owned(),
        icon_path: None,
        pinned: true,
        recent_rank: 2,
        exec_argv: vec!["/bin/true".to_owned()],
        terminal: false,
    }]);

    let _ = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    );
    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::MoveSelection {
                direction: Direction::Down,
            },
        },
    ) else {
        panic!("expected Ok for OverviewAction::MoveSelection");
    };
    assert_eq!(data.expect("move data")["stashed_window_count"], json!(1));

    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::Scroll { delta_y: 80.0 },
        },
    ) else {
        panic!("expected Ok for OverviewAction::Scroll");
    };
    assert!(state.core.overview().manual_scroll);
}

fn select_ghost(state: &mut KylverState) {
    // Filter to "gimp" -> ghost card selected, reflected in OverviewSnapshot JSON round-trip!
    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: "gimp".to_owned(),
            },
        },
    ) else {
        panic!("expected Ok for OverviewAction::SetFilter");
    };
    let ghost_ov: OverviewSnapshot =
        serde_json::from_value(data.expect("ghost data")).expect("decode OverviewSnapshot");
    assert_eq!(ghost_ov.ghost_app_ids, vec!["org.gimp.GIMP"]);
    assert_eq!(
        ghost_ov.selected_ghost_app_id.as_deref(),
        Some("org.gimp.GIMP")
    );
    assert_eq!(ghost_ov.stashed_window_count, 1);
}

fn confirm_pull(state: &mut KylverState, w1: WindowId) {
    // Clear filter, move to w1, and ConfirmPull closes overview pulling/promoting cleanly.
    let _ = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: String::new(),
            },
        },
    );
    state.dispatch(Action::OverviewSelectWindow(w1));
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, .. }) = handle_request(
        state,
        ControlRequest::Overview {
            action: OverviewAction::ConfirmPull,
        },
    ) else {
        panic!("expected Ok for OverviewAction::ConfirmPull");
    };
    assert_eq!(message.as_deref(), Some("Overview confirmed and pulled"));
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.focused_window(), Some(w1));

    // 5. Explicit UnstashWindow on non-stashed window returns clean error.
    let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
        handle_request(state, ControlRequest::UnstashWindow { id: Some(w1.0) })
    else {
        panic!("expected Err when unstashing non-stashed window");
    };
    assert!(message.contains("not stashed"));
}

fn assert_no_ghosts(snapshot: &OverviewSnapshot) {
    assert!(snapshot.ghost_app_ids.is_empty());
    assert_eq!(snapshot.selected_ghost_app_id, None);
}

#[test]
fn focus_command_points_to_unstash_for_stashed_window_and_stash_filter_ipc_works() {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    let display: Display<KylverState> = Display::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-focus-stash-hint".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("create state");

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    state.dispatch(Action::StashWindow(w1));

    let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
        handle_request(&mut state, ControlRequest::WindowFocus { id: w1.0 })
    else {
        panic!("expected Err when focusing stashed window");
    };
    assert!(message.contains("stashed"), "{message}");
    assert!(
        message.contains(&format!("kylverctl window unstash {}", w1.0)),
        "{message}"
    );
    assert_eq!(state.core.focused_window(), Some(w2));

    let DispatchOutcome::Immediate(ControlResponse::Err { message: missing }) =
        handle_request(&mut state, ControlRequest::WindowFocus { id: 9999 })
    else {
        panic!("expected Err for missing window");
    };
    assert_eq!(missing, "window 9999 not found");

    let _ = handle_request(
        &mut state,
        ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    );
    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) = handle_request(
        &mut state,
        ControlRequest::Overview {
            action: OverviewAction::SetStashFilter { enabled: true },
        },
    ) else {
        panic!("expected Ok for SetStashFilter");
    };
    let snap: OverviewSnapshot =
        serde_json::from_value(data.expect("stash filter data")).expect("decode OverviewSnapshot");
    assert!(snap.stash_only);
    assert_eq!(snap.stashed_window_count, 1);
    assert_eq!(snap.window_ids, vec![w1.0]);
}
