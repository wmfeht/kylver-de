// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn input_serial_ring_bounds_capacity_and_checks_client_and_age() {
    let (display, mut state) = test_state("kylver-serial-ring", Size::new(1280, 720));
    let mut dh = display.handle();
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
    assert_eq!(state.xdg_activation_state.tokens().count(), 0);
}

#[test]
fn spawn_mints_external_activation_token_and_cleans_up_after_failure() {
    let (_display, mut state) = test_state("kylver-spawn-token", Size::new(1280, 720));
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

struct Activator {
    client: DesktopClient,
    seat: WlSeat,
    activation: XdgActivationV1,
}

impl Activator {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        data: ClientState,
    ) -> Self {
        let client = DesktopClient::connect(display, state, data);
        let seat = client.bind(7);
        let activation = client.bind(1);
        Self {
            client,
            seat,
            activation,
        }
    }

    fn submit(&self, surface: Option<&ClientSurface>, serial: Option<u32>) {
        let token = self
            .activation
            .get_activation_token(&self.client.queue.handle(), ());
        if let Some(serial) = serial {
            token.set_serial(serial, &self.seat);
        }
        if let Some(surface) = surface {
            token.set_surface(surface);
        }
        token.commit();
    }

    fn receive(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) -> String {
        self.client.pump(display, state);
        self.client
            .events
            .tokens
            .pop()
            .expect("activation token done")
    }

    fn flood(&mut self, display: &mut Display<KylverState>, state: &mut KylverState, count: usize) {
        for _ in 0..count {
            self.submit(None, None);
        }
        self.client.pump(display, state);
        self.client.events.tokens.clear();
    }
}

struct App {
    owner: Activator,
    window: ClientWindow,
    id: WindowId,
}

impl App {
    fn map(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        let mut owner = Activator::connect(display, state, ClientState::default());
        let window = owner.client.shell(5, 3).window();
        let id = owner.client.map(display, state, &window);
        assert_eq!(state.core.focused_window(), Some(id));
        Self { owner, window, id }
    }

    fn token(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        serial: Option<u32>,
    ) -> String {
        self.owner.submit(Some(&self.window.surface), serial);
        self.owner.receive(display, state)
    }
}

struct Activation {
    display: Display<KylverState>,
    state: KylverState,
    source: App,
    target: App,
    shell: Activator,
}

impl Activation {
    fn new() -> Self {
        let (mut display, mut state) =
            test_state("kylver-xdg-activation-hardened", Size::new(1280, 720));
        let source = App::map(&mut display, &mut state);
        assert_eq!(state.core.active_workspace(), 1);
        state.dispatch(Action::SwitchWorkspace(2));
        let target = App::map(&mut display, &mut state);
        assert_ne!(source.id, target.id);
        assert_eq!(state.core.window(target.id).expect("target").workspace, 2);
        let shell = Activator::connect(&mut display, &mut state, ClientState::trusted_shell());
        let mut scene = Self {
            display,
            state,
            source,
            target,
            shell,
        };
        scene.focus_source();
        scene
    }

    fn focus_source(&mut self) {
        self.state.dispatch(Action::SwitchWorkspace(1));
        self.state
            .dispatch(Action::FocusWindow { id: self.source.id });
        self.assert_source_focused();
    }

    fn assert_source_focused(&self) {
        assert_eq!(self.state.core.active_workspace(), 1);
        assert_eq!(self.state.core.focused_window(), Some(self.source.id));
    }

    fn source_serial(&mut self) -> u32 {
        let serial = SERIAL_COUNTER.next_serial();
        self.state.record_input_serial(
            serial,
            self.source.owner.client.server.id(),
            Instant::now(),
        );
        serial.into()
    }

    fn present(&mut self, token: String) {
        self.target
            .owner
            .activation
            .activate(token, &self.target.window.surface);
        self.target
            .owner
            .client
            .pump(&mut self.display, &mut self.state);
    }

    fn expect_urgent(&mut self, token: String) {
        self.present(token);
        self.assert_source_focused();
        assert!(
            self.state
                .core
                .window(self.target.id)
                .expect("target")
                .urgent
        );
        self.state.dispatch(Action::SetUrgent {
            id: self.target.id,
            urgent: false,
        });
    }

    fn expect_focus_switch(&mut self, token: String) {
        self.present(token);
        assert_eq!(self.state.core.active_workspace(), 2);
        assert_eq!(self.state.core.focused_window(), Some(self.target.id));
    }

    fn hover_target(&mut self) {
        let surface = self.state.windows[&self.target.id]
            .wl_surface()
            .expect("target surface");
        let pointer = self.state.pointer.clone();
        pointer.motion(
            &mut self.state,
            Some((FocusTarget::Wayland(surface), (0.0, 0.0).into())),
            &MotionEvent {
                location: (10.0, 10.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 10,
            },
        );
        pointer.frame(&mut self.state);
    }

    fn clear_hover(&mut self) {
        let pointer = self.state.pointer.clone();
        pointer.motion(
            &mut self.state,
            None,
            &MotionEvent {
                location: (0.0, 0.0).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 11,
            },
        );
        pointer.frame(&mut self.state);
    }

    fn assert_trusted(&self, token: &str, trusted: bool) {
        let verdict = self
            .state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(token.to_owned()))
            .and_then(|data| data.user_data.get::<ActivationTokenVerdict>())
            .copied();
        assert_eq!(verdict, Some(ActivationTokenVerdict { trusted }));
    }

    fn contains(&self, token: &str) -> bool {
        self.state
            .xdg_activation_state
            .data_for_token(&XdgActivationToken::from(token.to_owned()))
            .is_some()
    }

