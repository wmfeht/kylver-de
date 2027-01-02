// SPDX-License-Identifier: MIT

use kylver_compositor::toplevel_icon::{
    MAX_ICON_TOTAL_BYTES, MAX_PENDING_BYTES_PER_CLIENT, MAX_STORED_ICON_DIMENSION,
};
use smithay::reexports::wayland_server::backend::ClientId;
use tear_host::Failure;
use wayland_client::protocol::wl_shm;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1;

use super::ToplevelIconApp;
use super::client::{ConnectedIconClient, create_icon_shm_buffer};
use super::probes::{
    create_sparse_shm_buffer, expect_error_code, expect_no_error, map_probe_toplevel, pump_probe,
};

fn assert_quota(
    app: &ToplevelIconApp,
    client_id: &ClientId,
    expected: (usize, usize),
    label: &str,
) -> Result<(), Failure> {
    let actual = app.state.toplevel_icon.client_quota_usage(client_id);
    if actual != expected {
        return Err(Failure::assert(
            label,
            format!("expected {expected:?}, got {actual:?}"),
        ));
    }
    Ok(())
}

pub(super) fn run_invalid_total_bytes_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let icon = mgr.create_icon(&qh, ());
    let one_icon_bytes = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    let max_per_icon = (MAX_ICON_TOTAL_BYTES / one_icon_bytes) as i32;
    let mut held = Vec::with_capacity(max_per_icon as usize + 2);
    for s in 1..=max_per_icon {
        let buf = create_sparse_shm_buffer(&shm, &qh, MAX_STORED_ICON_DIMENSION as i32)?;
        icon.add_buffer(&buf.buffer, s);
        held.push(buf);
    }
    let repl = create_sparse_shm_buffer(&shm, &qh, MAX_STORED_ICON_DIMENSION as i32)?;
    icon.add_buffer(&repl.buffer, max_per_icon);
    held.push(repl);
    expect_no_error(pump_probe(app, cli), "probe-replace-at-max-bytes")?;
    let extra = create_sparse_shm_buffer(&shm, &qh, MAX_STORED_ICON_DIMENSION as i32)?;
    icon.add_buffer(&extra.buffer, max_per_icon + 1);
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
        "probe-total-bytes-exceeded",
    )
}

pub(super) fn run_pending_byte_cap_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let before_files = app.state.toplevel_icon.cached_file_count();
    let tl = map_probe_toplevel(app, cli, "tear-probe-byte-cap")?;

    let one_icon_bytes = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    let max_per_icon = MAX_ICON_TOTAL_BYTES / one_icon_bytes;
    let icon_count = MAX_PENDING_BYTES_PER_CLIENT / MAX_ICON_TOTAL_BYTES;
    let mut bufs = Vec::with_capacity(max_per_icon);
    for _ in 0..max_per_icon {
        bufs.push(create_sparse_shm_buffer(
            &shm,
            &qh,
            MAX_STORED_ICON_DIMENSION as i32,
        )?);
    }
    let mut icons = Vec::with_capacity(icon_count);
    for _ in 0..icon_count {
        let icon = mgr.create_icon(&qh, ());
        for (idx, buf) in bufs.iter().enumerate() {
            icon.add_buffer(&buf.buffer, (idx + 1) as i32);
        }
        icons.push(icon);
    }
    expect_no_error(pump_probe(app, cli), "probe-bytes-fill-cap")?;
    assert_quota(
        app,
        &client_id,
        (icon_count, MAX_PENDING_BYTES_PER_CLIENT),
        "probe-bytes-usage-cap",
    )?;

    // Freezing icon 0 drops non-best buffers and retains best_rgba without writing to disk yet.
    mgr.set_icon(&tl.toplevel, Some(&icons[0]));
    expect_no_error(pump_probe(app, cli), "probe-bytes-freeze-0")?;
    let expected_after_freeze = MAX_PENDING_BYTES_PER_CLIENT - (max_per_icon - 1) * one_icon_bytes;
    assert_quota(
        app,
        &client_id,
        (icon_count, expected_after_freeze),
        "probe-bytes-after-freeze",
    )?;
    if app.state.toplevel_icon.cached_file_count() != before_files {
        return Err(Failure::assert(
            "probe-bytes-deferred-encode",
            "freeze must defer PNG encode until commit",
        ));
    }

    let icon_refill = mgr.create_icon(&qh, ());
    for (idx, buf) in bufs.iter().take(max_per_icon - 1).enumerate() {
        icon_refill.add_buffer(&buf.buffer, (idx + 1) as i32);
    }
    expect_no_error(pump_probe(app, cli), "probe-bytes-refill-cap")?;
    let small = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_1122)?;
    let overflow = mgr.create_icon(&qh, ());
    overflow.add_buffer(&small.buffer, 1);
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
        "probe-bytes-overflow-error",
    )
}

fn attach_unmapped_retained_icon(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    big_buf: &kylver_tear_support::wayland::ShmBuffer,
    include_scale_two: bool,
) -> Result<
    (
        wayland_client::protocol::wl_surface::WlSurface,
        wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface,
        wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel,
    ),
    Failure,
> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let comp = cli.data.compositor.clone().unwrap();
    let wm = cli.data.wm_base.clone().unwrap();
    let wl = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&wl, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    let icon = mgr.create_icon(&qh, ());
    icon.add_buffer(&big_buf.buffer, 1);
    if include_scale_two {
        icon.add_buffer(&big_buf.buffer, 2);
        expect_no_error(pump_probe(app, cli), "probe-retained-two-bufs")?;
    }
    mgr.set_icon(&tl, Some(&icon));
    icon.destroy();
    expect_no_error(pump_probe(app, cli), "probe-retained-set-and-destroy")?;
    Ok((wl, xdg, tl))
}

pub(super) fn run_retained_unmapped_rgba_quota_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let before_files = app.state.toplevel_icon.cached_file_count();
    let one_icon_bytes = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    let max_retained = MAX_PENDING_BYTES_PER_CLIENT / one_icon_bytes;
    let big_buf = create_sparse_shm_buffer(&shm, &qh, MAX_STORED_ICON_DIMENSION as i32)?;

    let mut unmapped = Vec::with_capacity(max_retained);
    for idx in 0..max_retained {
        let handle = attach_unmapped_retained_icon(app, cli, &big_buf, idx == 0)?;
        assert_quota(
            app,
            &client_id,
            (0, one_icon_bytes * (idx + 1)),
            "probe-retained-usage",
        )?;
        if app.state.toplevel_icon.cached_file_count() != before_files {
            return Err(Failure::assert(
                "probe-retained-no-disk",
                "unmapped retained icon must not write PNG to disk",
            ));
        }
        unmapped.push(handle);
    }

    let (wl0, xdg0, tl0) = unmapped.pop().unwrap();
    tl0.destroy();
    xdg0.destroy();
    wl0.destroy();
    expect_no_error(pump_probe(app, cli), "probe-retained-drop-one")?;
    assert_quota(
        app,
        &client_id,
        (0, one_icon_bytes * (max_retained - 1)),
        "probe-retained-after-drop",
    )?;

    let refill = attach_unmapped_retained_icon(app, cli, &big_buf, false)?;
    unmapped.push(refill);
    assert_quota(
        app,
        &client_id,
        (0, MAX_PENDING_BYTES_PER_CLIENT),
        "probe-retained-at-cap",
    )?;

    let small = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_1122)?;
    let overflow = mgr.create_icon(&qh, ());
    overflow.add_buffer(&small.buffer, 1);
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
        "probe-retained-overflow-error",
    )
}
