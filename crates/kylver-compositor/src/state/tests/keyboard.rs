use super::*;

#[test]
fn reset_input_state_for_session_pause_clears_modifiers_touches_and_gestures() {
    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::backend::input::{KeyState, Keycode, TouchSlot};
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
        wl_touch::{self, WlTouch},
    };
    use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
    use wayland_protocols::wp::pointer_gestures::zv1::client::{
        zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
        zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    #[derive(Default)]
    struct PauseClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        pointer: Option<WlPointer>,
        touch: Option<WlTouch>,
        gestures: Option<ZwpPointerGesturesV1>,
        pinch: Option<ZwpPointerGesturePinchV1>,
        touch_cancels: usize,
        pinch_ends: Vec<i32>,
    }
    impl Dispatch<WlRegistry, ()> for PauseClient {
        fn event(
            state: &mut Self,
            reg: &WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()))
                    }
                    "wl_shm" => {
                        state.shm = Some(reg.bind::<WlShm, _, _>(name, version.min(1), qh, ()))
                    }
                    "xdg_wm_base" => {
                        state.wm_base =
                            Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()))
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind::<WlSeat, _, _>(name, version.min(9), qh, ()))
                    }
                    "zwp_pointer_gestures_v1" => {
                        state.gestures = Some(reg.bind::<ZwpPointerGesturesV1, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ))
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wayland_client::protocol::wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSurface, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &WlSurface,
            _: wayland_client::protocol::wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlShm, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &WlShm,
            _: wayland_client::protocol::wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlShmPool, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &WlShmPool,
            _: wayland_client::protocol::wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlBuffer, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &WlBuffer,
            _: wayland_client::protocol::wl_buffer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgWmBase, ()> for PauseClient {
        fn event(
            _: &mut Self,
            wm: &XdgWmBase,
            ev: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, ()> for PauseClient {
        fn event(
            _: &mut Self,
            xdg: &XdgSurface,
            ev: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                xdg.ack_configure(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &XdgToplevel,
            _: xdg_toplevel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSeat, ()> for PauseClient {
        fn event(
            state: &mut Self,
            seat: &WlSeat,
            ev: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } = ev
            {
                if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
                if caps.contains(wl_seat::Capability::Touch) && state.touch.is_none() {
                    state.touch = Some(seat.get_touch(qh, ()));
                }
            }
        }
    }
    impl Dispatch<WlPointer, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &WlPointer,
            _: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlTouch, ()> for PauseClient {
        fn event(
            state: &mut Self,
            _: &WlTouch,
            ev: wl_touch::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(ev, wl_touch::Event::Cancel) {
                state.touch_cancels += 1;
            }
        }
    }
    impl Dispatch<ZwpPointerGesturesV1, ()> for PauseClient {
        fn event(
            _: &mut Self,
            _: &ZwpPointerGesturesV1,
            _: wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpPointerGesturePinchV1, ()> for PauseClient {
        fn event(
            state: &mut Self,
            _: &ZwpPointerGesturePinchV1,
            ev: zwp_pointer_gesture_pinch_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } = ev {
                state.pinch_ends.push(cancelled);
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-pause-reset-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    // Configure two keyboard layouts and activate group 1 ("de").
    state
        .update_input_override(|cfg| {
            cfg.keyboard.get_or_insert_with(Default::default).layout = Some("us,de".to_owned());
        })
        .expect("set layouts");
    let switched = state
        .set_keyboard_layout_index(1)
        .expect("switch to group 1");
    assert_eq!(switched.active_index, 1);

    let (srv, sock) = UnixStream::pair().expect("pair");
    let _sc = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert");
    let conn = Connection::from_socket(sock).expect("conn");
    let mut eq = conn.new_event_queue::<PauseClient>();
    let qh = eq.handle();
    let mut cli = PauseClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<PauseClient>,
                cli: &mut PauseClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(g) = eq.prepare_read() {
                let _ = g.read();
            }
            let _ = eq.dispatch_pending(cli);
        }
    };

    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);
    let ptr = cli.pointer.clone().expect("pointer");
    let gest = cli.gestures.clone().expect("gestures");
    cli.pinch = Some(gest.get_pinch_gesture(&ptr, &qh, ()));

    let memfd = memfd_create(c"pause-win", MemfdFlags::CLOEXEC).expect("memfd");
    let file = std::fs::File::from(memfd);
    file.set_len(640 * 480 * 4).expect("set_len");
    let pool = cli
        .shm
        .as_ref()
        .expect("shm")
        .create_pool(file.as_fd(), 640 * 480 * 4, &qh, ());
    let buf = pool.create_buffer(0, 640, 480, 640 * 4, ShmFormat::Argb8888, &qh, ());
    let surf = cli
        .compositor
        .as_ref()
        .expect("comp")
        .create_surface(&qh, ());
    let xdg = cli
        .wm_base
        .as_ref()
        .expect("wm")
        .get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    state.apply_pointer_motion((200.0, 200.0).into(), 10);
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    // Toggle CapsLock (evdev 58 -> XKB 66) so locked modifier is active.
    state.handle_key_event(Keycode::new(66), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(66), KeyState::Released, 25);
    assert!(state.keyboard.modifier_state().caps_lock);

    // Hold Ctrl (evdev 29 -> XKB 37) + Alt (evdev 56 -> XKB 64) + 'a' (evdev 30 -> XKB 38).
    state.handle_key_event(Keycode::new(37), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(64), KeyState::Pressed, 31);
    state.handle_key_event(Keycode::new(38), KeyState::Pressed, 32);
    assert!(state.keyboard.modifier_state().ctrl);
    assert!(state.keyboard.modifier_state().alt);

    // Start active touch contact and active client pinch gesture.
    state.handle_touch_down(TouchSlot::from(Some(0)), (200.0, 200.0).into(), 40);
    state.handle_touch_frame();
    assert!(!state.active_touch_points.is_empty());

    state.handle_pinch_begin(2, 50);
    assert_eq!(
        state.active_gesture_owner,
        Some(ActiveGestureOwner::ClientPinch)
    );
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    // Execute VT session-pause reset!
    state.reset_input_state_for_session_pause();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cli);

    // 1. Pressed keys and depressed/latched modifiers must be clean; CapsLock & layout 1 preserved.
    assert!(
        state.xkb_runtime.pressed_keycodes().is_empty(),
        "pressed keys must be cleared after session pause"
    );
    let mods = state.keyboard.modifier_state();
    assert!(!mods.ctrl && !mods.alt, "Ctrl/Alt must be cleared");
    assert!(mods.caps_lock, "CapsLock locked state must be preserved");
    assert_eq!(
        state.xkb_runtime.snapshot().active_index,
        1,
        "active XKB layout group must be preserved across session pause"
    );

    // 2. Active touch slots cancelled and client notified.
    assert!(state.active_touch_points.is_empty());
    assert!(cli.touch_cancels >= 1, "wl_touch::cancel must be delivered");

    // 3. Active pinch gesture cancelled and client notified with cancelled=1.
    assert_eq!(state.active_gesture_owner, None);
    assert_eq!(
        cli.pinch_ends,
        vec![1],
        "pinch gesture must end with cancelled=1 on session pause"
    );
}

#[test]
fn non_latin_layout_ru_us_triggers_keybinds_and_overview_toggle() {
    const EV_LEFTMETA: u32 = 125;
    const EV_LEFTSHIFT: u32 = 42;
    const EV_O: u32 = 24;
    const EV_F: u32 = 33;
    const EV_2: u32 = 3;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-non-latin-keybind-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    assert_eq!(state.core.focused_window(), Some(w1));

    let keyboard = state.keyboard.clone();
    keyboard
        .set_xkb_config(
            &mut state,
            XkbConfig {
                layout: "ru,us",
                ..XkbConfig::default()
            },
        )
        .expect("compile ru,us XKB keymap");

    // Mod+O must open overview even while Russian (group 0) is active.
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 12);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 13);
    assert!(
        state.core.is_overview_active(),
        "Mod+O must open overview when ru,us (Russian) layout is active"
    );

    // Mod+O must also close overview while Russian layout is active.
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 21);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 22);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 23);
    assert!(
        !state.core.is_overview_active(),
        "Mod+O must close overview when ru,us (Russian) layout is active"
    );

    // Mod+Shift+F must toggle fullscreen on Russian layout (falls back to Latin `f`).
    assert!(!state.core.window(w1).expect("w1 exists").fullscreen);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 31);
    state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Pressed, 32);
    state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Released, 33);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 34);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 35);
    assert!(
        state.core.window(w1).expect("w1 exists").fullscreen,
        "Mod+Shift+F must toggle fullscreen while Russian layout is active"
    );

    // Mod+Shift+2 must move the focused window to workspace 2 on Russian layout.
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 41);
    state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Pressed, 42);
    state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Released, 43);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 44);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 45);
    assert_eq!(
        state.core.window(w1).expect("w1 exists").workspace,
        2,
        "Mod+Shift+2 must move focused window to workspace 2 while Russian layout is active"
    );
}

