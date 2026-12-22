// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use super::{DISABLED_OPACITY, body_font, control_border, small_medium_font};
use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Placement, popover};

use crate::state::SettingsState;

/// Callback executed when a dropdown choice or segmented toggle is picked.
pub type PickHandler = Rc<dyn Fn(&mut SettingsState, &mut Tx)>;

/// Segment label, active flag, and click handler.
pub type SegmentChoice = (&'static str, bool, PickHandler);

/// Owned segment choice entry for dynamic segmented toggle strips.
pub type OwnedSegmentChoice = (String, bool, PickHandler);

/// Option inside a Strata dropdown choice menu.
pub struct ChoiceOption {
    /// Display label rendered in the menu row.
    pub label: String,
    /// `true` to show the accent checkmark icon.
    pub selected: bool,
    /// Action executed when this option is clicked.
    pub on_pick: PickHandler,
}

impl ChoiceOption {
    /// Creates a new [`ChoiceOption`].
    pub fn new(
        label: impl Into<String>,
        selected: bool,
        on_pick: impl Fn(&mut SettingsState, &mut Tx) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            selected,
            on_pick: Rc::new(on_pick),
        }
    }
}

/// Configuration for a Strata-modeled dropdown choice menu.
pub struct ChoiceSpec {
    /// Unique identifier for open-popover tracking and element keys.
    pub id: Cow<'static, str>,
    /// Accessible title for the menu trigger and popup.
    pub title: Cow<'static, str>,
    /// Label displayed inside the closed trigger button.
    pub current: String,
    /// Disables opening the menu when `true`.
    pub disabled: bool,
    /// Choices shown inside the dropdown popover.
    pub options: Vec<ChoiceOption>,
}

struct Menu<'a> {
    look: &'a KylverLook,
    id: String,
    title: String,
    toggle_key: String,
}

impl Menu<'_> {
    fn toggle(&self, current: String, disabled: bool, is_open: bool) -> El {
        let look = self.look;
        let c = &look.kit.c;
        let (fill, border, ink) = if disabled {
            (c.surface_disabled, c.border_disabled, c.text_muted)
        } else if is_open {
            (look.fill.highlight, c.border_active, c.text_accent)
        } else {
            (look.fill.muted, control_border(look), c.text_base)
        };

        let mut toggle = row()
            .key(self.toggle_key.clone())
            .role("button")
            .label(self.title.clone())
            .description(current.clone())
            .checked(is_open)
            .min_w(160.0)
            .min_h(32.0)
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .items_center()
            .radius(look.round(8.0))
            .fill(fill)
            .border(1.0, border)
            .focus_ring(2.0, -2.0, c.border_focus)
            .focusable(!disabled)
            .disabled(disabled)
            .child(
                el().grow(1.0)
                    .center()
                    .child(text(current).font(body_font(look)).color(ink).a11y_hidden()),
            )
            .child(look.icon_el(IconName::ChevronDown, 14.0, ink));

        if disabled {
            toggle = toggle.layer_opacity(DISABLED_OPACITY);
        } else {
            let id_toggle = self.id.clone();
            toggle = toggle
                .cursor(Cursor::Pointer)
                .hover(c.hover)
                .press(look.fill.highlight)
                .press_on_return()
                .on_press(move |s: &mut SettingsState| {
                    s.close_font_pickers();
                    s.startup_app_picker.close();
                    s.open_choice = if s.open_choice.as_deref() == Some(id_toggle.as_str()) {
                        None
                    } else {
                        Some(id_toggle.clone())
                    };
                });
        }
        toggle
    }

    fn rows(&self, options: Vec<ChoiceOption>) -> Vec<El> {
        let look = self.look;
        let id_str = &self.id;
        let kit = &look.kit;
        let c = &kit.c;
        options
            .into_iter()
            .enumerate()
            .map(|(idx, opt)| {
                let on_pick = opt.on_pick;
                let selected = opt.selected;
                let anchor = self.toggle_key.clone();
                row()
                    .key(format!("settings-choice-{id_str}-opt-{idx}"))
                    .role("menuitemradio")
                    .label(opt.label.clone())
                    .checked(selected)
                    .w_full()
                    .min_h(28.0)
                    .px(look.space.sm)
                    .py(look.space.xs)
                    .gap(10.0)
                    .items_center()
                    .radius(kit.radius.sm)
                    .hover(c.hover)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .focus_ring(2.0, -2.0, c.border_focus)
                    .press_on_return()
                    .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
                        s.open_choice = None;
                        on_pick(s, tx);
                        tx.focus(anchor.clone(), true);
                    })
                    .child(
                        text(opt.label)
                            .font(body_font(look))
                            .color(c.text_base)
                            .grow(1.0)
                            .a11y_hidden(),
                    )
                    .children(selected.then(|| look.icon_el(IconName::Check, 15.0, c.icon_accent)))
            })
            .collect()
    }

    fn popover(self, options: Vec<ChoiceOption>) -> El {
        let rows = self.rows(options);
        let Self {
            look,
            id: id_str,
            title: title_str,
            toggle_key,
        } = self;
        let kit = &look.kit;
        let c = &kit.c;
        let anchor_dismiss = toggle_key.clone();
        let list = col()
            .w_full()
            .min_w(0.0)
            .padding(look.space.xs)
            .gap(look.space.xxs)
            .children(rows);

        let body = col()
            .key(format!("settings-choice-{id_str}-menu"))
            .role("menu")
            .label(title_str)
            .min_w(176.0)
            .max_h(280.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
                s.open_choice = None;
                tx.focus(anchor_dismiss.clone(), true);
            })
            .child(list);

        let mut surface = popover::raised(kit, body, kit.radius.md);
        if look.transparency.enabled {
            surface = surface
                .fill(look.transparency.overlay_color(look.bg_overlay))
                .border(
                    1.0,
                    look.transparency
                        .frosted_border(kit.alpha(c.std_border, 0.5)),
                );
        } else {
            surface = surface.fill(look.bg_overlay).border(1.0, c.border_base);
        }

        popover::anchored(kit, surface, &toggle_key, Placement::Bottom, look.space.xs)
    }
}

