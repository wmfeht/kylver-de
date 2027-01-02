// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::BorderStyleOverride;

fn draw(dock: Dock) -> CpuPanelRuntime<Dock> {
    let mut panel = dock.runtime("dock:test".into()).expect("create dock");
    panel.set_viewport((800., 432.), 1.);
    let glass = panel.inspect_state(Dock::glass);
    let frame = panel.step_frame(0., glass).expect("render").expect("frame");
    assert_eq!(frame.glass, glass);
    panel
}

fn fill(panel: &CpuPanelRuntime<Dock>, key: &str) -> rune::render::Instance {
    let rect = panel
        .runtime()
        .presented(key)
        .unwrap_or_else(|| panic!("missing {key}"))
        .0;
    panel
        .instances()
        .iter()
        .copied()
        .find(|i| i.params[1] == 0. && i.fill[3] > 0. && i.rect == rect)
        .unwrap_or_else(|| panic!("missing fill for {key} at {rect:?}"))
}

#[test]
fn dock_style_is_independent_of_other_panels_and_tracks_live_updates() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.effects.shell_inherit_decorations = true;
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .border = Some(BorderStyleOverride {
        enabled: Some(true),
        thickness: Some(4.),
        ..Default::default()
    });
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::AtRest)
        .border = Some(BorderStyleOverride {
        enabled: Some(false),
        ..Default::default()
    });
    let shell = crate::resolve_shell_decoration_chrome(&tokens);
    let mut panel = fixture(vec![window(1)])
        .runtime("dock:test".into())
        .expect("panel");
    panel.set_viewport((800., 432.), 1.);
    assert!(tokens.effects.dock_use_at_rest);
    for at_rest in [true, false, true] {
        tokens.effects.dock_use_at_rest = at_rest;
        DockTheme::from_tokens(&tokens).apply(&mut panel);
        let frame = panel
            .step_frame(0.016, Default::default())
            .expect("render")
            .expect("changed style");
        let width = if at_rest { 0. } else { 4. };
        assert_eq!(
            panel.inspect_state(|d| d.look.panel_card_border_width(1.)),
            width
        );
        assert_eq!(crate::resolve_shell_decoration_chrome(&tokens), shell);
        panel.on_frame_done(frame.slot_idx, frame.frame_seq);
    }
    tokens.effects.shell_inherit_decorations = false;
    assert!(
        DockTheme::from_tokens(&tokens)
            .0
            .active_panel_decoration()
            .is_none()
    );
}

#[test]
fn translucent_dock_and_popup_fills_match_theme_and_glass_metadata() {
    let theme = ThemeService::offline();
    for (enabled, at_rest, expected) in [(false, false, 1.), (true, false, 0.6), (true, true, 0.5)]
    {
        theme
            .apply_compositor_toml(&format!(
                r#"
            [effects]
            shell_inherit_decorations = true
            dock_use_at_rest = {at_rest}
            [transparency]
            enabled = {enabled}
            surface_opacity = 0.6
            raised_opacity = 0.9
            unfocused_multiplier = 1.25
            frosted_glass = true
            backdrop_blur = 19.0
        "#
            ))
            .expect("receive theme");
        let mut dock = fixture(vec![window(1)]);
        dock.look = DockTheme::from_service(&theme).0;
        let glass = dock.glass();
        assert_eq!(glass.blur_px, if enabled { 19 } else { 0 });
        assert!((f32::from(glass.opacity_u8) / 255. - expected).abs() < 0.004);
        let alpha = if enabled {
            dock.look.bg_overlay.a * expected
        } else {
            1.
        };
        dock.button(point(&dock, 1), PointerButton::Secondary, true);
        let panel = draw(dock);
        for key in ["dock-menu", "dock-shelf"] {
            let actual = fill(&panel, key).fill[3];
            assert!(
                (actual - alpha).abs() < 0.01,
                "{key}: {actual} expected {alpha}"
            );
        }
    }
}

#[test]
fn tooltip_fits_label_without_window_chrome() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.effects.shell_inherit_decorations = true;
    tokens.transparency.enabled = Some(true);
    tokens.transparency.surface_opacity = 0.65;
    let mut dock = fixture(vec![window(1)]);
    dock.look = DockTheme::from_tokens(&tokens).0;
    let expected = dock.look.transparency.panel_fill(dock.look.bg_overlay);
    let (x, y) = point(&dock, 1);
    dock.motion(x, y);
    let panel = draw(dock);
    let tip = fill(&panel, "dock-tooltip");
    let [left, top, width, height] = tip.rect;
    assert!((left + width / 2. - x).abs() <= 0.5);
    assert!(width < 100. && height <= 24., "{:?}", tip.rect);
    assert_eq!(top + height, 352.);
    assert_eq!(tip.params[0], 0.);
    assert!(tip.fill[3] < 0.66);
    assert_eq!(tip.fill[3], expected.a);
}

#[test]
fn long_tooltips_stay_on_screen_near_both_edges() {
    for index in [0, 13] {
        let mut dock = fixture(
            (1..=12)
                .map(|id| WindowSummary {
                    app_id: format!("app-{id}"),
                    ..window(id)
                })
                .collect(),
        );
        dock.items[index].label = "Long window title\n".repeat(40);
        let (x, y) = point(&dock, index);
        dock.motion(x, y);
        let panel = draw(dock);
        let [left, _, width, _] = fill(&panel, "dock-tooltip").rect;
        assert!(left >= 8. && left + width <= 792.);
        assert!(width <= kylver_shell_core::TOOLTIP_MAX_WIDTH);
    }
}
