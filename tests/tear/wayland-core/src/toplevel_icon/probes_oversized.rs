// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::path::PathBuf;

use kylver_compositor::toplevel_icon::{MAX_STORED_ICON_DIMENSION, MAX_TOPLEVEL_ICON_DIMENSION};
use rustix::fs::{MemfdFlags, memfd_create};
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

fn create_checker_padded_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &wayland_client::QueueHandle<super::client::IconClientData>,
    dim: i32,
    (offset, row_pad): (i32, i32),
) -> Result<kylver_tear_support::wayland::ShmBuffer, Failure> {
    let stride = dim * 4 + row_pad;
    let pool_len = offset + stride * dim;
    let mut bytes = vec![0xDE_u8; pool_len as usize];
    let white = 0xFFFF_FFFFu32.to_ne_bytes();
    let stale_transparent = 0x00FF_0000u32.to_ne_bytes();
    for y in 0..dim {
        let row_start = (offset + y * stride) as usize;
        for x in 0..dim {
            let px = if (x + y) % 2 == 0 {
                &white
            } else {
                &stale_transparent
            };
            let start = row_start + (x * 4) as usize;
            bytes[start..start + 4].copy_from_slice(px);
        }
    }
    let fd = memfd_create("kylver-tear-oversized-pad", MemfdFlags::CLOEXEC)
        .map_err(|e| Failure::assert("memfd", format!("{e}")))?;
    let mut file = File::from(fd);
    file.write_all(&bytes)
        .map_err(|e| Failure::assert("shm-write", format!("{e}")))?;
    let pool = shm.create_pool(file.as_fd(), pool_len, qh, ());
    let buffer = pool.create_buffer(offset, dim, dim, stride, wl_shm::Format::Argb8888, qh, ());
    Ok(kylver_tear_support::wayland::ShmBuffer {
        _file: file,
        pool,
        buffer,
        width: dim,
        height: dim,
    })
}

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
    verify_window_icon_rgba(app, "tear-probe-oversized-786", [128, 0, 255, 128])?;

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

pub(super) fn run_oversized_padded_premul_and_strided_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let tl = map_probe_toplevel(app, cli, "tear-probe-oversized-pad")?;

    // Unaligned offset=3, row_pad=5, 512x512 alternating white + transparent-stale-red.
    let padded = create_checker_padded_shm_buffer(&shm, &qh, 512, (3, 5))?;
    let icon_pad = mgr.create_icon(&qh, ());
    icon_pad.add_buffer(&padded.buffer, 1);
    mgr.set_icon(&tl.toplevel, Some(&icon_pad));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-oversized-pad-commit")?;
    verify_window_icon_rgba(app, "tear-probe-oversized-pad", [255, 255, 255, 128])?;

    // >1024px (2048x2048) Abgr8888 exercises strided-tap downscaling with non-zero pixels.
    let strided =
        create_icon_shm_buffer(&shm, &qh, 2048, 2048, wl_shm::Format::Abgr8888, 0xFF33_2211)?;
    let icon_strided = mgr.create_icon(&qh, ());
    icon_strided.add_buffer(&strided.buffer, 1);
    mgr.set_icon(&tl.toplevel, Some(&icon_strided));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-oversized-2048-commit")?;
    verify_window_icon_rgba(app, "tear-probe-oversized-pad", [0x11, 0x22, 0x33, 0xFF])?;

    icon_pad.destroy();
    icon_strided.destroy();
    tl.destroy();
    expect_no_error(pump_probe(app, cli), "probe-oversized-pad-cleanup")
}

pub(super) fn run_oversized_multi_selection_and_replacement_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let tl = map_probe_toplevel(app, cli, "tear-probe-oversized-multi")?;

    let buf_786 =
        create_icon_shm_buffer(&shm, &qh, 786, 786, wl_shm::Format::Argb8888, 0xFFFF_0000)?;
    let buf_512_old =
        create_icon_shm_buffer(&shm, &qh, 512, 512, wl_shm::Format::Argb8888, 0xFF00_FF00)?;
    let buf_512_new =
        create_icon_shm_buffer(&shm, &qh, 512, 512, wl_shm::Format::Argb8888, 0xFF00_00FF)?;

    let icon = mgr.create_icon(&qh, ());
    icon.add_buffer(&buf_786.buffer, 1);
    icon.add_buffer(&buf_512_old.buffer, 1);
    icon.add_buffer(&buf_512_new.buffer, 1);
    buf_512_old.destroy();
    expect_no_error(pump_probe(app, cli), "probe-multi-replace-512")?;

    // 512 wins over 786, and replacement blue pixels win over replaced green pixels.
    mgr.set_icon(&tl.toplevel, Some(&icon));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-multi-commit")?;
    verify_window_icon_rgba(app, "tear-probe-oversized-multi", [0, 0, 255, 255])?;

    // Unselected 786 buffer is still watched until icon is destroyed.
    buf_786.destroy();
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::NoBuffer as u32,
        "probe-multi-786-nobuf",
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
        .ok_or_else(|| Failure::assert("probe-oversized-win", "missing window"))?;
    let path = app
        .state
        .toplevel_icon
        .window_icon_path(win_id)
        .map(PathBuf::from)
        .ok_or_else(|| Failure::assert("probe-oversized-path", "missing icon path"))?;
    let (w, h, rgba) = decode_png_rgba(&path)?;
    if (w, h) != (MAX_STORED_ICON_DIMENSION, MAX_STORED_ICON_DIMENSION) || rgba != expected_rgba {
        return Err(Failure::assert(
            "probe-oversized-pixels",
            format!(
                "expected {MAX_STORED_ICON_DIMENSION}x{MAX_STORED_ICON_DIMENSION} {expected_rgba:?}, got {w}x{h} {rgba:?}"
            ),
        ));
    }
    Ok(())
}
