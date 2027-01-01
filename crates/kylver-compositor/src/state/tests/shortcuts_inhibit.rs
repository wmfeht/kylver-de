// SPDX-License-Identifier: MIT

use std::{ffi::CStr, os::unix::net::UnixStream, sync::Arc};

use kylver_core::WindowId;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1};
use kylver_tokens::{DEFAULT_RELEASE_CHORD, InputConfigOverride};
use smithay::{
    backend::input::{KeyState, Keycode},
    reexports::wayland_server::{Client as ServerClient, Display, Resource, backend::ObjectId},
};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle,
    backend::protocol::ProtocolError,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState as WlKeyState},
        wl_registry,
        wl_seat::WlSeat,
        wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use super::{
    Action, ClientState, KylverState, Size,
    pointer_focus::wayland::{ShmGlobals, TestClient, TestWindow, ack_configure, dispatch_event},
};
use crate::state::input_inhibit::{
    ConfiguredReleaseChord, InhibitedKeyDecision, ShortcutOwnership, classify_inhibited_key,
};

const EV_ESC: u32 = 1;
const EV_2: u32 = 3;
const EV_TAB: u32 = 15;
const EV_O: u32 = 24;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTALT: u32 = 56;
const EV_F2: u32 = 60;
const EV_LEFTMETA: u32 = 125;

#[derive(Default)]
struct InhibitClient {
    globals: ShmGlobals,
    inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    second_seat: Option<WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    key_events: Vec<(u32, WlKeyState)>,
    active_events: usize,
    inactive_events: usize,
}

