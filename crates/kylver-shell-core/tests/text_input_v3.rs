//! End-to-end Wayland `zwp_text_input_v3` and `wl_touch` integration tests for
//! `kylver-shell-core` (`WaylandShellClient` / `WaylandShellState` + `CpuPanelRuntime`).
//!
//! Uses a lightweight in-process Wayland binary wire server over `UnixStream::pair()` so every
//! test exercises real `wayland-client` socket framing, double-buffered `zwp_text_input_v3`
//! `preedit_string`/`commit_string`/`delete_surrounding_text`/`done` delivery, `set_content_type`
//! transitions for secure password fields (`has_secure_focus()`), and `wl_touch` tap/scroll/cancel
//! forwarding into `CpuPanelRuntime` with zero extra crate dependencies and zero host env access.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
};

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::{
    CpuPanelRuntime, PanelRole, SurfaceLayer, WaylandEvent, WaylandPanelHandle, WaylandShellClient,
    WaylandShellState,
};
use rune::{Color, Cx, El, ScrollSpec, TextEdit, TextStyle, col, el, text_input};
use wayland_client::{Connection, EventQueue};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};

// ---------------------------------------------------------------------------
// Lightweight in-process Wayland wire mock compositor (`wl_compositor`,
// `wl_seat`, `wl_touch`, `zwp_text_input_manager_v3`, `zwp_text_input_v3`,
// `kylver_shell_manager_v1`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedTextInputRequest {
    Destroy,
    Enable,
    Disable,
    SetContentType {
        hint: u32,
        purpose: u32,
    },
    SetCursorRectangle {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Commit,
}

struct MockWaylandServer {
    stream: UnixStream,
    rx_buf: Vec<u8>,
    registry_id: Option<u32>,
    compositor_id: Option<u32>,
    seat_id: Option<u32>,
    touch_id: Option<u32>,
    ti_mgr_id: Option<u32>,
    text_input_id: Option<u32>,
    surfaces: Vec<u32>,
    text_input_requests: Vec<RecordedTextInputRequest>,
    next_serial: u32,
}

impl MockWaylandServer {
    fn new(stream: UnixStream) -> Self {
        stream
            .set_nonblocking(true)
            .expect("set mock Wayland server socket non-blocking");
        Self {
            stream,
            rx_buf: Vec::new(),
            registry_id: None,
            compositor_id: None,
            seat_id: None,
            touch_id: None,
            ti_mgr_id: None,
            text_input_id: None,
            surfaces: Vec::new(),
            text_input_requests: Vec::new(),
            next_serial: 1,
        }
    }

