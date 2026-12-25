// SPDX-License-Identifier: MIT

use super::*;

use kylver_protocol::{
    shm_ring::{RING_SLOTS, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            KylverShellManagerV1 as ClientManager, PanelLayer as ClientLayer,
            PanelRole as ClientRole,
        },
        kylver_shell_panel_v1::{Event as ClientPanelEvent, KylverShellPanelV1 as ClientPanel},
    },
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_compositor, wl_registry, wl_surface},
};

#[derive(Default)]
struct PanelCommitClient {
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<ClientManager>,
    frame_dones: Vec<(u32, u32)>,
    gpu_resets: usize,
}

delegate_dispatch!(PanelCommitClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for PanelCommitClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}
wayland_client::delegate_noop!(PanelCommitClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(PanelCommitClient: ignore wl_surface::WlSurface);
delegate_dispatch!(PanelCommitClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for PanelCommitClient {
    fn handle(
        &mut self,
        event: kylver_protocol::wayland::client::kylver_shell_manager_v1::Event,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        if matches!(
            event,
            kylver_protocol::wayland::client::kylver_shell_manager_v1::Event::GpuReset
        ) {
            self.gpu_resets += 1;
        }
    }
}
delegate_dispatch!(PanelCommitClient: [ClientPanel: ()] => TestDispatch);

impl HandleEvent<ClientPanel> for PanelCommitClient {
    fn handle(&mut self, event: ClientPanelEvent, (): &(), _: (&ClientPanel, &QueueHandle<Self>)) {
        if let ClientPanelEvent::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            self.frame_dones.push((slot_idx, frame_seq));
        }
    }
}

#[test]
fn superseded_atlas_commits_are_bounded_without_ring_and_defer_frame_done_until_consumed_or_evicted()
 {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-superseded-bounds-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");

    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<PanelCommitClient>();
    let qh = queue.handle();
    let mut client = PanelCommitClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let compositor = client.compositor.clone().expect("wl_compositor");
    let manager = client.manager.clone().expect("kylver_shell_manager_v1");
    let surface = compositor.create_surface(&qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        ClientRole::Bar,
        ClientLayer::Top,
        "bar:bounds-test".to_owned(),
        &qh,
        (),
    );
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    burst_without_ring(&mut f, &panel);
    let layout = RingLayout::new(64, 2048, 128).expect("ring layout");
    let writer = ShmRingWriter::create("shell-bounds-test", layout).expect("writer");
    panel.attach_ring(writer.as_fd(), writer.byte_size_u32());
    f.pump_panels();

    retain_dirty_commit(&mut f, &panel);
    overwrite_slot(&mut f, &panel);
    reattach(&mut f, &panel, layout);
}

fn burst_without_ring(f: &mut Fixture<'_, PanelCommitClient>, panel: &ClientPanel) {
    // 1. Without an attached ring (`ring_layout == None`), bursting commits with arbitrary
    //    distinct `slot_idx` values MUST NOT grow `superseded_atlas_commits` at all and must
    //    acknowledge each superseded commit immediately.
    for (i, slot_idx) in [0_u32, 1, 2, 7, 42, u32::MAX].into_iter().enumerate() {
        let seq = (i + 1) as u32;
        panel.commit_frame(slot_idx, seq, 0, 0, 32, 2048, 128, 0, 255, 0);
    }
    f.pump_panels();
    let rec = f.state.shell.panels().next().expect("panel record");
    assert!(
        rec.superseded_atlas_commits.is_empty(),
        "superseded_atlas_commits must remain empty when ring_layout is None, got {:?}",
        rec.superseded_atlas_commits
    );
    assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(6));
    assert_eq!(
        f.client.frame_dones,
        vec![(0, 1), (1, 2), (2, 3), (7, 4), (42, 5)]
    );
    f.client.frame_dones.clear();

    // 2. Attach a valid ring -> flush stale pending commit first via ack_headless_shell_frames.
    f.state.ack_headless_shell_frames();
    f.pump_panels();
    assert_eq!(f.client.frame_dones, vec![(u32::MAX, 6)]);
    f.client.frame_dones.clear();
}