#[test]
fn neo_layer4_modified_sym_triggers_mod_left_bind() {
    const EV_LEFTMETA: u32 = 125;
    const EV_RIGHTALT: u32 = 100;
    const EV_S: u32 = 31;
    const EV_LEFT: u32 = 105;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-neo-layer4-keybind-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let _ = state.set_layout("master").expect("switch to master layout");
    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    let start_ratio = state.core.master_ratio();
    let start_workspace = state.core.active_workspace();

    let keyboard = state.keyboard.clone();
    keyboard
        .set_xkb_config(
            &mut state,
            XkbConfig {
                layout: "de",
                variant: "neo",
                ..XkbConfig::default()
            },
        )
        .expect("compile de(neo) XKB keymap");

    // In de(neo), physical S is `i` on layer 1 and `Left` on layer 4 (Right Alt / Mod4).
    // Super + Right Alt + S must match `Mod+Left` (resize) via modified_sym(), NOT raw `Mod+I`
    // (workspace switch).
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 12);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 13);
    state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Released, 14);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 15);

    let ratio_after_neo = state.core.master_ratio();
    assert_eq!(
        state.core.active_workspace(),
        start_workspace,
        "Neo layer-4 S (modified `Left`) must not fire raw `Mod+I` workspace switch"
    );
    assert!(
        ratio_after_neo < start_ratio,
        "Neo layer-4 Super+RightAlt+S must trigger Mod+Left resize (start={start_ratio}, after={ratio_after_neo})"
    );

    // Control check: real Mod+Left produces the same resize step direction.
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(EV_LEFT + 8), KeyState::Pressed, 21);
    state.handle_key_event(Keycode::new(EV_LEFT + 8), KeyState::Released, 22);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 23);
    let ratio_after_arrow = state.core.master_ratio();
    assert!(
        ratio_after_arrow < ratio_after_neo,
        "real Mod+Left arrow should continue decreasing master_ratio"
    );

    // Also verify Neo layer-4 RightAlt+S (`Left`) navigates selection in overview.
    state.dispatch(Action::OpenOverview);
    let before_sel = state.core.overview().selected;
    state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 31);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 32);
    state.handle_key_event(Keycode::new(EV_RIGHTALT + 8), KeyState::Released, 33);
    assert_ne!(
        state.core.overview().selected,
        before_sel,
        "Neo layer-4 RightAlt+S (`Left`) must navigate overview selection"
    );
}

