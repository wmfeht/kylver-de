// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::os::fd::AsFd as _;
use std::path::PathBuf;

use kylver_compositor::toplevel_icon::{
    MAX_ICON_BUFFERS, MAX_ICON_SCALE, MAX_ICONS_PER_CLIENT, MAX_PENDING_BYTES_PER_CLIENT,
    MAX_TOPLEVEL_ICON_DIMENSION, PREFERRED_ICON_SIZES,
};
use rustix::fs::{MemfdFlags, memfd_create};
use tear_host::Failure;
use wayland_client::protocol::wl_shm;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1;

use super::client::{
    ConnectedIconClient, TrackedToplevel, connect_probe_client, connect_sandboxed_probe_client,
    create_icon_shm_buffer,
};
use super::invariants::decode_png_rgba;
use super::{IconProbeKind, ToplevelIconApp};
use crate::wl_pump::{pump_client_once, pump_server_only};

fn pump_probe(app: &mut ToplevelIconApp, cli: &mut ConnectedIconClient) -> Option<String> {
    pump_probe_all(app, cli).into_iter().next()
}

fn pump_probe_all(app: &mut ToplevelIconApp, cli: &mut ConnectedIconClient) -> Vec<String> {
    let mut errs = Vec::new();
    for _ in 0..8 {
        let _ = cli.conn.flush();
        pump_server_only(&mut app.display, &mut app.state);
        if let Some(err) = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data) {
            errs.push(err);
        }
    }
    errs
}

fn expect_error_code(err: Option<String>, expected_code: u32, label: &str) -> Result<(), Failure> {
    let needle = format!("code: {expected_code}");
    match err {
        Some(ref msg) if msg.contains(&needle) => Ok(()),
        other => Err(Failure::assert(
            label,
            format!("expected protocol error code {expected_code}, got {other:?}"),
        )),
    }
}

fn expect_no_error(err: Option<String>, label: &str) -> Result<(), Failure> {
    match err {
        None => Ok(()),
        Some(msg) => Err(Failure::assert(
            label,
            format!("unexpected protocol error: {msg}"),
        )),
    }
}

fn map_probe_toplevel(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    app_id: &str,
) -> Result<TrackedToplevel, Failure> {
    let qh = cli.qh.clone();
    let comp = cli
        .data
        .compositor
        .clone()
        .ok_or_else(|| Failure::assert("probe-comp", "missing wl_compositor"))?;
    let wm = cli
        .data
        .wm_base
        .clone()
        .ok_or_else(|| Failure::assert("probe-wm", "missing xdg_wm_base"))?;
    let shm = cli
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("probe-shm", "missing wl_shm"))?;
    let wl_surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_app_id(app_id.to_owned());
    toplevel.set_title(app_id.to_owned());
    wl_surface.commit();
    let _ = pump_probe(app, cli);
    let buffer = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
    wl_surface.attach(Some(&buffer.buffer), 0, 0);
    wl_surface.commit();
    let _ = pump_probe(app, cli);
    Ok(TrackedToplevel {
        wl_surface,
        xdg_surface,
        toplevel,
        buffer,
    })
}

fn create_sparse_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &wayland_client::QueueHandle<super::client::IconClientData>,
    dim: i32,
) -> Result<crate::wl_pump::ShmBuffer, Failure> {
    let stride = dim * 4;
    let len = (stride as usize) * (dim as usize);
    let fd = memfd_create("kylver-tear-sparse", MemfdFlags::CLOEXEC)
        .map_err(|e| Failure::assert("memfd", format!("{e}")))?;
    let file = File::from(fd);
    file.set_len(len as u64)
        .map_err(|e| Failure::assert("set-len", format!("{e}")))?;
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let buffer = pool.create_buffer(0, dim, dim, stride, wl_shm::Format::Argb8888, qh, ());
    Ok(crate::wl_pump::ShmBuffer {
        _file: file,
        pool,
        buffer,
        width: dim,
        height: dim,
    })
}

fn run_immutable_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    kind: IconProbeKind,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let comp = cli.data.compositor.clone().unwrap();
    let wm = cli.data.wm_base.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    let icon = mgr.create_icon(&qh, ());
    match kind {
        IconProbeKind::ImmutableSetName => {
            icon.set_name("first".to_owned());
            mgr.set_icon(&tl, Some(&icon));
            icon.set_name("second".to_owned());
            expect_error_code(
                pump_probe(app, cli),
                xdg_toplevel_icon_v1::Error::Immutable as u32,
                "probe-immutable-name",
            )
        }
        IconProbeKind::ImmutableEmptyIconSetName => {
            mgr.set_icon(&tl, Some(&icon));
            icon.set_name("after-empty".to_owned());
            expect_error_code(
                pump_probe(app, cli),
                xdg_toplevel_icon_v1::Error::Immutable as u32,
                "probe-immutable-empty-name",
            )
        }
        IconProbeKind::ImmutableAddBuffer => {
            mgr.set_icon(&tl, Some(&icon));
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 1);
            expect_error_code(
                pump_probe(app, cli),
                xdg_toplevel_icon_v1::Error::Immutable as u32,
                "probe-immutable-buffer",
            )
        }
        _ => unreachable!(),
    }
}

