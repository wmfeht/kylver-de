// SPDX-License-Identifier: MIT

use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::Duration;

use kylver_core::{Action, Size};
use tear_host::Failure;
use wayland_protocols::xdg::shell::client::xdg_positioner::{
    self, ConstraintAdjustment, XdgPositioner,
};
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;

use super::client::{
    ConnectedXdgClient, TrackedPopup, TrackedSubsurface, TrackedWindow, is_valid_positioner_anchor,
};
use super::{SubsurfaceOp, ToplevelOp, ViewportOp, XdgAction, XdgApp};
use crate::wl_pump::{
    create_headless_display, create_shm_buffer, pump_client_once, pump_server_only,
};

static SELF_PARENT_DEADLOCKS: OnceLock<bool> = OnceLock::new();

pub fn execute_action(app: &mut XdgApp, action: XdgAction) -> Result<(), Failure> {
    match action {
        XdgAction::ConnectClient
        | XdgAction::DisconnectClient(_)
        | XdgAction::CreateToplevel(_)
        | XdgAction::MapToplevel { .. }
        | XdgAction::UnmapToplevel { .. }
        | XdgAction::RemapToplevel { .. }
        | XdgAction::DestroyToplevel { .. }
        | XdgAction::ToplevelOp { .. } => execute_window_action(app, action),
        other => execute_feature_action(app, other),
    }
}

fn execute_window_action(app: &mut XdgApp, action: XdgAction) -> Result<(), Failure> {
    match action {
        XdgAction::ConnectClient => connect_client(app),
        XdgAction::DisconnectClient(idx) => disconnect_client(app, idx),
        XdgAction::CreateToplevel(ci) => create_toplevel(app, ci),
        XdgAction::MapToplevel {
            client_idx,
            win_idx,
            buf_size,
        } => map_toplevel(app, (client_idx, win_idx), buf_size),
        XdgAction::UnmapToplevel {
            client_idx,
            win_idx,
        } => toggle_mapped(app, (client_idx, win_idx), false),
        XdgAction::RemapToplevel {
            client_idx,
            win_idx,
        } => toggle_mapped(app, (client_idx, win_idx), true),
        XdgAction::DestroyToplevel {
            client_idx,
            win_idx,
        } => destroy_toplevel(app, (client_idx, win_idx)),
        XdgAction::ToplevelOp {
            client_idx,
            win_idx,
            op,
        } => apply_toplevel_op(app, (client_idx, win_idx), op),
        _ => Ok(()),
    }
}

fn execute_feature_action(app: &mut XdgApp, action: XdgAction) -> Result<(), Failure> {
    match action {
        XdgAction::CreatePopup {
            client_idx,
            win_idx,
            anchor_kind,
            grab,
        } => create_popup(app, (client_idx, win_idx), (anchor_kind, grab)),
        XdgAction::RepositionPopup {
            client_idx,
            popup_idx,
        } => reposition_popup(app, (client_idx, popup_idx)),
        XdgAction::DestroyTopPopup { client_idx } => pop_resource(app, client_idx, true),
        XdgAction::AttachModal {
            client_idx,
            child_idx,
            parent_idx,
            modal,
        } => attach_modal(app, client_idx, (child_idx, parent_idx), modal),
        XdgAction::ToggleModal {
            client_idx,
            win_idx,
            modal,
        } => toggle_modal(app, (client_idx, win_idx), modal),
        XdgAction::CreateSubsurface {
            client_idx,
            win_idx,
            synced,
        } => create_subsurface(app, (client_idx, win_idx), synced),
        XdgAction::SubsurfaceOp {
            client_idx,
            win_idx,
            op,
        } => mutate_subsurface(app, (client_idx, win_idx), op),
        XdgAction::ViewportOp {
            client_idx,
            win_idx,
            op,
        } => mutate_viewport(app, (client_idx, win_idx), op),
        XdgAction::ExportForeign {
            client_idx,
            win_idx,
        } => export_foreign(app, (client_idx, win_idx)),
        XdgAction::ImportForeign {
            client_idx,
            win_idx,
        } => import_foreign(app, (client_idx, win_idx)),
        XdgAction::ProbeForeignSelfParent => probe_foreign_self_parent(app),
        XdgAction::DestroyForeignExporter(ci) => pop_resource(app, ci, false),
        XdgAction::ChangeOutputScale(scale_120) => change_output_scale(app, scale_120),
        XdgAction::SwitchWorkspace(ws) => {
            app.state.dispatch(Action::SwitchWorkspace(ws));
            app.pump_all();
            Ok(())
        }
        XdgAction::CloseFocusedWindow => close_focused(app),
        _ => Ok(()),
    }
}

