// SPDX-License-Identifier: MIT

use kylver_tokens::{bundled_presets, kylver_light, tokyo_night};
use rune::el;

use super::*;
use crate::to_rune_color;

fn assert_semantic_colors(look: &KylverLook, tokens: &SemanticTokens) {
    for (channel, actual, token) in [
        ("bg_base", look.bg_base, tokens.surface.base),
        ("bg_raised", look.bg_raised, tokens.surface.raised),
        ("bg_bar", look.bg_bar, tokens.surface.bar),
        ("bg_elevated", look.bg_elevated, tokens.surface.elevated),
        ("bg_overlay", look.bg_overlay, tokens.surface.overlay),
        ("bg_scrim", look.bg_scrim, tokens.surface.scrim),
        ("accent", look.accent, tokens.surface.accent),
        ("border_subtle", look.border_subtle, tokens.border.subtle),
        ("border_base", look.border_base, tokens.border.base),
        ("border_accent", look.border_accent, tokens.border.accent),
        ("border_danger", look.border_danger, tokens.border.danger),
        ("text_strong", look.text_strong, tokens.text.strong),
        ("text_base", look.text_base, tokens.text.base),
        ("text_muted", look.text_muted, tokens.text.muted),
        ("text_accent", look.text_accent, tokens.text.accent),
        ("text_danger", look.text_danger, tokens.text.danger),
        ("text_warning", look.text_warning, tokens.text.warning),
        ("text_success", look.text_success, tokens.text.success),
    ] {
        assert_eq!(actual, to_rune_color(token), "{channel}");
    }
}

fn assert_custom_fonts(look: &KylverLook) {
    assert_eq!(look.families.sans, "IBM Plex Sans");
    assert_eq!(look.families.mono, "FiraCode Nerd Font");
    assert_eq!(
        look.font_families(),
        ("IBM Plex Sans", "FiraCode Nerd Font")
    );
}

fn assert_scaled_radii(look: &KylverLook) {
    // Parametric roundness and concentric math
    assert!((look.round(8.0) - 12.0).abs() < 1e-4);
    assert!((look.concentric_round(8.0, 4.0) - 8.0).abs() < 1e-4);
    assert_eq!(look.concentric_round(4.0, 20.0), 0.0);
    for invalid in [-5.0, f32::NAN] {
        assert_eq!(look.round(invalid), 0.0);
    }
    assert!((look.kit.radius.md - 9.0).abs() < 1e-4);
}

#[test]
fn from_tokens_maps_palette_kit_families_and_roundness() {
    let mut tokens = tokyo_night();
    tokens.roundness = 1.5;
    tokens.typography.sans = "IBM Plex Sans".to_owned();
    tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    tokens.typography.base_size = 15.0;

    let look = KylverLook::from_tokens(&tokens);
    assert_eq!(look.name, "tokyo-night");
    assert!(!look.is_light);
    assert!(look.kit.dark);
    assert_semantic_colors(&look, &tokens);
    assert_custom_fonts(&look);
    assert!((look.font_scale() - 1.25).abs() < 1e-6);
    assert_scaled_radii(&look);
}

fn assert_state_colors(look: &KylverLook, preset: &SemanticTokens) {
    assert_eq!(look.kit.c.danger.fg, to_rune_color(preset.text.danger));
    assert_eq!(look.kit.c.warning.fg, to_rune_color(preset.text.warning));
    assert_eq!(look.kit.c.success.fg, to_rune_color(preset.text.success));
}

#[test]
fn from_tokens_supports_all_bundled_presets_and_light_polarity() {
    for preset in bundled_presets() {
        let look = KylverLook::from_tokens(&preset);
        assert_eq!(look.is_light, preset.is_light);
        assert_eq!(look.kit.dark, !preset.is_light);
        assert_eq!(look.kit.c.bg_accent, to_rune_color(preset.surface.accent));
        assert_state_colors(&look, &preset);
    }

    let light = KylverLook::from_tokens(&kylver_light());
    assert!(light.is_light);
    assert!(!light.kit.dark);
    assert_light_effects(&light.effects);
}