fn run_invalid_buffer_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    kind: IconProbeKind,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let icon = mgr.create_icon(&qh, ());
    let invalid = xdg_toplevel_icon_v1::Error::InvalidBuffer as u32;
    match kind {
        IconProbeKind::InvalidNonSquareBuffer => {
            let buf =
                create_icon_shm_buffer(&shm, &qh, 32, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 1);
            expect_error_code(pump_probe(app, cli), invalid, "probe-non-square")
        }
        IconProbeKind::InvalidNonShmBuffer => {
            let spb = cli
                .data
                .single_pixel
                .clone()
                .ok_or_else(|| Failure::assert("probe-spb", "missing single_pixel manager"))?;
            let buf = spb.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, ());
            icon.add_buffer(&buf, 1);
            expect_error_code(pump_probe(app, cli), invalid, "probe-non-shm")
        }
        IconProbeKind::InvalidFormat => {
            let fd = memfd_create("kylver-tear-rgb565", MemfdFlags::CLOEXEC)
                .map_err(|e| Failure::assert("memfd", format!("{e}")))?;
            let file = File::from(fd);
            let len = 16 * 16 * 2;
            file.set_len(len as u64)
                .map_err(|e| Failure::assert("set-len", format!("{e}")))?;
            let pool = shm.create_pool(file.as_fd(), len, &qh, ());
            let buf = pool.create_buffer(0, 16, 16, 32, wl_shm::Format::Rgb565, &qh, ());
            icon.add_buffer(&buf, 1);
            expect_error_code(
                pump_probe(app, cli),
                wl_shm::Error::InvalidFormat as u32,
                "probe-invalid-format",
            )
        }
        IconProbeKind::InvalidScale => {
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 0);
            expect_error_code(pump_probe(app, cli), invalid, "probe-invalid-scale")
        }
        IconProbeKind::InvalidScaleNegative => {
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, -1);
            expect_error_code(pump_probe(app, cli), invalid, "probe-invalid-scale-neg")
        }
        IconProbeKind::InvalidScaleTooLarge => {
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, MAX_ICON_SCALE + 1);
            expect_error_code(pump_probe(app, cli), invalid, "probe-invalid-scale-max")
        }
        IconProbeKind::InvalidOversized513 => {
            let buf =
                create_sparse_shm_buffer(&shm, &qh, (MAX_TOPLEVEL_ICON_DIMENSION + 1) as i32)?;
            icon.add_buffer(&buf.buffer, 1);
            expect_error_code(pump_probe(app, cli), invalid, "probe-oversized-513")
        }
        IconProbeKind::InvalidTooManyBuffers => {
            let mut held = Vec::with_capacity(MAX_ICON_BUFFERS + 2);
            for i in 0..MAX_ICON_BUFFERS {
                let buf = create_sparse_shm_buffer(&shm, &qh, (16 + i) as i32)?;
                icon.add_buffer(&buf.buffer, 1);
                held.push(buf);
            }
            let repl = create_sparse_shm_buffer(&shm, &qh, 16)?;
            icon.add_buffer(&repl.buffer, 1);
            held.push(repl);
            expect_no_error(pump_probe(app, cli), "probe-replace-at-max-buffers")?;
            let extra = create_sparse_shm_buffer(&shm, &qh, (16 + MAX_ICON_BUFFERS) as i32)?;
            icon.add_buffer(&extra.buffer, 1);
            expect_error_code(pump_probe(app, cli), invalid, "probe-too-many-buffers")
        }
        IconProbeKind::InvalidTotalBytesExceeded => {
            let mut held = Vec::with_capacity(6);
            for s in 1..=4 {
                let buf = create_sparse_shm_buffer(&shm, &qh, MAX_TOPLEVEL_ICON_DIMENSION as i32)?;
                icon.add_buffer(&buf.buffer, s);
                held.push(buf);
            }
            let repl = create_sparse_shm_buffer(&shm, &qh, MAX_TOPLEVEL_ICON_DIMENSION as i32)?;
            icon.add_buffer(&repl.buffer, 4);
            held.push(repl);
            expect_no_error(pump_probe(app, cli), "probe-replace-at-max-bytes")?;
            let extra = create_sparse_shm_buffer(&shm, &qh, MAX_TOPLEVEL_ICON_DIMENSION as i32)?;
            icon.add_buffer(&extra.buffer, 5);
            expect_error_code(pump_probe(app, cli), invalid, "probe-total-bytes-exceeded")
        }
        IconProbeKind::TruncatedShmPool => {
            let fd = memfd_create("kylver-tear-trunc", MemfdFlags::CLOEXEC)
                .map_err(|e| Failure::assert("memfd", format!("{e}")))?;
            let file = File::from(fd);
            let len = 16 * 16 * 4;
            file.set_len(len as u64)
                .map_err(|e| Failure::assert("set-len", format!("{e}")))?;
            let pool = shm.create_pool(file.as_fd(), len, &qh, ());
            let buf = pool.create_buffer(0, 16, 16, 64, wl_shm::Format::Argb8888, &qh, ());
            let _ = pump_probe(app, cli);
            file.set_len(0)
                .map_err(|e| Failure::assert("trunc", format!("{e}")))?;
            icon.add_buffer(&buf, 1);
            let errs = pump_probe_all(app, cli);
            if errs.iter().any(|m| m.contains("xdg_toplevel_icon_v1")) {
                return Err(Failure::assert(
                    "probe-truncated-shm-conflict",
                    format!("BadMap posted conflicting xdg_toplevel_icon_v1 error: {errs:?}"),
                ));
            }
            let invalid_fd = wl_shm::Error::InvalidFd as u32;
            let needle = format!("code: {invalid_fd}");
            if errs.is_empty() || !errs.iter().all(|m| m.contains(&needle)) {
                return Err(Failure::assert(
                    "probe-truncated-shm",
                    format!("expected only wl_shm InvalidFd ({needle}), got {errs:?}"),
                ));
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

fn run_buffer_refcount_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    kind: IconProbeKind,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let no_buf = xdg_toplevel_icon_v1::Error::NoBuffer as u32;
    match kind {
        IconProbeKind::NoBufferOnPrematureDestroy => {
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 1);
            let _ = pump_probe(app, cli);
            buf.destroy();
            expect_error_code(pump_probe(app, cli), no_buf, "probe-no-buffer")
        }
        IconProbeKind::NoBufferAfterSetIcon => {
            let tl = map_probe_toplevel(app, cli, "tear-probe-nobuf-imm")?;
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF11_2233)?;
            icon.add_buffer(&buf.buffer, 1);
            mgr.set_icon(&tl.toplevel, Some(&icon));
            let _ = pump_probe(app, cli);
            buf.destroy();
            expect_error_code(pump_probe(app, cli), no_buf, "probe-no-buffer-immutable")
        }
        IconProbeKind::NoBufferDuplicateSameBufRefcount => {
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF11_2233)?;
            icon.add_buffer(&buf.buffer, 1);
            icon.add_buffer(&buf.buffer, 1);
            let _ = pump_probe(app, cli);
            buf.destroy();
            expect_error_code(pump_probe(app, cli), no_buf, "probe-dup-same-buf-refcount")
        }
        IconProbeKind::NoBufferReplaceOneOfTwoScales => {
            let icon = mgr.create_icon(&qh, ());
            let buf1 =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF11_1111)?;
            let buf2 =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF22_2222)?;
            icon.add_buffer(&buf1.buffer, 1);
            icon.add_buffer(&buf1.buffer, 2);
            icon.add_buffer(&buf2.buffer, 1);
            let _ = pump_probe(app, cli);
            buf1.destroy();
            expect_error_code(pump_probe(app, cli), no_buf, "probe-replace-one-scale")
        }
        IconProbeKind::ReplaceSameSizeAllowsOldDestroy => {
            let icon = mgr.create_icon(&qh, ());
            let old_buf =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF11_1111)?;
            let new_buf =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF22_2222)?;
            icon.add_buffer(&old_buf.buffer, 1);
            icon.add_buffer(&new_buf.buffer, 1);
            old_buf.destroy();
            expect_no_error(pump_probe(app, cli), "probe-replace-old-destroy")?;
            icon.destroy();
            new_buf.destroy();
            Ok(())
        }
        IconProbeKind::ReplaceBothScalesAllowsOldDestroy => {
            let icon = mgr.create_icon(&qh, ());
            let buf1 =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF11_1111)?;
            let buf2 =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF22_2222)?;
            let buf3 =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF33_3333)?;
            icon.add_buffer(&buf1.buffer, 1);
            icon.add_buffer(&buf1.buffer, 2);
            icon.add_buffer(&buf2.buffer, 1);
            icon.add_buffer(&buf3.buffer, 2);
            buf1.destroy();
            expect_no_error(pump_probe(app, cli), "probe-replace-both-scales")?;
            icon.destroy();
            buf2.destroy();
            buf3.destroy();
            Ok(())
        }
        IconProbeKind::NoBufferSharedAcrossTwoIcons => {
            let icon1 = mgr.create_icon(&qh, ());
            let icon2 = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF44_5566)?;
            icon1.add_buffer(&buf.buffer, 1);
            icon2.add_buffer(&buf.buffer, 1);
            icon1.destroy();
            let _ = pump_probe(app, cli);
            buf.destroy();
            expect_error_code(pump_probe(app, cli), no_buf, "probe-shared-buf-two-icons")
        }
        _ => unreachable!(),
    }
}

