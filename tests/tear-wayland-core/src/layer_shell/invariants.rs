// SPDX-License-Identifier: MIT

use kylver_compositor::focus::FocusTarget;
use kylver_compositor::layer_shell::layer_level_rank;
use kylver_compositor::state::KylverState;
use kylver_compositor::{ShellDisableReason, ShellOwnershipMode};
use kylver_core::{
    LayerArrangeInput, LayerKeyboardInteractivity, LayerLevel, OutputInsets, Size,
    arrange_output_layers,
};
use smithay::reexports::wayland_server::Resource;
use tear_host::Failure;

use super::LayerShellApp;
use super::client::ConnectedLayerClient;

pub fn check_invariants(app: &LayerShellApp) -> Result<(), Failure> {
    if let Some(ref f) = app.recorded_failure {
        return Err(f.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "layer-shell-protocol-error",
            format!("unexpected Wayland protocol error on healthy client: {err}"),
        ));
    }
    check_arrangement_and_insets(&app.state)?;
    check_configure_and_closed_delivery(app)?;
    check_fullscreen_visibility(&app.state)?;
    check_keyboard_focus_arbiter(&app.state)?;
    check_disconnect_cleanup(app)?;
    check_ipc_summary_consistency(&app.state)?;
    check_shell_disable_config_precedence(app)?;
    Ok(())
}

fn output_logical_size(state: &KylverState, output_id: kylver_core::OutputId) -> Size {
    state
        .outputs
        .get(output_id)
        .map(kylver_compositor::output_registry::ManagedOutput::logical_size)
        .or_else(|| {
            state.core.output(output_id).map(|out| {
                Size::new(
                    (out.logical_rect.width.round() as i32).max(1),
                    (out.logical_rect.height.round() as i32).max(1),
                )
            })
        })
        .unwrap_or_else(|| state.core.output_size())
}

fn check_arrangement_and_insets(state: &KylverState) -> Result<(), Failure> {
    let focused = state.core.focused_output();
    let has_panels = state.shell.has_mounted_panels();
    for (&oid, out) in state.core.outputs() {
        let shell_insets = if has_panels {
            state.shell.exclusive_insets_for_output(oid, focused)
        } else {
            OutputInsets::default()
        };
        let inputs: Vec<LayerArrangeInput> = state
            .layer_shell
            .all_surfaces_for_output(oid)
            .filter(|r| !r.inert)
            .map(kylver_compositor::layer_shell::LayerSurfaceRecord::to_arrange_input)
            .collect();
        let arranged =
            arrange_output_layers(output_logical_size(state, oid), shell_insets, &inputs);
        for placement in &arranged.placements {
            if let Some(rec) = state.layer_shell.record(placement.id)
                && rec.mapped
                && !rec.inert
                && rec.geometry != placement.geometry
            {
                return Err(Failure::assert(
                    "layer-geometry-matches-oracle",
                    format!(
                        "surface {} geometry {:?} != oracle {:?}",
                        rec.namespace, rec.geometry, placement.geometry
                    ),
                ));
            }
        }
        let expected_insets = if has_panels || state.layer_shell.has_mapped_surfaces_on_output(oid)
        {
            arranged.total_insets
        } else if state.shell_ownership_mode == ShellOwnershipMode::Disabled {
            OutputInsets::default()
        } else {
            OutputInsets::new(state.default_top_inset, 0, 0, 0)
        };
        if out.insets != expected_insets {
            return Err(Failure::assert(
                "output-insets-match-combined-oracle",
                format!(
                    "output {oid:?} insets {:?} != expected {expected_insets:?} (has_panels={has_panels}, mode={:?})",
                    out.insets, state.shell_ownership_mode
                ),
            ));
        }
    }
    Ok(())
}

