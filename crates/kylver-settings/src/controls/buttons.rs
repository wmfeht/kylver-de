// SPDX-License-Identifier: MIT

use super::{
    card_surface, composite_srgb_over, control_border, control_border_on_surface, mono_font,
    panel_border, readable_body_ink, readable_body_ink_for_fills, readable_danger_ink_for_fills,
    small_medium_font,
};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, KeyEvent, TextBoxOver, TextBoxTrim, TextBoxUnder, Tx, row, text};

pub(super) enum ActionTone {
    Default,
    Accent,
    Danger,
}

pub(super) struct Action {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) a11y_label: Option<String>,
    pub(super) icon: Option<IconName>,
    pub(super) trailing_icon: Option<IconName>,
    pub(super) disabled: bool,
    pub(super) tone: ActionTone,
    pub(super) backdrop: Option<Color>,
}

pub struct ActionButton(Action);

impl ActionButton {
    #[must_use]
    pub fn new(key: String, label: impl Into<String>) -> Self {
        Self(Action {
            key,
            label: label.into(),
            a11y_label: None,
            icon: None,
            trailing_icon: None,
            disabled: false,
            tone: ActionTone::Default,
            backdrop: None,
        })
    }

    #[must_use]
    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.0.a11y_label = Some(label.into());
        self
    }

    #[must_use]
    pub const fn icon(mut self, icon: IconName) -> Self {
        self.0.icon = Some(icon);
        self
    }

    #[must_use]
    pub const fn trailing_icon(mut self, icon: IconName) -> Self {
        self.0.trailing_icon = Some(icon);
        self
    }

    #[must_use]
    pub const fn accent(mut self) -> Self {
        self.0.tone = ActionTone::Accent;
        self
    }

    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.0.disabled = disabled;
        self
    }

    #[must_use]
    pub const fn backdrop(mut self, backdrop: Color) -> Self {
        self.0.backdrop = Some(backdrop);
        self
    }

    #[must_use]
    pub fn build(
        self,
        look: &KylverLook,
        on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
    ) -> El {
        self.0.button(look, on_press)
    }
}

impl Action {
    fn effective_surface(&self, look: &KylverLook) -> Color {
        let base_bg = look.transparency.opaque(look.kit.c.bg_base);
        let card = composite_srgb_over(card_surface(look), base_bg);
        self.backdrop
            .map_or(card, |tint| composite_srgb_over(tint, card))
    }

    fn colors(&self, look: &KylverLook) -> (Color, Color, Color, Color) {
        let kit = &look.kit;
        let c = &kit.c;
        if self.disabled {
            return (
                c.surface_disabled,
                kit.alpha(c.text_muted, 0.35),
                c.text_muted,
                c.surface_disabled,
            );
        }
        match self.tone {
            ActionTone::Default => {
                let surface = self.effective_surface(look);
                let ink = readable_body_ink_for_fills(
                    look,
                    surface,
                    &[look.fill.muted, c.hover, c.pressed],
                    c.text_base,
                );
                (
                    look.fill.muted,
                    control_border_on_surface(look, surface),
                    ink,
                    c.hover,
                )
            }
            ActionTone::Accent => {
                let fill = kit.alpha(c.bg_accent, 0.18);
                let hover = kit.alpha(c.bg_accent, 0.26);
                let surface = self.effective_surface(look);
                let ink = readable_body_ink_for_fills(
                    look,
                    surface,
                    &[fill, hover, c.pressed],
                    c.text_accent,
                );
                (fill, kit.alpha(look.border_accent, 0.85), ink, hover)
            }
            ActionTone::Danger => (
                c.danger.bg,
                c.danger.border,
                c.danger.fg,
                kit.alpha(c.danger.border, 0.35),
            ),
        }
    }

