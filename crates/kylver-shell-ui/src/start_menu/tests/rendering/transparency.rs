// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn start_menu_glass_spec_and_panel_fill_reflect_disabled_and_low_medium_high_transparency() {
    let fallback = StartMenu::surface_spec();
    assert!(fallback.glass_blur_px > 0);
    assert!(fallback.glass_opacity_u8 < u8::MAX);

    // 1. Transparency completely disabled -> opaque 255, blur 0, opaque panel & sub-surfaces.
    let mut disabled_tokens = SemanticTokens::dark_default();
    disabled_tokens.transparency.surface_opacity = 1.0;
    disabled_tokens.transparency.raised_opacity = 1.0;
    disabled_tokens.transparency.frosted_glass = false;
    disabled_tokens.transparency.backdrop_blur = 24.0;

    let (disabled_panel, disabled_meta, disabled_look) =
        render_panel_with_tokens(disabled_tokens.clone(), LauncherLayout::StartMenu);
    assert!(!disabled_look.transparency.enabled);
    let opaque = PanelGlassSpec {
        blur_px: 0,
        opacity_u8: 255,
    };
    assert_eq!(
        disabled_panel
            .cpu_runtime()
            .runtime()
            .state
            .glass_spec(&fallback),
        opaque
    );
    assert_eq!(disabled_meta.glass, opaque);
    let disabled_srgb = disabled_panel.cpu_runtime().runtime().srgb_blend();
    let disabled_panel_inst = filled_rect(disabled_panel.cpu_runtime(), "startmenu-panel");
    assert!(
        (disabled_panel_inst.fill[3] - 1.0).abs() < 0.01,
        "disabled transparency must render opaque panel fill, got {:?}",
        disabled_panel_inst.fill
    );
    assert!(approx_rgba(
        disabled_panel_inst.fill,
        expected_premul(
            disabled_look
                .transparency
                .panel_fill(disabled_look.bg_overlay),
            disabled_srgb
        ),
        0.02
    ));

    let (disabled_omacast, _, _) =
        render_panel_with_tokens(disabled_tokens, LauncherLayout::Omacast);
    let disabled_footer_inst = painted_rect(disabled_omacast.cpu_runtime(), "startmenu-footer");
    assert!(
        (disabled_footer_inst.fill[3] - 1.0).abs() < 0.01,
        "disabled transparency must keep opaque omacast footer, got {:?}",
        disabled_footer_inst.fill
    );

    // 2. Low, medium, and high opacity with frosted glass blur both ON and OFF.
    for frosted in [false, true] {
        check_opacity_levels(frosted, disabled_panel_inst.fill[3]);
    }
}

fn check_opacity_levels(frosted: bool, opaque_alpha: f32) {
    let mut prev_panel_alpha = 0.0_f32;
    for (level, expected_u8) in [(0.25_f32, 64_u8), (0.55_f32, 140_u8), (0.90_f32, 230_u8)] {
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.surface_opacity = level;
        tokens.transparency.raised_opacity = 0.96;
        tokens.transparency.frosted_glass = frosted;
        tokens.transparency.backdrop_blur = 24.0;

        let (panel, meta, look) = render_panel_with_tokens(tokens, LauncherLayout::StartMenu);
        let expected_blur = if frosted { 24 } else { 0 };
        assert_eq!(
            meta.glass,
            PanelGlassSpec {
                blur_px: expected_blur,
                opacity_u8: expected_u8,
            },
            "frosted={frosted} level={level} glass_spec mismatch"
        );

        let srgb = panel.cpu_runtime().runtime().srgb_blend();
        let inst = filled_rect(panel.cpu_runtime(), "startmenu-panel");
        let expected_fill = expected_premul(look.transparency.panel_fill(look.bg_overlay), srgb);
        assert!(
            approx_rgba(inst.fill, expected_fill, 0.02),
            "frosted={frosted} level={level}: panel fill {:?} != expected {:?}",
            inst.fill,
            expected_fill
        );
        assert!(
            inst.fill[3] > prev_panel_alpha,
            "panel alpha must increase monotonically: level={level}, prev={prev_panel_alpha}, cur={}",
            inst.fill[3]
        );
        prev_panel_alpha = inst.fill[3];
    }
    assert!(
        prev_panel_alpha < opaque_alpha,
        "enabled translucent alpha ({prev_panel_alpha}) must stay below disabled opaque alpha ({})",
        opaque_alpha
    );
}

