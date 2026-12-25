// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use crate::surface::PanelImeState;
use rune::{Key, KeyEvent, Mods, PointerButton};
use wayland_client::EventQueue;
use xkbcommon::xkb;

use super::pointer::{BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE};

use super::*;

mod axis;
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
    assert_unbound_hdr_requests(&state);
}

fn assert_unbound_hdr_requests(state: &WaylandShellState) {
    assert!(!state.set_window_hdr(1, "{}"));
    assert!(!state.save_window_hdr(1, "app", "Label", false));
    assert!(!state.reset_window_hdr(1, false));
    assert!(!state.set_output_hdr("DP-1", "{}"));
    let tmp = tempfile::tempfile().expect("tmp fd");
    assert!(!state.set_output_hdr_fd("DP-1", std::os::fd::AsFd::as_fd(&tmp), 0));
    assert!(!state.set_output_hdr_enabled("DP-1", true));
    assert!(!state.confirm_output_hdr("DP-1", true));
    assert!(!state.set_hdr_ab_compare(1, true));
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
        expected_v7,
    ) in [
        (1_u32, 1_u32, false, false, false, false, false, false),
        (2, 2, true, false, false, false, false, false),
        (3, 3, true, true, false, false, false, false),
        (4, 4, true, true, true, false, false, false),
        (5, 5, true, true, true, true, false, false),
        (6, 6, true, true, true, true, true, false),
        (7, 7, true, true, true, true, true, true),
        (8, 8, true, true, true, true, true, true),
        (9, 9, true, true, true, true, true, true),
        (10, 10, true, true, true, true, true, true),
        (11, 11, true, true, true, true, true, true),
        (12, 12, true, true, true, true, true, true),
        (13, 13, true, true, true, true, true, true),
        (14, 14, true, true, true, true, true, true),
        (15, 15, true, true, true, true, true, true),
        (16, 16, true, true, true, true, true, true),
        (17, 17, true, true, true, true, true, true),
        (18, 18, true, true, true, true, true, true),
        (19, 19, true, true, true, true, true, true),
        (20, 19, true, true, true, true, true, true),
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
        assert_hdr_support(state, advertised_version, expected_v7);
    }
}