#[test]
fn shift_chords_and_fullscreen_alt_policy_preserved() {
    const EV_LEFTMETA: u32 = 125;
    const EV_LEFTALT: u32 = 56;
    const EV_LEFTSHIFT: u32 = 42;
    const EV_1: u32 = 2;
    const EV_2: u32 = 3;
    const EV_O: u32 = 24;
    const EV_F: u32 = 33;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shift-fullscreen-keybind-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);

    // Mod+Shift+2 (modified `at`, raw `2`) must match `Mod+Shift+2`.
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Pressed, 12);
    state.handle_key_event(Keycode::new(EV_2 + 8), KeyState::Released, 13);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 14);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 15);
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 2);

    // Switch to workspace 2 and move back via Mod+Shift+1 (modified `exclam`, raw `1`).
    state.dispatch(Action::SwitchWorkspace(2));
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 21);
    state.handle_key_event(Keycode::new(EV_1 + 8), KeyState::Pressed, 22);
    state.handle_key_event(Keycode::new(EV_1 + 8), KeyState::Released, 23);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 24);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 25);
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);

    // Make w1 fullscreen on workspace 1 via Mod+Shift+F.
    state.dispatch(Action::SwitchWorkspace(1));
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 31);
    state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Pressed, 32);
    state.handle_key_event(Keycode::new(EV_F + 8), KeyState::Released, 33);
    state.handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 34);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 35);
    assert!(state.core.has_active_fullscreen());

    // While fullscreen is active, Alt+O must NOT be stolen as Mod+O (`allow_alt_mod = false`).
    state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 41);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 42);
    state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Released, 43);
    assert!(
        !state.core.is_overview_active(),
        "Alt+O must not steal Alt while a fullscreen window is active"
    );

    // Super+O must still work while fullscreen is active.
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 50);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Pressed, 51);
    state.handle_key_event(Keycode::new(EV_O + 8), KeyState::Released, 52);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 53);
    assert!(
        state.core.is_overview_active(),
        "Super+O must still open overview while a fullscreen window is active"
    );
}

