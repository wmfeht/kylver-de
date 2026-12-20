// SPDX-License-Identifier: MIT

use super::*;
use rune::{TextEdit, TextStyle, TouchPhase, col, text_input};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use wayland_client::protocol::{wl_compositor, wl_registry};
use wayland_client::{Dispatch, EventQueue, Proxy};

struct ImePanelState {
    query: TextEdit,
    taps: Arc<AtomicUsize>,
    committed: Arc<Mutex<String>>,
}

fn ime_panel_view(state: &ImePanelState, _cx: &mut Cx<ImePanelState>) -> El {
    col()
        .w_full()
        .h_full()
        .gap(8.0)
        .child(
            text_input(&state.query, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("host-query")
                .w(240.0)
                .h(32.0)
                .on_edit(|s: &mut ImePanelState| &mut s.query),
        )
        .child(
            el().key("host-touch-btn")
                .w(120.0)
                .h(32.0)
                .on_press(|s: &mut ImePanelState| {
                    s.taps.fetch_add(1, Ordering::SeqCst);
                }),
        )
}

#[test]
fn host_runtime_routes_ime_and_touch_and_syncs_focused_panel_text_input() {
    // Synthesize a real Wayland ObjectId for surface routing.
    let (client_sock, _server_sock) = UnixStream::pair().expect("socketpair");
    let conn = Connection::from_socket(client_sock).expect("wayland connection");
    let queue: EventQueue<WaylandShellState> = conn.new_event_queue();
    let qh = queue.handle();
    let mut wl = WaylandShellState::new(qh.clone());
    let registry = conn.display().get_registry(&qh, ());
    <WaylandShellState as Dispatch<wl_registry::WlRegistry, ()>>::event(
        &mut wl,
        &registry,
        wl_registry::Event::Global {
            name: 1,
            interface: "wl_compositor".to_owned(),
            version: 4,
        },
        &(),
        &conn,
        &qh,
    );
    // Create surface via compositor proxy bound into wl.
    let panel_surface = registry
        .bind::<wl_compositor::WlCompositor, _, _>(1, 4, &qh, ())
        .create_surface(&qh, ());
    let surface_id = panel_surface.id();

    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let taps = Arc::new(AtomicUsize::new(0));
    let committed = Arc::new(Mutex::new(String::new()));
    mount_editor(&mut host, &taps, &committed);
    host.wayland
        .register_wayland_surface(surface_id.clone(), "launcher");
    focus_editor(&mut host, &surface_id, &records);
    edit_text(&mut host, &surface_id, &committed);
    tap_button(&mut host, surface_id, &taps);
}

fn mount_editor(host: &mut TestHost, taps: &Arc<AtomicUsize>, committed: &Arc<Mutex<String>>) {
    let mut query = TextEdit::new("");
    query.focused = true;
    let spec = SurfaceSpec::rect(
        "launcher",
        PanelRole::Launcher,
        SurfaceLayer::Overlay,
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 120.0,
        },
    );
    let mut panel = RunePanelComponent::new(
        spec,
        ImePanelState {
            query,
            taps: Arc::clone(taps),
            committed: Arc::clone(committed),
        },
        ime_panel_view,
    )
    .expect("build ime panel")
    .with_on_action_drain(|s, _disp| {
        *s.committed.lock().expect("committed lock") = s.query.text.clone();
    });
    panel.set_visible(true);
    host.mount_panel(Box::new(panel), None)
        .expect("mount ime panel");
}

fn focus_editor(host: &mut TestHost, surface_id: &ObjectId, records: &Records) {
    // Initial layout frame establishes caret rect, then IME enter triggers immediate sync.
    host.commit_pending_frames();
    if let Some(p) = host.panels.get_mut("launcher") {
        p.in_flight_seq = None;
    }
    host.wayland.push_event(WaylandEvent::KeyboardEnter {
        surface_id: surface_id.clone(),
    });
    host.wayland.push_event(WaylandEvent::ImeFocus {
        surface_id: surface_id.clone(),
        entered: true,
    });
    host.process_wayland_events();
    host.commit_pending_frames();
    if let Some(p) = host.panels.get_mut("launcher") {
        p.in_flight_seq = None;
    }

    {
        let syncs = &records.lock().expect("records").text_input_syncs;
        assert!(
            syncs
                .iter()
                .any(|s| s.enabled && !s.secure && s.cursor_rect.is_some()),
            "focused text_input panel must sync enabled=true with cursor_rect; got {syncs:?}"
        );
    }
}

fn edit_text(host: &mut TestHost, surface_id: &ObjectId, committed: &Mutex<String>) {
    // Deliver preedit -> delete_surrounding (clears preedit safely without corrupting CJK
    // text) -> commit -> post-commit delete_surrounding (preserves "東京") through HostRuntime.
    host.wayland.push_event(WaylandEvent::ImePreedit {
        surface_id: surface_id.clone(),
        text: Some("とう".to_owned()),
        cursor_begin: 0,
        cursor_end: 6,
    });
    host.wayland.push_event(WaylandEvent::ImeDeleteSurrounding {
        surface_id: surface_id.clone(),
        before_length: u32::MAX,
        after_length: 0,
    });
    host.wayland.push_event(WaylandEvent::ImeCommit {
        surface_id: surface_id.clone(),
        text: "東京".to_owned(),
    });
    host.process_wayland_events();
    host.commit_pending_frames();
    if let Some(p) = host.panels.get_mut("launcher") {
        p.in_flight_seq = None;
    }
    assert_eq!(committed.lock().expect("committed").as_str(), "東京");

    host.wayland.push_event(WaylandEvent::ImeDeleteSurrounding {
        surface_id: surface_id.clone(),
        before_length: 6,
        after_length: 0,
    });
    host.process_wayland_events();
    host.commit_pending_frames();
    if let Some(p) = host.panels.get_mut("launcher") {
        p.in_flight_seq = None;
    }
    assert_eq!(
        committed.lock().expect("committed").as_str(),
        "東京",
        "post-commit delete_surrounding_text must not corrupt multi-byte CJK text"
    );
}

fn tap_button(host: &mut TestHost, surface_id: ObjectId, taps: &AtomicUsize) {
    // Tap the button at (40, 56) via wl_touch.
    host.wayland.push_event(WaylandEvent::Touch {
        surface_id: surface_id.clone(),
        id: 0,
        phase: TouchPhase::Started,
        x: 40.0,
        y: 56.0,
        time_ms: 100,
    });
    host.process_wayland_events();
    host.commit_pending_frames();
    if let Some(p) = host.panels.get_mut("launcher") {
        p.in_flight_seq = None;
    }
    host.wayland.push_event(WaylandEvent::Touch {
        surface_id,
        id: 0,
        phase: TouchPhase::Ended,
        x: 40.0,
        y: 56.0,
        time_ms: 130,
    });
    host.process_wayland_events();
    host.commit_pending_frames();
    assert_eq!(
        taps.load(Ordering::SeqCst),
        1,
        "HostRuntime must route wl_touch events to the touched panel driver"
    );
}

#[test]
fn host_runtime_forwards_keyboard_layout_actions_to_transport() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.handle_action(ShellAction::SwitchKeyboardLayout(1));
    runtime.handle_action(ShellAction::SwitchKeyboardLayout(-1));
    runtime.handle_action(ShellAction::SetKeyboardLayoutIndex(2));

    let rec = records.lock().expect("records");
    assert_eq!(rec.keyboard_layout_switches, vec![1, -1]);
    assert_eq!(rec.keyboard_layout_indices, vec![2]);
}
