// SPDX-License-Identifier: MIT

use kylver_kit::{
    KylverLook, ShellBorderPaint, ShellBorderSpec, ShellDecorationChrome, ShellShadowSpec,
    to_rune_color,
};
use kylver_tokens::{
    BorderEffect, GlowPlacement, ResolvedWindowStyle, SemanticTokens, WindowStyleState,
    resolve_window_style,
};

#[must_use]
pub fn resolve_shell_decoration_chrome(
    tokens: &SemanticTokens,
    _look: &KylverLook,
) -> Option<ShellDecorationChrome> {
    let animations_enabled = tokens.motion.normalized().animations_enabled;
    let outer_base = if tokens.base_radius.is_finite() {
        tokens.base_radius.clamp(0.0, 32.0) * 2.0
    } else {
        8.0
    };
    let corner_radius = Some(tokens.scaled_radius(outer_base).max(0.0));
    let resolved = resolve_window_style(WindowStyleState::Focused, tokens);

    Some(ShellDecorationChrome {
        pack_id: "window_styles".to_owned(),
        corner_radius,
        border: build_shell_border(&resolved),
        shadows: build_shell_shadows(&resolved),
        glows: build_shell_glows(&resolved),
        reduced_motion: !animations_enabled,
    })
}

fn build_shell_border(resolved: &ResolvedWindowStyle) -> Option<ShellBorderSpec> {
    if !resolved.border.is_visible() {
        return None;
    }
    let rgba = resolved.border.effective_rgba();
    let widths = match resolved.border.effect {
        BorderEffect::Solid => resolved.border.edges.widths(resolved.border.thickness),
        BorderEffect::PlasmaLightning => [resolved.border.thickness.max(2.0); 4],
        BorderEffect::Fire => [resolved.border.thickness.max(2.0), 0.0, 0.0, 0.0],
        BorderEffect::LiquidMetal => [resolved.border.thickness.max(3.0); 4],
    };
    Some(ShellBorderSpec {
        widths,
        paint: ShellBorderPaint::Solid(to_rune_color(rgba)),
        dash: None,
    })
}

fn build_shell_glows(resolved: &ResolvedWindowStyle) -> Vec<ShellShadowSpec> {
    if !resolved.glow_enabled {
        return Vec::new();
    }
    resolved
        .glows
        .iter()
        .filter(|g| g.opacity > 1e-4)
        .map(|g| ShellShadowSpec {
            x: 0.0,
            y: 0.0,
            blur: g.blur.max(0.0),
            spread: g.spread,
            color: to_rune_color(g.effective_rgba()),
            inset: g.placement == GlowPlacement::Inner,
        })
        .collect()
}

fn build_shell_shadows(resolved: &ResolvedWindowStyle) -> Vec<ShellShadowSpec> {
    if !resolved.shadow_enabled {
        return Vec::new();
    }
    resolved
        .shadows
        .iter()
        .filter(|s| s.opacity > 1e-4)
        .map(|s| ShellShadowSpec {
            x: s.offset_x,
            y: s.offset_y,
            blur: s.blur.max(0.0),
            spread: s.spread,
            color: to_rune_color(s.effective_rgba()),
            inset: false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{BorderEdges, BorderEffect, BorderStyleOverride, StyleColorRef};

    use super::*;

    #[test]
    fn shell_chrome_resolves_directly_from_window_styles_and_use_at_rest() {
        let mut tokens = SemanticTokens::dark_default();
        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Focused)
            .border = Some(BorderStyleOverride {
            color: Some(StyleColorRef::hex_rgb(0xc5, 0xa3, 0xff)),
            thickness: Some(4.0),
            ..BorderStyleOverride::default()
        });
        let look = KylverLook::from_tokens(&tokens);
        let chrome = resolve_shell_decoration_chrome(&tokens, &look).expect("chrome resolves");
        assert_eq!(chrome.pack_id, "window_styles");
        let border = chrome.border.expect("border present");
        assert_eq!(border.max_width(), 4.0);
        assert_eq!(
            border.paint,
            ShellBorderPaint::Solid(to_rune_color(kylver_tokens::Rgba::from_rgb8(
                0xc5, 0xa3, 0xff
            )))
        );

        tokens
            .window_styles
            .overrides
            .for_state_mut(WindowStyleState::Focused)
            .use_at_rest = Some(true);
        let linked = resolve_shell_decoration_chrome(&tokens, &look).expect("linked resolves");
        assert_eq!(linked.border.expect("at-rest border").max_width(), 2.0);
        assert!(linked.glows.is_empty());
    }

    #[test]
    fn reduced_motion_and_animated_border_minimum_widths_propagate() {
        let cases = [
            (BorderEffect::PlasmaLightning, [2.0; 4]),
            (BorderEffect::Fire, [2.0, 0.0, 0.0, 0.0]),
            (BorderEffect::LiquidMetal, [3.0; 4]),
        ];
        for (effect, expected_widths) in cases {
            let mut tokens = SemanticTokens::dark_default();
            tokens.motion.animations_enabled = false;
            tokens
                .window_styles
                .overrides
                .for_state_mut(WindowStyleState::Focused)
                .border = Some(BorderStyleOverride {
                enabled: Some(true),
                thickness: Some(0.0),
                edges: Some(BorderEdges::Top),
                effect: Some(effect),
                ..BorderStyleOverride::default()
            });
            let look = KylverLook::from_tokens(&tokens);
            let chrome = resolve_shell_decoration_chrome(&tokens, &look).expect("chrome");
            assert!(chrome.reduced_motion);
            assert_eq!(chrome.border.expect("border").widths, expected_widths);
        }
    }
}