    pub(super) fn button(
        self,
        look: &KylverLook,
        on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
    ) -> El {
        let c = &look.kit.c;
        let (fill, border, ink, hover) = self.colors(look);
        let Self {
            key,
            label: label_str,
            a11y_label,
            icon,
            trailing_icon,
            disabled,
            ..
        } = self;
        let accessible_name = a11y_label.unwrap_or_else(|| label_str.clone());
        let mut btn = row()
            .key(key)
            .role("button")
            .label(accessible_name)
            .min_h(30.0)
            .px(11.0)
            .py(5.0)
            .gap(6.0)
            .items_center()
            .radius(look.round(8.0))
            .fill(fill)
            .border(1.0, border)
            .focusable(!disabled)
            .disabled(disabled)
            .focus_ring(2.0, -2.0, c.border_focus);

        if let Some(icon_name) = icon {
            btn = btn.child(look.icon_el(icon_name, 14.0, ink));
        }
        btn = btn.child(
            text(label_str)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        );
        if let Some(icon_name) = trailing_icon {
            btn = btn.child(look.icon_el(icon_name, 14.0, ink));
        }

        if disabled {
            btn
        } else {
            btn.cursor(Cursor::Pointer)
                .hover(hover)
                .press(c.pressed)
                .press_on_return()
                .on_press(on_press)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Accent,
    Muted,
    Success,
    Warning,
    Danger,
}

#[must_use]
pub fn badge_pill(look: &KylverLook, label: impl Into<String>, tone: BadgeTone) -> El {
    badge_pill_on_backdrop(look, label, tone, Color::TRANSPARENT)
}

#[must_use]
pub fn badge_pill_on_backdrop(
    look: &KylverLook,
    label: impl Into<String>,
    tone: BadgeTone,
    backdrop: Color,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let base_bg = look.transparency.opaque(c.bg_base);
    let card = composite_srgb_over(card_surface(look), base_bg);
    let surface = composite_srgb_over(backdrop, card);
    let (fill, border, preferred_ink, semantic) = match tone {
        BadgeTone::Accent => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
            false,
        ),
        BadgeTone::Muted => (look.fill.muted, panel_border(look), c.text_muted, false),
        BadgeTone::Success => (c.success.bg, c.success.border, c.success.fg, true),
        BadgeTone::Warning => (c.warning.bg, c.warning.border, c.warning.fg, true),
        BadgeTone::Danger => (c.danger.bg, c.danger.border, c.danger.fg, true),
    };
    let ink = if semantic {
        readable_danger_ink_for_fills(look, surface, &[fill], preferred_ink)
    } else {
        readable_body_ink(look, surface, fill, preferred_ink)
    };
    row()
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(text(label.into()).font(small_medium_font(look)).color(ink))
}

fn chord_label(chord: &str, recording: bool) -> String {
    if recording {
        "Press keys\u{2026}".to_owned()
    } else if chord.trim().is_empty() {
        "Unbound".to_owned()
    } else {
        chord.replace('+', " + ")
    }
}

pub(super) struct Keycap<'a> {
    pub key: String,
    pub action_label: &'a str,
    pub chord: &'a str,
    pub recording: bool,
    pub conflicted: bool,
    pub conflict_label: Option<&'a str>,
}

fn capture_palette(look: &KylverLook, recording: bool, conflicted: bool) -> (Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    if recording {
        (
            kit.alpha(c.bg_accent, 0.22),
            look.border_accent,
            c.text_accent,
        )
    } else if conflicted {
        (c.danger.bg, c.danger.border, c.danger.fg)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    }
}

pub(super) fn capture(
    look: &KylverLook,
    spec: Keycap<'_>,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let Keycap {
        key,
        action_label,
        chord,
        recording,
        conflicted,
        conflict_label,
    } = spec;
    let kit = &look.kit;
    let c = &kit.c;
    let display = chord_label(chord, recording);
    let has_conflict = conflicted || conflict_label.is_some();
    let (fill, border, ink) = capture_palette(look, recording, has_conflict);
    let hover = if recording {
        kit.alpha(c.bg_accent, 0.28)
    } else {
        c.hover
    };

    let mut keycap = row()
        .key(key)
        .role("button")
        .label(format!("Rebind {action_label}"))
        .description(display.clone())
        .min_w(124.0)
        .min_h(30.0)
        .px(12.0)
        .py(5.0)
        .center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(if recording { 1.5 } else { 1.0 }, border)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(hover)
        .press(c.pressed)
        .on_press(on_press)
        .child(
            text(display)
                .font(mono_font(look))
                .color(ink)
                // Trim to cap/alphabetic so asymmetric mono ascent/descent metrics stay centered.
                .text_box_trim(TextBoxTrim::Both)
                .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic)
                .a11y_hidden(),
        );

    keycap = if recording {
        keycap
            .outline(2.0, -2.0, look.border_accent)
            .on_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx))
    } else {
        keycap.press_on_return()
    };

    if let Some(conflict) = conflict_label {
        row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(look, conflict, BadgeTone::Danger))
            .child(keycap)
    } else {
        keycap
    }
}

