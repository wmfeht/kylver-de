// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_panel_radius, resolve_pill_radius};
use rune::Color;

use crate::{composite_srgb_over, linear_contrast_ratio, readable_ink_for_preferred};

pub(super) const SWITCH_TRACK_W: f32 = 44.0;
pub(super) const SWITCH_TRACK_H: f32 = 24.0;
pub(super) const SWITCH_KNOB_D: f32 = 18.0;

const MIN_TEXT_CONTRAST: f32 = 4.5;
const MIN_UI_CONTRAST: f32 = 3.0;
const MIN_DISABLED_TEXT_CONTRAST: f32 = 3.5;

#[derive(Clone, Copy, Debug)]
pub(super) struct OverlayPalette {
    pub panel_bg: Color,
    pub panel_border: Color,
    pub well_bg: Color,
    pub footer_bg: Color,
    pub divider: Color,
    pub accent_fill: Color,
    pub accent_ink: Color,
    pub active_tab_bg: Color,
    pub active_tab_ink: Color,
    pub active_tab_border: Color,
    pub inactive_tab_ink: Color,
    pub keycap_bg: Color,
    pub keycap_border: Color,
    pub keycap_ink: Color,
    pub heading: Color,
    pub body: Color,
    pub cancel_bg: Color,
    pub cancel_border: Color,
    pub cancel_ink: Color,
    pub cta_bg: Color,
    pub cta_ink: Color,
    pub cta_disabled_bg: Color,
    pub cta_disabled_border: Color,
    pub cta_disabled_ink: Color,
    pub dropdown_bg: Color,
    pub dropdown_border: Color,
    pub dropdown_ink: Color,
    pub switch_on_track: Color,
    pub switch_on_knob: Color,
    pub switch_off_track: Color,
    pub switch_off_knob: Color,
    pub switch_off_border: Color,
    pub focus_ring: Color,
    pub hover_fill: Color,
    pub press_fill: Color,
    pub panel_r: f32,
    pub well_r: f32,
    pub btn_r: f32,
    pub keycap_r: f32,
    pub switch_track_r: f32,
    pub switch_knob_r: f32,
}

struct Surfaces {
    panel_bg: Color,
    panel_border: Color,
    well_bg: Color,
    footer_bg: Color,
    divider: Color,
}

struct Radii {
    panel_r: f32,
    well_r: f32,
    btn_r: f32,
    keycap_r: f32,
    switch_track_r: f32,
    switch_knob_r: f32,
}

struct TabAndKeycapColors {
    active_tab_bg: Color,
    active_tab_ink: Color,
    active_tab_border: Color,
    inactive_tab_ink: Color,
    keycap_bg: Color,
    keycap_border: Color,
    keycap_ink: Color,
}

struct ActionColors {
    cancel_bg: Color,
    cancel_border: Color,
    cancel_ink: Color,
    cta_bg: Color,
    cta_ink: Color,
    cta_disabled_bg: Color,
    cta_disabled_border: Color,
    cta_disabled_ink: Color,
}

struct ControlColors {
    dropdown_bg: Color,
    dropdown_border: Color,
    dropdown_ink: Color,
    switch_on_track: Color,
    switch_on_knob: Color,
    switch_off_track: Color,
    switch_off_knob: Color,
    switch_off_border: Color,
}

impl OverlayPalette {
    pub(super) fn from_look(look: &KylverLook, scale: f32) -> Self {
        let s = build_surfaces(look);
        let t = build_tabs_and_keycaps(look, s.well_bg);
        let a = build_actions(look, s.panel_bg, s.footer_bg);
        let c = build_controls(look, s.panel_bg);
        let r = build_radii(look, scale);

        Self {
            panel_bg: s.panel_bg,
            panel_border: s.panel_border,
            well_bg: s.well_bg,
            footer_bg: s.footer_bg,
            divider: s.divider,
            accent_fill: look.accent,
            accent_ink: ensure_contrast(look.text_accent, s.well_bg, MIN_UI_CONTRAST, look),
            active_tab_bg: t.active_tab_bg,
            active_tab_ink: t.active_tab_ink,
            active_tab_border: t.active_tab_border,
            inactive_tab_ink: t.inactive_tab_ink,
            keycap_bg: t.keycap_bg,
            keycap_border: t.keycap_border,
            keycap_ink: t.keycap_ink,
            heading: ensure_contrast(look.text_strong, s.well_bg, MIN_TEXT_CONTRAST, look),
            body: ensure_contrast(look.text_base, s.well_bg, MIN_TEXT_CONTRAST, look),
            cancel_bg: a.cancel_bg,
            cancel_border: a.cancel_border,
            cancel_ink: a.cancel_ink,
            cta_bg: a.cta_bg,
            cta_ink: a.cta_ink,
            cta_disabled_bg: a.cta_disabled_bg,
            cta_disabled_border: a.cta_disabled_border,
            cta_disabled_ink: a.cta_disabled_ink,
            dropdown_bg: c.dropdown_bg,
            dropdown_border: c.dropdown_border,
            dropdown_ink: c.dropdown_ink,
            switch_on_track: c.switch_on_track,
            switch_on_knob: c.switch_on_knob,
            switch_off_track: c.switch_off_track,
            switch_off_knob: c.switch_off_knob,
            switch_off_border: c.switch_off_border,
            focus_ring: ensure_contrast(look.kit.c.border_focus, s.panel_bg, MIN_UI_CONTRAST, look),
            hover_fill: look.kit.c.hover,
            press_fill: look.kit.c.pressed,
            panel_r: r.panel_r,
            well_r: r.well_r,
            btn_r: r.btn_r,
            keycap_r: r.keycap_r,
            switch_track_r: r.switch_track_r,
            switch_knob_r: r.switch_knob_r,
        }
    }