fn assert_light_effects(effects: &SurfaceEffects) {
    assert!(!effects.glow_on);
    assert!(effects.shadow_on);
}

fn assert_focused_opacity(focused: &KylverLook) {
    assert!((focused.transparency.surface_opacity - 0.80).abs() < 1e-4);
    assert!((focused.transparency.raised_opacity - 0.85).abs() < 1e-4);
    assert!((focused.transparency.overlay_opacity - 0.80).abs() < 1e-4);
}

fn assert_panel_effects(focused: &KylverLook) {
    // SurfaceEffects bleed and apply_to smoke test
    assert!(focused.effects.glow_on);
    assert!(focused.effects.shadow_on);
    assert!(focused.effects.max_bleed_px() > 0.0);
    let bar_fx = focused.effects.for_bar();
    assert!(!bar_fx.glow_on);
    assert!(!bar_fx.shadow_on);
    assert_eq!(bar_fx.max_bleed_px(), 0.0);
    let _panel = focused.effects.apply_to(el().size(320.0, 200.0));
}

#[test]
fn transparency_and_surface_effects_helpers_behave_consistently() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.transparency.surface_opacity = 0.80;
    tokens.transparency.raised_opacity = 0.85;
    tokens.transparency.frosted_glass = true;
    tokens.transparency.backdrop_blur = 20.0;
    tokens.transparency.unfocused_multiplier = 1.5;

    let focused = KylverLook::from_tokens_with_focus(&tokens, true);
    assert!(focused.transparency.enabled);
    assert!(focused.transparency.frosted_glass);
    assert_focused_opacity(&focused);

    let unfocused = KylverLook::from_tokens_with_focus(&tokens, false);
    // 20% * 1.5 = 30% transparency -> 0.70 alpha
    assert!((unfocused.transparency.surface_opacity - 0.70).abs() < 1e-4);

    let frosted = focused.transparency.frosted_border(focused.border_subtle);
    assert!(frosted.to_oklab()[0] >= focused.border_subtle.to_oklab()[0]);
    assert!(frosted.a >= focused.transparency.frost_border.a);

    let fill = focused.transparency.panel_fill(focused.bg_base);
    assert!((fill.a - focused.transparency.overlay_opacity).abs() < 1e-4);

    assert_panel_effects(&focused);
}

#[test]
fn transparency_and_effects_sanitize_non_finite_and_out_of_range_inputs() {
    let mut t = Transparency {
        enabled: true,
        surface_opacity: f32::NAN,
        raised_opacity: f32::INFINITY,
        overlay_opacity: f32::NAN,
        frosted_glass: true,
        backdrop_blur: f32::INFINITY,
        frost_border: Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 5.0,
        },
    };

    let border = t.frosted_border(Color {
        r: 0.2,
        g: 0.3,
        b: 0.4,
        a: f32::NAN,
    });
    assert!(border.a.is_finite() && (0.0..=1.0).contains(&border.a));

    let fill = t.panel_fill(Color {
        r: 0.1,
        g: 0.1,
        b: 0.1,
        a: f32::INFINITY,
    });
    assert!(fill.a.is_finite() && (0.0..=1.0).contains(&fill.a));

    let ov = t.overlay_color(Color::WHITE);
    assert!(ov.a.is_finite() && (0.0..=1.0).contains(&ov.a));

    t.overlay_opacity = -2.0;
    assert_eq!(t.overlay_color(Color::WHITE).a, 0.0);
    t.overlay_opacity = 4.0;
    assert_eq!(t.overlay_color(Color::WHITE).a, 1.0);

    // Non-finite backdrop blur does not panic or emit invalid blur.
    let _card = t.apply_backdrop(el().size(100.0, 100.0));
    t.backdrop_blur = f32::NAN;
    let _card2 = t.apply_backdrop(el().size(100.0, 100.0));

    let mut fx = KylverLook::default().effects;
    fx.shadow_blur = f32::NAN;
    fx.shadow_spread = f32::INFINITY;
    fx.shadow_offset_x = f32::NEG_INFINITY;
    fx.shadow_offset_y = f32::NAN;
    fx.shadow_opacity = f32::NAN;
    fx.glow_blur = -10.0;
    fx.glow_spread = f32::NAN;
    fx.glow_offset_x = f32::INFINITY;
    fx.glow_offset_y = f32::NEG_INFINITY;
    fx.glow_opacity = 3.0;
    let _sanitized = fx.apply_to(el().size(200.0, 120.0));
}