pub fn keybind_capture_keycap(
    look: &KylverLook,
    spec: KeycapSpec<'_>,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    capture(
        look,
        Keycap {
            key: spec.key,
            action_label: spec.action_label,
            chord: spec.chord,
            recording: spec.recording,
            conflicted: spec.conflicted,
            conflict_label: None,
        },
        on_press,
    )
}

pub struct KeycapSpec<'a> {
    pub key: String,
    pub action_label: &'a str,
    pub chord: &'a str,
    pub recording: bool,
    pub conflicted: bool,
}

#[must_use]
pub fn conflict_link_pill(
    look: &KylverLook,
    key: String,
    label: impl Into<String>,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let label_str = label.into();
    row()
        .key(key)
        .role("link")
        .label(label_str.clone())
        .min_h(24.0)
        .px(8.0)
        .py(2.0)
        .gap(4.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(c.danger.bg)
        .border(1.0, c.danger.border)
        .hover(kit.alpha(c.danger.border, 0.35))
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_press)
        .child(
            text(label_str)
                .font(small_medium_font(look))
                .color(c.danger.fg)
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::ArrowRight, 11.0, c.danger.fg))
}

#[cfg(test)]
mod tests {
    use super::super::linear_contrast_ratio;
    use super::*;
    use kylver_tokens::bundled_presets;

    fn sample_action(disabled: bool, backdrop: Option<Color>) -> Action {
        Action {
            key: "join".to_owned(),
            label: "Join Studio-Guest".to_owned(),
            a11y_label: None,
            icon: None,
            trailing_icon: None,
            disabled,
            tone: ActionTone::Accent,
            backdrop,
        }
    }

    #[test]
    fn disabled_action_button_contrast_and_border_on_passphrase_tint() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let tint = look.kit.alpha(look.kit.c.bg_accent, 0.14);
            let disabled = sample_action(true, Some(tint));
            let enabled = sample_action(false, Some(tint));
            let surface = disabled.effective_surface(&look);

            let (d_fill, d_border, d_ink, d_hover) = disabled.colors(&look);
            let (e_fill, _, e_ink, _) = enabled.colors(&look);
            assert_eq!(d_hover, d_fill);

            let d_bg = composite_srgb_over(d_fill, surface);
            let d_fg = composite_srgb_over(d_ink, d_bg);
            let d_bd = composite_srgb_over(d_border, surface);
            let ink_ratio = linear_contrast_ratio(d_fg, d_bg);
            let border_vs_surface = linear_contrast_ratio(d_bd, surface);
            let border_vs_fill = linear_contrast_ratio(d_bd, d_bg);

            let e_bg = composite_srgb_over(e_fill, surface);
            let e_fg = composite_srgb_over(e_ink, e_bg);
            let enabled_ratio = linear_contrast_ratio(e_fg, e_bg);

            assert!(
                ink_ratio >= 3.0,
                "{}: disabled ink contrast {ink_ratio:.2} < 3.0",
                tokens.name
            );
            assert!(
                ink_ratio < enabled_ratio,
                "{}: disabled ink {ink_ratio:.2} should stay subdued vs enabled {enabled_ratio:.2}",
                tokens.name
            );
            assert!(
                border_vs_surface >= 1.4 && border_vs_fill >= 1.4,
                "{}: disabled border contrast {border_vs_surface:.2}/{border_vs_fill:.2} too faint",
                tokens.name
            );
        }
    }

    #[test]
    fn effective_surface_composites_translucent_card_over_opaque_base_before_tint() {
        let mut tokens = bundled_presets()[0].clone();
        tokens.transparency.enabled = Some(true);
        tokens.transparency.raised_opacity = 0.6;
        let look = KylverLook::from_tokens_with_focus(&tokens, true);
        let tint = look.kit.alpha(look.kit.c.bg_accent, 0.14);
        let action = sample_action(false, Some(tint));

        let opaque_base = look.transparency.opaque(look.kit.c.bg_base);
        let expected_card = composite_srgb_over(card_surface(&look), opaque_base);
        let expected = composite_srgb_over(tint, expected_card);
        assert_eq!(action.effective_surface(&look), expected);
    }
}
