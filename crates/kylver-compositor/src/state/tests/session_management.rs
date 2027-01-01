// SPDX-License-Identifier: MIT

use std::{fs::File, os::fd::AsFd as _, os::unix::net::UnixStream, path::PathBuf, sync::Arc};

use kylver_core::{Action, Rect, Size, WindowId, rules::PlacementSource};
use kylver_protocol::{
    ipc::OutputSummary,
    wayland::client::{
        xdg_session_manager_v1::{Error as ManagerError, Reason, XdgSessionManagerV1},
        xdg_session_v1::{self, Error as SessionError, XdgSessionV1},
        xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
    },
};
use kylver_tokens::{
    WindowRuleStore,
    hdr::MatchPattern,
    rules::{
        PlacementRuleSection, RuleMeta, RuleSourceLayer, WindowRule, WindowRuleConfig,
        WindowRuleMatch,
    },
};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    reexports::wayland_server::{Client as ServerClient, Display},
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, EventQueue, Proxy,
    backend::protocol::ProtocolError,
    protocol::{
        wl_buffer, wl_compositor::WlCompositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use super::{
    ClientState, KylverState,
    pointer_focus::wayland::{ack_configure, dispatch_event},
    test_state,
};
use crate::session_management::{PersistedToplevelState, SavedRect, SessionKey, SessionNamespace};

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedEvent {
    SessionCreated {
        session_id: String,
        id: String,
    },
    SessionRestored {
        session_id: String,
    },
    SessionReplaced {
        session_id: String,
    },
    ToplevelRestored {
        name: String,
    },
    ToplevelConfigure {
        width: i32,
        height: i32,
        states: Vec<u32>,
    },
}

#[derive(Default)]
struct SessClient {
    compositor: Option<WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    session_mgr: Option<XdgSessionManagerV1>,
    session_mgr_version: Option<u32>,
    events: Vec<RecordedEvent>,
    created_ids: Vec<String>,
    restored_sessions: u32,
    replaced_sessions: u32,
    restored_toplevels: u32,
    last_configure_size: (i32, i32),
    last_configure_states: Vec<u32>,
    configure_count: u32,
}

dispatch_event!(
    SessClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    client.compositor = Some(proxy.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    client.shm = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    client.wm_base = Some(proxy.bind(name, version.min(6), qh, ()));
                }
                "xdg_session_manager_v1" => {
                    client.session_mgr_version = Some(version);
                    client.session_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(SessClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
dispatch_event!(
    SessClient,
    xdg_toplevel::XdgToplevel,
    |client, _top, ev, _| {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = ev
        {
            let parsed_states: Vec<u32> = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_ne_bytes(*c))
                .collect();
            client.last_configure_size = (width, height);
            client.last_configure_states = parsed_states.clone();
            client.configure_count += 1;
            client.events.push(RecordedEvent::ToplevelConfigure {
                width,
                height,
                states: parsed_states,
            });
        }
    }
);
impl wayland_client::Dispatch<XdgSessionV1, String> for SessClient {
    fn event(
        state: &mut Self,
        _proxy: &XdgSessionV1,
        event: xdg_session_v1::Event,
        tag: &String,
        _conn: &Connection,
        _qh: &wayland_client::QueueHandle<Self>,
    ) {
        match event {
            xdg_session_v1::Event::Created { session_id } => {
                state.created_ids.push(session_id.clone());
                state.events.push(RecordedEvent::SessionCreated {
                    session_id: tag.clone(),
                    id: session_id,
                });
            }
            xdg_session_v1::Event::Restored => {
                state.restored_sessions += 1;
                state.events.push(RecordedEvent::SessionRestored {
                    session_id: tag.clone(),
                });
            }
            xdg_session_v1::Event::Replaced => {
                state.replaced_sessions += 1;
                state.events.push(RecordedEvent::SessionReplaced {
                    session_id: tag.clone(),
                });
            }
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<XdgToplevelSessionV1, String> for SessClient {
    fn event(
        state: &mut Self,
        _proxy: &XdgToplevelSessionV1,
        event: xdg_toplevel_session_v1::Event,
        name: &String,
        _conn: &Connection,
        _qh: &wayland_client::QueueHandle<Self>,
    ) {
        if let xdg_toplevel_session_v1::Event::Restored = event {
            state.restored_toplevels += 1;
            state
                .events
                .push(RecordedEvent::ToplevelRestored { name: name.clone() });
        }
    }
}
wayland_client::delegate_noop!(SessClient: ignore WlCompositor);
wayland_client::delegate_noop!(SessClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(SessClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(SessClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(SessClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(SessClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(SessClient: ignore XdgSessionManagerV1);

struct ClientHarness {
    _server_client: ServerClient,
    conn: Connection,
    eq: EventQueue<SessClient>,
    data: SessClient,
}

impl ClientHarness {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_data: ClientState,
    ) -> Self {
        let (srv, cli) = UnixStream::pair().expect("pair");
        let server_client = display
            .handle()
            .insert_client(srv, Arc::new(client_data))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("conn");
        let eq = conn.new_event_queue::<SessClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut harness = Self {
            _server_client: server_client,
            conn,
            eq,
            data: SessClient::default(),
        };
        harness.pump(display, state);
        harness
    }

    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..8 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            let _ = self.eq.dispatch_pending(&mut self.data);
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.eq.dispatch_pending(&mut self.data);
        }
    }

    fn create_uncommitted_toplevel(
        &self,
    ) -> (
        wl_surface::WlSurface,
        xdg_surface::XdgSurface,
        xdg_toplevel::XdgToplevel,
    ) {
        let qh = self.eq.handle();
        let surface = self
            .data
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&qh, ());
        let xdg = self
            .data
            .wm_base
            .as_ref()
            .expect("wm_base")
            .get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        (surface, xdg, toplevel)
    }

    fn create_shm_buffer(&self, width: i32, height: i32) -> wl_buffer::WlBuffer {
        let qh = self.eq.handle();
        let stride = width * 4;
        let len = (stride * height) as usize;
        let fd = memfd_create("kylver-sess-test", MemfdFlags::CLOEXEC).expect("memfd");
        let file = File::from(fd);
        file.set_len(len as u64).expect("set_len");
        let pool =
            self.data
                .shm
                .as_ref()
                .expect("shm")
                .create_pool(file.as_fd(), len as i32, &qh, ());
        pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, &qh, ())
    }

    fn protocol_error(&self) -> Option<ProtocolError> {
        self.conn.protocol_error()
    }
}

fn sandboxed_client_state(engine: &str, app_id: &str) -> ClientState {
    ClientState::sandboxed(SecurityContext {
        sandbox_engine: Some(engine.to_owned()),
        app_id: Some(app_id.to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: Display::<KylverState>::new()
            .expect("d")
            .handle()
            .insert_client(
                UnixStream::pair().expect("p").0,
                Arc::new(ClientState::default()),
            )
            .expect("c")
            .id(),
    })
}

fn newest_window(state: &KylverState) -> WindowId {
    *state.core.window_order().last().expect("mapped window")
}

fn make_rule(filename: &str, matcher: WindowRuleMatch, floating: bool) -> WindowRule {
    WindowRule {
        filename: filename.to_owned(),
        path: PathBuf::from(filename),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: filename
                    .strip_suffix(".toml")
                    .unwrap_or(filename)
                    .to_owned(),
                label: String::new(),
                enabled: true,
                priority: 100,
            },
            matcher,
            placement: Some(PlacementRuleSection {
                floating: Some(floating),
                centered: Some(true),
                initial_size: None,
                output: None,
                workspace: None,
            }),
            transparency: None,
            hdr: None,
        },
    }
}

fn float_rule(app_id: &str, floating: bool) -> WindowRule {
    make_rule(
        &format!("{app_id}.toml"),
        WindowRuleMatch {
            app_id: Some(MatchPattern::Exact(app_id.to_owned())),
            ..WindowRuleMatch::default()
        },
        floating,
    )
}

fn tag_float_rule(tag: &str, floating: bool) -> WindowRule {
    make_rule(
        &format!("tag-{tag}.toml"),
        WindowRuleMatch {
            tag: Some(MatchPattern::Exact(tag.to_owned())),
            ..WindowRuleMatch::default()
        },
        floating,
    )
}

fn state_has_flag(states: &[u32], flag: xdg_toplevel::State) -> bool {
    states.contains(&u32::from(flag))
}

fn assert_mgr_error(err: ProtocolError, expected: ManagerError) {
    assert_eq!(err.object_interface, "xdg_session_manager_v1");
    assert_eq!(err.code, expected as u32);
}

fn assert_sess_error(err: ProtocolError, expected: SessionError) {
    assert_eq!(err.object_interface, "xdg_session_v1");
    assert_eq!(err.code, expected as u32);
}

#[test]
fn global_is_advertised_to_unsandboxed_and_sandboxed_clients() {
    let (mut display, mut state) = test_state("kylver-sess-vis", Size::new(1280, 720));
    let regular = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let sandbox = ClientHarness::connect(
        &mut display,
        &mut state,
        sandboxed_client_state("flatpak", "org.example.App"),
    );
    assert_eq!(regular.data.session_mgr_version, Some(1));
    assert_eq!(sandbox.data.session_mgr_version, Some(1));
}

#[test]
fn get_session_created_destroy_restored_remove_and_unknown_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut display, mut state) = test_state("kylver-sess-lifecycle", Size::new(1280, 720));
    state.set_session_store_dir(tmp.path().join("sessions"));
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
    // Destroying manager must not affect active session.
    mgr.destroy();
    c.pump(&mut display, &mut state);
    let sid = c.data.created_ids[0].clone();
    assert_eq!(sid.len(), 32);

    // Re-acquire manager to resume after s1.destroy().
    let _ = c.conn.display().get_registry(&qh, ());
    c.pump(&mut display, &mut state);
    let mgr2 = c.data.session_mgr.clone().expect("mgr2");

    s1.destroy();
    c.pump(&mut display, &mut state);
    assert_eq!(state.session_management.active_session_count(), 0);

    let s2 = mgr2.get_session(Reason::Recover, Some(sid.clone()), &qh, "s2".to_owned());
    c.pump(&mut display, &mut state);
    assert_eq!(c.data.restored_sessions, 1);

    // Remove deletes immediately on disk.
    s2.remove();
    c.pump(&mut display, &mut state);
    assert!(
        !tmp.path()
            .join("sessions")
            .join(format!("{sid}.json"))
            .exists()
    );

    // Passing removed/unknown ID behaves like NULL and creates a fresh ID.
    let _s3 = mgr2.get_session(Reason::Launch, Some(sid.clone()), &qh, "s3".to_owned());
    c.pump(&mut display, &mut state);
    assert_eq!(c.data.created_ids.len(), 2);
    assert_ne!(c.data.created_ids[1], sid);
}

#[test]
fn get_session_errors_invalid_reason_invalid_session_id_and_in_use() {
    {
        let (mut display, mut state) = test_state("kylver-sess-err-reason", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let mgr = c.data.session_mgr.clone().expect("mgr");
        let _s = mgr
            .send_constructor::<XdgSessionV1>(
                kylver_protocol::wayland::client::xdg_session_manager_v1::Request::GetSession {
                    reason: wayland_client::WEnum::Unknown(99),
                    session_id: None,
                },
                qh.make_data::<XdgSessionV1, _>("bad".to_owned()),
            )
            .expect("send");
        c.pump(&mut display, &mut state);
        assert_mgr_error(
            c.protocol_error().expect("error"),
            ManagerError::InvalidReason,
        );
    }

    {
        let (mut display, mut state) = test_state("kylver-sess-err-sid", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let mgr = c.data.session_mgr.clone().expect("mgr");
        let _s = mgr.get_session(
            Reason::Launch,
            Some("../escape".to_owned()),
            &qh,
            "bad".to_owned(),
        );
        c.pump(&mut display, &mut state);
        assert_mgr_error(
            c.protocol_error().expect("error"),
            ManagerError::InvalidSessionId,
        );
    }

    {
        let (mut display, mut state) = test_state("kylver-sess-err-inuse", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let mgr = c.data.session_mgr.clone().expect("mgr");
        let _s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
        c.pump(&mut display, &mut state);
        let sid = c.data.created_ids[0].clone();
        let _s2 = mgr.get_session(Reason::Launch, Some(sid), &qh, "s2".to_owned());
        c.pump(&mut display, &mut state);
        assert_mgr_error(c.protocol_error().expect("error"), ManagerError::InUse);
    }
}

#[test]
fn owner_replacement_emits_replaced_makes_old_inert_and_snapshots_windows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut display, mut state) = test_state("kylver-sess-replace", Size::new(1280, 720));
    state.set_session_store_dir(tmp.path().join("sessions"));
    let mut c1 = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let mut c2 = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh1 = c1.eq.handle();
    let qh2 = c2.eq.handle();

    let s1 = c1.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Launch,
        None,
        &qh1,
        "s1".to_owned(),
    );
    let (surf1, _xdg1, top1) = c1.create_uncommitted_toplevel();
    let tl_s1 = s1.add_toplevel(&top1, "main".to_owned(), &qh1, "main".to_owned());
    let buf1 = c1.create_shm_buffer(320, 240);
    surf1.attach(Some(&buf1), 0, 0);
    surf1.commit();
    c1.pump(&mut display, &mut state);
    let sid = c1.data.created_ids[0].clone();
    let win_id = newest_window(&state);
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(80.0, 90.0, 500.0, 360.0),
    });

    // Client 2 takes over the session.
    let s2 = c2.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Recover,
        Some(sid.clone()),
        &qh2,
        "s2".to_owned(),
    );
    c2.pump(&mut display, &mut state);
    c1.pump(&mut display, &mut state);
    assert_eq!(c1.data.replaced_sessions, 1);
    assert_eq!(c2.data.restored_sessions, 1);

    // Inert handles from client 1 cannot mutate or remove client 2's session.
    tl_s1.rename("hijacked".to_owned());
    s1.remove_toplevel("main".to_owned());
    s1.remove();
    c1.pump(&mut display, &mut state);
    assert!(c1.protocol_error().is_none());

    let key = SessionKey {
        namespace: SessionNamespace::Unsandboxed,
        session_id: sid.clone(),
    };
    let persisted = state
        .session_management
        .store()
        .get(&key)
        .expect("still exists");
    let saved = persisted.toplevels.get("main").expect("main preserved");
    assert!(saved.floating);
    assert_eq!(
        saved.floating_rect,
        SavedRect::from_rect(Rect::new(80.0, 90.0, 500.0, 360.0))
    );

    // After c2 destroys its handle, c1 can resume the session again.
    s2.destroy();
    c2.pump(&mut display, &mut state);
    let _s1_new = c1.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Launch,
        Some(sid),
        &qh1,
        "s1-new".to_owned(),
    );
    c1.pump(&mut display, &mut state);
    assert_eq!(c1.data.restored_sessions, 1);
}