fn run_lifecycle_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    kind: IconProbeKind,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    match kind {
        IconProbeKind::DestroyImmutableIconBeforeBufferAndCommit => {
            let tl = map_probe_toplevel(app, cli, "tear-probe-imm-destroy")?;
            let icon = mgr.create_icon(&qh, ());
            let mut buf =
                create_icon_shm_buffer(&shm, &qh, 32, 32, wl_shm::Format::Argb8888, 0xFF33_6699)?;
            icon.add_buffer(&buf.buffer, 1);
            mgr.set_icon(&tl.toplevel, Some(&icon));
            icon.destroy();
            let _ = pump_probe(app, cli);
            let len = buf._file.metadata().map(|m| m.len() as usize).unwrap_or(0);
            buf._file
                .seek(SeekFrom::Start(0))
                .and_then(|_| buf._file.write_all(&vec![0u8; len]))
                .map_err(|e| Failure::assert("zero-memfd", format!("{e}")))?;
            buf.destroy();
            tl.wl_surface.commit();
            expect_no_error(pump_probe(app, cli), "probe-imm-destroy-before-commit")?;
            let win_id = app
                .state
                .find_window_by_app_id("tear-probe-imm-destroy")
                .ok_or_else(|| Failure::assert("probe-win", "missing probe window"))?;
            let path = PathBuf::from(
                app.state
                    .toplevel_icon
                    .window_icon_path(win_id)
                    .ok_or_else(|| Failure::assert("probe-png", "missing probe icon path"))?,
            );
            let (w, h, rgba) = decode_png_rgba(&path)?;
            if (w, h) != (32, 32) || rgba != [0x33, 0x66, 0x99, 0xFF] {
                return Err(Failure::assert(
                    "probe-imm-pixels",
                    format!("unexpected pixels {w}x{h} {rgba:?}"),
                ));
            }
            tl.destroy();
            let _ = pump_probe(app, cli);
            if path.exists() {
                return Err(Failure::assert("probe-imm-leak", "probe PNG leaked"));
            }
            Ok(())
        }
        IconProbeKind::ManagerDestroyLeavesLiveIcon => {
            let tl = map_probe_toplevel(app, cli, "tear-probe-mgr-destroy")?;
            let (global_name, global_ver) = cli.data.icon_mgr_global.unwrap();
            let reg = cli.data.registry.clone().unwrap();
            let icon = mgr.create_icon(&qh, ());
            mgr.destroy();
            icon.set_name("org.example.AfterMgrDestroy".to_owned());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFFAB_CDEF)?;
            icon.add_buffer(&buf.buffer, 1);
            let mgr2: XdgToplevelIconManagerV1 = reg.bind(global_name, global_ver.min(1), &qh, ());
            mgr2.set_icon(&tl.toplevel, Some(&icon));
            tl.wl_surface.commit();
            expect_no_error(pump_probe(app, cli), "probe-mgr-destroy")?;
            let win_id = app
                .state
                .find_window_by_app_id("tear-probe-mgr-destroy")
                .ok_or_else(|| Failure::assert("probe-mgr-win", "missing window"))?;
            let (name, path_opt) = app.state.toplevel_icon.window_icon_metadata(win_id);
            if name.as_deref() != Some("org.example.AfterMgrDestroy") {
                return Err(Failure::assert(
                    "probe-mgr-name",
                    format!("unexpected name {name:?}"),
                ));
            }
            let path = PathBuf::from(
                path_opt.ok_or_else(|| Failure::assert("probe-mgr-png", "missing PNG path"))?,
            );
            let (w, h, rgba) = decode_png_rgba(&path)?;
            if (w, h) != (16, 16) || rgba != [0xAB, 0xCD, 0xEF, 0xFF] {
                return Err(Failure::assert(
                    "probe-mgr-pixels",
                    format!("unexpected pixels {w}x{h} {rgba:?}"),
                ));
            }
            icon.destroy();
            buf.destroy();
            tl.destroy();
            let _ = pump_probe(app, cli);
            Ok(())
        }
        IconProbeKind::SharedIconTwoToplevels => {
            let before_files = app.state.toplevel_icon.cached_file_count();
            let tl1 = map_probe_toplevel(app, cli, "tear-probe-shared-1")?;
            let tl2 = map_probe_toplevel(app, cli, "tear-probe-shared-2")?;
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 24, 24, wl_shm::Format::Argb8888, 0xFF77_8899)?;
            icon.add_buffer(&buf.buffer, 1);
            mgr.set_icon(&tl1.toplevel, Some(&icon));
            mgr.set_icon(&tl2.toplevel, Some(&icon));
            icon.destroy();
            buf.destroy();
            tl1.wl_surface.commit();
            tl2.wl_surface.commit();
            expect_no_error(pump_probe(app, cli), "probe-shared-icon")?;
            let w1 = app
                .state
                .find_window_by_app_id("tear-probe-shared-1")
                .ok_or_else(|| Failure::assert("probe-shared-w1", "missing w1"))?;
            let w2 = app
                .state
                .find_window_by_app_id("tear-probe-shared-2")
                .ok_or_else(|| Failure::assert("probe-shared-w2", "missing w2"))?;
            let p1 = PathBuf::from(
                app.state
                    .toplevel_icon
                    .window_icon_path(w1)
                    .ok_or_else(|| Failure::assert("probe-shared-p1", "missing p1"))?,
            );
            let p2 = PathBuf::from(
                app.state
                    .toplevel_icon
                    .window_icon_path(w2)
                    .ok_or_else(|| Failure::assert("probe-shared-p2", "missing p2"))?,
            );
            if p1 != p2 {
                return Err(Failure::assert(
                    "probe-shared-dedup-path",
                    format!(
                        "identical icon buffers must deduplicate PNG path: p1={p1:?} p2={p2:?}"
                    ),
                ));
            }
            if app.state.toplevel_icon.cached_file_count() != before_files + 1 {
                return Err(Failure::assert(
                    "probe-shared-dedup-count",
                    format!(
                        "expected {} cached files, got {}",
                        before_files + 1,
                        app.state.toplevel_icon.cached_file_count()
                    ),
                ));
            }
            tl1.destroy();
            let _ = pump_probe(app, cli);
            if !p2.exists() || app.state.toplevel_icon.cached_file_count() != before_files + 1 {
                return Err(Failure::assert(
                    "probe-shared-refcount-alive",
                    format!(
                        "shared PNG must remain alive until second toplevel closes: exists={} count={}",
                        p2.exists(),
                        app.state.toplevel_icon.cached_file_count()
                    ),
                ));
            }
            let (_, _, rgba) = decode_png_rgba(&p2)?;
            if rgba != [0x77, 0x88, 0x99, 0xFF] {
                return Err(Failure::assert(
                    "probe-shared-p2-pixels",
                    format!("unexpected p2 pixels {rgba:?}"),
                ));
            }
            tl2.destroy();
            let _ = pump_probe(app, cli);
            if p2.exists() || app.state.toplevel_icon.cached_file_count() != before_files {
                return Err(Failure::assert(
                    "probe-shared-p2-leak",
                    format!(
                        "shared PNG leaked after both toplevels destroyed: exists={} count={}",
                        p2.exists(),
                        app.state.toplevel_icon.cached_file_count()
                    ),
                ));
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

fn run_sandbox_probe(
    app: &mut ToplevelIconApp,
    creator_id: smithay::reexports::wayland_server::backend::ClientId,
) -> Result<(), Failure> {
    let (_sbx_srv, mut sbx) = connect_sandboxed_probe_client(&mut app.display, creator_id)?;
    let _ = pump_probe(app, &mut sbx);
    if sbx.data.icon_mgr_global.map(|(_, v)| v) != Some(1)
        || sbx.data.icon_sizes != PREFERRED_ICON_SIZES
        || sbx.data.icon_done_count != 1
    {
        return Err(Failure::assert(
            "probe-sandbox-global",
            format!(
                "sandboxed client saw global={:?} sizes={:?} done={}",
                sbx.data.icon_mgr_global, sbx.data.icon_sizes, sbx.data.icon_done_count
            ),
        ));
    }
    let tl = map_probe_toplevel(app, &mut sbx, "tear-probe-sandbox")?;
    let mgr = sbx.data.icon_mgr.clone().unwrap();
    let shm = sbx.data.shm.clone().unwrap();
    let qh = sbx.qh.clone();
    let icon = mgr.create_icon(&qh, ());
    let buf = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF13_579B)?;
    icon.add_buffer(&buf.buffer, 1);
    mgr.set_icon(&tl.toplevel, Some(&icon));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, &mut sbx), "probe-sandbox-commit")?;
    let win_id = app
        .state
        .find_window_by_app_id("tear-probe-sandbox")
        .ok_or_else(|| Failure::assert("probe-sbx-win", "missing sandbox window"))?;
    let path = PathBuf::from(
        app.state
            .toplevel_icon
            .window_icon_path(win_id)
            .ok_or_else(|| Failure::assert("probe-sbx-png", "missing sandbox PNG"))?,
    );
    let (_, _, rgba) = decode_png_rgba(&path)?;
    if rgba != [0x13, 0x57, 0x9B, 0xFF] {
        return Err(Failure::assert(
            "probe-sbx-pixels",
            format!("unexpected sandbox pixels {rgba:?}"),
        ));
    }
    icon.destroy();
    buf.destroy();
    tl.destroy();
    let _ = pump_probe(app, &mut sbx);
    if path.exists() {
        return Err(Failure::assert("probe-sbx-leak", "sandbox PNG leaked"));
    }
    Ok(())
}

