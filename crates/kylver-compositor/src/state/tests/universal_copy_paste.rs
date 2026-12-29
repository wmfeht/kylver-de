// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_luau::{KeybindOverrides, UniversalCopyPastePolicy};
use kylver_tokens::hdr::MatchPattern;
use smithay::{
    backend::input::{KeyState, Keycode},
    reexports::wayland_server::Display,
    utils::SERIAL_COUNTER,
    wayland::shell::xdg::XdgToplevelSurfaceData,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState as WlKeyState, WlKeyboard},
        wl_registry,
        wl_seat::WlSeat,
        wl_surface::WlSurface as ClientSurface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface, xdg_toplevel as client_toplevel, xdg_wm_base,
};

use crate::{
    focus::FocusTarget,
    state::{ClientState, KylverState},
};

const EV_LEFTMETA: u32 = 125;
const EV_C: u32 = 46;
const EV_V: u32 = 47;
const EV_X: u32 = 45;
const EV_LEFTSHIFT: u32 = 42;

const SHIFT_MASK: u32 = 1 << 0;
const CTRL_MASK: u32 = 1 << 2;
const LOGO_MASK: u32 = 1 << 6;

#[derive(Debug, Clone, PartialEq, Eq)]
enum KbdEvent {
    Modifiers { depressed: u32 },
    Key { evdev: u32, pressed: bool },
}

#[derive(Default)]
struct KbdTestClient {
    events: Vec<KbdEvent>,
    compositor: Option<WlCompositor>,
    seat: Option<WlSeat>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
}

delegate_noop!(KbdTestClient: ignore WlCompositor);
delegate_noop!(KbdTestClient: ignore ClientSurface);
delegate_noop!(KbdTestClient: ignore WlSeat);
delegate_noop!(KbdTestClient: ignore xdg_wm_base::XdgWmBase);
delegate_noop!(KbdTestClient: ignore xdg_surface::XdgSurface);
delegate_noop!(KbdTestClient: ignore client_toplevel::XdgToplevel);

macro_rules! kbd_dispatch {
    ($proxy:ty => $handler:ident) => {
        kbd_dispatch!(KbdTestClient: $proxy => $handler);
    };
    ($client:ty: $proxy:ty => $handler:ident) => {
        impl Dispatch<$proxy, ()> for $client {
            fn event(
                state: &mut Self,
                proxy: &$proxy,
                event: <$proxy as wayland_client::Proxy>::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                state.$handler(proxy, event, qh);
            }
        }
    };
}

impl KbdTestClient {
    fn on_registry(
        &mut self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_seat" => {
                    let seat: WlSeat = registry.bind(name, version.min(5), qh, ());
                    let _ = seat.get_keyboard(qh, ());
                    self.seat = Some(seat);
                }
                "xdg_wm_base" => self.wm_base = Some(registry.bind(name, version.min(3), qh, ())),
                _ => {}
            }
        }
    }

    fn on_keyboard(&mut self, _: &WlKeyboard, event: wl_keyboard::Event, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => {
                self.events.push(KbdEvent::Modifiers {
                    depressed: mods_depressed,
                });
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                let pressed =
                    matches!(key_state, wayland_client::WEnum::Value(WlKeyState::Pressed));
                self.events.push(KbdEvent::Key {
                    evdev: key,
                    pressed,
                });
            }
            _ => {}
        }
    }
}

kbd_dispatch!(wl_registry::WlRegistry => on_registry);
kbd_dispatch!(WlKeyboard => on_keyboard);

struct TestEnv {
    display: Display<KylverState>,
    state: KylverState,
    conn: Connection,
    queue: EventQueue<KbdTestClient>,
    data: KbdTestClient,
    server_surface: Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
    time: u32,
}

impl TestEnv {
    fn new(name: &str, enabled: bool) -> Self {
        let (display, state) = super::test_state(name, super::Size::new(1280, 720));
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let _ = conn.display().get_registry(&qh, ());

        let mut env = Self {
            display,
            state,
            conn,
            queue,
            data: KbdTestClient::default(),
            server_surface: None,
            time: 10,
        };
        env.init_toplevel(&qh);
        env.set_policy_enabled(enabled);
        env
    }