fn assert_bar_flags(effects: &SurfaceEffects, enabled: bool) {
    assert_eq!(effects.bar_glow, enabled);
    assert_eq!(effects.bar_shadow, enabled);
}

fn assert_border_flags(effects: &SurfaceEffects, enabled: bool) {
    assert_eq!(effects.panel_border, enabled);
    assert_eq!(effects.bar_border, enabled);
}

fn assert_disabled_effects(disabled: &SurfaceEffects) {
    for (enabled, blur, expected) in [
        (disabled.glow_on, disabled.glow_blur, 18.0),
        (disabled.shadow_on, disabled.shadow_blur, 20.0),
    ] {
        assert!(!enabled);
        assert_eq!(blur, expected);
    }
}

#[test]
fn surface_effects_from_tokens_honors_explicit_toggle_and_border_flags() {
    let accent = Color::WHITE;

    // Default derived behavior (`None`) preserves dark glow and disables light glow.
    let mut tokens = SurfaceEffectsTokens::dark_default();
    let derived_dark = SurfaceEffects::from_tokens(&tokens, accent, false);
    assert!(derived_dark.glow_on);
    assert!(derived_dark.shadow_on);
    assert_bar_flags(&derived_dark, false);
    assert_border_flags(&derived_dark, true);

    let derived_light = SurfaceEffects::from_tokens(&tokens, accent, true);
    assert!(!derived_light.glow_on);
    assert!(derived_light.shadow_on);

    // Explicit `glow_enabled: Some(false)` disables glow without erasing `glow_blur`.
    tokens.glow_enabled = Some(false);
    tokens.shadow_enabled = Some(false);
    let disabled = SurfaceEffects::from_tokens(&tokens, accent, false);
    assert_disabled_effects(&disabled);

    // Explicit `glow_enabled: Some(true)` enables glow even on light themes, and bar/border
    // flags propagate cleanly.
    tokens.glow_enabled = Some(true);
    tokens.shadow_enabled = Some(true);
    tokens.bar_glow = true;
    tokens.bar_shadow = true;
    tokens.panel_border = false;
    tokens.bar_border = false;
    let explicit_light = SurfaceEffects::from_tokens(&tokens, accent, true);
    assert!(explicit_light.glow_on);
    assert!(explicit_light.shadow_on);
    assert_bar_flags(&explicit_light, true);
    assert_border_flags(&explicit_light, false);
    let bar_fx = explicit_light.for_bar();
    assert!(bar_fx.glow_on);
    assert!(bar_fx.shadow_on);
}

#[test]
fn kylver_look_with_scrollbar_hover_width_sanitizes_and_clamps() {
    let base = KylverLook::default();
    assert_eq!(base.scrollbar_hover_width, Some(8.0));

    for (width, expected) in [
        (Some(12.0), Some(12.0)),
        (Some(2.0), Some(6.0)),
        (Some(40.0), Some(24.0)),
        (None, None),
    ] {
        assert_eq!(
            base.clone()
                .with_scrollbar_hover_width(width)
                .scrollbar_hover_width,
            expected
        );
    }
    for invalid in [0.0, -4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            base.clone()
                .with_scrollbar_hover_width(Some(invalid))
                .scrollbar_hover_width,
            None,
            "invalid width {invalid} must normalize to None"
        );
    }
}