fn run_disconnect_probe(app: &mut ToplevelIconApp, kind: IconProbeKind) -> Result<(), Failure> {
    let before = app.state.toplevel_icon.cached_file_count();
    let (srv, mut cli) = connect_probe_client(&mut app.display)?;
    let _ = pump_probe(app, &mut cli);
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let qh = cli.qh.clone();

    let leaked_path = match kind {
        IconProbeKind::ClientDisconnectCleanup => {
            let tl = map_probe_toplevel(app, &mut cli, "tear-probe-disconnect")?;
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF24_68AC)?;
            icon.add_buffer(&buf.buffer, 1);
            mgr.set_icon(&tl.toplevel, Some(&icon));
            tl.wl_surface.commit();
            expect_no_error(pump_probe(app, &mut cli), "probe-disconnect-commit")?;
            let win_id = app
                .state
                .find_window_by_app_id("tear-probe-disconnect")
                .ok_or_else(|| Failure::assert("probe-disc-win", "missing disconnect window"))?;
            let path = PathBuf::from(
                app.state
                    .toplevel_icon
                    .window_icon_path(win_id)
                    .ok_or_else(|| Failure::assert("probe-disc-png", "missing disconnect PNG"))?,
            );
            if !path.exists() {
                return Err(Failure::assert("probe-disc-missing", "PNG not written"));
            }
            // Intentionally drop client, icon, buffer, and toplevel without destroy requests.
            drop(tl);
            drop(icon);
            drop(buf);
            Some(path)
        }
        IconProbeKind::ClientDisconnectWithActiveIcon => {
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF24_68AC)?;
            icon.add_buffer(&buf.buffer, 1);
            let _ = pump_probe(app, &mut cli);
            drop(icon);
            drop(buf);
            None
        }
        _ => unreachable!(),
    };
    drop(cli);
    drop(srv);
    pump_server_only(&mut app.display, &mut app.state);
    pump_server_only(&mut app.display, &mut app.state);
    if let Some(path) = leaked_path
        && path.exists()
    {
        return Err(Failure::assert(
            "probe-disconnect-leak",
            format!("PNG survived abrupt client disconnect: {path:?}"),
        ));
    }
    if app.state.toplevel_icon.cached_file_count() != before {
        return Err(Failure::assert(
            "probe-disconnect-count",
            format!(
                "cached_file_count changed across disconnect: before={before} after={}",
                app.state.toplevel_icon.cached_file_count()
            ),
        ));
    }
    Ok(())
}

