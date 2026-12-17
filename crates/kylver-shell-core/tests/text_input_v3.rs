// SPDX-License-Identifier: MIT

//! End-to-end Wayland `zwp_text_input_v3` and `wl_touch` integration tests for
//! `kylver-shell-core` (`WaylandShellClient` / `WaylandShellState` + `CpuPanelRuntime`).
//!
//! Uses a lightweight in-process Wayland binary wire server over `UnixStream::pair()` so every
//! test exercises real `wayland-client` socket framing, double-buffered `zwp_text_input_v3`
//! `preedit_string`/`commit_string`/`delete_surrounding_text`/`done` delivery, `set_content_type`
//! transitions for secure password fields (`has_secure_focus()`), and `wl_touch` tap/scroll/cancel
//! forwarding into `CpuPanelRuntime` with zero extra crate dependencies and zero host env access.

use std::os::unix::net::UnixStream;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::{
    CpuPanelRuntime, PanelImeState, PanelRole, SurfaceLayer, WaylandEvent, WaylandPanelHandle,
    WaylandShellClient, WaylandShellState,
};
use rune::{Color, Cx, El, ScrollSpec, TextEdit, TextStyle, col, el, text_input};
use wayland_client::{Connection, EventQueue};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};

#[path = "text_input_v3/server.rs"]
mod server;

use server::{MockWaylandServer, RecordedTextInputRequest, TouchSample, WireId};

struct ShellHarness {
    server: MockWaylandServer,
    conn: Connection,
    queue: EventQueue<WaylandShellState>,
    wayland: WaylandShellState,
    _panel_handle: WaylandPanelHandle,
    panel_surface_wire_id: WireId,
}

impl ShellHarness {
    fn connect() -> Self {
        let (srv_sock, cli_sock) = UnixStream::pair().expect("UnixStream::pair");
        let mut server = MockWaylandServer::new(srv_sock);
        let conn = Connection::from_socket(cli_sock).expect("Connection::from_socket");

        // Run our `Send` mock Wayland server on a scoped thread while the main thread executes
        // `WaylandShellClient::from_connection(conn)` (which is `!Send` due to `xkb::State`).
        // An RAII guard ensures `done` is always set even on panic unwind, and `dispatch_incoming`
        // also exits immediately on peer EOF so `thread::scope` can never deadlock.
        struct StopOnDrop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Release);
            }
        }

        let done = std::sync::atomic::AtomicBool::new(false);
        let (server, client) = std::thread::scope(|scope| {
            let done_ref = &done;
            let srv_handle = scope.spawn(move || {
                while !done_ref.load(std::sync::atomic::Ordering::Acquire) {
                    if !server.dispatch_incoming() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                let _ = server.dispatch_incoming();
                server
            });
            let stop_guard = StopOnDrop(&done);
            let client = WaylandShellClient::from_connection(conn);
            drop(stop_guard);
            let server = srv_handle.join().expect("mock server handshake thread");
            (server, client.expect("WaylandShellClient::from_connection"))
        });

        let (conn, queue, mut wayland) = client.into_parts();
        assert!(
            wayland.has_text_input(),
            "WaylandShellState must bind zwp_text_input_v3 during initial handshake"
        );
        assert!(
            wayland.has_touch(),
            "WaylandShellState must bind wl_touch when wl_seat advertises Touch capability"
        );

        let panel_handle = wayland
            .create_panel("launcher", None, PanelRole::Launcher, SurfaceLayer::Overlay)
            .expect("create launcher panel");

        let mut harness = Self {
            server,
            conn,
            queue,
            wayland,
            _panel_handle: panel_handle,
            panel_surface_wire_id: WireId::default(),
        };
        harness.pump();
        harness.panel_surface_wire_id = *harness
            .server
            .surfaces
            .last()
            .expect("launcher wl_surface created on mock server");
        harness
    }

    fn pump(&mut self) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            let _ = self.server.dispatch_incoming();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.wayland)
                .expect("dispatch WaylandShellState");
        }
    }

    fn pump_events(&mut self) -> Vec<WaylandEvent> {
        self.pump();
        self.wayland.drain_events()
    }

    fn pump_into(&mut self, rt: &mut LauncherRuntime) {
        route_wayland_events_to_runtime(self.pump_events(), rt);
    }

    fn touch_frame(&mut self, rt: &mut LauncherRuntime) {
        self.server.send_touch_frame();
        self.pump_into(rt);
    }

    fn sync_ime(&mut self, ime: PanelImeState) {
        assert!(
            self.wayland
                .sync_text_input(ime.enabled, ime.secure, ime.cursor_rect)
        );
        self.pump();
    }
}

