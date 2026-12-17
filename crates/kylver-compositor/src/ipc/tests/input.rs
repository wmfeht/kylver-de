// SPDX-License-Identifier: MIT

use super::*;

use kylver_protocol::ipc::{InputDeviceSummary, InputSnapshot, KeyboardLayoutSnapshot};
use kylver_tokens::{AccelProfile, ClickMethod, InputConfigStore, ScrollMethod, TapButtonMap};

#[test]
fn input_ipc_round_trip_atomic_persistence_reload_and_lock_policy() {
    let temp_dir =
        std::env::temp_dir().join(format!("kylver-ipc-input-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).expect("create temp dir");
    let user_input_path = temp_dir.join("input.toml");

    let display =
        smithay::reexports::wayland_server::Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ipc-input-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;
    state.set_input_store(InputConfigStore::load_from_paths(
        None,
        Some(user_input_path.clone()),
    ));
    let _ = state.take_pending_device_reconfig();

    // Populate a sample device summary so `Devices` and `Status` return structured devices.
    state.set_input_devices(vec![InputDeviceSummary {
        sysname: "event4".to_owned(),
        name: "ELAN Touchscreen".to_owned(),
        kind: "touch".to_owned(),
        vendor_id: 0x04f3,
        product_id: 0x2a1c,
        tap_supported: false,
        natural_scroll_supported: false,
        mapped_output: Some("eDP-1".to_owned()),
    }]);

    persist_keyboard(&mut state, &user_input_path);
    layout_switching(&mut state);
    configure_devices(&mut state);
    device_status(&mut state);
    invalid_commands(&mut state);
    reload_config(&mut state, &user_input_path);
    lock_policy(&mut state);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

fn persist_keyboard(state: &mut KylverState, user_input_path: &Path) {
    // 1. KeyboardSet persists atomically to `input.toml` and live-applies XKB layouts + repeat.
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(kb_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::KeyboardSet {
                layout: Some("us,de,fr".to_owned()),
                variant: Some(",nodeadkeys,".to_owned()),
                model: Some("pc105".to_owned()),
                options: Some("grp:win_space_toggle".to_owned()),
                repeat_delay: Some(300),
                repeat_rate: Some(45),
            },
        },
    )
    else {
        panic!("KeyboardSet must succeed");
    };
    let kb: KeyboardLayoutSnapshot = serde_json::from_value(kb_data).expect("decode kb");
    assert_eq!(kb.layouts.len(), 3);
    assert_eq!(kb.active_index, 0);
    assert_eq!(kb.active_short_code, "US");
    assert_eq!(kb.repeat_delay, 300);
    assert_eq!(kb.repeat_rate, 45);
    assert!(
        user_input_path.is_file(),
        "input.toml must be written atomically"
    );
    let saved_toml = std::fs::read_to_string(user_input_path).expect("read persisted toml");
    assert!(saved_toml.contains("layout = \"us,de,fr\""));

    // 2. Invalid XKB layout must fail cleanly WITHOUT corrupting live state or `input.toml`.
    let DispatchOutcome::Immediate(ControlResponse::Err { .. }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::KeyboardSet {
                layout: Some("nonexistent_bogus_layout_xyz".to_owned()),
                variant: None,
                model: None,
                options: None,
                repeat_delay: None,
                repeat_rate: None,
            },
        },
    ) else {
        panic!("invalid XKB layout must be rejected");
    };
    assert_eq!(state.xkb_runtime.layout_count(), 3);
    let saved_after_err = std::fs::read_to_string(user_input_path).expect("read toml");
    assert!(saved_after_err.contains("layout = \"us,de,fr\""));
}

fn layout_switching(state: &mut KylverState) {
    // 3. LayoutNext / LayoutPrev / LayoutSet (by short code, code, and index) + LayoutGet.
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(next_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::LayoutNext,
        },
    )
    else {
        panic!("LayoutNext must succeed");
    };
    let next_kb: KeyboardLayoutSnapshot = serde_json::from_value(next_data).expect("kb");
    assert_eq!(next_kb.active_index, 1);
    assert_eq!(next_kb.active_short_code, "DE");

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(fr_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::LayoutSet {
                target: "FR".to_owned(),
            },
        },
    )
    else {
        panic!("LayoutSet(FR) must succeed");
    };
    let fr_kb: KeyboardLayoutSnapshot = serde_json::from_value(fr_data).expect("kb");
    assert_eq!(fr_kb.active_index, 2);
    assert_eq!(fr_kb.active_short_code, "FR");

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(prev_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::LayoutPrev,
        },
    )
    else {
        panic!("LayoutPrev must succeed");
    };
    let prev_kb: KeyboardLayoutSnapshot = serde_json::from_value(prev_data).expect("kb");
    assert_eq!(prev_kb.active_index, 1);

    let DispatchOutcome::Immediate(ControlResponse::Err { .. }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::LayoutSet {
                target: "unknown-layout".to_owned(),
            },
        },
    ) else {
        panic!("unknown LayoutSet target must fail");
    };
}