pub fn run_probe(app: &mut ToplevelIconApp, kind: IconProbeKind) -> Result<(), Failure> {
    if matches!(
        kind,
        IconProbeKind::ClientDisconnectCleanup | IconProbeKind::ClientDisconnectWithActiveIcon
    ) {
        return run_disconnect_probe(app, kind);
    }
    let (srv, mut cli) = connect_probe_client(&mut app.display)?;
    let _ = pump_probe(app, &mut cli);
    if cli.data.icon_mgr.is_none()
        || cli.data.shm.is_none()
        || cli.data.compositor.is_none()
        || cli.data.wm_base.is_none()
    {
        return Err(Failure::assert(
            "probe-globals",
            "missing required Wayland globals",
        ));
    }
    let res = match kind {
        IconProbeKind::ImmutableSetName
        | IconProbeKind::ImmutableAddBuffer
        | IconProbeKind::ImmutableEmptyIconSetName => run_immutable_probe(app, &mut cli, kind),
        IconProbeKind::InvalidNonSquareBuffer
        | IconProbeKind::InvalidNonShmBuffer
        | IconProbeKind::InvalidFormat
        | IconProbeKind::InvalidScale
        | IconProbeKind::InvalidScaleNegative
        | IconProbeKind::InvalidScaleTooLarge
        | IconProbeKind::InvalidOversized513
        | IconProbeKind::InvalidTooManyBuffers
        | IconProbeKind::InvalidTotalBytesExceeded
        | IconProbeKind::TruncatedShmPool => run_invalid_buffer_probe(app, &mut cli, kind),
        IconProbeKind::NoBufferOnPrematureDestroy
        | IconProbeKind::NoBufferAfterSetIcon
        | IconProbeKind::NoBufferDuplicateSameBufRefcount
        | IconProbeKind::NoBufferReplaceOneOfTwoScales
        | IconProbeKind::ReplaceSameSizeAllowsOldDestroy
        | IconProbeKind::ReplaceBothScalesAllowsOldDestroy
        | IconProbeKind::NoBufferSharedAcrossTwoIcons => {
            run_buffer_refcount_probe(app, &mut cli, kind)
        }
        IconProbeKind::DestroyImmutableIconBeforeBufferAndCommit
        | IconProbeKind::ManagerDestroyLeavesLiveIcon
        | IconProbeKind::SharedIconTwoToplevels => run_lifecycle_probe(app, &mut cli, kind),
        IconProbeKind::SandboxVisibilityAndIcon => run_sandbox_probe(app, srv.id()),
        IconProbeKind::PerClientLiveIconCap => run_live_icon_cap_probe(app, &mut cli, srv.id()),
        IconProbeKind::PendingByteCapAndFreezeClearsBuilder => {
            run_pending_byte_cap_probe(app, &mut cli, srv.id())
        }
        IconProbeKind::DeadWatcherPrunedAndUnmappedDedup => {
            run_watcher_prune_and_unmapped_dedup_probe(app, &mut cli)
        }
        IconProbeKind::RetainedUnmappedRgbaQuota => {
            run_retained_unmapped_rgba_quota_probe(app, &mut cli, srv.id())
        }
        IconProbeKind::ClientDisconnectCleanup | IconProbeKind::ClientDisconnectWithActiveIcon => {
            unreachable!()
        }
    };
    let cid = srv.id();
    drop(cli);
    drop(srv);
    pump_server_only(&mut app.display, &mut app.state);
    pump_server_only(&mut app.display, &mut app.state);
    res?;
    if matches!(
        kind,
        IconProbeKind::PerClientLiveIconCap
            | IconProbeKind::PendingByteCapAndFreezeClearsBuilder
            | IconProbeKind::DeadWatcherPrunedAndUnmappedDedup
            | IconProbeKind::RetainedUnmappedRgbaQuota
    ) && app.state.toplevel_icon.client_quota_usage(&cid) != (0, 0)
    {
        return Err(Failure::assert(
            "probe-quota-reset-on-disconnect",
            format!(
                "expected quota (0, 0) after disconnect, got {:?}",
                app.state.toplevel_icon.client_quota_usage(&cid)
            ),
        ));
    }
    Ok(())
}

