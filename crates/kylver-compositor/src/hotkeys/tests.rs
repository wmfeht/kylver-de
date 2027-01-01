// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::Size;
use kylver_protocol::{
    ipc::{AppHotkeySource, ControlRequest, ControlResponse, InputCommand},
    wayland::{
        client::{
            kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
            kylver_portal_hotkey_session_v1::{self, KylverPortalHotkeySessionV1},
            xx_hotkey_manager_v1::XxHotkeyManagerV1,
            xx_hotkey_v1::{self, DenyReason as XxDenyReason, Modifier, XxHotkeyV1},
        },
        unpack_u64,
    },
};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::wayland_server::Display,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};

use super::*;
use crate::state::{ClientState, KylverState};

const EV_A: u32 = 30;
const EV_M: u32 = 50;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTALT: u32 = 56;
const EV_LEFTSHIFT: u32 = 42;

#[test]
fn parses_and_validates_safe_trigger_policy() {
    let allowed = [
        "CTRL+ALT+m",
        "SHIFT+CTRL+o",
        "LOGO+x",
        "BTN_SIDE",
        "BTN_EXTRA",
        "BTN_FORWARD",
        "BTN_BACK",
        "BTN_TASK",
        "Shift_L",
        "Control_R",
        "F9",
        "F24",
        "KP_Enter",
        "XF86AudioMute",
        "Home",
    ];
    for raw in allowed {
        let trigger = parse_trigger_string(raw).unwrap_or_else(|e| panic!("parse {raw}: {e}"));
        assert!(
            check_safe_trigger(trigger).is_ok(),
            "expected `{raw}` ({trigger:?}) to be permitted"
        );
    }

    let denied = [
        "BTN_LEFT",
        "BTN_RIGHT",
        "BTN_MIDDLE",
        "a",
        "SHIFT+a",
        "space",
        "dead_acute",
    ];
    for raw in denied {
        let trigger = parse_trigger_string(raw).unwrap_or_else(|e| panic!("parse {raw}: {e}"));
        assert_eq!(
            check_safe_trigger(trigger).map_err(|(r, _)| r),
            Err(HotkeyDenyReason::NotPermitted),
            "expected `{raw}` ({trigger:?}) to be denied as not_permitted"
        );
    }
}

