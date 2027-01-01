// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Action, Size};
use kylver_protocol::{
    ipc::OutputSummary,
    wayland::client::{
        kylver_portal_bridge_manager_v1::{InputCaptureCapability, KylverPortalBridgeManagerV1},
        kylver_portal_input_capture_v1::{
            self, ButtonState as CaptureButtonState, KeyState as CaptureKeyState,
            KylverPortalInputCaptureV1,
        },
        kylver_shell_manager_v1::{self, KylverShellManagerV1},
    },
};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::wayland_server::{Client, Display},
    utils::Point,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_registry, wl_seat::WlSeat},
};

use crate::state::{ClientState, KylverState, input_inhibit::ConfiguredReleaseChord};

const EV_ESC: u32 = 1;
const EV_A: u32 = 30;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTALT: u32 = 56;
const EV_F2: u32 = 60;
const EV_LEFTMETA: u32 = 125;

#[derive(Debug, Clone, PartialEq)]
enum IcEvent {
    Zone {
        zone_set: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
    ZonesChanged {
        zone_set: u32,
    },
    BarrierFailed {
        commit_id: u32,
        barrier_id: u32,
    },
    BarriersCommitted {
        commit_id: u32,
    },
    Activated {
        activation_id: u32,
        barrier_id: u32,
        x: f64,
        y: f64,
    },
    Deactivated {
        activation_id: u32,
    },
    Disabled,
    Motion {
        dx: f64,
        dy: f64,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    Frame,
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers {
        depressed: u32,
    },
}

#[derive(Default)]
struct IcClient {
    manager: Option<KylverPortalBridgeManagerV1>,
    shell_mgr: Option<KylverShellManagerV1>,
    events: Vec<IcEvent>,
    osd_commands: Vec<String>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for IcClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "kylver_portal_bridge_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "kylver_shell_manager_v1" if state.shell_mgr.is_none() => {
                    state.shell_mgr = Some(registry.bind(name, version.min(11), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for IcClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_shell_manager_v1::Event::ShellCommand {
            target, args_json, ..
        } = event
            && target == "osd"
        {
            state.osd_commands.push(args_json);
        }
    }
}

impl Dispatch<KylverPortalInputCaptureV1, ()> for IcClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalInputCaptureV1,
        event: kylver_portal_input_capture_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_input_capture_v1::Event::Zone {
                zone_set,
                x,
                y,
                width,
                height,
            } => state.events.push(IcEvent::Zone {
                zone_set,
                x,
                y,
                width,
                height,
            }),
            kylver_portal_input_capture_v1::Event::ZonesChanged { zone_set } => {
                state.events.push(IcEvent::ZonesChanged { zone_set });
            }
            kylver_portal_input_capture_v1::Event::BarrierFailed {
                commit_id,
                barrier_id,
            } => state.events.push(IcEvent::BarrierFailed {
                commit_id,
                barrier_id,
            }),
            kylver_portal_input_capture_v1::Event::BarriersCommitted { commit_id } => {
                state.events.push(IcEvent::BarriersCommitted { commit_id });
            }
            kylver_portal_input_capture_v1::Event::Activated {
                activation_id,
                barrier_id,
                x,
                y,
            } => state.events.push(IcEvent::Activated {
                activation_id,
                barrier_id,
                x,
                y,
            }),
            kylver_portal_input_capture_v1::Event::Deactivated { activation_id } => {
                state.events.push(IcEvent::Deactivated { activation_id });
            }
            kylver_portal_input_capture_v1::Event::Disabled => {
                state.events.push(IcEvent::Disabled);
            }
            kylver_portal_input_capture_v1::Event::PointerMotion { dx, dy, .. } => {
                state.events.push(IcEvent::Motion { dx, dy });
            }
            kylver_portal_input_capture_v1::Event::PointerButton {
                button, state: st, ..
            } => {
                let pressed = matches!(st, WEnum::Value(CaptureButtonState::Pressed));
                state.events.push(IcEvent::Button { button, pressed });
            }
            kylver_portal_input_capture_v1::Event::PointerFrame => {
                state.events.push(IcEvent::Frame);
            }
            kylver_portal_input_capture_v1::Event::KeyboardKey { key, state: st, .. } => {
                let pressed = matches!(st, WEnum::Value(CaptureKeyState::Pressed));
                state.events.push(IcEvent::Key { key, pressed });
            }
            kylver_portal_input_capture_v1::Event::KeyboardModifiers { depressed, .. } => {
                state.events.push(IcEvent::Modifiers { depressed });
            }
            _ => {}
        }
    }
}