#[test]
fn suppressed_keys_track_all_intercept_paths_and_clear_on_session_pause() {
    const EV_LEFTCTRL: u32 = 29;
    const EV_LEFTALT: u32 = 56;
    const EV_LEFTMETA: u32 = 125;
    const EV_RIGHT: u32 = 106;
    const EV_F2: u32 = 60;
    const EV_ESC: u32 = 1;
    const EV_VOL_UP: u32 = 115;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-suppressed-keys-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });

    // 1. Bound key press inserts into `suppressed_keys`, forwarded modifier does NOT.
    let mod_code = Keycode::new(EV_LEFTMETA + 8);
    let right_code = Keycode::new(EV_RIGHT + 8);
    state.handle_key_event(mod_code, KeyState::Pressed, 10);
    assert!(
        !state.is_key_suppressed(mod_code),
        "forwarded modifier must not be marked suppressed"
    );
    state.handle_key_event(right_code, KeyState::Pressed, 11);
    assert!(
        state.is_key_suppressed(right_code),
        "intercepted Mod+Right must mark Right as suppressed"
    );

    // Releasing Mod while holding Right, followed by a repeat Press of Right, keeps Right suppressed.
    state.handle_key_event(mod_code, KeyState::Released, 12);
    state.handle_key_event(right_code, KeyState::Pressed, 13);
    assert!(
        state.is_key_suppressed(right_code),
        "repeat press of an already-suppressed key must remain suppressed"
    );
    state.handle_key_event(right_code, KeyState::Released, 14);
    assert!(
        !state.is_key_suppressed(right_code),
        "releasing Right must consume and clear its suppressed entry"
    );

    // 2. DnD Escape intercept marks Esc suppressed until released.
    let esc_code = Keycode::new(EV_ESC + 8);
    state.dnd_active = true;
    state.handle_key_event(esc_code, KeyState::Pressed, 20);
    assert!(
        state.is_key_suppressed(esc_code),
        "DnD Escape intercept must mark Esc suppressed"
    );
    state.handle_key_event(esc_code, KeyState::Released, 21);
    assert!(!state.is_key_suppressed(esc_code));

    // 3. Mod+Escape locks the session; releasing Escape AFTER entering lock state must
    //    still consume `suppressed_keys` (so no stray Escape release leaks to lock surface).
    state.handle_key_event(mod_code, KeyState::Pressed, 30);
    state.handle_key_event(esc_code, KeyState::Pressed, 31);
    assert!(state.core.is_locked(), "Mod+Escape must lock the session");
    assert!(
        state.is_key_suppressed(esc_code),
        "Mod+Escape must remain suppressed across lock transition"
    );
    state.handle_key_event(esc_code, KeyState::Released, 32);
    assert!(
        !state.is_key_suppressed(esc_code),
        "releasing Escape while locked must consume its pre-lock suppressed entry"
    );
    state.handle_key_event(mod_code, KeyState::Released, 33);

    // 4. Locked-session allowlisted media key marks key suppressed until released.
    let vol_up_code = Keycode::new(EV_VOL_UP + 8);
    state.handle_key_event(vol_up_code, KeyState::Pressed, 40);
    assert!(
        state.is_key_suppressed(vol_up_code),
        "locked-session media key must be marked suppressed"
    );
    state.handle_key_event(vol_up_code, KeyState::Released, 41);
    assert!(!state.is_key_suppressed(vol_up_code));

    // 5. VT switch (Ctrl+Alt+F2) marks F2 suppressed while Ctrl/Alt stay unsuppressed;
    //    session pause clears `suppressed_keys`.
    let ctrl_code = Keycode::new(EV_LEFTCTRL + 8);
    let alt_code = Keycode::new(EV_LEFTALT + 8);
    let f2_code = Keycode::new(EV_F2 + 8);
    state.handle_key_event(ctrl_code, KeyState::Pressed, 50);
    state.handle_key_event(alt_code, KeyState::Pressed, 51);
    state.handle_key_event(f2_code, KeyState::Pressed, 52);
    assert_eq!(state.take_pending_vt_switch(), Some(2));
    assert!(!state.is_key_suppressed(ctrl_code));
    assert!(!state.is_key_suppressed(alt_code));
    assert!(state.is_key_suppressed(f2_code));

    state.reset_input_state_for_session_pause();
    assert!(
        !state.is_key_suppressed(f2_code),
        "reset_input_state_for_session_pause must clear suppressed_keys"
    );
}