fn client_win_index(cli: &ConnectedXdgClient, win_idx: usize) -> Option<usize> {
    (!cli.windows.is_empty()).then(|| win_idx % cli.windows.len())
}

fn collect_exported_handles(app: &mut XdgApp, client_id: u64, win_tag: u32) {
    for c in &mut app.clients {
        for handle in c.data.exported_handles.drain(..) {
            app.shared_handles.push((handle, client_id, win_tag));
        }
    }
}

fn close_focused(app: &mut XdgApp) -> Result<(), Failure> {
    if let Some(id) = app.state.core.focused_window() {
        let _ = app.state.close_window(id);
        app.pump_all();
    }
    Ok(())
}

fn connect_client(app: &mut XdgApp) -> Result<(), Failure> {
    if app.clients.len() >= 3 {
        return Ok(());
    }
    let mut client = ConnectedXdgClient::connect(&mut app.display)?;
    client.client_uid = app.alloc_client_uid();
    app.clients.push(client);
    app.pump_all();
    Ok(())
}

fn disconnect_client(app: &mut XdgApp, idx: usize) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let dropped = app.clients.remove(idx % app.clients.len());
    drop(dropped);
    app.pump_all();
    Ok(())
}

fn create_toplevel(app: &mut XdgApp, client_idx: usize) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.len() >= 4 {
        return Ok(());
    }
    let (Some(comp), Some(wm)) = (cli.data.compositor.clone(), cli.data.wm_base.clone()) else {
        return Ok(());
    };
    let tag = cli.alloc_tag();
    let surface = comp.create_surface(&cli.qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &cli.qh, (false, tag));
    let toplevel = xdg_surface.get_toplevel(&cli.qh, tag);
    let decoration = cli
        .data
        .decoration_mgr
        .as_ref()
        .map(|mgr| mgr.get_toplevel_decoration(&toplevel, &cli.qh, ()));
    let fractional_scale = cli
        .data
        .fractional_scale_mgr
        .as_ref()
        .map(|mgr| mgr.get_fractional_scale(&surface, &cli.qh, tag));
    toplevel.set_title(format!("tear-win-{client_idx}-{tag}"));
    toplevel.set_app_id(format!("org.kylver.tear.c{client_idx}"));
    cli.data.windows.insert(tag, Default::default());
    surface.commit();
    cli.windows.push(TrackedWindow {
        tag,
        surface,
        xdg_surface,
        toplevel,
        decoration,
        fractional_scale,
        viewport: None,
        dialog: None,
        is_modal: false,
        buffer: None,
        mapped: false,
        subsurfaces: Vec::new(),
    });
    app.pump_all();
    Ok(())
}

