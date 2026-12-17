// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use crate::surface::PanelImeState;
use rune::{Key, KeyEvent, Mods, PointerButton};
use wayland_client::EventQueue;
use xkbcommon::xkb;

use super::pointer::{BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE};

use super::*;

mod harness;
mod ime;
mod touch;

use harness::DispatchHarness;

#[test]
fn translates_linux_pointer_buttons() {
    for (code, button) in [
        (BTN_LEFT, PointerButton::Primary),
        (BTN_RIGHT, PointerButton::Secondary),
        (BTN_MIDDLE, PointerButton::Middle),
        (BTN_SIDE, PointerButton::Back),
        (BTN_EXTRA, PointerButton::Forward),
        (0x118, PointerButton::Other(0x118)),
    ] {
        assert_eq!(translate_linux_button(code), button);
    }
}

#[test]
fn translates_xkb_navigation_text_and_command_chords() {
    let none = Mods::default();
    for (symbol, text, key) in [
        (xkb::keysyms::KEY_Escape, "", Key::Escape),
        (xkb::keysyms::KEY_Return, "\r", Key::Enter),
        (xkb::keysyms::KEY_BackSpace, "\x08", Key::Backspace),
        (xkb::keysyms::KEY_F5, "", Key::Function(5)),
        (xkb::keysyms::KEY_a, "a", Key::Text("a".to_owned())),
    ] {
        assert_eq!(
            translate_xkb_key(symbol, text, none),
            Some(KeyEvent::from(key))
        );
    }

    let ctrl = Mods {
        ctrl: true,
        cmd: true,
        ..Mods::default()
    };
    assert_eq!(
        translate_xkb_key(xkb::keysyms::KEY_c, "\x03", ctrl),
        Some(KeyEvent {
            key: Key::Command('c'),
            mods: ctrl,
        })
    );

    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    assert_eq!(
        translate_xkb_key(xkb::keysyms::KEY_3, "", alt),
        Some(KeyEvent {
            key: Key::Text("3".to_owned()),
            mods: alt,
        })
    );
}

