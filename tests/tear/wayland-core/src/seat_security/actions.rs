// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_core::{Action, WindowId};
use smithay::backend::input::ButtonState;
use smithay::utils::{Logical, Point};
use tear_host::Failure;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;

use super::client::{ActiveConstraint, ClientRole, ConnectedSeatClient, SeatWindow};
use super::{ActivationTokenKind, ListenerHandle, SeatSecAction, SeatSecApp};
use kylver_tear_support::wayland::create_shm_buffer;

const BTN_LEFT: u32 = 0x110;

pub fn execute_action(app: &mut SeatSecApp, action: SeatSecAction) -> Result<(), Failure> {
    match action {
        SeatSecAction::ConnectNormal => connect_pair(app, ClientRole::Normal),
        SeatSecAction::ConnectTrustedShell => connect_pair(app, ClientRole::TrustedShell),
        SeatSecAction::DisconnectClient(idx) => disconnect_client(app, idx),
        SeatSecAction::CreateSecurityListener => create_security_listener(app),
        SeatSecAction::ConnectSandboxed => connect_sandboxed(app),
        SeatSecAction::CloseSecurityListener => close_security_listener(app),
        SeatSecAction::MapWindow(idx) => map_window(app, idx),
        SeatSecAction::UnmapWindow(idx) => unmap_window(app, idx),
        SeatSecAction::DestroyWindow(idx) => destroy_window(app, idx, false),
        SeatSecAction::DestroySurfaceKeepingConstraint(idx) => destroy_window(app, idx, true),
        SeatSecAction::ClickWindow(idx) => click_window(app, idx),
        SeatSecAction::SwitchWorkspace(ws) => {
            app.state.dispatch(Action::SwitchWorkspace(ws));
            app.pump_all();
            Ok(())
        }
        SeatSecAction::MintActivationToken {
            client_idx,
            with_serial,
            with_surface,
        } => mint_activation_token(app, client_idx, with_serial, with_surface),
        SeatSecAction::ActivateTarget {
            target_idx, kind, ..
        } => activate_target(app, target_idx, kind),
        SeatSecAction::LockPointer {
            client_idx,
            persistent,
        } => constrain_pointer(app, client_idx, true, persistent),
        SeatSecAction::ConfinePointer {
            client_idx,
            persistent,
        } => constrain_pointer(app, client_idx, false, persistent),
        SeatSecAction::SetCursorHint { client_idx, x, y } => set_cursor_hint(app, client_idx, x, y),
        SeatSecAction::DestroyConstraint(client_idx) => destroy_constraint(app, client_idx),
        SeatSecAction::MovePointer { x, y } => move_pointer(app, x, y),
        SeatSecAction::DuplicateConstraintProbe => duplicate_constraint_probe(app),
    }
}

fn client_slot(app: &SeatSecApp, idx: usize) -> Option<usize> {
    (!app.clients.is_empty()).then(|| idx % app.clients.len())
}

fn move_pointer(app: &mut SeatSecApp, x: i32, y: i32) -> Result<(), Failure> {
    let t = app.next_time_ms();
    let pt: Point<f64, Logical> = (f64::from(x), f64::from(y)).into();
    app.state.apply_pointer_motion(pt, t);
    app.pump_all();
    Ok(())
}

fn connect_pair(app: &mut SeatSecApp, role: ClientRole) -> Result<(), Failure> {
    if app.clients.len() >= 5 {
        return Ok(());
    }
    let cli = ConnectedSeatClient::connect_pair(&mut app.display, role)?;
    app.clients.push(cli);
    app.pump_all();
    Ok(())
}

fn disconnect_client(app: &mut SeatSecApp, idx: usize) -> Result<(), Failure> {
    if app.clients.len() <= 1 {
        return Ok(());
    }
    let dropped = app.clients.remove(idx % app.clients.len());
    drop(dropped);
    app.pump_all();
    Ok(())
}

