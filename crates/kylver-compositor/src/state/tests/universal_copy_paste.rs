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
        impl Dispatch<$proxy, ()> for KbdTestClient {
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