#[test]
fn sandbox_isolation_prevents_hijack_and_cross_namespace_restore() {
    let (mut display, mut state) = test_state("kylver-sess-sandbox", Size::new(1280, 720));
    let mut sbx_a = ClientHarness::connect(
        &mut display,
        &mut state,
        sandboxed_client_state("flatpak", "org.example.Alpha"),
    );
    let mut sbx_b = ClientHarness::connect(
        &mut display,
        &mut state,
        sandboxed_client_state("flatpak", "org.example.Beta"),
    );
    let mut unsbx = ClientHarness::connect(&mut display, &mut state, ClientState::default());

    let _sa = sbx_a.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Launch,
        None,
        &sbx_a.eq.handle(),
        "sa".to_owned(),
    );
    sbx_a.pump(&mut display, &mut state);
    let sid_a = sbx_a.data.created_ids[0].clone();

    let _sb = sbx_b.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Recover,
        Some(sid_a.clone()),
        &sbx_b.eq.handle(),
        "sb".to_owned(),
    );
    let _su = unsbx.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Recover,
        Some(sid_a.clone()),
        &unsbx.eq.handle(),
        "su".to_owned(),
    );
    sbx_b.pump(&mut display, &mut state);
    unsbx.pump(&mut display, &mut state);
    sbx_a.pump(&mut display, &mut state);

    assert_eq!(sbx_a.data.replaced_sessions, 0);
    assert_eq!(sbx_b.data.restored_sessions, 0);
    assert_eq!(unsbx.data.restored_sessions, 0);
    assert_ne!(sbx_b.data.created_ids[0], sid_a);
    assert_ne!(unsbx.data.created_ids[0], sid_a);
}

