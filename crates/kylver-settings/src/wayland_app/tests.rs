// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::PanelImeState;
use rune::TouchPhase;
use wayland_client::EventQueue;

use super::*;
use crate::host::InMemorySettingsHost;
use crate::{APP_ID, KylverSettingsHost, view};

struct WaylandFixture {
    state: WaylandAppState,
    qh: QueueHandle<WaylandAppState>,
    _queue: EventQueue<WaylandAppState>,
    conn: Connection,
    _server_sock: UnixStream,
}

impl WaylandFixture {
    fn new(globals: &[(&str, u32, u32)]) -> Self {
        let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
        let conn = Connection::from_socket(client_sock).expect("wayland connection");
        let queue: EventQueue<WaylandAppState> = conn.new_event_queue();
        let qh = queue.handle();
        let state = WaylandAppState::new();
        let registry = conn.display().get_registry(&qh, ());
        let mut fixture = Self {
            state,
            qh,
            _queue: queue,
            conn,
            _server_sock,
        };
        for &(iface, name, version) in globals {
            fixture.send(
                &registry,
                wl_registry::Event::Global {
                    name,
                    interface: iface.to_owned(),
                    version,
                },
            );
        }
        fixture
    }

    fn send<P: Proxy + 'static>(&mut self, proxy: &P, event: P::Event)
    where
        WaylandAppState: Dispatch<P, ()>,
    {
        <WaylandAppState as Dispatch<P, ()>>::event(
            &mut self.state,
            proxy,
            event,
            &(),
            &self.conn,
            &self.qh,
        );
    }

    fn surface(&self) -> wl_surface::WlSurface {
        self.state
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&self.qh, ())
    }
}

#[test]
fn wayland_app_state_binds_text_input_v3_in_either_order_and_applies_done_semantics() {
    for manager_first in [true, false] {
        let globals = if manager_first {
            [
                ("wl_compositor", 1_u32, 4_u32),
                ("zwp_text_input_manager_v3", 2, 1),
                ("wl_seat", 3, 7),
            ]
        } else {
            [
                ("wl_compositor", 1, 4),
                ("wl_seat", 3, 7),
                ("zwp_text_input_manager_v3", 2, 1),
            ]
        };

        let mut fixture = WaylandFixture::new(&globals);
        assert!(
            fixture.state.text_input.is_some(),
            "zwp_text_input_v3 must bind when manager_first={manager_first}"
        );

        let surface = fixture.surface();
        let ti = fixture.state.text_input.clone().expect("text_input");

        // Unfocused sync is a no-op.
        assert!(!fixture.state.sync_text_input(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([10, 20, 2, 16]),
        }));

        fixture.send(
            &ti,
            zwp_text_input_v3::Event::Enter {
                surface: surface.clone(),
            },
        );
        assert!(matches!(
            fixture.state.drain_events().as_slice(),
            [WindowEvent::ImeFocus { entered: true }]
        ));

        // First sync enables; duplicate sync deduplicates; password switch re-syncs.
        assert!(fixture.state.sync_text_input(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([10, 20, 2, 16]),
        }));
        assert!(!fixture.state.sync_text_input(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([10, 20, 2, 16]),
        }));
        assert!(fixture.state.sync_text_input(PanelImeState {
            enabled: true,
            secure: true,
            cursor_rect: None,
        }));

        check_buffered_edits(&mut fixture, &ti);
        // Leave resets sync state so re-entry re-enables cleanly.
        fixture.send(&ti, zwp_text_input_v3::Event::Leave { surface });
        assert!(matches!(
            fixture.state.drain_events().as_slice(),
            [WindowEvent::ImeFocus { entered: false }]
        ));
        assert!(!fixture.state.sync_text_input(PanelImeState {
            enabled: true,
            secure: true,
            cursor_rect: None,
        }));
    }
}

