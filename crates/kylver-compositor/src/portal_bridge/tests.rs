// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_core::{Action, Size};
use kylver_protocol::wayland::{
    client::{
        kylver_portal_bridge_manager_v1::{InhibitFlag, KylverPortalBridgeManagerV1},
        kylver_portal_inhibit_v1::KylverPortalInhibitV1,
        kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
    },
    server::kylver_portal_session_monitor_v1::SessionState as ServerSessionState,
};
use smithay::reexports::wayland_server::{Client, Display};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};

use crate::state::{ClientState, KylverState};

#[derive(Default)]
struct BridgeTestClient {
    manager: Option<KylverPortalBridgeManagerV1>,
    compositor: Option<WlCompositor>,
    seat: Option<WlSeat>,
    idle_inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
    session_states: Vec<SessionState>,
    screensaver_states: Vec<bool>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for BridgeTestClient {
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
                    state.manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" if state.idle_inhibit_mgr.is_none() => {
                    state.idle_inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for BridgeTestClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalSessionMonitorV1,
        event: kylver_portal_session_monitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_session_monitor_v1::Event::StateChanged {
                state: WEnum::Value(next),
            } => state.session_states.push(next),
            kylver_portal_session_monitor_v1::Event::ScreensaverActiveChanged { active } => {
                state.screensaver_states.push(active != 0);
            }
            _ => {}
        }
    }
}