fn retain_dirty_commit(f: &mut Fixture<'_, PanelCommitClient>, panel: &ClientPanel) {
    // 3. Burst Commit 10 (slot 0, dirty 0..32) + Commit 11 (slot 1, dirty 0..0):
    //    Commit 10 must be retained (capped at RING_SLOTS - 1) and MUST NOT receive premature
    //    `frame_done` while unread!
    panel.commit_frame(0, 10, 0, 0, 32, 2048, 128, 0, 255, 0);
    panel.commit_frame(1, 11, 0, 0, 0, 2048, 128, 0, 255, 0);
    f.pump_panels();
    let rec = f.state.shell.panels().next().expect("panel record");
    assert_eq!(rec.superseded_atlas_commits.len(), 1);
    assert!(rec.superseded_atlas_commits.len() <= RING_SLOTS.saturating_sub(1));
    assert_eq!(rec.superseded_atlas_commits[0].frame_seq, 10);
    assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(11));
    assert!(
        f.client.frame_dones.is_empty(),
        "retained superseded commit must not emit premature frame_done: {:?}",
        f.client.frame_dones
    );
}

fn overwrite_slot(f: &mut Fixture<'_, PanelCommitClient>, panel: &ClientPanel) {
    // 4. Overwriting slot 0 with Commit 12 (slot 0, dirty 32..48) must evict Commit 10 and
    //    immediately acknowledge both evicted Commit 10 and non-dirty Commit 11 in order.
    panel.commit_frame(0, 12, 0, 32, 48, 2048, 128, 0, 255, 0);
    f.pump_panels();
    let rec = f.state.shell.panels().next().expect("panel record");
    assert!(rec.superseded_atlas_commits.is_empty());
    assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(12));
    assert_eq!(f.client.frame_dones, vec![(0, 10), (1, 11)]);
    f.client.frame_dones.clear();
}

fn reattach(f: &mut Fixture<'_, PanelCommitClient>, panel: &ClientPanel, layout: RingLayout) {
    // 5. Retain Commit 12 by superseding with Commit 13 (slot 1), then re-attach a ring:
    //    `attach_ring` must drain `superseded_atlas_commits` AND discard/ack stale `pending_commit`.
    panel.commit_frame(1, 13, 0, 0, 0, 2048, 128, 0, 255, 0);
    f.pump_panels();
    assert!(f.client.frame_dones.is_empty());
    let writer2 = ShmRingWriter::create("shell-bounds-test-2", layout).expect("writer2");
    panel.attach_ring(writer2.as_fd(), writer2.byte_size_u32());
    f.pump_panels();
    let rec = f.state.shell.panels().next().expect("panel record");
    assert!(rec.superseded_atlas_commits.is_empty());
    assert!(rec.pending_commit.is_none());
    assert_eq!(f.client.frame_dones, vec![(0, 12), (1, 13)]);
}

#[test]
fn attach_compact_ring_discards_and_acks_stale_pending_commit() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-attach-compact-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");

    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<PanelCommitClient>();
    let qh = queue.handle();
    let mut client = PanelCommitClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let compositor = client.compositor.clone().expect("wl_compositor");
    let manager = client.manager.clone().expect("kylver_shell_manager_v1");
    let surface = compositor.create_surface(&qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        ClientRole::Bar,
        ClientLayer::Top,
        "bar:compact-ring-test".to_owned(),
        &qh,
        (),
    );
    let large_layout = RingLayout::new(1024, 2048, 256).expect("large layout");
    let large_writer = ShmRingWriter::create("shell-compact-large", large_layout).expect("large");
    panel.attach_ring(large_writer.as_fd(), large_writer.byte_size_u32());
    // Queue an unconsumed commit referencing rows/instances beyond the compact ring.
    panel.commit_frame(0, 42, 900, 0, 256, 2048, 256, 0, 255, 0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert_eq!(
        state
            .shell
            .panels()
            .next()
            .and_then(|r| r.pending_commit.map(|c| c.frame_seq)),
        Some(42)
    );
    assert!(client.frame_dones.is_empty());

    let compact_layout = RingLayout::new(256, 2048, 128).expect("compact layout");
    let compact_writer =
        ShmRingWriter::create("shell-compact-small", compact_layout).expect("compact");
    panel.attach_ring(compact_writer.as_fd(), compact_writer.byte_size_u32());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let rec = state.shell.panels().next().expect("panel record");
    assert!(rec.pending_commit.is_none());
    assert!(rec.pending_ring.is_some());
    assert_eq!(rec.ring_layout, Some(compact_layout));
    assert_eq!(client.frame_dones, vec![(0, 42)]);
}

