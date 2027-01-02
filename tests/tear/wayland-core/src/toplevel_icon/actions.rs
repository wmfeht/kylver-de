// SPDX-License-Identifier: MIT

use std::io::{Seek as _, SeekFrom, Write as _};

use tear_host::Failure;
use wayland_client::protocol::wl_shm;

use super::client::{
    ActiveIconHandle, BufferPreset, NamePreset, TrackedToplevel, create_icon_shm_buffer,
    create_icon_shm_buffer_padded,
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

fn set_before_map(app: &mut ToplevelIconApp) -> Result<(), Failure> {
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
    let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
        Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
    })?;
    let qh = app.client.qh.clone();

    let wl_surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id(ICON_APP_ID.to_owned());
    toplevel.set_title("Tear PreMap Icon Window".to_owned());

    let icon = mgr.create_icon(&qh, ());
    icon.set_name("org.example.PreMap".to_owned());
    let ibuf = create_icon_shm_buffer(&shm, &qh, 24, 24, wl_shm::Format::Argb8888, 0xFFAA_BBCC)?;
    icon.add_buffer(&ibuf.buffer, 1);
    mgr.set_icon(&toplevel, Some(&icon));
    wl_surface.commit();
    app.pump_all();
    icon.destroy();
    ibuf.destroy();

    let buffer = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF10_2030)?;
    wl_surface.attach(Some(&buffer.buffer), 0, 0);
    wl_surface.commit();
    app.client.toplevel = Some(TrackedToplevel {
        wl_surface,
        xdg_surface,
        toplevel,
        buffer,
    });
    let expected = ExpectedIcon {
        icon_name: Some("org.example.PreMap".to_owned()),
        buffer_size: Some(24),
        rgba: Some([0xAA, 0xBB, 0xCC, 0xFF]),
    };
    app.pending_icon = expected.clone();
    app.committed_icon = expected;
    app.pump_all();
    app.track_current_cached_path();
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
        icon.set_name(name_preset.wire_name());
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

fn set_name_override(
    app: &mut ToplevelIconApp,
    first: NamePreset,
    second: NamePreset,
) -> Result<(), Failure> {
    let Some(ref tl) = app.client.toplevel else {
        return Ok(());
    };
    let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
        Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
    })?;
    let qh = app.client.qh.clone();
    let icon = mgr.create_icon(&qh, ());
    icon.set_name(first.wire_name());
    icon.set_name(second.wire_name());
    mgr.set_icon(&tl.toplevel, Some(&icon));
    replace_active_icon(
        app,
        ActiveIconHandle {
            icon,
            buffers: Vec::new(),
        },
    );
    app.pending_icon = ExpectedIcon {
        icon_name: second.expected(),
        buffer_size: None,
        rgba: None,
    };
    app.pump_all();
    Ok(())
}

fn set_multi_buffer(app: &mut ToplevelIconApp) -> Result<(), Failure> {
    let Some(ref tl) = app.client.toplevel else {
        return Ok(());
    };
    let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
        Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
    })?;
    let shm = app
        .client
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("missing-shm", "wl_shm unbound"))?;
    let qh = app.client.qh.clone();
    let icon = mgr.create_icon(&qh, ());
    let b32 = create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFFFF_0000)?;
    let b64_s1 = create_icon_shm_buffer(&shm, &qh, 64, 64, wl_shm::Format::Argb8888, 0xFF00_FF00)?;
    let b64_s2 = create_icon_shm_buffer(&shm, &qh, 64, 64, wl_shm::Format::Xrgb8888, 0x0012_3456)?;
    let b128 = create_icon_shm_buffer(&shm, &qh, 128, 128, wl_shm::Format::Argb8888, 0xFF00_00FF)?;
    icon.add_buffer(&b32.buffer, 1);
    icon.add_buffer(&b64_s1.buffer, 1);
    icon.add_buffer(&b64_s2.buffer, 2);
    icon.add_buffer(&b128.buffer, 2);
    mgr.set_icon(&tl.toplevel, Some(&icon));
    replace_active_icon(
        app,
        ActiveIconHandle {
            icon,
            buffers: vec![b32, b64_s1, b64_s2, b128],
        },
    );
    app.pending_icon = ExpectedIcon {
        icon_name: None,
        buffer_size: Some(64),
        rgba: Some([0x12, 0x34, 0x56, 0xFF]),
    };
    app.pump_all();
    Ok(())
}

