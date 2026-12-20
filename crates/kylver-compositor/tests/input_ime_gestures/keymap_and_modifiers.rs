// SPDX-License-Identifier: MIT

//! Layout changes via IPC, VT pause and restoration after a custom virtual keymap.
use crate::harness::*;
use kylver_compositor::ipc::IpcServer;
use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, InputCommand, KeyboardLayoutSnapshot, send_request,
};
use smithay::{backend::input::KeyState, input::keyboard::xkb};
use std::os::unix::net::UnixStream;
use std::{
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub(super) fn switch_over_ipc(mut server: Server, ipc_sock_path: PathBuf) {
    // Bind real Unix control IPC socket inside temp dir.
    let mut ipc_server = IpcServer::bind(ipc_sock_path.clone()).expect("bind IpcServer");

    assert_initial_layout(&server);
    // Connect Client A, map window, and focus its surface so it receives keymap & modifiers.
    let (mut app, _win) = App::focused(&mut server, "server wl_surface");

    assert!(
        app.events.xkb_state.is_some(),
        "Client A must receive and compile wl_keyboard::keymap"
    );

    check_us_key(&mut server, &mut app);
    switch_layout(&mut server, &mut app, &mut ipc_server, &ipc_sock_path);
    check_german_key(&mut server, &mut app);
}

fn assert_initial_layout(server: &Server) {
    // Verify initial CompositorSnapshot starts at ("US", index 0).
    let snap_before = server.state.compositor_snapshot();
    assert_layout(&snap_before.input.keyboard, 0, "US");
    assert_eq!(snap_before.input.keyboard.layouts.len(), 2);
    assert_eq!(snap_before.input.keyboard.layouts[1].short_code, "DE");
}

fn check_us_key(server: &mut Server, app: &mut App) {
    // Sanity check on group 0 (US): KEY_Y resolves to `'y'`.
    app.events.keys.clear();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 100);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 110);
    app.pump(server);
    let us_press = app
        .events
        .keys
        .iter()
        .find(|k| k.key == EVDEV_KEY_Y && k.pressed)
        .expect("US KEY_Y press");
    assert_eq!(us_press.group, 0);
    assert_eq!(
        us_press.keysym_raw,
        Some(xkb::keysyms::KEY_y),
        "US layout group 0 must resolve KEY_Y to 'y'"
    );
}

fn switch_layout(
    server: &mut Server,
    app: &mut App,
    ipc_server: &mut IpcServer,
    ipc_sock_path: &Path,
) {
    // Send `ControlRequest::Input { command: InputCommand::LayoutNext }` over the REAL IPC socket.
    app.events.modifiers_log.clear();
    let sock_for_thread = ipc_sock_path.to_owned();
    let ipc_client_thread = thread::spawn(move || {
        send_request(
            &sock_for_thread,
            &ControlRequest::Input {
                command: InputCommand::LayoutNext,
            },
        )
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    while !ipc_client_thread.is_finished() {
        let _ = ipc_server.poll(&mut server.state);
        app.pump(server);
        assert!(
            Instant::now() < deadline,
            "timed out waiting for IPC LayoutNext response"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let resp = ipc_client_thread
        .join()
        .expect("IPC client thread panicked")
        .expect("IPC LayoutNext request failed");
    assert!(
        matches!(resp, ControlResponse::Ok { .. }),
        "expected Ok response from LayoutNext, got {resp:?}"
    );
    app.pump(server);
}

fn check_german_key(server: &mut Server, app: &mut App) {
    // Assert snapshot switched to ("DE", index 1) and Client A received `wl_keyboard::modifiers(group = 1)`.
    let snap_after = server.state.compositor_snapshot();
    assert_layout(&snap_after.input.keyboard, 1, "DE");
    assert!(
        app.events.modifiers_log.iter().any(|m| m.group == 1),
        "Client A must receive wl_keyboard::modifiers(group = 1); got {:?}",
        app.events.modifiers_log
    );

    // Press KEY_Y on German layout (group 1) -> resolves to German `'z'` (`KEY_z`).
    app.events.keys.clear();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 200);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 210);
    app.pump(server);
    let de_press = app
        .events
        .keys
        .iter()
        .find(|k| k.key == EVDEV_KEY_Y && k.pressed)
        .expect("DE KEY_Y press");
    assert_eq!(de_press.group, 1);
    assert_eq!(
        de_press.keysym_raw,
        Some(xkb::keysyms::KEY_z),
        "German layout group 1 must resolve KEY_Y to 'z'"
    );
}

pub(super) fn simulate_vt_switch(mut server: Server) {
    let (mut app, _win) = App::focused(&mut server, "server surface");

    request_vt_switch(&mut server, &mut app);
    pause_with_held_modifiers(&mut server, &mut app);
    check_resumed_space(&mut server, &mut app);
}

fn request_vt_switch(server: &mut Server, app: &mut App) {
    // Switch to layout group 1 (DE) and lock CapsLock to verify locked state survives VT pause.
    let _ = server.state.cycle_keyboard_layout(1);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Pressed, 50);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Released, 60);
    app.pump(server);
    assert!(
        server.state.modifiers.caps_lock,
        "CapsLock should be locked before VT switch"
    );

    // Hold Ctrl + Alt and press F2 -> triggers VT switch to VT 2 with modifiers held.
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTCTRL), KeyState::Pressed, 100);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTALT), KeyState::Pressed, 110);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_F2), KeyState::Pressed, 120);
    assert_eq!(
        server.state.pending_vt_switch,
        Some(2),
        "Ctrl+Alt+F2 must request VT switch to VT 2"
    );
    assert_eq!(server.state.take_pending_vt_switch(), Some(2));
    assert!(server.state.modifiers.ctrl && server.state.modifiers.alt);
}

