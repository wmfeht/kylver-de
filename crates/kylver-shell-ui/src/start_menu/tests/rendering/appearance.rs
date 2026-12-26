// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::{kylver_light, tokyo_night};

#[test]
fn start_menu_inherits_fonts_base_size_borders_corner_roundness_and_theme_colors() {
    check_live_font_families();
    check_base_size_scaling();
    check_panel_border();
    check_corner_radii();
    check_theme_fills();
}

fn check_live_font_families() {
    let hub = ServiceHub::offline();
    let mut snap1 = hub.snapshot();
    snap1.theme.tokens = tokyo_night();
    snap1.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
    snap1.theme.tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    snap1.slices.theme = 1;

    let mut panel = StartMenu::from_snapshot(&snap1)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("panel with custom fonts");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport(VIEWPORT, 1.0);
    panel.set_visible(true);
    let (init_sans, init_mono) = panel.cpu_runtime().runtime().state.resolved_font_families();
    assert!(
        init_sans.contains("IBM Plex Sans"),
        "initial sans stack must include configured sans font: {init_sans}"
    );
    assert!(
        init_mono.contains("FiraCode Nerd Font"),
        "initial mono stack must include configured mono font: {init_mono}"
    );

    let mut snap2 = snap1.clone();
    snap2.theme.tokens.typography.sans = "Ubuntu".to_owned();
    snap2.theme.tokens.typography.mono = "DejaVu Sans Mono".to_owned();
    snap2.slices.theme = 2;
    let ctx2 = context(snap2, true);
    panel.on_context(&ctx2);
    let _ = panel
        .step_frame(FRAME, &dispatcher)
        .expect("step after font family change");
    let (updated_sans, updated_mono) = panel.cpu_runtime().runtime().state.resolved_font_families();
    assert!(
        updated_sans.contains("Ubuntu"),
        "live theme update must propagate sans family: {updated_sans}"
    );
    assert!(
        updated_mono.contains("DejaVu Sans Mono"),
        "live theme update must propagate mono family: {updated_mono}"
    );
}

fn check_base_size_scaling() {
    let mut small_tokens = SemanticTokens::dark_default();
    small_tokens.typography.base_size = 12.0;
    let (small_panel, _, _) = render_panel_with_tokens(small_tokens);

    let mut large_tokens = SemanticTokens::dark_default();
    large_tokens.typography.base_size = 18.0;
    let (large_panel, _, _) = render_panel_with_tokens(large_tokens);

    for key in ["startmenu-header", "startmenu-footer"] {
        let small = presented(small_panel.cpu_runtime(), key);
        let large = presented(large_panel.cpu_runtime(), key);
        assert!(
            large[3] > small[3],
            "18pt base_size must grow {key} height: 12pt={}, 18pt={}",
            small[3],
            large[3]
        );
    }
}

fn check_panel_border() {
    let mut bordered_tokens = SemanticTokens::dark_default();
    bordered_tokens.effects.panel_border = true;
    let (bordered_panel, _, _) = render_panel_with_tokens(bordered_tokens);
    assert!(
        bordered_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-panel-border")
            .is_some(),
        "startmenu-panel-border must render when panel_border = true"
    );

    let mut borderless_tokens = SemanticTokens::dark_default();
    borderless_tokens.effects.panel_border = false;
    let (borderless_panel, _, _) = render_panel_with_tokens(borderless_tokens);
    assert!(
        borderless_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-panel-border")
            .is_none(),
        "startmenu-panel-border must be omitted when panel_border = false"
    );
}

fn check_corner_radii() {
    for (roundness, base_radius, expected_radius) in [
        (0.0_f32, 4.0_f32, 0.0_f32),
        (1.0_f32, 0.0_f32, 0.0_f32),
        (1.0_f32, 4.0_f32, 12.0_f32),
        (1.5_f32, 4.0_f32, 18.0_f32),
        (1.0_f32, 8.0_f32, 24.0_f32),
    ] {
        let mut tokens = SemanticTokens::dark_default();
        tokens.roundness = roundness;
        tokens.base_radius = base_radius;
        let (p, _, _) = render_panel_with_tokens(tokens);
        let inst = painted_rect(p.cpu_runtime(), "startmenu-panel");
        for corner in inst.radii {
            assert!(
                (corner - expected_radius).abs() < 0.05,
                "roundness={roundness} base_radius={base_radius}: expected corner {expected_radius}, got {:?}",
                inst.radii
            );
        }
    }
}