delegate_noop!(BridgeTestClient: ignore KylverPortalBridgeManagerV1);
delegate_noop!(BridgeTestClient: ignore KylverPortalInhibitV1);
delegate_noop!(BridgeTestClient: ignore WlCompositor);
delegate_noop!(BridgeTestClient: ignore WlSurface);
delegate_noop!(BridgeTestClient: ignore WlSeat);
delegate_noop!(BridgeTestClient: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(BridgeTestClient: ignore ZwpIdleInhibitorV1);

struct BridgeFixture {
    display: Display<KylverState>,
    state: KylverState,
    _server_client: Client,
    conn: Connection,
    queue: EventQueue<BridgeTestClient>,
    qh: QueueHandle<BridgeTestClient>,
    client: BridgeTestClient,
    _registry: wl_registry::WlRegistry,
}

impl BridgeFixture {
    fn new(name: &str) -> Self {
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
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("connect");
        let queue = conn.new_event_queue::<BridgeTestClient>();
        let qh = queue.handle();
        let client = BridgeTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        let mut fixture = Self {
            display,
            state,
            _server_client,
            conn,
            queue,
            qh,
            client,
            _registry,
        };
        fixture.pump();
        fixture
    }

    fn pump(&mut self) {
        let Self {
            display,
            state,
            conn,
            queue,
            client,
            ..
        } = self;
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    fn manager(&self) -> KylverPortalBridgeManagerV1 {
        self.client
            .manager
            .clone()
            .expect("kylver_portal_bridge_manager_v1 global")
    }
}

#[test]
fn portal_inhibit_honors_flags_snapshots_and_coexists_with_surface_inhibitor() {
    let mut fx = BridgeFixture::new("portal-bridge-flags");
    let mgr = fx.manager();

    let logout_only = mgr.create_inhibit_handle(
        "org.example.Logout".to_owned(),
        "unsaved work".to_owned(),
        InhibitFlag::Logout as u32 | InhibitFlag::UserSwitch as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert!(!fx.state.idle_tracker.is_inhibited());
    assert!(fx.state.idle_tracker.has_portal_logout_inhibitor());
    assert!(fx.state.idle_tracker.has_portal_user_switch_inhibitor());
    assert!(!fx.state.idle_tracker.has_portal_suspend_inhibitor());
    assert!(!fx.state.idle_tracker.has_portal_idle_inhibitor());
    assert!(fx.state.compositor_snapshot().wayland_inhibitors.is_empty());

    let idle_handle = mgr.create_inhibit_handle(
        "org.mozilla.firefox".to_owned(),
        "video playback".to_owned(),
        InhibitFlag::Idle as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert!(fx.state.idle_tracker.is_inhibited());
    assert!(fx.state.idle_tracker.has_portal_idle_inhibitor());
    assert_eq!(
        fx.state.compositor_snapshot().wayland_inhibitors,
        vec!["org.mozilla.firefox".to_owned()]
    );
    assert!(
        fx.state
            .public_compositor_snapshot()
            .wayland_inhibitors
            .is_empty()
    );

    let compositor = fx.client.compositor.clone().expect("wl_compositor");
    let surface = compositor.create_surface(&fx.qh, ());
    let surface_inhibitor = fx
        .client
        .idle_inhibit_mgr
        .clone()
        .expect("zwp_idle_inhibit_manager_v1")
        .create_inhibitor(&surface, &fx.qh, ());
    fx.pump();
    assert!(fx.state.idle_tracker.is_inhibited());
    assert_eq!(fx.state.idle_tracker.total_inhibitor_count(), 3);

    idle_handle.destroy();
    fx.pump();
    assert!(
        fx.state.idle_tracker.is_inhibited(),
        "surface inhibitor must keep idle inhibited after portal idle handle drops"
    );
    assert!(!fx.state.idle_tracker.has_portal_idle_inhibitor());

    let suspend_handle = mgr.create_inhibit_handle(
        "com.valvesoftware.Steam".to_owned(),
        "game active".to_owned(),
        InhibitFlag::Suspend as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert!(fx.state.idle_tracker.has_portal_suspend_inhibitor());
    assert!(fx.state.idle_tracker.is_inhibited());

    surface_inhibitor.destroy();
    fx.pump();
    assert!(
        fx.state.idle_tracker.is_inhibited(),
        "portal Suspend inhibitor must keep idle inhibited after surface inhibitor drops"
    );
    assert_eq!(
        fx.state.compositor_snapshot().wayland_inhibitors,
        vec!["com.valvesoftware.Steam".to_owned()]
    );

    suspend_handle.destroy();
    logout_only.destroy();
    fx.pump();
    assert!(!fx.state.idle_tracker.is_inhibited());
    assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 0);
    assert_eq!(fx.state.idle_tracker.total_inhibitor_count(), 0);
}

#[test]
fn portal_inhibit_cleans_up_deterministically_on_client_disconnect() {
    let mut fx = BridgeFixture::new("portal-bridge-disconnect");
    let mgr = fx.manager();
    let _inhibit = mgr.create_inhibit_handle(
        "org.videolan.VLC".to_owned(),
        "watching film".to_owned(),
        InhibitFlag::Idle as u32 | InhibitFlag::Suspend as u32,
        &fx.qh,
        (),
    );
    let _monitor = mgr.create_session_monitor(&fx.qh, ());
    fx.pump();

    assert!(fx.state.idle_tracker.is_inhibited());
    assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 1);
    assert_eq!(fx.state.portal_bridge.monitor_count(), 1);

    let BridgeFixture {
        mut display,
        mut state,
        conn,
        queue,
        _registry,
        ..
    } = fx;
    drop(_inhibit);
    drop(_monitor);
    drop(mgr);
    drop(_registry);
    drop(queue);
    drop(conn);

    display.dispatch_clients(&mut state).expect("dispatch EOF");
    state.poll_idle_notifications(Instant::now() + Duration::from_secs(1));

    assert!(!state.idle_tracker.is_inhibited());
    assert_eq!(state.idle_tracker.portal_inhibitor_count(), 0);
    assert_eq!(state.portal_bridge.monitor_count(), 0);
}

#[test]
fn portal_inhibit_rejects_empty_and_unknown_flags_with_protocol_error() {
    for (label, bad_flags) in [("empty", 0_u32), ("unknown", 16_u32)] {
        let mut fx = BridgeFixture::new(&format!("portal-bridge-bad-flags-{label}"));
        let mgr = fx.manager();
        let _bad = mgr.create_inhibit_handle(
            "org.example.Bad".to_owned(),
            "bad flags".to_owned(),
            bad_flags,
            &fx.qh,
            (),
        );
        let _ = fx.conn.flush();
        fx.display
            .dispatch_clients(&mut fx.state)
            .expect("dispatch invalid_flags");
        fx.display.flush_clients().expect("flush protocol error");

        if let Some(guard) = fx.queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = fx.queue.dispatch_pending(&mut fx.client);
        let protocol_err = fx
            .conn
            .protocol_error()
            .expect("expected invalid_flags protocol error from compositor");
        assert_eq!(protocol_err.code, 0);
        assert_eq!(protocol_err.object_interface, mgr.id().interface().name);
        assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 0);
    }
}

#[test]
fn portal_session_monitor_emits_lifecycle_and_lock_transitions_and_tracks_responses() {
    let mut fx = BridgeFixture::new("portal-bridge-monitor");
    let mgr = fx.manager();
    let monitor = mgr.create_session_monitor(&fx.qh, ());
    fx.pump();

    assert_eq!(fx.client.session_states, vec![SessionState::Running]);
    assert_eq!(fx.client.screensaver_states, vec![false]);

    assert!(fx.state.begin_portal_query_end());
    fx.pump();
    assert_eq!(
        fx.client.session_states,
        vec![SessionState::Running, SessionState::QueryEnd]
    );
    assert!(!fx.state.portal_bridge.all_monitors_responded_query_end());

    monitor.query_end_response();
    fx.pump();
    assert!(fx.state.portal_bridge.all_monitors_responded_query_end());

    assert!(fx.state.cancel_portal_query_end());
    fx.pump();
    assert_eq!(
        fx.client.session_states,
        vec![
            SessionState::Running,
            SessionState::QueryEnd,
            SessionState::Running
        ]
    );

    fx.state.dispatch(Action::LockSession);
    fx.pump();
    assert_eq!(fx.client.screensaver_states, vec![false, true]);

    fx.state.dispatch(Action::Quit);
    fx.pump();
    assert_eq!(
        fx.state.portal_bridge.session_state(),
        ServerSessionState::Ending
    );
    assert_eq!(
        fx.client.session_states.last().copied(),
        Some(SessionState::Ending)
    );

    monitor.destroy();
    fx.pump();
    assert_eq!(fx.state.portal_bridge.monitor_count(), 0);
}

#[test]
fn portal_logout_inhibitor_removal_clears_cached_active_portal_flags() {
    let mut fx = BridgeFixture::new("portal-bridge-logout-clear");
    let mgr = fx.manager();
    let logout = mgr.create_inhibit_handle(
        "steam".to_owned(),
        "updating".to_owned(),
        InhibitFlag::Logout as u32,
        &fx.qh,
        (),
    );
    fx.pump();
    assert_eq!(
        fx.state.idle_tracker.active_portal_flags,
        InhibitFlag::Logout as u32
    );
    assert!(!fx.state.idle_tracker.is_inhibited());

    logout.destroy();
    fx.pump();
    assert_eq!(fx.state.idle_tracker.portal_inhibitor_count(), 0);
    assert_eq!(fx.state.idle_tracker.active_portal_flags, 0);
    assert!(fx.state.idle_tracker.active_portal_labels.is_empty());
}