fn map_toplevel(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    buf_size: (i32, i32),
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    let Some(shm) = cli.data.shm.clone() else {
        return Ok(());
    };
    let tag = cli.windows[idx].tag;
    let serial = cli
        .data
        .windows
        .get_mut(&tag)
        .and_then(|ev| ev.pending_serial.take());
    if let Some(serial) = serial {
        cli.windows[idx].xdg_surface.ack_configure(serial);
    } else if !cli.windows[idx].mapped {
        return Ok(());
    }
    let new_buf = create_shm_buffer(&shm, &cli.qh, buf_size.0, buf_size.1)?;
    let win = &mut cli.windows[idx];
    if let Some(vp) = win.viewport.as_ref() {
        vp.set_source(-1.0, -1.0, -1.0, -1.0);
    }
    win.surface.attach(Some(&new_buf.buffer), 0, 0);
    win.surface
        .damage_buffer(0, 0, new_buf.width, new_buf.height);
    win.surface.commit();
    if let Some(old) = win.buffer.replace(new_buf) {
        old.destroy();
    }
    win.mapped = true;
    app.pump_all();
    Ok(())
}

fn toggle_mapped(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    remap: bool,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    if cli.windows[idx].mapped == remap {
        return Ok(());
    }
    if remap {
        cli.windows[idx].surface.commit();
        app.pump_all();
        return map_toplevel(app, (client_idx, idx), (64, 64));
    }
    cli.windows[idx].surface.attach(None, 0, 0);
    cli.windows[idx].surface.commit();
    cli.windows[idx].mapped = false;
    app.pump_all();
    Ok(())
}

fn destroy_toplevel(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    let Some(idx) = client_win_index(cli, win_idx) else {
        return Ok(());
    };
    let target_tag = cli.windows[idx].tag;
    destroy_popups_for_window(cli, target_tag);
    let win = cli.windows.remove(idx);
    cli.data.windows.remove(&win.tag);
    win.destroy();
    app.pump_all();
    Ok(())
}

fn destroy_popups_for_window(cli: &mut ConnectedXdgClient, target_tag: u32) {
    let mut keep_popups = Vec::with_capacity(cli.popups.len());
    while let Some(popup) = cli.popups.pop() {
        if popup.parent_tag == target_tag {
            cli.data.popups.remove(&popup.tag);
            popup.destroy();
        } else {
            keep_popups.push(popup);
        }
    }
    keep_popups.reverse();
    cli.popups = keep_popups;
}

fn ack_mapped_configure(app: &mut XdgApp, client_idx: usize, idx: usize) {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return;
    };
    let Some(win) = cli.windows.get(idx).filter(|w| w.mapped) else {
        return;
    };
    let Some(serial) = cli
        .data
        .windows
        .get_mut(&win.tag)
        .and_then(|ev| ev.pending_serial.take())
    else {
        return;
    };
    win.xdg_surface.ack_configure(serial);
    win.surface.commit();
    app.pump_all();
}

fn apply_toplevel_op(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    op: ToplevelOp,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    let win = &cli.windows[idx];
    match op {
        ToplevelOp::Maximize => win.toplevel.set_maximized(),
        ToplevelOp::Unmaximize => win.toplevel.unset_maximized(),
        ToplevelOp::Fullscreen => win.toplevel.set_fullscreen(None),
        ToplevelOp::Unfullscreen => win.toplevel.unset_fullscreen(),
        ToplevelOp::SetTitle(n) => win.toplevel.set_title(format!("title-{n}")),
        ToplevelOp::SetAppId(n) => win.toplevel.set_app_id(format!("org.kylver.app{n}")),
        ToplevelOp::SetSizeHints { min_w, max_w } => {
            win.toplevel.set_min_size(min_w, min_w / 2);
            win.toplevel.set_max_size(max_w, max_w);
            win.surface.commit();
        }
    }
    app.pump_all();
    ack_mapped_configure(app, client_idx, idx);
    Ok(())
}

fn fill_positioner(pos: &XdgPositioner, anchor_kind: u8) {
    let (anchor, gravity) = is_valid_positioner_anchor(anchor_kind);
    pos.set_size(120, 80);
    pos.set_anchor_rect(10, 10, 40, 24);
    pos.set_anchor(anchor);
    pos.set_gravity(gravity);
    pos.set_constraint_adjustment(
        ConstraintAdjustment::SlideX
            | ConstraintAdjustment::SlideY
            | ConstraintAdjustment::FlipX
            | ConstraintAdjustment::FlipY
            | ConstraintAdjustment::ResizeX
            | ConstraintAdjustment::ResizeY,
    );
    pos.set_offset(4, 4);
}

