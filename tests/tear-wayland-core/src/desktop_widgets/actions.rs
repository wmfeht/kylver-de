// SPDX-License-Identifier: MIT

use kylver_compositor::shell_protocol::{
    DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ, DesktopSampleRequest, DesktopVisibilityReport,
};
use kylver_core::Action;
use kylver_protocol::desktop_widgets::encode_scene_revision;
use kylver_protocol::shm_ring::{RING_VERSION_DESKTOP, RingHeader, ShmRingError};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    Edge as ClientEdge, KeyboardInteractivity as ClientKb, PanelLayer as ClientLayer,
    PanelRole as ClientRole,
};
use tear_host::Failure;

use super::client::{
    ConnectedDesktopClient, TrackedDesktopPanel, attach_writer_to_panel, make_ring, sample_scene,
};
use super::{
    DesktopAction, DesktopWidgetsApp, InputRegionMode, LayerChoice, MalformedKind, RingKind,
};

fn to_client_layer(choice: LayerChoice) -> ClientLayer {
    match choice {
        LayerChoice::Background => ClientLayer::Background,
        LayerChoice::Bottom => ClientLayer::Bottom,
        LayerChoice::Bar => ClientLayer::Bar,
        LayerChoice::Top => ClientLayer::Top,
        LayerChoice::Overlay => ClientLayer::Overlay,
    }
}

pub fn execute_action(app: &mut DesktopWidgetsApp, action: DesktopAction) -> Result<(), Failure> {
    app.expect_no_redraw_after_locked_commit = false;
    app.expected_presented_unchanged = None;
    app.expect_cleared_dedup_keys = false;
    match action {
        DesktopAction::ConnectShell { version } => connect_shell(app, version),
        DesktopAction::DisconnectShell => disconnect_shell(app),
        DesktopAction::CreateDesktopPanel { layer } => create_panel(app, true, layer),
        DesktopAction::CreateNonDesktopPanel => create_panel(app, false, LayerChoice::Top),
        DesktopAction::SetInputRegion { mode } => set_input_region(app, mode),
        DesktopAction::AttachRing { kind } => attach_ring(app, kind),
        DesktopAction::CommitValidScene {
            private,
            track_buffers,
        } => commit_valid_scene(app, private, track_buffers),
        DesktopAction::CommitMalformed { kind } => commit_malformed(app, kind),
        DesktopAction::SetFrameSubscription { enabled, max_hz } => {
            set_frame_subscription(app, enabled, max_hz)
        }
        DesktopAction::EmitVisibility {
            visible_mask,
            fully_occluded,
        } => emit_visibility(app, visible_mask, fully_occluded),
        DesktopAction::SampleTracks {
            dt_ms,
            suppressed,
            reduced_motion,
        } => sample_tracks(app, dt_ms, suppressed, reduced_motion),
        DesktopAction::LockSession => lock_session(app),
        DesktopAction::UnlockSession => unlock_session(app),
        DesktopAction::ProbeGpuReset => probe_gpu_reset(app),
        DesktopAction::ProbeRingHeaderValidation => probe_ring_headers(app),
    }
    .map(|()| {
        app.pump_all();
        reconcile_frame_dones(app);
        probe_click_through(app);
    })
}

fn connect_shell(app: &mut DesktopWidgetsApp, version: u32) -> Result<(), Failure> {
    disconnect_shell(app)?;
    app.shell = Some(ConnectedDesktopClient::connect(&mut app.display, version)?);
    app.bind_version = version;
    Ok(())
}

fn disconnect_shell(app: &mut DesktopWidgetsApp) -> Result<(), Failure> {
    if let Some(mut cli) = app.shell.take() {
        for p in cli.panels.drain(..) {
            p.destroy();
        }
        drop(cli);
        app.pump_all();
    }
    app.last_panel_id = None;
    app.expected_presented_unchanged = None;
    Ok(())
}