fn create_security_listener(app: &mut SeatSecApp) -> Result<(), Failure> {
    if app.listeners.len() >= 3 {
        return Ok(());
    }
    let Some(creator) = app
        .clients
        .iter()
        .find(|c| c.role == ClientRole::Normal && c.data.security_ctx_mgr.is_some())
    else {
        return Ok(());
    };
    let Some(mgr) = creator.data.security_ctx_mgr.as_ref() else {
        return Ok(());
    };
    let seq = app.next_listener_seq;
    app.next_listener_seq += 1;
    let sock_path = app.tmp.path().join(format!("sbx-{seq}.sock"));
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| Failure::assert("sbx-bind", format!("bind sandbox listener: {e}")))?;
    let (close_read, close_write) = UnixStream::pair()
        .map_err(|e| Failure::assert("close-pair", format!("close_fd pair: {e}")))?;
    let sec_ctx = mgr.create_listener(listener.as_fd(), close_read.as_fd(), &creator.qh, ());
    sec_ctx.set_sandbox_engine("flatpak".to_owned());
    sec_ctx.set_app_id(format!("org.kylver.sandbox.{seq}"));
    sec_ctx.set_instance_id(format!("inst-{seq}"));
    sec_ctx.commit();
    sec_ctx.destroy();
    drop(listener);
    drop(close_read);
    app.listeners.push(ListenerHandle {
        path: sock_path,
        close_write,
    });
    app.pump_all();
    Ok(())
}

fn connect_sandboxed(app: &mut SeatSecApp) -> Result<(), Failure> {
    if app.clients.len() >= 5 {
        return Ok(());
    }
    let Some(listener) = app.listeners.last() else {
        return Ok(());
    };
    let stream = UnixStream::connect(&listener.path).map_err(|e| {
        Failure::assert(
            "sbx-connect",
            format!("connect to open sandbox listener failed: {e}"),
        )
    })?;
    let cli = ConnectedSeatClient::connect_stream(ClientRole::Sandboxed, stream)?;
    app.clients.push(cli);
    app.pump_all();
    Ok(())
}

fn close_security_listener(app: &mut SeatSecApp) -> Result<(), Failure> {
    let Some(listener) = app.listeners.pop() else {
        return Ok(());
    };
    let path = listener.path;
    drop(listener.close_write);
    app.pump_all();
    app.closed_listener_paths.push(path);
    Ok(())
}

fn attach_initial_window_buffer(app: &mut SeatSecApp, slot: usize) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(slot) else {
        return Ok(());
    };
    let Some(shm) = cli.data.shm.clone() else {
        return Ok(());
    };
    let Some(serial) = cli.data.pending_configure_serial.take() else {
        return Ok(());
    };
    let Some(win) = cli.window.as_mut() else {
        return Ok(());
    };
    let buf = create_shm_buffer(&shm, &cli.qh, 128, 128)?;
    win.xdg_surface.ack_configure(serial);
    win.surface.attach(Some(&buf.buffer), 0, 0);
    win.surface.damage_buffer(0, 0, 128, 128);
    win.surface.commit();
    win.buffer = Some(buf);
    win.mapped = true;
    app.pump_all();
    Ok(())
}

fn map_window(app: &mut SeatSecApp, idx: usize) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let slot = idx % app.clients.len();
    let seq = app.next_window_seq;
    app.next_window_seq += 1;
    let title = format!("seat-win-{seq}");
    let cli = &mut app.clients[slot];
    if cli.window.is_some() {
        return Ok(());
    }
    let (Some(comp), Some(wm)) = (cli.data.compositor.clone(), cli.data.wm_base.clone()) else {
        return Ok(());
    };
    let surface = comp.create_surface(&cli.qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &cli.qh, ());
    let toplevel = xdg_surface.get_toplevel(&cli.qh, ());
    toplevel.set_title(title.clone());
    surface.commit();
    cli.window = Some(SeatWindow {
        title,
        surface,
        xdg_surface,
        toplevel,
        buffer: None,
        mapped: false,
        constraint: None,
    });
    app.pump_all();
    attach_initial_window_buffer(app, slot)
}

