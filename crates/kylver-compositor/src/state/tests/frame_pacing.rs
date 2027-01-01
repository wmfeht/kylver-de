// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

use smithay::{
    reexports::wayland_server::{
        Client as ServerClient, Display, Resource, protocol::wl_surface::WlSurface as ServerSurface,
    },
    wayland::{
        compositor::{Barrier, add_blocker},
        security_context::SecurityContext,
    },
};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    backend::protocol::ProtocolError,
    protocol::{
        wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_output, wl_registry, wl_shm,
        wl_shm_pool, wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        commit_timing::v1::client::{
            wp_commit_timer_v1::WpCommitTimerV1,
            wp_commit_timing_manager_v1::{self, WpCommitTimingManagerV1},
        },
        fifo::v1::client::{
            wp_fifo_manager_v1::{self, WpFifoManagerV1},
            wp_fifo_v1::{self, WpFifoV1},
        },
        presentation_time::client::{wp_presentation, wp_presentation_feedback},
        tearing_control::v1::client::{
            wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            wp_tearing_control_v1::{self, WpTearingControlV1},
        },
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use super::{
    Action, ClientState, KylverState, Size,
    pointer_focus::wayland::{ack_configure, dispatch_event},
    surface_content_commit_seq, test_state,
};
use crate::{
    BackendKind, CompositorConfig,
    frame_pacing::{FIFO_HIDDEN_FALLBACK_INTERVAL, NANOS_PER_SEC, commit_timing_latch_cutoff},
    presentation::{PendingPresentationFeedbacks, current_clock_duration},
    spawn_headless,
};

#[derive(Default)]
struct PacingClient {
    compositor: Option<WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    subcompositor: Option<WlSubcompositor>,
    output: Option<wl_output::WlOutput>,
    fifo_mgr: Option<WpFifoManagerV1>,
    commit_timing_mgr: Option<WpCommitTimingManagerV1>,
    presentation: Option<wp_presentation::WpPresentation>,
    tearing_mgr: Option<WpTearingControlManagerV1>,
    presented_count: usize,
    discarded_count: usize,
}

dispatch_event!(
    PacingClient,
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
                "wl_subcompositor" => {
                    client.subcompositor = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    client.output = Some(proxy.bind(name, version.min(4), qh, ()));
                }
                "wp_fifo_manager_v1" => {
                    client.fifo_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "wp_commit_timing_manager_v1" => {
                    client.commit_timing_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "wp_presentation" => {
                    client.presentation = Some(proxy.bind(name, version.min(2), qh, ()));
                }
                "wp_tearing_control_manager_v1" => {
                    client.tearing_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(PacingClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
dispatch_event!(
    PacingClient,
    wp_presentation_feedback::WpPresentationFeedback,
    |client, _, event, _| match event {
        wp_presentation_feedback::Event::Presented { .. } => client.presented_count += 1,
        wp_presentation_feedback::Event::Discarded => client.discarded_count += 1,
        _ => {}
    }
);
wayland_client::delegate_noop!(PacingClient: ignore WlCompositor);
wayland_client::delegate_noop!(PacingClient: ignore WlSubcompositor);
wayland_client::delegate_noop!(PacingClient: ignore WlSubsurface);
wayland_client::delegate_noop!(PacingClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(PacingClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(PacingClient: ignore WlBuffer);
wayland_client::delegate_noop!(PacingClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(PacingClient: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(PacingClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(PacingClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(PacingClient: ignore WpFifoManagerV1);
wayland_client::delegate_noop!(PacingClient: ignore WpFifoV1);
wayland_client::delegate_noop!(PacingClient: ignore WpCommitTimingManagerV1);
wayland_client::delegate_noop!(PacingClient: ignore WpCommitTimerV1);
wayland_client::delegate_noop!(PacingClient: ignore wp_presentation::WpPresentation);
wayland_client::delegate_noop!(PacingClient: ignore WpTearingControlManagerV1);
wayland_client::delegate_noop!(PacingClient: ignore WpTearingControlV1);

struct PacingSession {
    display: Display<KylverState>,
    state: KylverState,
    _server_client: ServerClient,
    conn: Connection,
    queue: EventQueue<PacingClient>,
    client: PacingClient,
}

impl PacingSession {
    fn new(name: &str, client_state: ClientState) -> Self {
        let (mut display, mut state) = test_state(name, Size::new(1280, 720));
        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(client_state))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<PacingClient>();
        let qh = queue.handle();
        let mut client = PacingClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump_raw(&mut display, &mut state, &conn, &mut queue, &mut client);
        Self {
            display,
            state,
            _server_client: server_client,
            conn,
            queue,
            client,
        }
    }

    fn qh(&self) -> QueueHandle<PacingClient> {
        self.queue.handle()
    }

    fn pump(&mut self) -> Option<ProtocolError> {
        pump_raw(
            &mut self.display,
            &mut self.state,
            &self.conn,
            &mut self.queue,
            &mut self.client,
        )
    }

    fn create_mapped_window(
        &mut self,
    ) -> (
        wl_surface::WlSurface,
        xdg_toplevel::XdgToplevel,
        ServerSurface,
    ) {
        let qh = self.qh();
        let compositor = self.client.compositor.clone().expect("wl_compositor");
        let wm_base = self.client.wm_base.clone().expect("xdg_wm_base");
        let shm = self.client.shm.clone().expect("wl_shm");
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        assert!(self.pump().is_none());

        let buf = create_shm_buffer(&shm, &qh, 64, 64);
        surface.attach(Some(&buf), 0, 0);
        surface.damage_buffer(0, 0, 64, 64);
        surface.commit();
        assert!(self.pump().is_none());

        let win_id = *self.state.windows.keys().next().expect("mapped window");
        let server_surface = self
            .state
            .windows
            .get(&win_id)
            .and_then(|w| w.wl_surface())
            .expect("server wl_surface");
        (surface, toplevel, server_surface)
    }

    fn make_buffer(&self) -> WlBuffer {
        let shm = self.client.shm.clone().expect("wl_shm");
        create_shm_buffer(&shm, &self.qh(), 64, 64)
    }
}

fn create_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<PacingClient>,
    w: i32,
    h: i32,
) -> WlBuffer {
    use std::os::fd::AsFd;
    let file = tempfile::tempfile().expect("shm tempfile");
    let size = (w * h * 4) as u64;
    file.set_len(size).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ())
}

fn pump_raw(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<PacingClient>,
    data: &mut PacingClient,
) -> Option<ProtocolError> {
    for _ in 0..4 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
        if let Some(err) = conn.protocol_error() {
            return Some(err);
        }
    }
    conn.protocol_error()
}

fn commit_new_buffer(surface: &wl_surface::WlSurface, buf: &WlBuffer) {
    surface.attach(Some(buf), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    surface.commit();
}

fn split_clock_wire(dur: Duration) -> (u32, u32, u32) {
    let sec = dur.as_secs();
    ((sec >> 32) as u32, sec as u32, dur.subsec_nanos())
}

#[test]
fn fifo_and_commit_timing_globals_are_visible_to_sandboxed_clients() {
    let mut regular = PacingSession::new("pacing-regular", ClientState::default());
    assert!(regular.client.fifo_mgr.is_some());
    assert!(regular.client.commit_timing_mgr.is_some());

    let ctx = SecurityContext {
        sandbox_engine: Some("test-engine".to_owned()),
        app_id: Some("org.example.SandboxApp".to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: regular._server_client.id(),
    };
    let (sb_srv, sb_cli) = UnixStream::pair().expect("sandbox socket pair");
    let _sb_client = regular
        .display
        .handle()
        .insert_client(sb_srv, Arc::new(ClientState::sandboxed(ctx)))
        .expect("insert sandboxed client");
    let sb_conn = Connection::from_socket(sb_cli).expect("connect sandboxed client");
    let mut sb_queue = sb_conn.new_event_queue::<PacingClient>();
    let sb_qh = sb_queue.handle();
    let mut sb_client = PacingClient::default();
    let _registry = sb_conn.display().get_registry(&sb_qh, ());
    pump_raw(
        &mut regular.display,
        &mut regular.state,
        &sb_conn,
        &mut sb_queue,
        &mut sb_client,
    );
    assert!(
        sb_client.fifo_mgr.is_some(),
        "wp_fifo_manager_v1 must be exposed to sandboxed clients"
    );
    assert!(
        sb_client.commit_timing_mgr.is_some(),
        "wp_commit_timing_manager_v1 must be exposed to sandboxed clients"
    );
}

#[test]
fn fifo_protocol_error_already_exists() {
    let mut s = PacingSession::new("fifo-err-dup", ClientState::default());
    let qh = s.qh();
    let fifo_mgr = s.client.fifo_mgr.clone().expect("fifo_mgr");
    let compositor = s.client.compositor.clone().expect("compositor");
    let surface = compositor.create_surface(&qh, ());
    let _f1 = fifo_mgr.get_fifo(&surface, &qh, ());
    let _f2 = fifo_mgr.get_fifo(&surface, &qh, ());
    let err = s.pump().expect("duplicate get_fifo must error");
    assert_eq!(err.code, wp_fifo_manager_v1::Error::AlreadyExists as u32);
}

#[test]
fn fifo_protocol_error_surface_destroyed_on_set_and_wait() {
    for is_wait in [false, true] {
        let mut s = PacingSession::new("fifo-err-dead", ClientState::default());
        let qh = s.qh();
        let fifo_mgr = s.client.fifo_mgr.clone().expect("fifo_mgr");
        let compositor = s.client.compositor.clone().expect("compositor");
        let surface = compositor.create_surface(&qh, ());
        let fifo = fifo_mgr.get_fifo(&surface, &qh, ());
        surface.destroy();
        if is_wait {
            fifo.wait_barrier();
        } else {
            fifo.set_barrier();
        }
        let err = s
            .pump()
            .expect("fifo request on destroyed surface must error");
        assert_eq!(err.code, wp_fifo_v1::Error::SurfaceDestroyed as u32);
    }
}

#[test]
fn commit_timing_protocol_errors_already_exists_invalid_exists_and_surface_destroyed() {
    {
        let mut s = PacingSession::new("ct-err-dup", ClientState::default());
        let qh = s.qh();
        let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
        let comp = s.client.compositor.clone().expect("comp");
        let surface = comp.create_surface(&qh, ());
        let _t1 = mgr.get_timer(&surface, &qh, ());
        let _t2 = mgr.get_timer(&surface, &qh, ());
        let err = s.pump().expect("duplicate get_timer must error");
        assert_eq!(
            err.code,
            wp_commit_timing_manager_v1::Error::CommitTimerExists as u32
        );
    }
    {
        let mut s = PacingSession::new("ct-err-nsec", ClientState::default());
        let qh = s.qh();
        let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
        let comp = s.client.compositor.clone().expect("comp");
        let surface = comp.create_surface(&qh, ());
        let timer = mgr.get_timer(&surface, &qh, ());
        timer.set_timestamp(0, 1, NANOS_PER_SEC);
        let err = s.pump().expect("invalid tv_nsec must error");
        assert_eq!(
            err.code,
            wayland_protocols::wp::commit_timing::v1::client::wp_commit_timer_v1::Error::InvalidTimestamp as u32
        );
    }
    {
        let mut s = PacingSession::new("ct-err-exists", ClientState::default());
        let qh = s.qh();
        let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
        let comp = s.client.compositor.clone().expect("comp");
        let surface = comp.create_surface(&qh, ());
        let timer = mgr.get_timer(&surface, &qh, ());
        timer.set_timestamp(0, 1, 0);
        timer.set_timestamp(0, 2, 0);
        let err = s.pump().expect("second timestamp before commit must error");
        assert_eq!(
            err.code,
            wayland_protocols::wp::commit_timing::v1::client::wp_commit_timer_v1::Error::TimestampExists as u32
        );
    }
    {
        let mut s = PacingSession::new("ct-err-dead", ClientState::default());
        let qh = s.qh();
        let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
        let comp = s.client.compositor.clone().expect("comp");
        let surface = comp.create_surface(&qh, ());
        let timer = mgr.get_timer(&surface, &qh, ());
        surface.destroy();
        timer.set_timestamp(0, 1, 0);
        let err = s
            .pump()
            .expect("set_timestamp on destroyed surface must error");
        assert_eq!(
            err.code,
            wayland_protocols::wp::commit_timing::v1::client::wp_commit_timer_v1::Error::SurfaceDestroyed as u32
        );
    }
}

#[test]
fn fifo_barrier_ordering_presentation_feedback_and_reattach() {
    let mut s = PacingSession::new("fifo-order", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let fifo_mgr = s.client.fifo_mgr.clone().expect("fifo_mgr");
    let presentation = s.client.presentation.clone().expect("presentation");
    let wl_output = s.client.output.clone().expect("wl_output");
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let buf3 = s.make_buffer();

    let fifo = fifo_mgr.get_fifo(&surface, &qh, ());
    let base_seq = surface_content_commit_seq(&server_surface);

    // Double-buffered: set_barrier without commit must not activate a barrier yet.
    fifo.set_barrier();
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);

    // Collect a stale frame snapshot before C1 commits.
    let mut stale_batch = PendingPresentationFeedbacks::collect_visible(&s.state, false, false);
    let stale_barriers = stale_batch.take_fifo_barriers();
    assert!(stale_barriers.is_empty());

    // C1 sets barrier and requests presentation feedback.
    let _fb = presentation.feedback(&surface, &qh, ());
    commit_new_buffer(&surface, &buf1);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);

    // Destroy and re-attach wp_fifo_v1; previously committed barrier stays intact.
    fifo.destroy();
    let fifo2 = fifo_mgr.get_fifo(&surface, &qh, ());
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);

    // C2 waits on C1's barrier AND sets a new barrier for C3.
    fifo2.wait_barrier();
    fifo2.set_barrier();
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());
    assert_eq!(
        surface_content_commit_seq(&server_surface),
        base_seq + 1,
        "C2 must stay held behind C1's active FIFO barrier"
    );

    // Stale frame presentation must not clear C1's barrier.
    let dh = s.display.handle();
    s.state
        .on_frame_presented_fifo(false, Duration::from_millis(16), stale_barriers, &dh);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);

    // Presenting the frame containing C1 delivers feedback and releases C2.
    let mut batch1 = PendingPresentationFeedbacks::collect_visible(&s.state, false, false);
    let barriers1 = batch1.take_fifo_barriers();
    assert_eq!(barriers1.len(), 1);
    let server_out = s.state.primary_output().expect("primary").wl_output.clone();
    batch1.deliver(
        &server_out,
        Duration::from_millis(16),
        smithay::wayland::presentation::Refresh::fixed(Duration::from_millis(16)),
        1,
        false,
    );
    let dh = s.display.handle();
    s.state
        .on_frame_presented_fifo(false, Duration::from_millis(16), barriers1, &dh);
    assert!(s.pump().is_none());
    assert_eq!(s.client.presented_count, 1);
    assert_eq!(
        surface_content_commit_seq(&server_surface),
        base_seq + 2,
        "C2 must apply once C1 is presented"
    );
    assert_eq!(
        s.state.frame_pacing.active_fifo_count(),
        1,
        "C2's own set_barrier must now be active"
    );

    // C3 waits on C2's barrier and applies only after C2 presents.
    fifo2.wait_barrier();
    commit_new_buffer(&surface, &buf3);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 2);

    let mut batch2 = PendingPresentationFeedbacks::collect_visible(&s.state, false, false);
    let barriers2 = batch2.take_fifo_barriers();
    let dh = s.display.handle();
    s.state
        .on_frame_presented_fifo(false, Duration::from_millis(16), barriers2, &dh);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 3);
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
    drop(wl_output);
}

#[test]
fn fifo_barrier_defers_across_tearing_async_flip_until_latch_deadline() {
    let mut s = PacingSession::new("fifo-tearing", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let fifo = s
        .client
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surface, &qh, ());
    let tearing = s
        .client
        .tearing_mgr
        .clone()
        .expect("tearing_mgr")
        .get_tearing_control(&surface, &qh, ());
    tearing.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let base_seq = surface_content_commit_seq(&server_surface);

    fifo.set_barrier();
    commit_new_buffer(&surface, &buf1);
    assert!(s.pump().is_none());

    fifo.wait_barrier();
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);

    let mut batch = PendingPresentationFeedbacks::collect_visible(&s.state, true, true);
    let barriers = batch.take_fifo_barriers();
    let dh = s.display.handle();
    let interval = Duration::from_millis(16);
    s.state
        .on_frame_presented_fifo(true, interval, barriers, &dh);
    assert!(s.pump().is_none());
    assert_eq!(
        surface_content_commit_seq(&server_surface),
        base_seq + 1,
        "async flip alone must not immediately clear FIFO barrier"
    );

    let now_clock = current_clock_duration(s.state.presentation_clock_id());
    s.state.poll_frame_pacing_with_cutoff(
        Instant::now() + interval + Duration::from_millis(1),
        now_clock,
        true,
        |_| now_clock,
        &dh,
    );
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 2);
}

#[test]
fn fifo_barrier_clears_on_hidden_output_unmapped_unmap_and_sync_subsurface() {
    // 1. Hidden / off-workspace fallback clears without deadlock.
    {
        let mut s = PacingSession::new("fifo-hidden", ClientState::default());
        let (surface, _toplevel, server_surface) = s.create_mapped_window();
        let qh = s.qh();
        let fifo = s
            .client
            .fifo_mgr
            .clone()
            .expect("fifo_mgr")
            .get_fifo(&surface, &qh, ());
        let buf1 = s.make_buffer();
        let buf2 = s.make_buffer();
        let base_seq = surface_content_commit_seq(&server_surface);

        fifo.set_barrier();
        commit_new_buffer(&surface, &buf1);
        assert!(s.pump().is_none());
        fifo.wait_barrier();
        commit_new_buffer(&surface, &buf2);
        assert!(s.pump().is_none());

        let win_id = *s.state.windows.keys().next().expect("win_id");
        s.state.dispatch(Action::MoveFocusedToWorkspace(2));
        assert!(!s.state.is_window_visible(win_id));
        let dh = s.display.handle();
        s.state.on_headless_vblank_tick(Instant::now(), &dh);
        assert!(s.pump().is_none());
        assert_eq!(
            surface_content_commit_seq(&server_surface),
            base_seq + 1,
            "hidden window must not clear immediately on a visible-only vblank tick"
        );

        let now_clock = current_clock_duration(s.state.presentation_clock_id());
        s.state.poll_frame_pacing_with_cutoff(
            Instant::now() + FIFO_HIDDEN_FALLBACK_INTERVAL + Duration::from_millis(5),
            now_clock,
            true,
            |_| now_clock,
            &dh,
        );
        assert!(s.pump().is_none());
        assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 2);
    }

    // 2. Output unmapped clears immediately.
    {
        let mut s = PacingSession::new("fifo-no-out", ClientState::default());
        let (surface, _toplevel, server_surface) = s.create_mapped_window();
        let qh = s.qh();
        let fifo = s
            .client
            .fifo_mgr
            .clone()
            .expect("fifo_mgr")
            .get_fifo(&surface, &qh, ());
        let buf1 = s.make_buffer();
        let buf2 = s.make_buffer();
        let base_seq = surface_content_commit_seq(&server_surface);

        fifo.set_barrier();
        commit_new_buffer(&surface, &buf1);
        assert!(s.pump().is_none());
        fifo.wait_barrier();
        commit_new_buffer(&surface, &buf2);
        assert!(s.pump().is_none());

        let dh = s.display.handle();
        let now_clock = current_clock_duration(s.state.presentation_clock_id());
        s.state
            .poll_frame_pacing_with_cutoff(Instant::now(), now_clock, false, |_| now_clock, &dh);
        assert!(s.pump().is_none());
        assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 2);
    }

    // 3. Buffer removal (unmap) clears active barrier immediately.
    {
        let mut s = PacingSession::new("fifo-unmap", ClientState::default());
        let (surface, _toplevel, _server_surface) = s.create_mapped_window();
        let qh = s.qh();
        let fifo = s
            .client
            .fifo_mgr
            .clone()
            .expect("fifo_mgr")
            .get_fifo(&surface, &qh, ());
        let buf1 = s.make_buffer();
        fifo.set_barrier();
        commit_new_buffer(&surface, &buf1);
        assert!(s.pump().is_none());
        assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);

        surface.attach(None, 0, 0);
        surface.commit();
        assert!(s.pump().is_none());
        assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
    }

    // 4. Synchronized subsurface ignores wait_barrier per spec.
    {
        let mut s = PacingSession::new("fifo-sync-sub", ClientState::default());
        let (parent, _toplevel, parent_server) = s.create_mapped_window();
        let qh = s.qh();
        let comp = s.client.compositor.clone().expect("comp");
        let subcomp = s.client.subcompositor.clone().expect("subcomp");
        let fifo_mgr = s.client.fifo_mgr.clone().expect("fifo_mgr");
        let child = comp.create_surface(&qh, ());
        let sub = subcomp.get_subsurface(&child, &parent, &qh, ());
        sub.set_sync();
        let fifo = fifo_mgr.get_fifo(&child, &qh, ());
        let buf1 = s.make_buffer();
        let buf2 = s.make_buffer();
        let parent_seq = surface_content_commit_seq(&parent_server);

        fifo.set_barrier();
        commit_new_buffer(&child, &buf1);
        fifo.wait_barrier();
        commit_new_buffer(&child, &buf2);
        parent.commit();
        assert!(s.pump().is_none());
        assert_eq!(surface_content_commit_seq(&parent_server), parent_seq);
        assert_eq!(
            s.state.frame_pacing.active_fifo_count(),
            1,
            "sync subsurface set_barrier applies with parent without wait_barrier deadlocking"
        );
    }
}