fn run_live_icon_cap_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: smithay::reexports::wayland_server::backend::ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let tl = map_probe_toplevel(app, cli, "tear-probe-icon-cap")?;
    let buf = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF33_4455)?;
    let mut icons = Vec::with_capacity(MAX_ICONS_PER_CLIENT);
    for _ in 0..MAX_ICONS_PER_CLIENT {
        icons.push(mgr.create_icon(&qh, ()));
    }
    expect_no_error(pump_probe(app, cli), "probe-cap-create-64")?;
    if app.state.toplevel_icon.client_quota_usage(&client_id) != (MAX_ICONS_PER_CLIENT, 0) {
        return Err(Failure::assert(
            "probe-cap-usage-64",
            format!(
                "expected ({MAX_ICONS_PER_CLIENT}, 0), got {:?}",
                app.state.toplevel_icon.client_quota_usage(&client_id)
            ),
        ));
    }

    // Freeing one slot lets a replacement icon stay within quota.
    icons.pop().unwrap().destroy();
    expect_no_error(pump_probe(app, cli), "probe-cap-destroy-one")?;
    let repl = mgr.create_icon(&qh, ());
    repl.add_buffer(&buf.buffer, 1);
    expect_no_error(pump_probe(app, cli), "probe-cap-repl-ok")?;
    icons.push(repl);

    // The 65th live icon ignores set_name, freezes to None, and rejects add_buffer.
    let overflow = mgr.create_icon(&qh, ());
    overflow.set_name("org.example.OverQuota".to_owned());
    mgr.set_icon(&tl.toplevel, Some(&overflow));
    tl.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-cap-overflow-inert-name")?;
    let win_id = app
        .state
        .find_window_by_app_id("tear-probe-icon-cap")
        .ok_or_else(|| Failure::assert("probe-cap-win", "missing window"))?;
    if app.state.toplevel_icon.window_icon_metadata(win_id) != (None, None) {
        return Err(Failure::assert(
            "probe-cap-overflow-set-icon",
            "over-quota icon must resolve to None",
        ));
    }
    overflow.add_buffer(&buf.buffer, 1);
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
        "probe-cap-overflow-add-buffer",
    )
}