#[test]
fn toplevel_errors_invalid_name_already_added_name_in_use_and_already_mapped() {
    // invalid_name
    {
        let (mut display, mut state) = test_state("kylver-sess-tl-inv", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let s = c.data.session_mgr.as_ref().expect("mgr").get_session(
            Reason::Launch,
            None,
            &qh,
            "s".to_owned(),
        );
        let (_surf, _xdg, top) = c.create_uncommitted_toplevel();
        let _tl = s.add_toplevel(&top, "../bad".to_owned(), &qh, "bad".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(c.protocol_error().expect("err"), SessionError::InvalidName);
    }

    // already_added across two sessions on the same client
    {
        let (mut display, mut state) = test_state("kylver-sess-tl-added", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let mgr = c.data.session_mgr.clone().expect("mgr");
        let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
        let s2 = mgr.get_session(Reason::Launch, None, &qh, "s2".to_owned());
        let (_surf, _xdg, top) = c.create_uncommitted_toplevel();
        let _tl1 = s1.add_toplevel(&top, "one".to_owned(), &qh, "one".to_owned());
        let _tl2 = s2.add_toplevel(&top, "two".to_owned(), &qh, "two".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(c.protocol_error().expect("err"), SessionError::AlreadyAdded);
    }

    // name_in_use on add_toplevel against previously saved (not currently mapped) entry
    {
        let (mut display, mut state) = test_state("kylver-sess-tl-niu", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let mgr = c.data.session_mgr.clone().expect("mgr");
        let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
        let (_surf1, _xdg1, top1) = c.create_uncommitted_toplevel();
        let _tl1 = s1.add_toplevel(&top1, "main".to_owned(), &qh, "main".to_owned());
        c.pump(&mut display, &mut state);
        let sid = c.data.created_ids[0].clone();
        top1.destroy();
        s1.destroy();
        c.pump(&mut display, &mut state);

        let s2 = mgr.get_session(Reason::Launch, Some(sid), &qh, "s2".to_owned());
        let (_surf2, _xdg2, top2) = c.create_uncommitted_toplevel();
        let _tl2 = s2.add_toplevel(&top2, "main".to_owned(), &qh, "main".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(c.protocol_error().expect("err"), SessionError::NameInUse);
    }

    // already_mapped after initial empty commit (even before attaching a buffer)
    {
        let (mut display, mut state) = test_state("kylver-sess-tl-mapped", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let s = c.data.session_mgr.as_ref().expect("mgr").get_session(
            Reason::Launch,
            None,
            &qh,
            "s".to_owned(),
        );
        let (surf, _xdg, top) = c.create_uncommitted_toplevel();
        surf.commit();
        c.pump(&mut display, &mut state);
        let _tl = s.restore_toplevel(&top, "late".to_owned(), &qh, "late".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(
            c.protocol_error().expect("err"),
            SessionError::AlreadyMapped,
        );
    }
}

#[test]
fn restore_unknown_name_acts_as_add_and_rename_and_remove_toplevel_work() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut display, mut state) = test_state("kylver-sess-rename", Size::new(1280, 720));
    state.set_session_store_dir(tmp.path().join("sessions"));
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
    let (surf, _xdg, top) = c.create_uncommitted_toplevel();
    let tl_sess = s1.restore_toplevel(&top, "fresh".to_owned(), &qh, "fresh".to_owned());
    surf.commit();
    c.pump(&mut display, &mut state);
    assert_eq!(c.data.restored_toplevels, 0);
    let sid = c.data.created_ids[0].clone();
    let win_id = newest_window(&state);
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(50.0, 60.0, 420.0, 300.0),
    });

    tl_sess.rename("renamed".to_owned());
    c.pump(&mut display, &mut state);
    // Destroying the handle does not stop state updates or release the name.
    tl_sess.destroy();
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(70.0, 80.0, 440.0, 320.0),
    });
    c.pump(&mut display, &mut state);

    let key = SessionKey {
        namespace: SessionNamespace::Unsandboxed,
        session_id: sid.clone(),
    };
    let saved = state
        .session_management
        .store()
        .get(&key)
        .expect("session")
        .toplevels
        .get("renamed")
        .expect("renamed entry");
    assert!(
        !state
            .session_management
            .store()
            .get(&key)
            .expect("s")
            .toplevels
            .contains_key("fresh")
    );
    assert_eq!(
        saved.floating_rect,
        SavedRect::from_rect(Rect::new(70.0, 80.0, 440.0, 320.0))
    );

    // remove_toplevel persists immediately to disk.
    s1.remove_toplevel("renamed".to_owned());
    c.pump(&mut display, &mut state);
    let reloaded = crate::session_management::SessionStore::load_from_dir(
        Some(tmp.path().join("sessions")),
        crate::session_management::now_epoch_secs(),
    );
    assert!(reloaded.get(&key).expect("on disk").toplevels.is_empty());
}

#[test]
fn restore_emits_restored_strictly_before_initial_configure_and_beats_rules() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut display, mut state) = test_state("kylver-sess-order", Size::new(1280, 720));
    state.set_session_store_dir(tmp.path().join("sessions"));
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    // Seed saved session with floating=true rect.
    let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
    let (surf1, xdg1, top1) = c.create_uncommitted_toplevel();
    let _tl1 = s1.add_toplevel(&top1, "main".to_owned(), &qh, "main".to_owned());
    top1.set_app_id("org.test.TiledByRule".to_owned());
    surf1.commit();
    c.pump(&mut display, &mut state);
    let sid = c.data.created_ids[0].clone();
    let win1 = newest_window(&state);
    state.dispatch(Action::ToggleFloating { id: win1 });
    state.dispatch(Action::SetFloatingRect {
        id: win1,
        rect: Rect::new(110.0, 120.0, 600.0, 400.0),
    });
    c.pump(&mut display, &mut state);
    top1.destroy();
    xdg1.destroy();
    surf1.destroy();
    s1.destroy();
    c.pump(&mut display, &mut state);

    // Install conflicting window rule (tiled) AND a tag rule (tiled).
    state.set_rules_store(WindowRuleStore::in_memory(vec![
        float_rule("org.test.TiledByRule", false),
        tag_float_rule("force-tiled", false),
    ]));

    c.data.events.clear();
    let s2 = mgr.get_session(Reason::Launch, Some(sid), &qh, "s2".to_owned());
    let (surf2, _xdg2, top2) = c.create_uncommitted_toplevel();
    top2.set_app_id("org.test.TiledByRule".to_owned());
    let _tl2 = s2.restore_toplevel(&top2, "main".to_owned(), &qh, "main".to_owned());
    surf2.commit();
    c.pump(&mut display, &mut state);

    let tl_idx = c
        .data
        .events
        .iter()
        .position(|e| matches!(e, RecordedEvent::ToplevelRestored { name } if name == "main"))
        .expect("toplevel restored event");
    let cfg_idx = c
        .data
        .events
        .iter()
        .position(|e| matches!(e, RecordedEvent::ToplevelConfigure { .. }))
        .expect("initial configure event");
    assert!(
        tl_idx < cfg_idx,
        "restored must precede initial configure; events={:?}",
        c.data.events
    );

    let win2 = newest_window(&state);
    assert_eq!(
        state.window_placement_source(win2),
        PlacementSource::SessionRestore
    );
    let w = state.core.window(win2).expect("window state");
    assert!(w.floating);
    assert_eq!(w.floating_rect, Some(Rect::new(110.0, 120.0, 600.0, 400.0)));

    // Tag rule reevaluation must not override SessionRestore.
    assert!(!state.reevaluate_placement_for_tag(win2));
    assert!(state.core.window(win2).expect("still floating").floating);
}

