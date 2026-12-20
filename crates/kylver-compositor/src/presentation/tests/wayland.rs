// SPDX-License-Identifier: MIT

use super::super::{
    CLOCK_MONOTONIC_ID, PendingPresentationFeedbacks, compute_presentation_refresh,
    mode_frame_interval, surface_content_type, surface_presentation_hint, surface_wants_async_flip,
};
use super::{
    PresentationTestClient, PresentedEvent, client_content_type, client_tearing,
    wp_tearing_control_manager_v1,
};
use crate::state::{ClientState, KylverState};
use kylver_core::{Action, Size};
use smithay::reexports::wayland_protocols::wp::{
    content_type::v1::server::wp_content_type_v1,
    presentation_time::server::wp_presentation_feedback,
    tearing_control::v1::server::wp_tearing_control_v1::PresentationHint,
};
use smithay::reexports::wayland_server::Display;
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};
use wayland_client::{Connection, EventQueue};

struct ClientTransport {
    queue: EventQueue<PresentationTestClient>,
    conn: Connection,
}

impl ClientTransport {
    fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client: &mut PresentationTestClient,
    ) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(client);
        }
    }
}

fn setup_headless_client() -> (
    Display<KylverState>,
    KylverState,
    ClientTransport,
    PresentationTestClient,
) {
    let mut display: Display<KylverState> = Display::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-presentation-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");

    let conn = Connection::from_socket(client_sock).expect("connect client");
    let queue = conn.new_event_queue::<PresentationTestClient>();
    let qh = queue.handle();
    let mut client = PresentationTestClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    let mut transport = ClientTransport { queue, conn };
    transport.pump(&mut display, &mut state, &mut client);
    (display, state, transport, client)
}

fn check_locked_content_type(state: &mut KylverState, output_id: kylver_core::OutputId) {
    // Lockscreen censoring: while locked, content type helpers return Type::None.
    state.dispatch(Action::LockSession);
    assert_eq!(
        state.active_fullscreen_content_type(output_id),
        wp_content_type_v1::Type::None
    );
    assert_eq!(
        state.active_output_content_type(output_id),
        wp_content_type_v1::Type::None
    );
    state.dispatch(Action::SessionUnlocked);
}

fn check_async_presentation(client: &PresentationTestClient) {
    assert_eq!(client.sync_output_count, 1);
    assert_eq!(client.presented_events.len(), 1);
    let expected_flags: u32 = (wp_presentation_feedback::Kind::HwClock
        | wp_presentation_feedback::Kind::HwCompletion
        | wp_presentation_feedback::Kind::ZeroCopy)
        .into();
    assert_eq!(
        client.presented_events[0],
        PresentedEvent {
            tv_sec: 42,
            tv_nsec: 500_000,
            refresh: 6_944_444,
            seq: 77,
            flags: expected_flags,
        }
    );
}