#[test]
fn xkb_keymap_loader_uses_pread_without_mutating_shared_file_offset() {
    use std::io::{Seek, SeekFrom, Write};

    let mut tmp = tempfile::tempfile().expect("create tempfile");
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap =
        xkb::Keymap::new_from_names(&ctx, "", "", "us", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .expect("compile default us keymap");
    let mut raw = keymap
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        .into_bytes();
    raw.push(0); // NUL terminator as sent by wl_keyboard.keymap

    tmp.write_all(&raw).expect("write keymap");
    // Advance the shared open file description offset to a non-zero sentinel position (as
    // Smithay's keymap memfd may be left at EOF after writing).
    let sentinel_offset = 17_u64.min(raw.len() as u64);
    tmp.seek(SeekFrom::Start(sentinel_offset))
        .expect("seek to sentinel");

    let dup_fd = OwnedFd::from(tmp.try_clone().expect("dup fd"));
    let mut xkb_state = XkbState::new();
    xkb_state.load_keymap_fd(dup_fd, raw.len() as u32);

    assert!(
        xkb_state.keymap.is_some() && xkb_state.state.is_some(),
        "keymap must compile even when shared file offset is non-zero"
    );
    assert_eq!(
        tmp.stream_position().expect("read offset"),
        sentinel_offset,
        "pread must not mutate the compositor's shared open file description offset"
    );
}

#[test]
fn quit_session_returns_false_when_manager_is_unbound() {
    let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
    let conn = Connection::from_socket(client_sock).expect("wayland connection");
    let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
    let state = WaylandShellState::new(queue.handle());

    assert_eq!(state.manager_version(), 0);
    assert!(
        !state.quit_session(),
        "quit_session must return false when kylver_shell_manager_v1 is unbound"
    );
    assert!(
        !state.set_night_light(true, 4000, "manual"),
        "set_night_light must return false when kylver_shell_manager_v1 is unbound"
    );
    assert_unbound_power_requests(&state);
    assert!(
        !state.switch_keyboard_layout(1),
        "switch_keyboard_layout must return false when kylver_shell_manager_v1 is unbound"
    );
    assert!(
        !state.set_keyboard_layout_index(0),
        "set_keyboard_layout_index must return false when kylver_shell_manager_v1 is unbound"
    );
    assert!(
        !state.sync_activity_snapshot("{}"),
        "sync_activity_snapshot must return false when kylver_shell_manager_v1 is unbound"
    );
}

fn assert_unbound_power_requests(state: &WaylandShellState) {
    assert!(
        !state.set_dpms(DpmsMode::Off, None),
        "set_dpms must return false when kylver_shell_manager_v1 is unbound"
    );
    assert!(
        !state.request_lock(),
        "request_lock must return false when kylver_shell_manager_v1 is unbound"
    );
}

#[test]
fn registry_dispatch_negotiates_shell_manager_version_and_gates_quit_session() {
    for (
        advertised_version,
        expected_bound,
        expected_quit_session,
        expected_night_light,
        expected_v4,
        expected_v5,
        expected_v6,
    ) in [
        (1_u32, 1_u32, false, false, false, false, false),
        (2, 2, true, false, false, false, false),
        (3, 3, true, true, false, false, false),
        (4, 4, true, true, true, false, false),
        (5, 5, true, true, true, true, false),
        (6, 6, true, true, true, true, true),
        (7, 6, true, true, true, true, true),
    ] {
        let mut h = DispatchHarness::new();
        h.global(1, "kylver_shell_manager_v1", advertised_version);
        let state = &h.state;
        assert_eq!(
            state.manager_version(),
            expected_bound,
            "advertised version {advertised_version} should negotiate manager_version={expected_bound}"
        );
        assert_eq!(
            state.quit_session(),
            expected_quit_session,
            "advertised version {advertised_version} should return quit_session={expected_quit_session}"
        );
        assert_eq!(
            state.set_night_light(true, 3800, "manual"),
            expected_night_light,
            "advertised version {advertised_version} should return set_night_light={expected_night_light}"
        );
        assert_power_support(state, advertised_version, expected_v4);
        assert_eq!(
            state.switch_keyboard_layout(1),
            expected_v5,
            "advertised version {advertised_version} should return switch_keyboard_layout={expected_v5}"
        );
        assert_eq!(
            state.set_keyboard_layout_index(1),
            expected_v5,
            "advertised version {advertised_version} should return set_keyboard_layout_index={expected_v5}"
        );
        assert_eq!(
            state.sync_activity_snapshot("{}"),
            expected_v6,
            "advertised version {advertised_version} should return sync_activity_snapshot={expected_v6}"
        );
    }
}

fn assert_power_support(state: &WaylandShellState, advertised_version: u32, expected_v4: bool) {
    assert_eq!(
        state.set_dpms(DpmsMode::Off, None),
        expected_v4,
        "advertised version {advertised_version} should return set_dpms={expected_v4}"
    );
    assert_eq!(
        state.request_lock(),
        expected_v4,
        "advertised version {advertised_version} should return request_lock={expected_v4}"
    );
}

#[test]
fn ext_idle_notifier_binds_rearms_and_filters_stale_generation_events() {
    let mut h = DispatchHarness::new();
    // Before seat + ext_idle_notifier_v1 are bound, registration returns false.
    assert!(!h.state.has_idle_notifier());
    assert!(
        !h.state
            .register_idle_timeout(IdleNotificationKind::Dim, 10_000)
    );

    // Bind wl_seat and ext_idle_notifier_v1 (v3 advertised clamps to v2).
    h.global(10, "wl_seat", 7);
    h.global(11, "ext_idle_notifier_v1", 3);
    assert!(h.state.has_idle_notifier());
    assert!(
        h.state
            .register_idle_timeout(IdleNotificationKind::Dim, 60_000)
    );
    let first_gen = h.state.idle_notifications[&IdleNotificationKind::Dim].0;

    // Re-arming advances generation; stale events from `first_gen` must be ignored.
    assert!(
        h.state
            .register_idle_timeout(IdleNotificationKind::Dim, 120_000)
    );
    let (second_gen, proxy) = h.state.idle_notifications[&IdleNotificationKind::Dim].clone();
    assert!(second_gen > first_gen);

    <WaylandShellState as Dispatch<ExtIdleNotificationV1, (IdleNotificationKind, u64)>>::event(
        &mut h.state,
        &proxy,
        ext_idle_notification_v1::Event::Idled,
        &(IdleNotificationKind::Dim, first_gen),
        &h.conn,
        &h.queue.handle(),
    );
    assert!(
        h.state.drain_events().is_empty(),
        "stale notification generation must be ignored"
    );

    <WaylandShellState as Dispatch<ExtIdleNotificationV1, (IdleNotificationKind, u64)>>::event(
        &mut h.state,
        &proxy,
        ext_idle_notification_v1::Event::Idled,
        &(IdleNotificationKind::Dim, second_gen),
        &h.conn,
        &h.queue.handle(),
    );
    let events = h.state.drain_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        WaylandEvent::IdleChanged {
            kind: IdleNotificationKind::Dim,
            idled: true
        }
    ));
}

