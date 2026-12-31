// SPDX-License-Identifier: MIT

use crate::harness::*;
use smithay::{backend::input::KeyState, input::keyboard::xkb};
use std::os::unix::net::UnixStream;

pub(super) fn check_keybinds_and_keymaps(mut server: Server) {
    // 1. Connect trusted shell client to observe `Effect::ToggleLauncher` (`Super+Space`).
    let (_shell_server_client, mut shell) = Shell::connect_shell(&mut server);

    // 2. Connect Client A, map window, and give it keyboard focus.
    let (mut app, _win) = App::focused(&mut server, "server wl_surface");

    // 3. Connect virtual keyboard with standard `us` keymap.
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = compile_keymap(&xkb_ctx, "us", "compile us keymap");

    let us_keymap_text = VirtualKeymap::new(&us_keymap);
    let mut vk_cli = server.virtual_keyboard(&us_keymap_text);

    // Exercise both wire encodings of the launcher shortcut (#65).
    for chord in [SuperSpace::Keys, SuperSpace::Modifiers] {
        shell.events.launcher_commands.clear();
        app.events.keys.clear();
        server.send(&mut vk_cli, &chord.messages());
        shell.pump(&mut server);
        app.pump(&mut server);
        chord.check(&server, &app, &shell);
    }
    type_normal_key(&mut server, &mut app, &mut vk_cli);
    check_custom_layout(&mut server, &mut app, &xkb_ctx);
}

enum SuperSpace {
    Keys,
    Modifiers,
}

impl SuperSpace {
    fn messages(&self) -> Vec<u8> {
        match self {
            Self::Keys => {
                let mut chord_a = Vec::new();
                chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[100, EVDEV_KEY_LEFTMETA, 1]));
                chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[110, EVDEV_KEY_SPACE, 1]));
                chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[120, EVDEV_KEY_SPACE, 0]));
                chord_a.extend_from_slice(&wl_msg_u32s(5, 1, &[130, EVDEV_KEY_LEFTMETA, 0]));
                chord_a
            }
            // Like `wtype -M logo -k space -m logo`, without pressing LEFTMETA.
            Self::Modifiers => {
                let mut chord_b = Vec::new();
                chord_b.extend_from_slice(&wl_msg_u32s(5, 2, &[0x40, 0, 0, 0])); // modifiers(Super)
                chord_b.extend_from_slice(&wl_msg_u32s(5, 1, &[200, EVDEV_KEY_SPACE, 1]));
                chord_b.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_SPACE, 0]));
                chord_b.extend_from_slice(&wl_msg_u32s(5, 2, &[0, 0, 0, 0])); // modifiers(clear)
                chord_b
            }
        }
    }

    fn check(&self, server: &Server, app: &App, shell: &Shell) {
        match self {
            Self::Keys => {
                assert_intercepted(app, shell, "Super+Space", "key LEFTMETA");
                assert!(
                    !server.state.modifiers.logo,
                    "Super modifier must be released after key(LEFTMETA, 0)"
                );
            }
            Self::Modifiers => {
                assert_intercepted(app, shell, "modifiers(Super)+Space", "modifiers(0x40)");
                assert_eq!(
                    server.state.modifiers.serialized.depressed, 0,
                    "modifiers(0) must clear depressed Super modifier"
                );
            }
        }
    }
}

fn type_normal_key(server: &mut Server, app: &mut App, vk_cli: &mut UnixStream) {
    // 6. Case C: Normal non-keybind typing (`KEY_A`) still reaches the focused client.
    app.events.keys.clear();
    let mut type_a = Vec::new();
    type_a.extend_from_slice(&wl_msg_u32s(5, 1, &[300, EVDEV_KEY_A, 1]));
    type_a.extend_from_slice(&wl_msg_u32s(5, 1, &[310, EVDEV_KEY_A, 0]));
    server.send(vk_cli, &type_a);
    app.pump(server);
    assert!(
        app.events.keys.iter().any(|k| {
            k.key == EVDEV_KEY_A && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_a)
        }),
        "normal virtual keyboard typing must reach focused client; got {:?}",
        app.events.keys
    );
}

