// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::InputCommand;
use kylver_tokens::{AccelProfile, ClickMethod, ScrollMethod, TapButtonMap};

use super::{ControlRequest, assert_rejected, assert_request};

#[track_caller]
fn assert_input(args: &[&str], command: InputCommand) {
    assert_request(args, ControlRequest::Input { command });
}

#[test]
fn status_devices_and_reload() {
    assert_input(&["input", "status"], InputCommand::Status);
    assert_input(&["input", "devices"], InputCommand::Devices);
    assert_input(&["input", "reload"], InputCommand::Reload);
}

#[test]
fn layout_navigation() {
    assert_input(&["input", "layout", "get"], InputCommand::LayoutGet);
    assert_input(&["input", "layout", "next"], InputCommand::LayoutNext);
    assert_input(&["input", "layout", "prev"], InputCommand::LayoutPrev);
}

#[test]
fn layout_by_name_or_index() {
    for target in ["de", "1"] {
        assert_input(
            &["input", "layout", "set", target],
            InputCommand::LayoutSet {
                target: target.to_owned(),
            },
        );
    }
}

#[test]
fn keyboard_layout_and_repeat_options() {
    assert_input(
        &[
            "input",
            "keyboard",
            "set",
            "--layout",
            "us,de,jp",
            "--variant",
            ",nodeadkeys,",
            "--model",
            "pc105",
            "--options",
            "grp:win_space_toggle,caps:escape",
            "--repeat-delay",
            "200",
            "--repeat-rate",
            "50",
        ],
        InputCommand::KeyboardSet {
            layout: Some("us,de,jp".to_owned()),
            variant: Some(",nodeadkeys,".to_owned()),
            model: Some("pc105".to_owned()),
            options: Some("grp:win_space_toggle,caps:escape".to_owned()),
            repeat_delay: Some(200),
            repeat_rate: Some(50),
        },
    );
}

#[test]
fn keyboard_repeat_bounds_and_empty_options() {
    assert_input(
        &[
            "input",
            "keyboard",
            "set",
            "--options",
            "",
            "--repeat-delay",
            "100",
            "--repeat-rate",
            "0",
        ],
        InputCommand::KeyboardSet {
            layout: None,
            variant: None,
            model: None,
            options: Some(String::new()),
            repeat_delay: Some(100),
            repeat_rate: Some(0),
        },
    );
    assert_input(
        &[
            "input",
            "keyboard",
            "set",
            "--repeat-delay",
            "2000",
            "--repeat-rate",
            "200",
        ],
        InputCommand::KeyboardSet {
            layout: None,
            variant: None,
            model: None,
            options: None,
            repeat_delay: Some(2000),
            repeat_rate: Some(200),
        },
    );
}

#[test]
fn touchpad_flags_and_negative_acceleration() {
    assert_input(
        &[
            "input",
            "touchpad",
            "set",
            "--tap",
            "true",
            "--tap-button-map",
            "lmr",
            "--natural-scroll",
            "false",
            "--click-method",
            "button-areas",
            "--scroll-method",
            "two-finger",
            "--dwt",
            "on",
            "--accel-speed",
            "-0.35",
            "--accel-profile",
            "flat",
            "--middle-emulation",
            "yes",
            "--left-handed",
            "0",
            "--scroll-factor",
            "1.5",
        ],
        InputCommand::TouchpadSet {
            tap: Some(true),
            tap_button_map: Some(TapButtonMap::Lmr),
            natural_scroll: Some(false),
            click_method: Some(ClickMethod::ButtonAreas),
            scroll_method: Some(ScrollMethod::TwoFinger),
            dwt: Some(true),
            accel_speed: Some(-0.35),
            accel_profile: Some(AccelProfile::Flat),
            middle_emulation: Some(true),
            left_handed: Some(false),
            scroll_factor: Some(1.5),
        },
    );
}

#[test]
fn touchpad_alternative_button_and_scroll_methods() {
    assert_input(
        &[
            "input",
            "touchpad",
            "set",
            "--tap-button-map",
            "lrm",
            "--click-method",
            "clickfinger",
            "--scroll-method",
            "edge",
            "--accel-profile",
            "adaptive",
        ],
        InputCommand::TouchpadSet {
            tap: None,
            tap_button_map: Some(TapButtonMap::Lrm),
            natural_scroll: None,
            click_method: Some(ClickMethod::Clickfinger),
            scroll_method: Some(ScrollMethod::Edge),
            dwt: None,
            accel_speed: None,
            accel_profile: Some(AccelProfile::Adaptive),
            middle_emulation: None,
            left_handed: None,
            scroll_factor: None,
        },
    );
}