fn choose_popup_parent(
    cli: &ConnectedXdgClient,
    win_idx: usize,
    grab: bool,
    server_grab_active: bool,
) -> (u32, XdgSurface, bool) {
    if !grab {
        let w = &cli.windows[win_idx];
        return (w.tag, w.xdg_surface.clone(), false);
    }
    let active_top = cli
        .popups
        .iter()
        .rev()
        .find(|p| !cli.data.popups.get(&p.tag).is_some_and(|ev| ev.dismissed));
    if let Some(top) = active_top {
        return (top.parent_tag, top.xdg_surface.clone(), true);
    }
    let w = &cli.windows[win_idx];
    (w.tag, w.xdg_surface.clone(), !server_grab_active)
}

fn ack_last_popup_configure(app: &mut XdgApp, client_idx: usize) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    let Some(shm) = cli.data.shm.clone() else {
        return Ok(());
    };
    let Some(pop) = cli.popups.last_mut() else {
        return Ok(());
    };
    let Some(ev) = cli.data.popups.get_mut(&pop.tag).filter(|ev| !ev.dismissed) else {
        return Ok(());
    };
    let Some(serial) = ev.pending_serial.take() else {
        return Ok(());
    };
    let buf = create_shm_buffer(&shm, &cli.qh, 64, 48)?;
    pop.xdg_surface.ack_configure(serial);
    pop.surface.attach(Some(&buf.buffer), 0, 0);
    pop.surface.damage_buffer(0, 0, 64, 48);
    pop.surface.commit();
    pop.buffer = Some(buf);
    pop.mapped = true;
    app.pump_all();
    Ok(())
}

fn create_popup(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    (anchor_kind, grab): (u8, bool),
) -> Result<(), Failure> {
    let server_grab_active = app.state.has_popup_grab();
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() || cli.popups.len() >= 3 {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    if !cli.windows[idx].mapped {
        return Ok(());
    }
    let (Some(comp), Some(wm)) = (cli.data.compositor.clone(), cli.data.wm_base.clone()) else {
        return Ok(());
    };
    let (parent_tag, parent_xdg, do_grab) = choose_popup_parent(cli, idx, grab, server_grab_active);
    let tag = cli.alloc_tag();
    let pos = wm.create_positioner(&cli.qh, ());
    fill_positioner(&pos, anchor_kind);
    let surface = comp.create_surface(&cli.qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &cli.qh, (true, tag));
    let popup = xdg_surface.get_popup(Some(&parent_xdg), &pos, &cli.qh, tag);
    pos.destroy();
    if do_grab && let Some(seat) = cli.data.seat.as_ref() {
        popup.grab(seat, 1);
    }
    cli.data.popups.insert(tag, Default::default());
    surface.commit();
    cli.popups.push(TrackedPopup {
        tag,
        parent_tag,
        surface,
        xdg_surface,
        popup,
        buffer: None,
        mapped: false,
    });
    app.pump_all();
    ack_last_popup_configure(app, client_idx)
}

fn reposition_popup(
    app: &mut XdgApp,
    (client_idx, popup_idx): (usize, usize),
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.popups.is_empty() {
        return Ok(());
    }
    let idx = popup_idx % cli.popups.len();
    let Some(wm) = cli.data.wm_base.clone() else {
        return Ok(());
    };
    let pop = &cli.popups[idx];
    if cli.data.popups.get(&pop.tag).is_some_and(|ev| ev.dismissed) {
        return Ok(());
    }
    let pos = wm.create_positioner(&cli.qh, ());
    pos.set_size(140, 90);
    pos.set_anchor_rect(20, 20, 30, 30);
    pos.set_anchor(xdg_positioner::Anchor::TopLeft);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    pos.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY);
    pop.popup.reposition(&pos, pop.tag.wrapping_add(100));
    pos.destroy();
    app.pump_all();
    Ok(())
}