#[test]
fn commit_timing_past_future_ordering_vblank_latch_and_reattach() {
    let mut s = PacingSession::new("ct-latch", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
    let timer = mgr.get_timer(&surface, &qh, ());
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let buf3 = s.make_buffer();
    let base_seq = surface_content_commit_seq(&server_surface);

    // Past timestamp latches immediately with no pending timer.
    let now_clock = current_clock_duration(s.state.presentation_clock_id());
    let past = now_clock.saturating_sub(Duration::from_millis(50));
    let (hi, lo, ns) = split_clock_wire(past);
    timer.set_timestamp(hi, lo, ns);
    commit_new_buffer(&surface, &buf1);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 0);

    // Future timestamp defers commit and schedules wakeup deadline.
    let future = now_clock + Duration::from_millis(80);
    let (hi, lo, ns) = split_clock_wire(future);
    timer.set_timestamp(hi, lo, ns);
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 1);
    let wakeup = s
        .state
        .next_frame_pacing_deadline(Instant::now(), now_clock)
        .expect("future commit timer must report wakeup");
    assert!(wakeup <= Duration::from_millis(85));

    // Destroy and re-attach timer object; pending commit timestamp stays intact.
    timer.destroy();
    let _timer2 = mgr.get_timer(&surface, &qh, ());
    // Subsequent untimestamped commit remains strictly ordered behind buf2.
    commit_new_buffer(&surface, &buf3);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);

    // Before target in immediate mode -> stays deferred.
    let dh = s.display.handle();
    let early_clock = now_clock + Duration::from_millis(70);
    let immediate_cutoff =
        commit_timing_latch_cutoff(early_clock, Some(future + Duration::from_millis(5)), true);
    s.state.poll_frame_pacing_with_cutoff(
        Instant::now(),
        immediate_cutoff,
        true,
        |_| immediate_cutoff,
        &dh,
    );
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);

    // Fixed-refresh vblank cutoff after target latches buf2 and preserves ordered buf3.
    let vblank_cutoff =
        commit_timing_latch_cutoff(early_clock, Some(future + Duration::from_millis(5)), false);
    s.state.poll_frame_pacing_with_cutoff(
        Instant::now(),
        vblank_cutoff,
        true,
        |_| vblank_cutoff,
        &dh,
    );
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 3);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 0);
}