fn create_panel(
    app: &mut DesktopWidgetsApp,
    is_desktop: bool,
    layer: LayerChoice,
) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if is_desktop && shell.data.bind_version < 22 {
        return Ok(());
    }
    let Some((comp, mgr)) = shell
        .data
        .compositor
        .clone()
        .zip(shell.data.shell_mgr.clone())
    else {
        return Ok(());
    };
    let tracked = init_tracked_panel(shell, &comp, &mgr, (is_desktop, layer));
    shell.panels.push(tracked);
    Ok(())
}

fn init_tracked_panel(
    shell: &mut ConnectedDesktopClient,
    comp: &wayland_client::protocol::wl_compositor::WlCompositor,
    mgr: &kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
    (is_desktop, layer): (bool, LayerChoice),
) -> TrackedDesktopPanel {
    let tag = shell.alloc_tag();
    let surface = comp.create_surface(&shell.qh, ());
    let (role, prefix) = if is_desktop {
        (ClientRole::Desktop, "desktop")
    } else {
        (ClientRole::Panel, "regular")
    };
    let panel_key = format!("{prefix}-{tag}");
    let panel = mgr.create_panel(
        &surface,
        None,
        role,
        to_client_layer(layer),
        panel_key.clone(),
        &shell.qh,
        tag,
    );
    panel.set_geometry(0, 0, 1280, 720);
    if is_desktop {
        panel.set_exclusive_zone(ClientEdge::Top, 48);
        panel.set_keyboard_interactivity(ClientKb::Exclusive);
    }
    panel.set_visible(1);
    surface.commit();
    TrackedDesktopPanel {
        tag,
        panel_key,
        surface,
        panel,
        is_desktop_role: is_desktop,
        ring: None,
        ring_version: None,
        in_flight: Default::default(),
        frame_done_cursor: 0,
        next_frame_seq: 1,
        next_scene_seq: 1,
        generation: 5,
        last_valid_scene: None,
        input_region: InputRegionMode::Null,
        expect_atlas_resync: false,
        expect_clear_backing: false,
        expected_rejected: 0,
        expected_presented_min: 0,
        sub_max_hz: None,
    }
}

fn find_desktop_panel_idx(shell: &ConnectedDesktopClient) -> Option<usize> {
    shell.panels.iter().position(|p| p.is_desktop_role)
}

fn set_input_region(app: &mut DesktopWidgetsApp, mode: InputRegionMode) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    let Some(idx) = find_desktop_panel_idx(shell) else {
        return Ok(());
    };
    let Some(comp) = shell.data.compositor.clone() else {
        return Ok(());
    };
    let tracked = &mut shell.panels[idx];
    match mode {
        InputRegionMode::Null => {
            tracked.surface.set_input_region(None);
        }
        InputRegionMode::Empty => {
            let region = comp.create_region(&shell.qh, ());
            tracked.surface.set_input_region(Some(&region));
            region.destroy();
        }
        InputRegionMode::SubRect => {
            let region = comp.create_region(&shell.qh, ());
            region.add(40, 40, 200, 200);
            tracked.surface.set_input_region(Some(&region));
            region.destroy();
        }
    }
    tracked.surface.commit();
    tracked.input_region = mode;
    Ok(())
}

fn attach_ring(app: &mut DesktopWidgetsApp, kind: RingKind) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    let Some(idx) = find_desktop_panel_idx(shell) else {
        return Ok(());
    };
    let (writer, ver) = make_ring(kind)?;
    let tracked = &mut shell.panels[idx];
    attach_writer_to_panel(&tracked.panel, &writer)?;
    tracked.ring = Some(writer);
    tracked.ring_version = Some(ver);
    tracked.expect_atlas_resync = true;
    Ok(())
}

fn ensure_v3_ring(tracked: &mut TrackedDesktopPanel) -> Result<(), Failure> {
    if tracked.ring_version == Some(RING_VERSION_DESKTOP) {
        return Ok(());
    }
    let (writer, ver) = make_ring(RingKind::V3Desktop)?;
    attach_writer_to_panel(&tracked.panel, &writer)?;
    tracked.ring = Some(writer);
    tracked.ring_version = Some(ver);
    tracked.expect_atlas_resync = true;
    Ok(())
}