fn pop_client_popup(cli: &mut ConnectedXdgClient) -> bool {
    let Some(pop) = cli.popups.pop() else {
        return false;
    };
    cli.data.popups.remove(&pop.tag);
    pop.destroy();
    true
}

fn pop_client_export(cli: &mut ConnectedXdgClient) -> bool {
    let Some(exp) = cli.exported.pop() else {
        return false;
    };
    exp.destroy();
    true
}

fn pop_resource(app: &mut XdgApp, client_idx: usize, is_popup: bool) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    let changed = if is_popup {
        pop_client_popup(cli)
    } else {
        pop_client_export(cli)
    };
    if changed {
        app.pump_all();
    }
    Ok(())
}

fn apply_modal_flag(win: &mut TrackedWindow, modal: bool) {
    if let Some(dialog) = win.dialog.as_ref() {
        if modal {
            dialog.set_modal();
        } else {
            dialog.unset_modal();
        }
        win.is_modal = modal;
    }
}

fn attach_modal(
    app: &mut XdgApp,
    client_idx: usize,
    (child_idx, parent_idx): (usize, usize),
    modal: bool,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.len() < 2 {
        return Ok(());
    }
    let c_idx = child_idx % cli.windows.len();
    let p_idx = parent_idx % cli.windows.len();
    if c_idx == p_idx {
        return Ok(());
    }
    let parent_tl = cli.windows[p_idx].toplevel.clone();
    let wm_dialog = cli.data.wm_dialog.clone();
    let child = &mut cli.windows[c_idx];
    child.toplevel.set_parent(Some(&parent_tl));
    if child.dialog.is_none()
        && let Some(mgr) = wm_dialog
    {
        child.dialog = Some(mgr.get_xdg_dialog(&child.toplevel, &cli.qh, ()));
    }
    apply_modal_flag(child, modal);
    child.surface.commit();
    app.pump_all();
    Ok(())
}

fn toggle_modal(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    modal: bool,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    let win = &mut cli.windows[idx];
    if win.dialog.is_some() {
        apply_modal_flag(win, modal);
        win.surface.commit();
        app.pump_all();
    }
    Ok(())
}

fn create_subsurface(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    synced: bool,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    if cli.windows[idx].subsurfaces.len() >= 2 {
        return Ok(());
    }
    let (Some(comp), Some(subcomp), Some(shm)) = (
        cli.data.compositor.clone(),
        cli.data.subcompositor.clone(),
        cli.data.shm.clone(),
    ) else {
        return Ok(());
    };
    let parent_surface = cli.windows[idx].surface.clone();
    let surface = comp.create_surface(&cli.qh, ());
    let subsurface = subcomp.get_subsurface(&surface, &parent_surface, &cli.qh, ());
    if synced {
        subsurface.set_sync();
    } else {
        subsurface.set_desync();
    }
    subsurface.set_position(8, 8);
    let buffer = create_shm_buffer(&shm, &cli.qh, 24, 24)?;
    surface.attach(Some(&buffer.buffer), 0, 0);
    surface.damage_buffer(0, 0, 24, 24);
    surface.commit();
    parent_surface.commit();
    cli.windows[idx].subsurfaces.push(TrackedSubsurface {
        surface,
        subsurface,
        buffer,
        synced,
    });
    app.pump_all();
    Ok(())
}

