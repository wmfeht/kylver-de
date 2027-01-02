// SPDX-License-Identifier: MIT

use kylver_compositor::alpha_modifier::{
    multiplier_u32_to_f32, multiply_opacity, states_alpha_multiplier,
    states_has_non_opaque_alpha_modifier, surface_alpha_multiplier,
};
use kylver_compositor::backend::scene::resolve_scanout_window_opacity;
use kylver_compositor::xwayland::ManagedWindow;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerWlSurface;
use smithay::wayland::compositor::with_states;
use tear_host::Failure;

use super::client::{
    ConnectedAlphaClient, SurfaceModel, expected_multiplier_f32, server_surface_for,
};
use super::{ALPHA_APP_ID, AlphaModifierApp, RuleMode, SBX_ALPHA_APP_ID};

pub fn check_invariants(app: &mut AlphaModifierApp) -> Result<(), Failure> {
    if let Some(ref fail) = app.recorded_failure {
        return Err(fail.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    check_math_api_sanity()?;
    check_clients_visibility(app)?;
    check_window_and_layer_counts(app)?;
    check_regular_surfaces(app)?;
    check_sandboxed_surface(app)?;
    check_rule_precedence_and_scanout(app)?;
    Ok(())
}

fn check_math_api_sanity() -> Result<(), Failure> {
    if multiplier_u32_to_f32(0).to_bits() != 0.0_f32.to_bits()
        || multiplier_u32_to_f32(u32::MAX).to_bits() != 1.0_f32.to_bits()
    {
        return Err(Failure::assert(
            "multiplier-endpoints",
            "multiplier_u32_to_f32 violated 0/u32::MAX endpoints",
        ));
    }
    if multiplier_u32_to_f32(u32::MAX - 500) >= 1.0 {
        return Err(Failure::assert(
            "multiplier-near-one",
            "expected u32::MAX - 500 to remain strictly below 1.0",
        ));
    }
    if multiplier_u32_to_f32(u32::MAX - 1).to_bits() != 1.0_f32.to_bits() {
        return Err(Failure::assert(
            "multiplier-near-one-round",
            "expected u32::MAX - 1 to round to 1.0 in f32",
        ));
    }
    if multiply_opacity(f32::NAN, 0.5) != 0.0
        || multiply_opacity(f32::INFINITY, 0.5) != 0.0
        || multiply_opacity(f32::NEG_INFINITY, 0.5) != 0.0
        || multiply_opacity(-0.5, 0.5) != 0.0
        || (multiply_opacity(0.5, f32::NAN) - 0.5).abs() > 1e-6
        || (multiply_opacity(0.5, 2.0) - 0.5).abs() > 1e-6
        || (multiply_opacity(2.0, 0.25) - 0.25).abs() > 1e-6
    {
        return Err(Failure::assert(
            "multiply-opacity-clamp",
            "multiply_opacity failed NaN/Inf/clamp invariant",
        ));
    }
    Ok(())
}

fn check_clients_visibility(app: &AlphaModifierApp) -> Result<(), Failure> {
    if let Some(ref cli) = app.regular {
        check_single_client_visibility("regular", cli)?;
    }
    if let Some(ref cli) = app.sandboxed {
        check_single_client_visibility("sandboxed", cli)?;
    }
    Ok(())
}

fn check_single_client_visibility(label: &str, cli: &ConnectedAlphaClient) -> Result<(), Failure> {
    match cli.data.alpha_global {
        Some((_, 1)) => Ok(()),
        other => Err(Failure::assert(
            "alpha-global-version",
            format!("{label} client saw wp_alpha_modifier_v1={other:?}, expected version 1"),
        )),
    }
}

fn check_window_and_layer_counts(app: &AlphaModifierApp) -> Result<(), Failure> {
    let reg_present = usize::from(app.state.find_window_by_app_id(ALPHA_APP_ID).is_some());
    let sbx_present = usize::from(app.state.find_window_by_app_id(SBX_ALPHA_APP_ID).is_some());
    if reg_present != app.expect_regular_window_count {
        return Err(Failure::assert(
            "reg-window-count",
            format!(
                "expected regular window count {}, got {reg_present}",
                app.expect_regular_window_count
            ),
        ));
    }
    if sbx_present != app.expect_sandboxed_window_count {
        return Err(Failure::assert(
            "sbx-window-count",
            format!(
                "expected sandboxed window count {}, got {sbx_present}",
                app.expect_sandboxed_window_count
            ),
        ));
    }
    let actual_layers = app.state.layer_shell.len();
    if actual_layers != app.expect_layer_count {
        return Err(Failure::assert(
            "layer-count",
            format!(
                "expected layer count {}, got {actual_layers}",
                app.expect_layer_count
            ),
        ));
    }
    Ok(())
}

fn check_surface_model(
    label: &str,
    srv: &ServerWlSurface,
    model: &SurfaceModel,
) -> Result<(), Failure> {
    let expected = model.expected_committed_f32();
    let expected_non_opaque = expected < 1.0;
    let actual = surface_alpha_multiplier(srv);
    if actual.to_bits() != expected.to_bits() {
        return Err(Failure::assert(
            "surface-alpha-mismatch",
            format!(
                "{label}: expected alpha {expected} (committed={:?}, pending={:?}), got {actual}",
                model.committed_factor, model.pending_factor
            ),
        ));
    }
    let (states_alpha, states_non_opaque) = with_states(srv, |states| {
        (
            states_alpha_multiplier(states),
            states_has_non_opaque_alpha_modifier(states),
        )
    });
    if states_alpha.to_bits() != actual.to_bits() {
        return Err(Failure::assert(
            "states-alpha-mismatch",
            format!("{label}: states_alpha_multiplier={states_alpha} != {actual}"),
        ));
    }
    if states_non_opaque != expected_non_opaque {
        return Err(Failure::assert(
            "states-non-opaque-mismatch",
            format!(
                "{label}: expected states_has_non_opaque_alpha_modifier={expected_non_opaque}, got {states_non_opaque}"
            ),
        ));
    }
    Ok(())
}

fn check_regular_surfaces(app: &AlphaModifierApp) -> Result<(), Failure> {
    let Some(ref cli) = app.regular else {
        return Ok(());
    };
    let Some(ref srv_client) = cli.server_client else {
        return Ok(());
    };
    let display = &app.display;
    if let Some(ref tl) = cli.toplevel
        && let Some(srv) = server_surface_for(display, srv_client, &tl.wl_surface)
    {
        check_surface_model("regular-toplevel", &srv, &tl.model)?;
    }
    if let Some(ref p) = cli.popup
        && let Some(srv) = server_surface_for(display, srv_client, &p.wl_surface)
    {
        check_surface_model("regular-popup", &srv, &p.model)?;
    }
    if let Some(ref l) = cli.layer
        && let Some(srv) = server_surface_for(display, srv_client, &l.wl_surface)
    {
        check_surface_model("regular-layer", &srv, &l.model)?;
    }
    if let Some(ref s) = cli.subsurface
        && let Some(srv) = server_surface_for(display, srv_client, &s.wl_surface)
    {
        check_surface_model("regular-sync-sub", &srv, &s.model)?;
    }
    if let Some(ref b) = cli.bare
        && let Some(srv) = server_surface_for(display, srv_client, &b.wl_surface)
    {
        check_surface_model("regular-bare", &srv, &b.model)?;
    }
    Ok(())
}

fn check_sandboxed_surface(app: &AlphaModifierApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(SBX_ALPHA_APP_ID) else {
        return Ok(());
    };
    let Some(srv) = app
        .state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
    else {
        return Ok(());
    };
    let Some(tl) = app.sandboxed.as_ref().and_then(|c| c.toplevel.as_ref()) else {
        return Ok(());
    };
    check_surface_model("sandboxed-toplevel", &srv, &tl.model)?;
    let expected_root = expected_multiplier_f32(tl.model.committed_factor);
    let actual_root = app.state.window_root_alpha_multiplier(win_id);
    if actual_root.to_bits() != expected_root.to_bits() {
        return Err(Failure::assert(
            "sbx-root-alpha",
            format!("sandboxed window expected root alpha {expected_root}, got {actual_root}"),
        ));
    }
    let expected_non_opaque = expected_root < 1.0;
    let actual_non_opaque = app.state.window_has_non_opaque_client_alpha(win_id);
    if actual_non_opaque != expected_non_opaque {
        return Err(Failure::assert(
            "sbx-non-opaque",
            format!(
                "sandboxed window expected non_opaque={expected_non_opaque}, got {actual_non_opaque}"
            ),
        ));
    }
    for (pose_opacity, surf_opaque) in [(1.0_f32, true), (1.0_f32, false), (0.5_f32, true)] {
        let (eff_op, actual_opaque) =
            resolve_scanout_window_opacity(&app.state, win_id, pose_opacity, surf_opaque);
        let expected_op = (pose_opacity * expected_root).clamp(0.0, 1.0);
        if (eff_op - expected_op).abs() > 1e-6 {
            return Err(Failure::assert(
                "sbx-scanout-opacity",
                format!(
                    "sandboxed scanout opacity mismatch (pose={pose_opacity}): expected {expected_op}, got {eff_op}"
                ),
            ));
        }
        let expected_opaque = surf_opaque && !expected_non_opaque;
        if actual_opaque != expected_opaque {
            return Err(Failure::assert(
                "sbx-scanout-opaque",
                format!(
                    "sandboxed scanout is_opaque mismatch (surf_opaque={surf_opaque}, root={expected_root}): expected {expected_opaque}, got {actual_opaque}"
                ),
            ));
        }
    }
    Ok(())
}

fn check_rule_precedence_and_scanout(app: &AlphaModifierApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(ALPHA_APP_ID) else {
        return Ok(());
    };
    let Some(cli) = app.regular.as_ref() else {
        return Ok(());
    };
    let Some(tl) = cli.toplevel.as_ref() else {
        return Ok(());
    };
    let is_fullscreen = app.state.core.window(win_id).is_some_and(|w| w.fullscreen);
    let (expected_override, rule_opacity) = match app.rule_mode {
        RuleMode::None | RuleMode::Native => (false, 1.0_f32),
        RuleMode::CompositorOpaque => (true, 1.0_f32),
        RuleMode::CompositorTranslucent => (true, 0.75_f32),
        RuleMode::CompositorOpaqueFullscreenExempt => (!is_fullscreen, 1.0_f32),
        RuleMode::CompositorTranslucentFullscreenExempt => {
            if is_fullscreen {
                (false, 1.0_f32)
            } else {
                (true, 0.75_f32)
            }
        }
    };
    let trans = app
        .state
        .resolve_window_transparency_for_current_state(win_id);
    if trans.overrides_client_alpha_modifier() != expected_override {
        return Err(Failure::assert(
            "rule-override-mismatch",
            format!(
                "rule={:?} fs={is_fullscreen} expected override={expected_override}, got {}",
                app.rule_mode,
                trans.overrides_client_alpha_modifier()
            ),
        ));
    }
    let expected_root = tl.model.expected_committed_f32();
    let actual_root = app.state.window_root_alpha_multiplier(win_id);
    if actual_root.to_bits() != expected_root.to_bits() {
        return Err(Failure::assert(
            "window-root-alpha",
            format!("expected window_root_alpha_multiplier={expected_root}, got {actual_root}"),
        ));
    }
    let sub_non_opaque = cli
        .subsurface
        .as_ref()
        .is_some_and(|s| s.model.committed_mapped && s.model.is_committed_non_opaque());
    let tree_non_opaque = tl.model.is_committed_non_opaque() || sub_non_opaque;
    let expected_non_opaque = !expected_override && tree_non_opaque;
    let actual_non_opaque = app.state.window_has_non_opaque_client_alpha(win_id);
    if actual_non_opaque != expected_non_opaque {
        return Err(Failure::assert(
            "window-non-opaque",
            format!(
                "rule={:?} fs={is_fullscreen} root={expected_root} sub_non_opaque={sub_non_opaque}: expected window_has_non_opaque_client_alpha={expected_non_opaque}, got {actual_non_opaque}",
                app.rule_mode
            ),
        ));
    }
    let rule_forces_compositing = rule_opacity < 0.999;
    for (pose_opacity, surf_opaque) in [
        (1.0_f32, true),
        (1.0_f32, false),
        (0.5_f32, true),
        (0.5_f32, false),
    ] {
        let (eff_op, actual_opaque) =
            resolve_scanout_window_opacity(&app.state, win_id, pose_opacity, surf_opaque);
        let expected_op = if expected_override {
            (pose_opacity * rule_opacity).clamp(0.0, 1.0)
        } else {
            (pose_opacity * expected_root).clamp(0.0, 1.0)
        };
        if (eff_op - expected_op).abs() > 1e-6 {
            return Err(Failure::assert(
                "scanout-opacity",
                format!(
                    "rule={:?} fs={is_fullscreen} pose={pose_opacity} root={expected_root}: expected {expected_op}, got {eff_op}",
                    app.rule_mode
                ),
            ));
        }
        let expected_opaque = surf_opaque && !rule_forces_compositing && !expected_non_opaque;
        if actual_opaque != expected_opaque {
            return Err(Failure::assert(
                "scanout-gating",
                format!(
                    "rule={:?} fs={is_fullscreen} surf_opaque={surf_opaque} root={expected_root} sub_non_opaque={sub_non_opaque}: expected is_opaque={expected_opaque}, got {actual_opaque}",
                    app.rule_mode
                ),
            ));
        }
    }
    Ok(())
}