#[test]
fn text_input_v3_binds_regardless_of_registry_global_order_and_cleans_up_on_remove() {
    for manager_first in [true, false] {
        let mut h = DispatchHarness::new();
        let globals = if manager_first {
            [
                ("zwp_text_input_manager_v3", 20_u32, 1_u32),
                ("wl_seat", 21, 7),
            ]
        } else {
            [("wl_seat", 21, 7), ("zwp_text_input_manager_v3", 20, 1)]
        };

        assert!(!h.state.has_text_input());
        for (iface, name, version) in globals {
            h.global(name, iface, version);
        }
        assert!(
            h.state.has_text_input(),
            "zwp_text_input_v3 must bind when manager_first={manager_first}"
        );

        // Enter a surface, then remove the manager global and verify synthetic leave.
        h.global(22, "wl_compositor", 4);
        let surface = h.surface();
        let surface_id = surface.id();
        let ti_proxy = h.state.text_input.clone().expect("text_input");
        h.dispatch(&ti_proxy, zwp_text_input_v3::Event::Enter { surface });
        let _ = h.state.drain_events();

        h.dispatch(
            &h.registry.clone(),
            wl_registry::Event::GlobalRemove { name: 20 },
        );
        assert!(!h.state.has_text_input());
        let events = h.state.drain_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            WaylandEvent::ImeFocus {
                surface_id: sid,
                entered: false,
            } if *sid == surface_id
        ));
    }
}

#[test]
fn text_input_v3_double_buffered_done_ordering_and_leave_reset() {
    let mut h = DispatchHarness::new();
    h.global(1, "wl_compositor", 5);
    h.global(2, "wl_seat", 7);
    h.global(3, "zwp_text_input_manager_v3", 1);
    let surface = h.surface();
    let surface_id = surface.id();
    let ti = h.state.text_input.clone().expect("text_input");

    // Enter emits ImeFocus(entered: true).
    h.dispatch(
        &ti,
        zwp_text_input_v3::Event::Enter {
            surface: surface.clone(),
        },
    );
    let enter_events = h.state.drain_events();
    assert_eq!(enter_events.len(), 1);
    assert!(matches!(
        &enter_events[0],
        WaylandEvent::ImeFocus {
            surface_id: sid,
            entered: true
        } if *sid == surface_id
    ));

    // Buffer preedit, commit, and delete in arbitrary wire order — NOTHING may emit before done.
    h.dispatch(
        &ti,
        zwp_text_input_v3::Event::PreeditString {
            text: Some("語".to_owned()),
            cursor_begin: 0,
            cursor_end: 3,
        },
    );
    h.dispatch(
        &ti,
        zwp_text_input_v3::Event::CommitString {
            text: Some("日本".to_owned()),
        },
    );
    h.dispatch(
        &ti,
        zwp_text_input_v3::Event::DeleteSurroundingText {
            before_length: 2,
            after_length: 1,
        },
    );
    assert!(
        h.state.drain_events().is_empty(),
        "double-buffered IME events must not emit before done"
    );

    // Done flushes in strict protocol order: delete -> commit -> preedit.
    h.dispatch(&ti, zwp_text_input_v3::Event::Done { serial: 0 });
    let done_events = h.state.drain_events();
    assert_eq!(done_events.len(), 3);
    ime::assert_done_edits(&done_events, &surface_id);
    ime::assert_preedit_cleared(&mut h, &ti, &surface_id);
    ime::check_leave_and_reentry(&mut h, &ti, surface);
}

#[test]
fn text_input_v3_plan_sync_detects_changes_clamps_rects_and_sets_password_content_type() {
    let mut h = DispatchHarness::new();
    h.global(1, "wl_compositor", 4);
    let surface_id = h.surface().id();

    let mut ti = TextInputV3State::new();

    // Unfocused: never sends requests.
    assert!(
        ti.plan_sync(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([12, 24, 2, 18]),
        })
        .is_empty()
    );

    let _ = ti.on_enter(surface_id.clone());

    // Disabled right after enter: compositor already starts disabled, no redundant commit.
    assert!(ti.plan_sync(PanelImeState::default()).is_empty());
    assert_eq!(ti.commit_serial(), 0);

    ime::check_normal_field_and_caret(&mut ti);
    ime::check_password_and_blur(&mut ti);

    // Mismatched done serial still applies buffered commit per spec.
    ti.on_commit_string(Some("ok".to_owned()));
    let done = ti.on_done(1);
    assert_eq!(ti.last_done_serial(), Some(1));
    assert_eq!(
        done,
        vec![TextInputEvent::Commit {
            surface_id,
            text: "ok".to_owned(),
        }]
    );
}