fn assert_hdr_support(state: &WaylandShellState, advertised_version: u32, expected_v7: bool) {
    assert_eq!(
        state.retry_resume_window(42),
        advertised_version >= 19,
        "advertised version {advertised_version} should return retry_resume_window={}",
        advertised_version >= 19
    );
    assert_eq!(
        state.set_window_hdr(42, "{}"),
        expected_v7,
        "advertised version {advertised_version} set_window_hdr"
    );
    assert_eq!(
        state.save_window_hdr(42, "app", "Game", false),
        expected_v7,
        "advertised version {advertised_version} save_window_hdr"
    );
    assert_eq!(
        state.reset_window_hdr(42, true),
        expected_v7,
        "advertised version {advertised_version} reset_window_hdr"
    );
    assert_eq!(
        state.set_output_hdr("DP-1", "{}"),
        expected_v7,
        "advertised version {advertised_version} set_output_hdr"
    );
    let tmp = tempfile::tempfile().expect("tmp fd");
    assert_eq!(
        state.set_output_hdr_fd("DP-1", std::os::fd::AsFd::as_fd(&tmp), 0),
        expected_v7,
        "advertised version {advertised_version} set_output_hdr_fd"
    );
    assert_eq!(
        state.set_output_hdr_enabled("DP-1", true),
        expected_v7,
        "advertised version {advertised_version} set_output_hdr_enabled"
    );
    assert_eq!(
        state.confirm_output_hdr("DP-1", true),
        expected_v7,
        "advertised version {advertised_version} confirm_output_hdr"
    );
    assert_eq!(
        state.set_hdr_ab_compare(42, true),
        expected_v7,
        "advertised version {advertised_version} set_hdr_ab_compare"
    );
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

#[test]
fn v7_hdr_wire_guards_and_blur_rect_gating() {
    let mut h6 = DispatchHarness::new();
    h6.global(1, "wl_compositor", 5);
    h6.global(2, "kylver_shell_manager_v1", 6);
    let panel_v6 = h6
        .state
        .create_panel("hdr-popover", None, PanelRole::Panel, SurfaceLayer::Overlay)
        .expect("create v6 panel");
    assert_eq!(panel_v6.version(), 6);
    assert!(
        !panel_v6.set_blur_rect(10, 20, 372, 480, 14),
        "set_blur_rect must be gated off on panel v6"
    );

    let mut h7 = DispatchHarness::new();
    h7.global(1, "wl_compositor", 5);
    h7.global(2, "kylver_shell_manager_v1", 7);
    let panel_v7 = h7
        .state
        .create_panel("hdr-popover", None, PanelRole::Panel, SurfaceLayer::Overlay)
        .expect("create v7 panel");
    assert_eq!(panel_v7.version(), 7);
    assert!(panel_v7.set_blur_rect(10, 20, 372, 480, 14));

    let oversized = "x".repeat(3073);
    assert!(
        !h7.state.set_window_hdr(7, &oversized),
        "set_window_hdr must reject payloads larger than 3072 bytes"
    );
    let large_output_patch = format!("{{\"note\":\"{}\"}}", "a".repeat(3200));
    assert!(
        h7.state.set_output_hdr("DP-1", &large_output_patch),
        "set_output_hdr must fall back to set_output_hdr_fd above 3072 bytes"
    );

    let multibyte_label = "é".repeat(200); // 400 bytes, 2-byte UTF-8 chars
    assert!(
        h7.state
            .save_window_hdr(7, "window", &multibyte_label, true),
        "save_window_hdr must truncate multibyte labels safely without panicking"
    );
}

#[test]
fn v7_hdr_events_translate_sentinels_snapshots_and_truncated_errors() {
    use std::io::Write as _;

    use kylver_protocol::ipc::HdrPopoverStateSnapshot;
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::Event as ManagerEvent;
    use kylver_protocol::wayland::pack_u64;

    let cmd_none = manager::translate_event(ManagerEvent::HdrPopoverCommand {
        action: "open".to_owned(),
        target_window_id_lo: 0,
        target_window_id_hi: 0,
        output_name: "DP-1".to_owned(),
    });
    assert!(matches!(
        cmd_none,
        Some(WaylandEvent::HdrPopoverCommand {
            action,
            target_window_id: None,
            output_name,
        }) if action == "open" && output_name == "DP-1"
    ));

    let (lo, hi) = pack_u64(0x1234_5678_9abc_def0);
    let cmd_some = manager::translate_event(ManagerEvent::HdrPopoverCommand {
        action: "toggle".to_owned(),
        target_window_id_lo: lo,
        target_window_id_hi: hi,
        output_name: "DP-2".to_owned(),
    });
    assert!(matches!(
        cmd_some,
        Some(WaylandEvent::HdrPopoverCommand {
            target_window_id: Some(0x1234_5678_9abc_def0),
            ..
        })
    ));

    let snap = HdrPopoverStateSnapshot {
        target_window_id: Some(42),
        target_window_title: "Cyberpunk 2077".to_owned(),
        output_name: "DP-1".to_owned(),
        ..HdrPopoverStateSnapshot::default()
    };
    let json = serde_json::to_string(&snap).expect("serialize snapshot");
    let inline = manager::translate_event(ManagerEvent::HdrStateSnapshot {
        json_payload: json.clone(),
    });
    assert!(matches!(
        inline,
        Some(WaylandEvent::HdrStateSnapshot(s)) if s.target_window_id == Some(42)
    ));

    let mut file = tempfile::tempfile().expect("tmp memfd");
    file.write_all(json.as_bytes()).expect("write json");
    let fd_ev = manager::translate_event(ManagerEvent::HdrStateSnapshotFd {
        memfd: OwnedFd::from(file),
        byte_size: json.len() as u32,
    });
    assert!(matches!(
        fd_ev,
        Some(WaylandEvent::HdrStateSnapshot(s)) if s.target_window_title == "Cyberpunk 2077"
    ));

    let long_err = "漢".repeat(400); // 1200 bytes (3-byte UTF-8 chars)
    let revert = manager::translate_event(ManagerEvent::HdrRevertPending {
        output_name: "DP-1".to_owned(),
        remaining_secs: 15,
        error_message: long_err,
    });
    match revert {
        Some(WaylandEvent::HdrRevertPending {
            output_name,
            remaining_secs,
            error_message,
        }) => {
            assert_eq!(output_name, "DP-1");
            assert_eq!(remaining_secs, 15);
            let msg = error_message.expect("non-empty error");
            assert!(msg.len() <= 1024);
            assert!(std::str::from_utf8(msg.as_bytes()).is_ok());
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let cleared = manager::translate_event(ManagerEvent::HdrRevertPending {
        output_name: "DP-1".to_owned(),
        remaining_secs: 0,
        error_message: String::new(),
    });
    assert!(matches!(
        cleared,
        Some(WaylandEvent::HdrRevertPending {
            remaining_secs: 0,
            error_message: None,
            ..
        })
    ));
}

#[test]
fn translate_event_decodes_keybinds_snapshot_inline_and_fd() {
    use std::io::Write;

    use kylver_protocol::ipc::KeybindSummary;
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::Event as ManagerEvent;

    let items = vec![KeybindSummary {
        id: "keybinds_cheatsheet".to_owned(),
        chord: "Mod+Slash".to_owned(),
        default_chord: "Mod+Slash".to_owned(),
        label: "Keybindings Cheatsheet".to_owned(),
        description: "Open help dialog.".to_owned(),
        category: "System & Overlays".to_owned(),
        overridden: false,
        layout: None,
    }];
    let json = serde_json::to_string(&items).expect("serialize keybinds");

    let inline = manager::translate_event(ManagerEvent::KeybindsSnapshot {
        json_payload: json.clone(),
    });
    assert!(matches!(
        inline,
        Some(WaylandEvent::KeybindsSnapshot(list)) if list == items
    ));

    let mut file = tempfile::tempfile().expect("tmp memfd");
    file.write_all(json.as_bytes()).expect("write json");
    let fd_ev = manager::translate_event(ManagerEvent::KeybindsSnapshotFd {
        memfd: OwnedFd::from(file),
        byte_size: json.len() as u32,
    });
    assert!(matches!(
        fd_ev,
        Some(WaylandEvent::KeybindsSnapshot(list)) if list == items
    ));
}

#[test]
fn protected_panel_requests_require_manager_v10() {
    for advertised in [7, 8, 9, 10, 11] {
        let mut h = DispatchHarness::new();
        h.global(1, "wl_compositor", 5);
        h.global(2, "kylver_shell_manager_v1", advertised);
        let panel = h
            .state
            .create_panel("luau-modal", None, PanelRole::Modal, SurfaceLayer::Overlay)
            .expect("modal");
        assert_eq!(panel.set_protected(true), advertised >= 10);
        assert_eq!(panel.set_protected(false), advertised >= 10);
    }
}

#[test]
fn shell_command_fd_dispatches_only_valid_arguments() {
    use kylver_protocol::wayland::command::seal_args;
    let args = format!(r#"["{}"]"#, "λ".repeat(4096));
    let (file, byte_size) = seal_args(&args).expect("seal arguments");
    for (version, seq, size, accepted) in [
        (10, 1, byte_size, false),
        (11, 5, byte_size - 1, false),
        (11, 0, byte_size + 1, false),
        (11, 6, byte_size, true),
        (11, 0, byte_size, true),
    ] {
        let mut h = DispatchHarness::new();
        h.global(1, "kylver_shell_manager_v1", version);
        let manager = h.state.manager.clone().expect("bound shell manager");
        h.dispatch(
            &manager,
            kylver_shell_manager_v1::Event::ShellCommandFd {
                seq,
                target: "test".into(),
                action: "send".into(),
                memfd: file.try_clone().expect("duplicate file").into(),
                byte_size: size,
            },
        );
        if accepted {
            assert!(matches!(
                h.state.events.pop_front(),
                Some(WaylandEvent::ShellCommand {seq: actual, target, action, args_json})
                    if actual == seq && target == "test" && action == "send" && args_json == args
            ));
        }
        assert!(h.state.events.is_empty());
    }
}

#[test]
fn shell_command_fd_replies_with_failure_for_unpaired_surrogate() {
    use kylver_protocol::wayland::command::seal_args;

    let mut h = DispatchHarness::new();
    h.global(1, "kylver_shell_manager_v1", 11);
    let manager = h.state.manager.clone().expect("bound shell manager");
    h.drain_requests();
    let (file, byte_size) = seal_args(r#"["\uD800"]"#).expect("seal malformed arguments");
    h.dispatch(
        &manager,
        kylver_shell_manager_v1::Event::ShellCommandFd {
            seq: 7,
            target: "test".into(),
            action: "send".into(),
            memfd: file.into(),
            byte_size,
        },
    );
    assert!(h.state.events.is_empty());
    let reply = h.drain_requests();
    assert!(!reply.is_empty());
    manager.shell_reply(
        7,
        0,
        r#"{"error":"invalid shell_command_fd payload"}"#.into(),
    );
    assert_eq!(reply, h.drain_requests());
}