#[test]
fn commit_timing_coordinates_with_syncobj_blocker_and_surface_destroy() {
    let mut s = PacingSession::new("ct-sync-coord", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
    let timer = mgr.get_timer(&surface, &qh, ());
    let fifo = s
        .client
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surface, &qh, ());
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let base_seq = surface_content_commit_seq(&server_surface);

    // Simulate an unsatisfied explicit-sync acquire blocker attached to the same commit.
    let acquire_barrier = Barrier::new(false);
    add_blocker(&server_surface, acquire_barrier.clone());
    let now_clock = current_clock_duration(s.state.presentation_clock_id());
    let future = now_clock + Duration::from_millis(40);
    let (hi, lo, ns) = split_clock_wire(future);
    timer.set_timestamp(hi, lo, ns);
    fifo.set_barrier();
    commit_new_buffer(&surface, &buf1);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 1);
    assert_eq!(
        s.state.frame_pacing.active_fifo_count(),
        0,
        "set_barrier must not activate before blocked commit applies"
    );

    // Releasing the commit timer alone must not bypass the unsatisfied acquire blocker.
    let dh = s.display.handle();
    s.state.poll_frame_pacing_with_cutoff(
        Instant::now(),
        future + Duration::from_millis(10),
        true,
        |_| future + Duration::from_millis(10),
        &dh,
    );
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 0);

    // Releasing the acquire blocker applies the commit and activates its FIFO barrier.
    acquire_barrier.signal();
    let server_client = server_surface.client().expect("client");
    server_client
        .get_data::<ClientState>()
        .expect("ClientState")
        .compositor_state
        .blocker_cleared(&mut s.state, &dh);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 1);
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);

    // Queue a future commit timer and destroy the surface: all pacing entries clean up.
    let (hi2, lo2, ns2) = split_clock_wire(now_clock + Duration::from_secs(5));
    timer.set_timestamp(hi2, lo2, ns2);
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 1);

    surface.destroy();
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 0);
}