fn check_custom_layout(server: &mut Server, app: &mut App, xkb_ctx: &xkb::Context) {
    // 7. Case D: Custom `wtype`-style keymap (German layout where EVDEV_KEY_Y produces 'z')
    //    delivers the custom keysym to Client A, and destroying the VK restores the physical `us`
    //    keymap so subsequent physical EVDEV_KEY_Y produces 'y' again.
    let de_keymap = compile_keymap(xkb_ctx, "de", "compile de keymap");

    let de_keymap_text = VirtualKeymap::new(&de_keymap);
    let mut vk_custom = server.virtual_keyboard(&de_keymap_text);
    app.events.keys.clear();
    let mut type_y = Vec::new();
    type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[400, EVDEV_KEY_Y, 1]));
    type_y.extend_from_slice(&wl_msg_u32s(5, 1, &[410, EVDEV_KEY_Y, 0]));
    server.send(&mut vk_custom, &type_y);
    app.pump(server);
    assert!(
        app.events.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_z)
        }),
        "custom virtual keyboard keymap must deliver 'z' for EVDEV_KEY_Y; got {:?}",
        app.events.keys
    );

    // Destroy custom VK -> physical `us` keymap must be restored!
    server.send(&mut vk_custom, &wl_msg_u32s(5, 3, &[]));
    app.pump(server);
    app.events.keys.clear();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Pressed, 500);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Y), KeyState::Released, 510);
    app.pump(server);
    assert!(
        app.events.keys.iter().any(|k| {
            k.key == EVDEV_KEY_Y && k.pressed && k.keysym_raw == Some(xkb::keysyms::KEY_y)
        }),
        "physical keymap must be restored to 'us' ('y') after custom VK destroy; got {:?}",
        app.events.keys
    );
}

pub(super) fn check_device_cleanup(mut server: Server) {
    // Connect Client A, map window, and focus it.
    let (mut app, _win) = App::focused(&mut server, "server wl_surface");

    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = compile_keymap(&xkb_ctx, "us", "compile us keymap");

    let us_keymap_text = VirtualKeymap::new(&us_keymap);

    let (mut vk1, hold_ctrl) = hold_control(&mut server, &mut app, &us_keymap_text);
    destroy_while_held(&mut server, &mut app, &mut vk1);
    disconnect_while_held(&mut server, &mut app, &us_keymap_text, &hold_ctrl);
    disconnect_modifiers_only(&mut server, &mut app, &us_keymap_text);
    preserve_other_devices(&mut server, &mut app, &us_keymap_text, &hold_ctrl);
}

fn hold_control(
    server: &mut Server,
    app: &mut App,
    us_keymap_text: &VirtualKeymap,
) -> (UnixStream, Vec<u8>) {
    // 1. Explicit `destroy` mid-press: press LEFTCTRL + modifiers(Ctrl=0x04), then destroy().
    let mut vk1 = server.virtual_keyboard(us_keymap_text);
    app.events.keys.clear();
    app.events.modifiers_log.clear();
    let mut hold_ctrl = Vec::new();
    hold_ctrl.extend_from_slice(&wl_msg_u32s(5, 1, &[100, EVDEV_KEY_LEFTCTRL, 1]));
    hold_ctrl.extend_from_slice(&wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]));
    server.send(&mut vk1, &hold_ctrl);
    app.pump(server);
    assert!(
        server.state.modifiers.ctrl && server.state.modifiers.serialized.depressed == 0x04,
        "Ctrl must be depressed while VK holds LEFTCTRL; got {:?}",
        server.state.modifiers
    );
    assert_depressed(
        app,
        0x04,
        "Client A must observe depressed=4 while VK holds Ctrl",
    );

    (vk1, hold_ctrl)
}

fn destroy_while_held(server: &mut Server, app: &mut App, vk1: &mut UnixStream) {
    app.events.keys.clear();
    app.events.modifiers_log.clear();
    server.send(vk1, &wl_msg_u32s(5, 3, &[])); // destroy
    app.pump(server);

    assert_ctrl_released(server, app, "explicit destroy");
}