    fn init_toplevel(&mut self, qh: &QueueHandle<KbdTestClient>) {
        self.pump();
        let compositor = self.data.compositor.as_ref().expect("wl_compositor");
        let wm_base = self.data.wm_base.as_ref().expect("xdg_wm_base");
        let surface = compositor.create_surface(qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, ());
        let _toplevel = xdg_surface.get_toplevel(qh, ());
        surface.commit();
        self.pump();

        let server_surface = self
            .state
            .windows
            .values()
            .next()
            .and_then(|w| w.wl_surface())
            .expect("server toplevel surface");
        self.server_surface = Some(server_surface.clone());

        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.state.keyboard.clone();
        keyboard.set_focus(
            &mut self.state,
            Some(FocusTarget::Wayland(server_surface)),
            serial,
        );
        self.sync();
        self.data.events.clear();
    }

    fn set_app_id(&self, app_id: &str) {
        let surface = self.server_surface.as_ref().expect("server surface");
        smithay::wayland::compositor::with_states(surface, |states| {
            if let Some(mutex) = states.data_map.get::<XdgToplevelSurfaceData>()
                && let Ok(mut guard) = mutex.lock()
            {
                guard.app_id = Some(app_id.to_owned());
            }
        });
    }

    fn set_policy_enabled(&mut self, enabled: bool) {
        let overrides = KeybindOverrides {
            universal_copy_paste: UniversalCopyPastePolicy {
                enabled,
                terminals: Vec::new(),
                exclusions: vec![MatchPattern::Exact("org.example.remote".to_owned())],
            },
            ..KeybindOverrides::default()
        };
        self.state.workflow_registry.set_overrides(overrides);
    }

    fn pump(&mut self) {
        let _ = self.conn.flush();
        let _ = self.display.dispatch_clients(&mut self.state);
        let _ = self.display.flush_clients();
        let _ = self.queue.dispatch_pending(&mut self.data);
        let _ = self.queue.flush();
        if let Some(guard) = self.conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.queue.dispatch_pending(&mut self.data);
    }

    fn sync(&mut self) {
        self.pump();
        self.pump();
    }

    fn press(&mut self, evdev: u32) {
        self.state
            .handle_key_event(Keycode::new(evdev + 8), KeyState::Pressed, self.time);
        self.time += 1;
    }

    fn release(&mut self, evdev: u32) {
        self.state
            .handle_key_event(Keycode::new(evdev + 8), KeyState::Released, self.time);
        self.time += 1;
    }

    fn send_super_chord(&mut self, evdev: u32) -> Vec<KbdEvent> {
        self.data.events.clear();
        self.press(EV_LEFTMETA);
        self.press(evdev);
        self.release(evdev);
        self.release(EV_LEFTMETA);
        self.sync();
        std::mem::take(&mut self.data.events)
    }
}

fn expected_super_events(key: u32, translated_mods: Option<u32>) -> Vec<KbdEvent> {
    let mut events = vec![
        KbdEvent::Key {
            evdev: EV_LEFTMETA,
            pressed: true,
        },
        KbdEvent::Modifiers {
            depressed: LOGO_MASK,
        },
    ];
    if let Some(mods) = translated_mods {
        events.push(KbdEvent::Modifiers { depressed: mods });
    }
    events.push(KbdEvent::Key {
        evdev: key,
        pressed: true,
    });
    events.push(KbdEvent::Key {
        evdev: key,
        pressed: false,
    });
    if translated_mods.is_some() {
        events.push(KbdEvent::Modifiers {
            depressed: LOGO_MASK,
        });
    }
    events.push(KbdEvent::Key {
        evdev: EV_LEFTMETA,
        pressed: false,
    });
    events.push(KbdEvent::Modifiers { depressed: 0 });
    events
}

#[test]
fn disabled_by_default_passes_raw_super_c() {
    let mut env = TestEnv::new("kylver-ucp-disabled", false);
    env.set_app_id("firefox");
    assert_eq!(
        env.send_super_chord(EV_C),
        expected_super_events(EV_C, None)
    );
}

#[test]
fn gui_app_translates_without_shift_or_super() {
    let mut env = TestEnv::new("kylver-ucp-gui", true);
    env.set_app_id("firefox");
    for key in [EV_C, EV_V, EV_X] {
        assert_eq!(
            env.send_super_chord(key),
            expected_super_events(key, Some(CTRL_MASK)),
            "gui key {key}"
        );
    }
}

#[test]
fn terminal_translates_with_shift_and_swallows_cut() {
    let mut env = TestEnv::new("kylver-ucp-term", true);
    env.set_app_id("foot");
    for key in [EV_C, EV_V] {
        assert_eq!(
            env.send_super_chord(key),
            expected_super_events(key, Some(CTRL_MASK | SHIFT_MASK)),
            "terminal key {key}"
        );
    }
    assert_eq!(
        env.send_super_chord(EV_X),
        vec![
            KbdEvent::Key {
                evdev: EV_LEFTMETA,
                pressed: true,
            },
            KbdEvent::Modifiers {
                depressed: LOGO_MASK,
            },
            KbdEvent::Key {
                evdev: EV_LEFTMETA,
                pressed: false,
            },
            KbdEvent::Modifiers { depressed: 0 },
        ],
        "Super+X must be swallowed on terminals"
    );
}

