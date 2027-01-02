// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    Edge, KeyboardInteractivity, PanelLayer, PanelRole,
};
use rustix::fs::{MemfdFlags, memfd_create};
use tear_host::Failure;

use super::client::{
    AppWindow, ConnectedRuneClient, ConnectedShellClient, TrackedPanel, TrackedRuneSurface,
    create_small_ring,
};
use super::{EdgeChoice, KbdChoice, LayerChoice, RoleChoice, ShellProtoAction, ShellProtoApp};
use kylver_tear_support::wayland::{
    create_shm_buffer, pump_client_once, pump_server_only, record_first_error,
};

pub fn execute_action(app: &mut ShellProtoApp, action: ShellProtoAction) -> Result<(), Failure> {
    match action {
        ShellProtoAction::ConnectShell => connect_shell(app),
        ShellProtoAction::DisconnectShell => disconnect_shell(app),
        ShellProtoAction::DestroyShellManager => destroy_shell_manager(app),
        ShellProtoAction::ProbeDockSnapshot => probe_dock_snapshot(app),
        ShellProtoAction::CreatePanel {
            role,
            layer,
            pinned_output,
        } => create_panel(app, role, layer, pinned_output),
        ShellProtoAction::SetPanelGeometry { idx, x, y, w, h } => {
            with_panel(app, idx, |p| p.panel.set_geometry(x, y, w, h))
        }
        ShellProtoAction::SetPanelExclusiveZone { idx, edge, size } => with_panel(app, idx, |p| {
            p.panel.set_exclusive_zone(map_edge(edge), size)
        }),
        ShellProtoAction::SetPanelVisible { idx, visible } => {
            with_panel(app, idx, |p| p.panel.set_visible(u32::from(visible)))
        }
        ShellProtoAction::SetPanelKeyboard { idx, mode } => with_panel(app, idx, |p| {
            p.panel.set_keyboard_interactivity(map_kbd(mode))
        }),
        ShellProtoAction::SetPanelBlurRect { idx, w, h } => {
            with_panel(app, idx, |p| p.panel.set_blur_rect(0, 0, w, h, 8))
        }
        ShellProtoAction::SetPanelProtected { idx, protected } => {
            with_panel(app, idx, |p| p.panel.set_protected(u32::from(protected)))
        }
        ShellProtoAction::AttachPanelRing { idx } => attach_panel_ring(app, idx),
        ShellProtoAction::CommitPanelFrame { idx, wants_next } => {
            commit_panel_frame(app, idx, wants_next)
        }
        ShellProtoAction::DestroyPanel { idx } => destroy_panel(app, idx),
        ShellProtoAction::ToggleSecondOutput => toggle_second_output(app),
        ShellProtoAction::MapAppWindow => map_app_window(app),
        ShellProtoAction::DestroyAppWindow => destroy_app_window(app),
        ShellProtoAction::ConnectRuneClient => connect_rune_client(app),
        ShellProtoAction::DisconnectRuneClient => disconnect_rune_client(app),
        ShellProtoAction::CreateRuneSurface { with_toplevel } => {
            create_rune_surface(app, with_toplevel)
        }
        ShellProtoAction::AttachRuneRing { idx, valid } => attach_rune_ring(app, idx, valid),
        ShellProtoAction::CommitRuneFrame { idx, w, h, scale } => {
            commit_rune_frame(app, idx, (w, h), scale)
        }
        ShellProtoAction::CommitInvalidRuneFrame { idx } => commit_invalid_rune_frame(app, idx),
        ShellProtoAction::DestroyRuneSurface { idx } => destroy_rune_surface(app, idx),
        ShellProtoAction::ProbeDuplicateRuneAttach => probe_duplicate_rune_attach(app),
    }
}

fn probe_dock_snapshot(app: &mut ShellProtoApp) -> Result<(), Failure> {
    let Some(shell) = &app.shell else {
        return Ok(());
    };
    let before = shell.base.data.state_snapshots.len();
    let resets = shell.base.data.gpu_resets;
    let bound = shell.base.data.shell_mgr.is_some();
    let mut snapshot = app.state.compositor_snapshot();
    snapshot.outputs = vec![OutputSummary {
        name: format!("dock-{before}"),
        active_layout: "floating".into(),
        layout_runtime: Some("dock".into()),
        enabled: true,
        ..Default::default()
    }];
    let mut json = serde_json::to_string(&snapshot)
        .map_err(|err| Failure::assert("dock-snapshot-serialize", err.to_string()))?;
    json.push_str(&" ".repeat(8192));
    app.state.shell.broadcast_state_snapshot(json.clone());
    app.state.shell.broadcast_state_snapshot(json.clone());
    app.state.shell.send_gpu_reset();
    app.pump_all();
    let data = &app.shell.as_ref().expect("connected shell").base.data;
    let expected = bound.then_some(json);
    if data.state_snapshots[before..] != *expected.as_slice()
        || data.gpu_resets != resets + usize::from(bound)
    {
        return Err(Failure::assert(
            "dock-render-events",
            format!(
                "expected one intact large snapshot and GPU reset per live manager; bound={bound}"
            ),
        ));
    }
    Ok(())
}

