// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::BarZone;
use rune::{Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    ChoiceOption, ChoiceSpec, DISABLED_OPACITY, card_surface, choice_menu_start, control_border,
    panel_border, row_desc_font, row_title_font, small_medium_font,
};
use crate::state::SettingsState;

use super::super::preview::widget_icon;

pub(super) const MOVE_ZONE_TOGGLE_KEY: &str = "settings-choice-bar-selected-move-zone-toggle";

pub(super) struct SelectedEditorSpec<'a> {
    pub zone: BarZone,
    pub idx: usize,
    pub total: usize,
    pub widget_id: &'a str,
    pub ext_label: &'a str,
    pub has_ext: bool,
    pub inline: bool,
    pub stack_position: bool,
}

pub(super) fn selected_widget_editor(
    state: &SettingsState,
    look: &KylverLook,
    spec: SelectedEditorSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let c = &look.kit.c;
    let move_zone_block = editor_move_zone_block(state, look, &spec, menu_layer);
    let position_block = editor_position_block(look, &spec);
    let actions_block = editor_actions_block(look, &spec);

    let mut card = col()
        .key("bar-selected-widget-editor")
        .role("group")
        .label(format!("Selected widget: {}", spec.ext_label))
        .w_full()
        .min_w(0.0)
        .padding(16.0)
        .gap(14.0);

    if spec.inline {
        card = card
            .fill(look.kit.alpha(c.bg_accent, 0.05))
            .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
            .child(
                text(spec.widget_id.to_owned())
                    .font(row_desc_font(look))
                    .color(c.text_muted)
                    .truncate(),
            );
    } else {
        card = card
            .radius(look.round(10.0))
            .fill(card_surface(look))
            .border(1.0, panel_border(look))
            .child(editor_identity_header(look, spec.widget_id, spec.ext_label));
    }

    card.child(move_zone_block)
        .child(position_block)
        .child(el().w_full().h(1.0).fill(panel_border(look)).a11y_hidden())
        .child(actions_block)
}

pub(super) fn empty_selected_editor(look: &KylverLook, zone: BarZone) -> El {
    let c = &look.kit.c;
    col()
        .key("bar-selected-widget-editor-empty")
        .w_full()
        .min_w(0.0)
        .padding(20.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .child(look.icon_el(IconName::Puzzle, 20.0, c.text_muted))
        .child(
            text("No widget selected")
                .font(row_title_font(look))
                .color(c.text_base),
        )
        .child(
            text(format!(
                "Add a widget to {} or select another zone.",
                zone.label()
            ))
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
        )
}

fn editor_identity_header(look: &KylverLook, widget_id: &str, ext_label: &str) -> El {
    let c = &look.kit.c;
    row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .items_center()
        .child(
            el().size(28.0, 28.0)
                .center()
                .a11y_hidden()
                .child(look.icon_el(widget_icon(widget_id), 20.0, c.icon_accent)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(ext_label.to_owned())
                        .font(row_title_font(look))
                        .color(c.text_base)
                        .truncate(),
                )
                .child(
                    text(widget_id.to_owned())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate(),
                ),
        )
}

fn editor_move_zone_block(
    state: &SettingsState,
    look: &KylverLook,
    spec: &SelectedEditorSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let zone = spec.zone;
    let widget_id = spec.widget_id;
    let ext_label = spec.ext_label;
    let move_options: Vec<ChoiceOption> = BarZone::ALL
        .into_iter()
        .map(|dest| {
            let id_move = widget_id.to_owned();
            ChoiceOption::new(dest.label(), dest == zone, move |s, _| {
                if dest != zone {
                    let _ = s.move_widget_to_zone(&id_move, dest);
                }
            })
        })
        .collect();

    let picker = col().w_full().min_w(0.0).child(
        choice_menu_start(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("bar-selected-move-zone"),
                title: Cow::Owned(format!("Move {ext_label} to zone")),
                current: zone.label().to_owned(),
                disabled: false,
                options: move_options,
            },
            menu_layer,
        )
        .w_full(),
    );

    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            text("Move to zone")
                .font(small_medium_font(look))
                .color(look.kit.c.text_base),
        )
        .child(picker)
}

