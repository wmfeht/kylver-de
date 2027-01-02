// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::os::fd::AsFd;

use kylver_compositor::focus::FocusTarget;
use kylver_compositor::state::ClientState;
use kylver_compositor::xwayland::ManagedWindow;
use kylver_core::{Action, CloseOverviewMode, Rect, Size, WindowId};
use kylver_tokens::DEFAULT_RELEASE_CHORD;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::backend::input::{KeyState, Keycode};
use smithay::utils::SERIAL_COUNTER;
use tear_host::Failure;
use wayland_client::Connection;
use wayland_client::protocol::wl_seat::WlSeat;

use super::clients::{InhibitAppClient, InhibitClientState, OsdShellClient, pump_queue};
use kylver_tear_support::wire::{
    IsolatedCompositor, decode_u32, drain_raw_events, wl_encode_string, wl_msg_u32s,
};

const EV_ESC: u32 = 1;
const EV_O: u32 = 24;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTSHIFT: u32 = 42;
const EV_LEFTALT: u32 = 56;
const EV_PAGEDOWN: u32 = 109;
const EV_DELETE: u32 = 111;
const EV_LEFTMETA: u32 = 125;

fn send_chord(comp: &mut IsolatedCompositor, codes: &[u32], base_time: &mut u32) {
    for &code in codes {
        *base_time = base_time.wrapping_add(1);
        comp.state
            .handle_key_event(Keycode::new(code + 8), KeyState::Pressed, *base_time);
    }
    for &code in codes.iter().rev() {
        *base_time = base_time.wrapping_add(1);
        comp.state
            .handle_key_event(Keycode::new(code + 8), KeyState::Released, *base_time);
    }
}

fn map_and_focus_app(
    comp: &mut IsolatedCompositor,
    rect: Rect,
) -> Result<(InhibitAppClient, WindowId), Failure> {
    let existing: std::collections::BTreeSet<WindowId> =
        comp.state.windows.keys().copied().collect();
    let client = InhibitAppClient::connect_and_map(comp, (480, 360));
    let win_id = comp
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !existing.contains(id))
        .ok_or_else(|| Failure::assert("probe-map", "mapped inhibit window missing"))?;
    comp.state
        .dispatch(Action::SetFloatingRect { id: win_id, rect });
    comp.settle_animations();
    let surface = comp
        .state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .ok_or_else(|| Failure::assert("probe-wl-surface", "mapped window missing wl_surface"))?;
    let _ = comp.state.focus_window(win_id);
    let kbd = comp.state.keyboard.clone();
    kbd.set_focus(
        &mut comp.state,
        Some(FocusTarget::Wayland(surface)),
        SERIAL_COUNTER.next_serial(),
    );
    comp.dispatch();
    Ok((client, win_id))
}

fn close_overview_if_active(comp: &mut IsolatedCompositor) {
    if comp.state.core.is_overview_active() {
        comp.state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        comp.dispatch();
    }
}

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
        let file = File::from(fd);
        file.set_len(byte_len as u64).expect("set_len layer shm");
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
        drop(stream);
        comp.dispatch();
        return Some(Failure::assert(
            "layer-shell-cannot-inhibit-super-o",
            "focused layer-shell surface with inhibitor blocked Super+O",
        ));
    }
    drop(stream);
    comp.dispatch();
    None
}

fn open_double_seat_case(
    name: &str,
) -> Result<(IsolatedCompositor, OsdShellClient, InhibitAppClient, WlSeat), Failure> {
    let mut comp = IsolatedCompositor::new(name, Size::new(1280, 720), None)?;
    let osd = OsdShellClient::connect(&mut comp);
    let (mut app, _win_id) = map_and_focus_app(&mut comp, Rect::new(40.0, 40.0, 480.0, 360.0))?;
    app.pump(&mut comp);
    let (seat_name, seat_ver) = app
        .state
        .seat_global
        .ok_or_else(|| Failure::assert("double-seat-global", "wl_seat global missing"))?;
    let qh = app.queue.handle();
    let seat2: WlSeat = app._registry.bind(seat_name, seat_ver, &qh, ());
    app.pump(&mut comp);
    Ok((comp, osd, app, seat2))
}

