// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use super::*;
use kylver_protocol::{
    desktop_widgets::{
        DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision, DesktopTrackRecord,
        DesktopWidgetRecord, MeshPointWire, TrackEasingWire, TrackKindWire, TrackPropertyKind,
        WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect, encode_scene_revision,
    },
    shm_ring::{RingLayout, RingRegionSpec, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            Edge as ClientEdge, KeyboardInteractivity as ClientKb, PanelLayer as ClientLayer,
            PanelRole as ClientRole,
        },
        kylver_shell_panel_v1::{Event as ClientPanelEvent, KylverShellPanelV1 as ClientPanel},
    },
};
use wayland_client::protocol::{wl_compositor::WlCompositor, wl_surface::WlSurface};

#[derive(Default)]
struct DesktopClient {
    bind_version: u32,
    compositor: Option<WlCompositor>,
    manager: Option<ClientManager>,
    surface: Option<WlSurface>,
    panel: Option<ClientPanel>,
    capabilities: Vec<(u32, u32, u32, u32, u32)>,
    frame_dones: Vec<(u32, u32)>,
    visibility: Vec<(String, u32, u32, u32, bool)>,
    frame_samples: Vec<(String, u32, u32, u32)>,
    presented: Vec<(u32, u32, u32, u32)>,
    rejected: Vec<(u32, u32, u32, String)>,
}

delegate_dispatch!(DesktopClient: [wl_registry::WlRegistry: ()] => TestDispatch);
impl HandleEvent<wl_registry::WlRegistry> for DesktopClient {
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
                    self.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.manager = Some(registry.bind::<ClientManager, _, _>(
                        name,
                        version.min(self.bind_version),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

delegate_dispatch!(DesktopClient: [WlCompositor: ()] => TestDispatch);
impl HandleEvent<WlCompositor> for DesktopClient {
    fn handle(
        &mut self,
        _: wayland_client::protocol::wl_compositor::Event,
        (): &(),
        _: (&WlCompositor, &QueueHandle<Self>),
    ) {
    }
}

delegate_dispatch!(DesktopClient: [WlSurface: ()] => TestDispatch);
impl HandleEvent<WlSurface> for DesktopClient {
    fn handle(
        &mut self,
        _: wayland_client::protocol::wl_surface::Event,
        (): &(),
        _: (&WlSurface, &QueueHandle<Self>),
    ) {
    }
}

delegate_dispatch!(DesktopClient: [ClientManager: ()] => TestDispatch);
impl HandleEvent<ClientManager> for DesktopClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        if let ClientManagerEvent::DesktopCapabilities {
            feature_bits,
            max_widgets,
            max_meshes,
            max_tracks,
            max_payload_bytes,
        } = event
        {
            self.capabilities.push((
                feature_bits,
                max_widgets,
                max_meshes,
                max_tracks,
                max_payload_bytes,
            ));
        }
    }
}

delegate_dispatch!(DesktopClient: [ClientPanel: ()] => TestDispatch);
impl HandleEvent<ClientPanel> for DesktopClient {
    fn handle(&mut self, event: ClientPanelEvent, (): &(), _: (&ClientPanel, &QueueHandle<Self>)) {
        match event {
            ClientPanelEvent::FrameDone {
                slot_idx,
                frame_seq,
            } => self.frame_dones.push((slot_idx, frame_seq)),
            ClientPanelEvent::DesktopVisibility {
                output_name,
                generation,
                visible_mask_lo,
                visible_mask_hi,
                fully_occluded,
            } => self.visibility.push((
                output_name,
                generation,
                visible_mask_lo,
                visible_mask_hi,
                fully_occluded != 0,
            )),
            ClientPanelEvent::DesktopFrameSample {
                output_name,
                generation,
                now_ms,
                dt_ms,
            } => self
                .frame_samples
                .push((output_name, generation, now_ms, dt_ms)),
            ClientPanelEvent::DesktopPresented {
                scene_seq,
                generation,
                completed_tracks_mask_lo,
                completed_tracks_mask_hi,
            } => self.presented.push((
                scene_seq,
                generation,
                completed_tracks_mask_lo,
                completed_tracks_mask_hi,
            )),
            ClientPanelEvent::DesktopRejected {
                scene_seq,
                generation,
                record_index,
                reason,
            } => self
                .rejected
                .push((scene_seq, generation, record_index, reason)),
            _ => {}
        }
    }
}

fn pt(pos: [f32; 2], rgb: [f32; 3]) -> MeshPointWire {
    MeshPointWire {
        x: pos[0],
        y: pos[1],
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a: 1.0,
    }
}

fn sample_desktop_scene(scene_seq: u64, generation: u64, private: bool) -> DesktopSceneRevision {
    let rect = WireRect::new(20.0, 30.0, 200.0, 200.0);
    let flags = WIDGET_FLAG_VISIBLE | if private { WIDGET_FLAG_PRIVATE } else { 0 };
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq,
            generation,
            resource_epoch: 1,
            widget_count: 1,
            mesh_count: 1,
            track_count: 1,
            draw_range_count: 0,
        },
        widgets: vec![DesktopWidgetRecord {
            placement_slot: 0,
            placement_id_hash: 7,
            bounds: rect,
            z_order: 0,
            opacity: 1.0,
            flags,
            draw_range_start: 0,
            draw_range_len: 0,
            clip_depth: 0,
        }],
        meshes: vec![DesktopMeshRecord {
            widget_slot: 0,
            mesh_index: 0,
            rows: 2,
            cols: 2,
            bounds: rect,
            clip_rect: rect,
            clip_radius: 0.0,
            opacity: 1.0,
            points: vec![
                pt([0.0, 0.0], [0.1, 0.2, 0.8]),
                pt([1.0, 0.0], [0.8, 0.2, 0.8]),
                pt([0.0, 1.0], [0.1, 0.9, 0.5]),
                pt([1.0, 1.0], [0.9, 0.7, 0.2]),
            ],
        }],
        tracks: vec![DesktopTrackRecord {
            widget_slot: 0,
            node_key_hash: 11,
            property_kind: TrackPropertyKind::Opacity,
            track_kind: TrackKindWire::Tween,
            start_ms: 100,
            duration_ms: 1000,
            easing: TrackEasingWire::Linear,
            flags: 0,
            rest_value: 1.0,
            from_value: 0.0,
            target_value: 1.0,
            keyframes: Vec::new(),
        }],
        draw_ranges: Vec::new(),
    }
}