    pub(super) fn tab_colors(&self, active: bool) -> (Color, Color, f32, Color) {
        if !active {
            return (
                self.inactive_tab_ink,
                Color::TRANSPARENT,
                0.0,
                Color::TRANSPARENT,
            );
        }
        (
            self.active_tab_ink,
            self.active_tab_bg,
            2.0,
            self.active_tab_border,
        )
    }

    pub(super) fn switch_colors(&self, checked: bool) -> (Color, Color, Color) {
        if checked {
            (
                self.switch_on_track,
                self.switch_on_track,
                self.switch_on_knob,
            )
        } else {
            (
                self.switch_off_track,
                self.switch_off_border,
                self.switch_off_knob,
            )
        }
    }
}

fn build_surfaces(look: &KylverLook) -> Surfaces {
    let base = look.transparency.opaque(look.bg_base);
    let panel_bg = composite_srgb_over(look.transparency.opaque(look.bg_overlay), base);
    let (well_alpha, footer_alpha) = if look.is_light {
        (0.08, 0.04)
    } else {
        (0.42, 0.16)
    };
    Surfaces {
        panel_bg,
        panel_border: ensure_contrast(look.border_base, panel_bg, MIN_UI_CONTRAST, look),
        well_bg: recessed_surface(look, panel_bg, well_alpha),
        footer_bg: recessed_surface(look, panel_bg, footer_alpha),
        divider: composite_srgb_over(look.kit.alpha(look.border_base, 0.72), panel_bg),
    }
}

fn build_tabs_and_keycaps(look: &KylverLook, well_bg: Color) -> TabAndKeycapColors {
    let kit = &look.kit;
    let active_tab_bg = composite_srgb_over(kit.alpha(look.accent, 0.22), well_bg);
    let keycap_alpha = if look.is_light { 0.92 } else { 0.42 };
    let keycap_bg = composite_srgb_over(kit.alpha(look.bg_elevated, keycap_alpha), well_bg);

    TabAndKeycapColors {
        active_tab_bg,
        active_tab_ink: ensure_contrast(look.text_accent, active_tab_bg, MIN_TEXT_CONTRAST, look),
        active_tab_border: ensure_contrast(look.accent, active_tab_bg, MIN_UI_CONTRAST, look),
        inactive_tab_ink: ensure_contrast(look.text_base, well_bg, MIN_TEXT_CONTRAST, look),
        keycap_bg,
        keycap_border: ensure_contrast(look.border_base, well_bg, MIN_UI_CONTRAST, look),
        keycap_ink: ensure_contrast(look.text_strong, keycap_bg, MIN_TEXT_CONTRAST, look),
    }
}