#[test]
fn wl_touch_tracks_slots_routes_motion_up_cancel_and_capability_removal() {
    let mut h = DispatchHarness::new();
    h.global(1, "wl_compositor", 5);
    h.global(2, "wl_seat", 7);
    let seat = h.state.seat.clone().expect("seat");
    assert!(!h.state.has_touch());
    h.dispatch(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(wl_seat::Capability::Touch),
        },
    );
    assert!(h.state.has_touch());

    let surf_a = h.surface();
    let surf_b = h.surface();
    let id_a = surf_a.id();
    let id_b = surf_b.id();
    let touch = h.state.touch.clone().expect("touch");

    touch::dispatch_two_contacts(&mut h, &touch, surf_a.clone(), surf_b);
    let events = h.state.drain_events();
    assert_eq!(events.len(), 5);
    touch::assert_touch_starts(&events, &id_a, &id_b);
    touch::assert_touch_finishes(&events, &id_a, &id_b);

    // Removing Touch capability releases wl_touch and cancels any in-flight contact.
    h.dispatch(
        &touch,
        wl_touch::Event::Down {
            serial: 4,
            time: 200,
            surface: surf_a,
            id: 7,
            x: 12.0,
            y: 14.0,
        },
    );
    let _ = h.state.drain_events();

    h.dispatch(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(wl_seat::Capability::empty()),
        },
    );
    assert!(!h.state.has_touch());
    let cap_events = h.state.drain_events();
    assert_eq!(cap_events.len(), 1);
    assert!(matches!(
        &cap_events[0],
        WaylandEvent::Touch {
            surface_id,
            id: 7,
            phase: TouchPhase::Cancelled,
            ..
        } if *surface_id == id_a
    ));
}

#[test]
fn text_input_v3_stale_leave_preserves_new_surface_and_enable_disable_resets_preedit() {
    let mut h = DispatchHarness::new();
    h.global(1, "wl_compositor", 4);
    let surf_a = h.surface().id();
    let surf_b = h.surface().id();

    let mut ti = TextInputV3State::new();
    let _ = ti.on_enter(surf_a.clone());
    let _ = ti.on_enter(surf_b.clone());
    let enabled_state = PanelImeState {
        enabled: true,
        secure: false,
        cursor_rect: Some([10, 20, 2, 18]),
    };
    assert!(!ti.plan_sync(enabled_state).is_empty());

    // Buffer pending commit on surf_b, then receive a stale leave(surf_a): surf_b's focus,
    // pending buffer, and last-sent sync state must all survive intact.
    ti.on_commit_string(Some("残る".to_owned()));
    let leave_ev = ti.on_leave(surf_a);
    assert!(matches!(
        leave_ev,
        TextInputEvent::Focus { entered: false, .. }
    ));
    assert_eq!(ti.focused_surface(), Some(&surf_b));
    assert!(
        ti.plan_sync(enabled_state).is_empty(),
        "stale leave for another surface must not reset surf_b's last-sent sync state"
    );
    let done = ti.on_done(1);
    assert_eq!(
        done,
        vec![TextInputEvent::Commit {
            surface_id: surf_b.clone(),
            text: "残る".to_owned(),
        }]
    );

    // Start an active preedit, then switch to a password field (emits Enable) -> active_preedit
    // resets so a subsequent empty done emits no spurious empty Preedit.
    ti.on_preedit_string(Some("ん".to_owned()), 0, 3);
    assert_eq!(ti.on_done(1).len(), 1);
    let pw_reqs = ti.plan_sync(PanelImeState {
        enabled: true,
        secure: true,
        cursor_rect: None,
    });
    assert!(pw_reqs.contains(&TextInputRequest::Enable));
    assert!(
        ti.on_done(2).is_empty(),
        "Enable must clear active_preedit so an empty done does not emit a stale Preedit(None)"
    );

    // Similarly, Disable resets active_preedit.
    ti.on_preedit_string(Some("あ".to_owned()), 0, 3);
    assert_eq!(ti.on_done(2).len(), 1);
    let disable_reqs = ti.plan_sync(PanelImeState::default());
    assert!(disable_reqs.contains(&TextInputRequest::Disable));
    assert!(
        ti.on_done(3).is_empty(),
        "Disable must clear active_preedit so an empty done does not emit a stale Preedit(None)"
    );
}