#[test]
fn headless_server_drives_fifo_vblank_and_commit_timing_wakeups() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let cfg = CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(
            dir.path()
                .join("pacing.sock")
                .to_string_lossy()
                .into_owned(),
        ),
        initial_size: Size::new(1280, 720),
        ..CompositorConfig::default()
    };
    let handle = spawn_headless(cfg).expect("spawn headless");
    let sock_path = dir.path().join("pacing.sock");
    let stream = UnixStream::connect(sock_path).expect("connect headless");
    let conn = Connection::from_socket(stream).expect("conn");
    let mut queue = conn.new_event_queue::<PacingClient>();
    let qh = queue.handle();
    let mut client = PacingClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    queue.roundtrip(&mut client).expect("roundtrip globals");

    let fifo_mgr = client.fifo_mgr.clone().expect("fifo_mgr");
    let ct_mgr = client.commit_timing_mgr.clone().expect("ct_mgr");
    let comp = client.compositor.clone().expect("comp");
    let wm_base = client.wm_base.clone().expect("wm_base");
    let shm = client.shm.clone().expect("shm");

    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    queue.roundtrip(&mut client).expect("map roundtrip");

    let fifo = fifo_mgr.get_fifo(&surface, &qh, ());
    let timer = ct_mgr.get_timer(&surface, &qh, ());
    let buf1 = create_shm_buffer(&shm, &qh, 64, 64);
    let buf2 = create_shm_buffer(&shm, &qh, 64, 64);

    fifo.set_barrier();
    commit_new_buffer(&surface, &buf1);
    fifo.wait_barrier();
    let target = current_clock_duration(1) + Duration::from_millis(35);
    let (hi, lo, ns) = split_clock_wire(target);
    timer.set_timestamp(hi, lo, ns);
    commit_new_buffer(&surface, &buf2);
    queue.roundtrip(&mut client).expect("queued commits");

    std::thread::sleep(Duration::from_millis(60));
    queue.roundtrip(&mut client).expect("post-wakeup roundtrip");
    assert!(conn.protocol_error().is_none());
    drop(handle);
}