/// Strata-modeled choice menu trigger button + anchored popover list.
#[must_use]
pub fn choice_menu(
    state: &SettingsState,
    look: &KylverLook,
    spec: ChoiceSpec,
    menu_layer: &mut Vec<El>,
) -> El {
    let ChoiceSpec {
        id,
        title,
        current,
        disabled,
        options,
    } = spec;
    let id_str = id.into_owned();
    let title_str = title.into_owned();
    let is_open = !disabled && state.open_choice.as_deref() == Some(id_str.as_str());
    let toggle_key = format!("settings-choice-{id_str}-toggle");

    let menu = Menu {
        look,
        id: id_str,
        title: title_str,
        toggle_key,
    };
    let toggle = menu.toggle(current, disabled, is_open);
    if is_open {
        menu_layer.push(menu.popover(options));
    }

    toggle
}

/// Strata-modeled segmented toggle strip (`All` | `Light` | `Dark`).
#[must_use]
pub fn segmented_toggles(
    look: &KylverLook,
    key_prefix: &'static str,
    choices: Vec<SegmentChoice>,
) -> El {
    let owned: Vec<OwnedSegmentChoice> = choices
        .into_iter()
        .map(|(label, active, handler)| (label.to_owned(), active, handler))
        .collect();
    segmented_toggles_owned(look, key_prefix, owned)
}

/// Strata-modeled segmented toggle strip supporting dynamic labels and keys.
#[must_use]
pub fn segmented_toggles_owned(
    look: &KylverLook,
    key_prefix: &str,
    choices: Vec<OwnedSegmentChoice>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut strip = row()
        .padding(2.0)
        .gap(2.0)
        .flex_wrap()
        .max_w_full()
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look));

    for (idx, (label, active, on_pick)) in choices.into_iter().enumerate() {
        let (fill, border, ink) = if active {
            (
                kit.alpha(c.bg_accent, 0.18),
                look.border_accent,
                c.text_accent,
            )
        } else {
            (Color::TRANSPARENT, Color::TRANSPARENT, c.text_muted)
        };
        let btn = row()
            .key(format!("{key_prefix}-{idx}"))
            .role("button")
            .label(label.clone())
            .checked(active)
            .px(10.0)
            .py(4.0)
            .center()
            .radius(look.round(6.0))
            .fill(fill)
            .border(1.0, border)
            .hover(if active {
                kit.alpha(c.bg_accent, 0.24)
            } else {
                c.hover
            })
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, -2.0, c.border_focus)
            .press_on_return()
            .on_press(move |s: &mut SettingsState, tx: &mut Tx| on_pick(s, tx))
            .child(
                text(label)
                    .font(small_medium_font(look))
                    .color(ink)
                    .a11y_hidden(),
            );
        strip = strip.child(btn);
    }

    strip
}
