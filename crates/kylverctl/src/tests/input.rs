// SPDX-License-Identifier: MIT

//! Input state, expected IPC requests, and configuration transitions.

use std::path::Path;

use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, CursorSnapshot, InputCommand, InputDeviceSummary,
    InputSnapshot, KeyboardLayoutSnapshot, XkbLayoutEntry,
};
use kylver_tokens::{AccelProfile, ClickMethod, ScrollMethod, TapButtonMap};

use super::{Exchange, assert_contains, assert_message};

pub(super) fn snapshot() -> InputSnapshot {
    InputSnapshot {
        keyboard: KeyboardLayoutSnapshot {
            active_index: 0,
            active_name: "English (US)".to_owned(),
            active_short_code: "US".to_owned(),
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
                    variant: String::new(),
                    name: "German".to_owned(),
                    short_code: "DE".to_owned(),
                },
            ],
            model: "pc105".to_owned(),
            options: "grp:win_space_toggle".to_owned(),
            repeat_delay: 250,
            repeat_rate: 35,
        },
        cursor: CursorSnapshot {
            theme: "Adwaita".to_owned(),
            size: 24,
        },
        devices: vec![InputDeviceSummary {
            sysname: "event4".to_owned(),
            name: "SynPS/2 Synaptics TouchPad".to_owned(),
            kind: "touchpad".to_owned(),
            vendor_id: 0x0002,
            product_id: 0x0007,
            tap_supported: true,
            natural_scroll_supported: true,
            mapped_output: None,
        }],
    }
}

fn input(command: InputCommand, reply: ControlResponse) -> Exchange {
    (ControlRequest::Input { command }, reply)
}

pub(super) fn requests(snapshot: &InputSnapshot, status: &ControlResponse) -> Vec<Exchange> {
    let devices = ControlResponse::ok_data(
        "input-devices",
        serde_json::to_value(&snapshot.devices).expect("serialize input devices"),
    );
    let layout = ControlResponse::ok_data(
        "input-layout",
        serde_json::to_value(&snapshot.keyboard).expect("serialize keyboard snapshot"),
    );
    let mut expected = vec![
        input(InputCommand::Status, status.clone()),
        input(InputCommand::Status, status.clone()),
        input(InputCommand::Devices, devices),
        input(
            InputCommand::Reload,
            ControlResponse::ok("Input configuration reloaded"),
        ),
        input(InputCommand::LayoutGet, layout),
        input(
            InputCommand::LayoutNext,
            ControlResponse::ok("Switched keyboard layout to German [DE]"),
        ),
        input(
            InputCommand::LayoutPrev,
            ControlResponse::ok("Switched keyboard layout to English (US) [US]"),
        ),
        input(
            InputCommand::LayoutSet {
                target: "de".to_owned(),
            },
            ControlResponse::ok("Switched keyboard layout to German [DE]"),
        ),
    ];
    expected.extend(configuration_requests());
    expected
}

fn configuration_requests() -> Vec<Exchange> {
    vec![
        input(
            InputCommand::KeyboardSet {
                layout: Some("us,de".to_owned()),
                variant: None,
                model: None,
                options: Some("grp:win_space_toggle".to_owned()),
                repeat_delay: Some(220),
                repeat_rate: Some(40),
            },
            ControlResponse::ok("Keyboard configuration updated"),
        ),
        input(
            InputCommand::TouchpadSet {
                tap: Some(true),
                tap_button_map: Some(TapButtonMap::Lmr),
                natural_scroll: Some(true),
                click_method: Some(ClickMethod::Clickfinger),
                scroll_method: Some(ScrollMethod::TwoFinger),
                dwt: Some(true),
                accel_speed: Some(-0.2),
                accel_profile: Some(AccelProfile::Adaptive),
                middle_emulation: Some(false),
                left_handed: Some(false),
                scroll_factor: Some(1.25),
            },
            ControlResponse::ok("Touchpad configuration updated"),
        ),
        input(
            InputCommand::PointerSet {
                accel_speed: Some(0.0),
                accel_profile: Some(AccelProfile::Flat),
                natural_scroll: Some(false),
                left_handed: None,
                middle_emulation: None,
                scroll_factor: Some(1.0),
            },
            ControlResponse::ok("Pointer configuration updated"),
        ),
        input(
            InputCommand::CursorSet {
                theme: Some("breeze".to_owned()),
                size: Some(32),
            },
            ControlResponse::ok("Cursor updated to breeze (32px)"),
        ),
    ]
}

pub(super) fn check_layout_changes(socket: &Path) {
    assert_contains(
        socket,
        &["input", "layout", "get"],
        &["Active:     English (US) [US] (index 0)"],
    );
    assert_message(
        socket,
        &["input", "layout", "next"],
        "Switched keyboard layout to German [DE]",
    );
    assert_message(
        socket,
        &["input", "layout", "prev"],
        "Switched keyboard layout to English (US) [US]",
    );
    assert_message(
        socket,
        &["input", "layout", "set", "de"],
        "Switched keyboard layout to German [DE]",
    );
}

pub(super) fn check_keyboard_and_touchpad(socket: &Path) {
    assert_message(
        socket,
        &[
            "input",
            "keyboard",
            "set",
            "--layout",
            "us,de",
            "--options",
            "grp:win_space_toggle",
            "--repeat-delay",
            "220",
            "--repeat-rate",
            "40",
        ],
        "Keyboard configuration updated",
    );
    assert_message(
        socket,
        &[
            "input",
            "touchpad",
            "set",
            "--tap",
            "true",
            "--tap-button-map",
            "lmr",
            "--natural-scroll",
            "true",
            "--click-method",
            "clickfinger",
            "--scroll-method",
            "two-finger",
            "--dwt",
            "true",
            "--accel-speed",
            "-0.2",
            "--accel-profile",
            "adaptive",
            "--middle-emulation",
            "false",
            "--left-handed",
            "false",
            "--scroll-factor",
            "1.25",
        ],
        "Touchpad configuration updated",
    );
}

pub(super) fn check_pointer_and_cursor(socket: &Path) {
    assert_message(
        socket,
        &[
            "input",
            "pointer",
            "set",
            "--accel-speed",
            "0.0",
            "--accel-profile",
            "flat",
            "--natural-scroll",
            "false",
            "--scroll-factor",
            "1.0",
        ],
        "Pointer configuration updated",
    );
    assert_message(
        socket,
        &[
            "input", "cursor", "set", "--theme", "breeze", "--size", "32",
        ],
        "Cursor updated to breeze (32px)",
    );
}