delegate_noop!(IcClient: ignore KylverPortalBridgeManagerV1);
delegate_noop!(IcClient: ignore WlSeat);

struct IcFixture {
    display: Display<KylverState>,
    state: KylverState,
    _server_client: Client,
    _shell_server_client: Client,
    conn: Connection,
    queue: EventQueue<IcClient>,
    qh: QueueHandle<IcClient>,
    client: IcClient,
    _registry: wl_registry::WlRegistry,
    shell_conn: Connection,
    shell_queue: EventQueue<IcClient>,
    shell_client: IcClient,
    _shell_registry: wl_registry::WlRegistry,
}

impl IcFixture {
    fn new(name: &str) -> Self {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.configure_primary_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 0,
            y: 0,
            scale_120: 120,
            refresh_mhz: 60_000,
            enabled: true,
            ..OutputSummary::default()
        });
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_portal()))
            .expect("insert portal client");
        let conn = Connection::from_socket(client_sock).expect("connect portal");
        let queue = conn.new_event_queue::<IcClient>();
        let qh = queue.handle();
        let client = IcClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        let (shell_srv, shell_cli) = UnixStream::pair().expect("shell socket pair");
        let _shell_server_client = display
            .handle()
            .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert shell client");
        let shell_conn = Connection::from_socket(shell_cli).expect("connect shell");
        let shell_queue = shell_conn.new_event_queue::<IcClient>();
        let shell_qh = shell_queue.handle();
        let shell_client = IcClient::default();
        let _shell_registry = shell_conn.display().get_registry(&shell_qh, ());

        let mut fx = Self {
            display,
            state,
            _server_client,
            _shell_server_client,
            conn,
            queue,
            qh,
            client,
            _registry,
            shell_conn,
            shell_queue,
            shell_client,
            _shell_registry,
        };
        fx.pump();
        fx
    }

    fn pump(&mut self) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            let _ = self.shell_conn.flush();
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch server");
            self.display.flush_clients().expect("flush server");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            self.queue
                .dispatch_pending(&mut self.client)
                .expect("dispatch client");
            if let Some(guard) = self.shell_queue.prepare_read() {
                let _ = guard.read();
            }
            self.shell_queue
                .dispatch_pending(&mut self.shell_client)
                .expect("dispatch shell client");
        }
    }

    fn manager(&self) -> KylverPortalBridgeManagerV1 {
        self.client
            .manager
            .clone()
            .expect("kylver_portal_bridge_manager_v1 v4")
    }

    fn latest_zone_set(&self) -> u32 {
        self.client
            .events
            .iter()
            .rev()
            .find_map(|ev| match ev {
                IcEvent::ZonesChanged { zone_set } => Some(*zone_set),
                _ => None,
            })
            .expect("zones_changed event")
    }
}