fn configure_devices(state: &mut KylverState) {
    // 4. TouchpadSet, PointerSet, and CursorSet persist and flag device reconfig / cursor gen.
    let _ = state.take_pending_device_reconfig();
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::TouchpadSet {
                tap: Some(false),
                tap_button_map: Some(TapButtonMap::Lmr),
                natural_scroll: Some(false),
                click_method: Some(ClickMethod::ButtonAreas),
                scroll_method: Some(ScrollMethod::Edge),
                dwt: Some(false),
                accel_speed: Some(0.4),
                accel_profile: Some(AccelProfile::Flat),
                middle_emulation: Some(true),
                left_handed: Some(true),
                scroll_factor: Some(1.75),
            },
        },
    ) else {
        panic!("TouchpadSet must succeed");
    };
    assert!(state.take_pending_device_reconfig());
    let tp = state.input_config().touchpad;
    assert!(!tp.tap);
    assert_eq!(tp.tap_button_map, TapButtonMap::Lmr);
    assert_eq!(tp.click_method, ClickMethod::ButtonAreas);
    assert_eq!(tp.scroll_method, ScrollMethod::Edge);
    assert!((tp.scroll_factor - 1.75).abs() < 1e-6);

    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::PointerSet {
                accel_speed: Some(-0.25),
                accel_profile: Some(AccelProfile::Flat),
                natural_scroll: Some(true),
                left_handed: Some(false),
                middle_emulation: Some(true),
                scroll_factor: Some(2.25),
            },
        },
    ) else {
        panic!("PointerSet must succeed");
    };
    assert!(state.take_pending_device_reconfig());
    assert!((state.input_config().pointer.scroll_factor - 2.25).abs() < 1e-6);

    let gen_before = state.cursor_generation();
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::CursorSet {
                theme: Some("breeze".to_owned()),
                size: Some(32),
            },
        },
    ) else {
        panic!("CursorSet must succeed");
    };
    assert_eq!(state.cursor_generation(), gen_before + 1);
    assert_eq!(state.effective_cursor_config(), ("breeze".to_owned(), 32));
}

fn device_status(state: &mut KylverState) {
    // 5. Status & Devices reflect live state.
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(status_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::Status,
        },
    )
    else {
        panic!("Input::Status must succeed");
    };
    let input_snap: InputSnapshot = serde_json::from_value(status_data).expect("decode status");
    assert_eq!(input_snap.cursor.theme, "breeze");
    assert_eq!(input_snap.cursor.size, 32);
    assert_eq!(input_snap.keyboard.active_index, 1);
    assert_eq!(input_snap.devices.len(), 1);
    assert_eq!(input_snap.devices[0].sysname, "event4");
}