// ---------------------------------------------------------------------------
// Realistic StartMenu-style search box + secure password + touch panel model
// ---------------------------------------------------------------------------

type LauncherRuntime = CpuPanelRuntime<LauncherInputState>;

struct LauncherInputState {
    search_query: TextEdit,
    password: TextEdit,
    taps: usize,
}

fn launcher_view(state: &LauncherInputState, _cx: &mut Cx<LauncherInputState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let mut rows = col().w_full().gap(4.0);
    for idx in 0..16 {
        rows = rows.child(
            el().key(format!("app-row-{idx}"))
                .w_full()
                .h(28.0)
                .fill(Color {
                    r: 0.16,
                    g: 0.18,
                    b: 0.24,
                    a: 1.0,
                }),
        );
    }

    col()
        .w_full()
        .h_full()
        .px(8.0)
        .py(8.0)
        .gap(8.0)
        .child(
            text_input(&state.search_query, style)
                .single_line()
                .label("Search")
                .key("start-menu-search")
                .w(280.0)
                .h(32.0)
                .on_edit(|s: &mut LauncherInputState| &mut s.search_query),
        )
        .child(
            text_input(&state.password, style)
                .single_line()
                .secure()
                .label("Password")
                .key("secure-password")
                .w(280.0)
                .h(32.0)
                .on_edit(|s: &mut LauncherInputState| &mut s.password),
        )
        .child(
            el().key("launch-btn")
                .w(140.0)
                .h(36.0)
                .fill(Color {
                    r: 0.25,
                    g: 0.50,
                    b: 0.90,
                    a: 1.0,
                })
                .on_press(|s: &mut LauncherInputState| {
                    s.taps += 1;
                }),
        )
        .child(
            col()
                .key("results-scroll")
                .w_full()
                .h(120.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        )
}

fn new_launcher_runtime(search_focused: bool) -> CpuPanelRuntime<LauncherInputState> {
    let mut search_query = TextEdit::new("");
    search_query.focused = search_focused;
    let state = LauncherInputState {
        search_query,
        password: TextEdit::new("").secure(),
        taps: 0,
    };
    let mut rt = CpuPanelRuntime::new("launcher", state, launcher_view, (320.0, 280.0), 1.0)
        .expect("create launcher CpuPanelRuntime");
    rt.set_keyboard_focus(true);
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial launcher layout");
    rt
}

fn route_wayland_events_to_runtime(
    events: Vec<WaylandEvent>,
    rt: &mut CpuPanelRuntime<LauncherInputState>,
) {
    for ev in events {
        match ev {
            WaylandEvent::ImeFocus { entered, .. } => rt.ime_focus(entered),
            WaylandEvent::ImePreedit {
                text,
                cursor_begin,
                cursor_end,
                ..
            } => rt.ime_preedit(text, cursor_begin, cursor_end),
            WaylandEvent::ImeCommit { text, .. } => rt.ime_commit(text),
            WaylandEvent::ImeDeleteSurrounding {
                before_length,
                after_length,
                ..
            } => rt.ime_delete_surrounding(before_length, after_length),
            WaylandEvent::Touch {
                id,
                phase,
                x,
                y,
                time_ms,
                ..
            } => rt.touch(id, phase, x, y, time_ms),
            _ => {}
        }
    }
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("step launcher frame");
}

// ===========================================================================
// Test 1: Double-buffered `zwp_text_input_v3` Japanese Preedit & Commit into
//         StartMenu Search Box (`TextEdit`)
// ===========================================================================

#[test]
fn wayland_text_input_v3_delivers_japanese_preedit_and_commit_into_search_box() {
    let mut harness = ShellHarness::connect();
    let mut rt = new_launcher_runtime(true);

    enter_search_field(&mut harness, &mut rt);
    check_buffered_preedit(&mut harness, &mut rt);

    // 4. Mid-codepoint UTF-8 preedit cursor offsets (1..5 inside 3-byte Hiragana) must clamp
    //    cleanly without panicking.
    harness.server.send_ti_preedit(Some("にほん"), 1, 5);
    harness.server.send_ti_done(1);
    harness.pump_into(&mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    // 5. `commit_string("日本")` + `done` commits Japanese text cleanly and ends composition.
    harness.server.send_ti_commit(Some("日本"));
    harness.server.send_ti_done(1);
    let commit_events = harness.pump_events();
    assert!(
        commit_events
            .iter()
            .any(|ev| matches!(ev, WaylandEvent::ImeCommit { text, .. } if text == "日本")),
        "WaylandShellState must emit ImeCommit(\"日本\") on done; got {commit_events:?}"
    );
    route_wayland_events_to_runtime(commit_events, &mut rt);
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "日本");
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));

    // 6. Active preedit followed by `leave` finishes composition cleanly without losing text.
    harness.server.send_ti_preedit(Some("語"), 0, 3);
    harness.server.send_ti_done(1);
    harness.pump_into(&mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    harness.server.send_ti_leave(harness.panel_surface_wire_id);
    harness.pump_into(&mut rt);
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "日本語");
}