    fn next_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);
        s
    }

    fn write_msg(&mut self, obj_id: u32, opcode: u16, words: &[u32]) {
        let byte_len = u16::try_from(8 + words.len() * 4).expect("wire message fits u16");
        let mut buf = Vec::with_capacity(usize::from(byte_len));
        buf.extend_from_slice(&obj_id.to_ne_bytes());
        buf.extend_from_slice(&((u32::from(byte_len) << 16) | u32::from(opcode)).to_ne_bytes());
        for &w in words {
            buf.extend_from_slice(&w.to_ne_bytes());
        }
        self.stream
            .set_nonblocking(false)
            .expect("blocking server write");
        self.stream.write_all(&buf).expect("write wire event");
        self.stream.flush().expect("flush wire event");
        self.stream
            .set_nonblocking(true)
            .expect("restore non-blocking server socket");
    }

    fn push_nullable_string(out: &mut Vec<u32>, text: Option<&str>) {
        let Some(s) = text else {
            out.push(0);
            return;
        };
        let bytes = s.as_bytes();
        let len_with_nul = u32::try_from(bytes.len() + 1).expect("wire string len fits u32");
        out.push(len_with_nul);
        let padded_words = (bytes.len() + 1).div_ceil(4);
        let mut padded = vec![0_u8; padded_words * 4];
        padded[..bytes.len()].copy_from_slice(bytes);
        for &chunk in padded.as_chunks::<4>().0 {
            out.push(u32::from_ne_bytes(chunk));
        }
    }

    fn wl_fixed(val: f64) -> u32 {
        let fixed = (val * 256.0).round() as i32;
        fixed.cast_unsigned()
    }

    fn decode_u32(payload: &[u8], off: usize) -> u32 {
        u32::from_ne_bytes([
            payload[off],
            payload[off + 1],
            payload[off + 2],
            payload[off + 3],
        ])
    }

    fn decode_i32(payload: &[u8], off: usize) -> i32 {
        Self::decode_u32(payload, off).cast_signed()
    }

    fn decode_string(payload: &[u8], off: usize) -> Option<(String, usize)> {
        if off + 4 > payload.len() {
            return None;
        }
        let len = Self::decode_u32(payload, off) as usize;
        if len == 0 {
            return Some((String::new(), off + 4));
        }
        let padded = len.div_ceil(4) * 4;
        if off + 4 + padded > payload.len() {
            return None;
        }
        let s = String::from_utf8_lossy(&payload[off + 4..off + 4 + len - 1]).into_owned();
        Some((s, off + 4 + padded))
    }

    fn advertise_globals(&mut self, registry_id: u32) {
        let globals: &[(u32, &str, u32)] = &[
            (1, "wl_compositor", 6),
            (2, "wl_seat", 7),
            (3, "zwp_text_input_manager_v3", 1),
            (4, "kylver_shell_manager_v1", 5),
        ];
        for &(name, iface, version) in globals {
            let mut words = vec![name];
            Self::push_nullable_string(&mut words, Some(iface));
            words.push(version);
            self.write_msg(registry_id, 0, &words); // wl_registry::global
        }
    }

    fn dispatch_incoming(&mut self) -> bool {
        let mut chunk = [0_u8; 4096];
        let mut alive = true;
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    alive = false;
                    break;
                }
                Ok(n) => self.rx_buf.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    alive = false;
                    break;
                }
            }
        }

        let mut messages = Vec::new();
        let mut off = 0;
        while off + 8 <= self.rx_buf.len() {
            let obj_id = Self::decode_u32(&self.rx_buf, off);
            let size_op = Self::decode_u32(&self.rx_buf, off + 4);
            let size = (size_op >> 16) as usize;
            let opcode = (size_op & 0xffff) as u16;
            if size < 8 || off + size > self.rx_buf.len() {
                break;
            }
            messages.push((obj_id, opcode, self.rx_buf[off + 8..off + size].to_vec()));
            off += size;
        }
        if off > 0 {
            self.rx_buf.drain(..off);
        }

        for (obj_id, opcode, payload) in messages {
            // `wl_display` (object ID 1)
            if obj_id == 1 {
                match opcode {
                    0 if payload.len() >= 4 => {
                        // wl_display::sync(callback_id)
                        let cb_id = Self::decode_u32(&payload, 0);
                        self.write_msg(cb_id, 0, &[0]); // wl_callback::done(0)
                        self.write_msg(1, 1, &[cb_id]); // wl_display::delete_id(cb_id)
                    }
                    1 if payload.len() >= 4 => {
                        // wl_display::get_registry(registry_id)
                        let reg_id = Self::decode_u32(&payload, 0);
                        self.registry_id = Some(reg_id);
                        self.advertise_globals(reg_id);
                    }
                    _ => {}
                }
                continue;
            }

            // `wl_registry`
            if Some(obj_id) == self.registry_id && opcode == 0 && payload.len() >= 12 {
                let _name = Self::decode_u32(&payload, 0);
                if let Some((iface, next_off)) = Self::decode_string(&payload, 4)
                    && next_off + 8 <= payload.len()
                {
                    let _version = Self::decode_u32(&payload, next_off);
                    let new_id = Self::decode_u32(&payload, next_off + 4);
                    match iface.as_str() {
                        "wl_compositor" => self.compositor_id = Some(new_id),
                        "wl_seat" => {
                            self.seat_id = Some(new_id);
                            // Advertise Pointer (1) | Keyboard (2) | Touch (4) = 7.
                            self.write_msg(new_id, 0, &[7]);
                        }
                        "zwp_text_input_manager_v3" => self.ti_mgr_id = Some(new_id),
                        _ => {}
                    }
                }
                continue;
            }

            // `wl_compositor::create_surface(new_id)`
            if Some(obj_id) == self.compositor_id && opcode == 0 && payload.len() >= 4 {
                self.surfaces.push(Self::decode_u32(&payload, 0));
                continue;
            }

            // `wl_seat::get_touch(new_id)` (opcode 2)
            if Some(obj_id) == self.seat_id && opcode == 2 && payload.len() >= 4 {
                self.touch_id = Some(Self::decode_u32(&payload, 0));
                continue;
            }

            // `zwp_text_input_manager_v3::get_text_input(new_id, seat)` (opcode 1)
            if Some(obj_id) == self.ti_mgr_id && opcode == 1 && payload.len() >= 8 {
                self.text_input_id = Some(Self::decode_u32(&payload, 0));
                continue;
            }

            // `zwp_text_input_v3` requests
            if Some(obj_id) == self.text_input_id {
                match opcode {
                    0 => self
                        .text_input_requests
                        .push(RecordedTextInputRequest::Destroy),
                    1 => self
                        .text_input_requests
                        .push(RecordedTextInputRequest::Enable),
                    2 => self
                        .text_input_requests
                        .push(RecordedTextInputRequest::Disable),
                    5 if payload.len() >= 8 => {
                        self.text_input_requests
                            .push(RecordedTextInputRequest::SetContentType {
                                hint: Self::decode_u32(&payload, 0),
                                purpose: Self::decode_u32(&payload, 4),
                            });
                    }
                    6 if payload.len() >= 16 => {
                        self.text_input_requests.push(
                            RecordedTextInputRequest::SetCursorRectangle {
                                x: Self::decode_i32(&payload, 0),
                                y: Self::decode_i32(&payload, 4),
                                width: Self::decode_i32(&payload, 8),
                                height: Self::decode_i32(&payload, 12),
                            },
                        );
                    }
                    7 => self
                        .text_input_requests
                        .push(RecordedTextInputRequest::Commit),
                    _ => {}
                }
            }
        }
        alive
    }

    fn send_ti_enter(&mut self, surface_id: u32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 0, &[surface_id]);
    }

    fn send_ti_leave(&mut self, surface_id: u32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 1, &[surface_id]);
    }

    fn send_ti_preedit(&mut self, text: Option<&str>, cursor_begin: i32, cursor_end: i32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        let mut words = Vec::new();
        Self::push_nullable_string(&mut words, text);
        words.push(cursor_begin.cast_unsigned());
        words.push(cursor_end.cast_unsigned());
        self.write_msg(ti, 2, &words);
    }

    fn send_ti_commit(&mut self, text: Option<&str>) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        let mut words = Vec::new();
        Self::push_nullable_string(&mut words, text);
        self.write_msg(ti, 3, &words);
    }

    fn send_ti_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 4, &[before_length, after_length]);
    }

    fn send_ti_done(&mut self, serial: u32) {
        let ti = self.text_input_id.expect("zwp_text_input_v3 bound");
        self.write_msg(ti, 5, &[serial]);
    }

    fn send_touch_down(&mut self, surface_id: u32, slot: i32, x: f64, y: f64, time_ms: u32) {
        let touch = self.touch_id.expect("wl_touch bound");
        let serial = self.next_serial();
        self.write_msg(
            touch,
            0,
            &[
                serial,
                time_ms,
                surface_id,
                slot.cast_unsigned(),
                Self::wl_fixed(x),
                Self::wl_fixed(y),
            ],
        );
    }

    fn send_touch_up(&mut self, slot: i32, time_ms: u32) {
        let touch = self.touch_id.expect("wl_touch bound");
        let serial = self.next_serial();
        self.write_msg(touch, 1, &[serial, time_ms, slot.cast_unsigned()]);
    }

    fn send_touch_motion(&mut self, slot: i32, x: f64, y: f64, time_ms: u32) {
        let touch = self.touch_id.expect("wl_touch bound");
        self.write_msg(
            touch,
            2,
            &[
                time_ms,
                slot.cast_unsigned(),
                Self::wl_fixed(x),
                Self::wl_fixed(y),
            ],
        );
    }

    fn send_touch_frame(&mut self) {
        let touch = self.touch_id.expect("wl_touch bound");
        self.write_msg(touch, 3, &[]);
    }

    fn send_touch_cancel(&mut self) {
        let touch = self.touch_id.expect("wl_touch bound");
        self.write_msg(touch, 4, &[]);
    }
}