#[test]
fn exclusions_pass_raw_super_chord() {
    let mut env = TestEnv::new("kylver-ucp-excl", true);
    for excluded in ["qemu-system-x86_64", "org.example.remote"] {
        env.set_app_id(excluded);
        assert_eq!(
            env.send_super_chord(EV_C),
            expected_super_events(EV_C, None),
            "excluded {excluded}"
        );
    }
}

#[test]
fn super_shift_v_remains_workflow_chord() {
    let mut env = TestEnv::new("kylver-ucp-shift-v", true);
    env.set_app_id("firefox");
    env.data.events.clear();
    env.press(EV_LEFTMETA);
    env.press(EV_LEFTSHIFT);
    env.press(EV_V);
    env.release(EV_V);
    env.release(EV_LEFTSHIFT);
    env.release(EV_LEFTMETA);
    env.sync();
    assert!(
        env.data
            .events
            .iter()
            .all(|ev| !matches!(ev, KbdEvent::Key { evdev: EV_V, .. })),
        "Super+Shift+V must remain a workflow chord, got {:?}",
        env.data.events
    );
}

fn expected_paste_events(mods: u32) -> Vec<KbdEvent> {
    vec![
        KbdEvent::Modifiers { depressed: mods },
        KbdEvent::Key {
            evdev: EV_V,
            pressed: true,
        },
        KbdEvent::Key {
            evdev: EV_V,
            pressed: false,
        },
        KbdEvent::Modifiers { depressed: 0 },
    ]
}

fn first_window_id(env: &TestEnv) -> kylver_core::WindowId {
    env.state
        .windows
        .keys()
        .next()
        .copied()
        .expect("registered window id")
}

fn assert_paste_shortcut(
    env: &mut TestEnv,
    win_id: kylver_core::WindowId,
    app_id: &str,
    expected_mods: u32,
) {
    env.set_app_id(app_id);
    env.data.events.clear();
    assert!(env.state.paste_window(win_id));
    env.sync();
    assert_eq!(env.data.events, expected_paste_events(expected_mods));
}

#[test]
fn paste_window_sends_ctrl_v_for_gui_and_ctrl_shift_v_for_terminals_even_when_ucp_disabled() {
    let mut env = TestEnv::new("kylver-paste-window-shortcuts", false);
    let win_id = first_window_id(&env);

    assert_paste_shortcut(&mut env, win_id, "firefox", CTRL_MASK);
    assert_paste_shortcut(&mut env, win_id, "foot", CTRL_MASK | SHIFT_MASK);

    env.state.workflow_registry.set_overrides(KeybindOverrides {
        universal_copy_paste: UniversalCopyPastePolicy {
            enabled: false,
            terminals: vec![MatchPattern::Glob("my-custom-term-*".to_owned())],
            exclusions: Vec::new(),
        },
        ..KeybindOverrides::default()
    });
    assert_paste_shortcut(
        &mut env,
        win_id,
        "my-custom-term-dev",
        CTRL_MASK | SHIFT_MASK,
    );
}

#[derive(Default)]
struct TestShellClient {
    compositor: Option<WlCompositor>,
    manager:
        Option<kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1>,
}

impl TestShellClient {
    fn on_registry(
        &mut self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.manager = Some(reg.bind(name, version.min(21), qh, ()));
                }
                _ => {}
            }
        }
    }
}

kbd_dispatch!(TestShellClient: wl_registry::WlRegistry => on_registry);

delegate_noop!(TestShellClient: ignore WlCompositor);
delegate_noop!(TestShellClient: ignore ClientSurface);
delegate_noop!(
    TestShellClient: ignore kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1
);
delegate_noop!(
    TestShellClient: ignore kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1
);

struct ConnectedShellPanel {
    conn: Connection,
    manager: kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
    panel: kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1,
}

impl ConnectedShellPanel {
    fn flush_into(&self, env: &mut TestEnv) {
        let _ = self.conn.flush();
        let _ = env.display.dispatch_clients(&mut env.state);
        let _ = env.display.flush_clients();
        env.sync();
    }
}