#[test]
fn seat_handler_led_state_changed_tracks_caps_num_scroll_lock_and_keymap_reload() {
    // XKB keycodes = Linux evdev code + 8.
    const KEY_CAPSLOCK: u32 = 58 + 8;
    const KEY_NUMLOCK: u32 = 69 + 8;
    const KEY_SCROLLLOCK: u32 = 70 + 8;

    let display: smithay::reexports::wayland_server::Display<KylverState> =
        smithay::reexports::wayland_server::Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-led-state-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");

    // Startup state has no active lock LEDs and no pending update yet.
    assert_eq!(state.take_pending_led_state(), None);
    assert!(!state.current_led_state().caps.unwrap_or(false));
    assert!(!state.current_led_state().num.unwrap_or(false));
    assert!(!state.current_led_state().scroll.unwrap_or(false));

    // 1. Toggle Caps Lock ON through handle_key_event -> SeatHandler::led_state_changed fires.
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 11);
    let pending_caps = state
        .take_pending_led_state()
        .expect("pressing Caps Lock must queue a pending LedState update");
    assert_eq!(pending_caps.caps, Some(true));
    assert!(!pending_caps.num.unwrap_or(false));
    assert!(!pending_caps.scroll.unwrap_or(false));
    assert_eq!(state.current_led_state(), pending_caps);
    assert_eq!(
        state.take_pending_led_state(),
        None,
        "pending LedState must drain to None once consumed"
    );

    // 2. Toggle Num Lock ON -> both Caps and Num active.
    state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Released, 21);
    let pending_num = state
        .take_pending_led_state()
        .expect("pressing Num Lock must queue a pending LedState update");
    assert_eq!(pending_num.caps, Some(true));
    assert_eq!(pending_num.num, Some(true));
    assert_eq!(state.current_led_state(), pending_num);

    // 3. Toggle Scroll Lock ON (if mapped in the system XKB keymap) and also verify direct
    //    SeatHandler::led_state_changed delivery for Scroll Lock.
    state.handle_key_event(Keycode::new(KEY_SCROLLLOCK), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(KEY_SCROLLLOCK), KeyState::Released, 31);
    if let Some(pending_scroll) = state.take_pending_led_state() {
        assert_eq!(pending_scroll.scroll, Some(true));
        assert_eq!(state.current_led_state(), pending_scroll);
    } else {
        let seat = state.seat.clone();
        let scroll_on = LedState {
            num: Some(true),
            caps: Some(true),
            scroll: Some(true),
        };
        SeatHandler::led_state_changed(&mut state, &seat, scroll_on);
        assert_eq!(state.current_led_state(), scroll_on);
        assert_eq!(state.take_pending_led_state(), Some(scroll_on));
        assert_eq!(state.take_pending_led_state(), None);
    }

    // 4. Toggle Caps Lock OFF -> Caps becomes false while Num remains true.
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 41);
    let pending_caps_off = state
        .take_pending_led_state()
        .expect("toggling Caps Lock off must queue a pending LedState update");
    assert_eq!(pending_caps_off.caps, Some(false));
    assert_eq!(pending_caps_off.num, Some(true));

    // 5. Keymap reload resets XKB state and queues updated LedState via Smithay's
    //    update_xkb_state -> SeatHandler::led_state_changed.
    let reloaded_cfg = KeyboardConfig {
        layout: "us,de".to_owned(),
        ..KeyboardConfig::default()
    };
    state
        .apply_keyboard_config_live(&reloaded_cfg)
        .expect("valid keymap reload must succeed");
    let pending_reload = state
        .take_pending_led_state()
        .expect("keymap reload resetting active Num Lock must queue a pending LedState update");
    assert!(!pending_reload.caps.unwrap_or(false));
    assert!(!pending_reload.num.unwrap_or(false));
    assert!(!pending_reload.scroll.unwrap_or(false));
    assert!(!state.keyboard_locks.caps_lock && !state.keyboard_locks.num_lock);

    // 6. Direct KeyboardHandle::set_modifier_state (which does not invoke SeatHandler) is
    //    reconciled by sync_led_state_from_keyboard.
    let _ = state.keyboard.set_modifier_state(ModifiersState {
        caps_lock: true,
        num_lock: true,
        ..ModifiersState::default()
    });
    assert_eq!(state.take_pending_led_state(), None);
    assert!(state.sync_led_state_from_keyboard());
    let pending_synced = state
        .take_pending_led_state()
        .expect("sync_led_state_from_keyboard must queue changed LED state");
    assert_eq!(pending_synced.caps, Some(true));
    assert_eq!(pending_synced.num, Some(true));
    assert!(!state.sync_led_state_from_keyboard());
}
