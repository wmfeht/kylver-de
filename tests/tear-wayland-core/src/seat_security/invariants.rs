// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixStream;

use smithay::reexports::wayland_server::Resource;
use smithay::wayland::seat::WaylandFocus;
use tear_host::Failure;

use super::SeatSecApp;
use super::client::{ClientRole, ConnectedSeatClient};

const SANDBOX_FORBIDDEN_GLOBALS: &[&str] = &[
    "wp_security_context_manager_v1",
    "zwlr_screencopy_manager_v1",
    "ext_image_copy_capture_manager_v1",
    "ext_data_control_manager_v1",
    "zwlr_data_control_manager_v1",
    "zwlr_gamma_control_manager_v1",
    "zwlr_output_manager_v1",
    "ext_foreign_toplevel_list_v1",
    "ext_session_lock_manager_v1",
    "zwp_virtual_keyboard_manager_v1",
    "zwp_input_method_manager_v2",
    "kylver_shell_manager_v1",
];

const SANDBOX_REQUIRED_GLOBALS: &[&str] = &[
    "wl_compositor",
    "wl_shm",
    "wl_seat",
    "xdg_wm_base",
    "xdg_activation_v1",
    "wl_data_device_manager",
    "kylver_rune_surface_manager_v1",
];

pub fn check_invariants(app: &SeatSecApp) -> Result<(), Failure> {
    if let Some(ref f) = app.recorded_failure {
        return Err(f.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "seat-sec-protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    check_global_isolation(app)?;
    check_listener_accounting(app)?;
    check_pointer_constraints_consistent(app)?;
    Ok(())
}

fn check_sandbox_globals(ci: usize, cli: &ConnectedSeatClient) -> Result<(), Failure> {
    if let Some(&forbidden) = SANDBOX_FORBIDDEN_GLOBALS
        .iter()
        .find(|&&g| cli.data.globals.contains(g))
    {
        return Err(Failure::assert(
            "sandbox-hides-privileged-globals",
            format!("sandboxed client {ci} saw forbidden global `{forbidden}`"),
        ));
    }
    if let Some(&missing) = SANDBOX_REQUIRED_GLOBALS
        .iter()
        .find(|&&g| !cli.data.globals.contains(g))
    {
        return Err(Failure::assert(
            "sandbox-sees-standard-globals",
            format!("sandboxed client {ci} missing standard global `{missing}`"),
        ));
    }
    Ok(())
}

fn check_client_globals(ci: usize, cli: &ConnectedSeatClient) -> Result<(), Failure> {
    if cli.data.globals.is_empty() {
        return Err(Failure::assert(
            "client-saw-globals",
            format!("client {ci} ({:?}) received no registry globals", cli.role),
        ));
    }
    match cli.role {
        ClientRole::Sandboxed => check_sandbox_globals(ci, cli),
        ClientRole::Normal => {
            if cli.data.globals.contains("kylver_shell_manager_v1") {
                return Err(Failure::assert(
                    "normal-client-hides-shell-manager",
                    format!("normal client {ci} saw `kylver_shell_manager_v1`"),
                ));
            }
            if !cli.data.globals.contains("wp_security_context_manager_v1") {
                return Err(Failure::assert(
                    "normal-client-sees-security-ctx-mgr",
                    format!("normal client {ci} missing `wp_security_context_manager_v1`"),
                ));
            }
            Ok(())
        }
        ClientRole::TrustedShell => {
            if !cli.data.globals.contains("kylver_shell_manager_v1") {
                return Err(Failure::assert(
                    "trusted-shell-sees-shell-manager",
                    format!("trusted shell client {ci} missing `kylver_shell_manager_v1`"),
                ));
            }
            Ok(())
        }
    }
}

fn check_global_isolation(app: &SeatSecApp) -> Result<(), Failure> {
    for (ci, cli) in app.clients.iter().enumerate() {
        check_client_globals(ci, cli)?;
    }
    Ok(())
}

fn check_listener_accounting(app: &SeatSecApp) -> Result<(), Failure> {
    let active = app.state.security_context_registry.active_count();
    if active != app.listeners.len() {
        return Err(Failure::assert(
            "security-listener-slot-count",
            format!(
                "security_context_registry.active_count()={active} != open listeners={}",
                app.listeners.len()
            ),
        ));
    }
    for path in &app.closed_listener_paths {
        if UnixStream::connect(path).is_ok() {
            return Err(Failure::assert(
                "closed-listener-rejects-connect",
                format!(
                    "closed security context listener {:?} still accepted connect",
                    path
                ),
            ));
        }
    }
    Ok(())
}

fn check_client_constraint_window(ci: usize, cli: &ConnectedSeatClient) -> Result<(), Failure> {
    let has_mapped = cli.window.as_ref().is_some_and(|w| w.mapped);
    let constrained = cli.data.lock.active || cli.data.confine.active;
    if !has_mapped && constrained {
        return Err(Failure::assert(
            "constraint-deactivated-without-window",
            format!(
                "client {ci} has no mapped window but locked={} confined={}",
                cli.data.lock.active, cli.data.confine.active
            ),
        ));
    }
    Ok(())
}

fn pointer_focus_window_is_visible(app: &SeatSecApp) -> bool {
    app.state
        .pointer
        .current_focus()
        .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
        .and_then(|wl| app.state.surface_to_window.get(&wl.id()).copied())
        .is_some_and(|wid| app.state.core.is_window_visible(wid))
}

fn check_pointer_constraints_consistent(app: &SeatSecApp) -> Result<(), Failure> {
    let locked_clients = app.clients.iter().filter(|c| c.data.lock.active).count();
    let confined_clients = app.clients.iter().filter(|c| c.data.confine.active).count();
    if locked_clients + confined_clients > 1 {
        return Err(Failure::assert(
            "at-most-one-active-pointer-constraint",
            format!(
                "multiple clients hold pointer constraint (locked={locked_clients}, confined={confined_clients})"
            ),
        ));
    }
    for (ci, cli) in app.clients.iter().enumerate() {
        check_client_constraint_window(ci, cli)?;
    }
    if locked_clients == 0 && app.state.is_pointer_locked() {
        return Err(Failure::assert(
            "server-pointer-lock-matches-client",
            "server reports is_pointer_locked()==true but no client received locked event",
        ));
    }
    if app.state.has_active_pointer_constraint() && !pointer_focus_window_is_visible(app) {
        return Err(Failure::assert(
            "pointer-constraint-only-on-visible-window",
            format!(
                "has_active_pointer_constraint()==true on hidden/non-visible window (active_ws={})",
                app.state.core.active_workspace()
            ),
        ));
    }
    Ok(())
}
