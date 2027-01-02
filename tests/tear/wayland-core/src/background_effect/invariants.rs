// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_compositor::backend::scene::resolve_scanout_window_opacity;
use kylver_compositor::background_effect::{
    MAX_BLUR_REGION_RECTS, region_attrs_eq, resolve_clipped_region_rects,
    surface_blur_rects_and_id, surface_has_effective_blur_region,
};
use kylver_compositor::xwayland::ManagedWindow;
use kylver_gpu::backdrop_blur_halo_px;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerWlSurface;
use smithay::utils::Rectangle;
use smithay::wayland::compositor::{RectangleKind, RegionAttributes};
use tear_host::Failure;

use super::client::{ConnectedBgClient, PRIMARY_MGR_TAG, SurfaceModel, server_surface_for};
use super::region_ref::{
    preset_expects_non_empty, rect_vec_area, rects_are_disjoint, resolve_expected_area,
    sample_point_matches,
};
use super::{BLUR_APP_ID, BackgroundEffectApp, RuleMode};

pub fn check_invariants(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(ref fail) = app.recorded_failure {
        return Err(fail.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    check_theme_and_halo(app)?;
    check_region_api_sanity()?;
    check_clients_and_caps(app)?;
    check_window_and_layer_counts(app)?;
    check_regular_surfaces(app)?;
    check_sandboxed_surface(app)?;
    check_rule_precedence_and_scanout(app)?;
    Ok(())
}

fn check_theme_and_halo(app: &BackgroundEffectApp) -> Result<(), Failure> {
    let expected_px = app.theme.expected_client_blur_px();
    let actual_px = app.state.client_backdrop_blur_px();
    if actual_px != expected_px {
        return Err(Failure::assert(
            "client-blur-px",
            format!(
                "theme={:?} expected client_backdrop_blur_px={expected_px}, got {actual_px}",
                app.theme
            ),
        ));
    }
    let halo = backdrop_blur_halo_px(actual_px);
    if actual_px == 0 && halo != 0 {
        return Err(Failure::assert(
            "halo-zero",
            format!("expected 0 halo, got {halo}"),
        ));
    }
    if actual_px > 0 && halo == 0 {
        return Err(Failure::assert(
            "halo-nonzero",
            "expected positive halo for blur_px > 0",
        ));
    }
    if actual_px > 1 && halo < backdrop_blur_halo_px(actual_px - 1) {
        return Err(Failure::assert(
            "halo-monotone",
            "backdrop_blur_halo_px not monotone",
        ));
    }
    Ok(())
}

fn check_region_api_sanity() -> Result<(), Failure> {
    let attrs = RegionAttributes {
        rects: vec![(
            RectangleKind::Add,
            Rectangle::new((0, 0).into(), (20, 20).into()),
        )],
    };
    if !resolve_clipped_region_rects(&attrs, (0, 10)).is_empty()
        || !resolve_clipped_region_rects(&attrs, (-5, 10)).is_empty()
    {
        return Err(Failure::assert(
            "region-empty-bounds",
            "expected empty clipped rects for non-positive surface bounds",
        ));
    }
    if !region_attrs_eq(Some(&attrs), Some(&attrs)) || region_attrs_eq(Some(&attrs), None) {
        return Err(Failure::assert(
            "region-eq",
            "region_attrs_eq violated reflexivity/nullity",
        ));
    }
    Ok(())
}

fn check_clients_and_caps(app: &BackgroundEffectApp) -> Result<(), Failure> {
    if let Some(ref cli) = app.regular {
        check_single_client_caps("regular", cli)?;
    }
    if let Some(ref cli) = app.sandboxed {
        check_single_client_caps("sandboxed", cli)?;
    }
    Ok(())
}

fn check_single_client_caps(label: &str, cli: &ConnectedBgClient) -> Result<(), Failure> {
    match cli.data.bg_global {
        Some((_, 1)) => {}
        other => {
            return Err(Failure::assert(
                "bg-global-version",
                format!(
                    "{label} client saw ext_background_effect_manager_v1={other:?}, expected version 1"
                ),
            ));
        }
    }
    let primary_actual = cli.data.mgr_caps.get(&PRIMARY_MGR_TAG);
    if primary_actual != Some(&cli.primary_mgr_expected_caps) {
        return Err(Failure::assert(
            "bg-caps-primary",
            format!(
                "{label} primary manager caps mismatch: expected {:?}, got {primary_actual:?}",
                cli.primary_mgr_expected_caps
            ),
        ));
    }
    for mgr in &cli.extra_mgrs {
        let actual = cli.data.mgr_caps.get(&mgr.tag);
        if actual != Some(&mgr.expected_caps) {
            return Err(Failure::assert(
                "bg-caps-extra",
                format!(
                    "{label} extra manager tag={} caps mismatch: expected {:?}, got {actual:?}",
                    mgr.tag, mgr.expected_caps
                ),
            ));
        }
    }
    Ok(())
}

fn check_window_and_layer_counts(app: &BackgroundEffectApp) -> Result<(), Failure> {
    let reg_present = usize::from(app.state.find_window_by_app_id(BLUR_APP_ID).is_some());
    let sbx_present = usize::from(app.state.find_window_by_app_id("sbx-blur-app").is_some());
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

fn check_regular_surfaces(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let mut seen_ids = HashSet::new();
    let Some(ref mut cli) = app.regular else {
        return Ok(());
    };
    let Some(srv_client) = cli.server_client.clone() else {
        return Ok(());
    };
    let display = &app.display;
    if let Some(ref mut tl) = cli.toplevel
        && let Some(srv) = server_surface_for(display, &srv_client, &tl.wl_surface)
    {
        check_surface_model("regular-toplevel", &srv, &mut tl.model, &mut seen_ids)?;
    }
    if let Some(ref mut p) = cli.popup
        && let Some(srv) = server_surface_for(display, &srv_client, &p.wl_surface)
    {
        check_surface_model("regular-popup", &srv, &mut p.model, &mut seen_ids)?;
    }
    if let Some(ref mut l) = cli.layer
        && let Some(srv) = server_surface_for(display, &srv_client, &l.wl_surface)
    {
        check_surface_model("regular-layer", &srv, &mut l.model, &mut seen_ids)?;
    }
    if let Some(ref mut s) = cli.subsurface
        && let Some(srv) = server_surface_for(display, &srv_client, &s.wl_surface)
    {
        check_surface_model("regular-sync-sub", &srv, &mut s.model, &mut seen_ids)?;
    }
    if let Some(ref mut b) = cli.bare
        && let Some(srv) = server_surface_for(display, &srv_client, &b.wl_surface)
    {
        check_surface_model("regular-bare", &srv, &mut b.model, &mut seen_ids)?;
    }
    Ok(())
}

fn check_sandboxed_surface(app: &mut BackgroundEffectApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id("sbx-blur-app") else {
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
    let Some(ref mut tl) = app.sandboxed.as_mut().and_then(|c| c.toplevel.as_mut()) else {
        return Ok(());
    };
    let mut seen_ids = HashSet::new();
    check_surface_model("sandboxed-toplevel", &srv, &mut tl.model, &mut seen_ids)?;
    let expected_client_blur = app.theme.expected_client_blur_px() > 0
        && preset_expects_non_empty(tl.model.committed_preset, tl.model.size);
    let actual_client_blur = app.state.window_has_effective_client_blur(win_id);
    if actual_client_blur != expected_client_blur {
        return Err(Failure::assert(
            "sbx-window-client-blur",
            format!(
                "sandboxed window expected client_blur={expected_client_blur}, got {actual_client_blur}"
            ),
        ));
    }
    let (_, is_opaque) = resolve_scanout_window_opacity(&app.state, win_id, 1.0, true);
    if is_opaque == expected_client_blur {
        return Err(Failure::assert(
            "sbx-scanout-gating",
            format!(
                "sandboxed window scanout is_opaque={is_opaque} conflicted with client_blur={expected_client_blur}"
            ),
        ));
    }
    Ok(())
}

fn check_surface_model(
    label: &str,
    srv: &ServerWlSurface,
    model: &mut SurfaceModel,
    seen_ids: &mut HashSet<u64>,
) -> Result<(), Failure> {
    let actual = surface_blur_rects_and_id(srv, model.size);
    let expect_non_empty = preset_expects_non_empty(model.committed_preset, model.size);
    if surface_has_effective_blur_region(srv, model.size) != expect_non_empty {
        return Err(Failure::assert(
            "surface-blur-presence",
            format!(
                "{label}: expected effective_blur={expect_non_empty} for committed={:?}, actual={actual:?}",
                model.committed_preset
            ),
        ));
    }
    let Some((effect_id, rects)) = actual else {
        return Ok(());
    };
    if let Some(prev) = model.last_known_effect_id {
        if prev != effect_id {
            return Err(Failure::assert(
                "effect-id-stable",
                format!("{label}: effect_id changed from {prev} to {effect_id}"),
            ));
        }
    } else {
        model.last_known_effect_id = Some(effect_id);
    }
    if !seen_ids.insert(effect_id) {
        return Err(Failure::assert(
            "effect-id-unique",
            format!("{label}: duplicate effect_id {effect_id}"),
        ));
    }
    if rects.len() > MAX_BLUR_REGION_RECTS {
        return Err(Failure::assert(
            "rect-cap",
            format!(
                "{label}: rect count {} exceeded cap {MAX_BLUR_REGION_RECTS}",
                rects.len()
            ),
        ));
    }
    if !rects_are_disjoint(&rects) {
        return Err(Failure::assert(
            "rects-disjoint",
            format!("{label}: overlapping blur rects: {rects:?}"),
        ));
    }
    for r in rects.as_ref() {
        if r.x < 0.0
            || r.y < 0.0
            || r.width <= 0.0
            || r.height <= 0.0
            || r.x + r.width > model.size.0 as f32
            || r.y + r.height > model.size.1 as f32
        {
            return Err(Failure::assert(
                "rect-bounds",
                format!("{label}: rect {r:?} out of bounds {:?}", model.size),
            ));
        }
    }
    if let Some(expected_area) = resolve_expected_area(model.committed_preset, model.size) {
        let actual_area = rect_vec_area(&rects);
        if actual_area != expected_area {
            return Err(Failure::assert(
                "rect-area",
                format!(
                    "{label}: preset={:?} expected area {expected_area}, got {actual_area} ({rects:?})",
                    model.committed_preset
                ),
            ));
        }
        if let Some(preset) = model.committed_preset {
            for (sx, sy) in [(1, 1), (25, 25), (45, 5), (90, 50), (150, 120)] {
                if sx >= model.size.0 || sy >= model.size.1 {
                    continue;
                }
                let expect_in = sample_point_matches(preset, model.size, sx, sy);
                let actual_in = rects.iter().any(|r| {
                    let x = sx as f32 + 0.5;
                    let y = sy as f32 + 0.5;
                    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
                });
                if expect_in != actual_in {
                    return Err(Failure::assert(
                        "rect-sample-point",
                        format!(
                            "{label}: preset={preset:?} point ({sx},{sy}) expected={expect_in}, actual={actual_in}"
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_rule_precedence_and_scanout(app: &BackgroundEffectApp) -> Result<(), Failure> {
    let Some(win_id) = app.state.find_window_by_app_id(BLUR_APP_ID) else {
        return Ok(());
    };
    let Some(cli) = app.regular.as_ref() else {
        return Ok(());
    };
    let root_blur = cli
        .toplevel
        .as_ref()
        .is_some_and(|t| preset_expects_non_empty(t.model.committed_preset, t.model.size));
    let sub_blur = cli
        .subsurface
        .as_ref()
        .is_some_and(|s| preset_expects_non_empty(s.model.committed_preset, s.model.size));
    let expected_override = matches!(
        app.rule_mode,
        RuleMode::BlurTrue | RuleMode::BlurFalse | RuleMode::BlurTrueFullscreenExempt
    );
    let actual_override = app.state.window_compositor_blur_overrides_client(win_id);
    if actual_override != expected_override {
        return Err(Failure::assert(
            "rule-override-mismatch",
            format!(
                "rule={:?} expected override={expected_override}, got {actual_override}",
                app.rule_mode
            ),
        ));
    }
    let expected_client_blur =
        app.theme.expected_client_blur_px() > 0 && !expected_override && (root_blur || sub_blur);
    let actual_client_blur = app.state.window_has_effective_client_blur(win_id);
    if actual_client_blur != expected_client_blur {
        return Err(Failure::assert(
            "window-client-blur",
            format!(
                "theme={:?} rule={:?} root={root_blur} sub={sub_blur} expected={expected_client_blur}, got {actual_client_blur}",
                app.theme, app.rule_mode
            ),
        ));
    }
    let is_fullscreen = app.state.core.window(win_id).is_some_and(|w| w.fullscreen);
    let rule_blur_px = app
        .theme
        .expected_compositor_blur_px()
        .max(app.theme.expected_client_blur_px());
    let expected_comp_blur = match app.rule_mode {
        RuleMode::BlurTrue => rule_blur_px > 0,
        RuleMode::BlurTrueFullscreenExempt => !is_fullscreen && rule_blur_px > 0,
        RuleMode::None | RuleMode::BlurFalse | RuleMode::BlurUnsetNative => false,
    };
    let expected_opaque = !expected_client_blur && !expected_comp_blur;
    let (eff_opacity, actual_opaque) =
        resolve_scanout_window_opacity(&app.state, win_id, 1.0, true);
    if eff_opacity.to_bits() != 1.0_f32.to_bits() {
        return Err(Failure::assert(
            "scanout-opacity",
            format!("expected opacity 1.0, got {eff_opacity}"),
        ));
    }
    if actual_opaque != expected_opaque {
        return Err(Failure::assert(
            "scanout-gating",
            format!(
                "theme={:?} rule={:?} fs={is_fullscreen} client_blur={expected_client_blur} comp_blur={expected_comp_blur} expected_opaque={expected_opaque}, got {actual_opaque}",
                app.theme, app.rule_mode
            ),
        ));
    }
    Ok(())
}
