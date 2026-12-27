// SPDX-License-Identifier: MIT

use super::{
    DISABLED_OPACITY, card_surface, panel_border, readable_body_ink, row_desc_font, row_title_font,
    section_heading_font, switch_control,
};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, Tx, col, el, row, text};

#[must_use]
pub fn section_heading(look: &KylverLook, title: &str, first: bool) -> El {
    text(title.to_owned())
        .font(section_heading_font(look))
        .color(look.kit.c.text_muted)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
}

#[must_use]
pub fn group_card(look: &KylverLook, rows: Vec<Option<El>>) -> Option<El> {
    let visible: Vec<El> = rows.into_iter().flatten().collect();
    if visible.is_empty() {
        return None;
    }
    let border = panel_border(look);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border);
    for (idx, item) in visible.into_iter().enumerate() {
        let row_key = item.key_ref().map(|k| format!("card-row-{k}"));
        let wrapped = if idx > 0 {
            let mut slot = col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], border);
            if let Some(key) = row_key {
                slot = slot.key(key);
            }
            slot.child(item)
        } else if let Some(key) = row_key {
            col().key(key).w_full().min_w(0.0).child(item)
        } else {
            item
        };
        card = card.child(wrapped);
    }
    Some(card)
}

#[derive(Clone, Copy)]
pub struct RowSpec<'a> {
    pub key: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub indented: bool,
    pub disabled: bool,
    pub overridden: bool,
    pub revealed: bool,
}

impl<'a> RowSpec<'a> {
    #[must_use]
    pub const fn new(key: &'a str, title: &'a str, description: &'a str) -> Self {
        Self {
            key,
            title,
            description,
            indented: false,
            disabled: false,
            overridden: false,
            revealed: false,
        }
    }

    #[must_use]
    pub const fn indented(mut self) -> Self {
        self.indented = true;
        self
    }

    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    #[must_use]
    pub const fn overridden(mut self, overridden: bool) -> Self {
        self.overridden = overridden;
        self
    }

    #[must_use]
    pub const fn revealed(mut self, revealed: bool) -> Self {
        self.revealed = revealed;
        self
    }
}

fn row_colors(
    look: &KylverLook,
    spec: RowSpec<'_>,
) -> (Option<rune::Color>, rune::Color, rune::Color) {
    let c = &look.kit.c;
    if spec.revealed {
        let fill = look.kit.alpha(c.bg_accent, 0.14);
        let backdrop = card_surface(look);
        (
            Some(fill),
            readable_body_ink(look, backdrop, fill, c.text_strong),
            readable_body_ink(look, backdrop, fill, c.text_base),
        )
    } else {
        (None, c.text_base, c.text_muted)
    }
}

#[must_use]
pub fn option_row(look: &KylverLook, spec: RowSpec<'_>, control: El) -> El {
    let c = &look.kit.c;
    let (row_fill, title_ink, desc_ink) = row_colors(look, spec);
    let mut title_line = row().w_full().min_w(0.0).gap(look.space.xs).items_center();
    if spec.indented {
        title_line = title_line.child(look.icon_el(
            IconName::CornerDownRight,
            12.0,
            look.kit.alpha(c.icon_accent, 0.65),
        ));
    }
    title_line = title_line.child(
        text(spec.title.to_owned())
            .key(format!("settings-row-title-{}", spec.key))
            .font(row_title_font(look))
            .color(title_ink)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if spec.overridden {
        title_line = title_line.child(
            el().key(format!("settings-override-dot-{}", spec.key))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    }

    let mut copy = col()
        .grow(1.0)
        .shrink()
        .min_w(220.0)
        .gap(3.0)
        .child(title_line);
    if !spec.description.is_empty() {
        copy = copy.child(
            text(spec.description.to_owned())
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }
    if spec.disabled {
        copy = copy.layer_opacity(DISABLED_OPACITY);
    }

    let mut container = row()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .pl(if spec.indented { 28.0 } else { 18.0 })
        .pr(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(copy)
        .child(control);
    if let Some(fill) = row_fill {
        container = container.fill(fill);
    }
    container
}

pub(super) struct Switch<'a> {
    pub key: String,
    pub label: &'a str,
    pub checked: bool,
    pub disabled: bool,
}

pub(super) fn toggle(
    look: &KylverLook,
    spec: Switch<'_>,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let Switch {
        key,
        label,
        checked,
        disabled,
    } = spec;
    let kit = &look.kit;
    let c = &kit.c;
    let track_w = 46.0;
    let track_h = 24.0;
    let knob_size = 20.0;
    let inset = 2.0;
    let track_radius = look.round(24.0).min(track_h / 2.0);
    let knob_radius = look.round(20.0).min(knob_size / 2.0);

    let (track_fill, track_border, track_hover, knob_fill) = if checked {
        (
            kit.alpha(c.bg_accent, 0.25),
            kit.alpha(c.bg_accent, 0.65),
            kit.alpha(c.bg_accent, 0.32),
            c.bg_accent,
        )
    } else {
        (look.fill.muted, c.border_strong, c.hover, c.text_muted)
    };
    let knob_x = if checked {
        track_w - inset - knob_size
    } else {
        inset
    };

    let knob = el()
        .key("thumb")
        .size(knob_size, knob_size)
        .absolute(knob_x, inset)
        .radius(knob_radius)
        .fill(knob_fill)
        .motion(kit.motion.control)
        .a11y_hidden();

    let mut track = el()
        .key(key)
        .role("switch")
        .label(label.to_owned())
        .checked(checked)
        .size(track_w, track_h)
        .radius(track_radius)
        .fill(track_fill)
        .border(1.0, track_border)
        .focus_ring(2.0, 2.0, c.border_focus)
        .focusable(!disabled)
        .disabled(disabled)
        .motion(kit.motion.control)
        .child(knob);

    if disabled {
        track = track.layer_opacity(DISABLED_OPACITY);
    } else {
        track = track
            .cursor(Cursor::Pointer)
            .hover(track_hover)
            .press_on_return()
            .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
                on_toggle(s, !checked, tx);
            });
    }
    track
}

#[must_use]
pub fn switch_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let toggle = switch_control(
        look,
        format!("settings-switch-{}", spec.key),
        spec.title,
        checked,
        spec.disabled,
        on_toggle,
    );
    option_row(look, spec, toggle)
}
