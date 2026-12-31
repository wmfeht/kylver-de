// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;

use kylver_compositor::state::ClientState;
use rustix::fs::{MemfdFlags, memfd_create};
use tear_host::Failure;
use wayland_client::Connection;

use super::clients::{InhibitClientState, pump_queue};
use crate::wire::{
    IsolatedCompositor, decode_u32, drain_raw_events, wl_encode_string, wl_msg_u32s,
};

pub fn probe_already_inhibited_error(comp: &mut IsolatedCompositor) -> Option<Failure> {
    let (_srv, cli) = comp.insert_client(ClientState::default());
    let conn = Connection::from_socket(cli).expect("probe Connection");
    let mut queue = conn.new_event_queue::<InhibitClientState>();
    let qh = queue.handle();
    let mut data = InhibitClientState::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_queue(&conn, &mut queue, &mut data, comp);
    pump_queue(&conn, &mut queue, &mut data, comp);

    let compositor = data.compositor.clone().expect("wl_compositor");
    let mgr = data.inhibit_mgr.clone().expect("inhibit manager");
    let seat = data.seat.clone().expect("wl_seat");
    let surface = compositor.create_surface(&qh, ());

    let first = mgr.inhibit_shortcuts(&surface, &seat, &qh, ());
    pump_queue(&conn, &mut queue, &mut data, comp);
    if let Some(err) = conn.protocol_error() {
        return Some(Failure::assert(
            "first-inhibitor-no-error",
            format!("unexpected error creating first inhibitor: {err:?}"),
        ));
    }

    first.destroy();
    pump_queue(&conn, &mut queue, &mut data, comp);
    let _second = mgr.inhibit_shortcuts(&surface, &seat, &qh, ());
    pump_queue(&conn, &mut queue, &mut data, comp);
    if let Some(err) = conn.protocol_error() {
        return Some(Failure::assert(
            "recreate-after-destroy-no-error",
            format!("unexpected error recreating inhibitor after destroy: {err:?}"),
        ));
    }

    let _dup = mgr.inhibit_shortcuts(&surface, &seat, &qh, ());
    pump_queue(&conn, &mut queue, &mut data, comp);
    let Some(err) = conn.protocol_error() else {
        return Some(Failure::assert(
            "already-inhibited-error-posted",
            "duplicate inhibit_shortcuts for same (wl_surface, wl_seat) did not post protocol error",
        ));
    };
    if err.code != 0 || err.object_interface != "zwp_keyboard_shortcuts_inhibit_manager_v1" {
        return Some(Failure::assert(
            "already-inhibited-error-code",
            format!(
                "expected error 0 on zwp_keyboard_shortcuts_inhibit_manager_v1, got code={} iface={}",
                err.code, err.object_interface
            ),
        ));
    }
    None
}

pub fn probe_manager_destroy_keeps_inhibitor(comp: &mut IsolatedCompositor) -> Option<Failure> {
    let (_srv, cli) = comp.insert_client(ClientState::default());
    let conn = Connection::from_socket(cli).expect("mgr destroy probe Connection");
    let mut queue = conn.new_event_queue::<InhibitClientState>();
    let qh = queue.handle();
    let mut data = InhibitClientState::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_queue(&conn, &mut queue, &mut data, comp);
    pump_queue(&conn, &mut queue, &mut data, comp);

    let compositor = data.compositor.clone().expect("wl_compositor");
    let mgr = data.inhibit_mgr.clone().expect("inhibit manager");
    let seat = data.seat.clone().expect("wl_seat");
    let surface = compositor.create_surface(&qh, ());
    let inh = mgr.inhibit_shortcuts(&surface, &seat, &qh, ());
    pump_queue(&conn, &mut queue, &mut data, comp);

    mgr.destroy();
    pump_queue(&conn, &mut queue, &mut data, comp);
    if let Some(err) = conn.protocol_error() {
        return Some(Failure::assert(
            "manager-destroy-clean",
            format!("destroying inhibit manager caused protocol error: {err:?}"),
        ));
    }
    inh.destroy();
    pump_queue(&conn, &mut queue, &mut data, comp);
    if let Some(err) = conn.protocol_error() {
        return Some(Failure::assert(
            "inhibitor-survives-manager-destroy",
            format!("destroying inhibitor after manager destroy caused protocol error: {err:?}"),
        ));
    }
    None
}