dispatch_event!(
    InhibitClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| {
        client.globals.bind(proxy, &event, qh);
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "zwp_keyboard_shortcuts_inhibit_manager_v1" {
                client.inhibit_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
            } else if interface == "wl_seat" {
                client.second_seat = Some(proxy.bind(name, version.min(7), qh, ()));
            }
        }
    }
);
dispatch_event!(InhibitClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
dispatch_event!(
    InhibitClient,
    wl_keyboard::WlKeyboard,
    |client, _, event, _| {
        if let wl_keyboard::Event::Key { key, state, .. } = event
            && let wayland_client::WEnum::Value(st) = state
        {
            client.key_events.push((key, st));
        }
    }
);
dispatch_event!(
    InhibitClient,
    ZwpKeyboardShortcutsInhibitorV1,
    |client, _, event, _| match event {
        zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => client.active_events += 1,
        zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => client.inactive_events += 1,
        _ => {}
    }
);
wayland_client::delegate_noop!(InhibitClient: ignore WlCompositor);
wayland_client::delegate_noop!(InhibitClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(InhibitClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(InhibitClient: ignore WlBuffer);
wayland_client::delegate_noop!(InhibitClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(InhibitClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(InhibitClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(InhibitClient: ignore WlSeat);
wayland_client::delegate_noop!(InhibitClient: ignore ZwpKeyboardShortcutsInhibitManagerV1);

#[derive(Default)]
struct OsdShellClient {
    manager: Option<KylverShellManagerV1>,
    commands: Vec<(u32, String, String, String)>,
}

dispatch_event!(
    OsdShellClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            client.manager = Some(proxy.bind(name, version.min(5), qh, ()));
        }
    }
);
dispatch_event!(
    OsdShellClient,
    KylverShellManagerV1,
    |client, _, event, _| {
        if let kylver_shell_manager_v1::Event::ShellCommand {
            seq,
            target,
            action,
            args_json,
        } = event
        {
            client.commands.push((seq, target, action, args_json));
        }
    }
);

struct RawShellClient {
    data: OsdShellClient,
    conn: Connection,
    queue: EventQueue<OsdShellClient>,
}

impl RawShellClient {
    fn connect(display: &Display<KylverState>) -> Self {
        let (socket, peer) = UnixStream::pair().expect("shell socket pair");
        socket.set_nonblocking(true).expect("nonblocking server");
        peer.set_nonblocking(true).expect("nonblocking client");
        let _server = display
            .handle()
            .insert_client(socket, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(peer).expect("connect shell");
        let queue: EventQueue<OsdShellClient> = conn.new_event_queue();
        let _reg = conn.display().get_registry(&queue.handle(), ());
        Self {
            data: OsdShellClient::default(),
            conn,
            queue,
        }
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.data)
                .expect("dispatch shell client");
        }
    }
}

struct InhibitRig {
    display: Display<KylverState>,
    state: KylverState,
    client_a: TestClient<InhibitClient>,
    client_b: TestClient<InhibitClient>,
    shell: RawShellClient,
    win_a: TestWindow,
    _win_b: TestWindow,
    _pool_a: wl_shm_pool::WlShmPool,
    buf_a: WlBuffer,
    _pool_b: wl_shm_pool::WlShmPool,
    _buf_b: WlBuffer,
    id_a: WindowId,
    id_b: WindowId,
}

impl InhibitRig {
    fn new(name: &str) -> Self {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        let mut shell = RawShellClient::connect(&display);
        let mut client_a = TestClient::new(&display, InhibitClient::default());
        let mut client_b = TestClient::new(&display, InhibitClient::default());
        let mut d = display;
        client_a.pump_pair(&mut client_b, &mut d, &mut state);
        shell.pump(&mut d, &mut state);

        let (win_a, pool_a, buf_a) = map_window(&mut client_a, c"inhibit-a");
        let (win_b, pool_b, buf_b) = map_window(&mut client_b, c"inhibit-b");
        for _ in 0..2 {
            win_a.attach(&buf_a);
            win_b.attach(&buf_b);
            client_a.pump_pair(&mut client_b, &mut d, &mut state);
        }
        shell.pump(&mut d, &mut state);

        let id_a = lookup_window_id(&state, &client_a.server, win_a.surface.id().protocol_id());
        let id_b = lookup_window_id(&state, &client_b.server, win_b.surface.id().protocol_id());
        Self {
            display: d,
            state,
            client_a,
            client_b,
            shell,
            win_a,
            _win_b: win_b,
            _pool_a: pool_a,
            buf_a,
            _pool_b: pool_b,
            _buf_b: buf_b,
            id_a,
            id_b,
        }
    }

    fn pump(&mut self) {
        self.client_a
            .pump_pair(&mut self.client_b, &mut self.display, &mut self.state);
        self.shell.pump(&mut self.display, &mut self.state);
    }

    fn focus_a(&mut self) {
        self.state.dispatch(Action::FocusWindow { id: self.id_a });
        self.pump();
    }

    fn focus_b(&mut self) {
        self.state.dispatch(Action::FocusWindow { id: self.id_b });
        self.pump();
    }

    fn inhibit_a(&mut self) -> ZwpKeyboardShortcutsInhibitorV1 {
        let mgr = self
            .client_a
            .data
            .inhibit_mgr
            .as_ref()
            .expect("inhibit manager");
        let inh = mgr.inhibit_shortcuts(
            &self.win_a.surface,
            self.client_a.data.globals.seat(),
            &self.client_a.handle(),
            (),
        );
        self.pump();
        inh
    }

    fn key(&mut self, evdev: u32, pressed: bool, time: u32) {
        let st = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        self.state
            .handle_key_event(Keycode::new(evdev + 8), st, time);
        self.pump();
    }

    fn press_chord(&mut self, evdev_codes: &[u32], mut time: u32) {
        for &code in evdev_codes {
            self.key(code, true, time);
            time += 1;
        }
        for &code in evdev_codes.iter().rev() {
            self.key(code, false, time);
            time += 1;
        }
    }

    fn osd_labels(&self) -> Vec<String> {
        self.shell
            .data
            .commands
            .iter()
            .filter(|(_, target, action, _)| target == "osd" && action == "show")
            .filter_map(|(_, _, _, args)| {
                let parsed: serde_json::Value = serde_json::from_str(args).ok()?;
                parsed
                    .as_array()?
                    .first()?
                    .get("label")?
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }
}

fn lookup_window_id(state: &KylverState, owner: &ServerClient, proto_id: u32) -> WindowId {
    let owner_id = owner.id();
    let matches_owner = |obj: &ObjectId| {
        obj.protocol_id() == proto_id
            && state
                .display_handle
                .get_client(obj.clone())
                .is_ok_and(|c| c.id() == owner_id)
    };
    state
        .surface_to_window
        .iter()
        .find_map(|(obj, &win_id)| matches_owner(obj).then_some(win_id))
        .expect("window id for client surface")
}

fn map_window(
    client: &mut TestClient<InhibitClient>,
    shm_name: &CStr,
) -> (TestWindow, wl_shm_pool::WlShmPool, WlBuffer) {
    let qh: QueueHandle<InhibitClient> = client.handle();
    client.data.keyboard = Some(client.data.globals.seat().get_keyboard(&qh, ()));
    let win = client.data.globals.window(&qh);
    let (pool, buf) = client.data.globals.buffer(&qh, shm_name, (64, 64));
    (win, pool, buf)
}

fn pump_raw(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<InhibitClient>,
    data: &mut InhibitClient,
) -> Option<ProtocolError> {
    for _ in 0..4 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
        if let Some(err) = conn.protocol_error() {
            return Some(err);
        }
    }
    None
}

#[test]
fn already_inhibited_protocol_error_on_duplicate_surface_seat() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-inhibit-dup-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    let (socket, peer) = UnixStream::pair().expect("socket pair");
    socket.set_nonblocking(true).expect("nonblocking server");
    peer.set_nonblocking(true).expect("nonblocking client");
    let _server = display
        .handle()
        .insert_client(socket, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(peer).expect("connect client");
    let mut queue: EventQueue<InhibitClient> = conn.new_event_queue();
    let qh = queue.handle();
    let mut data = InhibitClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    assert!(pump_raw(&mut display, &mut state, &conn, &mut queue, &mut data).is_none());

    let win = data.globals.window(&qh);
    let mgr = data.inhibit_mgr.clone().expect("inhibit mgr");
    let seat = data.globals.seat().clone();
    let first = mgr.inhibit_shortcuts(&win.surface, &seat, &qh, ());
    assert!(pump_raw(&mut display, &mut state, &conn, &mut queue, &mut data).is_none());

    // Destroying the first inhibitor lets the client create a fresh one without error.
    first.destroy();
    assert!(pump_raw(&mut display, &mut state, &conn, &mut queue, &mut data).is_none());
    let _second = mgr.inhibit_shortcuts(&win.surface, &seat, &qh, ());
    assert!(pump_raw(&mut display, &mut state, &conn, &mut queue, &mut data).is_none());

    // Requesting a duplicate inhibitor for the same (wl_surface, wl_seat) must post error 0.
    let _dup = mgr.inhibit_shortcuts(&win.surface, &seat, &qh, ());
    let err = pump_raw(&mut display, &mut state, &conn, &mut queue, &mut data)
        .expect("expected already_inhibited protocol error");
    assert_eq!(err.code, 0);
    assert_eq!(
        err.object_interface,
        "zwp_keyboard_shortcuts_inhibit_manager_v1"
    );
}

#[test]
fn activation_on_focus_and_silent_deactivation_across_lifecycle() {
    let mut rig = InhibitRig::new("kylver-inhibit-lifecycle-test");
    rig.focus_b();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );

    let inh = rig.inhibit_a();
    assert_eq!(rig.client_a.data.active_events, 0);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );

    // Focusing A activates the inhibitor and emits an OSD hint.
    rig.focus_a();
    assert_eq!(rig.client_a.data.active_events, 1);
    assert_eq!(rig.client_a.data.inactive_events, 0);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    assert!(
        rig.osd_labels()
            .iter()
            .any(|l| l.contains("Shortcuts inhibited") && l.contains(DEFAULT_RELEASE_CHORD))
    );

    // Focusing B deactivates silently (no `inactive` event per spec) and restores binds.
    rig.focus_b();
    assert_eq!(rig.client_a.data.inactive_events, 0);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    rig.press_chord(&[EV_LEFTMETA, EV_O], 10);
    assert!(rig.state.core.is_overview_active());
    rig.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    rig.pump();

    // Refocusing A re-activates inhibition; explicit destroy restores compositor binds immediately.
    rig.focus_a();
    assert_eq!(rig.client_a.data.active_events, 2);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    inh.destroy();
    rig.pump();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    rig.press_chord(&[EV_LEFTMETA, EV_O], 20);
    assert!(rig.state.core.is_overview_active());
    rig.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    rig.pump();

    // Recreate inhibitor, unmap A with a null buffer -> silent deactivation.
    let _inhibitor2 = rig.inhibit_a();
    assert_eq!(rig.client_a.data.active_events, 3);
    rig.win_a.surface.attach(None, 0, 0);
    rig.win_a.surface.commit();
    rig.pump();
    assert_eq!(rig.client_a.data.inactive_events, 0);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );

    // Remap and focus A -> re-activates; destroy wl_surface -> silent deactivation.
    rig.win_a.attach(&rig.buf_a);
    rig.pump();
    let remapped_id = lookup_window_id(
        &rig.state,
        &rig.client_a.server,
        rig.win_a.surface.id().protocol_id(),
    );
    rig.state.dispatch(Action::FocusWindow { id: remapped_id });
    rig.pump();
    assert_eq!(rig.client_a.data.active_events, 4);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    rig.win_a.surface.destroy();
    rig.pump();
    assert_eq!(rig.client_a.data.inactive_events, 0);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
}

#[test]
fn passthrough_of_super_workspace_and_workflow_chords_while_inhibited() {
    let mut rig = InhibitRig::new("kylver-inhibit-passthrough-test");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    rig.client_a.data.key_events.clear();

    // Super+O, Super+2, and Alt+Tab must all bypass compositor binds and reach Client A.
    rig.press_chord(&[EV_LEFTMETA, EV_O], 10);
    assert!(!rig.state.core.is_overview_active());
    rig.press_chord(&[EV_LEFTMETA, EV_2], 20);
    assert_eq!(rig.state.core.active_workspace(), 1);
    rig.press_chord(&[EV_LEFTALT, EV_TAB], 30);

    let forwarded_presses: Vec<u32> = rig
        .client_a
        .data
        .key_events
        .iter()
        .filter(|(_, st)| *st == WlKeyState::Pressed)
        .map(|(k, _)| *k)
        .collect();
    assert!(forwarded_presses.contains(&EV_LEFTMETA));
    assert!(forwarded_presses.contains(&EV_O));
    assert!(forwarded_presses.contains(&EV_2));
    assert!(forwarded_presses.contains(&EV_LEFTALT));
    assert!(forwarded_presses.contains(&EV_TAB));
}

#[test]
fn release_chord_breaks_inhibition_swallows_chord_emits_osd_and_supports_custom_config() {
    let mut rig = InhibitRig::new("kylver-inhibit-release-test");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    rig.client_a.data.key_events.clear();
    rig.shell.data.commands.clear();

    // Hold Super, press Escape (plus a repeat press while held), release Escape, release Super.
    rig.key(EV_LEFTMETA, true, 10);
    rig.key(EV_ESC, true, 11);
    assert_eq!(rig.client_a.data.inactive_events, 1);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    assert!(!rig.state.core.is_locked());
    assert!(
        rig.osd_labels()
            .iter()
            .any(|l| l.contains("Shortcuts restored"))
    );

    // Held repeat of Escape must remain swallowed and must NOT lock the session.
    rig.key(EV_ESC, true, 12);
    assert!(!rig.state.core.is_locked());
    rig.key(EV_ESC, false, 13);
    rig.key(EV_LEFTMETA, false, 14);

    assert!(
        rig.client_a
            .data
            .key_events
            .iter()
            .all(|(k, _)| *k != EV_ESC),
        "release chord Escape press/repeat/release must be swallowed"
    );
    assert!(
        rig.client_a
            .data
            .key_events
            .contains(&(EV_LEFTMETA, WlKeyState::Released)),
        "Super release must reach client to avoid a stuck modifier"
    );

    // Compositor shortcuts work again while A remains focused.
    rig.press_chord(&[EV_LEFTMETA, EV_O], 20);
    assert!(rig.state.core.is_overview_active());
    rig.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    rig.pump();
    // Inhibition stays released for the current focus stint; fresh Super+Escape locks session.
    rig.press_chord(&[EV_LEFTMETA, EV_ESC], 30);
    assert!(rig.state.core.is_locked());
}

#[test]
fn custom_release_chord_and_invalid_config_fallback() {
    let mut rig = InhibitRig::new("kylver-inhibit-custom-chord-test");
    rig.state
        .update_input_override(|ov| {
            ov.shortcuts.get_or_insert_default().release_chord = Some("Ctrl+Alt+Escape".to_owned());
        })
        .expect("set custom release chord");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    rig.client_a.data.key_events.clear();

    // Super+Escape is no longer the release chord: it forwards to Client A without locking.
    rig.press_chord(&[EV_LEFTMETA, EV_ESC], 10);
    assert!(!rig.state.core.is_locked());
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    assert!(
        rig.client_a
            .data
            .key_events
            .contains(&(EV_ESC, WlKeyState::Pressed))
    );

    // Ctrl+Alt+Escape breaks inhibition cleanly.
    rig.client_a.data.key_events.clear();
    rig.press_chord(&[EV_LEFTCTRL, EV_LEFTALT, EV_ESC], 20);
    assert_eq!(rig.client_a.data.inactive_events, 1);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    assert!(
        rig.client_a
            .data
            .key_events
            .iter()
            .all(|(k, _)| *k != EV_ESC)
    );

    // Invalid override falls back to DEFAULT_RELEASE_CHORD ("Super+Escape").
    let invalid = InputConfigOverride::from_toml_str("[shortcuts]\nrelease_chord = \"Escape\"\n")
        .expect("parse invalid override");
    rig.state
        .update_input_override(|ov| *ov = invalid)
        .expect("apply invalid override");
    assert_eq!(rig.state.release_chord.label(), DEFAULT_RELEASE_CHORD);
}

#[test]
fn vt_switch_overview_and_session_lock_override_active_inhibition() {
    let mut rig = InhibitRig::new("kylver-inhibit-precedence-test");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    rig.client_a.data.key_events.clear();

    // Ctrl+Alt+F2 VT switch stays unconditionally compositor-owned.
    rig.press_chord(&[EV_LEFTCTRL, EV_LEFTALT, EV_F2], 10);
    assert_eq!(rig.state.take_pending_vt_switch(), Some(2));
    assert!(
        rig.client_a
            .data
            .key_events
            .iter()
            .all(|(k, _)| *k != EV_F2)
    );

    // Overview pauses inhibition without sending `inactive`, duplicate `active`, or OSD.
    let active_before = rig.client_a.data.active_events;
    rig.shell.data.commands.clear();
    rig.state.dispatch(Action::OpenOverview);
    rig.pump();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    assert_eq!(rig.client_a.data.inactive_events, 0);
    rig.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    rig.pump();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    assert_eq!(rig.client_a.data.active_events, active_before);
    assert!(
        rig.osd_labels()
            .iter()
            .all(|l| !l.contains("Shortcuts inhibited"))
    );

    // Session lock unconditionally takes keyboard ownership without emitting `inactive`.
    rig.state.dispatch(Action::LockSession);
    rig.pump();
    assert!(rig.state.core.is_locked());
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    assert_eq!(rig.client_a.data.inactive_events, 0);
}

#[test]
fn release_chord_fallback_and_classifier_pure_helpers() {
    let fallback = ConfiguredReleaseChord::from_config("not-a-valid-bare-key");
    assert_eq!(fallback.label(), DEFAULT_RELEASE_CHORD);

    let mods = smithay::input::keyboard::ModifiersState {
        logo: true,
        ..Default::default()
    };
    let esc_sym =
        smithay::input::keyboard::Keysym::new(smithay::input::keyboard::xkb::keysyms::KEY_Escape);
    let o_sym =
        smithay::input::keyboard::Keysym::new(smithay::input::keyboard::xkb::keysyms::KEY_o);
    assert_eq!(
        classify_inhibited_key(fallback.chord(), &mods, &[esc_sym], false),
        InhibitedKeyDecision::ReleaseInhibitor
    );
    assert_eq!(
        classify_inhibited_key(fallback.chord(), &mods, &[o_sym], false),
        InhibitedKeyDecision::ForwardToClient
    );
}

#[test]
fn focus_window_cross_workspace_does_not_spuriously_activate_inhibited_window() {
    let mut rig = InhibitRig::new("kylver-inhibit-cross-ws-focus-test");
    rig.focus_a();
    rig.state.dispatch(Action::SwitchWorkspace(2));
    rig.pump();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );

    let _inhibitor = rig.inhibit_a();
    assert_eq!(rig.client_a.data.active_events, 0);
    rig.shell.data.commands.clear();

    assert!(rig.state.focus_window(rig.id_b));
    rig.pump();
    assert_eq!(rig.client_a.data.active_events, 0);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    assert!(
        rig.osd_labels()
            .iter()
            .all(|l| !l.contains("Shortcuts inhibited"))
    );
}