fn enter_search_field(harness: &mut ShellHarness, rt: &mut LauncherRuntime) {
    // 1. Compositor enters launcher surface -> shell syncs enabled normal search input + caret rect.
    harness.server.send_ti_enter(harness.panel_surface_wire_id);
    let enter_events = harness.pump_events();
    assert!(
        enter_events
            .iter()
            .any(|ev| matches!(ev, WaylandEvent::ImeFocus { entered: true, .. })),
        "WaylandShellState must emit ImeFocus(true) on zwp_text_input_v3::enter"
    );
    route_wayland_events_to_runtime(enter_events, rt);

    let ime_state = rt.ime_state();
    assert!(ime_state.enabled && !ime_state.secure && ime_state.cursor_rect.is_some());
    harness.sync_ime(ime_state);

    assert!(
        harness
            .server
            .text_input_requests
            .contains(&RecordedTextInputRequest::Enable)
            && harness.server.text_input_requests.contains(
                &RecordedTextInputRequest::SetContentType {
                    hint: ContentHint::None.bits(),
                    purpose: ContentPurpose::Normal as u32,
                }
            )
            && harness
                .server
                .text_input_requests
                .iter()
                .any(|r| matches!(r, RecordedTextInputRequest::SetCursorRectangle { .. }))
            && harness
                .server
                .text_input_requests
                .contains(&RecordedTextInputRequest::Commit),
        "focusing normal search input must send enable + normal content type + cursor rect + commit; got {:?}",
        harness.server.text_input_requests
    );
}

fn check_buffered_preedit(harness: &mut ShellHarness, rt: &mut LauncherRuntime) {
    // 2. Double-buffering: `preedit_string` WITHOUT `done` MUST NOT emit yet.
    harness.server.send_ti_preedit(Some("にほん"), 0, 9);
    harness.pump();
    assert!(
        harness.wayland.drain_events().is_empty(),
        "preedit_string must remain buffered until zwp_text_input_v3::done arrives"
    );
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));

    // 3. `done` flushes preedit into StartMenu's `TextEdit`.
    harness.server.send_ti_done(1);
    let preedit_events = harness.pump_events();
    assert!(preedit_events.iter().any(|ev| matches!(
        ev,
        WaylandEvent::ImePreedit {
            text: Some(t),
            cursor_begin: 0,
            cursor_end: 9,
            ..
        } if t == "にほん"
    )));
    route_wayland_events_to_runtime(preedit_events, rt);
    assert!(
        rt.inspect_state(|s| s.search_query.is_composing()),
        "search TextEdit must enter active composition on preedit + done"
    );
}