fn commit_valid_scene(
    app: &mut DesktopWidgetsApp,
    private: bool,
    track_buffers: bool,
) -> Result<(), Failure> {
    app.state.track_renderer_buffers = track_buffers;
    let locked = app.state.core.is_locked();
    if locked {
        app.state.needs_redraw = false;
    }
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    let Some(idx) = find_desktop_panel_idx(shell) else {
        return Ok(());
    };
    let tracked = &mut shell.panels[idx];
    let attached_now = tracked.ring_version != Some(RING_VERSION_DESKTOP);
    ensure_v3_ring(tracked)?;
    let Some(slot_idx) = tracked.pick_free_slot() else {
        return Ok(());
    };
    let frame_seq = tracked.next_frame_seq;
    tracked.next_frame_seq += 1;
    let scene_seq = tracked.next_scene_seq;
    tracked.next_scene_seq += 1;
    let generation = tracked.generation;

    let payload = encode_scene_revision(&sample_scene(scene_seq, generation, private))
        .map_err(|e| Failure::assert("encode-scene", format!("encode error: {e}")))?;
    tracked
        .ring
        .as_ref()
        .expect("v3 ring")
        .write_slot_desktop_payload(slot_idx as usize, 0, &payload)
        .map_err(|e| Failure::assert("write-payload", format!("write error: {e}")))?;
    tracked.record_commit(slot_idx, frame_seq);
    let presented_before = shell
        .data
        .panels
        .get(&tracked.tag)
        .map_or(0, |ev| ev.presented.len());
    tracked.panel.commit_desktop_scene(
        slot_idx,
        frame_seq,
        scene_seq as u32,
        generation as u32,
        1,
        0,
        payload.len() as u32,
        0,
        0,
        0,
        64,
        64,
    );
    if locked {
        tracked.expected_rejected += 1;
        // attach_ring itself marks needs_redraw = true; only check commit_desktop_scene when ring pre-existed.
        app.expect_no_redraw_after_locked_commit = !attached_now;
        app.expected_presented_unchanged = Some((tracked.tag, presented_before));
    } else {
        tracked.last_valid_scene = Some((scene_seq, generation, private));
        app.expect_no_redraw_after_locked_commit = false;
        app.expected_presented_unchanged = None;
        if !track_buffers {
            tracked.expected_presented_min += 1;
        }
    }
    Ok(())
}

fn commit_malformed(app: &mut DesktopWidgetsApp, kind: MalformedKind) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    let target_idx = match kind {
        MalformedKind::WrongRole => shell.panels.iter().position(|p| !p.is_desktop_role),
        _ => find_desktop_panel_idx(shell),
    };
    let Some(idx) = target_idx else {
        return Ok(());
    };
    let tracked = &mut shell.panels[idx];
    if kind != MalformedKind::WrongRole {
        ensure_v3_ring(tracked)?;
    }
    let Some(slot_idx) = tracked.pick_free_slot() else {
        return Ok(());
    };
    let frame_seq = tracked.next_frame_seq;
    tracked.next_frame_seq += 1;
    let scene_seq = tracked.next_scene_seq;
    tracked.next_scene_seq += 1;
    let generation = tracked.generation;

    let (meta_scene_seq, offset, len) =
        write_malformed_payload(tracked, kind, slot_idx, (scene_seq, generation))?;
    tracked.record_commit(slot_idx, frame_seq);
    tracked.panel.commit_desktop_scene(
        slot_idx,
        frame_seq,
        meta_scene_seq as u32,
        generation as u32,
        1,
        offset,
        len,
        0,
        0,
        0,
        64,
        64,
    );
    tracked.expected_rejected += 1;
    Ok(())
}