fn disconnect_while_held(
    server: &mut Server,
    app: &mut App,
    us_keymap_text: &VirtualKeymap,
    hold_ctrl: &[u8],
) {
    // 2. Abrupt client disconnect mid-press (no `destroy` request): press LEFTCTRL + modifiers(Ctrl),
    //    then drop the socket.
    let mut vk2 = server.virtual_keyboard(us_keymap_text);
    server.send(&mut vk2, hold_ctrl);
    app.pump(server);
    assert!(server.state.modifiers.ctrl);

    app.events.keys.clear();
    app.events.modifiers_log.clear();
    drop(vk2);
    server.dispatch_disconnects();
    app.pump(server);

    assert_ctrl_released(server, app, "client disconnect");
}

fn assert_ctrl_released(server: &Server, app: &App, cause: &str) {
    assert!(
        !server.state.modifiers.ctrl && server.state.modifiers.serialized.depressed == 0,
        "{cause} must clear stuck Ctrl modifier; got {:?}",
        server.state.modifiers
    );
    assert!(
        app.events
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_LEFTCTRL && !k.pressed),
        "{cause} must emit LEFTCTRL release to focused client; got {:?}",
        app.events.keys
    );
    assert_depressed(
        app,
        0,
        &format!("{cause} must reset client modifiers to depressed=0"),
    );
}

fn disconnect_modifiers_only(server: &mut Server, app: &mut App, us_keymap_text: &VirtualKeymap) {
    // 3. Modifiers-only virtual keyboard (never pressed a key) disconnecting MUST also clear mods.
    let mut vk3 = server.virtual_keyboard(us_keymap_text);
    server.send(&mut vk3, &wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]));
    app.pump(server);
    assert!(server.state.modifiers.ctrl);
    app.events.modifiers_log.clear();
    drop(vk3);
    server.dispatch_disconnects();
    app.pump(server);
    assert!(
        !server.state.modifiers.ctrl && server.state.modifiers.serialized.depressed == 0,
        "disconnect of modifiers-only VK must clear Ctrl; got {:?}",
        server.state.modifiers
    );
    assert_depressed(
        app,
        0,
        "disconnect of modifiers-only VK must broadcast depressed=0",
    );
}

fn preserve_other_devices(
    server: &mut Server,
    app: &mut App,
    us_keymap_text: &VirtualKeymap,
    hold_ctrl: &[u8],
) {
    // 4. Multi-VK + physical modifier preservation:
    //    Physical Shift held + vk_a holds Ctrl + vk_b holds Alt.
    //    Disconnecting vk_a clears Ctrl while preserving physical Shift AND vk_b's Alt;
    //    destroying vk_b clears Alt while still preserving physical Shift!
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Pressed, 200);
    assert!(server.state.modifiers.shift);

    let mut vk_a = server.virtual_keyboard(us_keymap_text);
    let mut vk_b = server.virtual_keyboard(us_keymap_text);
    server.send(&mut vk_a, hold_ctrl);
    let mut hold_alt = Vec::new();
    hold_alt.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_LEFTALT, 1]));
    hold_alt.extend_from_slice(&wl_msg_u32s(5, 2, &[0x08, 0, 0, 0]));
    server.send(&mut vk_b, &hold_alt);
    assert!(
        server.state.modifiers.shift && server.state.modifiers.ctrl && server.state.modifiers.alt,
        "physical Shift + vk_a Ctrl + vk_b Alt must all be active; got {:?}",
        server.state.modifiers
    );

    drop(vk_a);
    server.dispatch_disconnects();
    assert!(
        server.state.modifiers.shift && !server.state.modifiers.ctrl && server.state.modifiers.alt,
        "disconnecting vk_a must clear only Ctrl and preserve physical Shift + vk_b Alt; got {:?}",
        server.state.modifiers
    );

    server.send(&mut vk_b, &wl_msg_u32s(5, 3, &[]));
    assert!(
        server.state.modifiers.shift && !server.state.modifiers.ctrl && !server.state.modifiers.alt,
        "destroying vk_b must clear Alt and still preserve physical Shift; got {:?}",
        server.state.modifiers
    );

    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTSHIFT), KeyState::Released, 220);
    app.pump(server);
    assert_eq!(
        server.state.modifiers.serialized.depressed, 0,
        "releasing physical Shift must return depressed modifiers to 0"
    );
}