// ===========================================================================
// Test 2: `delete_surrounding_text` -> `done` UTF-8 Boundary Safety & Order
// ===========================================================================

#[test]
fn wayland_text_input_v3_delete_surrounding_text_is_utf8_safe_and_preserves_password() {
    let mut harness = ShellHarness::connect();
    let mut rt = new_launcher_runtime(true);

    // Seed multibyte Japanese text in the search field.
    let _ = rt.update_state(|s, _tx| {
        s.search_query = TextEdit::new("日本語テスト");
        s.search_query.focused = true;
        true
    });
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("seed search text");

    harness.server.send_ti_enter(harness.panel_surface_wire_id);
    harness.pump_into(&mut rt);

    // Start an active preedit first.
    harness.server.send_ti_preedit(Some("かな"), 0, 6);
    harness.server.send_ti_done(0);
    harness.pump_into(&mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    check_scrambled_edits(&mut harness, &mut rt);

    // Extreme byte lengths (`u32::MAX`) must clear active preedit cleanly without panicking.
    harness
        .server
        .send_ti_delete_surrounding(u32::MAX, u32::MAX);
    harness.server.send_ti_done(0);
    harness.pump_into(&mut rt);
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));
    assert_eq!(
        rt.inspect_state(|s| s.search_query.text.clone()),
        "日本語テスト東京",
        "clearing preedit via delete_surrounding_text must leave exact multibyte committed text intact"
    );

    check_password_delete(&mut harness, &mut rt);
}

fn check_scrambled_edits(harness: &mut ShellHarness, rt: &mut LauncherRuntime) {
    // Send `preedit`, `commit`, and `delete_surrounding_text` (with mid-UTF-8 byte lengths 1, 2)
    // in scrambled wire order -> `done` MUST apply strictly: delete -> commit -> preedit!
    harness.server.send_ti_preedit(Some("駅"), 0, 3);
    harness.server.send_ti_commit(Some("東京"));
    harness.server.send_ti_delete_surrounding(1, 2);
    harness.server.send_ti_done(0);
    let ordered_events = harness.pump_events();
    assert_eq!(
        ordered_events.len(),
        3,
        "done must emit delete, commit, preedit; got {ordered_events:?}"
    );
    assert!(matches!(
        &ordered_events[0],
        WaylandEvent::ImeDeleteSurrounding {
            before_length: 1,
            after_length: 2,
            ..
        }
    ));
    assert!(matches!(
        &ordered_events[1],
        WaylandEvent::ImeCommit { text, .. } if text == "東京"
    ));
    assert!(matches!(
        &ordered_events[2],
        WaylandEvent::ImePreedit { text: Some(t), .. } if t == "駅"
    ));
    route_wayland_events_to_runtime(ordered_events, rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));
    let after_commit = rt.inspect_state(|s| s.search_query.text.clone());
    assert_eq!(
        after_commit, "日本語テスト東京",
        "multibyte surrounding text and committed text must remain intact while preedit is active"
    );
}