#[test]
fn engine_enforces_exclusivity_lone_modifier_taps_inhibition_and_lock() {
    let mut engine = GlobalHotkeyEngine::new();
    let unlocked = HotkeyScope {
        locked: false,
        keyboard_shortcuts_inhibited: false,
        overview_active: false,
    };
    let inhibited = HotkeyScope {
        locked: false,
        keyboard_shortcuts_inhibited: true,
        overview_active: false,
    };

    let kbd_trig = parse_trigger_string("CTRL+ALT+m").expect("ctrl+alt+m");
    let (id_a, canonical, _) = engine
        .register(
            RegisterHotkeyRequest {
                id: None,
                source: AppHotkeySource::XxHotkey,
                app_id: "org.app.A".to_owned(),
                shortcut_id: "mute".to_owned(),
                description: "Mute".to_owned(),
                trigger: kbd_trig,
            },
            10,
            |_| false,
        )
        .expect("register A");
    assert_eq!(canonical, "CTRL+ALT+m");

    let dup = engine.register(
        RegisterHotkeyRequest {
            id: None,
            source: AppHotkeySource::Portal,
            app_id: "org.app.B".to_owned(),
            shortcut_id: "mute".to_owned(),
            description: "Dup".to_owned(),
            trigger: kbd_trig,
        },
        11,
        |_| false,
    );
    assert_eq!(
        dup.expect_err("duplicate trigger should be rejected").0,
        HotkeyDenyReason::AlreadyBound,
        "app-to-app bindings must be exclusive"
    );

    let btn_trig = parse_trigger_string("BTN_SIDE").expect("btn_side");
    let (id_btn, _, _) = engine
        .register(
            RegisterHotkeyRequest {
                id: None,
                source: AppHotkeySource::XxHotkey,
                app_id: "org.app.A".to_owned(),
                shortcut_id: "ptt".to_owned(),
                description: "PTT".to_owned(),
                trigger: btn_trig,
            },
            12,
            |_| false,
        )
        .expect("register btn");

    let lone_trig = parse_trigger_string("Shift_L").expect("shift_l");
    let (id_lone, _, _) = engine
        .register(
            RegisterHotkeyRequest {
                id: None,
                source: AppHotkeySource::XxHotkey,
                app_id: "org.app.A".to_owned(),
                shortcut_id: "tap".to_owned(),
                description: "Tap".to_owned(),
                trigger: lone_trig,
            },
            13,
            |_| false,
        )
        .expect("register lone shift");

    let mods_ca = HotkeyModifiers {
        ctrl: true,
        alt: true,
        ..HotkeyModifiers::default()
    };
    let press = engine.on_key_press(
        EV_M + 8,
        false,
        &[b'm' as u32],
        mods_ca,
        unlocked.clone(),
        20,
    );
    assert!(press.consume);
    assert!(matches!(
        press.actions.as_slice(),
        [HotkeyAction::Triggered { id, .. }] if *id == id_a
    ));
    let repeat = engine.on_key_press(
        EV_M + 8,
        true,
        &[b'm' as u32],
        mods_ca,
        unlocked.clone(),
        25,
    );
    assert!(repeat.consume);
    assert!(repeat.actions.is_empty());
    let release = engine.on_key_release(EV_M + 8, unlocked.clone(), 30);
    assert!(release.consume);
    assert!(matches!(
        release.actions.as_slice(),
        [HotkeyAction::Released { id, .. }] if *id == id_a
    ));

    let inhibited_kbd =
        engine.on_key_press(EV_M + 8, false, &[b'm' as u32], mods_ca, inhibited, 40);
    assert!(!inhibited_kbd.consume);
    assert!(inhibited_kbd.actions.is_empty());
    let inhibited_btn = engine.on_button_press(BTN_SIDE, HotkeyModifiers::default(), false, 41);
    assert!(inhibited_btn.consume);
    assert!(matches!(
        inhibited_btn.actions.as_slice(),
        [HotkeyAction::Triggered { id, .. }] if *id == id_btn
    ));
    let lock_release = engine.cancel_active_presses(50);
    assert!(matches!(
        lock_release.as_slice(),
        [HotkeyAction::Released { id, .. }] if *id == id_btn
    ));

    let lone_down = engine.on_key_press(
        EV_LEFTSHIFT + 8,
        false,
        &[smithay::input::keyboard::xkb::keysyms::KEY_Shift_L],
        HotkeyModifiers {
            shift: true,
            ..HotkeyModifiers::default()
        },
        unlocked.clone(),
        60,
    );
    assert!(!lone_down.consume);
    assert!(lone_down.actions.is_empty());
    let lone_up = engine.on_key_release(EV_LEFTSHIFT + 8, unlocked.clone(), 70);
    assert!(!lone_up.consume);
    assert_eq!(lone_up.actions.len(), 2);
    assert!(matches!(
        &lone_up.actions[0],
        HotkeyAction::Triggered { id, .. } if *id == id_lone
    ));
    assert!(matches!(
        &lone_up.actions[1],
        HotkeyAction::Released { id, .. } if *id == id_lone
    ));

    let _ = engine.on_key_press(
        EV_LEFTSHIFT + 8,
        false,
        &[smithay::input::keyboard::xkb::keysyms::KEY_Shift_L],
        HotkeyModifiers {
            shift: true,
            ..HotkeyModifiers::default()
        },
        unlocked.clone(),
        80,
    );
    let _ = engine.on_key_press(
        EV_A + 8,
        false,
        &[b'a' as u32],
        HotkeyModifiers {
            shift: true,
            ..HotkeyModifiers::default()
        },
        unlocked.clone(),
        85,
    );
    let tainted_up = engine.on_key_release(EV_LEFTSHIFT + 8, unlocked, 90);
    assert!(tainted_up.actions.is_empty());
}

#[derive(Default)]
struct HotkeyTestClient {
    globals: Vec<String>,
    xx_mgr: Option<XxHotkeyManagerV1>,
    bridge_mgr: Option<KylverPortalBridgeManagerV1>,
    compositor: Option<WlCompositor>,
    seat: Option<WlSeat>,
    triggered: Vec<(u32, String)>,
    released: Vec<u32>,
    revoked: Vec<(WEnum<XxDenyReason>, String)>,
    portal_bound: Vec<(String, String)>,
    portal_activated: Vec<(String, u64, String)>,
    portal_deactivated: Vec<(String, u64)>,
    portal_revoked: Vec<(String, u32)>,
}