#[test]
fn input_capture_barriers_crossing_forwarding_release_and_hotplug() {
    let mut fx = IcFixture::new("ic-flow");
    let mgr = fx.manager();
    assert_eq!(mgr.version(), 4);
    let session = mgr.create_input_capture_session(
        "com.deskflow.Deskflow".to_owned(),
        InputCaptureCapability::Keyboard as u32 | InputCaptureCapability::Pointer as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    let zs1 = fx.latest_zone_set();
    assert!(fx.client.events.contains(&IcEvent::Zone {
        zone_set: zs1,
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }));

    // Submit mixed valid (id=1) and invalid (id=0, id=2 interior) barriers.
    session.clear_pending_barriers();
    session.add_barrier(1, 0, 0, 1919, 0);
    session.add_barrier(0, 0, 0, 100, 0);
    session.add_barrier(2, 0, 400, 1000, 400);
    session.commit_barriers(zs1, 10);
    fx.pump();
    assert!(fx.client.events.contains(&IcEvent::BarrierFailed {
        commit_id: 10,
        barrier_id: 0,
    }));
    assert!(fx.client.events.contains(&IcEvent::BarrierFailed {
        commit_id: 10,
        barrier_id: 2,
    }));
    assert!(
        !fx.client
            .events
            .iter()
            .any(|e| matches!(e, IcEvent::BarrierFailed { barrier_id: 1, .. }))
    );
    assert!(
        fx.client
            .events
            .contains(&IcEvent::BarriersCommitted { commit_id: 10 })
    );

    // Enable and cross the top edge barrier.
    session.enable();
    fx.pump();
    fx.state.pointer_location = Point::from((500.0, 5.0));
    let _ = fx.state.apply_relative_pointer_motion(
        (0.0, -10.0).into(),
        (0.0, -10.0).into(),
        100,
        100_000,
    );
    fx.pump();
    let act_id = fx
        .client
        .events
        .iter()
        .find_map(|ev| match ev {
            IcEvent::Activated {
                activation_id,
                barrier_id: 1,
                ..
            } => Some(*activation_id),
            _ => None,
        })
        .expect("activated event");
    assert!(fx.state.is_input_capture_active());
    assert!(
        fx.shell_client
            .osd_commands
            .iter()
            .any(|s| s.contains("Input captured"))
    );

    // Captured motion, button, and key are forwarded.
    let _ = fx.state.apply_relative_pointer_motion(
        (14.0, -3.0).into(),
        (14.0, -3.0).into(),
        110,
        110_000,
    );
    fx.state
        .apply_pointer_button(0x110, ButtonState::Pressed, 120);
    fx.state
        .handle_key_event(Keycode::new(EV_A + 8), KeyState::Pressed, 130);
    fx.state
        .handle_key_event(Keycode::new(EV_A + 8), KeyState::Released, 140);
    fx.pump();
    assert!(
        fx.client
            .events
            .contains(&IcEvent::Motion { dx: 14.0, dy: -3.0 })
    );
    assert!(fx.client.events.contains(&IcEvent::Button {
        button: 0x110,
        pressed: true,
    }));
    assert!(fx.client.events.contains(&IcEvent::Key {
        key: EV_A,
        pressed: true,
    }));
    assert!(fx.client.events.contains(&IcEvent::Key {
        key: EV_A,
        pressed: false,
    }));

    // Release with cursor warp keeps session armed for future crossings.
    session.release(act_id, 1, 800.0, 400.0);
    fx.pump();
    assert!(!fx.state.is_input_capture_active());
    assert_eq!(fx.state.pointer_location, Point::from((800.0, 400.0)));
    assert!(fx.client.events.contains(&IcEvent::Deactivated {
        activation_id: act_id,
    }));

    // Output hotplug emits zones_changed with a new zone_set and rejects stale commits.
    let _hdmi = fx.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        x: 1920,
        y: 0,
        scale_120: 120,
        refresh_mhz: 60_000,
        enabled: true,
        ..OutputSummary::default()
    });
    fx.pump();
    let zs2 = fx.latest_zone_set();
    assert_ne!(zs1, zs2);
    session.clear_pending_barriers();
    session.add_barrier(7, 0, 0, 1919, 0);
    session.commit_barriers(zs1, 11);
    fx.pump();
    assert!(fx.client.events.contains(&IcEvent::BarrierFailed {
        commit_id: 11,
        barrier_id: 7,
    }));

    session.destroy();
    fx.pump();
    assert_eq!(fx.state.portal_bridge.input_capture_session_count(), 0);
}