struct ShellHarness {
    server: MockWaylandServer,
    conn: Connection,
    queue: EventQueue<WaylandShellState>,
    wayland: WaylandShellState,
    _panel_handle: WaylandPanelHandle,
    panel_surface_wire_id: u32,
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
            panel_surface_wire_id: 0,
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
}

// ---------------------------------------------------------------------------
// Realistic StartMenu-style search box + secure password + touch panel model
// ---------------------------------------------------------------------------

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

    // 1. Compositor enters launcher surface -> shell syncs enabled normal search input + caret rect.
    harness.server.send_ti_enter(harness.panel_surface_wire_id);
    harness.pump();
    let enter_events = harness.wayland.drain_events();
    assert!(
        enter_events
            .iter()
            .any(|ev| matches!(ev, WaylandEvent::ImeFocus { entered: true, .. })),
        "WaylandShellState must emit ImeFocus(true) on zwp_text_input_v3::enter"
    );
    route_wayland_events_to_runtime(enter_events, &mut rt);

    let ime_state = rt.ime_state();
    assert!(ime_state.enabled && !ime_state.secure && ime_state.cursor_rect.is_some());
    assert!(harness.wayland.sync_text_input(
        ime_state.enabled,
        ime_state.secure,
        ime_state.cursor_rect
    ));
    harness.pump();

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
    harness.pump();
    let preedit_events = harness.wayland.drain_events();
    assert!(preedit_events.iter().any(|ev| matches!(
        ev,
        WaylandEvent::ImePreedit {
            text: Some(t),
            cursor_begin: 0,
            cursor_end: 9,
            ..
        } if t == "にほん"
    )));
    route_wayland_events_to_runtime(preedit_events, &mut rt);
    assert!(
        rt.inspect_state(|s| s.search_query.is_composing()),
        "search TextEdit must enter active composition on preedit + done"
    );

    // 4. Mid-codepoint UTF-8 preedit cursor offsets (1..5 inside 3-byte Hiragana) must clamp
    //    cleanly without panicking.
    harness.server.send_ti_preedit(Some("にほん"), 1, 5);
    harness.server.send_ti_done(1);
    harness.pump();
    let clamped_events = harness.wayland.drain_events();
    route_wayland_events_to_runtime(clamped_events, &mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    // 5. `commit_string("日本")` + `done` commits Japanese text cleanly and ends composition.
    harness.server.send_ti_commit(Some("日本"));
    harness.server.send_ti_done(1);
    harness.pump();
    let commit_events = harness.wayland.drain_events();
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
    harness.pump();
    let second_preedit = harness.wayland.drain_events();
    route_wayland_events_to_runtime(second_preedit, &mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    harness.server.send_ti_leave(harness.panel_surface_wire_id);
    harness.pump();
    let leave_events = harness.wayland.drain_events();
    route_wayland_events_to_runtime(leave_events, &mut rt);
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "日本語");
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
    harness.pump();
    let enter_events = harness.wayland.drain_events();
    route_wayland_events_to_runtime(enter_events, &mut rt);

    // Start an active preedit first.
    harness.server.send_ti_preedit(Some("かな"), 0, 6);
    harness.server.send_ti_done(0);
    harness.pump();
    let init_preedit = harness.wayland.drain_events();
    route_wayland_events_to_runtime(init_preedit, &mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    // Send `preedit`, `commit`, and `delete_surrounding_text` (with mid-UTF-8 byte lengths 1, 2)
    // in scrambled wire order -> `done` MUST apply strictly: delete -> commit -> preedit!
    harness.server.send_ti_preedit(Some("駅"), 0, 3);
    harness.server.send_ti_commit(Some("東京"));
    harness.server.send_ti_delete_surrounding(1, 2);
    harness.server.send_ti_done(0);
    harness.pump();

    let ordered_events = harness.wayland.drain_events();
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
    route_wayland_events_to_runtime(ordered_events, &mut rt);
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));
    let after_commit = rt.inspect_state(|s| s.search_query.text.clone());
    assert_eq!(
        after_commit, "日本語テスト東京",
        "multibyte surrounding text and committed text must remain intact while preedit is active"
    );

    // Extreme byte lengths (`u32::MAX`) must clear active preedit cleanly without panicking.
    harness
        .server
        .send_ti_delete_surrounding(u32::MAX, u32::MAX);
    harness.server.send_ti_done(0);
    harness.pump();
    let extreme_events = harness.wayland.drain_events();
    route_wayland_events_to_runtime(extreme_events, &mut rt);
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));
    assert_eq!(
        rt.inspect_state(|s| s.search_query.text.clone()),
        "日本語テスト東京",
        "clearing preedit via delete_surrounding_text must leave exact multibyte committed text intact"
    );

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
    harness.pump();
    let pw_del_events = harness.wayland.drain_events();
    route_wayland_events_to_runtime(pw_del_events, &mut rt);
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
    harness.pump();
    let enter_events = harness.wayland.drain_events();
    route_wayland_events_to_runtime(enter_events, &mut rt);

    // 1. Normal search input focused -> `ContentHint::None` + `ContentPurpose::Normal`.
    assert!(!rt.runtime().has_secure_focus());
    let normal_ime = rt.ime_state();
    assert!(normal_ime.enabled && !normal_ime.secure);
    assert!(harness.wayland.sync_text_input(
        normal_ime.enabled,
        normal_ime.secure,
        normal_ime.cursor_rect
    ));
    harness.pump();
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
    assert!(
        harness
            .wayland
            .sync_text_input(pw_ime.enabled, pw_ime.secure, pw_ime.cursor_rect)
    );
    harness.pump();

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
    assert!(harness.wayland.sync_text_input(
        back_to_normal.enabled,
        back_to_normal.secure,
        back_to_normal.cursor_rect
    ));
    harness.pump();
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
    assert!(
        harness
            .wayland
            .sync_text_input(blurred.enabled, blurred.secure, blurred.cursor_rect)
    );
    harness.pump();
    assert_eq!(
        harness.server.text_input_requests,
        vec![
            RecordedTextInputRequest::Disable,
            RecordedTextInputRequest::Commit,
        ]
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
    harness
        .server
        .send_touch_down(harness.panel_surface_wire_id, 0, tap_x, tap_y, 100);
    harness.server.send_touch_frame();
    harness.pump();
    let down_ev = harness.wayland.drain_events();
    route_wayland_events_to_runtime(down_ev, &mut rt);

    harness.server.send_touch_up(0, 140);
    harness.server.send_touch_frame();
    harness.pump();
    let up_ev = harness.wayland.drain_events();
    route_wayland_events_to_runtime(up_ev, &mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.taps),
        1,
        "wl_touch tap over wire must invoke Rune on_press"
    );

    // 2. Multi-step vertical drag over `wl_touch::motion` scrolls the list upward.
    let drag_x = f64::from(scroll_x);
    let drag_start_y = f64::from(scroll_y + 30.0);
    harness
        .server
        .send_touch_down(harness.panel_surface_wire_id, 1, drag_x, drag_start_y, 300);
    harness.server.send_touch_frame();
    harness.pump();
    route_wayland_events_to_runtime(harness.wayland.drain_events(), &mut rt);

    for step in 1..=6 {
        let y = drag_start_y - f64::from(step) * 12.0;
        harness
            .server
            .send_touch_motion(1, drag_x, y, 300 + step * 16);
        harness.server.send_touch_frame();
        harness.pump();
        route_wayland_events_to_runtime(harness.wayland.drain_events(), &mut rt);
    }
    harness.server.send_touch_up(1, 420);
    harness.server.send_touch_frame();
    harness.pump();
    route_wayland_events_to_runtime(harness.wayland.drain_events(), &mut rt);

    let (_, row0_y_after) = rt
        .runtime()
        .find("app-row-0")
        .expect("app-row-0 after scroll");
    assert!(
        row0_y_after < row0_y_before,
        "wl_touch vertical drag must pan scrollable list upward (before={row0_y_before}, after={row0_y_after})"
    );

    // 3. `wl_touch::cancel` emits `TouchPhase::Cancelled` for active slot without panicking.
    harness
        .server
        .send_touch_down(harness.panel_surface_wire_id, 2, tap_x, tap_y, 500);
    harness.server.send_touch_cancel();
    harness.pump();
    let cancel_events = harness.wayland.drain_events();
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
    route_wayland_events_to_runtime(cancel_events, &mut rt);
}