fn attach_exclusive_shell_panel(env: &mut TestEnv) -> ConnectedShellPanel {
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
        KeyboardInteractivity, PanelLayer, PanelRole,
    };

    let (shell_srv, shell_cli) = UnixStream::pair().expect("shell socket pair");
    env.display
        .handle()
        .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(shell_cli).expect("shell conn");
    let mut queue = conn.new_event_queue::<TestShellClient>();
    let qh = queue.handle();
    let mut data = TestShellClient::default();
    let _ = conn.display().get_registry(&qh, ());
    for _ in 0..4 {
        let _ = conn.flush();
        let _ = env.display.dispatch_clients(&mut env.state);
        let _ = env.display.flush_clients();
        let _ = queue.dispatch_pending(&mut data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(&mut data);
    }
    let manager = data.manager.expect("shell manager");
    let surf = data
        .compositor
        .expect("shell compositor")
        .create_surface(&qh, ());
    let panel = manager.create_panel(
        &surf,
        None,
        PanelRole::Modal,
        PanelLayer::Overlay,
        "luau-modal".to_owned(),
        &qh,
        (),
    );
    panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    panel.set_visible(1);
    let connected = ConnectedShellPanel {
        conn,
        manager,
        panel,
    };
    connected.flush_into(env);
    connected
}

#[test]
fn paste_window_refuses_missing_locked_and_exclusive_shell_targets() {
    let mut env = TestEnv::new("kylver-paste-window-guards", false);
    let win_id = first_window_id(&env);
    env.set_app_id("firefox");

    env.data.events.clear();
    assert!(!env.state.paste_window(kylver_core::WindowId(99_999)));
    env.sync();
    assert!(env.data.events.is_empty());

    env.state.dispatch(kylver_core::Action::LockSession);
    env.data.events.clear();
    assert!(!env.state.paste_window(win_id));
    env.sync();
    assert!(env.data.events.is_empty());
    env.state.dispatch(kylver_core::Action::SessionUnlocked);

    let shell = attach_exclusive_shell_panel(&mut env);
    env.data.events.clear();
    assert!(!env.state.paste_window(win_id));
    env.sync();
    assert!(
        env.data.events.is_empty(),
        "must not inject paste while exclusive shell panel is visible"
    );

    shell.panel.set_visible(0);
    let (lo, hi) = kylver_protocol::wayland::pack_u64(win_id.0);
    shell.manager.paste_window(lo, hi);
    shell.flush_into(&mut env);

    // Focus restoration after hiding the exclusive modal sends initial modifier state.
    let mut expected = vec![KbdEvent::Modifiers { depressed: 0 }];
    expected.extend(expected_paste_events(CTRL_MASK));
    assert_eq!(env.data.events, expected);

    env.state.dispatch(kylver_core::Action::StashWindow(win_id));
    assert!(env.state.core.is_window_stashed(win_id));
    env.data.events.clear();
    assert!(!env.state.paste_window(win_id));
    env.sync();
    assert!(
        env.data.events.is_empty(),
        "must not inject paste into a stashed window"
    );
}

#[test]
fn paste_window_clears_logo_and_alt_and_restores_previous_modifiers() {
    const EV_LEFTALT: u32 = 56;
    const ALT_MASK: u32 = 1 << 3;

    let mut env = TestEnv::new("kylver-paste-window-mods", false);
    let win_id = first_window_id(&env);

    env.press(EV_LEFTMETA);
    env.press(EV_LEFTALT);
    env.press(EV_LEFTSHIFT);
    env.sync();
    let held_mask = LOGO_MASK | ALT_MASK | SHIFT_MASK;
    let saved_mods = env.state.modifiers;
    assert!(saved_mods.logo && saved_mods.alt && saved_mods.shift);

    for (app_id, expected_synth) in [("firefox", CTRL_MASK), ("foot", CTRL_MASK | SHIFT_MASK)] {
        env.set_app_id(app_id);
        env.data.events.clear();
        assert!(env.state.paste_window(win_id));
        env.sync();
        assert_eq!(
            env.data.events,
            vec![
                KbdEvent::Modifiers {
                    depressed: expected_synth,
                },
                KbdEvent::Key {
                    evdev: EV_V,
                    pressed: true,
                },
                KbdEvent::Key {
                    evdev: EV_V,
                    pressed: false,
                },
                KbdEvent::Modifiers {
                    depressed: held_mask,
                },
            ],
            "paste_window must clear logo/alt and restore modifiers for {app_id}"
        );
        assert_eq!(env.state.modifiers, saved_mods);
    }

    env.release(EV_LEFTSHIFT);
    env.release(EV_LEFTALT);
    env.release(EV_LEFTMETA);
}