pub fn probe_double_bound_wl_seat() -> Option<Failure> {
    // Subcase 1: active inhibitor on seat1 must not duplicate or drop when seat2 inhibits and destroys.
    {
        let (mut comp, mut osd, mut app, seat2) =
            match open_double_seat_case("kylver-tear-inhibit-ds-keep") {
                Ok(v) => v,
                Err(err) => return Some(err),
            };
        let qh = app.queue.handle();
        let seat1 = app.state.seat.clone()?;
        let mgr = app.state.inhibit_mgr.clone()?;
        let _ = osd.drain_labels(&mut comp);
        let mut t = 100_u32;

        let inh1 = mgr.inhibit_shortcuts(&app.surface, &seat1, &qh, ());
        app.pump(&mut comp);
        let inh2 = mgr.inhibit_shortcuts(&app.surface, &seat2, &qh, ());
        app.pump(&mut comp);
        let labels = osd.drain_labels(&mut comp);
        let inhibited_osds = labels
            .iter()
            .filter(|l| l.contains("Shortcuts inhibited"))
            .count();
        if app.conn.protocol_error().is_some()
            || app.state.active_events != 1
            || app.state.inactive_events != 0
            || inhibited_osds != 1
        {
            return Some(Failure::assert(
                "double-seat-no-dup-active",
                format!(
                    "expected active=1 inactive=0 osd=1, got active={} inactive={} osd={inhibited_osds} labels={labels:?} err={:?}",
                    app.state.active_events,
                    app.state.inactive_events,
                    app.conn.protocol_error()
                ),
            ));
        }
        inh2.destroy();
        app.pump(&mut comp);
        send_chord(&mut comp, &[EV_LEFTMETA, EV_O], &mut t);
        app.pump(&mut comp);
        if comp.state.core.is_overview_active() {
            return Some(Failure::assert(
                "double-seat-destroy-second-keeps-first",
                "destroying second wl_seat inhibitor dropped active first inhibitor",
            ));
        }
        inh1.destroy();
        app.pump(&mut comp);
        send_chord(&mut comp, &[EV_LEFTMETA, EV_O], &mut t);
        app.pump(&mut comp);
        if !comp.state.core.is_overview_active() {
            return Some(Failure::assert(
                "double-seat-destroy-first-restores",
                "destroying active inhibitor failed to restore compositor shortcuts",
            ));
        }
        close_overview_if_active(&mut comp);
        seat2.release();
        app.pump(&mut comp);
        drop(seat2);
        drop(app);
        drop(osd);
        comp.dispatch();
    }

    // Subcase 2: destroying active inh1 while inh2 exists must not leave an orphaned active inhibitor.
    {
        let (mut comp, _osd, mut app, seat2) =
            match open_double_seat_case("kylver-tear-inhibit-ds-first") {
                Ok(v) => v,
                Err(err) => return Some(err),
            };
        let qh = app.queue.handle();
        let seat1 = app.state.seat.clone()?;
        let mgr = app.state.inhibit_mgr.clone()?;
        let mut t = 100_u32;

        let inhibit_a = mgr.inhibit_shortcuts(&app.surface, &seat1, &qh, ());
        app.pump(&mut comp);
        let inhibit_b = mgr.inhibit_shortcuts(&app.surface, &seat2, &qh, ());
        app.pump(&mut comp);
        if let Some(err) = app.conn.protocol_error() {
            return Some(Failure::assert(
                "double-seat-first-destroy-setup",
                format!("unexpected protocol error: {err:?}"),
            ));
        }
        inhibit_a.destroy();
        app.pump(&mut comp);
        send_chord(&mut comp, &[EV_LEFTMETA, EV_O], &mut t);
        app.pump(&mut comp);
        if !comp.state.core.is_overview_active() || app.state.active_events != 1 {
            return Some(Failure::assert(
                "double-seat-no-orphan-on-first-destroy",
                "destroying active inh1 left orphaned active inhibitor from seat2",
            ));
        }
        inhibit_b.destroy();
        seat2.release();
        app.pump(&mut comp);
        close_overview_if_active(&mut comp);
        drop(seat2);
        drop(app);
        comp.dispatch();
    }

    // Subcase 3: released inhibitor on seat1 must not be bypassed by creating inh2 on seat2.
    {
        let (mut comp, mut osd, mut app, seat2) =
            match open_double_seat_case("kylver-tear-inhibit-ds-release") {
                Ok(v) => v,
                Err(err) => return Some(err),
            };
        let qh = app.queue.handle();
        let seat1 = app.state.seat.clone()?;
        let mgr = app.state.inhibit_mgr.clone()?;
        let _ = osd.drain_labels(&mut comp);
        let mut t = 100_u32;

        let rel1 = mgr.inhibit_shortcuts(&app.surface, &seat1, &qh, ());
        app.pump(&mut comp);
        send_chord(&mut comp, &[EV_LEFTMETA, EV_ESC], &mut t);
        app.pump(&mut comp);
        if app.state.active_events != 1 || app.state.inactive_events != 1 {
            return Some(Failure::assert(
                "double-seat-release-precondition",
                format!(
                    "Super+Escape failed to release inhibitor on seat1 (active={}, inactive={}, err={:?})",
                    app.state.active_events,
                    app.state.inactive_events,
                    app.conn.protocol_error(),
                ),
            ));
        }
        let _ = osd.drain_labels(&mut comp);
        let rel2 = mgr.inhibit_shortcuts(&app.surface, &seat2, &qh, ());
        app.pump(&mut comp);
        let bypass_labels = osd.drain_labels(&mut comp);
        if app.conn.protocol_error().is_some()
            || app.state.active_events != 1
            || bypass_labels
                .iter()
                .any(|l| l.contains("Shortcuts inhibited"))
        {
            return Some(Failure::assert(
                "double-seat-cannot-bypass-release",
                format!(
                    "seat2 inhibitor bypassed released inhibitor: active={}, osd={bypass_labels:?}, err={:?}",
                    app.state.active_events,
                    app.conn.protocol_error(),
                ),
            ));
        }
        send_chord(&mut comp, &[EV_LEFTMETA, EV_O], &mut t);
        app.pump(&mut comp);
        if !comp.state.core.is_overview_active() {
            return Some(Failure::assert(
                "double-seat-bypass-super-o",
                "seat2 inhibitor blocked Super+O after seat1 inhibitor was released",
            ));
        }
        close_overview_if_active(&mut comp);
        rel2.destroy();
        rel1.destroy();
        seat2.release();
        app.pump(&mut comp);
        drop(seat2);
        drop(app);
        drop(osd);
        comp.dispatch();
    }
    None
}