fn check_password_delete(harness: &mut ShellHarness, rt: &mut LauncherRuntime) {
    // Switch to secure password input -> `delete_surrounding_text` MUST be a strict no-op.
    let _ = rt.update_state(|s, _tx| {
        s.search_query.focused = false;
        s.password = TextEdit::new("hunter2").secure();
        s.password.focused = true;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("focus password");
    assert!(rt.runtime().has_secure_focus());

    harness.server.send_ti_delete_surrounding(7, 0);
    harness.server.send_ti_done(0);
    harness.pump_into(rt);
    assert_eq!(
        rt.inspect_state(|s| s.password.text.clone()),
        "hunter2",
        "delete_surrounding_text must never mutate a secure password input"
    );
}

// ===========================================================================
// Test 3: Secure Password Focus (`has_secure_focus() == true`) Emits
//         `ContentHint::SensitiveData` + `ContentPurpose::Password` & Restores
// ===========================================================================

#[test]
fn wayland_text_input_v3_emits_password_content_type_when_secure_field_focused_and_restores_normal()
{
    let mut harness = ShellHarness::connect();
    let mut rt = new_launcher_runtime(true);

    harness.server.send_ti_enter(harness.panel_surface_wire_id);
    harness.pump_into(&mut rt);

    // 1. Normal search input focused -> `ContentHint::None` + `ContentPurpose::Normal`.
    assert!(!rt.runtime().has_secure_focus());
    let normal_ime = rt.ime_state();
    assert!(normal_ime.enabled && !normal_ime.secure);
    harness.sync_ime(normal_ime);
    assert_eq!(
        harness
            .server
            .text_input_requests
            .iter()
            .find(|r| matches!(r, RecordedTextInputRequest::SetContentType { .. })),
        Some(&RecordedTextInputRequest::SetContentType {
            hint: ContentHint::None.bits(),
            purpose: ContentPurpose::Normal as u32,
        })
    );

    check_secure_focus(&mut harness, &mut rt);
    restore_search_focus(&mut harness, &mut rt);

    // 4. Blurring all inputs disables `zwp_text_input_v3` cleanly.
    harness.server.text_input_requests.clear();
    let _ = rt.update_state(|s, _tx| {
        s.password.focused = false;
        s.search_query.focused = false;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("blur inputs");
    let blurred = rt.ime_state();
    assert!(!blurred.enabled);
    harness.sync_ime(blurred);
    assert_eq!(
        harness.server.text_input_requests,
        vec![
            RecordedTextInputRequest::Disable,
            RecordedTextInputRequest::Commit,
        ]
    );
}

fn check_secure_focus(harness: &mut ShellHarness, rt: &mut LauncherRuntime) {
    // 2. Focus secure password field (`has_secure_focus() == true`) ->
    //    `set_content_type(ContentHint::SensitiveData, ContentPurpose::Password)` + `commit()`.
    harness.server.text_input_requests.clear();
    let _ = rt.update_state(|s, _tx| {
        s.search_query.focused = false;
        s.password.focused = true;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("focus password field");
    assert!(
        rt.runtime().has_secure_focus(),
        "Rune runtime must report has_secure_focus() == true when password field is focused"
    );
    let pw_ime = rt.ime_state();
    assert!(pw_ime.enabled && pw_ime.secure);
    harness.sync_ime(pw_ime);

    assert_eq!(
        harness.server.text_input_requests.first(),
        Some(&RecordedTextInputRequest::Enable),
        "switching to password field must re-enable text_input"
    );
    assert!(
        harness
            .server
            .text_input_requests
            .contains(&RecordedTextInputRequest::SetContentType {
                hint: ContentHint::SensitiveData.bits(),
                purpose: ContentPurpose::Password as u32,
            }),
        "secure password focus must emit ContentHint::SensitiveData + ContentPurpose::Password; got {:?}",
        harness.server.text_input_requests
    );
    assert_eq!(
        harness.server.text_input_requests.last(),
        Some(&RecordedTextInputRequest::Commit),
        "sync_text_input must terminate batch with commit()"
    );
}

fn restore_search_focus(harness: &mut ShellHarness, rt: &mut LauncherRuntime) {
    // 3. Switch back to normal search input -> emits `ContentHint::None` + `ContentPurpose::Normal`.
    harness.server.text_input_requests.clear();
    let _ = rt.update_state(|s, _tx| {
        s.password.focused = false;
        s.search_query.focused = true;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("refocus search field");
    assert!(!rt.runtime().has_secure_focus());
    let back_to_normal = rt.ime_state();
    assert!(back_to_normal.enabled && !back_to_normal.secure);
    harness.sync_ime(back_to_normal);
    assert!(
        harness
            .server
            .text_input_requests
            .contains(&RecordedTextInputRequest::SetContentType {
                hint: ContentHint::None.bits(),
                purpose: ContentPurpose::Normal as u32,
            }),
        "returning to normal search must restore ContentPurpose::Normal; got {:?}",
        harness.server.text_input_requests
    );
    assert_eq!(
        harness.server.text_input_requests.last(),
        Some(&RecordedTextInputRequest::Commit)
    );
}

// ===========================================================================
// Test 4: `wl_touch` Tap, Scroll Drag, and Cancel Forwarding into
//         `CpuPanelRuntime`
// ===========================================================================

#[test]
fn wayland_wl_touch_tap_motion_and_cancel_forward_into_cpu_panel_runtime() {
    let mut harness = ShellHarness::connect();
    let mut rt = new_launcher_runtime(false);

    // Locate the painted button & scroll viewport coordinates from Rune layout.
    let (btn_x, btn_y) = rt
        .runtime()
        .find("launch-btn")
        .expect("launch-btn laid out");
    let (scroll_x, scroll_y) = rt
        .runtime()
        .find("results-scroll")
        .expect("results-scroll laid out");
    let (_, row0_y_before) = rt
        .runtime()
        .find("app-row-0")
        .expect("app-row-0 before scroll");

    // 1. Tap the button via real wire `wl_touch::down` + `frame` + `up` + `frame`.
    //    `Runtime::find` returns element center coordinates.
    let tap_x = f64::from(btn_x);
    let tap_y = f64::from(btn_y);
    harness.server.send_touch_down(
        harness.panel_surface_wire_id,
        TouchSample {
            slot: 0,
            x: tap_x,
            y: tap_y,
            time_ms: 100,
        },
    );
    harness.touch_frame(&mut rt);

    harness.server.send_touch_up(0, 140);
    harness.touch_frame(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.taps),
        1,
        "wl_touch tap over wire must invoke Rune on_press"
    );

    drag_results(&mut harness, &mut rt, (scroll_x, scroll_y));

    let (_, row0_y_after) = rt
        .runtime()
        .find("app-row-0")
        .expect("app-row-0 after scroll");
    assert!(
        row0_y_after < row0_y_before,
        "wl_touch vertical drag must pan scrollable list upward (before={row0_y_before}, after={row0_y_after})"
    );

    check_cancelled_tap(&mut harness, &mut rt, (tap_x, tap_y));
}

fn drag_results(
    harness: &mut ShellHarness,
    rt: &mut LauncherRuntime,
    (scroll_x, scroll_y): (f32, f32),
) {
    // 2. Multi-step vertical drag over `wl_touch::motion` scrolls the list upward.
    let drag_x = f64::from(scroll_x);
    let drag_start_y = f64::from(scroll_y + 30.0);
    harness.server.send_touch_down(
        harness.panel_surface_wire_id,
        TouchSample {
            slot: 1,
            x: drag_x,
            y: drag_start_y,
            time_ms: 300,
        },
    );
    harness.touch_frame(rt);

    for step in 1..=6 {
        let y = drag_start_y - f64::from(step) * 12.0;
        harness.server.send_touch_motion(TouchSample {
            slot: 1,
            x: drag_x,
            y,
            time_ms: 300 + step * 16,
        });
        harness.touch_frame(rt);
    }
    harness.server.send_touch_up(1, 420);
    harness.touch_frame(rt);
}

fn check_cancelled_tap(
    harness: &mut ShellHarness,
    rt: &mut LauncherRuntime,
    (tap_x, tap_y): (f64, f64),
) {
    // 3. `wl_touch::cancel` emits `TouchPhase::Cancelled` for active slot without panicking.
    harness.server.send_touch_down(
        harness.panel_surface_wire_id,
        TouchSample {
            slot: 2,
            x: tap_x,
            y: tap_y,
            time_ms: 500,
        },
    );
    harness.server.send_touch_cancel();
    let cancel_events = harness.pump_events();
    assert!(
        cancel_events.iter().any(|ev| matches!(
            ev,
            WaylandEvent::Touch {
                id: 2,
                phase: rune::TouchPhase::Cancelled,
                ..
            }
        )),
        "wl_touch::cancel must emit TouchPhase::Cancelled for active slot 2; got {cancel_events:?}"
    );
    route_wayland_events_to_runtime(cancel_events, rt);
}
