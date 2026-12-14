use super::*;

#[test]
fn input_serial_ring_bounds_capacity_and_spawn_mints_external_activation_token() {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut dh = display.handle();
    let mut state = KylverState::new(
        dh.clone(),
        "kylver-serial-ring".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (srv_a, _cli_a) = UnixStream::pair().expect("pair a");
    let client_a = dh
        .insert_client(srv_a, Arc::new(ClientState::default()))
        .expect("insert client a")
        .id();
    let (srv_b, _cli_b) = UnixStream::pair().expect("pair b");
    let client_b = dh
        .insert_client(srv_b, Arc::new(ClientState::default()))
        .expect("insert client b")
        .id();

    // Pointer release and clicks on empty background (no pointer focus surface) must NOT
    // record phantom activation serials.
    state.apply_pointer_button(0x110, ButtonState::Released, 1);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 2);
    assert!(
        state.recent_input_serials.is_empty(),
        "button release and empty-background clicks must not record activation serials"
    );

    // Pushing more than MAX_RECENT_INPUT_SERIALS evicts oldest entries and binds each serial
    // strictly to its owning ClientId.
    let now = Instant::now();
    let mut recorded = Vec::new();
    for _ in 0..(MAX_RECENT_INPUT_SERIALS + 8) {
        let s = SERIAL_COUNTER.next_serial();
        state.record_input_serial(s, client_a.clone(), now);
        recorded.push(s);
    }
    assert_eq!(state.recent_input_serials.len(), MAX_RECENT_INPUT_SERIALS);
    assert!(!state.is_recent_input_serial(recorded[0], &client_a, now));
    let newest = *recorded.last().expect("last");
    assert!(state.is_recent_input_serial(newest, &client_a, now));
    assert!(
        !state.is_recent_input_serial(newest, &client_b, now),
        "serial delivered to client A must never validate for client B"
    );

    // Expired serials older than MAX_ACTIVATION_TOKEN_AGE are rejected.
    let expired_serial = SERIAL_COUNTER.next_serial();
    let stale_ts = Instant::now()
        .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(1))
        .expect("stale instant");
    state.recent_input_serials.clear();
    state
        .recent_input_serials
        .push_back((expired_serial, client_a.clone(), stale_ts));
    assert!(!state.is_recent_input_serial(expired_serial, &client_a, Instant::now()));

    // Effect::SpawnProcess mints an external activation token (`client_id: None`).
    assert_eq!(state.xdg_activation_state.tokens().count(), 0);
    state.dispatch(Action::Spawn {
        program: "/bin/true".to_owned(),
        args: Vec::new(),
    });
    assert_eq!(state.xdg_activation_state.tokens().count(), 1);
    let (_, token_data) = state
        .xdg_activation_state
        .tokens()
        .next()
        .expect("spawned external token");
    assert!(
        token_data.client_id.is_none(),
        "SpawnProcess activation token must be compositor-external (client_id: None)"
    );

    // Failed Effect::SpawnProcess must immediately remove its minted external token.
    state.dispatch(Action::Spawn {
        program: "/nonexistent/kylver-definitely-missing-binary".to_owned(),
        args: Vec::new(),
    });
    assert_eq!(
        state.xdg_activation_state.tokens().count(),
        1,
        "failed spawn must clean up its minted external activation token"
    );
}