fn setup_desktop_session(
    bind_version: u32,
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    wayland_client::EventQueue<DesktopClient>,
    DesktopClient,
) {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-desktop-protocol-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let (srv, cli) = UnixStream::pair().expect("pair");
    let _h = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<DesktopClient>();
    let qh = queue.handle();
    let mut client = DesktopClient {
        bind_version,
        ..DesktopClient::default()
    };
    let _reg = conn.display().get_registry(&qh, ());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    (display, state, conn, queue, client)
}

fn mount_desktop_panel_and_commits(
    queue: &wayland_client::EventQueue<DesktopClient>,
    client: &mut DesktopClient,
) {
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("compositor");
    let mgr = client.manager.clone().expect("manager");
    let surface = comp.create_surface(&qh, ());
    let panel = mgr.create_panel(
        &surface,
        None,
        ClientRole::Desktop,
        ClientLayer::Overlay,
        "desktop-widgets".to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(0, 0, 1280, 720);
    panel.set_exclusive_zone(ClientEdge::Top, 48);
    panel.set_keyboard_interactivity(ClientKb::Exclusive);
    panel.set_visible(1);
    panel.set_desktop_frame_subscription(1, 60);
    client.surface = Some(surface);
    client.panel = Some(panel.clone());

    let layout = RingLayout::from_region_spec(RingRegionSpec {
        max_instances: 16,
        atlas_width: 64,
        atlas_max_height: 64,
        image_region_bytes: 0,
        desktop_region_bytes: 16_384,
    })
    .expect("v3 layout");
    let writer = ShmRingWriter::create("dw989-test-ring", layout).expect("ring");
    let fd = writer.try_clone_fd().expect("clone fd");
    panel.attach_ring(fd.as_fd(), writer.byte_size_u32());

    let good = encode_scene_revision(&sample_desktop_scene(1, 5, true)).expect("encode good");
    writer
        .write_slot_desktop_payload(0, 0, &good)
        .expect("write good");
    panel.commit_desktop_scene(0, 1, 1, 5, 1, 0, good.len() as u32, 0, 0, 0, 64, 64);

    writer
        .write_slot_desktop_payload(1, 0, &good)
        .expect("write mismatched");
    panel.commit_desktop_scene(1, 2, 99, 5, 1, 0, good.len() as u32, 0, 0, 0, 64, 64);
}

fn assert_desktop_role_invariants(
    state: &KylverState,
    client: &DesktopClient,
) -> (kylver_gpu::PanelId, String) {
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == "desktop-widgets")
        .expect("desktop panel");
    assert_eq!(
        rec.layer,
        kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer::Bottom
    );
    assert_eq!(rec.exclusive_size, 0);
    assert_eq!(
        rec.keyboard_interactivity,
        kylver_protocol::wayland::server::kylver_shell_manager_v1::KeyboardInteractivity::None
    );
    assert!(!crate::state::shell_panel_contains_input_point(
        rec, 50.0, 50.0
    ));
    assert!(rec.desktop.as_ref().expect("desktop").atlas_resync_pending);
    assert!(rec.desktop.as_ref().expect("desktop").has_private_widgets());
    assert!(!state.shell.any_wants_next_frame());
    assert_eq!(
        rec.desktop
            .as_ref()
            .and_then(|d| d.frame_subscription)
            .map(|s| s.max_hz),
        Some(crate::shell_protocol::DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ)
    );
    assert_eq!(client.frame_dones.len(), 2);
    assert_eq!(client.rejected.len(), 1);
    assert_eq!(client.rejected[0].0, 99);
    (rec.id, rec.output_name.clone().expect("output name"))
}