fn run_pending_byte_cap_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: smithay::reexports::wayland_server::backend::ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let before_files = app.state.toplevel_icon.cached_file_count();
    let tl = map_probe_toplevel(app, cli, "tear-probe-byte-cap")?;

    let mut bufs = Vec::new();
    let mut icons = Vec::new();
    for _ in 0..4 {
        bufs.push(create_sparse_shm_buffer(
            &shm,
            &qh,
            MAX_TOPLEVEL_ICON_DIMENSION as i32,
        )?);
    }
    for _ in 0..4 {
        let icon = mgr.create_icon(&qh, ());
        for (idx, buf) in bufs.iter().enumerate() {
            icon.add_buffer(&buf.buffer, (idx + 1) as i32);
        }
        icons.push(icon);
    }
    expect_no_error(pump_probe(app, cli), "probe-bytes-fill-16m")?;
    let usage = app.state.toplevel_icon.client_quota_usage(&client_id);
    if usage != (4, MAX_PENDING_BYTES_PER_CLIENT) {
        return Err(Failure::assert(
            "probe-bytes-usage-16m",
            format!("expected (4, {MAX_PENDING_BYTES_PER_CLIENT}), got {usage:?}"),
        ));
    }

    // Freezing icon 0 drops its 3 non-best buffers (3 MiB) and retains best_rgba (1 MiB) without writing to disk yet.
    mgr.set_icon(&tl.toplevel, Some(&icons[0]));
    expect_no_error(pump_probe(app, cli), "probe-bytes-freeze-0")?;
    let after_freeze = app.state.toplevel_icon.client_quota_usage(&client_id);
    if after_freeze != (4, 13 * 1024 * 1024) {
        return Err(Failure::assert(
            "probe-bytes-after-freeze",
            format!("expected (4, 13MiB) after freeze, got {after_freeze:?}"),
        ));
    }
    if app.state.toplevel_icon.cached_file_count() != before_files {
        return Err(Failure::assert(
            "probe-bytes-deferred-encode",
            "freeze must defer PNG encode until commit",
        ));
    }

    // Re-fill back to 16 MiB with 3 buffers on icon 4, then overflow on icon 5.
    let icon4 = mgr.create_icon(&qh, ());
    for (idx, buf) in bufs.iter().take(3).enumerate() {
        icon4.add_buffer(&buf.buffer, (idx + 1) as i32);
    }
    expect_no_error(pump_probe(app, cli), "probe-bytes-refill-16m")?;
    let small = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_1122)?;
    let icon5 = mgr.create_icon(&qh, ());
    icon5.add_buffer(&small.buffer, 1);
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
        "probe-bytes-overflow-error",
    )
}

fn run_watcher_prune_and_unmapped_dedup_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let comp = cli.data.compositor.clone().unwrap();
    let wm = cli.data.wm_base.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let before_files = app.state.toplevel_icon.cached_file_count();
    let before_watchers = app.state.toplevel_icon.watcher_count();

    // Unmapped set_icon + commit must skip disk PNG encode.
    let unmapped_wl = comp.create_surface(&qh, ());
    let unmapped_xdg = wm.get_xdg_surface(&unmapped_wl, &qh, ());
    let unmapped_tl = unmapped_xdg.get_toplevel(&qh, ());
    let buf = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF55_AA33)?;
    let icon_unmapped = mgr.create_icon(&qh, ());
    icon_unmapped.add_buffer(&buf.buffer, 1);
    mgr.set_icon(&unmapped_tl, Some(&icon_unmapped));
    unmapped_wl.commit();
    expect_no_error(pump_probe(app, cli), "probe-unmapped-commit")?;
    if app.state.toplevel_icon.cached_file_count() != before_files {
        return Err(Failure::assert(
            "probe-unmapped-wrote-disk",
            "unmapped toplevel set_icon must not write PNG to disk",
        ));
    }
    icon_unmapped.destroy();
    unmapped_tl.destroy();
    unmapped_xdg.destroy();
    unmapped_wl.destroy();
    expect_no_error(pump_probe(app, cli), "probe-unmapped-destroy")?;

    // Two distinct icon objects with identical RGBA pixels (different scale/name) share one PNG.
    let tl1 = map_probe_toplevel(app, cli, "tear-probe-dedup-1")?;
    let tl2 = map_probe_toplevel(app, cli, "tear-probe-dedup-2")?;
    let i1 = mgr.create_icon(&qh, ());
    i1.set_name("org.example.One".to_owned());
    i1.add_buffer(&buf.buffer, 1);
    let i2 = mgr.create_icon(&qh, ());
    i2.set_name("org.example.Two".to_owned());
    i2.add_buffer(&buf.buffer, 2);
    expect_no_error(pump_probe(app, cli), "probe-dedup-watch")?;
    if app.state.toplevel_icon.watcher_count() != before_watchers + 2 {
        return Err(Failure::assert(
            "probe-watcher-two",
            format!(
                "expected {} watchers, got {}",
                before_watchers + 2,
                app.state.toplevel_icon.watcher_count()
            ),
        ));
    }
    mgr.set_icon(&tl1.toplevel, Some(&i1));
    mgr.set_icon(&tl2.toplevel, Some(&i2));
    tl1.wl_surface.commit();
    tl2.wl_surface.commit();
    expect_no_error(pump_probe(app, cli), "probe-dedup-commit")?;
    let w1 = app
        .state
        .find_window_by_app_id("tear-probe-dedup-1")
        .ok_or_else(|| Failure::assert("probe-dedup-w1", "missing w1"))?;
    let w2 = app
        .state
        .find_window_by_app_id("tear-probe-dedup-2")
        .ok_or_else(|| Failure::assert("probe-dedup-w2", "missing w2"))?;
    let p1 = app
        .state
        .toplevel_icon
        .window_icon_path(w1)
        .map(PathBuf::from);
    let p2 = app
        .state
        .toplevel_icon
        .window_icon_path(w2)
        .map(PathBuf::from);
    if p1.is_none() || p1 != p2 || app.state.toplevel_icon.cached_file_count() != before_files + 1 {
        return Err(Failure::assert(
            "probe-dedup-distinct-icons",
            format!(
                "distinct icons with identical pixels must dedup: p1={p1:?} p2={p2:?} count={}",
                app.state.toplevel_icon.cached_file_count()
            ),
        ));
    }

    // Close toplevels first to confirm dedup refcount cleanup before triggering NoBuffer.
    tl1.destroy();
    tl2.destroy();
    expect_no_error(pump_probe(app, cli), "probe-dedup-close-tls")?;
    if app.state.toplevel_icon.cached_file_count() != before_files {
        return Err(Failure::assert(
            "probe-dedup-cleanup",
            "cached file count not restored after cleanup",
        ));
    }

    // Destroying i1 prunes its watcher before destroying buf triggers NoBuffer on i2.
    i1.destroy();
    expect_no_error(pump_probe(app, cli), "probe-watcher-prune-i1")?;
    if app.state.toplevel_icon.watcher_count() != before_watchers + 1 {
        return Err(Failure::assert(
            "probe-watcher-after-prune",
            format!(
                "expected {} watchers after i1 destroy, got {}",
                before_watchers + 1,
                app.state.toplevel_icon.watcher_count()
            ),
        ));
    }
    buf.destroy();
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::NoBuffer as u32,
        "probe-watcher-i2-nobuf",
    )?;
    if app.state.toplevel_icon.watcher_count() != before_watchers {
        return Err(Failure::assert(
            "probe-watcher-empty",
            "expected dead watchers cleared after buffer destroy",
        ));
    }
    Ok(())
}