#[test]
fn xdg_activation_hardening_enforces_serial_focus_staleness_single_use_and_token_cap() {
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_compositor::{self, WlCompositor},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_surface::{self, WlSurface as ClientWlSurface},
        },
    };
    use wayland_protocols::xdg::{
        activation::v1::client::{
            xdg_activation_token_v1::{self, XdgActivationTokenV1},
            xdg_activation_v1::{self, XdgActivationV1},
        },
        shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        },
    };

    #[derive(Default)]
    struct ActClient {
        compositor: Option<WlCompositor>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        activation: Option<XdgActivationV1>,
        tokens: Vec<String>,
    }

    impl Dispatch<WlRegistry, ()> for ActClient {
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
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base =
                            Some(registry.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat =
                            Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                    }
                    "xdg_activation_v1" => {
                        state.activation = Some(registry.bind::<XdgActivationV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<WlCompositor, ()> for ActClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ClientWlSurface, ()> for ActClient {
        fn event(
            _: &mut Self,
            _: &ClientWlSurface,
            _: wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgWmBase, ()> for ActClient {
        fn event(
            _: &mut Self,
            wm_base: &XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, ()> for ActClient {
        fn event(
            _: &mut Self,
            xdg_surface: &XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for ActClient {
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
    impl Dispatch<WlSeat, ()> for ActClient {
        fn event(
            _: &mut Self,
            _: &WlSeat,
            _: wl_seat::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgActivationV1, ()> for ActClient {
        fn event(
            _: &mut Self,
            _: &XdgActivationV1,
            _: xdg_activation_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgActivationTokenV1, ()> for ActClient {
        fn event(
            state: &mut Self,
            _: &XdgActivationTokenV1,
            event: xdg_activation_token_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_activation_token_v1::Event::Done { token } = event {
                state.tokens.push(token);
            }
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut dh = display.handle();
    let mut state = KylverState::new(
        dh.clone(),
        "kylver-xdg-activation-hardened".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let connect_client = |dh: &mut DisplayHandle,
                          display: &mut Display<KylverState>,
                          state: &mut KylverState,
                          cs: ClientState| {
        let (srv, cli) = UnixStream::pair().expect("pair");
        let server_client = dh.insert_client(srv, Arc::new(cs)).expect("insert client");
        let conn = Connection::from_socket(cli).expect("client conn");
        let mut q = conn.new_event_queue::<ActClient>();
        let qh = q.handle();
        let mut c = ActClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        conn.flush().expect("flush");
        for _ in 0..4 {
            display.dispatch_clients(state).expect("dispatch");
            display.flush_clients().expect("flush server");
            if let Some(guard) = q.prepare_read() {
                let _ = guard.read();
            }
            q.dispatch_pending(&mut c).expect("dispatch client");
            let _ = conn.flush();
        }
        (server_client.id(), conn, q, c)
    };

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                clients: &mut [(
        &Connection,
        &mut wayland_client::EventQueue<ActClient>,
        &mut ActClient,
    )]| {
        for _ in 0..4 {
            for (conn, _, _) in clients.iter() {
                let _ = conn.flush();
            }
            display.dispatch_clients(state).expect("dispatch");
            display.flush_clients().expect("flush server");
            for (conn, q, c) in clients.iter_mut() {
                if let Some(guard) = q.prepare_read() {
                    let _ = guard.read();
                }
                q.dispatch_pending(*c).expect("dispatch client");
                let _ = conn.flush();
            }
        }
    };

    // Connect Client A (regular, window 1 on ws 1), Client B (regular, window 2 on ws 2),
    // and Trusted Shell client.
    let (cid_a, conn_a, mut q_a, mut c_a) =
        connect_client(&mut dh, &mut display, &mut state, ClientState::default());
    let (_cid_b, conn_b, mut q_b, mut c_b) =
        connect_client(&mut dh, &mut display, &mut state, ClientState::default());
    let (_cid_sh, conn_sh, mut q_sh, mut c_sh) = connect_client(
        &mut dh,
        &mut display,
        &mut state,
        ClientState::trusted_shell(),
    );

    // Create window 1 on workspace 1 (Client A).
    let qh_a = q_a.handle();
    let surf_a = c_a
        .compositor
        .as_ref()
        .expect("comp A")
        .create_surface(&qh_a, ());
    let xdg_a = c_a
        .wm_base
        .as_ref()
        .expect("wm A")
        .get_xdg_surface(&surf_a, &qh_a, ());
    let _top_a = xdg_a.get_toplevel(&qh_a, ());
    surf_a.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a)],
    );
    let w1 = state.core.focused_window().expect("w1 mapped & focused");
    assert_eq!(state.core.active_workspace(), 1);

    // Switch to workspace 2 and create window 2 (Client B).
    state.dispatch(Action::SwitchWorkspace(2));
    let qh_b = q_b.handle();
    let surf_b = c_b
        .compositor
        .as_ref()
        .expect("comp B")
        .create_surface(&qh_b, ());
    let xdg_b = c_b
        .wm_base
        .as_ref()
        .expect("wm B")
        .get_xdg_surface(&surf_b, &qh_b, ());
    let _top_b = xdg_b.get_toplevel(&qh_b, ());
    surf_b.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    let w2 = state.core.focused_window().expect("w2 mapped & focused");
    assert_ne!(w1, w2);
    assert_eq!(state.core.window(w2).expect("w2").workspace, 2);

    // Return to workspace 1 so w1 (Client A) is focused and w2 (Client B) is on hidden ws 2.
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));

    let qh_sh = q_sh.handle();

    // 1. REJECT (missing serial): Client B requests token without serial -> marks w2 urgent,
    //    does NOT switch workspace or steal focus.
    let tok_missing = c_b
        .activation
        .as_ref()
        .expect("act B")
        .get_activation_token(&qh_b, ());
    tok_missing.set_surface(&surf_b);
    tok_missing.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    let tok_str = c_b.tokens.pop().expect("token done");
    let verdict = state
        .xdg_activation_state
        .data_for_token(&XdgActivationToken::from(tok_str.clone()))
        .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
        .copied();
    assert_eq!(verdict, Some(ActivationTokenVerdict { trusted: false }));
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(tok_str.clone(), &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));
    assert!(state.core.window(w2).expect("w2").urgent);
    // Token must have been consumed (single-use).
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(tok_str))
            .is_none()
    );

    // Clear urgency for next case.
    state.dispatch(Action::SetUrgent {
        id: w2,
        urgent: false,
    });

    // 2. REJECT (bogus serial from focused Client A): marks w2 urgent, no focus steal.
    let tok_bogus = c_a
        .activation
        .as_ref()
        .expect("act A")
        .get_activation_token(&qh_a, ());
    tok_bogus.set_serial(999_999, c_a.seat.as_ref().expect("seat A"));
    tok_bogus.set_surface(&surf_a);
    tok_bogus.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a)],
    );
    let bogus_str = c_a.tokens.pop().expect("bogus token");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(bogus_str, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));
    assert!(state.core.window(w2).expect("w2").urgent);
    state.dispatch(Action::SetUrgent {
        id: w2,
        urgent: false,
    });

    // 3. REJECT (unfocused Client B presenting a valid recent seat input serial owned by A):
    //    must be rejected -> urgent, no focus steal.
    let fresh_serial = SERIAL_COUNTER.next_serial();
    state.record_input_serial(fresh_serial, cid_a.clone(), Instant::now());
    let tok_unfocused = c_b
        .activation
        .as_ref()
        .expect("act B")
        .get_activation_token(&qh_b, ());
    tok_unfocused.set_serial(u32::from(fresh_serial), c_b.seat.as_ref().expect("seat B"));
    tok_unfocused.set_surface(&surf_b);
    tok_unfocused.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    let unfoc_str = c_b.tokens.pop().expect("unfocused token");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(unfoc_str, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));
    assert!(state.core.window(w2).expect("w2").urgent);
    state.dispatch(Action::SetUrgent {
        id: w2,
        urgent: false,
    });

    // 3b. REJECT (cross-client serial theft via pointer hover): even if pointer focus hovers
    //     over Client B's surface while Client A owns `fresh_serial`, submitting Client A's
    //     serial from Client B MUST still be rejected and marked urgent (never steal focus).
    let w2_server_surf = state
        .windows
        .get(&w2)
        .and_then(|w| match w {
            ManagedWindow::Wayland(t) => Some(t.wl_surface().clone()),
            ManagedWindow::X11(_) => None,
        })
        .expect("w2 server surface");
    let pointer_handle = state.pointer.clone();
    let hover_serial = SERIAL_COUNTER.next_serial();
    pointer_handle.motion(
        &mut state,
        Some((FocusTarget::Wayland(w2_server_surf), (0.0, 0.0).into())),
        &MotionEvent {
            location: (10.0, 10.0).into(),
            serial: hover_serial,
            time: 10,
        },
    );
    pointer_handle.frame(&mut state);
    let tok_stolen = c_b
        .activation
        .as_ref()
        .expect("act B")
        .get_activation_token(&qh_b, ());
    tok_stolen.set_serial(u32::from(fresh_serial), c_b.seat.as_ref().expect("seat B"));
    tok_stolen.set_surface(&surf_b);
    tok_stolen.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    let stolen_str = c_b.tokens.pop().expect("stolen-serial token");
    let stolen_verdict = state
        .xdg_activation_state
        .data_for_token(&XdgActivationToken::from(stolen_str.clone()))
        .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
        .copied();
    assert_eq!(
        stolen_verdict,
        Some(ActivationTokenVerdict { trusted: false }),
        "hovered Client B submitting Client A's serial must receive trusted=false"
    );
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(stolen_str, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));
    assert!(state.core.window(w2).expect("w2").urgent);
    state.dispatch(Action::SetUrgent {
        id: w2,
        urgent: false,
    });
    // Clear pointer hover before proceeding.
    pointer_handle.motion(
        &mut state,
        None,
        &MotionEvent {
            location: (0.0, 0.0).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: 11,
        },
    );
    pointer_handle.frame(&mut state);

    // 4. ACCEPT (focused Client A presenting a valid recent seat input serial):
    //    switches to ws 2 and focuses w2!
    let tok_valid = c_a
        .activation
        .as_ref()
        .expect("act A")
        .get_activation_token(&qh_a, ());
    tok_valid.set_serial(u32::from(fresh_serial), c_a.seat.as_ref().expect("seat A"));
    tok_valid.set_surface(&surf_a);
    tok_valid.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a)],
    );
    let valid_str = c_a.tokens.pop().expect("valid token");
    let valid_verdict = state
        .xdg_activation_state
        .data_for_token(&XdgActivationToken::from(valid_str.clone()))
        .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
        .copied();
    assert_eq!(
        valid_verdict,
        Some(ActivationTokenVerdict { trusted: true })
    );
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(valid_str.clone(), &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2));

    // 5. SINGLE-USE REPLAY: switch back to ws 1 and replay `valid_str` -> ignored!
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(valid_str, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));
    assert!(!state.core.window(w2).expect("w2").urgent);

    // 6. ACCEPT (trusted shell without serial): switches to ws 2 and focuses w2!
    let tok_shell = c_sh
        .activation
        .as_ref()
        .expect("act shell")
        .get_activation_token(&qh_sh, ());
    tok_shell.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_sh, &mut q_sh, &mut c_sh)],
    );
    let shell_str = c_sh.tokens.pop().expect("shell token");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(shell_str, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2));

    // 7. ACCEPT (compositor external token via `mint_external_activation_token`):
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    let ext_token = state.mint_external_activation_token(Some("org.example.App".to_owned()));
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(ext_token, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2));

    // 8. REJECT (stale token older than MAX_ACTIVATION_TOKEN_AGE): marks w2 urgent!
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    let stale_data = XdgActivationTokenData {
        timestamp: Instant::now()
            .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(2))
            .expect("stale timestamp"),
        ..XdgActivationTokenData::default()
    };
    let stale_tok = state
        .xdg_activation_state
        .create_external_token(stale_data)
        .0
        .as_str()
        .to_owned();
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(stale_tok, &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));
    assert!(state.core.window(w2).expect("w2").urgent);
    state.dispatch(Action::SetUrgent {
        id: w2,
        urgent: false,
    });

    // 9. SESSION LOCK RESPECT: external token while locked must NOT switch workspace or focus.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    let lock_ext_tok = state.mint_external_activation_token(None);
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(lock_ext_tok.clone(), &surf_b);
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), None);
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(lock_ext_tok))
            .is_none(),
        "token used while locked must still be consumed"
    );
    state.dispatch(Action::SessionUnlocked);
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));

    // 10. QUOTAS & ANTI-STARVATION:
    //     (a) Single client spamming untrusted tokens is bounded to MAX_ACTIVATION_TOKENS_PER_CLIENT.
    //     (b) Multi-client 128-token untrusted flood is bounded to MAX_UNTRUSTED_ACTIVATION_TOKENS
    //         and NEVER evicts a SpawnProcess external token or starves focused Client A.
    //     (c) Even when the full MAX_ACTIVATION_TOKENS (128) pool is saturated, focused Client A,
    //         trusted shell, and mint_external_activation_token all evict oldest untrusted
    //         tokens first while preserving the SpawnProcess external token.
    state.xdg_activation_state.retain_tokens(|_, _| false);
    let protected_ext = state.mint_external_activation_token(Some("org.kylver.App".to_owned()));

    // (a) Single spamming client (Client B) capped at MAX_ACTIVATION_TOKENS_PER_CLIENT (16).
    for _ in 0..(MAX_ACTIVATION_TOKENS_PER_CLIENT + 12) {
        let tok = c_b
            .activation
            .as_ref()
            .expect("act B")
            .get_activation_token(&qh_b, ());
        tok.commit();
    }
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(
        state.xdg_activation_state.tokens().count(),
        1 + MAX_ACTIVATION_TOKENS_PER_CLIENT,
        "single regular client must be capped at MAX_ACTIVATION_TOKENS_PER_CLIENT plus external token"
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
            .is_some(),
        "single-client spam must never evict SpawnProcess external token"
    );

    // (b) 8 additional untrusted spamming clients x 16 = 128 more untrusted tokens ->
    //     total untrusted tokens capped at MAX_UNTRUSTED_ACTIVATION_TOKENS (64).
    let mut flood_clients = Vec::new();
    for _ in 0..8 {
        let (_, conn_f, mut q_f, mut c_f) =
            connect_client(&mut dh, &mut display, &mut state, ClientState::default());
        let qh_f = q_f.handle();
        for _ in 0..MAX_ACTIVATION_TOKENS_PER_CLIENT {
            let tok = c_f
                .activation
                .as_ref()
                .expect("act flood")
                .get_activation_token(&qh_f, ());
            tok.commit();
        }
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_f, &mut q_f, &mut c_f)],
        );
        flood_clients.push((conn_f, q_f, c_f));
    }
    let untrusted_after_flood = state
        .xdg_activation_state
        .tokens()
        .filter(|(_, d)| KylverState::token_is_untrusted_client(d))
        .count();
    assert_eq!(
        untrusted_after_flood, MAX_UNTRUSTED_ACTIVATION_TOKENS,
        "coordinated untrusted flood must be capped at MAX_UNTRUSTED_ACTIVATION_TOKENS"
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
            .is_some(),
        "coordinated 128-token untrusted flood must never evict SpawnProcess external token"
    );

    // (c) Saturate the remaining slots with trusted shell tokens so the pool hits 128,
    //     then verify focused Client A with a valid serial AND trusted shell AND
    //     mint_external_activation_token all succeed by evicting untrusted tokens first.
    while state.xdg_activation_state.tokens().count() < MAX_ACTIVATION_TOKENS {
        let tok = c_sh
            .activation
            .as_ref()
            .expect("act shell")
            .get_activation_token(&qh_sh, ());
        tok.commit();
        pump(
            &mut display,
            &mut state,
            &mut [(&conn_sh, &mut q_sh, &mut c_sh)],
        );
    }
    assert_eq!(
        state.xdg_activation_state.tokens().count(),
        MAX_ACTIVATION_TOKENS
    );

    let flood_serial_a = SERIAL_COUNTER.next_serial();
    state.record_input_serial(flood_serial_a, cid_a.clone(), Instant::now());
    let tok_focused_at_cap = c_a
        .activation
        .as_ref()
        .expect("act A")
        .get_activation_token(&qh_a, ());
    tok_focused_at_cap.set_serial(
        u32::from(flood_serial_a),
        c_a.seat.as_ref().expect("seat A"),
    );
    tok_focused_at_cap.set_surface(&surf_a);
    tok_focused_at_cap.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a)],
    );
    let focused_cap_str = c_a.tokens.pop().expect("focused client A token at cap");
    assert_eq!(
        state.xdg_activation_state.tokens().count(),
        MAX_ACTIVATION_TOKENS
    );
    assert_eq!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(focused_cap_str))
            .and_then(|d| d.user_data.get::<ActivationTokenVerdict>())
            .copied(),
        Some(ActivationTokenVerdict { trusted: true }),
        "focused regular client must not be starved by untrusted flood at global cap"
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
            .is_some(),
        "focused client eviction must evict untrusted tokens before SpawnProcess external tokens"
    );

    let second_ext = state.mint_external_activation_token(Some("org.kylver.Second".to_owned()));
    assert_eq!(
        state.xdg_activation_state.tokens().count(),
        MAX_ACTIVATION_TOKENS
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(second_ext))
            .is_some()
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(protected_ext.clone()))
            .is_some(),
        "mint_external_activation_token must evict untrusted tokens before existing external tokens"
    );

    let tok_shell_at_cap = c_sh
        .activation
        .as_ref()
        .expect("act shell")
        .get_activation_token(&qh_sh, ());
    tok_shell_at_cap.commit();
    pump(
        &mut display,
        &mut state,
        &mut [(&conn_sh, &mut q_sh, &mut c_sh)],
    );
    let shell_cap_str = c_sh.tokens.pop().expect("shell token at cap");
    assert_eq!(
        state.xdg_activation_state.tokens().count(),
        MAX_ACTIVATION_TOKENS
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(shell_cap_str))
            .is_some(),
        "trusted shell token must evict oldest untrusted token when pool is saturated"
    );
    assert!(
        state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(protected_ext))
            .is_some()
    );
    drop(flood_clients);
}