#[test]
fn stale_presentation_snapshot_preserves_superseded_fifo_barrier_marker() {
    let mut s = PacingSession::new("fifo-stale-supersede", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let fifo = s
        .client
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surface, &qh, ());
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let buf3 = s.make_buffer();
    let base_seq = surface_content_commit_seq(&server_surface);

    fifo.set_barrier();
    commit_new_buffer(&surface, &buf1);
    assert!(s.pump().is_none());
    let id1 = smithay::wayland::compositor::with_states(
        &server_surface,
        crate::frame_pacing::active_fifo_barrier_id_from_states,
    )
    .expect("barrier id1");

    let mut stale_batch = PendingPresentationFeedbacks::collect_visible(&s.state, false, false);
    let stale_barriers = stale_batch.take_fifo_barriers();
    assert_eq!(stale_barriers.len(), 1);

    fifo.set_barrier();
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());
    let id2 = smithay::wayland::compositor::with_states(
        &server_surface,
        crate::frame_pacing::active_fifo_barrier_id_from_states,
    )
    .expect("barrier id2");
    assert_ne!(id1, id2);

    let dh = s.display.handle();
    s.state
        .on_frame_presented_fifo(false, Duration::from_millis(16), stale_barriers, &dh);
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);
    assert_eq!(
        smithay::wayland::compositor::with_states(
            &server_surface,
            crate::frame_pacing::active_fifo_barrier_id_from_states,
        ),
        Some(id2)
    );

    fifo.wait_barrier();
    commit_new_buffer(&surface, &buf3);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 2);

    let mut fresh_batch = PendingPresentationFeedbacks::collect_visible(&s.state, false, false);
    let fresh_barriers = fresh_batch.take_fifo_barriers();
    assert_eq!(fresh_barriers.len(), 1);
    s.state
        .on_frame_presented_fifo(false, Duration::from_millis(16), fresh_barriers, &dh);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 3);
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
}