fn unmap_window(app: &mut SeatSecApp, idx: usize) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let slot = idx % app.clients.len();
    if let Some(win) = app.clients[slot].window.as_mut().filter(|w| w.mapped) {
        win.surface.attach(None, 0, 0);
        win.surface.commit();
        win.mapped = false;
        app.pump_all();
    }
    Ok(())
}

fn clear_active_flags(cli: &mut ConnectedSeatClient) {
    cli.data.lock.active = false;
    cli.data.confine.active = false;
}

fn destroy_window(app: &mut SeatSecApp, idx: usize, keep_constraint: bool) -> Result<(), Failure> {
    let Some(slot) = client_slot(app, idx) else {
        return Ok(());
    };
    let Some(win) = app.clients[slot].window.take() else {
        return Ok(());
    };
    if keep_constraint {
        if let Some(orphan) = win.destroy_surface_only() {
            app.clients[slot].orphaned_constraints.push(orphan);
        }
    } else {
        if win.constraint.is_some() {
            clear_active_flags(&mut app.clients[slot]);
        }
        win.destroy();
    }
    app.pump_all();
    Ok(())
}

fn surface_toplevel_title(
    surf: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<String> {
    smithay::wayland::compositor::with_states(surf, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|m| m.lock().ok())
            .and_then(|d| d.title.clone())
    })
}

fn window_id_for_client(app: &SeatSecApp, slot: usize) -> Option<WindowId> {
    let win = app
        .clients
        .get(slot)?
        .window
        .as_ref()
        .filter(|w| w.mapped)?;
    app.state.windows.iter().find_map(|(&win_id, managed)| {
        let surf = managed.wl_surface()?;
        (surface_toplevel_title(&surf).as_deref() == Some(win.title.as_str())).then_some(win_id)
    })
}

fn click_window(app: &mut SeatSecApp, idx: usize) -> Result<(), Failure> {
    let Some(slot) = client_slot(app, idx) else {
        return Ok(());
    };
    let Some(win_id) = window_id_for_client(app, slot) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    if win.workspace != app.state.core.active_workspace() {
        return Ok(());
    }
    let rect = win.desired_pose.rect;
    let cx = f64::from(rect.x + rect.width * 0.5);
    let cy = f64::from(rect.y + rect.height * 0.5);
    let t1 = app.next_time_ms();
    app.state.apply_pointer_motion((cx, cy).into(), t1);
    let t2 = app.next_time_ms();
    app.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, t2);
    let t3 = app.next_time_ms();
    app.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, t3);
    app.pump_all();
    Ok(())
}

fn client_has_trusted_serial(cli: &ConnectedSeatClient, with_serial: bool) -> bool {
    if cli.role == ClientRole::TrustedShell {
        return true;
    }
    let has_serial = with_serial && cli.data.last_button_press_serial.is_some();
    let has_seat = cli.data.seat.is_some();
    let has_focus = cli.data.pointer_entered || cli.data.keyboard_entered;
    has_serial && has_seat && has_focus
}

fn store_minted_tokens(app: &mut SeatSecApp, slot: usize, trusted: bool) {
    let Some(cli) = app.clients.get_mut(slot) else {
        return;
    };
    let dest = if trusted {
        &mut app.valid_tokens
    } else {
        &mut app.untrusted_tokens
    };
    dest.extend(cli.data.minted_tokens.drain(..));
}

fn configure_activation_token(
    cli: &ConnectedSeatClient,
    tok: &wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1,
    with_serial: bool,
    with_surface: bool,
) {
    if with_serial
        && let (Some(serial), Some(seat)) =
            (cli.data.last_button_press_serial, cli.data.seat.as_ref())
    {
        tok.set_serial(serial, seat);
    }
    if with_surface && let Some(win) = cli.window.as_ref() {
        tok.set_surface(&win.surface);
    }
}

fn mint_activation_token(
    app: &mut SeatSecApp,
    client_idx: usize,
    with_serial: bool,
    with_surface: bool,
) -> Result<(), Failure> {
    let Some(slot) = client_slot(app, client_idx) else {
        return Ok(());
    };
    let cli = &app.clients[slot];
    let Some(act) = cli.data.activation.as_ref() else {
        return Ok(());
    };
    let trusted = client_has_trusted_serial(cli, with_serial);
    let tok = act.get_activation_token(&cli.qh, ());
    configure_activation_token(cli, &tok, with_serial, with_surface);
    tok.commit();
    app.pump_all();
    store_minted_tokens(app, slot, trusted);
    Ok(())
}