#[test]
fn headless_wayland_tearing_control_double_buffering_destroy_reattach_and_duplicate_error() {
    let (mut display, mut state, mut transport, mut client) = setup_headless_client();
    let qh = transport.queue.handle();

    let (compositor, wm_base) = client.window_globals();
    let tearing_mgr = client
        .tearing_mgr
        .clone()
        .expect("wp_tearing_control_manager_v1 bound");

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    let win_id = *state.windows.keys().next().expect("window registered");
    let server_surface = state
        .windows
        .get(&win_id)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");

    // Default hint is Vsync.
    assert_eq!(
        surface_presentation_hint(&server_surface),
        PresentationHint::Vsync
    );
    assert!(!surface_wants_async_flip(&server_surface));

    // set_presentation_hint(Async) is double-buffered: must NOT apply before wl_surface::commit.
    let tc1 = tearing_mgr.get_tearing_control(&surface, &qh, ());
    tc1.set_presentation_hint(client_tearing::PresentationHint::Async);
    transport.pump(&mut display, &mut state, &mut client);
    assert!(
        !surface_wants_async_flip(&server_surface),
        "presentation hint must wait for wl_surface::commit"
    );

    // Commit activates Async hint atomically.
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert_eq!(
        surface_presentation_hint(&server_surface),
        PresentationHint::Async
    );
    assert!(surface_wants_async_flip(&server_surface));

    // Destroying tc1 clears attachment flag and stages Vsync revert for next commit.
    tc1.destroy();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(
        surface_wants_async_flip(&server_surface),
        "destroy revert to Vsync must wait for wl_surface::commit"
    );
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(!surface_wants_async_flip(&server_surface));

    // Re-attaching a new wp_tearing_control_v1 after destroying tc1 must succeed cleanly!
    let tc2 = tearing_mgr.get_tearing_control(&surface, &qh, ());
    tc2.set_presentation_hint(client_tearing::PresentationHint::Async);
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(surface_wants_async_flip(&server_surface));
    assert!(transport.conn.protocol_error().is_none());

    // Creating a second wp_tearing_control_v1 while tc2 is alive must raise TearingControlExists.
    let _tc_dup = tearing_mgr.get_tearing_control(&surface, &qh, ());
    transport.pump(&mut display, &mut state, &mut client);
    let proto_err = transport
        .conn
        .protocol_error()
        .expect("duplicate wp_tearing_control_v1 must trigger protocol error");
    assert_eq!(
        proto_err.code,
        wp_tearing_control_manager_v1::Error::TearingControlExists as u32
    );
    assert_eq!(proto_err.object_interface, "wp_tearing_control_manager_v1");
}

#[test]
fn headless_wayland_content_type_double_buffering_and_active_fullscreen_helper() {
    let (mut display, mut state, mut transport, mut client) = setup_headless_client();
    let qh = transport.queue.handle();

    let (compositor, wm_base) = client.window_globals();
    let ct_mgr = client.content_type_manager();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    let win_id = *state.windows.keys().next().expect("window registered");
    let output_id = state.core.focused_output();
    let server_surface = state
        .windows
        .get(&win_id)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");

    assert_eq!(
        surface_content_type(&server_surface),
        wp_content_type_v1::Type::None
    );

    let ct = ct_mgr.get_surface_content_type(&surface, &qh, ());
    ct.set_content_type(client_content_type::Type::Game);
    transport.pump(&mut display, &mut state, &mut client);
    // Double-buffered: not active until commit.
    assert_eq!(
        surface_content_type(&server_surface),
        wp_content_type_v1::Type::None
    );

    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert_eq!(
        surface_content_type(&server_surface),
        wp_content_type_v1::Type::Game
    );
    assert_eq!(
        state.active_output_content_type(output_id),
        wp_content_type_v1::Type::Game
    );
    // Not fullscreen yet -> active_fullscreen_content_type returns None.
    assert_eq!(
        state.active_fullscreen_content_type(output_id),
        wp_content_type_v1::Type::None
    );

    // Toggle fullscreen -> active_fullscreen_content_type returns Game.
    state.dispatch(Action::ToggleFullscreen);
    assert_eq!(
        state.active_fullscreen_content_type(output_id),
        wp_content_type_v1::Type::Game
    );

    // Update to Video and verify.
    ct.set_content_type(client_content_type::Type::Video);
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert_eq!(
        state.active_fullscreen_content_type(output_id),
        wp_content_type_v1::Type::Video
    );

    check_locked_content_type(&mut state, output_id);

    // Destroy reverts content type to None on next commit.
    ct.destroy();
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert_eq!(
        surface_content_type(&server_surface),
        wp_content_type_v1::Type::None
    );
}