pub fn probe_release_chord_snapshot_and_aliases() -> Option<Failure> {
    let mut comp = match IsolatedCompositor::new(
        "kylver-tear-inhibit-chord-probe",
        Size::new(1280, 720),
        None,
    ) {
        Ok(c) => c,
        Err(err) => return Some(err),
    };
    let mut osd = OsdShellClient::connect(&mut comp);
    let (mut app, _win_id) = match map_and_focus_app(&mut comp, Rect::new(40.0, 40.0, 480.0, 360.0))
    {
        Ok(pair) => pair,
        Err(err) => return Some(err),
    };
    let input_path = comp._tmp.path().join("input.toml");
    let mut t = 100_u32;

    // #904 M1: rejected_release_chord survives normalization and detects changes across reload.
    if let Err(err) = fs::write(&input_path, "[shortcuts]\nrelease_chord = \"Escape\"\n") {
        return Some(Failure::assert("write-input-escape", format!("{err}")));
    }
    let _ = comp.state.reload_input_config();
    let snap1 = comp.state.input_store.snapshot();
    if snap1.config.shortcuts.release_chord != DEFAULT_RELEASE_CHORD
        || snap1.rejected_release_chord.as_deref() != Some("Escape")
    {
        return Some(Failure::assert(
            "snapshot-rejected-escape",
            format!("unexpected snapshot: {snap1:?}"),
        ));
    }
    if let Err(err) = fs::write(&input_path, "[shortcuts]\nrelease_chord = \"Shift+A\"\n") {
        return Some(Failure::assert("write-input-shift", format!("{err}")));
    }
    match comp.state.reload_input_config() {
        Ok(true) => {}
        other => {
            return Some(Failure::assert(
                "reload-detects-rejected-change",
                format!("expected Ok(true) when rejected chord changed, got {other:?}"),
            ));
        }
    }
    if comp
        .state
        .input_store
        .snapshot()
        .rejected_release_chord
        .as_deref()
        != Some("Shift+A")
    {
        return Some(Failure::assert(
            "snapshot-rejected-shift",
            "expected rejected_release_chord == Some(\"Shift+A\")",
        ));
    }

    // H-11: alias chords canonicalize, show configured label in OSD, and break out on XKB key.
    for (cfg_chord, breakout) in [
        ("Ctrl+Alt+Del", &[EV_LEFTCTRL, EV_LEFTALT, EV_DELETE][..]),
        ("Super+PgDn", &[EV_LEFTMETA, EV_PAGEDOWN][..]),
    ] {
        let _ = comp.state.update_input_override(|ov| {
            ov.shortcuts.get_or_insert_default().release_chord = Some(cfg_chord.to_owned());
        });
        if comp
            .state
            .input_store
            .snapshot()
            .rejected_release_chord
            .is_some()
        {
            return Some(Failure::assert(
                "alias-chord-not-rejected",
                format!("valid alias {cfg_chord:?} unexpectedly populated rejected_release_chord"),
            ));
        }
        let _ = osd.drain_labels(&mut comp);
        let _ = app.create_inhibitor(&mut comp);
        let labels = osd.drain_labels(&mut comp);
        let expected_osd = format!("Shortcuts inhibited — press {cfg_chord} to release");
        if !labels.iter().any(|l| l == &expected_osd) {
            return Some(Failure::assert(
                "alias-chord-osd",
                format!("expected OSD {expected_osd:?}, got {labels:?}"),
            ));
        }
        let inactive_before = app.state.inactive_events;
        send_chord(&mut comp, breakout, &mut t);
        app.pump(&mut comp);
        if app.state.inactive_events != inactive_before + 1 {
            return Some(Failure::assert(
                "alias-chord-breakout",
                format!("alias chord {cfg_chord:?} did not release inhibitor"),
            ));
        }
        let _ = app.destroy_inhibitor(&mut comp);
    }

    // H-11: unknown XKB keysyms and modifier/lock keys fall back to DEFAULT_RELEASE_CHORD.
    for invalid in [
        "Super+Ecsape",
        "Super+Shift_L",
        "Super+Control_R",
        "Super+Alt_L",
        "Super+Caps_Lock",
        "Super+Num_Lock",
        "Super+Scroll_Lock",
        "Super+ISO_Level5_Shift",
    ] {
        let _ = comp.state.update_input_override(|ov| {
            ov.shortcuts.get_or_insert_default().release_chord = Some(invalid.to_owned());
        });
        let _ = osd.drain_labels(&mut comp);
        let _ = app.create_inhibitor(&mut comp);
        let labels = osd.drain_labels(&mut comp);
        let expected_osd =
            format!("Shortcuts inhibited — press {DEFAULT_RELEASE_CHORD} to release");
        if !labels.iter().any(|l| l == &expected_osd) {
            return Some(Failure::assert(
                "invalid-xkb-chord-fallback-osd",
                format!("chord {invalid:?} expected fallback OSD {expected_osd:?}, got {labels:?}"),
            ));
        }
        let inactive_before = app.state.inactive_events;
        if invalid == "Super+Shift_L" {
            send_chord(&mut comp, &[EV_LEFTMETA, EV_LEFTSHIFT], &mut t);
            app.pump(&mut comp);
            if app.state.inactive_events != inactive_before {
                return Some(Failure::assert(
                    "invalid-modifier-must-not-release",
                    "Super+Shift_L unexpectedly released inhibitor after fallback",
                ));
            }
        }
        send_chord(&mut comp, &[EV_LEFTMETA, EV_ESC], &mut t);
        app.pump(&mut comp);
        if app.state.inactive_events != inactive_before + 1 {
            return Some(Failure::assert(
                "invalid-xkb-chord-fallback-breakout",
                format!("fallback Super+Escape failed after invalid chord {invalid:?}"),
            ));
        }
        let _ = app.destroy_inhibitor(&mut comp);
    }
    drop(app);
    drop(osd);
    comp.dispatch();
    None
}

