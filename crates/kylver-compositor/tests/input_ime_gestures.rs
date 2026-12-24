// SPDX-License-Identifier: MIT

//! End-to-end headless Wayland integration test suite for Component 04:
//! Input, IME (`zwp_text_input_v3` / `zwp_input_method_v2` / `zwp_virtual_keyboard_v1`),
//! runtime XKB layout switching over IPC, VT-switch modifier hygiene, touchpad gesture
//! arbitration (`zwp_pointer_gestures_v1`), `wl_touch` surface-local delivery, and dynamic
//! `input.toml` cursor hot-reload.
//!
//! Every test runs 100% hermetically against temporary directories cleaned up via RAII `Drop`
//! guards (`TempDir`) with `headless_mode = true`, never touching host `XDG_RUNTIME_DIR`,
//! `XDG_CONFIG_HOME`, or `DBUS_SESSION_BUS_ADDRESS`.

mod common;

use harness::{InputSetup, Server};
use kylver_core::Size;
use tempfile::TempDir;

#[path = "input_ime_gestures/cursor_reload.rs"]
mod cursor_reload;
#[path = "input_ime_gestures/gestures_and_touch.rs"]
mod gestures_and_touch;
#[path = "input_ime_gestures/harness/mod.rs"]
mod harness;
#[path = "input_ime_gestures/ime_grab_and_virtual_keyboard.rs"]
mod ime_grab_and_virtual_keyboard;
#[path = "input_ime_gestures/ime_round_trip.rs"]
mod ime_round_trip;
#[path = "input_ime_gestures/keymap_and_modifiers.rs"]
mod keymap_and_modifiers;
#[path = "input_ime_gestures/popup_grab.rs"]
mod popup_grab;
#[path = "input_ime_gestures/text_input.rs"]
mod text_input;
#[path = "input_ime_gestures/virtual_keyboard.rs"]
mod virtual_keyboard;

// Keep the original libtest names (including --exact filters) and each
// temporary directory alive until the scenario has dropped its clients.
#[test]
fn ime_round_trip_popup_layering_hotkey_priority_and_virtual_keyboard() {
    let tmp = TempDir::new().expect("tempdir");
    let (width, height) = ime_round_trip::OUTPUT;
    let server = Server::new(
        &tmp,
        "kylver-e2e-ime-roundtrip",
        Size::new(width as i32, height as i32),
        InputSetup::default(),
    );
    ime_round_trip::check_popup_and_key_routing(server);
}

#[test]
fn runtime_xkb_switching_over_ipc_socket_updates_snapshot_modifiers_and_keysym() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::two_layouts(&tmp, "kylver-e2e-xkb-ipc");
    keymap_and_modifiers::switch_over_ipc(server, tmp.path().join("kylver-ctl.sock"));
}

#[test]
fn vt_switch_modifier_hygiene_clears_stuck_ctrl_alt_and_delivers_clean_space() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::two_layouts(&tmp, "kylver-e2e-vt-hygiene");
    keymap_and_modifiers::simulate_vt_switch(server);
}

#[test]
fn gesture_arbitration_and_wl_touch_surface_local_coordinates() {
    let tmp = TempDir::new().expect("tempdir");
    let output = (1280, 720);
    let server = Server::new(
        &tmp,
        "kylver-e2e-gestures-touch",
        Size::new(output.0, output.1),
        InputSetup {
            layout: Some("kylver.scroll"),
            input_toml: None,
        },
    );
    gestures_and_touch::check_delivery(server, output);
}

#[test]
fn dynamic_cursor_reload_from_input_toml_watcher_resolves_native_hidpi_64px_frame() {
    let tmp = TempDir::new().expect("tempdir");
    let icons_dir = cursor_reload::write_theme(&tmp);
    let server = Server::new(
        &tmp,
        "kylver-e2e-cursor-reload",
        Size::new(1280, 720),
        InputSetup {
            layout: None,
            input_toml: Some("[cursor]\ntheme = \"InitialTheme\"\nsize = 24\n"),
        },
    );
    cursor_reload::check_hidpi_reload(server, &tmp, icons_dir);
}

#[test]
fn grabbing_xdg_popup_survives_active_ime_keyboard_grab() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::standard(&tmp, "kylver-e2e-ime-popup-grab");
    popup_grab::check_nested_popups(server);
}

#[test]
fn text_input_v3_emits_done_with_matching_serial_after_client_commit() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::standard(&tmp, "kylver-e2e-text-input-done");
    text_input::check_commit_serials(server);
}

#[test]
fn virtual_keyboard_triggers_compositor_keybinds_and_supports_custom_keymaps() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::standard(&tmp, "kylver-e2e-vk-keybinds");
    virtual_keyboard::check_keybinds_and_keymaps(server);
}

#[test]
fn virtual_keyboard_destroy_and_disconnect_release_keys_and_reset_modifiers() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::standard(&tmp, "kylver-e2e-vk-cleanup");
    virtual_keyboard::check_device_cleanup(server);
}

#[test]
fn custom_vk_keymap_restore_preserves_capslock_and_live_vk_modifiers_across_physical_key_and_layout_switch()
 {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::two_layouts(&tmp, "kylver-e2e-vk-restore-locks");
    keymap_and_modifiers::check_physical_keymap_restore(server);
}

#[test]
fn ime_grab_forwards_physical_keys_modifiers_and_capslock_via_virtual_keyboard() {
    let tmp = TempDir::new().expect("tempdir");
    let server = Server::new(
        &tmp,
        "kylver-e2e-ime-vk-forward",
        Size::new(1920, 1080),
        InputSetup {
            layout: None,
            input_toml: Some("[keyboard]\nlayout = \"us\"\n"),
        },
    );
    ime_grab_and_virtual_keyboard::check_forwarding(server);
}