#[test]
fn launch_vs_recover_and_edid_serial_connector_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (mut display, mut state) = test_state("kylver-sess-reasons", Size::new(1280, 720));
    state.set_session_store_dir(tmp.path().join("sessions"));
    let out_a = state.primary_output().expect("out_a").id;
    let out_b = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        serial: "SERIAL-B".to_owned(),
        x: 1280,
        width: 800,
        height: 600,
        ..state.primary_output_info().expect("summary").clone()
    });
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
    let (surf1, xdg1, top1) = c.create_uncommitted_toplevel();
    let _tl1 = s1.add_toplevel(&top1, "editor".to_owned(), &qh, "editor".to_owned());
    surf1.commit();
    c.pump(&mut display, &mut state);
    let sid = c.data.created_ids[0].clone();
    let win1 = newest_window(&state);
    state.dispatch(Action::MoveWindowToOutput {
        window: win1,
        output: out_b,
    });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out_b,
        workspace: 4,
    });
    state.dispatch(Action::MoveFocusedToWorkspace(4));
    state.dispatch(Action::ToggleFloating { id: win1 });
    state.dispatch(Action::SetFloatingRect {
        id: win1,
        rect: Rect::new(1300.0, 40.0, 900.0, 700.0),
    });
    c.pump(&mut display, &mut state);
    let key = SessionKey {
        namespace: SessionNamespace::Unsandboxed,
        session_id: sid.clone(),
    };
    state.shutdown_session_state();
    top1.destroy();
    xdg1.destroy();
    surf1.destroy();
    s1.destroy();
    c.pump(&mut display, &mut state);

    // Move active focus to out_a workspace 2.
    state.dispatch(Action::FocusOutput { id: out_a });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out_a,
        workspace: 2,
    });

    // Insert exact persisted state for DP-2 / SERIAL-B / ws 4 / oversize floating rect.
    state.set_session_store_dir(tmp.path().join("sessions"));
    let mut seeded = crate::session_management::SessionStore::load_from_dir(
        Some(tmp.path().join("sessions")),
        crate::session_management::now_epoch_secs(),
    );
    let _ = seeded.update_toplevel_state(
        &key,
        "editor",
        PersistedToplevelState {
            has_saved_state: true,
            output_serial: "SERIAL-B".to_owned(),
            output_name: "RENAMED-DP".to_owned(),
            workspace: 4,
            floating: true,
            floating_rect: SavedRect::from_rect(Rect::new(2000.0, 20.0, 1500.0, 900.0)),
            maximized: false,
            fullscreen: false,
            tiled_weight: Some(1.0),
            last_used_epoch_secs: crate::session_management::now_epoch_secs(),
        },
        crate::session_management::now_epoch_secs(),
        std::time::Instant::now(),
    );
    seeded.flush_all();
    state.set_session_store_dir(tmp.path().join("sessions"));

    // 1. `recover` matches SERIAL-B even though output_name changed, and restores ws 4.
    let s_rec = mgr.get_session(Reason::Recover, Some(sid.clone()), &qh, "sr".to_owned());
    let (surf_r, xdg_r, top_r) = c.create_uncommitted_toplevel();
    let _tl_r = s_rec.restore_toplevel(&top_r, "editor".to_owned(), &qh, "editor".to_owned());
    surf_r.commit();
    c.pump(&mut display, &mut state);
    let win_r = newest_window(&state);
    let wr = state.core.window(win_r).expect("wr");
    assert_eq!(wr.output, out_b);
    assert_eq!(wr.workspace, 4);
    let usable_b = state.core.usable_rect_for_output(out_b);
    let rr = wr.floating_rect.expect("rect");
    assert!(rr.width <= usable_b.width && rr.height <= usable_b.height);
    top_r.destroy();
    xdg_r.destroy();
    surf_r.destroy();
    s_rec.destroy();
    c.pump(&mut display, &mut state);

    // 2. `launch` places on active output (out_a) and active workspace (2), clamped to out_a.
    let s_launch = mgr.get_session(Reason::Launch, Some(sid.clone()), &qh, "sl".to_owned());
    let (surf_l, xdg_l, top_l) = c.create_uncommitted_toplevel();
    let _tl_l = s_launch.restore_toplevel(&top_l, "editor".to_owned(), &qh, "editor".to_owned());
    surf_l.commit();
    c.pump(&mut display, &mut state);
    let win_l = newest_window(&state);
    let wl = state.core.window(win_l).expect("wl");
    assert_eq!(wl.output, out_a);
    assert_eq!(wl.workspace, 2);
    assert!(wl.floating);
    let usable_a = state.core.usable_rect_for_output(out_a);
    let rl = wl.floating_rect.expect("rect");
    assert!(rl.width <= usable_a.width && rl.height <= usable_a.height);
    assert!(rl.x >= usable_a.x && rl.x + rl.width <= usable_a.x + usable_a.width + 0.5);
    top_l.destroy();
    xdg_l.destroy();
    surf_l.destroy();
    s_launch.destroy();
    c.pump(&mut display, &mut state);

    // 3. `session_restore` with missing serial/name falls back to active out_a ws 2.
    let _ = seeded.update_toplevel_state(
        &key,
        "editor",
        PersistedToplevelState {
            has_saved_state: true,
            output_serial: "MISSING".to_owned(),
            output_name: "MISSING-1".to_owned(),
            workspace: 5,
            floating: false,
            floating_rect: None,
            maximized: false,
            fullscreen: false,
            tiled_weight: Some(2.5),
            last_used_epoch_secs: crate::session_management::now_epoch_secs(),
        },
        crate::session_management::now_epoch_secs(),
        std::time::Instant::now(),
    );
    seeded.flush_all();
    state.set_session_store_dir(tmp.path().join("sessions"));

    let s_sr = mgr.get_session(Reason::SessionRestore, Some(sid), &qh, "ssr".to_owned());
    let (surf_sr, _xdg_sr, top_sr) = c.create_uncommitted_toplevel();
    let _tl_sr = s_sr.restore_toplevel(&top_sr, "editor".to_owned(), &qh, "editor".to_owned());
    surf_sr.commit();
    c.pump(&mut display, &mut state);
    let win_sr = newest_window(&state);
    let wsr = state.core.window(win_sr).expect("wsr");
    assert_eq!(wsr.output, out_a);
    assert_eq!(wsr.workspace, 2);
    assert!(!wsr.floating);
    assert!((wsr.weight - 2.5).abs() < 0.01);
}