fn write_malformed_payload(
    tracked: &TrackedDesktopPanel,
    kind: MalformedKind,
    slot_idx: u32,
    ids: (u64, u64),
) -> Result<(u64, u32, u32), Failure> {
    let (scene_seq, generation) = ids;
    let Some(ring) = tracked.ring.as_ref() else {
        return Ok((scene_seq, 0, 16));
    };
    let (bytes, meta_seq, offset, len) = match kind {
        MalformedKind::HeaderMismatch => {
            let b = encode_scene_revision(&sample_scene(scene_seq, generation, false))
                .map_err(|e| Failure::assert("encode", format!("{e}")))?;
            (b, scene_seq + 99, 0, 0)
        }
        MalformedKind::TruncatedPayload => (vec![0xAA; 12], scene_seq, 0, 12),
        MalformedKind::OutOfBoundsPayload => (Vec::new(), scene_seq, 16_300, 512),
        MalformedKind::BadCrossWidgetRef => {
            let mut b = encode_scene_revision(&sample_scene(scene_seq, generation, false))
                .map_err(|e| Failure::assert("encode", format!("{e}")))?;
            // 16B wire header + 40B scene header + 47B widget record = offset 103 (mesh.widget_slot).
            b[103..105].copy_from_slice(&9_u16.to_le_bytes());
            (b, scene_seq, 0, 0)
        }
        MalformedKind::InvalidMeshFolded => {
            let mut b = encode_scene_revision(&sample_scene(scene_seq, generation, false))
                .map_err(|e| Failure::assert("encode", format!("{e}")))?;
            // 103 + 45B mesh header = offset 148 (mesh.points[0].x).
            b[148..152].copy_from_slice(&f32::NAN.to_le_bytes());
            (b, scene_seq, 0, 0)
        }
        MalformedKind::WrongRole => (Vec::new(), scene_seq, 0, 16),
    };
    let reported_len = if len > 0 { len } else { bytes.len() as u32 };
    if !bytes.is_empty() {
        ring.write_slot_desktop_payload(slot_idx as usize, 0, &bytes)
            .map_err(|e| Failure::assert("write-bad", format!("{e}")))?;
    }
    Ok((meta_seq, offset, reported_len))
}

fn set_frame_subscription(
    app: &mut DesktopWidgetsApp,
    enabled: bool,
    max_hz: u32,
) -> Result<(), Failure> {
    let locked = app.state.core.is_locked();
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    let Some(idx) = find_desktop_panel_idx(shell) else {
        return Ok(());
    };
    let tracked = &mut shell.panels[idx];
    tracked
        .panel
        .set_desktop_frame_subscription(u32::from(enabled), max_hz);
    if !enabled {
        tracked.sub_max_hz = None;
    } else if !locked {
        tracked.sub_max_hz = Some(max_hz.clamp(1, DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ));
    }
    Ok(())
}

fn emit_visibility(
    app: &mut DesktopWidgetsApp,
    visible_mask: u64,
    fully_occluded: bool,
) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_ref() else {
        return Ok(());
    };
    let Some(idx) = find_desktop_panel_idx(shell) else {
        return Ok(());
    };
    let key = shell.panels[idx].panel_key.clone();
    let generation = shell.panels[idx].generation;
    let Some(panel) = app.state.shell.panels().find(|p| p.panel_key == key) else {
        return Ok(());
    };
    let panel_id = panel.id;
    let Some(out_name) = panel.output_name.clone() else {
        return Ok(());
    };
    app.state
        .shell
        .emit_desktop_visibility(DesktopVisibilityReport {
            panel_id,
            output_name: &out_name,
            generation,
            visible_mask,
            fully_occluded,
        });
    Ok(())
}