#[test]
fn input_capture_release_chord_vt_switch_lock_abort_and_cap_gating() {
    let mut fx = IcFixture::new("ic-escape");
    fx.state.release_chord = ConfiguredReleaseChord::from_config("Ctrl+Alt+Escape");

    let mgr = fx.manager();
    let session = mgr.create_input_capture_session(
        "com.example.Kvm".to_owned(),
        InputCaptureCapability::Keyboard as u32 | InputCaptureCapability::Pointer as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    let zs = fx.latest_zone_set();
    session.clear_pending_barriers();
    session.add_barrier(1, 0, 0, 1919, 0);
    session.commit_barriers(zs, 1);
    session.enable();
    fx.pump();

    fx.state.pointer_location = Point::from((300.0, 2.0));
    let _ =
        fx.state
            .apply_relative_pointer_motion((0.0, -5.0).into(), (0.0, -5.0).into(), 10, 10_000);
    fx.pump();
    assert!(fx.state.is_input_capture_active());

    // Hold a key and press Ctrl+Alt+F2 -> VT switch remains unconditionally compositor-owned.
    fx.state
        .handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Pressed, 20);
    fx.state
        .handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 25);
    fx.state
        .handle_key_event(Keycode::new(EV_F2 + 8), KeyState::Pressed, 30);
    assert_eq!(fx.state.pending_vt_switch, Some(2));
    fx.state
        .handle_key_event(Keycode::new(EV_F2 + 8), KeyState::Released, 35);

    // Custom release chord (Ctrl+Alt+Escape) breaks capture, releases held keys, and shows OSD.
    fx.state
        .handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, 40);
    fx.pump();
    assert!(!fx.state.is_input_capture_active());
    assert!(fx.client.events.contains(&IcEvent::Disabled));
    assert!(
        fx.shell_client
            .osd_commands
            .iter()
            .any(|s| s.contains("Input capture released"))
    );
    assert!(fx.client.events.iter().any(|ev| matches!(
        ev,
        IcEvent::Key {
            key: EV_LEFTCTRL,
            pressed: false
        }
    )));
    fx.state
        .handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Released, 45);
    fx.state
        .handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Released, 50);
    fx.state
        .handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Released, 55);

    // Default release chord isn't matched when overridden, so Super+Esc is captured now.
    fx.client.events.clear();
    session.enable();
    fx.pump();
    fx.state.pointer_location = Point::from((300.0, 2.0));
    let _ =
        fx.state
            .apply_relative_pointer_motion((0.0, -5.0).into(), (0.0, -5.0).into(), 60, 60_000);
    fx.pump();
    assert!(fx.state.is_input_capture_active());
    fx.state
        .handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 65);
    fx.state
        .handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, 70);
    fx.pump();
    assert!(fx.state.is_input_capture_active());

    // Session lock unconditionally aborts active capture and disables the session.
    fx.state.dispatch(Action::LockSession);
    fx.state.enforce_lock_entry_lockdown();
    fx.pump();
    assert!(!fx.state.is_input_capture_active());
    assert!(fx.client.events.contains(&IcEvent::Disabled));
    assert!(
        fx.client
            .events
            .iter()
            .any(|ev| matches!(ev, IcEvent::Deactivated { .. }))
    );

    // Pointer-only session forwards pointer without intercepting keyboard.
    fx.state.dispatch(Action::SessionUnlocked);
    let ptr_only = mgr.create_input_capture_session(
        "com.example.PtrOnly".to_owned(),
        InputCaptureCapability::Pointer as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    let zs_p = fx.latest_zone_set();
    ptr_only.clear_pending_barriers();
    ptr_only.add_barrier(9, 0, 0, 1919, 0);
    ptr_only.commit_barriers(zs_p, 2);
    ptr_only.enable();
    fx.pump();
    fx.state.pointer_location = Point::from((400.0, 2.0));
    let _ =
        fx.state
            .apply_relative_pointer_motion((0.0, -5.0).into(), (0.0, -5.0).into(), 80, 80_000);
    fx.pump();
    assert!(fx.state.is_input_capture_active());
    assert!(!fx.state.portal_bridge.input_capture.active_has_keyboard());
    session.destroy();
    ptr_only.destroy();
    fx.pump();
}