#[test]
fn restore_maximized_fullscreen_and_disconnect_reload_round_trip() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sessions_dir = tmp.path().join("sessions");

    let sid = {
        let (mut display, mut state) = test_state("kylver-sess-persist-1", Size::new(1280, 720));
        state.set_session_store_dir(sessions_dir.clone());
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let s = c.data.session_mgr.as_ref().expect("mgr").get_session(
            Reason::Launch,
            None,
            &qh,
            "s1".to_owned(),
        );
        let (surf, _xdg, top) = c.create_uncommitted_toplevel();
        let _tl = s.add_toplevel(&top, "main".to_owned(), &qh, "main".to_owned());
        surf.commit();
        c.pump(&mut display, &mut state);
        let sid = c.data.created_ids[0].clone();
        let win = newest_window(&state);
        state.dispatch(Action::ToggleFloating { id: win });
        state.dispatch(Action::SetFloatingRect {
            id: win,
            rect: Rect::new(90.0, 100.0, 520.0, 340.0),
        });
        state.dispatch(Action::SetMaximized {
            id: win,
            maximized: true,
        });
        state.dispatch(Action::SetFullscreen {
            id: win,
            fullscreen: true,
        });
        // Simulate client disconnect while window is still mapped.
        drop(c);
        let _ = display.dispatch_clients(&mut state);
        state.shutdown_session_state();
        assert_eq!(state.session_management.active_session_count(), 0);
        sid
    };

    // Start a fresh compositor pointed at the same session directory.
    let (mut display2, mut state2) = test_state("kylver-sess-persist-2", Size::new(1280, 720));
    state2.set_session_store_dir(sessions_dir);
    let mut c2 = ClientHarness::connect(&mut display2, &mut state2, ClientState::default());
    let qh2 = c2.eq.handle();
    let s2 = c2.data.session_mgr.as_ref().expect("mgr").get_session(
        Reason::Recover,
        Some(sid),
        &qh2,
        "s2".to_owned(),
    );
    let (surf2, _xdg2, top2) = c2.create_uncommitted_toplevel();
    let _tl2 = s2.restore_toplevel(&top2, "main".to_owned(), &qh2, "main".to_owned());
    surf2.commit();
    c2.pump(&mut display2, &mut state2);

    assert_eq!(c2.data.restored_sessions, 1);
    assert_eq!(c2.data.restored_toplevels, 1);
    let win2 = newest_window(&state2);
    let w2 = state2.core.window(win2).expect("w2");
    assert!(w2.floating);
    assert!(w2.maximized);
    assert!(w2.fullscreen);
    assert_eq!(
        w2.pre_maximize_floating_rect,
        Some(Rect::new(90.0, 100.0, 520.0, 340.0))
    );
    assert!(state_has_flag(
        &c2.data.last_configure_states,
        xdg_toplevel::State::Fullscreen
    ));
}

