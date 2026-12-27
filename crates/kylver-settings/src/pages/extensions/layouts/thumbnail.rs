// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::{Color, El, col, el, row};

use crate::controls::{card_surface, composite_srgb_over, linear_contrast_ratio, mix_srgb};

const THUMB_WIDTH: f32 = 72.0;
const THUMB_HEIGHT: f32 = 44.0;
const THUMB_GAP: f32 = 3.0;
const MIN_DISABLED_PRIMARY_BORDER_CONTRAST: f32 = 3.0;
const MIN_DISABLED_SECONDARY_BORDER_CONTRAST: f32 = 2.6;

#[derive(Clone, Copy)]
enum PaneState {
    Enabled,
    Disabled,
}

#[derive(Clone, Copy)]
enum PaneRole {
    Primary,
    Secondary,
}

#[derive(Clone, Copy)]
struct ContrastGoal {
    surface: Color,
    min_ratio: f32,
}

pub(super) fn layout_thumbnail(look: &KylverLook, id: &str, enabled: bool) -> El {
    let state = if enabled {
        PaneState::Enabled
    } else {
        PaneState::Disabled
    };
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let panes = match slug {
        "master" => thumb_master(look, state),
        "dwindle" => thumb_dwindle(look, state),
        "scroll" => thumb_scroll(look, state),
        "floating" => thumb_floating(look, state),
        _ => thumb_generic(look, state),
    };
    el().size(THUMB_WIDTH, THUMB_HEIGHT)
        .child(panes)
        .a11y_hidden()
}

fn pane_colors(look: &KylverLook, state: PaneState, role: PaneRole) -> (Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    if matches!(state, PaneState::Enabled) {
        return match role {
            PaneRole::Primary => (kit.alpha(c.bg_accent, 0.22), kit.alpha(c.bg_accent, 0.78)),
            PaneRole::Secondary => (kit.alpha(c.bg_accent, 0.08), kit.alpha(c.bg_accent, 0.52)),
        };
    }
    let (fill_alpha, border_alpha, min_ratio) = match role {
        PaneRole::Primary => (0.14, 0.85, MIN_DISABLED_PRIMARY_BORDER_CONTRAST),
        PaneRole::Secondary => (0.06, 0.68, MIN_DISABLED_SECONDARY_BORDER_CONTRAST),
    };
    let fill = kit.alpha(c.text_muted, fill_alpha);
    let base_bg = look.transparency.opaque(c.bg_base);
    let surface = composite_srgb_over(card_surface(look), base_bg);
    let goal = ContrastGoal { surface, min_ratio };
    let border = ensure_border_contrast(kit.alpha(c.text_muted, border_alpha), c.text_base, goal);
    (fill, border)
}

fn blend_to_contrast(start: Color, toward: Color, goal: ContrastGoal) -> Option<Color> {
    (1..=20)
        .map(|step| mix_srgb(start, toward, (step as f32) * 0.05))
        .find(|&candidate| linear_contrast_ratio(candidate, goal.surface) >= goal.min_ratio)
}

fn ensure_border_contrast(preferred: Color, text_base: Color, goal: ContrastGoal) -> Color {
    let initial = composite_srgb_over(preferred, goal.surface);
    if linear_contrast_ratio(initial, goal.surface) >= goal.min_ratio {
        return preferred;
    }
    if let Some(color) = blend_to_contrast(initial, text_base, goal) {
        return color;
    }
    let fallback = if linear_contrast_ratio(Color::WHITE, goal.surface)
        >= linear_contrast_ratio(Color::BLACK, goal.surface)
    {
        Color::WHITE
    } else {
        Color::BLACK
    };
    blend_to_contrast(text_base, fallback, goal).unwrap_or(fallback)
}

fn thumb_pane(look: &KylverLook, state: PaneState, role: PaneRole) -> El {
    let (fill, border) = pane_colors(look, state, role);
    el().radius(look.round(2.0)).fill(fill).border(1.5, border)
}

fn thumb_master(look: &KylverLook, state: PaneState) -> El {
    let stack = col()
        .grow(1.0)
        .h_full()
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .w_full()
                .grow(1.0),
        )
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .w_full()
                .grow(1.0),
        );
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Primary)
                .h_full()
                .grow(1.4),
        )
        .child(stack)
}

fn thumb_dwindle(look: &KylverLook, state: PaneState) -> El {
    let bottom = row()
        .w_full()
        .grow(1.0)
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .h_full()
                .grow(1.0),
        )
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .h_full()
                .grow(1.0),
        );
    let right = col()
        .grow(1.0)
        .h_full()
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .w_full()
                .grow(1.0),
        )
        .child(bottom);
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Primary)
                .h_full()
                .grow(1.0),
        )
        .child(right)
}

fn thumb_scroll(look: &KylverLook, state: PaneState) -> El {
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .w(10.0)
                .h_full(),
        )
        .child(
            thumb_pane(look, state, PaneRole::Primary)
                .h_full()
                .grow(1.0),
        )
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .w(10.0)
                .h_full(),
        )
}

fn thumb_floating(look: &KylverLook, state: PaneState) -> El {
    el().w_full()
        .h_full()
        .child(thumb_pane(look, state, PaneRole::Secondary).pin(
            Some(4.0),
            Some(2.0),
            Some(24.0),
            Some(14.0),
        ))
        .child(thumb_pane(look, state, PaneRole::Primary).pin(
            Some(22.0),
            Some(14.0),
            Some(4.0),
            Some(2.0),
        ))
}

fn thumb_generic(look: &KylverLook, state: PaneState) -> El {
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(
            thumb_pane(look, state, PaneRole::Primary)
                .h_full()
                .grow(1.0),
        )
        .child(
            thumb_pane(look, state, PaneRole::Secondary)
                .h_full()
                .grow(1.0),
        )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::bundled_presets;

    use super::*;

    #[test]
    fn disabled_thumbnail_primary_border_meets_wcag_ui_contrast_across_themes() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens(&tokens);
            let base_bg = look.transparency.opaque(look.kit.c.bg_base);
            let surface = composite_srgb_over(card_surface(&look), base_bg);
            let (_, primary_border) = pane_colors(&look, PaneState::Disabled, PaneRole::Primary);
            let (_, secondary_border) =
                pane_colors(&look, PaneState::Disabled, PaneRole::Secondary);
            let primary_ratio =
                linear_contrast_ratio(composite_srgb_over(primary_border, surface), surface);
            let secondary_ratio =
                linear_contrast_ratio(composite_srgb_over(secondary_border, surface), surface);
            assert!(
                primary_ratio >= MIN_DISABLED_PRIMARY_BORDER_CONTRAST,
                "theme `{}`: disabled primary border contrast {primary_ratio:.2} < {MIN_DISABLED_PRIMARY_BORDER_CONTRAST}",
                tokens.name
            );
            assert!(
                secondary_ratio >= MIN_DISABLED_SECONDARY_BORDER_CONTRAST,
                "theme `{}`: disabled secondary border contrast {secondary_ratio:.2} < {MIN_DISABLED_SECONDARY_BORDER_CONTRAST}",
                tokens.name
            );
            assert!(
                primary_ratio >= secondary_ratio,
                "theme `{}`: primary ({primary_ratio:.2}) should be at least as strong as secondary ({secondary_ratio:.2})",
                tokens.name
            );
        }
    }
}
