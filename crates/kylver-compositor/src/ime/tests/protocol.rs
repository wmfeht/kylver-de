// SPDX-License-Identifier: MIT

use super::wire::{
    ImeGlobals, assert_locked_ime, assert_locked_virtual_keyboard, bind_test_ime, create_ime_popup,
    drain_raw_events, install_ime_grab, parse_registry_globals, raw_write_and_dispatch,
    wl_bind_msg, wl_msg_u32s,
};
use super::{
    probe::{Probe, ShellProbe},
    test_server,
};
use crate::{
    focus::FocusTarget,
    ime::{should_bypass_ime_grab, sync_text_input_focus},
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Size as CoreSize};
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{Keysym, ModifiersState, xkb},
    reexports::wayland_server::Display,
    wayland::security_context::SecurityContext,
};
use std::{os::unix::net::UnixStream, sync::Arc};

#[test]
fn live_ime_and_virtual_keyboard_requests_are_isolated_while_locked_and_duplicate_im_rejected() {
    let (mut display, mut state) =
        test_server("kylver-ime-lock-wire-test", CoreSize::new(1280, 720));
    let mut dh = display.handle();
    // Connect raw privileged IME/VK client #1.
    let (srv1, mut cli1) = UnixStream::pair().expect("pair 1");
    let _c1 = dh
        .insert_client(srv1, Arc::new(ClientState::default()))
        .expect("insert client 1");
    raw_write_and_dispatch(
        &mut cli1,
        &wl_msg_u32s(1, 1, &[2]),
        &mut display,
        &mut state,
    );
    let events1 = drain_raw_events(&mut cli1);
    let globals = parse_registry_globals(&events1, 2);

    let ime = ImeGlobals::from_registry(&globals);
    let setup = ime.setup_ime_and_vk();
    raw_write_and_dispatch(&mut cli1, &setup, &mut display, &mut state);
    let _ = drain_raw_events(&mut cli1);
    assert!(state.ime.has_input_method());

    // Duplicate `get_input_method` from client #2 MUST receive `unavailable` (opcode 6 on
    // `zwp_input_method_v2`) without disrupting client #1.
    let (srv2, mut cli2) = UnixStream::pair().expect("pair 2");
    let _c2 = dh
        .insert_client(srv2, Arc::new(ClientState::default()))
        .expect("insert client 2");
    let dup = ime.duplicate_request();
    raw_write_and_dispatch(&mut cli2, &dup, &mut display, &mut state);
    let dup_events = drain_raw_events(&mut cli2);
    assert!(
        dup_events.iter().any(|(id, op, _)| *id == 5 && *op == 6),
        "duplicate zwp_input_method_v2 must receive `unavailable` event (opcode 6)"
    );
    assert!(
        state.ime.has_input_method(),
        "primary active IME must remain active after duplicate rejection"
    );

    // Lock the session and send EVERY privileged IME & virtual-keyboard request over the wire.
    let _ = kylver_core::reduce(&mut state.core, Action::LockSession);
    assert!(state.core.is_locked());

    assert_locked_ime(&mut cli1, &mut display, &mut state);
    assert_locked_virtual_keyboard(&mut cli1, &mut display, &mut state);
}