#[test]
fn already_mapped_after_unmap_and_rename_errors_and_connector_fallback() {
    // 1. already_mapped after null-buffer unmap.
    {
        let (mut display, mut state) = test_state("kylver-sess-unmap", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let s = c.data.session_mgr.as_ref().expect("mgr").get_session(
            Reason::Launch,
            None,
            &qh,
            "s".to_owned(),
        );
        let (surf, _xdg, top) = c.create_uncommitted_toplevel();
        let buf = c.create_shm_buffer(200, 150);
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        c.pump(&mut display, &mut state);
        surf.attach(None, 0, 0);
        surf.commit();
        c.pump(&mut display, &mut state);
        let _tl = s.restore_toplevel(&top, "after-unmap".to_owned(), &qh, "au".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(
            c.protocol_error().expect("err"),
            SessionError::AlreadyMapped,
        );
    }

    // 2. rename enforces name_in_use and invalid_name.
    {
        let (mut display, mut state) = test_state("kylver-sess-ren-err", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let s = c.data.session_mgr.as_ref().expect("mgr").get_session(
            Reason::Launch,
            None,
            &qh,
            "s".to_owned(),
        );
        let (_s1, _x1, t1) = c.create_uncommitted_toplevel();
        let (_s2, _x2, t2) = c.create_uncommitted_toplevel();
        let tl1 = s.add_toplevel(&t1, "first".to_owned(), &qh, "first".to_owned());
        let _tl2 = s.add_toplevel(&t2, "second".to_owned(), &qh, "second".to_owned());
        tl1.rename("second".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(c.protocol_error().expect("err"), SessionError::NameInUse);
    }
    {
        let (mut display, mut state) = test_state("kylver-sess-ren-inv", Size::new(1280, 720));
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let s = c.data.session_mgr.as_ref().expect("mgr").get_session(
            Reason::Launch,
            None,
            &qh,
            "s".to_owned(),
        );
        let (_s1, _x1, t1) = c.create_uncommitted_toplevel();
        let tl1 = s.add_toplevel(&t1, "first".to_owned(), &qh, "first".to_owned());
        tl1.rename("bad/name".to_owned());
        c.pump(&mut display, &mut state);
        assert_sess_error(c.protocol_error().expect("err"), SessionError::InvalidName);
    }

    // 3. Connector fallback when output_serial is empty, and remove_toplevel cancels pending restore.
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sessions_dir = tmp.path().join("sessions");
        let (mut display, mut state) = test_state("kylver-sess-conn", Size::new(1280, 720));
        state.set_session_store_dir(sessions_dir.clone());
        let out_b = state.add_output(OutputSummary {
            name: "HDMI-A-2".to_owned(),
            serial: String::new(),
            x: 1280,
            width: 800,
            height: 600,
            ..state.primary_output_info().expect("summary").clone()
        });
        let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
        let qh = c.eq.handle();
        let mgr = c.data.session_mgr.clone().expect("mgr");
        let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
        c.pump(&mut display, &mut state);
        let sid = c.data.created_ids[0].clone();
        s1.destroy();
        c.pump(&mut display, &mut state);
        let _ = state.flush_session_store();

        let key = SessionKey {
            namespace: SessionNamespace::Unsandboxed,
            session_id: sid.clone(),
        };
        let mut seeded = crate::session_management::SessionStore::load_from_dir(
            Some(sessions_dir.clone()),
            crate::session_management::now_epoch_secs(),
        );
        let _ = seeded.update_toplevel_state(
            &key,
            "by-conn",
            PersistedToplevelState {
                has_saved_state: true,
                output_serial: String::new(),
                output_name: "HDMI-A-2".to_owned(),
                workspace: 3,
                floating: false,
                floating_rect: None,
                maximized: false,
                fullscreen: false,
                tiled_weight: Some(1.5),
                last_used_epoch_secs: crate::session_management::now_epoch_secs(),
            },
            crate::session_management::now_epoch_secs(),
            std::time::Instant::now(),
        );
        seeded.flush_all();
        state.set_session_store_dir(sessions_dir);

        let s2 = mgr.get_session(Reason::SessionRestore, Some(sid), &qh, "s2".to_owned());
        let (surf_c, _xdg_c, top_c) = c.create_uncommitted_toplevel();
        let _tl_c = s2.restore_toplevel(&top_c, "by-conn".to_owned(), &qh, "by-conn".to_owned());
        surf_c.commit();
        c.pump(&mut display, &mut state);
        let win_c = newest_window(&state);
        let wc = state.core.window(win_c).expect("wc");
        assert_eq!(wc.output, out_b);
        assert_eq!(wc.workspace, 3);

        // Pending restore canceled by remove_toplevel emits no restored event.
        let (surf_d, _xdg_d, top_d) = c.create_uncommitted_toplevel();
        let _tl_d = s2.restore_toplevel(&top_d, "by-conn-2".to_owned(), &qh, "d".to_owned());
        s2.remove_toplevel("by-conn-2".to_owned());
        c.data.restored_toplevels = 0;
        surf_d.commit();
        c.pump(&mut display, &mut state);
        assert_eq!(c.data.restored_toplevels, 0);
    }
}

#[test]
fn restore_sends_maximized_and_fullscreen_on_first_initial_configure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sessions_dir = tmp.path().join("sessions");

    let (mut display, mut state) = test_state("kylver-sess-first-cfg", Size::new(1280, 720));
    state.set_session_store_dir(sessions_dir);
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
    let (surf_m, xdg_m, top_m) = c.create_uncommitted_toplevel();
    let _tl_m = s1.add_toplevel(&top_m, "max".to_owned(), &qh, "max".to_owned());
    surf_m.commit();
    c.pump(&mut display, &mut state);
    let sid = c.data.created_ids[0].clone();
    let win_m = newest_window(&state);
    state.dispatch(Action::ToggleFloating { id: win_m });
    state.dispatch(Action::SetFloatingRect {
        id: win_m,
        rect: Rect::new(80.0, 90.0, 500.0, 360.0),
    });
    state.dispatch(Action::SetMaximized {
        id: win_m,
        maximized: true,
    });
    top_m.destroy();
    xdg_m.destroy();
    surf_m.destroy();
    c.pump(&mut display, &mut state);

    let (surf_f, xdg_f, top_f) = c.create_uncommitted_toplevel();
    let _tl_f = s1.add_toplevel(&top_f, "fs".to_owned(), &qh, "fs".to_owned());
    surf_f.commit();
    c.pump(&mut display, &mut state);
    let win_f = newest_window(&state);
    state.dispatch(Action::SetMaximized {
        id: win_f,
        maximized: true,
    });
    state.dispatch(Action::SetFullscreen {
        id: win_f,
        fullscreen: true,
    });

    top_f.destroy();
    xdg_f.destroy();
    surf_f.destroy();
    s1.destroy();
    c.pump(&mut display, &mut state);

    let s2 = mgr.get_session(Reason::Recover, Some(sid), &qh, "s2".to_owned());
    c.data.events.clear();
    let (surf_rm, _xdg_rm, top_rm) = c.create_uncommitted_toplevel();
    let _tl_rm = s2.restore_toplevel(&top_rm, "max".to_owned(), &qh, "max".to_owned());
    surf_rm.commit();
    c.pump(&mut display, &mut state);
    let max_cfgs: Vec<&RecordedEvent> = c
        .data
        .events
        .iter()
        .filter(|e| matches!(e, RecordedEvent::ToplevelConfigure { .. }))
        .collect();
    assert_eq!(
        max_cfgs.len(),
        1,
        "expected single initial configure for maximized restore: {:?}",
        c.data.events
    );
    match &max_cfgs[0] {
        RecordedEvent::ToplevelConfigure { states, .. } => {
            assert!(
                state_has_flag(states, xdg_toplevel::State::Maximized),
                "first configure missing Maximized: {:?}",
                c.data.events
            );
        }
        _ => unreachable!(),
    }

    top_rm.destroy();
    _xdg_rm.destroy();
    surf_rm.destroy();
    c.pump(&mut display, &mut state);
    c.data.events.clear();
    let (surf_rf, _xdg_rf, top_rf) = c.create_uncommitted_toplevel();
    let _tl_rf = s2.restore_toplevel(&top_rf, "fs".to_owned(), &qh, "fs".to_owned());
    surf_rf.commit();
    c.pump(&mut display, &mut state);
    let fs_cfgs: Vec<&RecordedEvent> = c
        .data
        .events
        .iter()
        .filter(|e| matches!(e, RecordedEvent::ToplevelConfigure { .. }))
        .collect();
    assert_eq!(
        fs_cfgs.len(),
        1,
        "expected single initial configure for fullscreen restore: {:?}",
        c.data.events
    );
    match &fs_cfgs[0] {
        RecordedEvent::ToplevelConfigure { states, .. } => {
            assert!(
                state_has_flag(states, xdg_toplevel::State::Fullscreen),
                "first configure missing Fullscreen: {:?}",
                c.data.events
            );
        }
        _ => unreachable!(),
    }
}

#[test]
fn restore_toplevel_overrides_bundled_kylver_settings_rule_without_recording_rule_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sessions_dir = tmp.path().join("sessions");
    let rules_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rules");

    let (mut display, mut state) = test_state("kylver-sess-settings-rule", Size::new(1600, 900));
    state.set_session_store_dir(sessions_dir);
    state.reload_rules_from_dirs(vec![rules_dir], None);
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    let s1 = mgr.get_session(Reason::Launch, None, &qh, "s1".to_owned());
    let (surf, xdg, top) = c.create_uncommitted_toplevel();
    top.set_app_id("org.kylver.Settings".to_owned());
    let _tl = s1.add_toplevel(&top, "settings".to_owned(), &qh, "settings".to_owned());
    surf.commit();
    c.pump(&mut display, &mut state);
    let sid = c.data.created_ids[0].clone();
    let win = newest_window(&state);
    assert!(state.core.window(win).expect("default floating").floating);
    state.dispatch(Action::ToggleFloating { id: win });
    assert!(!state.core.window(win).expect("tiled").floating);
    top.destroy();
    xdg.destroy();
    surf.destroy();
    s1.destroy();
    c.pump(&mut display, &mut state);

    let s2 = mgr.get_session(Reason::Recover, Some(sid), &qh, "s2".to_owned());
    let (surf2, _xdg2, top2) = c.create_uncommitted_toplevel();
    top2.set_app_id("org.kylver.Settings".to_owned());
    let _tl2 = s2.restore_toplevel(&top2, "settings".to_owned(), &qh, "settings2".to_owned());
    surf2.commit();
    c.pump(&mut display, &mut state);
    let restored = newest_window(&state);
    assert!(
        !state
            .core
            .window(restored)
            .expect("restored tiled")
            .floating
    );
    assert_eq!(
        state.window_placement_source(restored),
        PlacementSource::SessionRestore
    );
    assert!(
        !state.window_placement_rule_ids.contains_key(&restored),
        "SessionRestore must not record overridden rule_id"
    );
}

#[test]
fn per_client_active_session_cap_and_surface_destroy_before_toplevel() {
    let (mut display, mut state) = test_state("kylver-sess-cap-destroy", Size::new(1280, 720));
    let mut c = ClientHarness::connect(&mut display, &mut state, ClientState::default());
    let qh = c.eq.handle();
    let mgr = c.data.session_mgr.clone().expect("mgr");

    let mut handles = Vec::new();
    for i in 0..(crate::session_management::MAX_ACTIVE_SESSIONS_PER_CLIENT + 4) {
        handles.push(mgr.get_session(Reason::Launch, None, &qh, format!("s-{i}")));
    }
    c.pump(&mut display, &mut state);
    assert_eq!(
        state.session_management.active_session_count(),
        crate::session_management::MAX_ACTIVE_SESSIONS_PER_CLIENT
    );
    assert_eq!(
        c.data.created_ids.len(),
        crate::session_management::MAX_ACTIVE_SESSIONS_PER_CLIENT
    );
    assert_eq!(c.data.replaced_sessions, 0);

    // Destroying wl_surface before xdg_toplevel still detaches the session toplevel binding.
    let (surf, _xdg, top) = c.create_uncommitted_toplevel();
    let _tl = handles[0].add_toplevel(&top, "early-surf".to_owned(), &qh, "early".to_owned());
    surf.commit();
    c.pump(&mut display, &mut state);
    assert_eq!(state.session_management.tracked_window_count(), 1);
    surf.destroy();
    c.pump(&mut display, &mut state);
    assert_eq!(state.session_management.tracked_window_count(), 0);
    drop(top);
}
