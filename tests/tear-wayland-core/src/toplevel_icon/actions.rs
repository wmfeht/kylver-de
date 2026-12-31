// SPDX-License-Identifier: MIT

use tear_host::Failure;
use wayland_client::protocol::wl_shm;

use super::client::{
    ActiveIconHandle, BufferPreset, NamePreset, TrackedToplevel, create_icon_shm_buffer,
};
use super::{ExpectedIcon, ICON_APP_ID, ToplevelIconAction, ToplevelIconApp, probes};

pub fn ensure_toplevel(app: &mut ToplevelIconApp) -> Result<(), Failure> {
    if app.client.toplevel.is_some() {
        return Ok(());
    }
    let comp = app
        .client
        .data
        .compositor
        .clone()
        .ok_or_else(|| Failure::assert("missing-compositor", "wl_compositor unbound"))?;
    let wm = app
        .client
        .data
        .wm_base
        .clone()
        .ok_or_else(|| Failure::assert("missing-wm-base", "xdg_wm_base unbound"))?;
    let shm = app
        .client
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("missing-shm", "wl_shm unbound"))?;
    let qh = app.client.qh.clone();

    let wl_surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id(ICON_APP_ID.to_owned());
    toplevel.set_title("Tear Icon Window".to_owned());
    wl_surface.commit();
    app.pump_all();

    let buffer = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF10_2030)?;
    wl_surface.attach(Some(&buffer.buffer), 0, 0);
    wl_surface.commit();
    app.client.toplevel = Some(TrackedToplevel {
        wl_surface,
        xdg_surface,
        toplevel,
        buffer,
    });
    app.pending_icon = ExpectedIcon::default();
    app.committed_icon = ExpectedIcon::default();
    app.pump_all();
    Ok(())
}

fn replace_active_icon(app: &mut ToplevelIconApp, next: ActiveIconHandle) {
    if let Some(prev) = app.client.active_icon.replace(next) {
        prev.destroy();
    }
}

fn set_icon(
    app: &mut ToplevelIconApp,
    name: Option<NamePreset>,
    buffer: Option<BufferPreset>,
) -> Result<(), Failure> {
    let Some(ref tl) = app.client.toplevel else {
        return Ok(());
    };
    let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
        Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
    })?;
    let qh = app.client.qh.clone();
    let icon = mgr.create_icon(&qh, ());
    let mut buffers = Vec::new();
    let mut expected = ExpectedIcon::default();

    if let Some(name_preset) = name {
        icon.set_name(name_preset.wire_name().to_owned());
        expected.icon_name = name_preset.expected();
    }
    if let Some(buf_preset) = buffer {
        let shm = app
            .client
            .data
            .shm
            .clone()
            .ok_or_else(|| Failure::assert("missing-shm", "wl_shm unbound"))?;
        let (dim, format, word, scale, rgba) = buf_preset.spec();
        let buf = create_icon_shm_buffer(&shm, &qh, dim, dim, format, word)?;
        icon.add_buffer(&buf.buffer, scale);
        buffers.push(buf);
        expected.buffer_size = Some(dim as u32);
        expected.rgba = Some(rgba);
    }

    mgr.set_icon(&tl.toplevel, Some(&icon));
    replace_active_icon(app, ActiveIconHandle { icon, buffers });
    app.pending_icon = expected;
    app.pump_all();
    Ok(())
}

pub fn apply_action(app: &mut ToplevelIconApp, action: ToplevelIconAction) -> Result<(), Failure> {
    match action {
        ToplevelIconAction::SetNamed { name } => set_icon(app, Some(name), None),
        ToplevelIconAction::SetBuffer { buffer } => set_icon(app, None, Some(buffer)),
        ToplevelIconAction::SetBoth { name, buffer } => set_icon(app, Some(name), Some(buffer)),
        ToplevelIconAction::SetEmpty => set_icon(app, None, None),
        ToplevelIconAction::Clear => {
            if let Some(ref tl) = app.client.toplevel {
                let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
                    Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
                })?;
                mgr.set_icon(&tl.toplevel, None);
                app.pending_icon = ExpectedIcon::default();
                app.pump_all();
            }
            Ok(())
        }
        ToplevelIconAction::Commit => {
            if let Some(ref tl) = app.client.toplevel {
                tl.wl_surface.commit();
                app.committed_icon = app.pending_icon.clone();
                app.pump_all();
                app.track_current_cached_path();
            }
            Ok(())
        }
        ToplevelIconAction::DestroyIconAndBuffers => {
            if let Some(active) = app.client.active_icon.take() {
                active.destroy();
                app.pump_all();
            }
            Ok(())
        }
        ToplevelIconAction::DestroyToplevel => {
            app.track_current_cached_path();
            if let Some(active) = app.client.active_icon.take() {
                active.destroy();
            }
            if let Some(tl) = app.client.toplevel.take() {
                tl.destroy();
            }
            app.pending_icon = ExpectedIcon::default();
            app.committed_icon = ExpectedIcon::default();
            app.pump_all();
            Ok(())
        }
        ToplevelIconAction::EnsureToplevel => ensure_toplevel(app),
        ToplevelIconAction::Probe { kind } => {
            let res = probes::run_probe(app, kind);
            if let Err(ref fail) = res {
                app.recorded_failure = Some(fail.clone());
            }
            res
        }
    }
}