fn run_visibility_and_pacing_checks(
    state: &mut KylverState,
    panel_id: kylver_gpu::PanelId,
    out_name: &str,
) {
    let report = crate::shell_protocol::DesktopVisibilityReport {
        panel_id,
        output_name: out_name,
        generation: 5,
        visible_mask: 0b1,
        fully_occluded: false,
    };
    state.shell.emit_desktop_visibility(report);
    state.shell.emit_desktop_visibility(report);

    let active =
        state
            .shell
            .sample_desktop_tracks_for_output(crate::shell_protocol::DesktopSampleRequest {
                output_name: out_name,
                now_ms: 500,
                suppressed: false,
                reduced_motion: false,
            });
    assert!(active.needs_redraw);
    assert!(!active.damage_rects.is_empty());

    let suppressed =
        state
            .shell
            .sample_desktop_tracks_for_output(crate::shell_protocol::DesktopSampleRequest {
                output_name: out_name,
                now_ms: 700,
                suppressed: true,
                reduced_motion: false,
            });
    assert!(!suppressed.needs_redraw);

    let finished =
        state
            .shell
            .sample_desktop_tracks_for_output(crate::shell_protocol::DesktopSampleRequest {
                output_name: out_name,
                now_ms: 1200,
                suppressed: false,
                reduced_motion: false,
            });
    assert!(finished.needs_redraw);

    let settled =
        state
            .shell
            .sample_desktop_tracks_for_output(crate::shell_protocol::DesktopSampleRequest {
                output_name: out_name,
                now_ms: 1300,
                suppressed: false,
                reduced_motion: false,
            });
    assert!(!settled.needs_redraw);
}

#[test]
fn desktop_capabilities_negotiated_only_for_v22_clients() {
    let (_d21, _s21, _c21, _q21, cli21) = setup_desktop_session(21);
    assert!(cli21.capabilities.is_empty());

    let (_d22, _s22, _c22, _q22, cli22) = setup_desktop_session(22);
    assert_eq!(cli22.capabilities.len(), 1);
    let expected = crate::shell_protocol::default_desktop_capabilities();
    assert_eq!(
        cli22.capabilities[0],
        (
            expected.feature_bits,
            expected.max_widgets,
            expected.max_meshes,
            expected.max_tracks,
            expected.max_payload_bytes,
        )
    );
}

#[test]
fn desktop_panel_commit_validation_pacing_visibility_and_lock_clearing() {
    let (mut display, mut state, conn, mut queue, mut client) = setup_desktop_session(22);
    mount_desktop_panel_and_commits(&queue, &mut client);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        6,
    );
    let (panel_id, out_name) = assert_desktop_role_invariants(&state, &client);
    run_visibility_and_pacing_checks(&mut state, panel_id, &out_name);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.visibility.len(), 1);
    assert!(client.presented.iter().any(|p| p.2 == 1));
    assert_eq!(client.frame_samples.len(), 3);

    state.shell.broadcast_lock_state_changed(true, true);
    let rec_after_lock = state
        .shell
        .panels()
        .find(|p| p.panel_key == "desktop-widgets")
        .expect("desktop panel");
    let after_desktop = rec_after_lock.desktop.as_ref().expect("desktop");
    assert!(!after_desktop.has_private_widgets());
    assert!(after_desktop.clear_backing_pending);
    assert!(!after_desktop.needs_render);
    assert!(after_desktop.last_presented_scene_seq.is_none());
    assert_eq!(after_desktop.last_emitted_completed_mask, 0);
    assert!(after_desktop.last_visibility_key.is_none());

    // Post-unlock visibility report with the same mask must emit again.
    let vis_before = client.visibility.len();
    state.shell.broadcast_lock_state_changed(false, false);
    state
        .shell
        .emit_desktop_visibility(crate::shell_protocol::DesktopVisibilityReport {
            panel_id,
            output_name: &out_name,
            generation: 5,
            visible_mask: 0b1,
            fully_occluded: false,
        });
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.visibility.len(), vis_before + 1);
}