fn assert_opaque_panel(disabled: &KylverLook) {
    assert!((disabled.transparency.overlay_opacity - 1.0).abs() < 1e-6);
    // Even though `surface.overlay` carries alpha < 1.0, disabled transparency forces 1.0.
    assert!((disabled.transparency.panel_fill(disabled.bg_overlay).a - 1.0).abs() < 1e-6);
}

#[test]
fn transparency_honors_disabled_and_low_medium_high_opacity_without_high_floors() {
    // 1. Disabled transparency produces fully opaque panel fills and zero blur.
    let mut disabled_tokens = SemanticTokens::dark_default();
    disabled_tokens.transparency.surface_opacity = 1.0;
    disabled_tokens.transparency.raised_opacity = 1.0;
    disabled_tokens.transparency.frosted_glass = false;
    disabled_tokens.transparency.backdrop_blur = 24.0;
    let disabled = KylverLook::from_tokens(&disabled_tokens);
    assert!(!disabled.transparency.enabled);
    assert!(!disabled.transparency.frosted_glass);
    assert_eq!(disabled.transparency.backdrop_blur, 0.0);
    assert_opaque_panel(&disabled);

    // 2. Low, medium, and high opacities propagate faithfully with frosted blur on AND off.
    for frosted in [false, true] {
        for level in [0.20_f32, 0.55_f32, 0.90_f32] {
            let mut tokens = SemanticTokens::dark_default();
            tokens.transparency.surface_opacity = level;
            tokens.transparency.raised_opacity = 0.96;
            tokens.transparency.frosted_glass = frosted;
            tokens.transparency.backdrop_blur = 18.0;

            let look = KylverLook::from_tokens(&tokens);
            assert!(look.transparency.enabled);
            assert_eq!(look.transparency.frosted_glass, frosted);
            assert!(
                (look.transparency.overlay_opacity - level).abs() < 1e-4,
                "frosted={frosted} level={level}: expected overlay_opacity={level}, got {}",
                look.transparency.overlay_opacity
            );
            let expected_blur = if frosted { 18.0 } else { 0.0 };
            assert!((look.transparency.backdrop_blur - expected_blur).abs() < 1e-4);

            let expected_panel_a = look.bg_overlay.a * level;
            assert!(
                (look.transparency.panel_fill(look.bg_overlay).a - expected_panel_a).abs() < 1e-4
            );
            assert!(
                (look.fill.tile.a - (0.72 * level)).abs() < 1e-4,
                "tile fill alpha must track overlay_opacity"
            );
        }
    }

    // 3. Lowering raised_opacity alone also lowers overlay_opacity cleanly.
    let mut raised_only = SemanticTokens::dark_default();
    raised_only.transparency.surface_opacity = 0.95;
    raised_only.transparency.raised_opacity = 0.35;
    raised_only.transparency.frosted_glass = false;
    let raised_look = KylverLook::from_tokens(&raised_only);
    assert!((raised_look.transparency.overlay_opacity - 0.35).abs() < 1e-4);
}

fn glow_chrome() -> ShellDecorationChrome {
    ShellDecorationChrome {
        pack_id: "window_styles".to_owned(),
        corner_radius: Some(10.0),
        border: Some(ShellBorderSpec {
            widths: [2.5; 4],
            paint: ShellBorderPaint::Gradient {
                top: Color::WHITE,
                bottom: Color::BLACK,
            },
            dash: None,
        }),
        shadows: vec![ShellShadowSpec {
            x: 0.0,
            y: 10.0,
            blur: 24.0,
            spread: 0.0,
            color: Color::BLACK.alpha(0.45),
            inset: false,
        }],
        glows: vec![
            ShellShadowSpec {
                x: 0.0,
                y: 0.0,
                blur: 24.0,
                spread: 2.0,
                color: Color::WHITE.alpha(0.34),
                inset: false,
            },
            ShellShadowSpec {
                x: 0.0,
                y: 0.0,
                blur: 6.0,
                spread: 0.0,
                color: Color::WHITE.alpha(0.20),
                inset: true,
            },
        ],
        reduced_motion: false,
    }
}