impl Dispatch<WlRegistry, ()> for HotkeyTestClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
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
            state.globals.push(interface.clone());
            match interface.as_str() {
                "xx_hotkey_manager_v1" if state.xx_mgr.is_none() => {
                    state.xx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_portal_bridge_manager_v1" if state.bridge_mgr.is_none() => {
                    state.bridge_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XxHotkeyV1, ()> for HotkeyTestClient {
    fn event(
        state: &mut Self,
        _: &XxHotkeyV1,
        event: xx_hotkey_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xx_hotkey_v1::Event::Triggered {
                time_msec,
                activation_token,
            } => state.triggered.push((time_msec, activation_token)),
            xx_hotkey_v1::Event::Released { time_msec } => state.released.push(time_msec),
            xx_hotkey_v1::Event::Revoked { reason, message } => {
                state.revoked.push((reason, message));
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalHotkeySessionV1, ()> for HotkeyTestClient {
    fn event(
        state: &mut Self,
        _: &KylverPortalHotkeySessionV1,
        event: kylver_portal_hotkey_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_hotkey_session_v1::Event::Bound {
                shortcut_id,
                trigger,
            } => state.portal_bound.push((shortcut_id, trigger)),
            kylver_portal_hotkey_session_v1::Event::Activated {
                shortcut_id,
                timestamp_lo,
                timestamp_hi,
                activation_token,
            } => state.portal_activated.push((
                shortcut_id,
                unpack_u64(timestamp_lo, timestamp_hi),
                activation_token,
            )),
            kylver_portal_hotkey_session_v1::Event::Deactivated {
                shortcut_id,
                timestamp_lo,
                timestamp_hi,
            } => state
                .portal_deactivated
                .push((shortcut_id, unpack_u64(timestamp_lo, timestamp_hi))),
            kylver_portal_hotkey_session_v1::Event::Revoked {
                shortcut_id,
                reason,
                ..
            } => {
                let raw = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                state.portal_revoked.push((shortcut_id, raw));
            }
            _ => {}
        }
    }
}

delegate_noop!(HotkeyTestClient: ignore XxHotkeyManagerV1);
delegate_noop!(HotkeyTestClient: ignore KylverPortalBridgeManagerV1);
delegate_noop!(HotkeyTestClient: ignore WlCompositor);
delegate_noop!(HotkeyTestClient: ignore WlSeat);

fn pump_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<HotkeyTestClient>,
    client: &mut HotkeyTestClient,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch pending");
        let _ = conn.flush();
    }
}

fn new_test_state(name: &str) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    (display, state)
}

#[test]
fn xx_hotkey_and_portal_bridge_v3_end_to_end_wayland_dispatch() {
    let (mut display, mut state) = new_test_state("kylver-hotkeys-e2e");
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_portal()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<HotkeyTestClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut data = HotkeyTestClient::default();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    let xx_mgr = data.xx_mgr.clone().expect("xx_hotkey_manager_v1");
    let bridge_mgr = data
        .bridge_mgr
        .clone()
        .expect("kylver_portal_bridge_manager_v1 v3");
    xx_mgr.set_app_id("com.discordapp.Discord".to_owned());
    let hk_key = xx_mgr.create_hotkey(&qh, ());
    hk_key.set_description("Toggle Mute".to_owned());
    hk_key.set_key_trigger(b'm' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);

    let hk_bad = xx_mgr.create_hotkey(&qh, ());
    hk_bad.set_button_trigger(BTN_LEFT, 0);

    let portal_sess = bridge_mgr.create_hotkey_session("com.obsproject.Studio".to_owned(), &qh, ());
    portal_sess.bind_shortcut(
        "ptt".to_owned(),
        "Push to Talk".to_owned(),
        "BTN_SIDE".to_owned(),
    );
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    assert_eq!(data.revoked.len(), 1);
    assert_eq!(data.revoked[0].0, WEnum::Value(XxDenyReason::NotPermitted));
    assert_eq!(
        data.portal_bound,
        vec![("ptt".to_owned(), "BTN_SIDE".to_owned())]
    );
    assert_eq!(state.hotkeys.summaries().len(), 2);

    state.handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Pressed, 100);
    state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 101);
    state.handle_key_event(Keycode::new(EV_M + 8), KeyState::Pressed, 102);
    state.handle_key_event(Keycode::new(EV_M + 8), KeyState::Released, 120);
    state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Released, 121);
    state.handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Released, 122);
    state.apply_pointer_button(BTN_SIDE, ButtonState::Pressed, 200);
    state.apply_pointer_button(BTN_SIDE, ButtonState::Released, 250);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    assert_eq!(data.triggered.len(), 1);
    assert_eq!(data.triggered[0].0, 102);
    assert!(!data.triggered[0].1.is_empty());
    assert_eq!(data.released, vec![120]);
    assert_eq!(data.portal_activated.len(), 1);
    assert_eq!(data.portal_activated[0].0, "ptt");
    assert_eq!(data.portal_activated[0].1, 200);
    assert!(!data.portal_activated[0].2.is_empty());
    assert_eq!(data.portal_deactivated, vec![("ptt".to_owned(), 250)]);

    let list_res = crate::ipc::handle_request(
        &mut state,
        ControlRequest::Input {
            command: InputCommand::AppShortcutsList,
        },
    );
    match list_res {
        crate::ipc::DispatchOutcome::Immediate(ControlResponse::Ok {
            data: Some(val), ..
        }) => {
            assert_eq!(val.as_array().map(Vec::len), Some(2));
        }
        _ => panic!("expected AppShortcutsList Ok payload"),
    }

    let first_id = state.hotkeys.summaries()[0].id;
    assert!(state.revoke_app_hotkey(first_id));
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert_eq!(state.hotkeys.summaries().len(), 1);

    hk_key.destroy();
    portal_sess.destroy();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert!(state.hotkeys.is_empty());
}