fn invalid_commands(state: &mut KylverState) {
    // 6. Range validation rejects out-of-bounds values cleanly.
    for bad_cmd in [
        InputCommand::KeyboardSet {
            layout: None,
            variant: None,
            model: None,
            options: None,
            repeat_delay: Some(10),
            repeat_rate: None,
        },
        InputCommand::TouchpadSet {
            tap: None,
            tap_button_map: None,
            natural_scroll: None,
            click_method: None,
            scroll_method: None,
            dwt: None,
            accel_speed: Some(2.0),
            accel_profile: None,
            middle_emulation: None,
            left_handed: None,
            scroll_factor: None,
        },
        InputCommand::PointerSet {
            accel_speed: None,
            accel_profile: None,
            natural_scroll: None,
            left_handed: None,
            middle_emulation: None,
            scroll_factor: Some(50.0),
        },
        InputCommand::CursorSet {
            theme: None,
            size: Some(128),
        },
    ]
    .into_iter()
    .chain(invalid_themes())
    {
        assert!(
            matches!(
                handle_request(state, ControlRequest::Input { command: bad_cmd }),
                DispatchOutcome::Immediate(ControlResponse::Err { .. })
            ),
            "out-of-range or invalid IPC input mutation must be rejected"
        );
    }
    assert_eq!(
        crate::xwayland::sanitize_cursor_theme("bad\nname"),
        "default"
    );
    assert_eq!(
        crate::xwayland::sanitize_cursor_theme("breeze_cursors"),
        "breeze_cursors"
    );
}

fn reload_config(state: &mut KylverState, user_input_path: &Path) {
    // 7. External edit on disk + `InputCommand::Reload` applies live.
    std::fs::write(
        user_input_path,
        "[keyboard]\nlayout = \"us,de\"\n[cursor]\ntheme = \"Adwaita\"\nsize = 48\n",
    )
    .expect("write external edit");
    let gen_pre_reload = state.cursor_generation();
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::Reload,
        },
    ) else {
        panic!("Input::Reload must succeed");
    };
    assert_eq!(state.cursor_generation(), gen_pre_reload + 1);
    assert_eq!(state.effective_cursor_config(), ("Adwaita".to_owned(), 48));
    assert_eq!(state.xkb_runtime.layout_count(), 2);
}

fn lock_policy(state: &mut KylverState) {
    // 8. Lock-screen policy: LayoutGet/Next/Prev/Set remain allowed while locked, while
    //    Devices/Status/Reload/Set* are strictly denied and public snapshot redacts devices.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    assert!(state.public_compositor_snapshot().input.devices.is_empty());
    assert_eq!(
        state
            .public_compositor_snapshot()
            .input
            .keyboard
            .layouts
            .len(),
        2
    );

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(locked_set_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Input {
            command: InputCommand::LayoutSet {
                target: "de".to_owned(),
            },
        },
    )
    else {
        panic!("LayoutSet(de) must remain allowed while locked");
    };
    let locked_kb: KeyboardLayoutSnapshot =
        serde_json::from_value(locked_set_data).expect("decode locked kb");
    assert_eq!(locked_kb.active_index, 1);
    assert_eq!(locked_kb.active_short_code, "DE");

    for denied in [
        InputCommand::Status,
        InputCommand::Devices,
        InputCommand::Reload,
        InputCommand::CursorSet {
            theme: Some("breeze".to_owned()),
            size: Some(24),
        },
    ] {
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
            handle_request(state, ControlRequest::Input { command: denied })
        else {
            panic!("privileged input command must be denied while locked");
        };
        assert_eq!(message, "session is locked");
    }
}

fn invalid_themes() -> impl Iterator<Item = InputCommand> {
    [
        "evil\ntheme",
        "foo=bar",
        "../escape",
        "sub/dir",
        "sub\\dir",
        ".",
        "..",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(std::iter::once("a".repeat(129)))
    .map(|theme| InputCommand::CursorSet {
        theme: Some(theme),
        size: None,
    })
}