#[test]
fn touchpad_disabled_click_and_scroll_modes() {
    assert_input(
        &[
            "input",
            "touchpad",
            "set",
            "--click-method",
            "none",
            "--scroll-method",
            "on-button-down",
        ],
        InputCommand::TouchpadSet {
            tap: None,
            tap_button_map: None,
            natural_scroll: None,
            click_method: Some(ClickMethod::None),
            scroll_method: Some(ScrollMethod::OnButtonDown),
            dwt: None,
            accel_speed: None,
            accel_profile: None,
            middle_emulation: None,
            left_handed: None,
            scroll_factor: None,
        },
    );
    assert_input(
        &["input", "touchpad", "set", "--scroll-method", "no-scroll"],
        InputCommand::TouchpadSet {
            tap: None,
            tap_button_map: None,
            natural_scroll: None,
            click_method: None,
            scroll_method: Some(ScrollMethod::NoScroll),
            dwt: None,
            accel_speed: None,
            accel_profile: None,
            middle_emulation: None,
            left_handed: None,
            scroll_factor: None,
        },
    );
}

#[test]
fn pointer_flags_and_speed_bounds() {
    assert_input(
        &[
            "input",
            "pointer",
            "set",
            "--accel-speed",
            "-1.0",
            "--accel-profile",
            "flat",
            "--natural-scroll",
            "true",
            "--left-handed",
            "true",
            "--middle-emulation",
            "false",
            "--scroll-factor",
            "0.1",
        ],
        InputCommand::PointerSet {
            accel_speed: Some(-1.0),
            accel_profile: Some(AccelProfile::Flat),
            natural_scroll: Some(true),
            left_handed: Some(true),
            middle_emulation: Some(false),
            scroll_factor: Some(0.1),
        },
    );
    assert_input(
        &[
            "input",
            "pointer",
            "set",
            "--accel-speed",
            "1.0",
            "--scroll-factor",
            "10.0",
        ],
        InputCommand::PointerSet {
            accel_speed: Some(1.0),
            accel_profile: None,
            natural_scroll: None,
            left_handed: None,
            middle_emulation: None,
            scroll_factor: Some(10.0),
        },
    );
}

#[test]
fn cursor_theme_and_size_bounds() {
    assert_input(
        &[
            "input", "cursor", "set", "--theme", "Adwaita", "--size", "32",
        ],
        InputCommand::CursorSet {
            theme: Some("Adwaita".to_owned()),
            size: Some(32),
        },
    );
    for (raw, size) in [("16", 16), ("64", 64)] {
        assert_input(
            &["input", "cursor", "set", "--size", raw],
            InputCommand::CursorSet {
                theme: None,
                size: Some(size),
            },
        );
    }
}

#[track_caller]
fn assert_invalid_values(device: &str, flag: &str, values: &[&str]) {
    for value in values {
        assert_rejected(&[&["input", device, "set", flag, value]]);
    }
}

#[test]
fn rejects_incomplete_input_and_invalid_layout() {
    assert_rejected(&[
        &["input"],
        &["input", "layout"],
        &["input", "layout", "set"],
        &["input", "layout", "set", "   "],
    ]);
}

#[test]
fn rejects_invalid_keyboard_options() {
    assert_rejected(&[
        &["input", "keyboard"],
        &["input", "keyboard", "set"],
        &["input", "keyboard", "set", "--layout", "  "],
    ]);
    assert_invalid_values("keyboard", "--repeat-delay", &["99", "2001", "-10"]);
    assert_invalid_values("keyboard", "--repeat-rate", &["-1", "201"]);
}

#[test]
fn rejects_invalid_touchpad_options() {
    assert_rejected(&[
        &["input", "touchpad"],
        &["input", "touchpad", "set"],
        &["input", "touchpad", "set", "--tap", "maybe"],
        &["input", "touchpad", "set", "--tap-button-map", "rlm"],
        &["input", "touchpad", "set", "--click-method", "invalid"],
        &[
            "input",
            "touchpad",
            "set",
            "--scroll-method",
            "three-finger",
        ],
        &["input", "touchpad", "set", "--accel-profile", "linear"],
    ]);
    assert_invalid_values(
        "touchpad",
        "--accel-speed",
        &["-1.01", "1.01", "NaN", "inf", "-inf"],
    );
    assert_invalid_values(
        "touchpad",
        "--scroll-factor",
        &["0.09", "10.01", "-1.0", "NaN", "inf"],
    );
}

#[test]
fn rejects_invalid_pointer_options() {
    assert_rejected(&[&["input", "pointer"], &["input", "pointer", "set"]]);
    assert_invalid_values("pointer", "--accel-speed", &["1.5", "-2.0", "NaN"]);
    assert_invalid_values("pointer", "--scroll-factor", &["0.0", "12.0", "inf"]);
    assert_invalid_values("pointer", "--natural-scroll", &["nope"]);
}

#[test]
fn rejects_invalid_cursor_options() {
    assert_rejected(&[
        &["input", "cursor"],
        &["input", "cursor", "set"],
        &["input", "cursor", "set", "--theme", "   "],
    ]);
    assert_invalid_values("cursor", "--size", &["15", "65", "0", "-24", "large"]);
}
