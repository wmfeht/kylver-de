// SPDX-License-Identifier: MIT

use std::fs::File;
use std::os::fd::AsFd as _;

use rustix::fs::{MemfdFlags, memfd_create};
use tear_host::Failure;
use wayland_client::protocol::wl_shm;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1;

use super::client::{ConnectedIconClient, connect_probe_client, create_icon_shm_buffer};
use super::{IconProbeKind, ToplevelIconApp};
use crate::wl_pump::{pump_client_once, pump_server_only};

fn pump_probe(app: &mut ToplevelIconApp, cli: &mut ConnectedIconClient) -> Option<String> {
    let mut first_err = None;
    for _ in 0..8 {
        let _ = cli.conn.flush();
        pump_server_only(&mut app.display, &mut app.state);
        if let Some(err) = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data)
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    }
    first_err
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

pub fn run_probe(app: &mut ToplevelIconApp, kind: IconProbeKind) -> Result<(), Failure> {
    let (_srv, mut cli) = connect_probe_client(&mut app.display)?;
    let _ = pump_probe(app, &mut cli);
    let qh = cli.qh.clone();
    let mgr = cli
        .data
        .icon_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-icon-mgr", "missing icon manager"))?;
    let shm = cli
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("probe-shm", "missing wl_shm"))?;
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

    match kind {
        IconProbeKind::ImmutableSetName => {
            let surf = comp.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surf, &qh, ());
            let tl = xdg.get_toplevel(&qh, ());
            let icon = mgr.create_icon(&qh, ());
            icon.set_name("first".to_owned());
            mgr.set_icon(&tl, Some(&icon));
            icon.set_name("second".to_owned());
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                xdg_toplevel_icon_v1::Error::Immutable as u32,
                "probe-immutable-name",
            )
        }
        IconProbeKind::ImmutableAddBuffer => {
            let surf = comp.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&surf, &qh, ());
            let tl = xdg.get_toplevel(&qh, ());
            let icon = mgr.create_icon(&qh, ());
            mgr.set_icon(&tl, Some(&icon));
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 1);
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                xdg_toplevel_icon_v1::Error::Immutable as u32,
                "probe-immutable-buffer",
            )
        }
        IconProbeKind::InvalidNonSquareBuffer => {
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 32, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 1);
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
                "probe-non-square",
            )
        }
        IconProbeKind::InvalidNonShmBuffer => {
            let spb = cli
                .data
                .single_pixel
                .clone()
                .ok_or_else(|| Failure::assert("probe-spb", "missing single_pixel manager"))?;
            let icon = mgr.create_icon(&qh, ());
            let buf = spb.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, ());
            icon.add_buffer(&buf, 1);
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
                "probe-non-shm",
            )
        }
        IconProbeKind::InvalidFormat => {
            let icon = mgr.create_icon(&qh, ());
            let fd = memfd_create("kylver-tear-rgb565", MemfdFlags::CLOEXEC)
                .map_err(|e| Failure::assert("memfd", format!("{e}")))?;
            let file = File::from(fd);
            let len = 16 * 16 * 2;
            file.set_len(len as u64)
                .map_err(|e| Failure::assert("set-len", format!("{e}")))?;
            let pool = shm.create_pool(file.as_fd(), len, &qh, ());
            let buf = pool.create_buffer(0, 16, 16, 32, wl_shm::Format::Rgb565, &qh, ());
            icon.add_buffer(&buf, 1);
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                wl_shm::Error::InvalidFormat as u32,
                "probe-invalid-format",
            )
        }
        IconProbeKind::InvalidScale => {
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 0);
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
                "probe-invalid-scale",
            )
        }
        IconProbeKind::NoBufferOnPrematureDestroy => {
            let icon = mgr.create_icon(&qh, ());
            let buf =
                create_icon_shm_buffer(&shm, &qh, 16, 16, wl_shm::Format::Argb8888, 0xFF00_0000)?;
            icon.add_buffer(&buf.buffer, 1);
            let _ = pump_probe(app, &mut cli);
            buf.destroy();
            let err = pump_probe(app, &mut cli);
            expect_error_code(
                err,
                xdg_toplevel_icon_v1::Error::NoBuffer as u32,
                "probe-no-buffer",
            )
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
            if let Some(err) = pump_probe(app, &mut cli) {
                return Err(Failure::assert(
                    "probe-replace-old-destroy",
                    format!("unexpected protocol error after replacing buffer: {err}"),
                ));
            }
            icon.destroy();
            new_buf.destroy();
            Ok(())
        }
    }
}
