// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::SettingFieldSchema;
use kylver_services::BarZone;
use rune::{Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    ChoiceOption, ChoiceSpec, DISABLED_OPACITY, RowSpec, action_button, card_surface,
    choice_menu_start_parts, control_border, option_row, panel_border, row_desc_font,
    row_title_font, section_heading_font, small_medium_font,
};
use crate::host::ExtensionSettingsDescriptor;
use crate::pages::extensions::extension_editor_target;
use crate::schema_form::{SchemaFormTarget, build_schema_rows};
use crate::state::SettingsState;

use super::super::preview::widget_icon;

pub(super) const MOVE_ZONE_TOGGLE_KEY: &str = "settings-choice-bar-selected-move-zone-toggle";
const WORKSPACES_ID: &str = "kylver.workspaces";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PlacementLayout {
    Horizontal,
    StackedRows,
    StackedButtons,
}

pub(super) struct WidgetTarget<'a> {
    pub widget_id: &'a str,
    pub ext_label: &'a str,
    pub ext: Option<&'a ExtensionSettingsDescriptor>,
}

pub(super) struct SelectedEditorSpec<'a> {
    pub zone: BarZone,
    pub idx: usize,
    pub total: usize,
    pub widget_id: &'a str,
    pub ext_label: &'a str,
    pub ext: Option<&'a ExtensionSettingsDescriptor>,
    pub inline: bool,
    pub include_settings: bool,
    pub placement: PlacementLayout,
}

pub(super) fn selected_widget_editor(
    state: &SettingsState,
    look: &KylverLook,
    spec: SelectedEditorSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let c = &look.kit.c;
    let controls = editor_placement_controls(state, look, &spec, menu_layer);

    let mut top = col()
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .pt(14.0)
        .pb(14.0)
        .gap(12.0);
    if spec.inline {
        top = top.child(
            text(spec.widget_id.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .truncate(),
        );
    } else {
        top = top.child(editor_identity_header(look, &spec));
    }
    top = top.child(controls);

    let mut card = col()
        .key("bar-selected-widget-editor")
        .role("group")
        .label(format!("Selected widget: {}", spec.ext_label))
        .w_full()
        .min_w(0.0);
    if spec.inline {
        card = card
            .fill(look.kit.alpha(c.bg_accent, 0.05))
            .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look));
    } else {
        card = card
            .radius(look.round(10.0))
            .fill(card_surface(look))
            .border(1.0, panel_border(look));
    }

    card = card.child(top);
    if spec.include_settings {
        let target = WidgetTarget {
            widget_id: spec.widget_id,
            ext_label: spec.ext_label,
            ext: spec.ext,
        };
        let settings = inline_settings_section(state, look, &target, menu_layer);
        card = card
            .child(el().w_full().h(1.0).fill(panel_border(look)).a11y_hidden())
            .child(settings);
    }
    card
}

pub(super) fn detached_settings_card(
    state: &SettingsState,
    look: &KylverLook,
    target: &WidgetTarget<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let settings = inline_settings_section(state, look, target, menu_layer);
    col()
        .key("bar-selected-widget-settings-card")
        .role("group")
        .label(format!("{} settings", target.ext_label))
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .px(18.0)
                .py(10.0)
                .gap(8.0)
                .items_center()
                .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
                .child(look.icon_el(widget_icon(target.widget_id), 14.0, look.kit.c.icon_accent))
                .child(
                    text(format!(
                        "{} SETTINGS",
                        target.ext_label.to_ascii_uppercase()
                    ))
                    .font(section_heading_font(look))
                    .color(look.kit.c.text_muted)
                    .truncate(),
                ),
        )
        .child(settings)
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

fn editor_identity_header(look: &KylverLook, spec: &SelectedEditorSpec<'_>) -> El {
    let c = &look.kit.c;
    row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .items_center()
        .child(
            el().size(28.0, 28.0)
                .shrink()
                .center()
                .a11y_hidden()
                .child(look.icon_el(widget_icon(spec.widget_id), 20.0, c.icon_accent)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(spec.ext_label.to_owned())
                        .font(row_title_font(look))
                        .color(c.text_base)
                        .truncate(),
                )
                .child(
                    text(spec.widget_id.to_owned())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate(),
                ),
        )
        .child(header_remove_button(look, spec))
}

fn header_remove_button(look: &KylverLook, spec: &SelectedEditorSpec<'_>) -> El {
    let c = &look.kit.c;
    let zone = spec.zone;
    let id_remove = spec.widget_id.to_owned();
    row()
        .key("bar-selected-remove")
        .role("button")
        .label(format!("Remove {} from bar", spec.ext_label))
        .size(30.0, 30.0)
        .shrink()
        .center()
        .radius(look.round(6.0))
        .fill(c.danger.bg)
        .border(1.0, c.danger.border)
        .hover(look.kit.alpha(c.danger.border, 0.35))
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            let _ = s.remove_widget_from_zone_with_focus(zone, &id_remove, tx);
        })
        .child(look.icon_el(IconName::Trash, 14.0, c.danger.fg))
}