fn build_actions(look: &KylverLook, panel_bg: Color, footer_bg: Color) -> ActionColors {
    let kit = &look.kit;
    let (dis_bg_a, dis_border_a) = if look.is_light {
        (0.14, 0.85)
    } else {
        (0.18, 0.72)
    };
    let cancel_bg = surface_or_tint(look, panel_bg, footer_bg, 0.24);
    let cta_bg = kit.c.bg_accent;
    let cta_disabled_bg = composite_srgb_over(kit.alpha(look.text_muted, dis_bg_a), footer_bg);

    ActionColors {
        cancel_bg,
        cancel_border: ensure_contrast(look.border_base, footer_bg, MIN_UI_CONTRAST, look),
        cancel_ink: ensure_contrast(look.text_strong, cancel_bg, MIN_TEXT_CONTRAST, look),
        cta_bg,
        cta_ink: readable_ink_for_preferred(
            look,
            kit.c.text_inverse,
            cta_bg,
            cta_bg,
            cta_bg,
            cta_bg,
        ),
        cta_disabled_bg,
        cta_disabled_border: composite_srgb_over(
            kit.alpha(look.border_base, dis_border_a),
            footer_bg,
        ),
        cta_disabled_ink: ensure_contrast(
            look.text_muted,
            cta_disabled_bg,
            MIN_DISABLED_TEXT_CONTRAST,
            look,
        ),
    }
}

fn build_controls(look: &KylverLook, panel_bg: Color) -> ControlColors {
    let kit = &look.kit;
    let off_alpha = if look.is_light { 0.68 } else { 0.64 };
    let dropdown_bg = surface_or_tint(look, panel_bg, panel_bg, 0.34);
    let switch_on_track = look.accent;
    let switch_on_knob = pick_contrasting_knob(switch_on_track, look);
    let base_off_track = composite_srgb_over(kit.alpha(look.text_muted, off_alpha), panel_bg);
    let switch_off_track = ensure_contrast_against(base_off_track, switch_on_knob, look);
    let switch_off_knob =
        if linear_contrast_ratio(switch_on_knob, switch_off_track) >= MIN_UI_CONTRAST {
            switch_on_knob
        } else {
            pick_contrasting_knob(switch_off_track, look)
        };
    let switch_off_border = if linear_contrast_ratio(switch_off_track, panel_bg) >= MIN_UI_CONTRAST
    {
        switch_off_track
    } else {
        ensure_contrast(look.border_base, panel_bg, MIN_UI_CONTRAST, look)
    };

    ControlColors {
        dropdown_bg,
        dropdown_border: ensure_contrast(look.border_base, panel_bg, MIN_UI_CONTRAST, look),
        dropdown_ink: ensure_contrast(look.text_strong, dropdown_bg, MIN_TEXT_CONTRAST, look),
        switch_on_track,
        switch_on_knob,
        switch_off_track,
        switch_off_knob,
        switch_off_border,
    }
}

fn build_radii(look: &KylverLook, scale: f32) -> Radii {
    let cr = PanelStyle::from_look(look).corner_radius;
    let track_h = (SWITCH_TRACK_H * scale).round();
    let knob_d = (SWITCH_KNOB_D * scale).round();
    Radii {
        panel_r: resolve_panel_radius(look.round(12.0), cr),
        well_r: resolve_panel_radius(look.round(8.0), cr),
        btn_r: resolve_panel_radius(look.round(6.0), cr),
        keycap_r: resolve_panel_radius(look.round(3.5), cr),
        switch_track_r: resolve_pill_radius(track_h * 0.5, cr),
        switch_knob_r: resolve_pill_radius(knob_d * 0.5, cr),
    }
}

fn surface_or_tint(look: &KylverLook, light_bg: Color, dark_base: Color, alpha: f32) -> Color {
    if look.is_light {
        light_bg
    } else {
        composite_srgb_over(look.kit.alpha(look.bg_scrim, alpha), dark_base)
    }
}

fn recessed_surface(look: &KylverLook, panel_bg: Color, dark_alpha: f32) -> Color {
    if look.is_light {
        look.transparency.opaque(look.bg_elevated)
    } else {
        composite_srgb_over(look.kit.alpha(look.bg_scrim, dark_alpha), panel_bg)
    }
}

fn pick_contrasting_knob(track: Color, look: &KylverLook) -> Color {
    let dark = look.transparency.opaque(look.bg_scrim);
    let light = look.transparency.opaque(look.bg_overlay);
    let preferred = if look.is_light { light } else { dark };
    if linear_contrast_ratio(preferred, track) >= MIN_UI_CONTRAST {
        return preferred;
    }
    if linear_contrast_ratio(look.text_strong, track) >= MIN_UI_CONTRAST {
        return look.text_strong;
    }
    highest_contrast(preferred, look.text_strong, track)
}

fn ensure_contrast_against(track: Color, knob: Color, look: &KylverLook) -> Color {
    if linear_contrast_ratio(knob, track) >= MIN_UI_CONTRAST {
        return track;
    }
    let anchor = if look.is_light {
        look.text_muted
    } else {
        look.text_strong
    };
    let opaque_anchor = Color { a: 1.0, ..anchor };
    for step in 1..=16 {
        let alpha = step as f32 / 16.0;
        let candidate = composite_srgb_over(
            Color {
                a: alpha,
                ..opaque_anchor
            },
            track,
        );
        if linear_contrast_ratio(knob, candidate) >= MIN_UI_CONTRAST {
            return candidate;
        }
    }
    track
}