#[test]
fn start_menu_subregions_preserve_transparency_without_opaque_fills() {
    // Low surface_opacity with high raised_opacity verifies no sub-region paints an opaque
    // 0.96 / 1.0 rectangle over a translucent Start Menu card.
    let mut tokens = SemanticTokens::dark_default();
    tokens.transparency.surface_opacity = 0.30;
    tokens.transparency.raised_opacity = 0.96;
    tokens.transparency.frosted_glass = true;
    tokens.transparency.backdrop_blur = 20.0;

    // 1. Classic StartMenu layout: panel, search box, All apps button, pinned tile, context menu.
    let (mut panel, meta, look) =
        render_panel_with_tokens(tokens.clone(), LauncherLayout::StartMenu);
    assert_eq!(meta.glass.blur_px, 20);
    assert_eq!(meta.glass.opacity_u8, 77);
    check_translucent_controls(panel.cpu_runtime(), &look);
    check_context_popup(&mut panel);

    // 2. Omacast layout: footer strip must remain translucent (not opaque `kit.c.layer_01`).
    let (omacast_panel, _, omacast_look) =
        render_panel_with_tokens(tokens.clone(), LauncherLayout::Omacast);
    let omacast_srgb = omacast_panel.cpu_runtime().runtime().srgb_blend();
    let footer_inst = painted_rect(omacast_panel.cpu_runtime(), "startmenu-footer");
    assert!(
        footer_inst.fill[3] < 0.20,
        "Omacast footer must stay softly translucent rather than opaque layer_01, got {}",
        footer_inst.fill[3]
    );
    assert!(approx_rgba(
        footer_inst.fill,
        expected_premul(view::omacast_footer_fill(&omacast_look), omacast_srgb),
        0.02
    ));

    check_component_surfaces(tokens, omacast_look);
}

fn check_translucent_controls(rt: &CpuPanelRuntime<StartMenuState>, look: &KylverLook) {
    let srgb = rt.runtime().srgb_blend();
    let panel_inst = filled_rect(rt, "startmenu-panel");
    assert!(
        panel_inst.fill[3] < 0.35,
        "panel must be translucent at 0.30 opacity, got {}",
        panel_inst.fill[3]
    );

    let search_inst = filled_rect(rt, "startmenu-search-box");
    assert!(
        search_inst.fill[3] < 0.30,
        "search box must not paint an opaque fill over translucent panel, got {}",
        search_inst.fill[3]
    );
    assert!(approx_rgba(
        search_inst.fill,
        expected_premul(view::control_surface_fill(look), srgb),
        0.02
    ));

    let all_apps_inst = filled_rect(rt, "startmenu-all-apps-btn");
    assert!(
        all_apps_inst.fill[3] < 0.30,
        "All apps button must stay translucent, got {}",
        all_apps_inst.fill[3]
    );

    let pin_inst = filled_rect(rt, &pinned_tile_key("apps.foot"));
    assert!(
        pin_inst.fill[3] < 0.30,
        "pinned tile must scale with overlay opacity, got {}",
        pin_inst.fill[3]
    );
}

fn check_context_popup(panel: &mut RunePanelComponent<StartMenuState>) {
    // Open right-click context menu on a pinned tile and verify its popup backdrop stays
    // translucent (capped at overlay_opacity) rather than painting an opaque surface.
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.cpu_runtime_mut().update_state(|s, _tx| {
        s.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 860.0, y: 260.0 },
        );
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let _ = panel
        .step_frame(FRAME, &dispatcher)
        .expect("step frame with context menu");
    let ctx_item_rect = presented(panel.cpu_runtime(), "ctx-launch");
    // Find the popup card container rect enclosing `ctx-launch` (larger than the item, smaller
    // than the Start Menu panel).
    let ctx_popup_inst = panel
        .cpu_runtime()
        .instances()
        .iter()
        .copied()
        .rfind(|inst| {
            inst.params[1] == 0.0
                && inst.fill[3] > 0.0
                && inst.rect[0] <= ctx_item_rect[0] + 1.0
                && inst.rect[1] <= ctx_item_rect[1] + 1.0
                && inst.rect[0] + inst.rect[2] >= ctx_item_rect[0] + ctx_item_rect[2] - 1.0
                && inst.rect[1] + inst.rect[3] >= ctx_item_rect[1] + ctx_item_rect[3] - 1.0
                && inst.rect[2] < 400.0
                && inst.rect[3] > ctx_item_rect[3] + 8.0
        })
        .expect("context menu popup surface rect");
    assert!(
        ctx_popup_inst.fill[3] <= 0.35,
        "context menu popup must inherit transparency cap, got {}",
        ctx_popup_inst.fill[3]
    );
}

fn check_component_surfaces(tokens: SemanticTokens, omacast_look: KylverLook) {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.theme.tokens = tokens;
    snap.theme.revision = 5;
    snap.config.launcher.layout = LauncherLayout::Omacast;
    let ctx = context(snap, true);
    let (tx_c, _rx_c) = mpsc::channel();
    let disp_c = ShellDispatcher::from_mpsc(tx_c);
    let comp = StartMenu::from_state(StartMenuState::new(
        omacast_look,
        fixture_launcher(),
        LauncherConfig {
            layout: LauncherLayout::Omacast,
            ..LauncherConfig::default()
        },
    ));
    let rt = render_component(comp, ctx, disp_c);
    let comp_panel_inst = filled_rect(&rt, "startmenu-panel");
    assert!(
        comp_panel_inst.fill[3] < 0.35,
        "component_view panel must be translucent, got {}",
        comp_panel_inst.fill[3]
    );
    let comp_footer_inst = painted_rect(&rt, "startmenu-footer");
    assert!(
        comp_footer_inst.fill[3] < 0.20,
        "component_view omacast footer must stay translucent, got {}",
        comp_footer_inst.fill[3]
    );
}