#[test]
fn ack_headless_shell_frames_marks_atlas_resync_once_and_clears_on_explicit_gpu_reset() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-dpms-resync-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");

    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<PanelCommitClient>();
    let qh = queue.handle();
    let mut client = PanelCommitClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let compositor = client.compositor.clone().expect("wl_compositor");
    let manager = client.manager.clone().expect("kylver_shell_manager_v1");
    let surface = compositor.create_surface(&qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        ClientRole::Bar,
        ClientLayer::Top,
        "bar:dpms-resync-test".to_owned(),
        &qh,
        (),
    );
    let layout = RingLayout::new(64, 2048, 128).expect("ring layout");
    let writer = ShmRingWriter::create("shell-dpms-resync-test", layout).expect("writer");
    panel.attach_ring(writer.as_fd(), writer.byte_size_u32());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    state.ack_headless_shell_frames();
    assert!(!state.flush_pending_atlas_resync());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert_eq!(client.gpu_resets, 0);

    panel.commit_frame(0, 1, 0, 0, 32, 2048, 128, 0, 255, 0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    state.ack_headless_shell_frames();
    assert!(state.flush_pending_atlas_resync());
    assert!(!state.flush_pending_atlas_resync());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert_eq!(client.gpu_resets, 1);

    panel.commit_frame(1, 2, 0, 0, 16, 2048, 128, 0, 255, 0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    state.ack_headless_shell_frames();
    state.shell.send_gpu_reset();
    assert!(!state.flush_pending_atlas_resync());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert_eq!(client.gpu_resets, 2);
}

fn create_dead_panel_resource()
-> kylver_protocol::wayland::server::kylver_shell_panel_v1::KylverShellPanelV1 {
    use smithay::reexports::wayland_server::Resource;

    let mut dead_display: Display<KylverState> = Display::new().expect("create temp display");
    let mut dead_state = KylverState::new(
        dead_display.handle(),
        "kylver-dead-resource-test".to_owned(),
        Size::new(640, 480),
        true,
        None,
        None,
        None,
    )
    .expect("init temp KylverState");
    let (srv_sock, cli_sock) = UnixStream::pair().expect("temp socket pair");
    let _sc = dead_display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert temp shell");
    let conn = Connection::from_socket(cli_sock).expect("connect temp shell");
    let mut queue = conn.new_event_queue::<PanelCommitClient>();
    let qh = queue.handle();
    let mut client = PanelCommitClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_panels(
        (&mut dead_display, &mut dead_state),
        (&conn, &mut queue, &mut client),
    );
    let surface = client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let _panel = client
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .create_panel(
            &surface,
            None,
            ClientRole::Bar,
            ClientLayer::Top,
            "bar:temp-dead".to_owned(),
            &qh,
            (),
        );
    pump_panels(
        (&mut dead_display, &mut dead_state),
        (&conn, &mut queue, &mut client),
    );
    let res = dead_state
        .shell
        .panels()
        .next()
        .expect("temp panel record")
        .resource
        .clone();
    drop(client);
    drop(queue);
    drop(conn);
    drop(_sc);
    drop(dead_state);
    drop(dead_display);
    assert!(!res.is_alive());
    res
}

#[test]
fn dead_shell_panel_with_pending_commit_does_not_mark_atlas_resync_needed() {
    use smithay::reexports::wayland_server::Resource;

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-dead-panel-resync-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (srv_alive, cli_alive) = UnixStream::pair().expect("alive socket pair");
    let _alive_sc = display
        .handle()
        .insert_client(srv_alive, Arc::new(ClientState::trusted_shell()))
        .expect("insert alive shell");
    let alive_conn = Connection::from_socket(cli_alive).expect("connect alive shell");
    let mut alive_q = alive_conn.new_event_queue::<PanelCommitClient>();
    let alive_qh = alive_q.handle();
    let mut alive_client = PanelCommitClient::default();
    let _alive_reg = alive_conn.display().get_registry(&alive_qh, ());
    pump_panels(
        (&mut display, &mut state),
        (&alive_conn, &mut alive_q, &mut alive_client),
    );

    let compositor = alive_client.compositor.clone().expect("wl_compositor");
    let manager = alive_client
        .manager
        .clone()
        .expect("kylver_shell_manager_v1");
    let surface = compositor.create_surface(&alive_qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        ClientRole::Bar,
        ClientLayer::Top,
        "bar:dead-panel-test".to_owned(),
        &alive_qh,
        (),
    );
    let layout = RingLayout::new(64, 2048, 128).expect("ring layout");
    let writer = ShmRingWriter::create("shell-dead-panel-test", layout).expect("writer");
    panel.attach_ring(writer.as_fd(), writer.byte_size_u32());
    panel.commit_frame(0, 1, 0, 0, 32, 2048, 128, 0, 255, 0);
    pump_panels(
        (&mut display, &mut state),
        (&alive_conn, &mut alive_q, &mut alive_client),
    );

    let dead_resource = create_dead_panel_resource();
    let record = state
        .shell
        .panels_mut()
        .find(|p| p.panel_key == "bar:dead-panel-test")
        .expect("panel record");
    assert!(record.pending_commit.is_some());
    record.resource = dead_resource;
    assert!(!record.resource.is_alive());

    state.ack_headless_shell_frames();
    assert!(
        state
            .shell
            .panels()
            .find(|p| p.panel_key == "bar:dead-panel-test")
            .is_some_and(|p| p.pending_commit.is_none())
    );
    assert!(!state.flush_pending_atlas_resync());
    pump_panels(
        (&mut display, &mut state),
        (&alive_conn, &mut alive_q, &mut alive_client),
    );
    assert_eq!(alive_client.gpu_resets, 0);
}

#[test]
fn protected_panel_requires_new_safe_frame_and_successful_submit() {
    use crate::shell_protocol::panels::Protection;
    let mut policy = Protection::initial(true);
    assert!(policy.blocked());
    policy.request(false);
    policy.encoded();
    policy.finish(true);
    assert!(policy.blocked());
    policy.commit(false);
    policy.encoded();
    policy.finish(false);
    assert!(policy.blocked());
    policy.finish(true);
    assert!(policy.blocked());
    policy.commit(false);
    policy.request(true);
    policy.encoded();
    policy.finish(true);
    assert!(policy.blocked());
    policy.request(false);
    policy.commit(false);
    policy.encoded();
    policy.finish(true);
    assert!(!policy.blocked());
}

#[test]
fn luau_panel_headless_commit_requires_ring_layout_to_clear_awaiting_commit() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-luau-headless-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(client_sock).expect("connect shell");
    let mut queue = conn.new_event_queue::<PanelCommitClient>();
    let qh = queue.handle();
    let mut client = PanelCommitClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let surface = client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let panel = client
        .manager
        .as_ref()
        .expect("shell manager")
        .create_panel(
            &surface,
            None,
            ClientRole::Panel,
            ClientLayer::Top,
            crate::shell_protocol::LUAU_PANEL_KEY.to_owned(),
            &qh,
            (),
        );
    panel.set_geometry(0, 0, 1280, 720);
    panel.set_visible(0);
    panel.set_visible(1);
    panel.commit_frame(0, 1, 0, 0, 0, rune::text::ATLAS_SIZE, 64, 16, 232, 0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));

    let panel_id = state
        .shell
        .panels()
        .find(|p| p.panel_key == crate::shell_protocol::LUAU_PANEL_KEY)
        .expect("luau-panel record")
        .id;
    assert!(state.shell.panel(panel_id).expect("panel").awaiting_commit);

    let layout = RingLayout::new(16, rune::text::ATLAS_SIZE, 64).expect("ring layout");
    let ring = ShmRingWriter::create("luau-panel-headless-test", layout).expect("shm ring");
    panel.attach_ring(ring.as_fd(), ring.byte_size_u32());
    panel.commit_frame(1, 2, 0, 0, 0, rune::text::ATLAS_SIZE, 64, 16, 232, 0);
    pump_panels((&mut display, &mut state), (&conn, &mut queue, &mut client));
    assert!(!state.shell.panel(panel_id).expect("panel").awaiting_commit);
}