fn editor_position_block(look: &KylverLook, spec: &SelectedEditorSpec<'_>) -> El {
    let c = &look.kit.c;
    let total = spec.total;
    let idx = spec.idx;
    let up_btn = position_move_button(look, spec, -1);
    let down_btn = position_move_button(look, spec, 1);

    let buttons = if spec.stack_position {
        col()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(up_btn)
            .child(down_btn)
    } else {
        row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(up_btn)
            .child(down_btn)
    };

    col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .items_center()
                .child(
                    text("Position")
                        .font(small_medium_font(look))
                        .color(c.text_base),
                )
                .child(
                    text(format!("{} of {total}", idx + 1))
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
        )
        .child(buttons)
}

fn position_move_button(look: &KylverLook, spec: &SelectedEditorSpec<'_>, delta: isize) -> El {
    let zone = spec.zone;
    let ext_label = spec.ext_label;
    let is_up = delta < 0;
    let btn_spec = EditorButtonSpec {
        key: if is_up {
            "bar-selected-move-up"
        } else {
            "bar-selected-move-down"
        },
        a11y_label: if is_up {
            format!("Move {ext_label} up")
        } else {
            format!("Move {ext_label} down")
        },
        text_label: if is_up { "Move up" } else { "Move down" },
        icon: if is_up {
            IconName::ArrowUp
        } else {
            IconName::ArrowDown
        },
        disabled: if is_up {
            spec.idx == 0
        } else {
            spec.idx + 1 >= spec.total
        },
        danger: false,
    };
    let id = spec.widget_id.to_owned();
    full_width_editor_button(look, btn_spec, move |s, tx| {
        if let Some(focus_key) = s.move_widget_in_zone_with_focus(zone, &id, delta) {
            tx.focus(focus_key, true);
        }
    })
    .grow(1.0)
}

fn editor_actions_block(look: &KylverLook, spec: &SelectedEditorSpec<'_>) -> El {
    let zone = spec.zone;
    let widget_id = spec.widget_id;
    let ext_label = spec.ext_label;
    let is_workspaces = widget_id == "kylver.workspaces";
    let settings_disabled = !is_workspaces && !spec.has_ext;

    let id_settings = widget_id.to_owned();
    let settings_btn = full_width_editor_button(
        look,
        EditorButtonSpec {
            key: "bar-selected-settings",
            a11y_label: if is_workspaces {
                "Configure Workspaces behavior".to_owned()
            } else {
                format!("Widget settings for {ext_label}")
            },
            text_label: "Widget settings",
            icon: IconName::Settings,
            disabled: settings_disabled,
            danger: false,
        },
        move |s, tx| {
            if is_workspaces {
                s.open_workspace_behavior(tx);
            } else {
                s.open_extension_settings(&id_settings);
                crate::pages::plugin_drawer::reveal_extension(&id_settings, tx);
            }
        },
    );

    let id_remove = widget_id.to_owned();
    let remove_btn = full_width_editor_button(
        look,
        EditorButtonSpec {
            key: "bar-selected-remove",
            a11y_label: format!("Remove {ext_label} from bar"),
            text_label: "Remove from bar",
            icon: IconName::Trash,
            disabled: false,
            danger: true,
        },
        move |s, tx| {
            let _ = s.remove_widget_from_zone_with_focus(zone, &id_remove, tx);
        },
    );

    col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(settings_btn)
        .child(remove_btn)
}

struct EditorButtonSpec {
    key: &'static str,
    a11y_label: String,
    text_label: &'static str,
    icon: IconName,
    disabled: bool,
    danger: bool,
}

fn full_width_editor_button(
    look: &KylverLook,
    spec: EditorButtonSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink, hover) = if spec.disabled {
        (
            c.surface_disabled,
            c.border_disabled,
            c.text_muted,
            c.surface_disabled,
        )
    } else if spec.danger {
        (
            c.danger.bg,
            c.danger.border,
            c.danger.fg,
            kit.alpha(c.danger.border, 0.35),
        )
    } else {
        (look.fill.muted, control_border(look), c.text_base, c.hover)
    };

    let btn = row()
        .key(spec.key)
        .role("button")
        .label(spec.a11y_label)
        .w_full()
        .min_w(0.0)
        .min_h(34.0)
        .px(8.0)
        .py(6.0)
        .gap(6.0)
        .center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(!spec.disabled)
        .disabled(spec.disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(spec.icon, 14.0, ink))
        .child(
            text(spec.text_label.to_owned())
                .font(small_medium_font(look))
                .color(ink)
                .truncate()
                .a11y_hidden(),
        );

    if spec.disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(hover)
            .press(c.pressed)
            .press_on_return()
            .on_press(on_press)
    }
}