#[test]
fn paused_output_poll_clears_fifo_and_releases_due_commit_timers() {
    let mut s = PacingSession::new("paused-output-poll", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let fifo = s
        .client
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surface, &qh, ());
    let timer = s
        .client
        .commit_timing_mgr
        .clone()
        .expect("ct_mgr")
        .get_timer(&surface, &qh, ());
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let base_seq = surface_content_commit_seq(&server_surface);

    fifo.set_barrier();
    commit_new_buffer(&surface, &buf1);
    assert!(s.pump().is_none());

    let now_clock = current_clock_duration(s.state.presentation_clock_id());
    let due_target = now_clock + Duration::from_secs(10);
    let (hi, lo, ns) = split_clock_wire(due_target);
    timer.set_timestamp(hi, lo, ns);
    fifo.wait_barrier();
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 1);

    let dh = s.display.handle();
    s.state
        .poll_frame_pacing_with_cutoff(Instant::now(), due_target, false, |_| due_target, &dh);
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
    assert_eq!(s.state.frame_pacing.pending_timer_count(), 0);
    assert_eq!(surface_content_commit_seq(&server_surface), base_seq + 2);
}

#[test]
fn sync_subsurface_set_barrier_then_desync_wait_barrier_does_not_deadlock() {
    let mut s = PacingSession::new("fifo-sync-desync", ClientState::default());
    let (parent, _toplevel, parent_server) = s.create_mapped_window();
    let qh = s.qh();
    let comp = s.client.compositor.clone().expect("comp");
    let subcomp = s.client.subcompositor.clone().expect("subcomp");
    let fifo_mgr = s.client.fifo_mgr.clone().expect("fifo_mgr");
    let child = comp.create_surface(&qh, ());
    let sub = subcomp.get_subsurface(&child, &parent, &qh, ());
    sub.set_sync();
    let fifo = fifo_mgr.get_fifo(&child, &qh, ());
    let buf1 = s.make_buffer();
    let buf2 = s.make_buffer();
    let base_seq = surface_content_commit_seq(&parent_server);

    fifo.set_barrier();
    commit_new_buffer(&child, &buf1);
    assert!(s.pump().is_none());

    sub.set_desync();
    fifo.wait_barrier();
    commit_new_buffer(&child, &buf2);
    assert!(s.pump().is_none());
    assert_eq!(surface_content_commit_seq(&parent_server), base_seq);
    assert!(s.state.frame_pacing.active_fifo_count() <= 1);
    parent.commit();
    assert!(s.pump().is_none());
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);
}