fn mutate_subsurface(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    op: SubsurfaceOp,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    let win = &mut cli.windows[idx];
    if win.subsurfaces.is_empty() {
        return Ok(());
    }
    match op {
        SubsurfaceOp::SetPosition(x, y) => {
            win.subsurfaces[0].subsurface.set_position(x, y);
            win.subsurfaces[0].surface.commit();
        }
        SubsurfaceOp::ToggleSync => {
            let sub = &mut win.subsurfaces[0];
            sub.synced = !sub.synced;
            if sub.synced {
                sub.subsurface.set_sync();
            } else {
                sub.subsurface.set_desync();
            }
            sub.surface.commit();
        }
        SubsurfaceOp::PlaceAboveParent => win.subsurfaces[0].subsurface.place_above(&win.surface),
        SubsurfaceOp::PlaceBelowParent => win.subsurfaces[0].subsurface.place_below(&win.surface),
        SubsurfaceOp::Destroy => win.subsurfaces.remove(0).destroy(),
    }
    win.surface.commit();
    app.pump_all();
    Ok(())
}

fn ensure_viewport<'a>(
    win: &'a mut TrackedWindow,
    viewporter: Option<&wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter>,
    qh: &wayland_client::QueueHandle<super::client::XdgClientData>,
) -> Option<&'a wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport> {
    if win.viewport.is_none()
        && let Some(mgr) = viewporter
    {
        win.viewport = Some(mgr.get_viewport(&win.surface, qh, ()));
    }
    win.viewport.as_ref()
}

fn apply_viewport_op(
    win: &mut TrackedWindow,
    viewporter: Option<&wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter>,
    qh: &wayland_client::QueueHandle<super::client::XdgClientData>,
    op: ViewportOp,
) {
    let Some(buf) = win.buffer.as_ref() else {
        return;
    };
    let (bw, bh) = (buf.width, buf.height);
    match op {
        ViewportOp::SetDestination(w, h) => {
            if let Some(vp) = ensure_viewport(win, viewporter, qh) {
                vp.set_source(-1.0, -1.0, -1.0, -1.0);
                vp.set_destination(w.max(1), h.max(1));
                win.surface.commit();
            }
        }
        ViewportOp::SetCropAndDest => {
            if let Some(vp) = ensure_viewport(win, viewporter, qh) {
                vp.set_source(
                    0.0,
                    0.0,
                    f64::from((bw / 2).max(1)),
                    f64::from((bh / 2).max(1)),
                );
                vp.set_destination(bw.max(1), bh.max(1));
                win.surface.commit();
            }
        }
        ViewportOp::Clear => {
            if let Some(vp) = win.viewport.as_ref() {
                vp.set_source(-1.0, -1.0, -1.0, -1.0);
                vp.set_destination(-1, -1);
                win.surface.commit();
            }
        }
        ViewportOp::Destroy => {
            if let Some(vp) = win.viewport.take() {
                vp.destroy();
                win.surface.commit();
            }
        }
    }
}

fn mutate_viewport(
    app: &mut XdgApp,
    (client_idx, win_idx): (usize, usize),
    op: ViewportOp,
) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    if !cli.windows[idx].mapped {
        return Ok(());
    }
    let viewporter = cli.data.viewporter.clone();
    apply_viewport_op(&mut cli.windows[idx], viewporter.as_ref(), &cli.qh, op);
    app.pump_all();
    Ok(())
}

fn export_foreign(app: &mut XdgApp, (client_idx, win_idx): (usize, usize)) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    if !cli.windows[idx].mapped {
        return Ok(());
    }
    let win_tag = cli.windows[idx].tag;
    let client_id = cli.client_uid;
    let Some(exporter) = cli.data.exporter.clone() else {
        return Ok(());
    };
    let exported = exporter.export_toplevel(&cli.windows[idx].surface, &cli.qh, ());
    cli.exported.push(exported);
    app.pump_all();
    collect_exported_handles(app, client_id, win_tag);
    Ok(())
}

