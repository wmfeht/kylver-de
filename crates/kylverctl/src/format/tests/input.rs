// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    CursorSnapshot, InputCommand, InputDeviceSummary, InputSnapshot, KeyboardLayoutSnapshot,
    XkbLayoutEntry,
};
use serde_json::json;

use super::{ControlRequest, ControlResponse, assert_contains, format_response};

fn keyboard() -> KeyboardLayoutSnapshot {
    KeyboardLayoutSnapshot {
        active_index: 1,
        active_name: "German".to_owned(),
        active_short_code: "DE".to_owned(),
        layouts: vec![
            XkbLayoutEntry {
                index: 0,
                code: "us".to_owned(),
                variant: String::new(),
                name: "English (US)".to_owned(),
                short_code: "US".to_owned(),
            },
            XkbLayoutEntry {
                index: 1,
                code: "de".to_owned(),
                variant: "nodeadkeys".to_owned(),
                name: "German".to_owned(),
                short_code: "DE".to_owned(),
            },
        ],
        model: "pc105".to_owned(),
        options: "grp:win_space_toggle".to_owned(),
        repeat_delay: 250,
        repeat_rate: 35,
    }
}

fn devices() -> Vec<InputDeviceSummary> {
    vec![
        InputDeviceSummary {
            sysname: "event3".to_owned(),
            name: "AT Translated Set 2".to_owned(),
            kind: "keyboard".to_owned(),
            vendor_id: 0x0001,
            product_id: 0x0001,
            tap_supported: false,
            natural_scroll_supported: false,
            mapped_output: None,
        },
        InputDeviceSummary {
            sysname: "event7".to_owned(),
            name: "ELAN Touchscreen".to_owned(),
            kind: "touch".to_owned(),
            vendor_id: 0x04f3,
            product_id: 0x2a1c,
            tap_supported: false,
            natural_scroll_supported: false,
            mapped_output: Some("eDP-1".to_owned()),
        },
        InputDeviceSummary {
            sysname: "event9".to_owned(),
            name: "Virtual Pointer".to_owned(),
            kind: "pointer".to_owned(),
            vendor_id: 0,
            product_id: 0,
            tap_supported: false,
            natural_scroll_supported: true,
            mapped_output: None,
        },
    ]
}

#[test]
fn formats_input_status_devices_and_layout_responses() {
    let snapshot = InputSnapshot {
        keyboard: keyboard(),

        cursor: CursorSnapshot {
            theme: "Adwaita".to_owned(),
            size: 24,
        },

        devices: devices(),
    };

    let status_req = ControlRequest::Input {
        command: InputCommand::Status,
    };
    let status_resp = ControlResponse::ok_data(
        "input-status",
        serde_json::to_value(&snapshot).expect("serialize input snapshot"),
    );
    let status_human =
        format_response(&status_req, &status_resp, false).expect("human input status");
    assert_contains(
        &status_human,
        &[
            "Keyboard:   German [DE] (index 1; layouts: US, DE)",
            "Repeat:     250ms delay, 35 cps",
            "Model:      pc105",
            "Options:    grp:win_space_toggle",
            "Cursor:     Adwaita (24px)",
            "Devices:    3",
            "SYSNAME  KIND      NAME                 VID:PID    OUTPUT",
            "event7   touch     ELAN Touchscreen     04f3:2a1c  eDP-1",
            "event9   pointer   Virtual Pointer      -          -",
        ],
    );

    let status_json = format_response(&status_req, &status_resp, true).expect("json input status");
    let parsed: ControlResponse = serde_json::from_str(&status_json).expect("valid json");
    assert_eq!(parsed, status_resp);

    check_devices(&snapshot);
    check_layout(&snapshot);
    check_default_actions();
}

fn check_devices(snapshot: &InputSnapshot) {
    // Devices table (both top-level array and wrapped object, plus empty list)
    let devices_req = ControlRequest::Input {
        command: InputCommand::Devices,
    };
    let devices_resp = ControlResponse::ok_data(
        "devices",
        serde_json::to_value(&snapshot.devices).expect("serialize devices"),
    );
    let devices_table = format_response(&devices_req, &devices_resp, false).expect("devices table");
    assert!(
        devices_table.starts_with("SYSNAME  KIND      NAME                 VID:PID    OUTPUT\n")
    );
    assert!(devices_table.contains("event3   keyboard  AT Translated Set 2  0001:0001  -"));

    let wrapped_devices = ControlResponse::ok_data("devices", json!({ "devices": [] }));
    assert_eq!(
        format_response(&devices_req, &wrapped_devices, false).expect("empty devices"),
        "No input devices detected."
    );
}

fn check_layout(snapshot: &InputSnapshot) {
    // Layout get
    let layout_get_req = ControlRequest::Input {
        command: InputCommand::LayoutGet,
    };
    let layout_get_resp = ControlResponse::ok_data(
        "layout",
        serde_json::to_value(&snapshot.keyboard).expect("serialize keyboard snapshot"),
    );
    let layout_human =
        format_response(&layout_get_req, &layout_get_resp, false).expect("layout get");
    assert_contains(
        &layout_human,
        &[
            "Active:     German [DE] (index 1)",
            "Layouts:    2",
            "INDEX  CODE  VARIANT     SHORT  NAME          STATE",
            "1      de    nodeadkeys  DE     German        active",
        ],
    );

    // Layout next without explicit message uses KeyboardLayoutSnapshot data
    let layout_next_req = ControlRequest::Input {
        command: InputCommand::LayoutNext,
    };
    let layout_next_resp = ControlResponse::Ok {
        message: None,
        data: Some(serde_json::to_value(&snapshot.keyboard).expect("serialize keyboard")),
    };
    assert_eq!(
        format_response(&layout_next_req, &layout_next_resp, false).expect("layout next"),
        "Active layout: German [DE] (index 1)"
    );
}

fn check_default_actions() {
    // Default confirmations when server omits message and data
    let empty_ok = ControlResponse::Ok {
        message: None,
        data: None,
    };
    assert_eq!(
        format_response(
            &ControlRequest::Input {
                command: InputCommand::Reload,
            },
            &empty_ok,
            false
        )
        .expect("input reload"),
        "Input configuration reloaded"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Input {
                command: InputCommand::CursorSet {
                    theme: Some("breeze".to_owned()),
                    size: Some(32),
                },
            },
            &empty_ok,
            false
        )
        .expect("cursor set"),
        "Cursor settings updated"
    );
}