fn check_client_surfaces(state: &KylverState, cli: &ConnectedLayerClient) -> Result<(), Failure> {
    for surf in &cli.surfaces {
        let ev = cli.base.data.layer_surfaces.get(&surf.tag);
        let closed = ev.is_some_and(|e| e.closed);
        if surf.output_was_removed {
            if !closed {
                return Err(Failure::assert(
                    "removed-output-sends-closed",
                    format!(
                        "surface {} on removed output did not receive closed",
                        surf.namespace
                    ),
                ));
            }
            if state
                .layer_shell
                .all_surfaces()
                .any(|r| r.namespace == surf.namespace)
            {
                return Err(Failure::assert(
                    "removed-output-clears-record",
                    format!(
                        "surface {} on removed output still exists in runtime",
                        surf.namespace
                    ),
                ));
            }
            continue;
        }
        if let Some(ev) = ev {
            if let Some(bad) = ev.configures.iter().find(|&&(_, w, h)| w == 0 || h == 0) {
                return Err(Failure::assert(
                    "layer-configure-positive-size",
                    format!(
                        "surface {} received zero-sized configure {}x{}",
                        surf.namespace, bad.1, bad.2
                    ),
                ));
            }
            if surf.initial_commit_sent && !closed && ev.configures.is_empty() {
                return Err(Failure::assert(
                    "layer-initial-commit-configures",
                    format!(
                        "surface {} sent initial commit but received neither configure nor closed",
                        surf.namespace
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn check_configure_and_closed_delivery(app: &LayerShellApp) -> Result<(), Failure> {
    for &oid in &app.removed_outputs {
        if app
            .state
            .layer_shell
            .all_surfaces_for_output(oid)
            .next()
            .is_some()
        {
            return Err(Failure::assert(
                "removed-output-no-surfaces",
                format!("removed output {oid:?} still has layer surface records"),
            ));
        }
    }
    if let Some(rec) = app
        .state
        .layer_shell
        .all_surfaces()
        .find(|r| r.inert && r.mapped)
    {
        return Err(Failure::assert(
            "inert-surface-never-mapped",
            format!("inert surface {} is still marked mapped", rec.namespace),
        ));
    }
    if let Some(ref cli) = app.primary {
        check_client_surfaces(&app.state, cli)?;
    }
    if let Some(ref cli) = app.secondary {
        check_client_surfaces(&app.state, cli)?;
    }
    Ok(())
}

fn check_fullscreen_visibility(state: &KylverState) -> Result<(), Failure> {
    for rec in state.layer_shell.all_surfaces() {
        let has_fs = state.core.has_fullscreen_on_output(rec.output_id);
        let expected =
            !rec.inert && rec.mapped && (rec.current.layer == LayerLevel::Overlay || !has_fs);
        if rec.is_visible(has_fs) != expected {
            return Err(Failure::assert(
                "layer-fullscreen-visibility",
                format!(
                    "surface {} is_visible({has_fs})={} != expected {expected}",
                    rec.namespace,
                    rec.is_visible(has_fs)
                ),
            ));
        }
    }
    Ok(())
}

fn expected_exclusive_focus(state: &KylverState) -> Option<FocusTarget> {
    if let Some(shell_surf) = state.shell.exclusive_keyboard_surface() {
        return Some(FocusTarget::ShellPanel(shell_surf));
    }
    state
        .layer_shell
        .all_mapped_records()
        .filter(|r| {
            r.current.keyboard_interactivity == LayerKeyboardInteractivity::Exclusive
                && match r.current.layer {
                    LayerLevel::Overlay => true,
                    LayerLevel::Top => !state.core.has_fullscreen_on_output(r.output_id),
                    LayerLevel::Background | LayerLevel::Bottom => false,
                }
        })
        .max_by_key(|r| (layer_level_rank(r.current.layer), r.mapped_order))
        .map(|r| FocusTarget::LayerSurface(r.wl_surface.clone()))
}

fn check_keyboard_focus_arbiter(state: &KylverState) -> Result<(), Failure> {
    let kbd_focus = state.keyboard.current_focus();
    let expected = expected_exclusive_focus(state);
    if let Some(winner) = expected {
        if kbd_focus.as_ref() != Some(&winner) {
            return Err(Failure::assert(
                "exclusive-keyboard-arbiter",
                format!("expected exclusive focus {winner:?}, got {kbd_focus:?}"),
            ));
        }
        return Ok(());
    }
    let holding_on_demand = match kbd_focus {
        Some(FocusTarget::LayerSurface(ref surf)) => {
            let valid = state
                .layer_shell
                .record_for_surface(&surf.id())
                .is_some_and(|r| {
                    r.is_visible(state.core.has_fullscreen_on_output(r.output_id))
                        && r.current.keyboard_interactivity != LayerKeyboardInteractivity::None
                });
            if !valid {
                return Err(Failure::assert(
                    "no-stale-layer-keyboard-focus",
                    "keyboard focus points at unmapped, inert, fullscreen-hidden, destroyed, or non-interactive layer surface",
                ));
            }
            true
        }
        Some(FocusTarget::ShellPanel(ref surf)) => {
            let valid = state
                .shell
                .panel_for_surface(surf)
                .is_some_and(|p| p.visible);
            if !valid {
                return Err(Failure::assert(
                    "no-stale-shell-keyboard-focus",
                    "keyboard focus points at hidden or removed shell panel",
                ));
            }
            true
        }
        _ => false,
    };
    if !holding_on_demand
        && let Some(win_id) = state.core.focused_window()
        && let Some(win) = state.windows.get(&win_id)
        && let Some(expected_wl) = win.wl_surface()
        && kbd_focus != Some(FocusTarget::Wayland(expected_wl))
    {
        return Err(Failure::assert(
            "keyboard-focus-restored-to-app-window",
            format!(
                "no exclusive or on-demand overlay focused and focused_window={win_id:?}, but keyboard focus is {kbd_focus:?}"
            ),
        ));
    }
    for rec in state.layer_shell.all_surfaces() {
        if (!rec.mapped || rec.inert)
            && smithay::desktop::PopupManager::popups_for_surface(&rec.wl_surface)
                .next()
                .is_some()
        {
            return Err(Failure::assert(
                "unmapped-layer-has-no-popups",
                format!(
                    "unmapped or inert layer surface {} still has tracked popups",
                    rec.namespace
                ),
            ));
        }
    }
    Ok(())
}

fn check_disconnect_cleanup(app: &LayerShellApp) -> Result<(), Failure> {
    if app.primary.is_none() && app.secondary.is_none() && !app.state.layer_shell.is_empty() {
        return Err(Failure::assert(
            "layer-disconnect-prunes-all",
            format!(
                "all layer clients disconnected but {} records remain",
                app.state.layer_shell.len()
            ),
        ));
    }
    if let Some(ref primary_id) = app.primary_client_id
        && app.primary.is_none()
        && app
            .state
            .layer_shell
            .all_surfaces()
            .any(|r| &r.client_id == primary_id)
    {
        return Err(Failure::assert(
            "primary-disconnect-prunes-records",
            "primary layer client disconnected but its records still remain",
        ));
    }
    if let Some(ref secondary_id) = app.secondary_client_id
        && app.secondary.is_none()
        && app
            .state
            .layer_shell
            .all_surfaces()
            .any(|r| &r.client_id == secondary_id)
    {
        return Err(Failure::assert(
            "secondary-disconnect-prunes-records",
            "secondary layer client disconnected but its records still remain",
        ));
    }
    Ok(())
}

fn check_ipc_summary_consistency(state: &KylverState) -> Result<(), Failure> {
    let summaries = state.layer_shell.summaries(|oid| {
        state
            .outputs
            .get(oid)
            .map_or_else(|| "unknown".to_owned(), |o| o.info.name.clone())
    });
    let records: Vec<_> = state.layer_shell.all_surfaces().collect();
    if summaries.len() != records.len() {
        return Err(Failure::assert(
            "ipc-summary-count-matches",
            format!(
                "summaries len {} != records len {}",
                summaries.len(),
                records.len()
            ),
        ));
    }
    for (summary, rec) in summaries.iter().zip(records.iter()) {
        if summary.id != rec.id.0
            || summary.namespace != rec.namespace
            || summary.mapped != (rec.mapped && !rec.inert)
            || summary.x != rec.geometry.x
            || summary.y != rec.geometry.y
            || summary.width != rec.geometry.width
            || summary.height != rec.geometry.height
            || summary.exclusive_zone != rec.current.exclusive_zone
        {
            return Err(Failure::assert(
                "ipc-summary-fields-match",
                format!(
                    "summary {summary:?} mismatched record id={} ns={}",
                    rec.id.0, rec.namespace
                ),
            ));
        }
    }
    Ok(())
}

fn check_shell_disable_config_precedence(app: &LayerShellApp) -> Result<(), Failure> {
    let expected_enabled = app
        .kylver_toml_enabled
        .or(app.shell_toml_enabled)
        .unwrap_or(true);
    let expected_mode = if expected_enabled {
        app.state.base_shell_ownership
    } else {
        ShellOwnershipMode::Disabled
    };
    let expected_reason = (!expected_enabled).then_some(ShellDisableReason::Config);
    if app.state.shell_ownership_mode != expected_mode {
        return Err(Failure::assert(
            "shell-config-precedence-mode",
            format!(
                "shell_ownership_mode {:?} != expected {expected_mode:?} (shell.toml={:?}, kylver.toml={:?})",
                app.state.shell_ownership_mode, app.shell_toml_enabled, app.kylver_toml_enabled
            ),
        ));
    }
    if app.state.shell_disable_reason != expected_reason {
        return Err(Failure::assert(
            "shell-config-precedence-reason",
            format!(
                "shell_disable_reason {:?} != expected {expected_reason:?} (shell.toml={:?}, kylver.toml={:?})",
                app.state.shell_disable_reason, app.shell_toml_enabled, app.kylver_toml_enabled
            ),
        ));
    }
    Ok(())
}