pub fn probe_surface_gone_cleanup() -> Option<Failure> {
    let mut comp = match IsolatedCompositor::new(
        "kylver-tear-inhibit-surface-gone",
        Size::new(1280, 720),
        None,
    ) {
        Ok(c) => c,
        Err(err) => return Some(err),
    };
    let mut t = 100_u32;

    // Active inhibitor surface destroy clears active_by_seat cleanly.
    let (mut app_a, _id_a) = match map_and_focus_app(&mut comp, Rect::new(40.0, 40.0, 480.0, 360.0))
    {
        Ok(pair) => pair,
        Err(err) => return Some(err),
    };
    let _ = app_a.create_inhibitor(&mut comp);
    if app_a.state.active_events != 1 {
        return Some(Failure::assert(
            "surface-gone-active-setup",
            "expected inhibitor active before destroy",
        ));
    }
    app_a.destroy_surface(&mut comp);
    send_chord(&mut comp, &[EV_LEFTMETA, EV_O], &mut t);
    comp.dispatch();
    if !comp.state.core.is_overview_active() {
        return Some(Failure::assert(
            "surface-gone-clears-active",
            "destroying inhibited surface left compositor shortcuts blocked",
        ));
    }
    close_overview_if_active(&mut comp);

    // Released inhibitor surface destroy clears released_by_seat and allows fresh inhibition.
    let (mut app_b, _id_b) = match map_and_focus_app(&mut comp, Rect::new(60.0, 60.0, 480.0, 360.0))
    {
        Ok(pair) => pair,
        Err(err) => return Some(err),
    };
    let _ = app_b.create_inhibitor(&mut comp);
    send_chord(&mut comp, &[EV_LEFTMETA, EV_ESC], &mut t);
    app_b.pump(&mut comp);
    if app_b.state.inactive_events != 1 {
        return Some(Failure::assert(
            "surface-gone-released-setup",
            "expected release chord to emit inactive",
        ));
    }
    app_b.destroy_surface(&mut comp);
    let (mut app_c, _id_c) = match map_and_focus_app(&mut comp, Rect::new(80.0, 80.0, 480.0, 360.0))
    {
        Ok(pair) => pair,
        Err(err) => return Some(err),
    };
    let _ = app_c.create_inhibitor(&mut comp);
    if app_c.state.active_events != 1 {
        return Some(Failure::assert(
            "surface-gone-allows-next-client",
            "stale released state blocked a fresh surface from inhibiting shortcuts",
        ));
    }
    send_chord(&mut comp, &[EV_LEFTMETA, EV_O], &mut t);
    app_c.pump(&mut comp);
    if comp.state.core.is_overview_active() {
        drop(app_c);
        drop(app_b);
        drop(app_a);
        comp.dispatch();
        return Some(Failure::assert(
            "surface-gone-next-client-active",
            "fresh inhibited client did not block Super+O",
        ));
    }
    drop(app_c);
    drop(app_b);
    drop(app_a);
    comp.dispatch();
    None
}
