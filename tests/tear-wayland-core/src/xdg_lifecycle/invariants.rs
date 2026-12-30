// SPDX-License-Identifier: MIT

use kylver_compositor::state::KylverState;
use kylver_compositor::xwayland::ManagedWindow;
use kylver_core::{Rect, WindowId};
use smithay::desktop::PopupManager;
use smithay::reexports::wayland_server::Resource;
use tear_host::Failure;

use super::XdgApp;
use super::actions::has_live_surface;
use super::client::{ConnectedXdgClient, TrackedWindow};

pub fn check_invariants(app: &XdgApp) -> Result<(), Failure> {
    if let Some(ref kb) = app.known_bug_hit {
        return Err(kb.clone());
    }
    check_protocol_errors(app)?;
    check_window_surface_bijection(app)?;
    check_disconnected_cleanup(app)?;
    check_focus_consistency(app)?;
    check_geometries_finite(app)?;
    check_modals_consistent(app)?;
    check_client_fractional_scales(app)?;
    check_popup_consistency(app)?;
    Ok(())
}

fn check_protocol_errors(app: &XdgApp) -> Result<(), Failure> {
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "wayland-protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    Ok(())
}

fn check_managed_window_entry(
    state: &KylverState,
    win_id: WindowId,
    managed: &ManagedWindow,
) -> Result<(), Failure> {
    if state.core.window(win_id).is_none() {
        return Err(Failure::assert(
            "window-in-core",
            format!("window {win_id:?} in state.windows missing from state.core"),
        ));
    }
    if !has_live_surface(managed) {
        return Err(Failure::assert(
            "window-live-surface",
            format!("managed window {win_id:?} has a dead wl_surface"),
        ));
    }
    Ok(())
}

fn check_window_surface_bijection(app: &XdgApp) -> Result<(), Failure> {
    let state = &app.state;
    if state.windows.len() != state.surface_to_window.len() {
        return Err(Failure::assert(
            "window-surface-bijection",
            format!(
                "windows.len()={} != surface_to_window.len()={}",
                state.windows.len(),
                state.surface_to_window.len()
            ),
        ));
    }
    for (&win_id, managed) in &state.windows {
        check_managed_window_entry(state, win_id, managed)?;
    }
    for &win_id in state.core.window_order() {
        if !state.windows.contains_key(&win_id) {
            return Err(Failure::assert(
                "core-window-in-state",
                format!("core window {win_id:?} missing from state.windows"),
            ));
        }
    }
    Ok(())
}

fn check_disconnected_cleanup(app: &XdgApp) -> Result<(), Failure> {
    if !app.clients.is_empty() {
        return Ok(());
    }
    let state = &app.state;
    if !state.windows.is_empty() {
        return Err(Failure::assert(
            "no-orphaned-windows-after-disconnect",
            format!(
                "all clients disconnected but {} windows still exist",
                state.windows.len()
            ),
        ));
    }
    if !state.modal_windows.is_empty() {
        return Err(Failure::assert(
            "no-orphaned-modals-after-disconnect",
            format!(
                "all clients disconnected but {} modal_windows still exist",
                state.modal_windows.len()
            ),
        ));
    }
    Ok(())
}

fn has_visible_window_on_active_ws(state: &KylverState) -> bool {
    let active_ws = state.core.active_workspace();
    state
        .core
        .window_order()
        .iter()
        .filter_map(|&id| state.core.window(id))
        .any(|w| w.workspace == active_ws && !w.stashed)
}

fn check_focus_consistency(app: &XdgApp) -> Result<(), Failure> {
    let state = &app.state;
    if let Some(focused) = state.core.focused_window() {
        let live = state.windows.contains_key(&focused) && state.core.window(focused).is_some();
        if !live {
            return Err(Failure::assert(
                "focused-window-exists",
                format!("focused window {focused:?} is not a live managed window"),
            ));
        }
        return Ok(());
    }
    let expects_focus = !state.core.is_locked() && !state.core.is_overview_active();
    if expects_focus && has_visible_window_on_active_ws(state) {
        return Err(Failure::assert(
            "visible-workspace-has-focus",
            format!(
                "active workspace {} has visible windows but focused_window is None",
                state.core.active_workspace()
            ),
        ));
    }
    Ok(())
}

fn is_valid_rect(r: Rect) -> bool {
    let finite = r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite();
    finite && r.width >= 0.0 && r.height >= 0.0
}