fn with_panel(
    app: &mut ShellProtoApp,
    idx: usize,
    op: impl FnOnce(&TrackedPanel),
) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_ref() else {
        return Ok(());
    };
    if shell.panels.is_empty() {
        return Ok(());
    }
    op(&shell.panels[idx % shell.panels.len()]);
    app.pump_all();
    Ok(())
}

fn connect_shell(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if app.shell.is_some() {
        return Ok(());
    }
    app.shell = Some(ConnectedShellClient::connect(&mut app.display)?);
    app.pump_all();
    Ok(())
}

fn disconnect_shell(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if let Some(shell) = app.shell.take() {
        drop(shell);
        app.pump_all();
    }
    Ok(())
}

fn destroy_shell_manager(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if let Some(shell) = app.shell.as_mut()
        && let Some(mgr) = shell.base.data.shell_mgr.take()
    {
        mgr.destroy();
        app.pump_all();
    }
    Ok(())
}

fn map_role(role: RoleChoice) -> PanelRole {
    match role {
        RoleChoice::Bar => PanelRole::Bar,
        RoleChoice::Launcher => PanelRole::Launcher,
        RoleChoice::Panel => PanelRole::Panel,
        RoleChoice::Modal => PanelRole::Modal,
        RoleChoice::Hud => PanelRole::Hud,
        RoleChoice::Notification => PanelRole::Notification,
    }
}

fn map_layer(layer: LayerChoice) -> PanelLayer {
    match layer {
        LayerChoice::Background => PanelLayer::Background,
        LayerChoice::Bottom => PanelLayer::Bottom,
        LayerChoice::Bar => PanelLayer::Bar,
        LayerChoice::Top => PanelLayer::Top,
        LayerChoice::Overlay => PanelLayer::Overlay,
    }
}

fn map_edge(edge: EdgeChoice) -> Edge {
    match edge {
        EdgeChoice::None => Edge::None,
        EdgeChoice::Top => Edge::Top,
        EdgeChoice::Bottom => Edge::Bottom,
        EdgeChoice::Left => Edge::Left,
        EdgeChoice::Right => Edge::Right,
    }
}

fn map_kbd(mode: KbdChoice) -> KeyboardInteractivity {
    match mode {
        KbdChoice::None => KeyboardInteractivity::None,
        KbdChoice::OnDemand => KeyboardInteractivity::OnDemand,
        KbdChoice::Exclusive => KeyboardInteractivity::Exclusive,
    }
}

fn create_panel(
    app: &mut ShellProtoApp,
    role: RoleChoice,
    layer: LayerChoice,
    pinned_output: bool,
) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if shell.panels.len() >= 4 {
        return Ok(());
    }
    let (Some(comp), Some(mgr)) = (
        shell.base.data.compositor.clone(),
        shell.base.data.shell_mgr.clone(),
    ) else {
        return Ok(());
    };
    let tag = shell.base.alloc_tag();
    let surface = comp.create_surface(&shell.base.qh, ());
    let output_ref = pinned_output
        .then(|| shell.base.data.outputs.last().map(|(o, _)| o))
        .flatten();
    let panel = mgr.create_panel(
        &surface,
        output_ref,
        map_role(role),
        map_layer(layer),
        format!("tear-panel-{tag}"),
        &shell.base.qh,
        tag,
    );
    shell.base.data.panels.insert(tag, Default::default());
    shell.panels.push(TrackedPanel {
        tag,
        surface,
        panel,
        ring: None,
        next_frame_seq: 1,
        expected_frame_dones: 0,
    });
    app.pump_all();
    Ok(())
}

fn attach_panel_ring(app: &mut ShellProtoApp, idx: usize) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if shell.panels.is_empty() {
        return Ok(());
    }
    let slot = idx % shell.panels.len();
    let ring = create_small_ring("tear-shell-panel-ring")?;
    shell.panels[slot]
        .panel
        .attach_ring(ring.as_fd(), ring.byte_size_u32());
    shell.panels[slot].ring = Some(ring);
    app.pump_all();
    Ok(())
}