fn check_buffered_edits(fixture: &mut WaylandFixture, ti: &ZwpTextInputV3) {
    // Double-buffered events buffer until done, then flush delete -> commit -> preedit.
    fixture.send(
        ti,
        zwp_text_input_v3::Event::PreeditString {
            text: Some("あ".to_owned()),
            cursor_begin: 0,
            cursor_end: 3,
        },
    );
    fixture.send(
        ti,
        zwp_text_input_v3::Event::CommitString {
            text: Some("設定".to_owned()),
        },
    );
    fixture.send(
        ti,
        zwp_text_input_v3::Event::DeleteSurroundingText {
            before_length: 1,
            after_length: 0,
        },
    );
    assert!(fixture.state.drain_events().is_empty());

    fixture.send(ti, zwp_text_input_v3::Event::Done { serial: 2 });
    let done_events = fixture.state.drain_events();
    assert_eq!(done_events.len(), 3);
    assert!(matches!(
        &done_events[0],
        WindowEvent::ImeDeleteSurrounding {
            before_length: 1,
            after_length: 0
        }
    ));
    assert!(matches!(
        &done_events[1],
        WindowEvent::ImeCommit { text } if text == "設定"
    ));
    assert!(matches!(
        &done_events[2],
        WindowEvent::ImePreedit {
            text: Some(t),
            cursor_begin: 0,
            cursor_end: 3
        } if t == "あ"
    ));
}

#[test]
fn wayland_app_state_tracks_wl_touch_and_cancels_on_capability_drop() {
    let mut fixture = WaylandFixture::new(&[("wl_compositor", 1, 4), ("wl_seat", 2, 7)]);
    let seat = fixture.state.seat.clone().expect("seat");
    fixture.send(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(wl_seat::Capability::Touch),
        },
    );
    assert!(fixture.state.touch.is_some());

    let surface = fixture.surface();
    let touch = fixture.state.touch.clone().expect("touch");

    fixture.send(
        &touch,
        wl_touch::Event::Down {
            serial: 1,
            time: 50,
            surface,
            id: 3,
            x: 42.0,
            y: 64.0,
        },
    );
    fixture.send(
        &touch,
        wl_touch::Event::Motion {
            time: 70,
            id: 3,
            x: 48.0,
            y: 80.0,
        },
    );
    assert_touch_sequence(&fixture.state.drain_events());
    // Dropping Touch capability releases wl_touch and emits TouchPhase::Cancelled.
    fixture.send(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(wl_seat::Capability::empty()),
        },
    );
    assert!(fixture.state.touch.is_none());
    let cancelled = fixture.state.drain_events();
    assert_eq!(cancelled.len(), 1);
    assert!(matches!(
        cancelled[0],
        WindowEvent::Touch {
            id: 3,
            phase: TouchPhase::Cancelled,
            ..
        }
    ));
}

fn assert_touch_sequence(events: &[WindowEvent]) {
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        WindowEvent::Touch {
            id: 3,
            phase: TouchPhase::Started,
            time_ms: 50,
            ..
        }
    ));
    assert!(matches!(
        events[1],
        WindowEvent::Touch {
            id: 3,
            phase: TouchPhase::Moved,
            time_ms: 70,
            ..
        }
    ));
}

#[test]
fn settings_cpu_runtime_handles_ime_preedit_commit_and_touch_forwarding() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Keybinds);
    state.search_query.focused = true;

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("create settings runtime");
    rt.set_keyboard_focus(true);
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial settings layout");

    let ime = rt.ime_state();
    assert!(
        ime.enabled && !ime.secure && ime.cursor_rect.is_some(),
        "focused settings search input must publish enabled IME state with cursor rect; got {ime:?}"
    );

    rt.ime_focus(true);
    rt.ime_preedit(Some("きー".to_owned()), 0, 6);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("preedit step");
    assert!(rt.inspect_state(|s| s.search_query.is_composing()));

    rt.ime_commit("キー".to_owned());
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("commit step");
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "キー");
    assert!(!rt.inspect_state(|s| s.search_query.is_composing()));

    // Forward a touch tap cleanly without panicking.
    rt.touch(0, TouchPhase::Started, 80.0, 80.0, 100);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("touch start");
    rt.touch(0, TouchPhase::Ended, 80.0, 80.0, 130);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("touch end");
}