fn highest_contrast(preferred: Color, alt: Color, bg: Color) -> Color {
    [preferred, alt, Color::BLACK, Color::WHITE]
        .into_iter()
        .max_by(|&a, &b| linear_contrast_ratio(a, bg).total_cmp(&linear_contrast_ratio(b, bg)))
        .unwrap_or(Color::WHITE)
}

fn ensure_contrast(preferred: Color, bg: Color, target: f32, look: &KylverLook) -> Color {
    let opaque_pref = Color {
        a: 1.0,
        ..preferred
    };
    if linear_contrast_ratio(opaque_pref, bg) >= target {
        return opaque_pref;
    }
    let target_end = if look.is_light {
        Color::BLACK
    } else {
        Color::WHITE
    };
    let anchor = if linear_contrast_ratio(look.text_strong, bg) >= target {
        look.text_strong
    } else {
        target_end
    };
    for step in 1..=16 {
        let alpha = step as f32 / 16.0;
        let candidate = composite_srgb_over(Color { a: alpha, ..anchor }, opaque_pref);
        if linear_contrast_ratio(candidate, bg) >= target {
            return candidate;
        }
    }
    highest_contrast(anchor, opaque_pref, bg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_roundness_resolves_zero_radii_and_rounded_is_positive() {
        let mut square_tokens = kylver_tokens::SemanticTokens::dark_default();
        square_tokens.roundness = 0.0;
        let square_look = KylverLook::from_tokens(&square_tokens);
        let sq = OverlayPalette::from_look(&square_look, 1.0);
        assert_eq!(
            [
                sq.panel_r,
                sq.well_r,
                sq.btn_r,
                sq.keycap_r,
                sq.switch_track_r,
                sq.switch_knob_r,
            ],
            [0.0; 6]
        );

        let mut rounded_tokens = kylver_tokens::SemanticTokens::dark_default();
        rounded_tokens.roundness = 1.0;
        let rounded_look = KylverLook::from_tokens(&rounded_tokens);
        let rd = OverlayPalette::from_look(&rounded_look, 1.0);
        assert!(rd.panel_r > 0.0 && rd.well_r > 0.0 && rd.btn_r > 0.0 && rd.keycap_r > 0.0);
        assert!(rd.switch_track_r > 0.0 && rd.switch_knob_r > 0.0);
    }

    #[test]
    fn overlay_palette_meets_contrast_in_dark_and_light_themes() {
        for preset in ["kylver", "kylver-light"] {
            let tokens = kylver_tokens::preset_by_name(preset).expect("preset");
            let look = KylverLook::from_tokens(&tokens);
            let p = OverlayPalette::from_look(&look, 1.0);
            for (name, fg, bg, min) in [
                ("heading", p.heading, p.well_bg, 4.5),
                ("body", p.body, p.well_bg, 4.5),
                ("active_tab_ink", p.active_tab_ink, p.active_tab_bg, 4.5),
                ("inactive_tab_ink", p.inactive_tab_ink, p.well_bg, 4.5),
                ("keycap_ink", p.keycap_ink, p.keycap_bg, 4.5),
                ("keycap_border", p.keycap_border, p.well_bg, 3.0),
                ("cancel_ink", p.cancel_ink, p.cancel_bg, 4.5),
                ("cancel_border", p.cancel_border, p.footer_bg, 3.0),
                ("cta_ink", p.cta_ink, p.cta_bg, 4.5),
                ("dropdown_ink", p.dropdown_ink, p.dropdown_bg, 4.5),
                ("dropdown_border", p.dropdown_border, p.panel_bg, 3.0),
                ("accent_ink", p.accent_ink, p.well_bg, 3.0),
                ("focus_ring", p.focus_ring, p.panel_bg, 3.0),
                ("switch_on_knob", p.switch_on_knob, p.switch_on_track, 3.0),
                (
                    "switch_off_knob",
                    p.switch_off_knob,
                    p.switch_off_track,
                    3.0,
                ),
            ] {
                assert!(
                    linear_contrast_ratio(fg, bg) >= min,
                    "{preset} {name} below {min}:1"
                );
            }
            assert_eq!(
                p.switch_off_knob, p.switch_on_knob,
                "{preset} OFF switch knob polarity must match ON switch knob"
            );
        }
    }
}