#[test]
fn set_focus_none_deactivates_inhibited_shortcuts_and_clears_released_state() {
    let mut rig = InhibitRig::new("kylver-inhibit-focus-none-test");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );

    let kbd = rig.state.keyboard.clone();
    kbd.set_focus(
        &mut rig.state,
        None,
        smithay::utils::SERIAL_COUNTER.next_serial(),
    );
    rig.pump();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    rig.press_chord(&[EV_LEFTMETA, EV_O], 10);
    assert!(rig.state.core.is_overview_active());
    rig.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    rig.pump();

    let server_surf_a = rig
        .state
        .windows
        .get(&rig.id_a)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("server surface a");
    kbd.set_focus(
        &mut rig.state,
        Some(crate::focus::FocusTarget::Wayland(server_surf_a)),
        smithay::utils::SERIAL_COUNTER.next_serial(),
    );
    rig.pump();
    assert_eq!(rig.client_a.data.active_events, 2);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );

    // Release via chord, shift focus away to B during Overview, then cancel back to A:
    // focus genuinely left A and returned, so A's inhibitor reactivates.
    rig.press_chord(&[EV_LEFTMETA, EV_ESC], 20);
    assert_eq!(rig.client_a.data.inactive_events, 1);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    rig.state.dispatch(Action::OpenOverview);
    rig.pump();
    rig.focus_b();
    rig.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    rig.pump();
    assert_eq!(rig.client_a.data.active_events, 3);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
}