#[test]
fn sandboxed_text_input_unknown_wire_enums_do_not_panic_compositor() {
    let (mut display, mut state) =
        test_server("kylver-ime-wenum-dos-test", CoreSize::new(1280, 720));
    let mut dh = display.handle();
    let (_im_cli, im_server_client, seat_name) = bind_test_ime(&mut display, &mut state);
    // 2. Connect a sandboxed client, map an xdg_toplevel so its surface has text-input focus,
    //    and send malformed `WEnum::Unknown(999)` values to `set_text_change_cause` and
    //    `set_content_type`.
    let ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.evil.Sandboxed".to_owned()),
        instance_id: Some("inst-dos".to_owned()),
        creator_client_id: im_server_client.id(),
    };
    let (sbx_srv, mut sbx_cli) = UnixStream::pair().expect("sbx pair");
    let _sbx = dh
        .insert_client(sbx_srv, Arc::new(ClientState::sandboxed(ctx)))
        .expect("insert sandboxed client");
    raw_write_and_dispatch(
        &mut sbx_cli,
        &wl_msg_u32s(1, 1, &[2]),
        &mut display,
        &mut state,
    );
    let sbx_globals = parse_registry_globals(&drain_raw_events(&mut sbx_cli), 2);
    let (comp_name, _) = *sbx_globals.get("wl_compositor").expect("wl_compositor");
    let (wm_name, _) = *sbx_globals.get("xdg_wm_base").expect("xdg_wm_base");
    let (ti_mgr_name, _) = *sbx_globals
        .get("zwp_text_input_manager_v3")
        .expect("zwp_text_input_manager_v3");

    let mut sbx_setup = Vec::new();
    sbx_setup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
    sbx_setup.extend_from_slice(&wl_bind_msg(comp_name, "wl_compositor", 6, 4));
    sbx_setup.extend_from_slice(&wl_bind_msg(wm_name, "xdg_wm_base", 6, 5));
    sbx_setup.extend_from_slice(&wl_bind_msg(ti_mgr_name, "zwp_text_input_manager_v3", 1, 6));
    sbx_setup.extend_from_slice(&wl_msg_u32s(4, 0, &[7])); // create_surface(7)
    sbx_setup.extend_from_slice(&wl_msg_u32s(5, 2, &[8, 7])); // get_xdg_surface(8, 7)
    sbx_setup.extend_from_slice(&wl_msg_u32s(8, 1, &[9])); // get_toplevel(9)
    sbx_setup.extend_from_slice(&wl_msg_u32s(7, 6, &[])); // wl_surface.commit
    sbx_setup.extend_from_slice(&wl_msg_u32s(6, 1, &[10, 3])); // get_text_input(10, seat=3)
    raw_write_and_dispatch(&mut sbx_cli, &sbx_setup, &mut display, &mut state);

    // Focus the sandboxed surface explicitly so Smithay enters `TextInputManagerState::request`.
    let win_id = *state.windows.keys().next().expect("sandboxed toplevel");
    let sbx_surface = state
        .windows
        .get(&win_id)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("sandboxed surface");
    sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(sbx_surface)));

    // Send `enable`, `set_text_change_cause(999)`, `set_content_type(999, 999)`, and `commit`.
    let mut evil = Vec::new();
    evil.extend_from_slice(&wl_msg_u32s(10, 1, &[])); // enable
    evil.extend_from_slice(&wl_msg_u32s(10, 4, &[999])); // set_text_change_cause(Unknown(999))
    evil.extend_from_slice(&wl_msg_u32s(10, 5, &[999, 999])); // set_content_type(Unknown(999), Unknown(999))
    evil.extend_from_slice(&wl_msg_u32s(10, 7, &[])); // commit
    raw_write_and_dispatch(&mut sbx_cli, &evil, &mut display, &mut state);

    assert!(
        state.ime.has_input_method(),
        "compositor must survive unknown WEnum values from sandboxed zwp_text_input_v3 clients"
    );
}