fn take_activation_token(app: &mut SeatSecApp, kind: ActivationTokenKind) -> Option<String> {
    match kind {
        ActivationTokenKind::ValidFresh => {
            let tok = app.valid_tokens.pop()?;
            app.used_tokens.push(tok.clone());
            Some(tok)
        }
        ActivationTokenKind::UntrustedNoSerial => app.untrusted_tokens.pop(),
        ActivationTokenKind::ReplayUsed => app.used_tokens.last().cloned(),
        ActivationTokenKind::BogusUnknown => Some("nonexistent-bogus-token-99999".to_owned()),
    }
}

struct ActivationSnapshot {
    target_win_id: Option<WindowId>,
    before_focus: Option<WindowId>,
    before_ws: u32,
}

fn verify_untrusted_activation(app: &mut SeatSecApp, snap: &ActivationSnapshot) {
    let Some(tid) = snap.target_win_id else {
        return;
    };
    if snap.before_focus == Some(tid) {
        return;
    }
    let after_focus = app.state.core.focused_window();
    if after_focus == Some(tid) {
        app.recorded_failure = Some(Failure::assert(
            "activation-blocks-untrusted-steal",
            format!(
                "untrusted activation token stole focus from {:?} to {tid:?}",
                snap.before_focus
            ),
        ));
    } else if !app.state.core.window(tid).is_some_and(|w| w.urgent) {
        app.recorded_failure = Some(Failure::assert(
            "activation-untrusted-marks-urgent",
            format!(
                "rejected untrusted activation on unfocused {tid:?} did not mark window urgent"
            ),
        ));
    }
}

fn verify_valid_activation(app: &mut SeatSecApp, snap: &ActivationSnapshot) {
    if app.state.core.is_locked() {
        return;
    }
    let Some(tid) = snap.target_win_id else {
        return;
    };
    let Some(target_ws) = app.state.core.window(tid).map(|w| w.workspace) else {
        return;
    };
    let after_focus = app.state.core.focused_window();
    let after_ws = app.state.core.active_workspace();
    if after_focus != Some(tid) || after_ws != target_ws {
        app.recorded_failure = Some(Failure::assert(
            "activation-valid-token-focuses-target",
            format!(
                "valid fresh activation token failed to focus {tid:?} on ws {target_ws}: got focus={after_focus:?} ws={after_ws}"
            ),
        ));
    } else if app.state.core.window(tid).is_some_and(|w| w.urgent) {
        app.recorded_failure = Some(Failure::assert(
            "activation-valid-clears-urgent",
            format!("valid activation on {tid:?} left urgent=true"),
        ));
    }
}

fn verify_activation_outcome(
    app: &mut SeatSecApp,
    kind: ActivationTokenKind,
    snap: &ActivationSnapshot,
) {
    let after_focus = app.state.core.focused_window();
    let after_ws = app.state.core.active_workspace();
    match kind {
        ActivationTokenKind::ReplayUsed | ActivationTokenKind::BogusUnknown => {
            if after_focus != snap.before_focus || after_ws != snap.before_ws {
                app.recorded_failure = Some(Failure::assert(
                    "activation-rejects-replay-or-bogus",
                    format!(
                        "kind={kind:?} changed focus/ws: focus {:?}->{after_focus:?}, ws {}->{after_ws}",
                        snap.before_focus, snap.before_ws
                    ),
                ));
            }
        }
        ActivationTokenKind::UntrustedNoSerial => verify_untrusted_activation(app, snap),
        ActivationTokenKind::ValidFresh => verify_valid_activation(app, snap),
    }
}