#[test]
fn released_inhibitor_reactivates_after_session_lock_drops_focus() {
    let mut rig = InhibitRig::new("kylver-inhibit-lock-release-reset-test");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    assert_eq!(rig.client_a.data.active_events, 1);

    rig.press_chord(&[EV_LEFTMETA, EV_ESC], 10);
    assert_eq!(rig.client_a.data.inactive_events, 1);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );

    rig.state.dispatch(Action::LockSession);
    rig.pump();
    assert!(rig.state.core.is_locked());

    assert!(rig.state.admin_unlock_from_logind());
    rig.pump();
    assert!(!rig.state.core.is_locked());
    assert_eq!(rig.client_a.data.active_events, 2);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
}

#[test]
fn release_chord_validates_xkb_keysyms_aliases_and_snapshot_rejections() {
    let del = ConfiguredReleaseChord::from_config("Ctrl+Alt+Del");
    assert_eq!(del.label(), "Ctrl+Alt+Del");
    let pgdn = ConfiguredReleaseChord::from_config("Super+PgDn");
    assert_eq!(pgdn.label(), "Super+PgDn");
    let super_mods = smithay::input::keyboard::ModifiersState {
        logo: true,
        ..Default::default()
    };
    let next_sym =
        smithay::input::keyboard::Keysym::new(smithay::input::keyboard::xkb::keysyms::KEY_Next);
    assert_eq!(
        classify_inhibited_key(pgdn.chord(), &super_mods, &[next_sym], false),
        InhibitedKeyDecision::ReleaseInhibitor
    );

    for invalid in [
        "Super+Ecsape",
        "Super+Shift_L",
        "Super+Control_R",
        "Super+Alt_L",
        "Super+Caps_Lock",
        "Super+Num_Lock",
    ] {
        let fallback = ConfiguredReleaseChord::from_config(invalid);
        assert_eq!(
            fallback.label(),
            DEFAULT_RELEASE_CHORD,
            "invalid release chord {invalid:?} must fall back"
        );
    }

    let snap = kylver_tokens::InputConfigSnapshot {
        config: kylver_tokens::InputConfig::default(),
        revision: 1,
        rejected_release_chord: Some("Escape".to_owned()),
    };
    assert_eq!(
        ConfiguredReleaseChord::from_snapshot(&snap).label(),
        DEFAULT_RELEASE_CHORD
    );
}