fn assert_intercepted(app: &App, shell: &Shell, chord: &str, via: &str) {
    assert!(
        shell
            .events
            .launcher_commands
            .iter()
            .any(|(action, _)| action == "toggle"),
        "virtual keyboard Super+Space (via {via} + key SPACE) must trigger Effect::ToggleLauncher; got {:?}",
        shell.events.launcher_commands
    );
    assert!(
        !app.events.keys.iter().any(|k| k.key == EVDEV_KEY_SPACE),
        "intercepted virtual keyboard {chord} must NOT leak SPACE to focused client; got {:?}",
        app.events.keys
    );
}

fn assert_depressed(app: &App, expected: u32, message: &str) {
    assert!(
        app.events
            .modifiers_log
            .last()
            .is_some_and(|m| m.depressed == expected),
        "{message}; got {:?}",
        app.events.modifiers_log
    );
}

pub(super) fn check_keymap_while_locked(mut server: Server) {
    let (mut app, _win) = App::focused(&mut server, "server wl_surface");
    let pre_lock_focus = server.state.keyboard.current_focus();
    assert!(pre_lock_focus.is_some());

    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = compile_keymap(&xkb_ctx, "us", "compile us keymap");
    let us_keymap_text = VirtualKeymap::new(&us_keymap);

    server.state.dispatch(kylver_core::Action::LockSession);
    assert!(server.state.core.is_locked());

    let mut vk_cli = server.virtual_keyboard(&us_keymap_text);
    app.events.keys.clear();
    app.events.modifiers_log.clear();

    let mut locked_input = Vec::new();
    locked_input.extend_from_slice(&wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]));
    locked_input.extend_from_slice(&wl_msg_u32s(5, 1, &[100, EVDEV_KEY_A, 1]));
    locked_input.extend_from_slice(&wl_msg_u32s(5, 1, &[110, EVDEV_KEY_A, 0]));
    server.send(&mut vk_cli, &locked_input);
    app.pump(&mut server);
    assert!(!server.state.modifiers.ctrl);
    assert!(app.events.keys.is_empty());

    let locked_events = drain_raw_events(&mut vk_cli);
    assert!(
        !locked_events.iter().any(|(id, op, _)| *id == 1 && *op == 0),
        "locked key/modifiers must be dropped without wl_display.error: {locked_events:?}"
    );

    server.state.dispatch(kylver_core::Action::SessionUnlocked);
    server.state.keyboard.clone().set_focus(
        &mut server.state,
        pre_lock_focus,
        smithay::utils::SERIAL_COUNTER.next_serial(),
    );
    app.pump(&mut server);
    app.events.keys.clear();
    app.events.modifiers_log.clear();

    let mut unlocked_input = Vec::new();
    unlocked_input.extend_from_slice(&wl_msg_u32s(5, 2, &[0x04, 0, 0, 0]));
    unlocked_input.extend_from_slice(&wl_msg_u32s(5, 1, &[200, EVDEV_KEY_A, 1]));
    unlocked_input.extend_from_slice(&wl_msg_u32s(5, 1, &[210, EVDEV_KEY_A, 0]));
    server.send(&mut vk_cli, &unlocked_input);
    app.pump(&mut server);

    let unlocked_events = drain_raw_events(&mut vk_cli);
    assert!(
        !unlocked_events
            .iter()
            .any(|(id, op, _)| *id == 1 && *op == 0),
        "unlocked key/modifiers after locked keymap upload must not trigger wl_display.error: {unlocked_events:?}"
    );
    assert!(server.state.modifiers.ctrl);
    assert!(
        app.events
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_A && k.pressed),
        "expected KEY_A press after unlock; got {:?}",
        app.events.keys
    );
}
