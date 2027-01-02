// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn layout_get_and_set() {
    assert_request(
        &["layout", "get"],
        ControlRequest::LayoutGet { output: None },
    );
    assert_request(
        &["layout", "set", "dwindle"],
        ControlRequest::LayoutSet {
            id: "dwindle".to_owned(),
            output: None,
        },
    );
}

#[test]
fn layout_cycle_and_list() {
    assert_request(
        &["layout", "cycle"],
        ControlRequest::LayoutCycle { output: None },
    );
    assert_request(&["layout", "list"], ControlRequest::LayoutList);
    assert_request(&["layout", "reload"], ControlRequest::LayoutReload);
}

#[test]
fn layout_command_without_arguments() {
    assert_request(
        &["layout", "cmd", "maximize_column"],
        ControlRequest::LayoutCommand {
            command: "maximize_column".to_owned(),
            args: BTreeMap::new(),
            output: None,
        },
    );
}

#[test]
fn layout_command_preserves_relative_specs_and_types() {
    assert_request(
        &[
            "layout",
            "cmd",
            "set_column_width",
            "spec=+10%",
            "shrink=-10%",
            "animate=true",
            "instant=false",
            "delta=-2",
            "count=4",
            "ratio=0.5",
            "offset=+100",
            "target=up",
        ],
        ControlRequest::LayoutCommand {
            command: "set_column_width".to_owned(),
            args: BTreeMap::from([
                ("spec".to_owned(), serde_json::json!("+10%")),
                ("shrink".to_owned(), serde_json::json!("-10%")),
                ("animate".to_owned(), serde_json::json!(true)),
                ("instant".to_owned(), serde_json::json!(false)),
                ("delta".to_owned(), serde_json::json!(-2)),
                ("count".to_owned(), serde_json::json!(4)),
                ("ratio".to_owned(), serde_json::json!(0.5)),
                ("offset".to_owned(), serde_json::json!("+100")),
                ("target".to_owned(), serde_json::json!("up")),
            ]),
            output: None,
        },
    );
}

#[track_caller]
fn assert_overview(args: &[&str], action: OverviewAction) {
    assert_request(args, ControlRequest::Overview { action });
}

#[test]
fn overview_toggle_and_open() {
    assert_overview(&["overview", "toggle"], OverviewAction::Toggle);
    assert_overview(&["overview", "open"], OverviewAction::Open);
}

#[test]
fn overview_close_confirms_unless_cancelled() {
    assert_overview(
        &["overview", "close"],
        OverviewAction::Close { confirm: true },
    );
    assert_overview(
        &["overview", "close", "--cancel"],
        OverviewAction::Close { confirm: false },
    );
}

#[test]
fn overview_filter_queries() {
    for query in ["firefox", "code oss", ""] {
        assert_overview(
            &["overview", "filter", query],
            OverviewAction::SetFilter {
                query: query.to_owned(),
            },
        );
    }
    assert_overview(
        &["overview", "filter"],
        OverviewAction::SetFilter {
            query: String::new(),
        },
    );
}

#[test]
fn window_list_and_alias() {
    assert_request(&["window", "list"], ControlRequest::WindowList);
    assert_request(&["windows"], ControlRequest::WindowList);
}

#[test]
fn window_focus_by_id() {
    assert_request(
        &["window", "focus", "42"],
        ControlRequest::WindowFocus { id: 42 },
    );
}

#[track_caller]
fn assert_window_targets(verb: &str, id: u64, request: impl Fn(Option<u64>) -> ControlRequest) {
    assert_request(&["window", verb], request(None));
    assert_request(&["window", verb, &id.to_string()], request(Some(id)));
}

#[test]
fn window_actions_target_the_focused_window_or_an_explicit_id() {
    assert_window_targets("close", 99, |id| ControlRequest::WindowClose { id });
    assert_window_targets("float", 7, |id| ControlRequest::WindowToggleFloat { id });
    assert_window_targets("minimize", 42, |id| ControlRequest::MinimizeWindow { id });
    assert_window_targets("restore", 42, |id| ControlRequest::RestoreWindow { id });
    assert_window_targets("stash", 42, |id| ControlRequest::StashWindow { id });
    assert_window_targets("unstash", 99, |id| ControlRequest::UnstashWindow { id });
}

#[test]
fn overview_confirm_pull_and_move_selection() {
    assert_overview(&["overview", "confirm-pull"], OverviewAction::ConfirmPull);
    for (arg, direction) in [
        ("left", Direction::Left),
        ("right", Direction::Right),
        ("up", Direction::Up),
        ("down", Direction::Down),
    ] {
        assert_overview(
            &["overview", "move", arg],
            OverviewAction::MoveSelection { direction },
        );
    }
}

#[test]
fn overview_signed_jump_and_scroll() {
    assert_overview(
        &["overview", "jump-section", "-1"],
        OverviewAction::JumpSection { delta: -1 },
    );
    assert_overview(
        &["overview", "scroll", "-120.5"],
        OverviewAction::Scroll { delta_y: -120.5 },
    );
}

#[test]
fn rejects_invalid_overview_movement() {
    assert!(parse(&["overview", "scroll", "NaN"]).is_err());
    assert!(parse(&["overview", "move", "diagonal"]).is_err());
}

#[test]
fn rejects_incomplete_layout_and_malformed_arguments() {
    assert_rejected(&[
        &["layout"],
        &["layout", "set"],
        &["layout", "set", "   "],
        &["layout", "cmd"],
        &["layout", "cmd", "   "],
        &["layout", "cmd", "set_column_width", "missing_equals"],
        &["layout", "cmd", "set_column_width", "=value"],
    ]);
}

#[test]
fn rejects_invalid_overview_and_window_commands() {
    assert_rejected(&[
        &["overview"],
        &["overview", "bogus"],
        &["window"],
        &["window", "focus"],
        &["window", "focus", "not-a-number"],
    ]);
}