fn pause_with_held_modifiers(server: &mut Server, app: &mut App) {
    // Simulate `SessionEvent::PauseSession` WITHOUT receiving physical key releases.
    app.events.modifiers_log.clear();
    server.state.reset_input_state_for_session_pause();
    app.pump(server);

    assert!(
        !server.state.modifiers.ctrl && !server.state.modifiers.alt,
        "session pause reset must clear depressed ctrl & alt modifiers; got {:?}",
        server.state.modifiers
    );
    assert_paused_locks(server);
    assert!(
        app.events
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == 0 && m.group == 1),
        "focused client must observe depressed == 0 and preserved group == 1; got {:?}",
        app.events.modifiers_log
    );
}

fn check_resumed_space(server: &mut Server, app: &mut App) {
    // Press Space after resume -> normal `' '` delivery with zero phantom Ctrl+Alt modifiers!
    app.events.keys.clear();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Pressed, 200);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Released, 210);
    app.pump(server);
    let space_press = app
        .events
        .keys
        .iter()
        .find(|k| k.key == EVDEV_KEY_SPACE && k.pressed)
        .expect("KEY_SPACE press must reach focused client");
    assert_eq!(
        space_press.mods_depressed, 0,
        "Space must arrive with zero depressed modifiers (no phantom Ctrl+Alt+Space)"
    );
    assert_eq!(
        space_press.keysym_raw,
        Some(xkb::keysyms::KEY_space),
        "Space must resolve cleanly to KEY_space (' ')"
    );
}

pub(super) fn check_physical_keymap_restore(mut server: Server) {
    // Connect Client A, map window, and focus it.
    let (mut app, _win) = App::focused(&mut server, "server wl_surface");

    // 1. Enable physical CapsLock on layout 0 ("us").
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Pressed, 100);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_CAPSLOCK), KeyState::Released, 110);
    assert!(
        server.state.modifiers.caps_lock && server.state.keyboard_locks.caps_lock,
        "physical CapsLock must be active before VK activity; got {:?}",
        server.state.modifiers
    );

    // 2. Connect a second VK (`vk_mod`) holding `modifiers(Ctrl=0x04)` AND a custom-keymap VK
    //    (`vk_custom`, single-layout German keymap where EVDEV_KEY_Y produces 'Z' under CapsLock).
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = compile_keymap(&xkb_ctx, "us", "compile us keymap");

    let de_keymap = compile_keymap(&xkb_ctx, "de", "compile de keymap");

    let us_keymap_text = VirtualKeymap::new(&us_keymap);
    let de_keymap_text = VirtualKeymap::new(&de_keymap);

    let mut vk_mod = server.virtual_keyboard(&us_keymap_text);
    server.send(
        &mut vk_mod,
        &wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]), // modifiers(Ctrl)
    );
    assert!(
        server.state.modifiers.caps_lock && server.state.modifiers.ctrl,
        "CapsLock and vk_mod Ctrl must both be active; got {:?}",
        server.state.modifiers
    );

    let mut vk_custom = server.virtual_keyboard(&de_keymap_text);

    let vk_type_y = type_on_custom_layout(&mut server, &mut app, &mut vk_custom);
    restore_on_physical_input(&mut server, &mut app);
    restore_by_cycling(&mut server, &mut vk_custom, &vk_type_y);
    restore_by_index(&mut server, &mut vk_custom, &vk_type_y);
    disconnect_keyboards(&mut server, vk_mod, vk_custom);
}

fn type_on_custom_layout(
    server: &mut Server,
    app: &mut App,
    vk_custom: &mut UnixStream,
) -> Vec<u8> {
    app.events.keys.clear();
    let mut vk_type_y = Vec::new();
    vk_type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[200, EVDEV_KEY_Y, 1]));
    vk_type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_Y, 0]));
    server.send(vk_custom, &vk_type_y);
    app.pump(server);
    assert!(
        server.state.virtual_keyboards.has_active_virtual_keymap(),
        "custom VK keymap must be active while vk_custom is connected"
    );
    assert!(
        app.events.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_Z)
        }),
        "custom DE VK with CapsLock active must deliver uppercase 'Z'; got {:?}",
        app.events.keys
    );

    vk_type_y
}