fn set_padded_buffer(app: &mut ToplevelIconApp) -> Result<(), Failure> {
    let Some(ref tl) = app.client.toplevel else {
        return Ok(());
    };
    let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
        Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
    })?;
    let shm = app
        .client
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("missing-shm", "wl_shm unbound"))?;
    let qh = app.client.qh.clone();
    let icon = mgr.create_icon(&qh, ());
    let buf = create_icon_shm_buffer_padded(
        &shm,
        &qh,
        24,
        wl_shm::Format::Argb8888,
        0xFF21_4365,
        16,
        12,
    )?;
    icon.add_buffer(&buf.buffer, 1);
    mgr.set_icon(&tl.toplevel, Some(&icon));
    replace_active_icon(
        app,
        ActiveIconHandle {
            icon,
            buffers: vec![buf],
        },
    );
    app.pending_icon = ExpectedIcon {
        icon_name: None,
        buffer_size: Some(24),
        rgba: Some([0x21, 0x43, 0x65, 0xFF]),
    };
    app.pump_all();
    Ok(())
}

fn set_and_zero_memfd(app: &mut ToplevelIconApp) -> Result<(), Failure> {
    let Some(ref tl) = app.client.toplevel else {
        return Ok(());
    };
    let mgr = app.client.data.icon_mgr.clone().ok_or_else(|| {
        Failure::assert("missing-icon-mgr", "xdg_toplevel_icon_manager_v1 unbound")
    })?;
    let shm = app
        .client
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("missing-shm", "wl_shm unbound"))?;
    let qh = app.client.qh.clone();
    let icon = mgr.create_icon(&qh, ());
    let mut buf = create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF5A_6B7C)?;
    icon.add_buffer(&buf.buffer, 1);
    mgr.set_icon(&tl.toplevel, Some(&icon));
    app.pump_all();
    icon.destroy();
    app.pump_all();
    let len = buf._file.metadata().map(|m| m.len() as usize).unwrap_or(0);
    buf._file
        .seek(SeekFrom::Start(0))
        .and_then(|_| buf._file.write_all(&vec![0u8; len]))
        .map_err(|e| Failure::assert("zero-memfd", format!("zero memfd failed: {e}")))?;
    buf.destroy();
    if let Some(prev) = app.client.active_icon.take() {
        prev.destroy();
    }
    app.pending_icon = ExpectedIcon {
        icon_name: None,
        buffer_size: Some(32),
        rgba: Some([0x5A, 0x6B, 0x7C, 0xFF]),
    };
    app.pump_all();
    Ok(())
}

fn unmap_and_remap(app: &mut ToplevelIconApp) -> Result<(), Failure> {
    let Some((wl_surface, buf)) = app
        .client
        .toplevel
        .as_ref()
        .map(|tl| (tl.wl_surface.clone(), tl.buffer.buffer.clone()))
    else {
        return Ok(());
    };
    app.track_current_cached_path();
    wl_surface.attach(None, 0, 0);
    wl_surface.commit();
    app.pump_all();
    if app.state.toplevel_icon.cached_file_count() != 0 {
        return Err(Failure::assert(
            "unmap-icon-leaked",
            "cached icon PNG remained after null-buffer unmap",
        ));
    }
    for path in &app.prev_cached_paths {
        if path.exists() {
            return Err(Failure::assert(
                "unmap-stale-png",
                format!("icon PNG still exists while unmapped: {path:?}"),
            ));
        }
    }
    wl_surface.attach(Some(&buf), 0, 0);
    wl_surface.commit();
    app.committed_icon = app.pending_icon.clone();
    app.pump_all();
    app.track_current_cached_path();
    Ok(())
}

fn destroy_surface_only(app: &mut ToplevelIconApp) {
    app.track_current_cached_path();
    if let Some(active) = app.client.active_icon.take() {
        active.destroy();
    }
    if let Some(tl) = app.client.toplevel.take() {
        tl.wl_surface.destroy();
        tl.toplevel.destroy();
        tl.xdg_surface.destroy();
        tl.buffer.destroy();
    }
    app.pending_icon = ExpectedIcon::default();
    app.committed_icon = ExpectedIcon::default();
    app.pump_all();
}

pub fn apply_action(app: &mut ToplevelIconApp, action: ToplevelIconAction) -> Result<(), Failure> {
    match action {
        ToplevelIconAction::SetNamed { name } => set_icon(app, Some(name), None),
        ToplevelIconAction::SetNameOverride { first, second } => {
            set_name_override(app, first, second)
        }
        ToplevelIconAction::SetBuffer { buffer } => set_icon(app, None, Some(buffer)),
        ToplevelIconAction::SetMultiBuffer => set_multi_buffer(app),
        ToplevelIconAction::SetPaddedBuffer => set_padded_buffer(app),
        ToplevelIconAction::SetAndZeroMemfd => set_and_zero_memfd(app),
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
        ToplevelIconAction::UnmapAndRemap => unmap_and_remap(app),
        ToplevelIconAction::DestroySurfaceOnly => {
            destroy_surface_only(app);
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
        ToplevelIconAction::SetBeforeMap => set_before_map(app),
        ToplevelIconAction::Probe { kind } => {
            let res = probes::run_probe(app, kind);
            if let Err(ref fail) = res {
                app.recorded_failure = Some(fail.clone());
            }
            res
        }
    }
}