#[test]
fn adaptive_poll_interval_respects_page_focus_discovery_and_display_revert() {
    // Pending 15s display revert ALWAYS polls at 1s when unfocused (and on non-Audio pages),
    // while keeping focused Audio at 50ms (~20 Hz) for the live mic peak meter.
    for page in SettingsPage::ALL {
        assert_eq!(
            adaptive_poll_interval(page, false, false, true),
            Some(Duration::from_secs(1)),
            "unfocused page {page:?} with pending display revert must tick at 1s"
        );
        let expected_focused = if page == SettingsPage::Audio {
            Duration::from_millis(50)
        } else {
            Duration::from_secs(1)
        };
        assert_eq!(
            adaptive_poll_interval(page, true, false, true),
            Some(expected_focused),
            "focused page {page:?} with pending display revert must tick at {expected_focused:?}"
        );
    }

    // Unfocused window without display revert performs ZERO hardware polls on every page.
    for page in SettingsPage::ALL {
        assert_eq!(
            adaptive_poll_interval(page, false, true, false),
            None,
            "unfocused page {page:?} must perform 0 hardware polls"
        );
    }

    // Audio focused -> 50ms (~20 Hz) for live mic peak meter.
    assert_eq!(
        adaptive_poll_interval(SettingsPage::Audio, true, false, false),
        Some(Duration::from_millis(50))
    );

    // Bluetooth focused -> 1s only while discovering, None when idle.
    assert_eq!(
        adaptive_poll_interval(SettingsPage::Bluetooth, true, true, false),
        Some(Duration::from_secs(1))
    );
    assert_eq!(
        adaptive_poll_interval(SettingsPage::Bluetooth, true, false, false),
        None
    );

    // Network, PowerLock, Displays focused -> 1500ms telemetry refresh.
    for page in [
        SettingsPage::Network,
        SettingsPage::PowerLock,
        SettingsPage::Displays,
    ] {
        assert_eq!(
            adaptive_poll_interval(page, true, false, false),
            Some(Duration::from_millis(1500)),
            "focused {page:?} must poll at 1500ms"
        );
    }

    // Non-hardware pages -> 0 hardware polls even when focused.
    for page in [
        SettingsPage::Appearance,
        SettingsPage::Bar,
        SettingsPage::Launcher,
        SettingsPage::Notifications,
        SettingsPage::Windows,
        SettingsPage::Keybinds,
        SettingsPage::Extensions,
        SettingsPage::Input,
        SettingsPage::Startup,
        SettingsPage::System,
    ] {
        assert_eq!(
            adaptive_poll_interval(page, true, true, false),
            None,
            "non-hardware page {page:?} must perform 0 hardware polls"
        );
    }
}

fn pointer_fixture() -> (WaylandFixture, wl_surface::WlSurface, wl_pointer::WlPointer) {
    let mut fixture = WaylandFixture::new(&[("wl_compositor", 1, 5), ("wl_seat", 2, 9)]);
    let seat = fixture.state.seat.clone().expect("seat");
    fixture.send(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(wl_seat::Capability::Pointer),
        },
    );
    let surface = fixture.surface();
    let pointer = fixture.state.pointer.clone().expect("pointer");
    fixture.send(
        &pointer,
        wl_pointer::Event::Enter {
            serial: 1,
            surface: surface.clone(),
            surface_x: 520.0,
            surface_y: 360.0,
        },
    );
    let _ = fixture.state.drain_events();
    (fixture, surface, pointer)
}

fn send_wheel_v120(
    fixture: &mut WaylandFixture,
    pointer: &wl_pointer::WlPointer,
    value120: i32,
    axis_value: f64,
) -> rune::WheelEvent {
    fixture.send(
        pointer,
        wl_pointer::Event::AxisSource {
            axis_source: WEnum::Value(wl_pointer::AxisSource::Wheel),
        },
    );
    fixture.send(
        pointer,
        wl_pointer::Event::AxisValue120 {
            axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
            value120,
        },
    );
    fixture.send(
        pointer,
        wl_pointer::Event::Axis {
            time: 10,
            axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
            value: axis_value,
        },
    );
    fixture.send(pointer, wl_pointer::Event::Frame);
    let events = fixture.state.drain_events();
    assert_eq!(events.len(), 1);
    match events[0] {
        WindowEvent::PointerScroll(ev) => ev,
        ref other => panic!("expected PointerScroll, got {other:?}"),
    }
}