    fn token_count(&self) -> usize {
        self.state.xdg_activation_state.tokens().count()
    }

    fn untrusted_count(&self) -> usize {
        self.state
            .xdg_activation_state
            .tokens()
            .filter(|(_, data)| KylverState::token_is_untrusted_client(data))
            .count()
    }

    fn shell_token(&mut self) -> String {
        self.shell.submit(None, None);
        self.shell.receive(&mut self.display, &mut self.state)
    }
}

#[test]
fn missing_or_bogus_activation_serial_only_marks_target_urgent() {
    let mut scene = Activation::new();
    let missing = scene
        .target
        .token(&mut scene.display, &mut scene.state, None);
    scene.assert_trusted(&missing, false);
    scene.expect_urgent(missing.clone());
    assert!(!scene.contains(&missing), "rejected token must be consumed");

    let bogus = scene
        .source
        .token(&mut scene.display, &mut scene.state, Some(999_999));
    scene.expect_urgent(bogus);
}

#[test]
fn only_the_focused_serial_owner_can_activate_and_only_once() {
    let mut scene = Activation::new();
    let serial = scene.source_serial();
    let unfocused = scene
        .target
        .token(&mut scene.display, &mut scene.state, Some(serial));
    scene.expect_urgent(unfocused);

    // Pointer focus alone cannot authorize a serial delivered to another client.
    scene.hover_target();
    let stolen = scene
        .target
        .token(&mut scene.display, &mut scene.state, Some(serial));
    scene.assert_trusted(&stolen, false);
    scene.expect_urgent(stolen);
    scene.clear_hover();

    let valid = scene
        .source
        .token(&mut scene.display, &mut scene.state, Some(serial));
    scene.assert_trusted(&valid, true);
    scene.expect_focus_switch(valid.clone());
    scene.focus_source();
    scene.present(valid);
    scene.assert_source_focused();
    assert!(
        !scene
            .state
            .core
            .window(scene.target.id)
            .expect("target")
            .urgent
    );
}

#[test]
fn shell_and_fresh_external_tokens_switch_focus_without_a_serial() {
    let mut scene = Activation::new();
    let shell = scene.shell_token();
    scene.expect_focus_switch(shell);
    scene.focus_source();
    let external = scene
        .state
        .mint_external_activation_token(Some("org.example.App".to_owned()));
    scene.expect_focus_switch(external);
    scene.focus_source();
    let stale_data = XdgActivationTokenData {
        timestamp: Instant::now()
            .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(2))
            .expect("stale timestamp"),
        ..XdgActivationTokenData::default()
    };
    let stale_tok = scene
        .state
        .xdg_activation_state
        .create_external_token(stale_data)
        .0
        .as_str()
        .to_owned();
    scene.expect_urgent(stale_tok);
}

#[test]
fn session_lock_consumes_external_token_without_switching_focus() {
    let mut scene = Activation::new();
    scene.state.dispatch(Action::LockSession);
    assert!(scene.state.core.is_locked());
    let token = scene.state.mint_external_activation_token(None);
    scene.present(token.clone());
    assert_eq!(scene.state.core.active_workspace(), 1);
    assert_eq!(scene.state.core.focused_window(), None);
    assert!(
        !scene.contains(&token),
        "token used while locked must still be consumed"
    );
    scene.state.dispatch(Action::SessionUnlocked);
    scene.assert_source_focused();
}

fn flood_untrusted_clients(scene: &mut Activation, protected: &str) -> Vec<Activator> {
    scene.target.owner.flood(
        &mut scene.display,
        &mut scene.state,
        MAX_ACTIVATION_TOKENS_PER_CLIENT + 12,
    );
    assert_eq!(scene.token_count(), 1 + MAX_ACTIVATION_TOKENS_PER_CLIENT);
    assert!(scene.contains(protected));
    let mut clients = Vec::new();
    for _ in 0..8 {
        let mut client =
            Activator::connect(&mut scene.display, &mut scene.state, ClientState::default());
        client.flood(
            &mut scene.display,
            &mut scene.state,
            MAX_ACTIVATION_TOKENS_PER_CLIENT,
        );
        clients.push(client);
    }
    assert_eq!(scene.untrusted_count(), MAX_UNTRUSTED_ACTIVATION_TOKENS);
    assert!(scene.contains(protected));
    clients
}

#[test]
fn activation_caps_evict_untrusted_tokens_before_external_tokens() {
    let mut scene = Activation::new();
    scene.state.xdg_activation_state.retain_tokens(|_, _| false);
    let protected = scene
        .state
        .mint_external_activation_token(Some("org.kylver.App".to_owned()));
    let _flood_clients = flood_untrusted_clients(&mut scene, &protected);

    // Bound the fill so a regression in trusted admission fails rather than hanging.
    for _ in scene.token_count()..MAX_ACTIVATION_TOKENS {
        scene.shell_token();
    }
    assert_eq!(scene.token_count(), MAX_ACTIVATION_TOKENS);

    let serial = scene.source_serial();
    let focused = scene
        .source
        .token(&mut scene.display, &mut scene.state, Some(serial));
    scene.assert_trusted(&focused, true);
    assert_eq!(scene.token_count(), MAX_ACTIVATION_TOKENS);
    assert!(scene.contains(&protected));

    let external = scene
        .state
        .mint_external_activation_token(Some("org.kylver.Second".to_owned()));
    assert_eq!(scene.token_count(), MAX_ACTIVATION_TOKENS);
    assert!(scene.contains(&external));
    assert!(scene.contains(&protected));

    let shell = scene.shell_token();
    assert_eq!(scene.token_count(), MAX_ACTIVATION_TOKENS);
    assert!(scene.contains(&shell));
    assert!(scene.contains(&protected));
}