fn import_foreign(app: &mut XdgApp, (client_idx, win_idx): (usize, usize)) -> Result<(), Failure> {
    let Some(cli) = app.clients.get(client_idx) else {
        return Ok(());
    };
    if cli.windows.is_empty() {
        return Ok(());
    }
    let idx = win_idx % cli.windows.len();
    if !cli.windows[idx].mapped {
        return Ok(());
    }
    let target = (cli.client_uid, cli.windows[idx].tag);
    let Some((handle, _, _)) = app
        .shared_handles
        .iter()
        .rev()
        .find(|(_, uid, tag)| (*uid, *tag) != target)
        .cloned()
    else {
        return Ok(());
    };
    let cli = &mut app.clients[client_idx];
    let Some(importer) = cli.data.importer.clone() else {
        return Ok(());
    };
    let imported = importer.import_toplevel(handle, &cli.qh, ());
    imported.set_parent_of(&cli.windows[idx].surface);
    cli.windows[idx].surface.commit();
    cli.imported.push(imported);
    app.pump_all();
    Ok(())
}

fn run_real_self_parent_deadlock_probe() -> bool {
    let (tx, rx) = mpsc::sync_channel::<bool>(1);
    std::thread::spawn(move || {
        let _ = tx.send(execute_self_parent_probe());
    });
    matches!(
        rx.recv_timeout(Duration::from_millis(250)),
        Err(mpsc::RecvTimeoutError::Timeout)
    )
}

fn execute_self_parent_probe() -> bool {
    let Ok((mut display, mut state)) =
        create_headless_display("tear-self-parent-probe", Size::new(800, 600))
    else {
        return false;
    };
    let Ok(mut cli) = ConnectedXdgClient::connect(&mut display) else {
        return false;
    };
    for _ in 0..4 {
        pump_server_only(&mut display, &mut state);
        let _ = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
    }
    let (Some(comp), Some(wm), Some(exp), Some(imp)) = (
        cli.data.compositor.clone(),
        cli.data.wm_base.clone(),
        cli.data.exporter.clone(),
        cli.data.importer.clone(),
    ) else {
        return false;
    };
    let surf = comp.create_surface(&cli.qh, ());
    let xdg = wm.get_xdg_surface(&surf, &cli.qh, (false, 1));
    let _tl = xdg.get_toplevel(&cli.qh, 1);
    surf.commit();
    let _exported = exp.export_toplevel(&surf, &cli.qh, ());
    for _ in 0..6 {
        let _ = cli.conn.flush();
        pump_server_only(&mut display, &mut state);
        let _ = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
    }
    let Some(handle) = cli.data.exported_handles.pop_front() else {
        return false;
    };
    let imported = imp.import_toplevel(handle, &cli.qh, ());
    imported.set_parent_of(&surf);
    let _ = cli.conn.flush();
    let _ = display.dispatch_clients(&mut state);
    false
}

fn probe_foreign_self_parent(app: &mut XdgApp) -> Result<(), Failure> {
    let deadlocked = *SELF_PARENT_DEADLOCKS.get_or_init(run_real_self_parent_deadlock_probe);
    if deadlocked {
        let mut f = Failure::known_bug("xdg-foreign-self-parent-deadlock").with_issue("#833");
        f.message = "zxdg_imported_v2.set_parent_of(self_surface) deadlocks compositor: delegate_xdg_foreign! calls smithay::wayland::xdg_foreign::handlers::SetParentOf which runs is_valid_parent(&child, parent) -> get_role(parent) -> with_states(parent) inside with_states(&child), re-locking child's non-reentrant SurfaceData mutex".to_owned();
        app.known_bug_hit = Some(f);
    }
    Ok(())
}

fn change_output_scale(app: &mut XdgApp, scale_120: u32) -> Result<(), Failure> {
    let Some(mut info) = app.state.primary_output_info().cloned() else {
        return Ok(());
    };
    info.scale_120 = scale_120;
    app.state.configure_primary_output(info);
    app.expected_scale_120 = scale_120;
    app.pump_all();
    Ok(())
}

pub fn has_live_surface(win: &kylver_compositor::xwayland::ManagedWindow) -> bool {
    use smithay::reexports::wayland_server::Resource;
    win.wl_surface().is_some_and(|s| s.is_alive())
}