#[test]
fn desktop_commit_during_lock_is_rejected_without_retaining_scene() {
    let (mut display, mut state, conn, mut queue, mut client) = setup_desktop_session(22);
    state.dispatch(kylver_core::Action::LockSession);
    assert!(state.core.is_locked());
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("compositor");
    let mgr = client.manager.clone().expect("manager");
    let surface = comp.create_surface(&qh, ());
    let panel = mgr.create_panel(
        &surface,
        None,
        ClientRole::Desktop,
        ClientLayer::Bottom,
        "locked-desktop".to_owned(),
        &qh,
        (),
    );
    let layout = RingLayout::from_region_spec(RingRegionSpec {
        max_instances: 8,
        atlas_width: 32,
        atlas_max_height: 32,
        image_region_bytes: 0,
        desktop_region_bytes: 8192,
    })
    .expect("v3 layout");
    let writer = ShmRingWriter::create("dw989-lock-ring", layout).expect("ring");
    let fd = writer.try_clone_fd().expect("clone fd");
    panel.attach_ring(fd.as_fd(), writer.byte_size_u32());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let payload = encode_scene_revision(&sample_desktop_scene(1, 1, true)).expect("encode");
    writer
        .write_slot_desktop_payload(0, 0, &payload)
        .expect("write");
    state.needs_redraw = false;
    panel.set_desktop_frame_subscription(1, 30);
    panel.commit_desktop_scene(0, 1, 1, 1, 1, 0, payload.len() as u32, 0, 0, 0, 32, 32);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == "locked-desktop")
        .expect("panel");
    assert!(
        rec.desktop
            .as_ref()
            .and_then(|d| d.retained.as_ref())
            .is_none()
    );
    assert!(
        rec.desktop
            .as_ref()
            .and_then(|d| d.frame_subscription)
            .is_none()
    );
    assert_eq!(client.rejected.len(), 1);
    assert!(client.presented.is_empty());
    assert_eq!(client.frame_dones.len(), 1);
    assert!(!state.needs_redraw);
}

#[test]
fn session_lock_acks_pending_and_superseded_desktop_commits() {
    let (mut display, mut state, conn, mut queue, mut client) = setup_desktop_session(22);
    state.track_renderer_buffers = true;
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("compositor");
    let mgr = client.manager.clone().expect("manager");
    let surface = comp.create_surface(&qh, ());
    let panel = mgr.create_panel(
        &surface,
        None,
        ClientRole::Desktop,
        ClientLayer::Bottom,
        "lock-ack-desktop".to_owned(),
        &qh,
        (),
    );
    let layout = RingLayout::from_region_spec(RingRegionSpec {
        max_instances: 8,
        atlas_width: 32,
        atlas_max_height: 32,
        image_region_bytes: 0,
        desktop_region_bytes: 8192,
    })
    .expect("v3 layout");
    let writer = ShmRingWriter::create("dw989-lock-ack-ring", layout).expect("ring");
    let fd = writer.try_clone_fd().expect("clone fd");
    panel.attach_ring(fd.as_fd(), writer.byte_size_u32());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let payload = encode_scene_revision(&sample_desktop_scene(1, 1, false)).expect("encode");
    let payload2 = encode_scene_revision(&sample_desktop_scene(2, 1, false)).expect("encode 2");
    writer
        .write_slot_desktop_payload(0, 0, &payload)
        .expect("write 0");
    writer
        .write_slot_desktop_payload(1, 0, &payload2)
        .expect("write 1");
    panel.commit_desktop_scene(0, 1, 1, 1, 1, 0, payload.len() as u32, 0, 0, 1, 32, 32);
    panel.commit_desktop_scene(1, 2, 2, 1, 1, 0, payload2.len() as u32, 0, 1, 2, 32, 32);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(client.frame_dones.is_empty());

    state.dispatch(kylver_core::Action::LockSession);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.frame_dones, vec![(0, 1), (1, 2)]);
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == "lock-ack-desktop")
        .expect("panel");
    assert!(rec.pending_commit.is_none());
    assert!(rec.superseded_atlas_commits.is_empty());
}