fn activate_target(
    app: &mut SeatSecApp,
    target_idx: usize,
    kind: ActivationTokenKind,
) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let target_slot = target_idx % app.clients.len();
    let Some(target_surface) = app.clients[target_slot]
        .window
        .as_ref()
        .filter(|w| w.mapped)
        .map(|w| w.surface.clone())
    else {
        return Ok(());
    };
    let Some(act) = app.clients[target_slot].data.activation.clone() else {
        return Ok(());
    };
    let snap = ActivationSnapshot {
        target_win_id: window_id_for_client(app, target_slot),
        before_focus: app.state.core.focused_window(),
        before_ws: app.state.core.active_workspace(),
    };
    let Some(token) = take_activation_token(app, kind.clone()) else {
        return Ok(());
    };
    act.activate(token, &target_surface);
    app.pump_all();
    verify_activation_outcome(app, kind, &snap);
    Ok(())
}

fn constrain_pointer(
    app: &mut SeatSecApp,
    client_idx: usize,
    is_lock: bool,
    persistent: bool,
) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let slot = client_idx % app.clients.len();
    let cli = &mut app.clients[slot];
    let Some(win) = cli
        .window
        .as_mut()
        .filter(|w| w.mapped && w.constraint.is_none())
    else {
        return Ok(());
    };
    let (Some(mgr), Some(ptr)) = (
        cli.data.pointer_constraints.as_ref(),
        cli.data.pointer.as_ref(),
    ) else {
        return Ok(());
    };
    let lifetime = if persistent {
        Lifetime::Persistent
    } else {
        Lifetime::Oneshot
    };
    win.constraint = Some(if is_lock {
        ActiveConstraint::Locked(mgr.lock_pointer(&win.surface, ptr, None, lifetime, &cli.qh, ()))
    } else {
        ActiveConstraint::Confined(mgr.confine_pointer(
            &win.surface,
            ptr,
            None,
            lifetime,
            &cli.qh,
            (),
        ))
    });
    win.surface.commit();
    app.pump_all();
    Ok(())
}

fn set_cursor_hint(app: &mut SeatSecApp, client_idx: usize, x: i32, y: i32) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let cli = &app.clients[client_idx % app.clients.len()];
    let Some(win) = cli.window.as_ref() else {
        return Ok(());
    };
    if let Some(ActiveConstraint::Locked(ref locked)) = win.constraint {
        locked.set_cursor_position_hint(f64::from(x), f64::from(y));
        win.surface.commit();
        app.pump_all();
    }
    Ok(())
}

fn destroy_constraint(app: &mut SeatSecApp, client_idx: usize) -> Result<(), Failure> {
    if app.clients.is_empty() {
        return Ok(());
    }
    let slot = client_idx % app.clients.len();
    let Some(c) = app.clients[slot]
        .window
        .as_mut()
        .and_then(|w| w.constraint.take())
    else {
        return Ok(());
    };
    c.destroy();
    app.clients[slot].data.lock.active = false;
    app.clients[slot].data.confine.active = false;
    app.pump_all();
    Ok(())
}

fn duplicate_constraint_probe(app: &mut SeatSecApp) -> Result<(), Failure> {
    let mut probe = ConnectedSeatClient::connect_pair(&mut app.display, ClientRole::Normal)?;
    probe.expected_protocol_error = true;
    app.pump_single(&mut probe);
    let (Some(comp), Some(mgr), Some(ptr)) = (
        probe.data.compositor.clone(),
        probe.data.pointer_constraints.clone(),
        probe.data.pointer.clone(),
    ) else {
        return Ok(());
    };
    let surf = comp.create_surface(&probe.qh, ());
    let _c1 = mgr.lock_pointer(&surf, &ptr, None, Lifetime::Persistent, &probe.qh, ());
    let _c2 = mgr.confine_pointer(&surf, &ptr, None, Lifetime::Persistent, &probe.qh, ());
    surf.commit();
    if app.pump_single(&mut probe).is_none() {
        app.recorded_failure = Some(Failure::assert(
            "duplicate-constraint-posts-error",
            "expected protocol error on duplicate pointer constraint for same surface+pointer",
        ));
    }
    drop(probe);
    app.pump_all();
    Ok(())
}