fn editor_placement_controls(
    state: &SettingsState,
    look: &KylverLook,
    spec: &SelectedEditorSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let move_zone_block = editor_move_zone_block(state, look, spec, menu_layer);
    let position_block = editor_position_block(look, spec);
    if spec.placement == PlacementLayout::Horizontal {
        return row()
            .w_full()
            .min_w(0.0)
            .gap(16.0)
            .items_end()
            .child(move_zone_block.grow(1.0).min_w(150.0))
            .child(position_block.min_w(240.0).shrink());
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(move_zone_block)
        .child(position_block)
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

    let (toggle, popover) = choice_menu_start_parts(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("bar-selected-move-zone"),
            title: Cow::Owned(format!("Move {ext_label} to zone")),
            current: zone.label().to_owned(),
            disabled: false,
            options: move_options,
        },
    );
    menu_layer.extend(popover);
    let picker = col().w_full().min_w(0.0).child(toggle.w_full());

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
    let up_btn = position_move_button(look, spec, -1);
    let down_btn = position_move_button(look, spec, 1);

    let buttons = if spec.placement == PlacementLayout::StackedButtons {
        col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(up_btn)
            .child(down_btn)
    } else {
        row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(up_btn)
            .child(down_btn)
    };

    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .items_center()
                .gap(8.0)
                .child(
                    text("Position")
                        .font(small_medium_font(look))
                        .color(c.text_base),
                )
                .child(
                    text(format!("{} of {}", spec.idx + 1, spec.total))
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
    };
    let id = spec.widget_id.to_owned();
    let min_w = if spec.placement == PlacementLayout::StackedButtons {
        0.0
    } else {
        112.0
    };
    full_width_editor_button(look, btn_spec, move |s, tx| {
        if let Some(focus_key) = s.move_widget_in_zone_with_focus(zone, &id, delta) {
            tx.focus(focus_key, true);
        }
    })
    .min_w(min_w)
    .grow(1.0)
}

fn inline_settings_section(
    state: &SettingsState,
    look: &KylverLook,
    widget: &WidgetTarget<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let is_workspaces = widget.widget_id == WORKSPACES_ID;
    let mut rows: Vec<El> = Vec::new();
    let has_schema = widget.ext.is_some_and(|e| !e.settings_schema.is_empty());

    if let Some(ext) = widget.ext
        && has_schema
    {
        let fields: Vec<&SettingFieldSchema> = ext.settings_schema.iter().collect();
        let target = SchemaFormTarget::Extension(ext.id.clone());
        let editor_target = extension_editor_target(state, ext);
        let built = build_schema_rows(
            state,
            look,
            &target,
            &fields,
            &|key| ext.values.get(key),
            Some(editor_target),
            menu_layer,
        );
        rows.extend(built.into_iter().flatten());
    }

    if is_workspaces {
        rows.push(workspaces_behavior_row(look));
    }

    if rows.is_empty() {
        return empty_settings_state(look, widget.ext.is_some());
    }

    let border = panel_border(look);
    let mut section = col()
        .key("bar-selected-widget-settings")
        .w_full()
        .min_w(0.0);
    for (idx, item) in rows.into_iter().enumerate() {
        let wrapped = if idx > 0 {
            col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], border)
                .child(item)
        } else {
            item
        };
        section = section.child(wrapped);
    }
    section
}

fn workspaces_behavior_row(look: &KylverLook) -> El {
    let open_btn = action_button(
        look,
        "bar-selected-settings".to_owned(),
        "Workspace behavior",
        Some(IconName::Settings),
        false,
        false,
        |s, tx| s.open_workspace_behavior(tx),
    );
    option_row(
        look,
        RowSpec::new(
            "bar-workspaces-behavior",
            "Workspace count & switching",
            "Configure workspace count and switching behavior in Windows & Workspaces.",
        ),
        open_btn,
    )
}

fn empty_settings_state(look: &KylverLook, installed: bool) -> El {
    let c = &look.kit.c;
    let desc = if installed {
        "This widget has no adjustable settings."
    } else {
        "This widget is not installed or exposes no settings."
    };
    row()
        .key("bar-selected-widget-no-settings")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(18.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(IconName::Info, 16.0, c.text_muted))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("No configurable options")
                        .font(row_title_font(look))
                        .color(c.text_base),
                )
                .child(
                    text(desc)
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
}

struct EditorButtonSpec {
    key: &'static str,
    a11y_label: String,
    text_label: &'static str,
    icon: IconName,
    disabled: bool,
}

fn full_width_editor_button(
    look: &KylverLook,
    spec: EditorButtonSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let (fill, border, ink, hover) = if spec.disabled {
        (
            c.surface_disabled,
            c.border_disabled,
            c.text_muted,
            c.surface_disabled,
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
        .min_h(32.0)
        .px(8.0)
        .py(5.0)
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