#[test]
fn wayland_app_state_translates_wheel_v120_hires_touchpad_and_resets_on_leave() {
    use kylver_shell_core::wayland::WHEEL_DETENT_POINTS;
    use rune::GesturePhase;

    let (mut fixture, surface, pointer) = pointer_fixture();

    let down = send_wheel_v120(&mut fixture, &pointer, 120, 15.0);
    assert_eq!(down.x, 520.0);
    assert_eq!(down.y, 360.0);
    assert_eq!(down.dy, -WHEEL_DETENT_POINTS);
    assert_eq!(down.ticks, Some(-1.0));
    assert!(down.notch);
    assert!(!down.precise);

    let hires = send_wheel_v120(&mut fixture, &pointer, 30, 3.75);
    assert_eq!(hires.dy, -(WHEEL_DETENT_POINTS * 0.25));
    assert_eq!(hires.ticks, Some(-0.25));
    assert!(!hires.notch);
    assert!(!hires.precise);

    fixture.send(
        &pointer,
        wl_pointer::Event::AxisSource {
            axis_source: WEnum::Value(wl_pointer::AxisSource::Finger),
        },
    );
    fixture.send(
        &pointer,
        wl_pointer::Event::Axis {
            time: 20,
            axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
            value: 9.0,
        },
    );
    fixture.send(&pointer, wl_pointer::Event::Frame);
    let finger_events = fixture.state.drain_events();
    assert_eq!(finger_events.len(), 1);
    match finger_events[0] {
        WindowEvent::PointerScroll(ev) => {
            assert_eq!(ev.dy, -9.0);
            assert!(ev.precise);
            assert!(!ev.notch);
            assert_eq!(ev.ticks, None);
            assert_eq!(ev.phase, GesturePhase::Began);
        }
        ref other => panic!("expected finger PointerScroll, got {other:?}"),
    }

    fixture.send(
        &pointer,
        wl_pointer::Event::AxisSource {
            axis_source: WEnum::Value(wl_pointer::AxisSource::Finger),
        },
    );
    fixture.send(
        &pointer,
        wl_pointer::Event::AxisStop {
            time: 30,
            axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
        },
    );
    fixture.send(&pointer, wl_pointer::Event::Frame);
    let stop_events = fixture.state.drain_events();
    assert_eq!(stop_events.len(), 1);
    assert!(matches!(
        stop_events[0],
        WindowEvent::PointerScroll(ev) if ev.phase == GesturePhase::Ended && ev.dy == 0.0
    ));

    // Pending axis before Leave must not survive into a later Frame.
    fixture.send(
        &pointer,
        wl_pointer::Event::AxisValue120 {
            axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
            value120: 120,
        },
    );
    fixture.send(&pointer, wl_pointer::Event::Leave { serial: 2, surface });
    fixture.send(&pointer, wl_pointer::Event::Frame);
    let after_leave = fixture.state.drain_events();
    assert_eq!(after_leave.len(), 1);
    assert!(matches!(after_leave[0], WindowEvent::PointerLeave));
}

#[test]
fn settings_page_scrolls_full_detent_per_wheel_click_and_numeric_accumulates_hires_ticks() {
    use kylver_shell_core::wayland::WHEEL_DETENT_POINTS;

    let (mut fixture, _surface, pointer) = pointer_fixture();
    let wheel_ev = send_wheel_v120(&mut fixture, &pointer, 120, 15.0);

    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let state = SettingsState::new(host, SettingsPage::Appearance);
    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("create settings runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial layout");
    assert!(rt.inspect_state(|s| s.page_bar.overflows()));
    assert_eq!(rt.inspect_state(|s| s.page_bar.pos().offset[1]), 0.0);

    rt.pointer_move(wheel_ev.x, wheel_ev.y);
    rt.pointer_wheel(wheel_ev);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("wheel step");
    rt.runtime_mut().settle_all();
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("settled scroll");

    let offset = rt.inspect_state(|s| s.page_bar.pos().offset[1]);
    assert!(
        (offset - WHEEL_DETENT_POINTS).abs() < 2.0,
        "one wheel detent must scroll ~{WHEEL_DETENT_POINTS}px, got {offset}px"
    );

    // Numeric fields step once per full detent and accumulate 4 quarter-detents into 1 step.
    let mut field =
        crate::controls::NumberFieldState::new(0.0, crate::controls::Range::new(0.0, 100.0, 1.0));
    assert_eq!(
        field.wheel_ticks(WHEEL_DETENT_POINTS, Some(1.0), false),
        Some(1.0)
    );
    for _ in 0..3 {
        assert_eq!(
            field.wheel_ticks(WHEEL_DETENT_POINTS * 0.25, Some(0.25), false),
            None
        );
    }
    assert_eq!(
        field.wheel_ticks(WHEEL_DETENT_POINTS * 0.25, Some(0.25), false),
        Some(2.0)
    );
}

fn clipboard_fixture() -> (WaylandFixture, wl_data_device::WlDataDevice) {
    let mut fixture = WaylandFixture::new(&[
        ("wl_compositor", 1, 4),
        ("wl_seat", 2, 7),
        ("wl_data_device_manager", 3, 3),
    ]);
    let seat = fixture.state.seat.clone().expect("seat");
    let ddm = fixture
        .state
        .data_device_manager
        .clone()
        .expect("data_device_manager");
    let device = ddm.get_data_device(&seat, &fixture.qh, ());
    fixture.state.data_device = Some(device.clone());
    (fixture, device)
}