fn restore_on_physical_input(server: &mut Server, app: &mut App) {
    // 3. While BOTH `vk_custom` and `vk_mod` remain connected, send a PHYSICAL EVDEV_KEY_Y:
    //    - Physical `us` keymap MUST be restored,
    //    - Physical `CapsLock` MUST stay active (producing uppercase 'Y', NOT 'y'),
    //    - Live `vk_mod` `Ctrl` MUST stay active!
    app.events.keys.clear();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 300);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 310);
    app.pump(server);
    assert!(
        !server.state.virtual_keyboards.has_active_virtual_keymap(),
        "physical keystroke must restore the physical keymap"
    );
    assert!(
        server.state.modifiers.caps_lock
            && server.state.keyboard_locks.caps_lock
            && server.state.modifiers.ctrl,
        "restoring physical keymap on physical input must preserve CapsLock and live vk_mod Ctrl; got {:?}",
        server.state.modifiers
    );
    assert_ctrl_y(app);
}

fn restore_by_cycling(server: &mut Server, vk_custom: &mut UnixStream, vk_type_y: &[u8]) {
    // 4. Re-activate `vk_custom`'s custom keymap, then call `cycle_keyboard_layout(1)` ->
    //    physical `"us,de"` keymap must restore, switch to layout 1 ("DE"), AND preserve BOTH
    //    `CapsLock` and live `vk_mod` `Ctrl`!
    server.send(vk_custom, vk_type_y);
    assert!(server.state.virtual_keyboards.has_active_virtual_keymap());

    let snap_after_cycle = server.state.cycle_keyboard_layout(1);
    assert_layout(&snap_after_cycle, 1, "DE");
    assert!(
        !server.state.virtual_keyboards.has_active_virtual_keymap(),
        "cycle_keyboard_layout must restore physical keymap"
    );
    assert_preserved_locks(server, 1, "cycle_keyboard_layout");
}

fn restore_by_index(server: &mut Server, vk_custom: &mut UnixStream, vk_type_y: &[u8]) {
    // 5. Re-activate `vk_custom`'s custom keymap, then call `set_keyboard_layout_index(0)` ->
    //    must restore physical keymap at group 0 ("US") AND preserve CapsLock + live vk_mod Ctrl!
    server.send(vk_custom, vk_type_y);
    assert!(server.state.virtual_keyboards.has_active_virtual_keymap());

    let snap_after_set = server
        .state
        .set_keyboard_layout_index(0)
        .expect("set layout index 0");
    assert_layout(&snap_after_set, 0, "US");
    assert_preserved_locks(server, 0, "set_keyboard_layout_index");
}

fn disconnect_keyboards(server: &mut Server, vk_mod: UnixStream, vk_custom: UnixStream) {
    // 6. Disconnect `vk_mod` -> Ctrl clears while physical CapsLock remains active!
    drop(vk_mod);
    drop(vk_custom);
    server.dispatch_disconnects();
    assert!(
        server.state.modifiers.caps_lock
            && !server.state.modifiers.ctrl
            && server.state.modifiers.serialized.depressed == 0,
        "disconnecting VKs must clear Ctrl while preserving physical CapsLock; got {:?}",
        server.state.modifiers
    );
}

fn assert_layout(snapshot: &KeyboardLayoutSnapshot, index: u32, code: &str) {
    assert_eq!(snapshot.active_index, index);
    assert_eq!(snapshot.active_short_code, code);
}

fn assert_preserved_locks(server: &Server, group: u32, operation: &str) {
    let state = &server.state;
    assert!(
        state.modifiers.caps_lock
            && state.keyboard_locks.caps_lock
            && state.modifiers.ctrl
            && state.modifiers.serialized.layout_effective == group,
        "{operation} after custom VK must preserve CapsLock, live vk_mod Ctrl, and switch to group {group}; got {:?}",
        state.modifiers
    );
}

fn assert_paused_locks(server: &Server) {
    assert!(
        server.state.modifiers.caps_lock,
        "locked CapsLock must be preserved across VT switch pause"
    );
    assert_eq!(
        server.state.modifiers.serialized.layout_effective, 1,
        "active XKB layout group (1 = DE) must be preserved across VT switch pause"
    );
}

fn assert_ctrl_y(app: &App) {
    assert!(
        app.events.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y
                && k.pressed
                && k.keysym_raw == Some(xkb::keysyms::KEY_Y)
                && (k.mods_depressed & 0x04) != 0
        }),
        "physical EVDEV_KEY_Y after custom VK must decode as uppercase 'Y' with Ctrl depressed; got {:?}",
        app.events.keys
    );
}