#[test]
fn xx_hotkey_global_hidden_from_sandboxed_clients() {
    let (mut display, mut state) = new_test_state("kylver-hotkeys-sandbox");
    let ctx = smithay::wayland::security_context::SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.Sandboxed".to_owned()),
        instance_id: Some("1".to_owned()),
        creator_client_id: display
            .handle()
            .insert_client(
                UnixStream::pair().expect("pair").0,
                Arc::new(ClientState::default()),
            )
            .expect("creator")
            .id(),
    };
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _sbx = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::sandboxed(ctx)))
        .expect("insert sandbox");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<HotkeyTestClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut data = HotkeyTestClient::default();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    assert!(!data.globals.iter().any(|g| g == "xx_hotkey_manager_v1"));
    assert!(
        !data
            .globals
            .iter()
            .any(|g| g == "kylver_portal_bridge_manager_v1")
    );
}

#[test]
fn xx_hotkey_unknown_modifier_bits_revokes_prior_binding_and_releases_held() {
    let (mut display, mut state) = new_test_state("kylver-hotkeys-unknown-mods");
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<HotkeyTestClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut data = HotkeyTestClient::default();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    let xx_mgr = data.xx_mgr.clone().expect("xx_hotkey_manager_v1");
    let hk = xx_mgr.create_hotkey(&qh, ());
    hk.set_key_trigger(b'm' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert_eq!(state.hotkeys.len(), 1);

    state.handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(EV_M + 8), KeyState::Pressed, 12);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert_eq!(data.triggered.len(), 1);

    hk.set_key_trigger(b'm' as u32, 0x10 | Modifier::Ctrl as u32);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert!(
        state.hotkeys.is_empty(),
        "unknown modifier bits must remove prior binding from engine"
    );
    assert_eq!(state.xx_hotkey.bound_count(), 0);
    assert_eq!(data.released.len(), 1);
    assert_eq!(data.revoked.len(), 1);
    assert_eq!(data.revoked[0].0, WEnum::Value(XxDenyReason::Unknown));
    hk.set_button_trigger(BTN_SIDE, 0);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert_eq!(state.hotkeys.len(), 1);

    hk.set_button_trigger(BTN_SIDE, 0x20);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert!(
        state.hotkeys.is_empty(),
        "unknown button modifier bits must remove prior binding from engine"
    );
    assert_eq!(data.revoked.len(), 2);
}

#[test]
fn pointer_button_hotkey_orphan_release_stays_suppressed_and_clears_on_normal_release() {
    let (mut display, mut state) = new_test_state("kylver-hotkeys-btn-suppress");
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<HotkeyTestClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut data = HotkeyTestClient::default();
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    let xx_mgr = data.xx_mgr.clone().expect("xx_hotkey_manager_v1");
    let hk = xx_mgr.create_hotkey(&qh, ());
    hk.set_button_trigger(BTN_SIDE, 0);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);

    state.apply_pointer_button(BTN_SIDE, ButtonState::Pressed, 10);
    state.apply_pointer_button(BTN_SIDE, ButtonState::Released, 20);
    assert!(
        !state.is_pointer_button_suppressed(BTN_SIDE),
        "normal release must clear suppressed_pointer_buttons"
    );

    state.apply_pointer_button(BTN_SIDE, ButtonState::Pressed, 30);
    assert!(state.is_pointer_button_suppressed(BTN_SIDE));
    hk.set_key_trigger(b'm' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
    pump_client(&mut display, &mut state, &conn, &mut queue, &mut data);
    assert_eq!(data.released.len(), 2);
    state.apply_pointer_button(BTN_SIDE, ButtonState::Released, 40);
    assert!(
        !state.is_pointer_button_suppressed(BTN_SIDE),
        "orphan release must consume and clear suppressed_pointer_buttons"
    );
}