#[test]
fn unmap_and_destroy_queue_blocker_cleared_and_timer_surfaces_prune_incrementally() {
    // 1. Unmap queues blocker_cleared so a waiting commit unblocks on the next poll.
    {
        let mut s = PacingSession::new("fifo-unmap-drain", ClientState::default());
        let (surface, _toplevel, server_surface) = s.create_mapped_window();
        let qh = s.qh();
        let fifo = s
            .client
            .fifo_mgr
            .clone()
            .expect("fifo_mgr")
            .get_fifo(&surface, &qh, ());
        let buf1 = s.make_buffer();
        let base_seq = surface_content_commit_seq(&server_surface);

        fifo.set_barrier();
        commit_new_buffer(&surface, &buf1);
        assert!(s.pump().is_none());
        assert_eq!(s.state.frame_pacing.active_fifo_count(), 1);

        surface.attach(None, 0, 0);
        surface.commit();
        assert!(s.pump().is_none());
        assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
        assert!(s.state.frame_pacing.has_pending_cleared_clients());
        let dh = s.display.handle();
        s.state.flush_pending_frame_pacing_blocker_cleared(&dh);
        assert!(!s.state.frame_pacing.has_pending_cleared_clients());
        assert!(surface_content_commit_seq(&server_surface) >= base_seq);
    }

    // 2. DPMS off hides output surfaces from frame-pacing visibility.
    {
        let mut s = PacingSession::new("fifo-dpms-vis", ClientState::default());
        let (_surface, _toplevel, server_surface) = s.create_mapped_window();
        let out_id = s.state.core.focused_output();
        s.state.dispatch(Action::SetOutputDpms {
            output: out_id,
            mode: kylver_core::DpmsMode::Off,
        });
        assert!(!s.state.is_surface_visible_for_frame_pacing(&server_surface));
        s.state.dispatch(Action::SetOutputDpms {
            output: out_id,
            mode: kylver_core::DpmsMode::On,
        });
        assert!(s.state.is_surface_visible_for_frame_pacing(&server_surface));
    }

    // 3. Releasing one surface's timer prunes timer_surfaces while far-future timer remains.
    {
        let mut s = PacingSession::new("ct-prune-inc", ClientState::default());
        let (s1, _t1, _srv1) = s.create_mapped_window();
        let (s2, _t2, _srv2) = s.create_mapped_window();
        let qh = s.qh();
        let mgr = s.client.commit_timing_mgr.clone().expect("mgr");
        let timer1 = mgr.get_timer(&s1, &qh, ());
        let timer2 = mgr.get_timer(&s2, &qh, ());
        let buf1 = s.make_buffer();
        let buf2 = s.make_buffer();
        let now_clock = current_clock_duration(s.state.presentation_clock_id());

        let (hi1, lo1, ns1) = split_clock_wire(now_clock + Duration::from_millis(20));
        timer1.set_timestamp(hi1, lo1, ns1);
        commit_new_buffer(&s1, &buf1);
        let (hi2, lo2, ns2) = split_clock_wire(now_clock + Duration::from_secs(60));
        timer2.set_timestamp(hi2, lo2, ns2);
        commit_new_buffer(&s2, &buf2);
        assert!(s.pump().is_none());
        assert_eq!(s.state.frame_pacing.tracked_timer_surface_count(), 2);

        let dh = s.display.handle();
        let cutoff = now_clock + Duration::from_millis(50);
        s.state
            .poll_frame_pacing_with_cutoff(Instant::now(), cutoff, true, |_| cutoff, &dh);
        assert_eq!(s.state.frame_pacing.pending_timer_count(), 1);
        assert_eq!(s.state.frame_pacing.tracked_timer_surface_count(), 1);

        s2.destroy();
        assert!(s.pump().is_none());
        assert!(s.state.frame_pacing.has_pending_cleared_clients());
        s.state.flush_pending_frame_pacing_blocker_cleared(&dh);
        assert!(!s.state.frame_pacing.has_pending_cleared_clients());
    }
}