pub fn probe_layer_shell_cannot_inhibit() -> Option<Failure> {
    let mut comp = match IsolatedCompositor::new(
        "kylver-tear-inhibit-layer-probe",
        kylver_core::Size::new(1280, 720),
        None,
    ) {
        Ok(c) => c,
        Err(err) => return Some(err),
    };
    let (_srv, mut stream) = comp.insert_client(ClientState::default());
    let globals = comp.raw_registry(&mut stream);
    let layer_shell = globals.get("zwlr_layer_shell_v1")?;
    let mut setup = Vec::new();
    setup.extend_from_slice(&globals["wl_seat"].bind(7, 3));
    setup.extend_from_slice(&globals["wl_compositor"].bind(6, 4));
    setup.extend_from_slice(&globals["wl_shm"].bind(1, 5));
    setup.extend_from_slice(&layer_shell.bind(4, 6));
    setup.extend_from_slice(&globals["zwp_keyboard_shortcuts_inhibit_manager_v1"].bind(1, 7));
    setup.extend_from_slice(&wl_msg_u32s(4, 0, &[8]));
    let mut words = vec![9, 8, 0, 3];
    wl_encode_string(&mut words, "tear-inhibit-layer");
    setup.extend_from_slice(&wl_msg_u32s(6, 0, &words));
    setup.extend_from_slice(&wl_msg_u32s(9, 0, &[64, 64]));
    setup.extend_from_slice(&wl_msg_u32s(9, 4, &[1]));
    setup.extend_from_slice(&wl_msg_u32s(8, 6, &[]));
    comp.send_raw(&mut stream, &setup);

    let configure_serial = drain_raw_events(&mut stream)
        .into_iter()
        .find_map(|(obj, op, payload)| (obj == 9 && op == 0).then(|| decode_u32(&payload)));
    if let Some(serial) = configure_serial {
        let byte_len = 64 * 64 * 4;
        let fd = memfd_create(c"tear-layer-inhibit", MemfdFlags::CLOEXEC).expect("layer memfd");
        let mut file = File::from(fd);
        file.write_all(&vec![0xaa_u8; byte_len])
            .expect("write layer shm");
        let pool_msg = wl_msg_u32s(5, 0, &[10, byte_len as u32]);
        comp.send_raw_with_fd(&mut stream, &pool_msg, file.as_fd());

        let mut commit = Vec::new();
        commit.extend_from_slice(&wl_msg_u32s(10, 0, &[11, 0, 64, 64, 256, 0]));
        commit.extend_from_slice(&wl_msg_u32s(9, 6, &[serial]));
        commit.extend_from_slice(&wl_msg_u32s(8, 1, &[11, 0, 0]));
        commit.extend_from_slice(&wl_msg_u32s(8, 6, &[]));
        commit.extend_from_slice(&wl_msg_u32s(7, 1, &[12, 8, 3]));
        comp.send_raw(&mut stream, &commit);
    } else {
        comp.send_raw(&mut stream, &wl_msg_u32s(7, 1, &[12, 8, 3]));
    }

    let events = drain_raw_events(&mut stream);
    for (obj, op, payload) in events {
        if obj == 1 && op == 0 {
            return Some(Failure::assert(
                "layer-shell-inhibit-no-error",
                format!("layer-shell inhibitor probe hit wl_display.error: {payload:?}"),
            ));
        }
        if obj == 12 && op == 0 {
            return Some(Failure::assert(
                "layer-shell-must-not-activate-inhibitor",
                "layer-shell surface unexpectedly received zwp_keyboard_shortcuts_inhibitor_v1.active",
            ));
        }
    }
    if !matches!(
        comp.state.keyboard.current_focus(),
        Some(kylver_compositor::focus::FocusTarget::LayerSurface(_))
    ) {
        return Some(Failure::assert(
            "layer-shell-probe-focused",
            "exclusive layer-shell probe surface did not gain keyboard focus",
        ));
    }
    for (evdev, down) in [(125_u32, true), (24, true), (24, false), (125, false)] {
        let st = if down {
            smithay::backend::input::KeyState::Pressed
        } else {
            smithay::backend::input::KeyState::Released
        };
        comp.state
            .handle_key_event(smithay::backend::input::Keycode::new(evdev + 8), st, 100);
    }
    if !comp.state.core.is_overview_active() {
        return Some(Failure::assert(
            "layer-shell-cannot-inhibit-super-o",
            "focused layer-shell surface with inhibitor blocked Super+O",
        ));
    }
    None
}
