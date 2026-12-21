// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{DecorationCommand, ThemeCommand};
use serde_json::{Value, json};

use super::{ControlRequest, ControlResponse, format_response};

fn human(request: &ControlRequest, data: Value) -> String {
    let response = ControlResponse::ok_data("  server fallback  ", data);
    format_response(request, &response, false).expect("format selection")
}

#[test]
fn active_ids_skip_blank_aliases_and_prefer_data_over_message() {
    let decoration = ControlRequest::Decoration {
        command: DecorationCommand::Get,
    };
    let layout = ControlRequest::LayoutGet { output: None };
    for (request, data, expected) in [
        (&layout, json!("  master "), "master"),
        (
            &layout,
            json!({"active_layout": " ", "layout": " dwindle ", "id": "grid"}),
            "dwindle",
        ),
        (
            &decoration,
            json!({"active_decoration": " rounded ", "decoration": "plain"}),
            "rounded",
        ),
        (&decoration, json!({"decoration": 42, "id": "flat"}), "flat"),
        (&decoration, json!({"id": " "}), "server fallback"),
    ] {
        assert_eq!(human(request, data), expected);
    }
}

#[test]
fn legacy_lists_keep_command_specific_entry_and_state_rules() {
    let layouts = ControlRequest::LayoutList;
    let decorations = ControlRequest::Decoration {
        command: DecorationCommand::List,
    };
    let themes = ControlRequest::Theme {
        command: ThemeCommand::List,
    };
    assert_eq!(
        human(
            &layouts,
            json!({"available_layouts": ["grid"], "active_layout": " "})
        ),
        "LAYOUT\ngrid"
    );
    assert_eq!(human(&layouts, json!(["grid", 42])), "server fallback");
    assert_eq!(
        human(
            &decorations,
            json!({"decorations": [{"id": "flat"}, 42, "plain"], "active": "flat"})
        ),
        "DECORATION  STATE\nflat        active\nplain       -"
    );
    assert_eq!(
        human(
            &themes,
            json!({"themes": [42, "nord"], "active_preset": "nord"})
        ),
        "THEME  STATE\nnord   active"
    );
}