fn read_source_send(
    fixture: &mut WaylandFixture,
    source: &wl_data_source::WlDataSource,
    mime_type: &str,
) -> Vec<u8> {
    use std::io::Read;

    let (mut read_fd, write_fd) = std::io::pipe().expect("pipe");
    fixture.send(
        source,
        wl_data_source::Event::Send {
            mime_type: mime_type.to_owned(),
            fd: write_fd.into(),
        },
    );
    let mut out = Vec::new();
    read_fd.read_to_end(&mut out).expect("read clipboard pipe");
    out
}

#[test]
fn write_clipboard_utf8_requires_manager_device_and_press_serial() {
    let mut no_mgr = WaylandFixture::new(&[("wl_compositor", 1, 4), ("wl_seat", 2, 7)]);
    assert!(
        !no_mgr
            .state
            .write_clipboard_utf8(&no_mgr.conn, &no_mgr.qh, "192.168.1.1".into())
    );

    let (mut fixture, _device) = clipboard_fixture();
    assert!(
        !fixture
            .state
            .write_clipboard_utf8(&fixture.conn, &fixture.qh, "192.168.1.1".into())
    );

    let seat = fixture.state.seat.clone().expect("seat");
    let caps =
        wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard | wl_seat::Capability::Touch;
    fixture.send(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        },
    );

    let pointer = fixture.state.pointer.clone().expect("pointer");
    for (serial, st) in [
        (41, wl_pointer::ButtonState::Pressed),
        (42, wl_pointer::ButtonState::Released),
    ] {
        fixture.send(
            &pointer,
            wl_pointer::Event::Button {
                serial,
                time: serial,
                button: 0x110,
                state: WEnum::Value(st),
            },
        );
    }
    assert_eq!(fixture.state.last_input_serial, Some(41));

    let keyboard = fixture.state.keyboard.clone().expect("keyboard");
    for (serial, st) in [
        (51, wl_keyboard::KeyState::Pressed),
        (52, wl_keyboard::KeyState::Released),
    ] {
        fixture.send(
            &keyboard,
            wl_keyboard::Event::Key {
                serial,
                time: serial,
                key: 28,
                state: WEnum::Value(st),
            },
        );
    }
    assert_eq!(fixture.state.last_input_serial, Some(51));

    let surface = fixture.surface();
    let touch = fixture.state.touch.clone().expect("touch");
    fixture.send(
        &touch,
        wl_touch::Event::Down {
            serial: 61,
            time: 5,
            surface,
            id: 0,
            x: 1.0,
            y: 1.0,
        },
    );
    assert_eq!(fixture.state.last_input_serial, Some(61));
}

#[test]
fn write_clipboard_utf8_serves_utf8_mimes_and_ignores_stale_cancel() {
    let (mut fixture, _device) = clipboard_fixture();
    fixture.state.last_input_serial = Some(77);

    assert!(fixture.state.write_clipboard_utf8(
        &fixture.conn,
        &fixture.qh,
        "192.168.1.42".to_owned()
    ));
    let first = fixture
        .state
        .clipboard_source
        .clone()
        .expect("first source");

    for mime in [MIME_UTF8, MIME_TEXT_PLAIN, MIME_UTF8_LEGACY] {
        assert_eq!(
            read_source_send(&mut fixture, &first, mime),
            b"192.168.1.42",
            "mime {mime}"
        );
    }
    assert!(read_source_send(&mut fixture, &first, "image/png").is_empty());

    assert!(
        fixture
            .state
            .write_clipboard_utf8(&fixture.conn, &fixture.qh, "10.0.0.1".to_owned())
    );
    let second = fixture
        .state
        .clipboard_source
        .clone()
        .expect("second source");
    assert_ne!(first.id(), second.id());

    fixture.send(&first, wl_data_source::Event::Cancelled);
    assert_eq!(
        fixture.state.clipboard_source.as_ref().map(Proxy::id),
        Some(second.id())
    );
    assert_eq!(
        fixture.state.clipboard_source_text.as_deref(),
        Some("10.0.0.1")
    );
    assert_eq!(
        read_source_send(&mut fixture, &second, MIME_UTF8),
        b"10.0.0.1"
    );

    fixture.send(&second, wl_data_source::Event::Cancelled);
    assert!(fixture.state.clipboard_source.is_none());
    assert!(fixture.state.clipboard_source_text.is_none());
}