#[test]
fn input_capture_regression_overflow_subpixel_button_pause_and_disable_dedup() {
    let mut fx = IcFixture::new("ic-regress");
    let mgr = fx.manager();
    let session = mgr.create_input_capture_session(
        "com.example.Regress".to_owned(),
        InputCaptureCapability::Keyboard as u32 | InputCaptureCapability::Pointer as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    let zs = fx.latest_zone_set();

    // Overflow past MAX_PORTAL_INPUT_CAPTURE_BARRIERS is reported in barrier_failed.
    session.clear_pending_barriers();
    for id in 1..=65_u32 {
        session.add_barrier(id, 0, 0, 10, 0);
    }
    session.commit_barriers(zs, 77);
    fx.pump();
    assert!(fx.client.events.contains(&IcEvent::BarrierFailed {
        commit_id: 77,
        barrier_id: 65,
    }));

    // Half-open right barrier triggers on sub-pixel motion from clamped edge.
    session.clear_pending_barriers();
    session.add_barrier(2, 1920, 0, 1920, 1080);
    session.commit_barriers(zs, 78);
    session.enable();
    fx.pump();

    // Active pointer button drag blocks barrier crossing until released.
    fx.state
        .apply_pointer_button(0x111, ButtonState::Pressed, 10);
    fx.state.pointer_location = Point::from((1919.0, 300.0));
    let _ =
        fx.state
            .apply_relative_pointer_motion((0.5, 0.0).into(), (0.5, 0.0).into(), 11, 11_000);
    fx.pump();
    assert!(!fx.state.is_input_capture_active());
    fx.state
        .apply_pointer_button(0x111, ButtonState::Released, 12);

    // Sub-pixel push past clamped right edge crosses half-open right barrier.
    fx.state.pointer_location = Point::from((1919.0, 300.0));
    let _ =
        fx.state
            .apply_relative_pointer_motion((0.5, 0.0).into(), (0.5, 0.0).into(), 13, 13_000);
    fx.pump();
    assert!(fx.state.is_input_capture_active());

    // Uncaptured pointer button release must not emit a phantom captured release.
    fx.client.events.clear();
    fx.state
        .apply_pointer_button(0x111, ButtonState::Released, 14);
    fx.pump();
    assert!(
        !fx.client
            .events
            .iter()
            .any(|ev| matches!(ev, IcEvent::Button { button: 0x111, .. }))
    );

    // VT switch / session pause aborts active capture and releases held captured inputs.
    fx.state
        .handle_key_event(Keycode::new(EV_A + 8), KeyState::Pressed, 13);
    fx.state
        .apply_pointer_button(0x110, ButtonState::Pressed, 14);
    fx.pump();
    fx.client.events.clear();
    fx.state.reset_input_state_for_session_pause();
    fx.pump();
    assert!(!fx.state.is_input_capture_active());
    assert!(fx.client.events.iter().any(|ev| matches!(
        ev,
        IcEvent::Key {
            key: EV_A,
            pressed: false
        }
    )));
    assert!(fx.client.events.iter().any(|ev| matches!(
        ev,
        IcEvent::Button {
            button: 0x110,
            pressed: false
        }
    )));
    assert_eq!(
        fx.client
            .events
            .iter()
            .filter(|ev| matches!(ev, IcEvent::Disabled))
            .count(),
        1
    );

    // Redundant Disable on an already-disabled session does not emit duplicate Disabled.
    fx.client.events.clear();
    session.disable();
    fx.pump();
    assert!(
        !fx.client
            .events
            .iter()
            .any(|ev| matches!(ev, IcEvent::Disabled))
    );
    session.destroy();
    fx.pump();
}