#[test]
fn headless_wayland_presentation_feedback_delivery_discard_and_lockscreen_censoring() {
    let (mut display, mut state, mut transport, mut client) = setup_headless_client();
    let qh = transport.queue.handle();

    assert_eq!(
        client.clock_id,
        Some(CLOCK_MONOTONIC_ID),
        "wp_presentation must advertise CLOCK_MONOTONIC by default"
    );

    let (compositor, wm_base) = client.window_globals();
    let presentation = client.presentation();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    let output_id = state.core.focused_output();
    let wl_output = state
        .outputs
        .get(output_id)
        .expect("primary output")
        .wl_output
        .clone();

    // 1. Request presentation feedback and commit; deliver on simulated VBlank with Direct
    //    Scanout + async flip flags.
    let _fb1 = presentation.feedback(&surface, &qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    let batch =
        PendingPresentationFeedbacks::collect_for_output(&state, output_id, None, true, true, true);
    assert_eq!(batch.len(), 1);
    assert!(batch.was_direct_scanout());
    assert!(batch.was_async_flip());

    let interval = mode_frame_interval(144_000);
    let delivered = batch.deliver(
        &wl_output,
        Duration::new(42, 500_000),
        compute_presentation_refresh(interval, false),
        77,
        true,
    );
    assert_eq!(delivered, 1);
    transport.pump(&mut display, &mut state, &mut client);

    check_async_presentation(&client);

    // 2. Drop-on-discard lifecycle: queued feedbacks dropped without deliver() emit Discarded.
    let _fb2 = presentation.feedback(&surface, &qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    let dropped_batch = PendingPresentationFeedbacks::collect_visible(&state, false, false);
    assert_eq!(dropped_batch.len(), 1);
    drop(dropped_batch);
    transport.pump(&mut display, &mut state, &mut client);
    assert_eq!(client.discarded_count, 1);

    // 3. Lockscreen censoring: while locked, pre-lock client surface feedbacks must NOT be
    //    drained or presented!
    let _fb3 = presentation.feedback(&surface, &qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    state.dispatch(Action::LockSession);
    let locked_batch = PendingPresentationFeedbacks::collect_for_output(
        &state, output_id, None, true, false, false,
    );
    assert!(
        locked_batch.is_empty(),
        "pre-lock surface feedbacks must not be drained while session is locked"
    );
    let locked_visible = PendingPresentationFeedbacks::collect_visible(&state, false, false);
    assert!(
        locked_visible.is_empty(),
        "collect_visible must not drain pre-lock surfaces while session is locked"
    );
}

#[test]
fn bufferless_presentation_feedback_and_content_type_commits_mark_needs_redraw() {
    let (mut display, mut state, mut transport, mut client) = setup_headless_client();
    let qh = transport.queue.handle();

    let (compositor, wm_base) = client.window_globals();
    let presentation = client.presentation();
    let ct_mgr = client.content_type_manager();

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let _toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);

    // Baseline: an empty commit with no buffer, feedback, or content-type change stays idle.
    state.needs_redraw = false;
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(
        !state.needs_redraw,
        "pure no-op commit without feedback or state change must not force redraw"
    );

    // 1. Bufferless wp_presentation::feedback commit MUST wake needs_redraw.
    state.needs_redraw = false;
    let _fb = presentation.feedback(&surface, &qh, ());
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(
        state.needs_redraw,
        "bufferless wp_presentation::feedback commit must set needs_redraw = true"
    );
    // Drain feedback cleanly before next step.
    let drained = PendingPresentationFeedbacks::collect_visible(&state, false, false);
    assert_eq!(drained.len(), 1);
    drop(drained);

    // 2. Bufferless wp_content_type_v1::set_content_type change MUST wake needs_redraw.
    let ct = ct_mgr.get_surface_content_type(&surface, &qh, ());
    state.needs_redraw = false;
    ct.set_content_type(client_content_type::Type::Game);
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(
        state.needs_redraw,
        "bufferless wp_content_type_v1 change commit must set needs_redraw = true"
    );

    // 3. Re-committing the exact same content type without a new buffer stays idle.
    state.needs_redraw = false;
    ct.set_content_type(client_content_type::Type::Game);
    surface.commit();
    transport.pump(&mut display, &mut state, &mut client);
    assert!(
        !state.needs_redraw,
        "unchanged wp_content_type_v1 commit without a new buffer must not force redraw"
    );

    // 4. Verify last_output_vblanks record & clear lifecycle.
    let output_id = state.core.focused_output();
    state.record_output_vblank(output_id, Duration::from_secs(10), 123);
    assert!(state.last_output_vblank(output_id).is_some());
    state.clear_output_vblank(output_id);
    assert!(state.last_output_vblank(output_id).is_none());
}