#[test]
fn ime_popup_surface_destroy_prunes_tracked_popups_and_marks_redraw() {
    let (mut display, mut state) =
        test_server("kylver-ime-popup-destroy-test", CoreSize::new(1280, 720));
    let mut dh = display.handle();
    // Create a focused client toplevel first so the IME popup has a parent surface.
    let (app_srv, app_cli) = UnixStream::pair().expect("app pair");
    let _app = dh
        .insert_client(app_srv, Arc::new(ClientState::default()))
        .expect("insert app");
    let mut app = Probe::connect(app_cli, &mut display, &mut state);
    let _app_top = app.create_toplevel();
    app.pump(&mut display, &mut state);

    let win_id = *state.windows.keys().next().expect("app window");
    let server_app_surf = state
        .windows
        .get(&win_id)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("server app surface");
    sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(server_app_surf)));

    let mut im_cli = create_ime_popup(&mut display, &mut state);
    assert_eq!(
        state.ime.popups().len(),
        1,
        "get_input_popup_surface must register popup in ImeState"
    );

    state.needs_redraw = false;
    raw_write_and_dispatch(
        &mut im_cli,
        &wl_msg_u32s(8, 0, &[]),
        &mut display,
        &mut state,
    );
    assert!(
        state.ime.popups().is_empty(),
        "zwp_input_popup_surface_v2::destroy must prune state.ime.popups"
    );
    assert!(
        state.needs_redraw,
        "zwp_input_popup_surface_v2::destroy must set state.needs_redraw = true"
    );
}

fn assert_xf86_bypass() {
    // Check hardware keysyms in `should_bypass_ime_grab`.
    let plain = ModifiersState::default();
    for raw_key in [
        xkb::keysyms::KEY_XF86Display,
        xkb::keysyms::KEY_XF86AudioRaiseVolume,
        xkb::keysyms::KEY_XF86AudioLowerVolume,
        xkb::keysyms::KEY_XF86AudioMute,
        xkb::keysyms::KEY_XF86AudioMicMute,
        xkb::keysyms::KEY_XF86AudioPlay,
        xkb::keysyms::KEY_XF86AudioPause,
        xkb::keysyms::KEY_XF86AudioNext,
        xkb::keysyms::KEY_XF86AudioPrev,
        xkb::keysyms::KEY_XF86AudioStop,
        xkb::keysyms::KEY_XF86MonBrightnessUp,
        xkb::keysyms::KEY_XF86MonBrightnessDown,
        xkb::keysyms::KEY_XF86KbdBrightnessUp,
        xkb::keysyms::KEY_XF86KbdBrightnessDown,
    ] {
        assert!(
            should_bypass_ime_grab(&plain, Keysym::from(raw_key), false, false, false),
            "XF86 hardware key {raw_key:#x} must bypass active IME keyboard grab"
        );
    }
}