fn check_theme_fills() {
    for theme in [tokyo_night(), kylver_light()] {
        let (p, _, look) = render_panel_with_tokens(theme);
        let srgb = p.cpu_runtime().runtime().srgb_blend();
        let inst = filled_rect(p.cpu_runtime(), "startmenu-panel");
        let expected = expected_premul(look.transparency.panel_fill(look.bg_overlay), srgb);
        assert!(
            approx_rgba(inst.fill, expected, 0.02),
            "theme {} panel fill {:?} != expected {:?}",
            look.name,
            inst.fill,
            expected
        );
    }
}

fn check_branded_glyph(rt: &CpuPanelRuntime<StartMenuState>, key: &str, expected: [f32; 4]) {
    let rect = presented(rt, key);
    let glyph = rt
        .instances()
        .iter()
        .find(|inst| is_icon_inside(inst, rect) && approx_rgba(inst.fill, expected, 0.02))
        .unwrap_or_else(|| panic!("{key} branded glyph must render with opaque bg_base fill"));
    assert!(
        (glyph.fill[3] - 1.0).abs() < 0.02,
        "{key} branded glyph alpha must stay opaque at surface_opacity=0.0, got {:?}",
        glyph.fill
    );
}

#[test]
fn start_menu_branded_app_icon_glyphs_stay_opaque_at_zero_surface_opacity() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.transparency.surface_opacity = 0.0;
    tokens.transparency.raised_opacity = 0.0;
    tokens.transparency.frosted_glass = false;
    let look = KylverLook::from_tokens(&tokens);
    // Sanity check: `kit.c.bg_base` has alpha 0.0 under `surface_opacity = 0.0`, while
    // `look.transparency.opaque(look.bg_base)` stays opaque (`a = 1.0`).
    assert!(look.kit.c.bg_base.a.abs() < 1e-4);
    assert!((look.transparency.opaque(look.bg_base).a - 1.0).abs() < 1e-6);

    let mut launcher = fixture_launcher();
    launcher.apps.push(sample_app(
        "kylver",
        "Kylver Settings",
        "kylver-settings",
        &["settings"],
    ));
    launcher.menu_tree =
        build_kylver_menu_tree(&launcher.apps, kylver_services::bundled_preset_names());
    launcher.pins = PinStore::from_ids(["apps.kylver".to_owned()]);

    let state = StartMenuState::new(look.clone(), launcher, LauncherConfig::default());
    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("create start menu panel");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport(VIEWPORT, 1.0);
    panel.set_visible(true);
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let meta = panel
        .step_frame(0.0, &dispatcher)
        .expect("render home")
        .expect("commit home");
    assert_eq!(meta.glass.blur_px, 0);
    assert_eq!(meta.glass.opacity_u8, 0);

    // 1. Pinned tile (`pinned_tile_visual` branded_tile branch) glyph must remain opaque.
    let srgb = panel.cpu_runtime().runtime().srgb_blend();
    let expected_glyph = expected_premul(look.transparency.opaque(look.bg_base), srgb);
    check_branded_glyph(
        panel.cpu_runtime(),
        &pinned_tile_key("apps.kylver"),
        expected_glyph,
    );

    // 2. Browse Apps row (`app_icon_tile` branded_tile branch) glyph must remain opaque.
    panel.cpu_runtime_mut().update_state(|s, _tx| {
        s.open_all_apps(None);
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let _ = panel
        .step_frame(FRAME, &dispatcher)
        .expect("render browse apps");
    let row_idx = panel
        .cpu_runtime()
        .runtime()
        .state
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.kylver")
        .expect("apps.kylver row in browse apps");
    check_branded_glyph(
        panel.cpu_runtime(),
        &row_element_key(row_idx),
        expected_glyph,
    );
}

#[test]
fn start_menu_tooltips_use_active_kylver_theme_tokens() {
    for tokens in [
        SemanticTokens::dark_default(),
        kylver_light(),
        tokyo_night(),
    ] {
        let (mut panel, _, look) = render_panel_with_tokens(tokens);
        let help_look = view::startmenu_help_look(&look);
        assert_ne!(
            help_look,
            rune::HelpLook::system(look.kit.dark),
            "start menu tooltips must override Rune's unthemed system tooltip look"
        );
        let (bx, by) = panel
            .cpu_runtime()
            .runtime()
            .find(LOCK_BUTTON_KEY)
            .expect("Lock shortcut button center");
        panel.cpu_runtime_mut().pointer_move(bx, by);
        let rt = panel.cpu_runtime_mut().runtime_mut();
        rt.frame(1.0 / 60.0);
        rt.frame(0.6);
        rt.frame(0.2);
        let tip_rect = rt
            .help_tooltip()
            .map(|(_, rect)| rect)
            .expect("tooltip visible after hovering settings button");
        let srgb = rt.srgb_blend();
        let tip_inst = panel
            .cpu_runtime()
            .instances()
            .iter()
            .copied()
            .rfind(|inst| inst.params[1] == 0.0 && same_rect(inst.rect, tip_rect))
            .expect("tooltip background instance");
        let expected_fill = expected_premul(look.transparency.panel_fill(look.bg_elevated), srgb);
        assert!(
            approx_rgba(tip_inst.fill, expected_fill, 0.02),
            "tooltip fill {:?} != themed expected {:?}",
            tip_inst.fill,
            expected_fill
        );
    }
}

fn is_icon_box_inside(inst: &Instance, tile: [f32; 4]) -> bool {
    inst.params[1] == 0.0
        && inst.fill[3] > 0.01
        && (inst.rect[2] - 30.0).abs() <= 4.0
        && (inst.rect[3] - 30.0).abs() <= 4.0
        && inst.rect[0] >= tile[0]
        && inst.rect[1] >= tile[1]
        && inst.rect[0] + inst.rect[2] <= tile[0] + tile[2]
        && inst.rect[1] + inst.rect[3] <= tile[1] + tile[3]
}

fn assert_unboxed_shelf_icon(
    rt: &CpuPanelRuntime<StartMenuState>,
    item_id: &str,
    expected_fg: rune::Color,
) {
    let srgb = rt.runtime().srgb_blend();
    let tile = presented(rt, &pinned_tile_key(item_id));
    let icon = rt
        .instances()
        .iter()
        .find(|inst| is_icon_inside(inst, tile) && inst.rect[2] >= 22.0 && inst.rect[3] >= 22.0)
        .unwrap_or_else(|| panic!("{item_id} must render a larger unboxed icon glyph"));
    let expected = expected_premul(expected_fg, srgb);
    assert!(
        approx_rgba(icon.fill, expected, 0.03),
        "{item_id} icon tint {:?} != expected {expected:?}",
        icon.fill
    );
    let box_bg = rt
        .instances()
        .iter()
        .find(|inst| is_icon_box_inside(inst, tile));
    assert!(
        box_bg.is_none(),
        "{item_id} must not render a colored rounded box behind its icon: {box_bg:?}"
    );
}

#[test]
fn pinned_shelf_icons_render_unboxed_larger_and_preserve_custom_symbolic_tint() {
    use kylver_services::AppOverride;

    let look = KylverLook::from_tokens(&SemanticTokens::dark_default());
    let mut launcher = fixture_launcher();
    launcher.pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.firefox".to_owned()]);
    assert!(launcher.app_overrides.set(
        "firefox",
        AppOverride {
            icon: None,
            color: Some("#12ab34".to_owned()),
            display_name: None,
        },
    ));
    launcher.apply_app_overrides();

    let state = StartMenuState::new(look.clone(), launcher, LauncherConfig::default());
    let mut panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("create start menu panel");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport(VIEWPORT, 1.0);
    panel.set_visible(true);
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let _ = panel.step_frame(0.0, &dispatcher).expect("render home");
    let rt = panel.cpu_runtime();

    assert_unboxed_shelf_icon(rt, "apps.foot", look.kit.c.icon_accent);
    let custom = view::override_accent_color(&look, Some("#12ab34")).expect("custom color");
    assert_unboxed_shelf_icon(rt, "apps.firefox", custom);
}
