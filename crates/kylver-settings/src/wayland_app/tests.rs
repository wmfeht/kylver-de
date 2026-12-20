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
    // while keeping focused Audio at 100ms for the live mic peak meter.
    for page in SettingsPage::ALL {
        assert_eq!(
            adaptive_poll_interval(page, false, false, true),
            Some(Duration::from_secs(1)),
            "unfocused page {page:?} with pending display revert must tick at 1s"
        );
        let expected_focused = if page == SettingsPage::Audio {
            Duration::from_millis(100)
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

    // Audio focused -> 100ms for live mic peak meter.
    assert_eq!(
        adaptive_poll_interval(SettingsPage::Audio, true, false, false),
        Some(Duration::from_millis(100))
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
        SettingsPage::Keybinds,
        SettingsPage::Extensions,
        SettingsPage::Input,
        SettingsPage::Startup,
        SettingsPage::System,
        SettingsPage::About,
    ] {
        assert_eq!(
            adaptive_poll_interval(page, true, true, false),
            None,
            "non-hardware page {page:?} must perform 0 hardware polls"
        );
    }
}