#[test]
fn blocked_unmap_set_barrier_wakes_queued_wait_barrier() {
    let mut s = PacingSession::new("fifo-unmap-set-wait", ClientState::default());
    let (surface, _toplevel, server_surface) = s.create_mapped_window();
    let qh = s.qh();
    let fifo = s
        .client
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surface, &qh, ());
    let buf2 = s.make_buffer();
    let srv_id = server_surface.id();

    let acq = smithay::wayland::compositor::Barrier::new(false);
    smithay::wayland::compositor::add_blocker(&server_surface, acq.clone());
    fifo.set_barrier();
    surface.attach(None, 0, 0);
    surface.commit();
    fifo.wait_barrier();
    commit_new_buffer(&surface, &buf2);
    assert!(s.pump().is_none());

    let dh = s.display.handle();
    acq.signal();
    if let Some(cli) = server_surface.client()
        && let Some(cs) = cli.get_data::<ClientState>()
    {
        cs.compositor_state.blocker_cleared(&mut s.state, &dh);
    }
    assert!(s.state.frame_pacing.has_pending_cleared_clients());
    s.state.flush_pending_frame_pacing_blocker_cleared(&dh);
    assert!(s.pump().is_none());
    let remapped = s
        .state
        .windows
        .values()
        .any(|w| w.wl_surface().is_some_and(|ws| ws.id() == srv_id));
    assert!(remapped, "queued wait_barrier commit must not strand");
    assert_eq!(s.state.frame_pacing.active_fifo_count(), 0);
}