fn commit_panel_frame(
    app: &mut ShellProtoApp,
    idx: usize,
    wants_next: bool,
) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if shell.panels.is_empty() {
        return Ok(());
    }
    let slot = idx % shell.panels.len();
    let p = &mut shell.panels[slot];
    if shell
        .base
        .data
        .panels
        .get(&p.tag)
        .is_some_and(|ev| ev.closed)
        || p.ring.is_none()
    {
        return Ok(());
    }
    let seq = p.next_frame_seq;
    p.next_frame_seq = p.next_frame_seq.saturating_add(1);
    p.panel.commit_frame(
        seq % 2,
        seq,
        0,
        0,
        0,
        64,
        64,
        12,
        220,
        u32::from(wants_next),
    );
    p.expected_frame_dones += 1;
    app.pump_all();
    Ok(())
}

fn destroy_panel(app: &mut ShellProtoApp, idx: usize) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if shell.panels.is_empty() {
        return Ok(());
    }
    let panel = shell.panels.remove(idx % shell.panels.len());
    shell.base.data.panels.remove(&panel.tag);
    panel.destroy();
    app.pump_all();
    Ok(())
}

fn toggle_second_output(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if let Some(oid) = app.second_output.take() {
        let _ = app.state.remove_output(oid);
    } else {
        let oid = app.state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            x: 1280,
            y: 0,
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 180,
            enabled: true,
            active_workspace: 2,
            make: "Tear".to_owned(),
            model: "Secondary".to_owned(),
            serial: "2".to_owned(),
            ..OutputSummary::default()
        });
        app.second_output = Some(oid);
    }
    app.pump_all();
    Ok(())
}

fn ack_app_window_configure(app: &mut ShellProtoApp) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    let Some(shm) = cli.base.data.shm.clone() else {
        return Ok(());
    };
    let Some(serial) = cli.base.data.app_pending_serial.take() else {
        return Ok(());
    };
    let Some(win) = cli.app_window.as_mut() else {
        return Ok(());
    };
    let buf = create_shm_buffer(&shm, &cli.base.qh, 128, 128)?;
    win.xdg_surface.ack_configure(serial);
    win.surface.attach(Some(&buf.buffer), 0, 0);
    win.surface.commit();
    win.buffer = Some(buf);
    app.pump_all();
    Ok(())
}

fn map_app_window(app: &mut ShellProtoApp) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    if cli.app_window.is_some() {
        return Ok(());
    }
    let (Some(comp), Some(wm)) = (
        cli.base.data.compositor.clone(),
        cli.base.data.wm_base.clone(),
    ) else {
        return Ok(());
    };
    let surface = comp.create_surface(&cli.base.qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &cli.base.qh, 0);
    let toplevel = xdg_surface.get_toplevel(&cli.base.qh, ());
    toplevel.set_title("shell-proto-app".to_owned());
    surface.commit();
    cli.app_window = Some(AppWindow {
        surface,
        xdg_surface,
        toplevel,
        buffer: None,
    });
    app.pump_all();
    ack_app_window_configure(app)
}

fn destroy_app_window(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if let Some(cli) = app.rune_client.as_mut()
        && let Some(win) = cli.app_window.take()
    {
        win.destroy();
        app.pump_all();
    }
    Ok(())
}

fn connect_rune_client(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if app.rune_client.is_some() {
        return Ok(());
    }
    app.rune_client = Some(ConnectedRuneClient::connect(&mut app.display)?);
    app.pump_all();
    Ok(())
}

fn disconnect_rune_client(app: &mut ShellProtoApp) -> Result<(), Failure> {
    if let Some(cli) = app.rune_client.take() {
        drop(cli);
        app.pump_all();
        let _ = app.state.rune_surfaces.prune_dead_surfaces();
    }
    Ok(())
}

fn ack_last_rune_toplevel(app: &mut ShellProtoApp) {
    let Some(cli) = app.rune_client.as_mut() else {
        return;
    };
    let Some(rs) = cli.surfaces.last() else {
        return;
    };
    let Some(xdg) = rs.xdg_surface.as_ref() else {
        return;
    };
    let Some(serial) = cli
        .base
        .data
        .surfaces
        .get_mut(&rs.tag)
        .and_then(|ev| ev.pending_xdg_serial.take())
    else {
        return;
    };
    xdg.ack_configure(serial);
    rs.surface.commit();
    app.pump_all();
}