fn sample_tracks(
    app: &mut DesktopWidgetsApp,
    dt_ms: u64,
    suppressed: bool,
    reduced_motion: bool,
) -> Result<(), Failure> {
    app.now_ms = app.now_ms.saturating_add(dt_ms);
    let out_name = app
        .state
        .shell
        .panels()
        .find(|p| p.panel_key.starts_with("desktop-"))
        .and_then(|p| p.output_name.clone());
    let Some(out_name) = out_name else {
        return Ok(());
    };
    let _summary = app
        .state
        .shell
        .sample_desktop_tracks_for_output(DesktopSampleRequest {
            output_name: &out_name,
            now_ms: app.now_ms,
            suppressed: suppressed || app.state.core.is_locked(),
            reduced_motion,
        });
    Ok(())
}

fn lock_session(app: &mut DesktopWidgetsApp) -> Result<(), Failure> {
    app.state.dispatch(Action::LockSession);
    app.state.shell.broadcast_lock_state_changed(true, true);
    app.expect_cleared_dedup_keys = true;
    app.skip_needs_render_check_locked = false;
    if let Some(shell) = app.shell.as_mut() {
        for p in &mut shell.panels {
            if p.is_desktop_role {
                p.last_valid_scene = None;
                p.expect_clear_backing = true;
                p.sub_max_hz = None;
            }
        }
    }
    Ok(())
}

fn unlock_session(app: &mut DesktopWidgetsApp) -> Result<(), Failure> {
    app.state.dispatch(Action::SessionUnlocked);
    app.state.shell.broadcast_lock_state_changed(false, false);
    app.expect_no_redraw_after_locked_commit = false;
    app.expected_presented_unchanged = None;
    app.skip_needs_render_check_locked = false;
    Ok(())
}

fn probe_gpu_reset(app: &mut DesktopWidgetsApp) -> Result<(), Failure> {
    let before: Vec<(kylver_gpu::PanelId, u64)> = app
        .state
        .shell
        .panels()
        .filter_map(|p| {
            let epoch = p.desktop.as_ref()?.retained.as_ref()?.gpu_epoch();
            Some((p.id, epoch))
        })
        .collect();
    app.state.shell.notify_desktop_gpu_reset();
    if app.state.core.is_locked() {
        app.skip_needs_render_check_locked = true;
    }
    for (id, prev_epoch) in before {
        let Some(rec) = app.state.shell.panels().find(|p| p.id == id) else {
            continue;
        };
        let desktop = rec.desktop.as_ref().expect("desktop state");
        if !desktop.atlas_resync_pending || !desktop.needs_render {
            return Err(Failure::assert(
                "gpu-reset-flags",
                "notify_desktop_gpu_reset must set atlas_resync_pending and needs_render",
            ));
        }
        let next_epoch = desktop.retained.as_ref().expect("retained").gpu_epoch();
        if next_epoch <= prev_epoch {
            return Err(Failure::assert(
                "gpu-reset-epoch",
                format!("gpu_epoch did not advance on reset: {prev_epoch} -> {next_epoch}"),
            ));
        }
    }
    Ok(())
}

fn probe_ring_headers(app: &mut DesktopWidgetsApp) -> Result<(), Failure> {
    let (v1, v1_ver) = make_ring(RingKind::V1Compat)?;
    let (v2, v2_ver) = make_ring(RingKind::V2Compat)?;
    let (v3, v3_ver) = make_ring(RingKind::V3Desktop)?;
    check_ring_version_tags([v1_ver, v2_ver, v3_ver])?;
    for writer in [&v1, &v2, &v3] {
        check_ring_roundtrip(writer)?;
    }
    let mut bad = v3.layout().to_header().to_bytes();
    bad[52..56].copy_from_slice(&0_u32.to_le_bytes());
    if !matches!(
        RingHeader::from_bytes(&bad),
        Err(ShmRingError::InvalidHeader { .. })
    ) {
        return Err(Failure::assert(
            "v3-zero-desktop-bytes-rejected",
            "v3 ring with zero desktop_region_bytes must be rejected",
        ));
    }
    let _ = app;
    Ok(())
}