#[test]
fn double_bound_wl_seat_cannot_orphan_or_bypass_released_inhibitor() {
    let mut rig = InhibitRig::new("kylver-inhibit-double-seat-test");
    rig.focus_a();
    let _inhibitor1 = rig.inhibit_a();
    assert_eq!(rig.client_a.data.active_events, 1);
    rig.shell.data.commands.clear();

    let second_seat = rig
        .client_a
        .data
        .second_seat
        .clone()
        .expect("second wl_seat bind");
    let mgr = rig
        .client_a
        .data
        .inhibit_mgr
        .as_ref()
        .expect("inhibit manager");
    let inhibitor2 =
        mgr.inhibit_shortcuts(&rig.win_a.surface, &second_seat, &rig.client_a.handle(), ());
    rig.pump();
    assert_eq!(rig.client_a.data.active_events, 1);
    assert_eq!(rig.client_a.data.inactive_events, 0);
    assert!(
        rig.osd_labels()
            .iter()
            .all(|l| !l.contains("Shortcuts inhibited"))
    );

    inhibitor2.destroy();
    _inhibitor1.destroy();
    rig.pump();

    let mut rig2 = InhibitRig::new("kylver-inhibit-double-seat-release-test");
    rig2.focus_a();
    let _released_inhibitor = rig2.inhibit_a();
    assert_eq!(rig2.client_a.data.active_events, 1);
    rig2.press_chord(&[EV_LEFTMETA, EV_ESC], 10);
    assert_eq!(rig2.client_a.data.inactive_events, 1);
    assert_eq!(
        rig2.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );

    let seat2 = rig2
        .client_a
        .data
        .second_seat
        .clone()
        .expect("second wl_seat bind");
    let mgr2 = rig2
        .client_a
        .data
        .inhibit_mgr
        .as_ref()
        .expect("inhibit manager");
    let _bypass_inhibitor =
        mgr2.inhibit_shortcuts(&rig2.win_a.surface, &seat2, &rig2.client_a.handle(), ());
    rig2.pump();
    assert_eq!(
        rig2.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
    assert_eq!(rig2.client_a.data.active_events, 1);
}

#[test]
fn surface_gone_clears_active_and_released_inhibit_state() {
    let mut rig = InhibitRig::new("kylver-inhibit-surface-gone-test");
    rig.focus_a();
    let _inhibitor = rig.inhibit_a();
    let wl_id = rig
        .state
        .windows
        .get(&rig.id_a)
        .and_then(crate::xwayland::ManagedWindow::wl_surface)
        .expect("wl surface a")
        .id();
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::ClientInhibited
    );
    rig.state.on_shortcuts_inhibit_surface_gone(&wl_id);
    assert_eq!(
        rig.state.shortcut_ownership(),
        ShortcutOwnership::Compositor
    );
}