fn create_rune_surface(app: &mut ShellProtoApp, with_toplevel: bool) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    if cli.surfaces.len() >= 3 {
        return Ok(());
    }
    let (Some(comp), Some(mgr)) = (
        cli.base.data.compositor.clone(),
        cli.base.data.rune_mgr.clone(),
    ) else {
        return Ok(());
    };
    let tag = cli.base.alloc_tag();
    let surface = comp.create_surface(&cli.base.qh, ());
    let (xdg_surface, toplevel) = if with_toplevel && let Some(wm) = cli.base.data.wm_base.clone() {
        let xdg = wm.get_xdg_surface(&surface, &cli.base.qh, tag);
        let tl = xdg.get_toplevel(&cli.base.qh, ());
        tl.set_title(format!("rune-win-{tag}"));
        (Some(xdg), Some(tl))
    } else {
        (None, None)
    };
    let rune = mgr.attach_surface(&surface, &cli.base.qh, tag);
    cli.base.data.surfaces.insert(tag, Default::default());
    surface.commit();
    cli.surfaces.push(TrackedRuneSurface {
        tag,
        surface,
        xdg_surface,
        toplevel,
        rune,
        ring: None,
        next_frame_seq: 1,
        expected_frame_dones: 0,
    });
    app.pump_all();
    ack_last_rune_toplevel(app);
    Ok(())
}

fn attach_rune_ring(app: &mut ShellProtoApp, idx: usize, valid: bool) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    if valid {
        let ring = create_small_ring("tear-rune-surface-ring")?;
        cli.surfaces[slot]
            .rune
            .attach_ring(ring.as_fd(), ring.byte_size_u32());
        cli.surfaces[slot].ring = Some(ring);
    } else {
        let fd = memfd_create("tear-bad-ring", MemfdFlags::CLOEXEC)
            .map_err(|e| Failure::assert("bad-memfd", format!("{e}")))?;
        cli.surfaces[slot].rune.attach_ring(fd.as_fd(), 16);
    }
    app.pump_all();
    Ok(())
}

fn commit_rune_frame(
    app: &mut ShellProtoApp,
    idx: usize,
    (w, h): (u32, u32),
    scale: u32,
) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    let rs = &mut cli.surfaces[slot];
    if rs.ring.is_none() {
        return Ok(());
    }
    let seq = rs.next_frame_seq;
    rs.next_frame_seq = rs.next_frame_seq.saturating_add(1);
    rs.rune.set_render_scale(scale);
    rs.rune
        .commit_frame(seq % 2, seq, 0, 0, 0, 64, 64, w, h, 8, 255, 0);
    rs.expected_frame_dones += 1;
    app.pump_all();
    Ok(())
}

fn commit_invalid_rune_frame(app: &mut ShellProtoApp, idx: usize) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let rs = &cli.surfaces[idx % cli.surfaces.len()];
    rs.rune
        .commit_frame(0, 999, 0, 0, 0, 64, 64, 0, 0, 0, 255, 0);
    rs.rune
        .commit_frame(99, 1000, 0, 0, 0, 64, 64, 100, 100, 0, 255, 0);
    app.pump_all();
    Ok(())
}

fn destroy_rune_surface(app: &mut ShellProtoApp, idx: usize) -> Result<(), Failure> {
    let Some(cli) = app.rune_client.as_mut() else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let rs = cli.surfaces.remove(idx % cli.surfaces.len());
    cli.base.data.surfaces.remove(&rs.tag);
    rs.destroy();
    app.pump_all();
    Ok(())
}

fn probe_duplicate_rune_attach(app: &mut ShellProtoApp) -> Result<(), Failure> {
    let mut probe = ConnectedRuneClient::connect(&mut app.display)?;
    for _ in 0..4 {
        pump_server_only(&mut app.display, &mut app.state);
        let b = &mut probe.base;
        let _ = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
    }
    let (Some(comp), Some(mgr)) = (
        probe.base.data.compositor.clone(),
        probe.base.data.rune_mgr.clone(),
    ) else {
        return Ok(());
    };
    let surf = comp.create_surface(&probe.base.qh, ());
    let _r1 = mgr.attach_surface(&surf, &probe.base.qh, 1);
    let _r2 = mgr.attach_surface(&surf, &probe.base.qh, 2);
    let mut err = None;
    for _ in 0..6 {
        let _ = probe.base.conn.flush();
        pump_server_only(&mut app.display, &mut app.state);
        let b = &mut probe.base;
        let e = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
        record_first_error(&mut err, e);
    }
    if err.is_none() {
        app.recorded_failure = Some(Failure::assert(
            "duplicate-rune-attach-posts-error",
            "expected AlreadyAttached protocol error when attaching kylver_rune_surface_v1 twice",
        ));
    }
    drop(probe);
    app.pump_all();
    let _ = app.state.rune_surfaces.prune_dead_surfaces();
    Ok(())
}
