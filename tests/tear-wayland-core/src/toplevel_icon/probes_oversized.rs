// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_compositor::toplevel_icon::{MAX_STORED_ICON_DIMENSION, MAX_TOPLEVEL_ICON_DIMENSION};
use smithay::reexports::wayland_server::backend::ClientId;
use tear_host::Failure;
use wayland_client::protocol::wl_shm;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1;

use super::ToplevelIconApp;
use super::client::{ConnectedIconClient, create_icon_shm_buffer};
use super::invariants::decode_png_rgba;
use super::probes::{
    create_sparse_shm_buffer, expect_error_code, expect_no_error, map_probe_toplevel, pump_probe,
};

pub(super) fn run_oversized_downscale_786_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let tl = map_probe_toplevel(app, cli, "tear-probe-oversized-786")?;

    let buf = create_icon_shm_buffer(&shm, &qh, 786, 786, wl_shm::Format::Argb8888, 0x8040_0080)?;
    let icon = mgr.create_icon(&qh, ());
    icon.add_buffer(&buf.buffer, 1);
    expect_no_error(pump_probe(app, cli), "probe-786-add")?;

    let expected_bytes = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    let usage = app.state.toplevel_icon.client_quota_usage(&client_id);
    if usage != (1, expected_bytes) {
        return Err(Failure::assert(
            "probe-786-quota",
            format!("expected (1, {expected_bytes}), got {usage:?}"),
        ));
    }

    mgr.set_icon(&tl.toplevel, Some(&icon));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-786-commit")?;

    let win_id = app
        .state
        .find_window_by_app_id("tear-probe-oversized-786")
        .ok_or_else(|| Failure::assert("probe-786-win", "missing window"))?;
    let path = app
        .state
        .toplevel_icon
        .window_icon_path(win_id)
        .map(PathBuf::from)
        .ok_or_else(|| Failure::assert("probe-786-path", "missing icon path"))?;
    let (w, h, rgba) = decode_png_rgba(&path)?;
    if (w, h) != (MAX_STORED_ICON_DIMENSION, MAX_STORED_ICON_DIMENSION)
        || rgba != [128, 0, 255, 128]
    {
        return Err(Failure::assert(
            "probe-786-decoded",
            format!(
                "expected {MAX_STORED_ICON_DIMENSION}x{MAX_STORED_ICON_DIMENSION} [128, 0, 255, 128], got {w}x{h} {rgba:?}"
            ),
        ));
    }
    icon.destroy();
    tl.destroy();
    expect_no_error(pump_probe(app, cli), "probe-786-cleanup")
}

pub(super) fn run_oversized_4096_and_source_keying_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let tl = map_probe_toplevel(app, cli, "tear-probe-oversized-4096")?;

    let big_a = create_sparse_shm_buffer(&shm, &qh, MAX_TOPLEVEL_ICON_DIMENSION as i32)?;
    let big_b = create_sparse_shm_buffer(&shm, &qh, MAX_TOPLEVEL_ICON_DIMENSION as i32)?;
    let exact = create_icon_shm_buffer(&shm, &qh, 256, 256, wl_shm::Format::Argb8888, 0xFF12_3456)?;

    let icon = mgr.create_icon(&qh, ());
    icon.add_buffer(&big_a.buffer, 1);
    icon.add_buffer(&exact.buffer, 1);
    expect_no_error(pump_probe(app, cli), "probe-4096-add")?;

    let one_stored = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    let usage = app.state.toplevel_icon.client_quota_usage(&client_id);
    if usage != (1, one_stored * 2) {
        return Err(Failure::assert(
            "probe-4096-quota",
            format!("expected (1, {}), got {usage:?}", one_stored * 2),
        ));
    }

    // Replacing 4096@1x with big_b unwatches big_a without touching exact (256@1x).
    icon.add_buffer(&big_b.buffer, 1);
    big_a.destroy();
    expect_no_error(pump_probe(app, cli), "probe-4096-replace-destroy")?;

    mgr.set_icon(&tl.toplevel, Some(&icon));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-4096-commit")?;
    verify_window_icon_rgba(app, "tear-probe-oversized-4096", [0x12, 0x34, 0x56, 0xFF])?;

    // Destroying big_b before icon still raises NoBuffer.
    big_b.destroy();
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::NoBuffer as u32,
        "probe-4096-nobuf",
    )
}

fn verify_window_icon_rgba(
    app: &ToplevelIconApp,
    app_id: &str,
    expected_rgba: [u8; 4],
) -> Result<(), Failure> {
    let win_id = app
        .state
        .find_window_by_app_id(app_id)
        .ok_or_else(|| Failure::assert("probe-4096-win", "missing window"))?;
    let path = app
        .state
        .toplevel_icon
        .window_icon_path(win_id)
        .map(PathBuf::from)
        .ok_or_else(|| Failure::assert("probe-4096-path", "missing icon path"))?;
    let (w, h, rgba) = decode_png_rgba(&path)?;
    if (w, h) != (256, 256) || rgba != expected_rgba {
        return Err(Failure::assert(
            "probe-4096-pixels",
            format!("expected 256x256 {expected_rgba:?}, got {w}x{h} {rgba:?}"),
        ));
    }
    Ok(())
}
