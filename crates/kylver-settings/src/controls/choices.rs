// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use super::{DISABLED_OPACITY, body_font, control_border, readable_body_ink, small_medium_font};
use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, row, text};
use rune_kit::{Placement, popover};

use crate::state::SettingsState;

pub type PickHandler = Rc<dyn Fn(&mut SettingsState, &mut Tx)>;

pub type SegmentChoice = (&'static str, bool, PickHandler);

pub type OwnedSegmentChoice = (String, bool, PickHandler);

pub struct ChoiceOption {
    pub label: String,
    pub selected: bool,
    pub on_pick: PickHandler,
}

impl ChoiceOption {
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

pub struct ChoiceSpec {
    pub id: Cow<'static, str>,
    pub title: Cow<'static, str>,
    pub current: String,
    pub disabled: bool,
    pub options: Vec<ChoiceOption>,
}

struct Menu<'a> {
    look: &'a KylverLook,
    id: String,
    title: String,
    toggle_key: String,
    placement: Placement,
    width: Option<f32>,
}

impl Menu<'_> {
    fn toggle(&self, current: String, disabled: bool, is_open: bool) -> El {
        let look = self.look;
        let c = &look.kit.c;
        let (fill, border, ink) = if disabled {
            (c.surface_disabled, c.border_disabled, c.text_muted)
        } else if is_open {
            let open_ink = crate::controls::readable_body_ink(
                look,
                c.bg_base,
                look.fill.highlight,
                c.text_strong,
            );
            (look.fill.highlight, c.border_active, open_ink)
        } else {
            (look.fill.muted, control_border(look), c.text_base)
        };

        let mut toggle = row()
            .key(self.toggle_key.clone())
            .role("button")
            .label(self.title.clone())
            .description(current.clone())
            .checked(is_open)
            .min_w(self.width.unwrap_or(160.0))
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
                row().grow(1.0).min_w(0.0).items_center().child(
                    text(current)
                        .font(body_font(look))
                        .color(ink)
                        .truncate()
                        .a11y_hidden(),
                ),
            )
            .child(look.icon_el(IconName::ChevronDown, 14.0, ink));

        if let Some(w) = self.width {
            toggle = toggle.w(w).max_w_full();
        }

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
                        tx.return_focus(anchor.clone(), true);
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
            placement,
            width: _,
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
            .min_w(160.0)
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
        // Keep the open menu opaque so underlying switches and button labels never ghost through.
        let opaque_fill = Color {
            a: 1.0,
            ..look.transparency.opaque(c.surface_raised)
        };
        let border = if look.transparency.enabled {
            look.transparency
                .frosted_border(kit.alpha(c.std_border, 0.5))
        } else {
            c.border_base
        };
        surface = surface.fill(opaque_fill).border(1.0, border);

        popover::anchored(kit, surface, &toggle_key, placement, look.space.xs)
    }
}

fn build_menu(
    state: &SettingsState,
    spec: ChoiceSpec,
    placement: Placement,
    width: Option<f32>,
) -> (El, Option<El>) {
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
        look: &state.look,
        id: id_str,
        title: title_str,
        toggle_key,
        placement,
        width,
    };
    let toggle = menu.toggle(current, disabled, is_open);
    let popover = is_open.then(|| menu.popover(options));
    (toggle, popover)
}

fn push_menu(
    state: &SettingsState,
    spec: ChoiceSpec,
    width: Option<f32>,
    menu_layer: &mut Vec<El>,
) -> El {
    let (toggle, popover) = build_menu(state, spec, Placement::BottomEnd, width);
    menu_layer.extend(popover);
    toggle
}

#[must_use]
pub fn choice_menu(
    state: &SettingsState,
    _look: &KylverLook,
    spec: ChoiceSpec,
    menu_layer: &mut Vec<El>,
) -> El {
    push_menu(state, spec, None, menu_layer)
}

#[must_use]
pub(crate) fn choice_menu_sized(
    state: &SettingsState,
    spec: ChoiceSpec,
    width: f32,
    menu_layer: &mut Vec<El>,
) -> El {
    push_menu(state, spec, Some(width), menu_layer)
}

#[must_use]
pub fn choice_menu_start_parts(
    state: &SettingsState,
    _look: &KylverLook,
    spec: ChoiceSpec,
) -> (El, Option<El>) {
    build_menu(state, spec, Placement::BottomStart, None)
}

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
            let f = kit.alpha(c.bg_accent, 0.18);
            (
                f,
                look.border_accent,
                readable_body_ink(look, look.fill.muted, f, c.text_accent),
            )
        } else {
            (
                Color::TRANSPARENT,
                Color::TRANSPARENT,
                readable_body_ink(look, look.fill.muted, Color::TRANSPARENT, c.text_muted),
            )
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