#[test]
fn xf86_hardware_keys_bypass_active_ime_keyboard_grab_and_dispatch_to_shell() {
    use std::path::PathBuf;

    assert_xf86_bypass();
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut dh = display.handle();
    let mut state = KylverState::new_with_theme_store(
        dh.clone(),
        "kylver-ime-xf86-bypass-test".to_owned(),
        CoreSize::new(1280, 720),
        false,
        None,
        Some(&workflows_root),
        None,
        kylver_tokens::ThemeStore::load_from_paths(None, None),
    )
    .expect("init state");
    state.headless_mode = true;

    // Connect a trusted shell client to receive `shell_command`.
    let (shell_srv, shell_cli) = UnixStream::pair().expect("shell socket pair");
    let _shell_client = dh
        .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let mut shell = ShellProbe::connect(shell_cli);
    shell.pump(&mut display, &mut state);
    assert!(shell.client.manager.is_some(), "shell manager must bind");
    let _ime_cli = install_ime_grab(&mut display, &mut state);
    // Press plain 'a' (evdev 30 -> XKB 38): must go to IME grab (not shell).
    state.handle_key_event(Keycode::new(30 + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(30 + 8), KeyState::Released, 11);

    // Press unmodified XF86AudioRaiseVolume (evdev 115 -> XKB 123) and
    // XF86MonBrightnessUp (evdev 225 -> XKB 233): must bypass IME grab & dispatch to shell!
    state.handle_key_event(Keycode::new(115 + 8), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(115 + 8), KeyState::Released, 21);
    state.handle_key_event(Keycode::new(225 + 8), KeyState::Pressed, 22);
    state.handle_key_event(Keycode::new(225 + 8), KeyState::Released, 23);

    let layout = state.core.active_layout_id().to_owned();
    state.handle_key_event(Keycode::new(227 + 8), KeyState::Pressed, 24);
    state.handle_key_event(Keycode::new(227 + 8), KeyState::Released, 25);
    assert_ne!(state.core.active_layout_id(), layout, "XF86Display");

    shell.pump(&mut display, &mut state);
    assert_eq!(
        shell.client.commands,
        vec![
            (
                0,
                "audio".to_owned(),
                "volume-step".to_owned(),
                "[5]".to_owned()
            ),
            (
                0,
                "brightness".to_owned(),
                "display-step".to_owned(),
                "[5]".to_owned()
            ),
        ],
        "unmodified XF86AudioRaiseVolume and XF86MonBrightnessUp must bypass active IME grab"
    );
}

#[test]
fn custom_non_super_release_chord_bypasses_active_ime_keyboard_grab() {
    let (mut display, mut state) = test_server(
        "kylver-ime-release-chord-bypass-test",
        CoreSize::new(1280, 720),
    );
    state
        .update_input_override(|ov| {
            ov.shortcuts.get_or_insert_default().release_chord = Some("Ctrl+Alt+Escape".to_owned());
        })
        .expect("set custom release chord");
    let _ime_cli = install_ime_grab(&mut display, &mut state);

    let (app_srv, mut app_cli) = UnixStream::pair().expect("app socket pair");
    let app_client = display
        .handle()
        .insert_client(app_srv, Arc::new(ClientState::default()))
        .expect("insert app client");
    raw_write_and_dispatch(
        &mut app_cli,
        &wl_msg_u32s(1, 1, &[2]),
        &mut display,
        &mut state,
    );
    let globals = parse_registry_globals(&drain_raw_events(&mut app_cli), 2);
    let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat");
    let (comp_name, _) = *globals.get("wl_compositor").expect("wl_compositor");
    let (inhibit_name, _) = *globals
        .get("zwp_keyboard_shortcuts_inhibit_manager_v1")
        .expect("inhibit manager");
    let mut setup = Vec::new();
    setup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
    setup.extend_from_slice(&wl_bind_msg(comp_name, "wl_compositor", 6, 4));
    setup.extend_from_slice(&wl_bind_msg(
        inhibit_name,
        "zwp_keyboard_shortcuts_inhibit_manager_v1",
        1,
        5,
    ));
    setup.extend_from_slice(&wl_msg_u32s(4, 0, &[6]));
    setup.extend_from_slice(&wl_msg_u32s(5, 1, &[7, 6, 3]));
    raw_write_and_dispatch(&mut app_cli, &setup, &mut display, &mut state);

    let wl_surface = app_client
        .object_from_protocol_id::<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>(
            &display.handle(),
            6,
        )
        .expect("app wl_surface");
    let kbd = state.keyboard.clone();
    kbd.set_focus(
        &mut state,
        Some(FocusTarget::Wayland(wl_surface)),
        smithay::utils::SERIAL_COUNTER.next_serial(),
    );
    let _ = display.flush_clients();
    let initial = drain_raw_events(&mut app_cli);
    assert!(
        initial.iter().any(|(obj, op, _)| *obj == 7 && *op == 0),
        "focusing inhibited surface must emit inhibitor.active"
    );

    for (evdev, down, time) in [
        (29_u32, true, 10_u32),
        (56, true, 11),
        (1, true, 12),
        (1, false, 13),
        (56, false, 14),
        (29, false, 15),
    ] {
        let st = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        state.handle_key_event(Keycode::new(evdev + 8), st, time);
    }
    let _ = display.flush_clients();
    let events = drain_raw_events(&mut app_cli);
    assert!(
        events.iter().any(|(obj, op, _)| *obj == 7 && *op == 1),
        "Ctrl+Alt+Escape must bypass active IME grab and emit inhibitor.inactive"
    );
}
