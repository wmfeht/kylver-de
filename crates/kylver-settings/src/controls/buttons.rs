// SPDX-License-Identifier: MIT

use super::{
    DISABLED_OPACITY, card_surface, composite_srgb_over, control_border, mono_font, panel_border,
    readable_body_ink_for_fills, small_medium_font,
};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, KeyEvent, Tx, row, text};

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
    fn colors(&self, look: &KylverLook) -> (Color, Color, Color, Color) {
        let kit = &look.kit;
        let c = &kit.c;
        if self.disabled {
            return (
                c.surface_disabled,
                c.border_disabled,
                c.text_muted,
                c.surface_disabled,
            );
        }
        match self.tone {
            ActionTone::Default => (look.fill.muted, control_border(look), c.text_base, c.hover),
            ActionTone::Accent => {
                let fill = kit.alpha(c.bg_accent, 0.18);
                let hover = kit.alpha(c.bg_accent, 0.26);
                let base = card_surface(look);
                let surface = self
                    .backdrop
                    .map_or(base, |tint| composite_srgb_over(tint, base));
                let ink = readable_body_ink_for_fills(look, surface, &[fill, hover], c.text_accent);
                (fill, kit.alpha(c.bg_accent, 0.55), ink, hover)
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

        if disabled {
            btn.layer_opacity(DISABLED_OPACITY)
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
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink) = match tone {
        BadgeTone::Accent => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        ),
        BadgeTone::Muted => (look.fill.muted, panel_border(look), c.text_muted),
        BadgeTone::Success => (c.success.bg, c.success.border, c.success.fg),
        BadgeTone::Warning => (c.warning.bg, c.warning.border, c.warning.fg),
        BadgeTone::Danger => (c.danger.bg, c.danger.border, c.danger.fg),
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
        .child(text(display).font(mono_font(look)).color(ink).a11y_hidden());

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