fn check_single_window_geometry(state: &KylverState, win_id: WindowId) -> Result<(), Failure> {
    let Some(win) = state.core.window(win_id) else {
        return Ok(());
    };
    if !is_valid_rect(win.desired_pose.rect) {
        return Err(Failure::assert(
            "finite-window-geometry",
            format!(
                "window {win_id:?} has invalid desired_pose.rect={:?}",
                win.desired_pose.rect
            ),
        ));
    }
    if win.configured_size.width < 0 || win.configured_size.height < 0 {
        return Err(Failure::assert(
            "non-negative-configured-size",
            format!(
                "window {win_id:?} has negative configured_size={:?}",
                win.configured_size
            ),
        ));
    }
    Ok(())
}

fn check_geometries_finite(app: &XdgApp) -> Result<(), Failure> {
    for &win_id in app.state.core.window_order() {
        check_single_window_geometry(&app.state, win_id)?;
    }
    Ok(())
}

fn check_single_modal(state: &KylverState, modal_id: WindowId) -> Result<(), Failure> {
    let live = state.windows.contains_key(&modal_id) && state.core.window(modal_id).is_some();
    if !live {
        return Err(Failure::assert(
            "no-orphaned-modals",
            format!("modal_windows contains dead window {modal_id:?}"),
        ));
    }
    let Some(parent_id) = state.modal_parent_window(modal_id) else {
        return Ok(());
    };
    if parent_id == modal_id {
        return Err(Failure::assert(
            "modal-not-self-parent",
            format!("window {modal_id:?} is its own modal parent"),
        ));
    }
    if state.core.window(parent_id).is_none() {
        return Err(Failure::assert(
            "modal-parent-live",
            format!("modal {modal_id:?} references missing parent {parent_id:?}"),
        ));
    }
    Ok(())
}

fn check_modals_consistent(app: &XdgApp) -> Result<(), Failure> {
    for &modal_id in &app.state.modal_windows {
        check_single_modal(&app.state, modal_id)?;
    }
    Ok(())
}

fn check_window_scale(
    ci: usize,
    cli: &ConnectedXdgClient,
    win: &TrackedWindow,
    expected: u32,
) -> Result<(), Failure> {
    if !win.mapped || win.fractional_scale.is_none() {
        return Ok(());
    }
    let got = cli
        .data
        .windows
        .get(&win.tag)
        .and_then(|ev| ev.preferred_scale);
    if got == Some(expected) {
        return Ok(());
    }
    if got.is_some_and(|g| g > expected) {
        let mut f = Failure::known_bug("fractional-scale-stuck-on-downscale").with_issue("#838");
        f.message = format!(
            "client {ci} win tag={} preferred_scale={got:?} stuck above output scale_120={expected} (surface_outputs.rs resolve_scale_120_for_sync keeps last_scale_120.max(output_scale_120) when pose_scale is None and output_changed is false)",
            win.tag
        );
        return Err(f);
    }
    Err(Failure::assert(
        "fractional-scale-matches-output",
        format!(
            "client {ci} win tag={} preferred_scale={got:?} expected Some({expected})",
            win.tag
        ),
    ))
}

fn check_client_fractional_scales(app: &XdgApp) -> Result<(), Failure> {
    for (ci, cli) in app.clients.iter().enumerate() {
        for win in &cli.windows {
            check_window_scale(ci, cli, win, app.expected_scale_120)?;
        }
    }
    Ok(())
}

fn check_client_popups(ci: usize, cli: &ConnectedXdgClient) -> Result<(), Failure> {
    for pop in &cli.popups {
        let Some((_, _, w, h)) = cli
            .data
            .popups
            .get(&pop.tag)
            .and_then(|ev| ev.last_geometry)
        else {
            continue;
        };
        if w <= 0 || h <= 0 {
            return Err(Failure::assert(
                "popup-positive-configure-size",
                format!(
                    "client {ci} popup tag={} got non-positive geometry ({w}x{h})",
                    pop.tag
                ),
            ));
        }
    }
    Ok(())
}

fn check_window_live_popups(managed: &ManagedWindow) -> Result<(), Failure> {
    let Some(root) = managed.wl_surface() else {
        return Ok(());
    };
    let has_dead =
        PopupManager::popups_for_surface(&root).any(|(popup, _)| !popup.wl_surface().is_alive());
    if has_dead {
        return Err(Failure::assert(
            "no-dead-tracked-popups",
            "PopupManager still tracks a dead popup surface under a live window",
        ));
    }
    Ok(())
}

fn check_popup_consistency(app: &XdgApp) -> Result<(), Failure> {
    for (ci, cli) in app.clients.iter().enumerate() {
        check_client_popups(ci, cli)?;
    }
    for managed in app.state.windows.values() {
        check_window_live_popups(managed)?;
    }
    Ok(())
}
