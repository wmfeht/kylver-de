// SPDX-License-Identifier: MIT

use kylver_compositor::focus::FocusTarget;
use kylver_compositor::state::KylverState;
use kylver_core::OutputInsets;
use smithay::reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface};
use tear_host::Failure;

use super::ShellProtoApp;
use super::client::{ConnectedRuneClient, ConnectedShellClient, PanelEventState, TrackedPanel};

pub fn check_invariants(app: &ShellProtoApp) -> Result<(), Failure> {
    if let Some(ref f) = app.recorded_failure {
        return Err(f.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "shell-proto-protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    check_shell_disconnected_cleanup(app)?;
    check_output_exclusive_insets(&app.state)?;
    check_shell_keyboard_focus(&app.state)?;
    check_shell_client_events(app)?;
    check_rune_surfaces(app)?;
    Ok(())
}

fn check_shell_disconnected_cleanup(app: &ShellProtoApp) -> Result<(), Failure> {
    if app.shell.is_some() {
        return Ok(());
    }
    let state = &app.state;
    let count = state.shell.panels().count();
    if count != 0 {
        return Err(Failure::assert(
            "shell-disconnect-prunes-panels",
            format!("shell client disconnected but {count} panels still remain"),
        ));
    }
    let zero = OutputInsets::new(state.default_top_inset, 0, 0, 0);
    for (&oid, out) in state.core.outputs() {
        if out.insets != zero {
            return Err(Failure::assert(
                "shell-disconnect-resets-insets",
                format!(
                    "shell disconnected but output {oid:?} still has non-zero insets {:?}",
                    out.insets
                ),
            ));
        }
    }
    Ok(())
}

fn check_output_exclusive_insets(state: &KylverState) -> Result<(), Failure> {
    let focused = state.core.focused_output();
    let has_panels = state.shell.has_mounted_panels();
    for (&oid, out) in state.core.outputs() {
        let expected = if has_panels {
            state.shell.exclusive_insets_for_output(oid, focused)
        } else {
            OutputInsets::new(state.default_top_inset, 0, 0, 0)
        };
        if out.insets != expected {
            return Err(Failure::assert(
                "output-insets-match-shell-exclusive-zones",
                format!(
                    "output {oid:?} insets={:?} != expected {expected:?} (has_panels={has_panels})",
                    out.insets
                ),
            ));
        }
    }
    Ok(())
}

fn focused_window_wl_surface(state: &KylverState) -> Option<WlSurface> {
    let win_id = state.core.focused_window()?;
    state.windows.get(&win_id)?.wl_surface()
}

fn check_non_exclusive_keyboard_focus(
    state: &KylverState,
    kbd_focus: Option<FocusTarget>,
) -> Result<(), Failure> {
    if let Some(FocusTarget::ShellPanel(ref focused_surf)) = kbd_focus {
        let valid = state
            .shell
            .panel_for_surface(focused_surf)
            .is_some_and(|p| p.visible);
        if !valid {
            return Err(Failure::assert(
                "no-stale-shell-keyboard-focus",
                "keyboard focus points at a hidden or removed shell panel",
            ));
        }
        return Ok(());
    }
    if let Some(expected_wl) = focused_window_wl_surface(state)
        && kbd_focus != Some(FocusTarget::Wayland(expected_wl))
    {
        return Err(Failure::assert(
            "keyboard-focus-restored-to-app-window",
            format!(
                "no exclusive shell panel active and focused_window={:?}, but keyboard focus is {kbd_focus:?}",
                state.core.focused_window()
            ),
        ));
    }
    Ok(())
}

fn check_shell_keyboard_focus(state: &KylverState) -> Result<(), Failure> {
    let kbd_focus = state.keyboard.current_focus();
    if let Some(excl_surf) = state.shell.exclusive_keyboard_surface() {
        if kbd_focus != Some(FocusTarget::ShellPanel(excl_surf)) {
            return Err(Failure::assert(
                "exclusive-panel-owns-keyboard-focus",
                format!("visible exclusive panel exists but keyboard focus is {kbd_focus:?}"),
            ));
        }
        return Ok(());
    }
    check_non_exclusive_keyboard_focus(state, kbd_focus)
}

fn is_valid_panel_configure(cfg: &(u32, u32, u32, String)) -> bool {
    cfg.0 > 0 && cfg.1 > 0 && cfg.2 >= 60 && !cfg.3.is_empty()
}

fn check_panel_configures(tag: u32, ev: &PanelEventState) -> Result<(), Failure> {
    if !ev.closed && ev.configures.is_empty() {
        return Err(Failure::assert(
            "panel-received-configure",
            format!("panel tag={tag} never received configure or closed"),
        ));
    }
    if let Some(bad) = ev.configures.iter().find(|c| !is_valid_panel_configure(c)) {
        return Err(Failure::assert(
            "panel-configure-valid",
            format!(
                "panel tag={tag} received invalid configure ({}x{} scale={} out={:?})",
                bad.0, bad.1, bad.2, bad.3
            ),
        ));
    }
    Ok(())
}

fn check_panel_frame_dones(
    shell: &ConnectedShellClient,
    panel: &TrackedPanel,
    ev: &PanelEventState,
) -> Result<(), Failure> {
    if ev.frame_dones.len() == panel.expected_frame_dones {
        return Ok(());
    }
    if shell.manager_destroyed_explicitly {
        let mut f =
            Failure::known_bug("shell-manager-destroy-prunes-live-panels").with_issue("#830");
        f.message = format!(
            "panel tag={} expected {} frame_done events, got {} after explicit kylver_shell_manager_v1.destroy (shell_protocol.rs Dispatch::destroyed unconditionally calls manager::destroyed -> remove_panels_for_client without sending panel.closed, contradicting kylver-shell-v1.xml:173-177)",
            panel.tag,
            panel.expected_frame_dones,
            ev.frame_dones.len()
        );
        return Err(f);
    }
    Err(Failure::assert(
        "panel-frame-done-count",
        format!(
            "panel tag={} expected {} frame_done events, got {}",
            panel.tag,
            panel.expected_frame_dones,
            ev.frame_dones.len()
        ),
    ))
}

fn check_shell_client_events(app: &ShellProtoApp) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_ref() else {
        return Ok(());
    };
    if let Some(ref parse_err) = shell.base.data.snapshot_parse_error {
        return Err(Failure::assert(
            "shell-snapshot-valid-json",
            parse_err.clone(),
        ));
    }
    if shell.base.data.state_snapshots.is_empty() {
        return Err(Failure::assert(
            "shell-received-initial-snapshot",
            "connected shell client never received an initial state_snapshot",
        ));
    }
    for panel in &shell.panels {
        let Some(ev) = shell.base.data.panels.get(&panel.tag) else {
            continue;
        };
        check_panel_configures(panel.tag, ev)?;
        check_panel_frame_dones(shell, panel, ev)?;
    }
    Ok(())
}

fn check_rune_client_frame_dones(cli: &ConnectedRuneClient) -> Result<(), Failure> {
    for rs in &cli.surfaces {
        let got = cli
            .base
            .data
            .surfaces
            .get(&rs.tag)
            .map_or(0, |ev| ev.frame_dones.len());
        if got != rs.expected_frame_dones {
            return Err(Failure::assert(
                "rune-frame-done-count",
                format!(
                    "rune surface tag={} expected {} frame_done events, got {got}",
                    rs.tag, rs.expected_frame_dones
                ),
            ));
        }
    }
    Ok(())
}

fn check_rune_surfaces(app: &ShellProtoApp) -> Result<(), Failure> {
    let state = &app.state;
    if app.rune_client.is_none() && !state.rune_surfaces.is_empty() {
        return Err(Failure::assert(
            "rune-disconnect-prunes-surfaces",
            format!(
                "rune client disconnected but {} rune surfaces remain",
                state.rune_surfaces.len()
            ),
        ));
    }
    if let Some(dead) = state
        .rune_surfaces
        .surfaces()
        .find(|r| !r.surface.is_alive())
    {
        return Err(Failure::assert(
            "rune-surface-alive",
            format!("dead rune surface {:?} left in RuneSurfaceState", dead.id),
        ));
    }
    if let Some(cli) = app.rune_client.as_ref() {
        check_rune_client_frame_dones(cli)?;
    }
    Ok(())
}