fn check_ring_version_tags(versions: [u32; 3]) -> Result<(), Failure> {
    if versions == [1, 2, 3] {
        return Ok(());
    }
    Err(Failure::assert(
        "ring-version-tags",
        format!("unexpected versions {versions:?}"),
    ))
}

fn check_ring_roundtrip(writer: &kylver_protocol::shm_ring::ShmRingWriter) -> Result<(), Failure> {
    let raw = writer.layout().to_header().to_bytes();
    let decoded = RingHeader::from_bytes(&raw)
        .map_err(|e| Failure::assert("ring-header-decode", format!("{e}")))?;
    if decoded != writer.layout().to_header() {
        return Err(Failure::assert("ring-header-roundtrip", "header mismatch"));
    }
    Ok(())
}

fn reconcile_frame_dones(app: &mut DesktopWidgetsApp) {
    let Some(shell) = app.shell.as_mut() else {
        return;
    };
    for p in &mut shell.panels {
        let Some(ev) = shell.data.panels.get(&p.tag) else {
            continue;
        };
        while p.frame_done_cursor < ev.frame_dones.len() {
            let (slot_idx, frame_seq) = ev.frame_dones[p.frame_done_cursor];
            p.frame_done_cursor += 1;
            match p.in_flight.remove(&frame_seq) {
                Some(expected_slot) if expected_slot == slot_idx => {}
                other => {
                    app.recorded_failure = Some(Failure::assert(
                        "frame-done-matches-in-flight",
                        format!(
                            "panel {} received unexpected frame_done(slot={slot_idx}, seq={frame_seq}), in_flight={other:?}",
                            p.panel_key
                        ),
                    ));
                    return;
                }
            }
        }
    }
}

fn find_desktop_surface_id(
    app: &DesktopWidgetsApp,
    panel_key: &str,
) -> Option<smithay::reexports::wayland_server::backend::ObjectId> {
    app.state
        .shell
        .panels()
        .find(|p| p.panel_key == panel_key)
        .map(|p| smithay::reexports::wayland_server::Resource::id(&p.surface))
}

fn target_matches_surface(
    target: Option<(
        kylver_compositor::focus::FocusTarget,
        smithay::utils::Point<f64, smithay::utils::Logical>,
    )>,
    expected: &smithay::reexports::wayland_server::backend::ObjectId,
) -> bool {
    matches!(
        target,
        Some((kylver_compositor::focus::FocusTarget::ShellPanel(surf), _))
            if smithay::reexports::wayland_server::Resource::id(&surf) == *expected
    )
}

fn probe_click_through(app: &mut DesktopWidgetsApp) {
    let Some(shell) = app.shell.as_ref() else {
        return;
    };
    let Some(tracked) = shell.panels.iter().find(|p| p.is_desktop_role) else {
        return;
    };
    let Some(desktop_surf_id) = find_desktop_surface_id(app, &tracked.panel_key) else {
        return;
    };
    let mode = tracked.input_region;
    let locked = app.state.core.is_locked();
    // A non-desktop Top panel covering the whole output shadows the Bottom desktop panel.
    let shadowed = shell.panels.iter().any(|p| !p.is_desktop_role);
    let orig = app.state.pointer_location;
    app.state.pointer_location = (100.0, 100.0).into();
    let hit_inside =
        target_matches_surface(app.state.shell_panel_under_pointer(), &desktop_surf_id);
    app.state.pointer_location = (10.0, 10.0).into();
    let hit_outside =
        target_matches_surface(app.state.shell_panel_under_pointer(), &desktop_surf_id);
    app.state.pointer_location = orig;

    let expected_inside = !locked && !shadowed && mode == InputRegionMode::SubRect;
    if hit_inside != expected_inside || hit_outside {
        app.recorded_failure = Some(Failure::assert(
            "desktop-click-through",
            format!(
                "mode={mode:?} locked={locked} shadowed={shadowed}: hit_inside={hit_inside} (expected {expected_inside}), hit_outside={hit_outside}"
            ),
        ));
    }
}