fn assert_bar_effects(look: &KylverLook, docked: bool, floating: bool) {
    assert_eq!(look.active_bar_decoration_effects(false).is_some(), docked);
    assert_eq!(look.active_bar_decoration_effects(true).is_some(), floating);
}

fn assert_bar_borders(look: &KylverLook, floating: bool) {
    assert!(look.active_bar_decoration_border(false).is_none());
    assert_eq!(look.active_bar_decoration_border(true).is_some(), floating);
}

fn assert_bar_bleed(look: &KylverLook, docked: f32, floating: f32) {
    assert_eq!(look.bar_shadow_bleed_px(false, false), docked);
    assert_eq!(look.bar_shadow_bleed_px(true, false), floating);
}

#[test]
fn shell_decoration_chrome_gating_separates_docked_bar_floating_bar_and_panels() {
    let chrome = glow_chrome();
    assert_eq!(chrome.max_bleed_px(), 46.0);
    assert!(chrome.has_visible_effects());

    // Default flags (both false): neither panels nor bars inherit decoration chrome.
    let base_tokens = SemanticTokens::dark_default();
    let look_off = KylverLook::from_tokens(&base_tokens).with_decoration(Some(chrome.clone()));
    assert!(look_off.active_panel_decoration().is_none());
    assert_bar_effects(&look_off, false, false);
    assert_bar_borders(&look_off, false);
    assert_bar_bleed(&look_off, 0.0, 0.0);

    // #63 only (`bar_decoration_effects = true`): docked & floating bars get shadow/glow bleed,
    // neither gets 4-sided window borders, panels stay on default styling.
    let mut bar_only_tokens = SemanticTokens::dark_default();
    bar_only_tokens.effects.bar_decoration_effects = true;
    let look_bar = KylverLook::from_tokens(&bar_only_tokens).with_decoration(Some(chrome.clone()));
    assert!(look_bar.active_panel_decoration().is_none());
    assert_bar_effects(&look_bar, true, true);
    assert_bar_borders(&look_bar, false);
    assert_bar_bleed(&look_bar, 46.0, 46.0);
    // Transparent bar suppresses bleed even when bar_decoration_effects is true.
    assert_eq!(look_bar.bar_shadow_bleed_px(false, true), 0.0);
    assert_eq!(look_bar.bar_shadow_bleed_px(true, true), 0.0);

    // #92 only (`shell_inherit_decorations = true`): panels & floating bar inherit full
    // borders + effects, while docked bar gets NEITHER 4-sided borders NOR decoration bleed.
    let mut shell_only_tokens = SemanticTokens::dark_default();
    shell_only_tokens.effects.shell_inherit_decorations = true;
    let look_shell =
        KylverLook::from_tokens(&shell_only_tokens).with_decoration(Some(chrome.clone()));
    assert!(look_shell.active_panel_decoration().is_some());
    assert_bar_effects(&look_shell, false, true);
    assert_bar_borders(&look_shell, true);
    assert_bar_bleed(&look_shell, 0.0, 46.0);
    assert_eq!(look_shell.bar_shadow_bleed_px(true, true), 0.0);
    assert_eq!(look_shell.panel_corner_radius(12.0), 10.0);
    assert_eq!(look_shell.panel_corner_radius(0.0), 0.0);

    // Both enabled: docked bar gets shadow/glow bleed (#63) without 4-sided borders, floating
    // bar gets full borders + effects (#92).
    let mut both_tokens = SemanticTokens::dark_default();
    both_tokens.effects.bar_decoration_effects = true;
    both_tokens.effects.shell_inherit_decorations = true;
    let look_both = KylverLook::from_tokens(&both_tokens).with_decoration(Some(chrome));
    assert!(look_both.active_panel_decoration().is_some());
    for floating in [false, true] {
        assert!(look_both.active_bar_decoration_effects(floating).is_some());
        assert_eq!(
            look_both.active_bar_decoration_border(floating).is_some(),
            floating
        );
    }
    assert_bar_bleed(&look_both, 46.0, 46.0);
}