fn run_retained_unmapped_rgba_quota_probe(
    app: &mut ToplevelIconApp,
    cli: &mut ConnectedIconClient,
    client_id: smithay::reexports::wayland_server::backend::ClientId,
) -> Result<(), Failure> {
    let qh = cli.qh.clone();
    let mgr = cli.data.icon_mgr.clone().unwrap();
    let comp = cli.data.compositor.clone().unwrap();
    let wm = cli.data.wm_base.clone().unwrap();
    let shm = cli.data.shm.clone().unwrap();
    let before_files = app.state.toplevel_icon.cached_file_count();
    let one_icon_bytes = (MAX_TOPLEVEL_ICON_DIMENSION as usize).pow(2) * 4;
    let max_retained = MAX_PENDING_BYTES_PER_CLIENT / one_icon_bytes;
    let big_buf = create_sparse_shm_buffer(&shm, &qh, MAX_TOPLEVEL_ICON_DIMENSION as i32)?;

    let mut unmapped = Vec::with_capacity(max_retained);
    for idx in 0..max_retained {
        let wl = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&wl, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        let icon = mgr.create_icon(&qh, ());
        icon.add_buffer(&big_buf.buffer, 1);
        if idx == 0 {
            icon.add_buffer(&big_buf.buffer, 2);
            expect_no_error(pump_probe(app, cli), "probe-retained-two-bufs")?;
            let pre_freeze = app.state.toplevel_icon.client_quota_usage(&client_id);
            if pre_freeze != (1, one_icon_bytes * 2) {
                return Err(Failure::assert(
                    "probe-retained-pre-freeze",
                    format!("expected (1, 2MiB), got {pre_freeze:?}"),
                ));
            }
        }
        mgr.set_icon(&tl, Some(&icon));
        icon.destroy();
        expect_no_error(pump_probe(app, cli), "probe-retained-set-and-destroy")?;
        let usage = app.state.toplevel_icon.client_quota_usage(&client_id);
        let expected = (0, one_icon_bytes * (idx + 1));
        if usage != expected {
            return Err(Failure::assert(
                "probe-retained-usage",
                format!("step {idx}: expected {expected:?}, got {usage:?}"),
            ));
        }
        if app.state.toplevel_icon.cached_file_count() != before_files {
            return Err(Failure::assert(
                "probe-retained-no-disk",
                "unmapped retained icon must not write PNG to disk",
            ));
        }
        unmapped.push((wl, xdg, tl));
    }

    // Destroying one unmapped toplevel drops its retained RGBA lease immediately.
    let (wl0, xdg0, tl0) = unmapped.pop().unwrap();
    tl0.destroy();
    xdg0.destroy();
    wl0.destroy();
    expect_no_error(pump_probe(app, cli), "probe-retained-drop-one")?;
    let after_drop = app.state.toplevel_icon.client_quota_usage(&client_id);
    if after_drop != (0, one_icon_bytes * (max_retained - 1)) {
        return Err(Failure::assert(
            "probe-retained-after-drop",
            format!("expected (0, 15MiB), got {after_drop:?}"),
        ));
    }

    // Re-fill back to the cap via another unmapped toplevel, then overflow on the next add_buffer.
    let wl = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&wl, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    let refill = mgr.create_icon(&qh, ());
    refill.add_buffer(&big_buf.buffer, 1);
    mgr.set_icon(&tl, Some(&refill));
    refill.destroy();
    expect_no_error(pump_probe(app, cli), "probe-retained-refill")?;
    unmapped.push((wl, xdg, tl));
    let at_cap = app.state.toplevel_icon.client_quota_usage(&client_id);
    if at_cap != (0, MAX_PENDING_BYTES_PER_CLIENT) {
        return Err(Failure::assert(
            "probe-retained-at-cap",
            format!("expected (0, {MAX_PENDING_BYTES_PER_CLIENT}), got {at_cap:?}"),
        ));
    }

    let small = create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_1122)?;
    let overflow = mgr.create_icon(&qh, ());
    overflow.add_buffer(&small.buffer, 1);
    expect_error_code(
        pump_probe(app, cli),
        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
        "probe-retained-overflow-error",
    )
}
