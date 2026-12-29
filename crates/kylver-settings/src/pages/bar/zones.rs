// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BarLayoutConfig, BarZone};
use rune::{Color, Cursor, El, Key, KeyEvent, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, badge_pill, body_font, card_surface, choice_menu,
    control_border, panel_border, readable_accent_ink, row_desc_font, row_title_font,
    section_heading_font, small_medium_font,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

use super::preview::bar_preview_strip;
use super::{ActiveBarWidgetDrag, zone_visible_for_query};

mod editor;
mod widget;

use editor::{
    MOVE_ZONE_TOGGLE_KEY, PlacementLayout, SelectedEditorSpec, WidgetTarget,
    detached_settings_card, empty_selected_editor, selected_widget_editor,
};
use widget::{WidgetRowSpec, widget_row};

pub(super) struct EditorLayoutSpec {
    pub content_width: f32,
    pub compact: bool,
}

const GHOST_MIN_WIDTH: f32 = 220.0;
const GHOST_MAX_WIDTH: f32 = 360.0;
const INLINE_SCHEMA_MIN_CONTENT_WIDTH: f32 = 820.0;

struct EditorContext<'a> {
    state: &'a SettingsState,
    layout: &'a BarLayoutConfig,
    installed_widgets: &'a [(String, String)],
    active_zone: BarZone,
    selected_widget: Option<(usize, String)>,
    target_zone: Option<BarZone>,
    target_slot: Option<usize>,
    dragging: bool,
    compact: bool,
    content_width: f32,
}

pub(super) fn widget_layout_editor(
    state: &SettingsState,
    query: &SearchQuery,
    layout_spec: EditorLayoutSpec,
    menu_layer: &mut Vec<El>,
) -> Option<Vec<El>> {
    let look = &state.look;
    let layout = state.effective_bar_layout();
    let any_visible = BarZone::ALL
        .into_iter()
        .any(|zone| zone_visible_for_query(zone, layout.zone(zone), &state.extensions, query));
    if !any_visible {
        return None;
    }

    let active_zone = state.active_bar_zone(&layout, query);
    let selected_widget = state.active_bar_widget(&layout, active_zone, query);
    let active_drag = state.bar_widget_drag.active.as_ref();
    let dragging = active_drag.is_some_and(|a| a.dragging);
    let effective_target =
        active_drag.and_then(|a| a.is_effective_drop().then_some(a.drop_target?));
    let target_zone = effective_target.map(|t| t.zone);
    let target_slot = effective_target.and_then(|t| (t.zone == active_zone).then_some(t.slot));

    let installed_widgets: Vec<(String, String)> = state
        .extensions
        .iter()
        .filter(|ext| ext.is_bar_widget)
        .map(|ext| (ext.id.clone(), ext.name.clone()))
        .collect();

    let ctx = EditorContext {
        state,
        layout: &layout,
        installed_widgets: &installed_widgets,
        active_zone,
        selected_widget,
        target_zone,
        target_slot,
        dragging,
        compact: layout_spec.compact,
        content_width: layout_spec.content_width,
    };

    let selected_id = ctx.selected_widget.as_ref().map(|(_, id)| id.as_str());
    let preview = bar_preview_strip(state, &layout, selected_id, layout_spec.content_width);
    let body = if layout_spec.compact {
        build_compact_editor(&ctx, look, menu_layer)
    } else {
        build_wide_editor(&ctx, look, menu_layer)
    };
    let footer = layout_footer(look);

    let mut out = vec![preview, body];
    if let Some(msg) = state.visible_status_banner() {
        out.push(inline_status_banner(look, msg));
    }
    out.push(footer);
    Some(out)
}

fn build_wide_editor(ctx: &EditorContext<'_>, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let col_gap = if ctx.content_width < 680.0 {
        10.0
    } else {
        20.0
    };
    let zones_col = col()
        .key("bar-zones-column")
        .min_w(150.0)
        .max_w(190.0)
        .grow(0.2)
        .gap(8.0)
        .child(column_heading(look, "ZONES"))
        .child(zones_list(ctx, look, false));

    let list_col = col()
        .key("bar-widgets-column")
        .min_w(200.0)
        .max_w(240.0)
        .grow(0.3)
        .gap(8.0)
        .child(active_zone_header(ctx, look, menu_layer))
        .child(active_widget_list(ctx, look, menu_layer));

    let editor_col = col()
        .key("bar-selected-column")
        .min_w(196.0)
        .grow(1.0)
        .gap(8.0)
        .child(column_heading(look, "SELECTED WIDGET"))
        .child(build_editor_panel(ctx, look, menu_layer));

    let columns = row()
        .key("bar-layout-columns")
        .w_full()
        .min_w(0.0)
        .gap(col_gap)
        .items_start()
        .child(zones_col)
        .child(list_col)
        .child(editor_col);

    if ctx.content_width >= INLINE_SCHEMA_MIN_CONTENT_WIDTH {
        return columns;
    }
    let Some((_, widget_id)) = ctx.selected_widget.as_ref() else {
        return columns;
    };
    let ext = ctx.state.extensions.iter().find(|e| e.id == *widget_id);
    let ext_label = ctx.state.bar_widget_label(widget_id);
    let target = WidgetTarget {
        widget_id,
        ext_label: &ext_label,
        ext,
    };
    col()
        .key("bar-layout-wide-body")
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .child(columns)
        .child(detached_settings_card(ctx.state, look, &target, menu_layer))
}

fn build_compact_editor(
    ctx: &EditorContext<'_>,
    look: &KylverLook,
    menu_layer: &mut Vec<El>,
) -> El {
    col()
        .key("bar-layout-compact")
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(column_heading(look, "ZONES"))
                .child(zones_list(ctx, look, true)),
        )
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(active_zone_header(ctx, look, menu_layer))
                .child(active_widget_list(ctx, look, menu_layer)),
        )
}

fn column_heading(look: &KylverLook, title: impl Into<String>) -> El {
    row().min_h(32.0).px(2.0).items_center().min_w(0.0).child(
        text(title.into())
            .font(section_heading_font(look))
            .color(look.kit.c.text_muted)
            .truncate(),
    )
}

fn zones_list(ctx: &EditorContext<'_>, look: &KylverLook, compact: bool) -> El {
    if !compact {
        return col()
            .key("bar-zones-list")
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .children(
                BarZone::ALL
                    .into_iter()
                    .map(|zone| zone_selector_item(ctx, look, zone, false)),
            );
    }

    if ctx.content_width >= 560.0 {
        return compact_zones_row(ctx, look, &BarZone::ALL).key("bar-zones-list");
    }

    // Balance five zones into 3 + 2 equal-width rows so the last zone is never orphaned.
    col()
        .key("bar-zones-list")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(compact_zones_row(ctx, look, &BarZone::ALL[..3]))
        .child(compact_zones_row(ctx, look, &BarZone::ALL[3..]))
}

fn compact_zones_row(ctx: &EditorContext<'_>, look: &KylverLook, zones: &[BarZone]) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .children(zones.iter().map(|&zone| {
            zone_selector_item(ctx, look, zone, true)
                .grow(1.0)
                .min_w(0.0)
        }))
}

struct ZoneItemStyle {
    fill: Color,
    border: Color,
    border_w: f32,
    ink: Color,
    count_ink: Color,
}

fn zone_item_style(
    look: &KylverLook,
    is_selected: bool,
    is_drop_zone: bool,
    compact: bool,
) -> ZoneItemStyle {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, border_w) = if is_drop_zone {
        (kit.alpha(c.bg_accent, 0.14), look.border_accent, 1.5)
    } else if is_selected {
        (kit.alpha(c.bg_accent, 0.16), Color::TRANSPARENT, 0.0)
    } else if compact {
        (card_surface(look), panel_border(look), 1.0)
    } else {
        (Color::TRANSPARENT, Color::TRANSPARENT, 0.0)
    };
    let emphasized = is_selected || is_drop_zone;
    let ink = if emphasized {
        readable_accent_ink(look, c.bg_base, fill, c.text_accent)
    } else {
        c.text_base
    };
    let count_ink = if emphasized { ink } else { c.text_muted };
    ZoneItemStyle {
        fill,
        border,
        border_w,
        ink,
        count_ink,
    }
}

fn zone_selector_item(
    ctx: &EditorContext<'_>,
    look: &KylverLook,
    zone: BarZone,
    compact: bool,
) -> El {
    let c = &look.kit.c;
    let count = ctx.layout.zone(zone).len();
    let is_selected = zone == ctx.active_zone;
    let is_drop_zone = ctx.target_zone == Some(zone) && ctx.dragging;
    let style = zone_item_style(look, is_selected, is_drop_zone, compact);
    let hover = if is_selected {
        look.kit.alpha(c.bg_accent, 0.22)
    } else {
        c.hover
    };
    let count_word = if count == 1 { "widget" } else { "widgets" };

    let mut item = row()
        .key(format!("bar-zone-card-{}", zone.key()))
        .role("button")
        .label(format!("{} zone, {count} {count_word}", zone.label()))
        .checked(is_selected)
        .min_h(if compact { 34.0 } else { 40.0 })
        .px(12.0)
        .py(6.0)
        .gap(10.0)
        .items_center()
        .justify_between()
        .radius(look.round(6.0))
        .fill(style.fill)
        .border(style.border_w, style.border)
        .hover(hover)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            if !s.record_bar_zone_rect(zone, rect) {
                tx.live_only();
            }
        })
        .on_press(move |s: &mut SettingsState| s.select_bar_zone(zone))
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_zone_key(s, zone, ev, tx)
        })
        .child(zone_item_label(look, zone.label(), is_selected, style.ink))
        .child(zone_item_count(look, count, is_selected, style.count_ink));

    if !compact {
        item = item.w_full().min_w(0.0);
        if is_selected {
            item = item.child(selected_rail_bar(look));
        }
    }
    item
}

fn zone_item_label(look: &KylverLook, label: &str, selected: bool, color: Color) -> El {
    let font = if selected {
        row_title_font(look)
    } else {
        body_font(look)
    };
    text(label.to_owned())
        .font(font)
        .color(color)
        .truncate()
        .a11y_hidden()
}

fn zone_item_count(look: &KylverLook, count: usize, selected: bool, color: Color) -> El {
    let font = if selected {
        row_title_font(look)
    } else {
        row_desc_font(look)
    };
    text(count.to_string())
        .font(font)
        .color(color)
        .a11y_hidden()
}

fn selected_rail_bar(look: &KylverLook) -> El {
    el().pin(Some(0.0), Some(0.0), None, Some(0.0))
        .w(3.0)
        .radius(look.round(1.5))
        .fill(look.kit.c.bg_accent)
        .a11y_hidden()
}

fn handle_zone_key(s: &mut SettingsState, zone: BarZone, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Up => {
            if let Some(next_zone) = s.step_selected_bar_zone(-1) {
                tx.focus(format!("bar-zone-card-{}", next_zone.key()), true);
            }
            true
        }
        Key::Down => {
            if let Some(next_zone) = s.step_selected_bar_zone(1) {
                tx.focus(format!("bar-zone-card-{}", next_zone.key()), true);
            }
            true
        }
        Key::Right | Key::Enter => {
            let layout = s.effective_bar_layout();
            if let Some(first_id) = s
                .bar_widget_drag
                .selected_widget_id
                .as_deref()
                .filter(|id| layout.zone(zone).iter().any(|w| w == id))
                .or_else(|| layout.zone(zone).first().map(String::as_str))
            {
                tx.focus(format!("bar-widget-drag-{first_id}"), true);
            } else {
                tx.focus(
                    format!("settings-choice-bar-zone-add-{}-toggle", zone.key()),
                    true,
                );
            }
            true
        }
        _ => false,
    }
}

fn active_zone_header(ctx: &EditorContext<'_>, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let entries = ctx.layout.zone(ctx.active_zone);
    let heading = if !ctx.compact && ctx.content_width < 620.0 {
        format!(
            "{} \u{00B7} {}",
            ctx.active_zone.label().to_ascii_uppercase(),
            entries.len()
        )
    } else {
        let count_word = if entries.len() == 1 {
            "WIDGET"
        } else {
            "WIDGETS"
        };
        format!(
            "{} \u{00B7} {} {count_word}",
            ctx.active_zone.label().to_ascii_uppercase(),
            entries.len()
        )
    };
    row()
        .key(format!("bar-zone-header-{}", ctx.active_zone.key()))
        .w_full()
        .min_w(0.0)
        .h(32.0)
        .gap(6.0)
        .justify_between()
        .items_center()
        .child(column_heading(look, heading).shrink().min_w(0.0))
        .child(add_widget_control(ctx, look, menu_layer))
}

fn add_widget_control(ctx: &EditorContext<'_>, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let zone = ctx.active_zone;
    let zone_label = zone.label();
    let zone_key = zone.key();
    let add_options: Vec<ChoiceOption> = ctx
        .installed_widgets
        .iter()
        .filter(|(ext_id, _)| ctx.layout.contains(ext_id).is_none())
        .map(|(ext_id, ext_name)| {
            let target_id = ext_id.clone();
            ChoiceOption::new(format!("{ext_name} ({ext_id})"), false, move |s, tx| {
                if s.add_widget_to_zone(zone, &target_id) {
                    tx.focus(MOVE_ZONE_TOGGLE_KEY, true);
                }
            })
        })
        .collect();

    if ctx.installed_widgets.is_empty() {
        return badge_pill(look, "No bar widgets", BadgeTone::Muted);
    }
    if add_options.is_empty() {
        return badge_pill(look, "All placed", BadgeTone::Muted);
    }
    compact_add_widget_menu(
        ctx.state,
        look,
        AddWidgetMenuSpec {
            id: format!("bar-zone-add-{zone_key}"),
            title: format!("Add widget to {zone_label}"),
            options: add_options,
        },
        menu_layer,
    )
}

struct AddWidgetMenuSpec {
    id: String,
    title: String,
    options: Vec<ChoiceOption>,
}

fn compact_add_widget_menu(
    state: &SettingsState,
    look: &KylverLook,
    spec: AddWidgetMenuSpec,
    menu_layer: &mut Vec<El>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let is_open = state.open_choice.as_deref() == Some(spec.id.as_str());
    let toggle_key = format!("settings-choice-{}-toggle", spec.id);
    let (fill, border, ink) = if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };
    let id_toggle = spec.id.clone();
    let toggle = row()
        .key(toggle_key.clone())
        .role("button")
        .label(spec.title.clone())
        .checked(is_open)
        .min_h(30.0)
        .px(10.0)
        .py(5.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .hover(c.hover)
        .press(look.fill.highlight)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.close_font_pickers();
            s.startup_app_picker.close();
            s.open_choice = if s.open_choice.as_deref() == Some(id_toggle.as_str()) {
                None
            } else {
                Some(id_toggle.clone())
            };
        })
        .child(look.icon_el(IconName::Plus, 13.0, ink))
        .child(
            text("Add widget")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        );

    if is_open {
        let mut hidden_menu = Vec::new();
        let _ = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Owned(spec.id),
                title: Cow::Owned(spec.title),
                current: "+ Add widget".to_owned(),
                disabled: false,
                options: spec.options,
            },
            &mut hidden_menu,
        );
        menu_layer.extend(hidden_menu);
    }

    toggle
}

fn active_widget_list(ctx: &EditorContext<'_>, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let zone = ctx.active_zone;
    let entries = ctx.layout.zone(zone);
    let divider = panel_border(look);
    let is_drop_zone = ctx.target_slot.is_some();
    let border_color = if is_drop_zone {
        look.border_accent
    } else {
        divider
    };

    let mut card = col()
        .key("bar-zone-active-list")
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border_color)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            if !s.record_bar_active_list_rect(zone, rect) {
                tx.live_only();
            }
        });

    if entries.is_empty() {
        return card.child(empty_zone_drop_row(look, zone, ctx.dragging, is_drop_zone));
    }

    let active_drag = ctx.state.bar_widget_drag.active.as_ref();
    let selected_id = ctx.selected_widget.as_ref().map(|(_, id)| id.as_str());
    for (idx, widget_id) in entries.iter().enumerate() {
        let ext = ctx.state.extensions.iter().find(|e| e.id == *widget_id);
        let ext_label = ctx.state.bar_widget_label(widget_id);
        let selected = selected_id == Some(widget_id.as_str());
        let is_this_dragging =
            ctx.dragging && active_drag.is_some_and(|a| a.widget_id == *widget_id);

        let row_el = widget_row(
            look,
            WidgetRowSpec {
                zone,
                idx,
                widget_id,
                ext_label: &ext_label,
                total: entries.len(),
                selected,
                is_this_dragging,
                is_any_dragging: ctx.dragging,
                target_slot: ctx.target_slot,
            },
        );
        card = card.child(wrap_list_row(row_el, idx, divider));

        if ctx.compact && selected {
            card = card.child(inline_selected_editor(
                ctx,
                look,
                (zone, idx, entries.len(), widget_id, ext, &ext_label),
                menu_layer,
            ));
        }
    }

    card
}

fn inline_selected_editor<'a>(
    ctx: &EditorContext<'_>,
    look: &KylverLook,
    (zone, idx, total, widget_id, ext, ext_label): (
        BarZone,
        usize,
        usize,
        &'a str,
        Option<&'a crate::host::ExtensionSettingsDescriptor>,
        &'a str,
    ),
    menu_layer: &mut Vec<El>,
) -> El {
    let placement = if ctx.content_width >= 600.0 {
        PlacementLayout::Horizontal
    } else {
        PlacementLayout::StackedRows
    };
    selected_widget_editor(
        ctx.state,
        look,
        SelectedEditorSpec {
            zone,
            idx,
            total,
            widget_id,
            ext_label,
            ext,
            inline: true,
            include_settings: true,
            placement,
        },
        menu_layer,
    )
}

fn wrap_list_row(item: El, idx: usize, divider: Color) -> El {
    let row_key = item.key_ref().map(|k| format!("card-row-{k}"));
    let mut slot = col().w_full().min_w(0.0);
    if idx > 0 {
        slot = slot.border_sides([1.0, 0.0, 0.0, 0.0], divider);
    }
    if let Some(key) = row_key {
        slot = slot.key(key);
    }
    slot.child(item)
}

fn build_editor_panel(ctx: &EditorContext<'_>, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let zone = ctx.active_zone;
    let total = ctx.layout.zone(zone).len();
    let Some((idx, widget_id)) = ctx.selected_widget.as_ref() else {
        return empty_selected_editor(look, zone);
    };
    let ext = ctx.state.extensions.iter().find(|e| e.id == *widget_id);
    let ext_label = ctx.state.bar_widget_label(widget_id);
    let placement = if ctx.content_width >= 960.0 {
        PlacementLayout::Horizontal
    } else if ctx.content_width >= 760.0 {
        PlacementLayout::StackedRows
    } else {
        PlacementLayout::StackedButtons
    };
    selected_widget_editor(
        ctx.state,
        look,
        SelectedEditorSpec {
            zone,
            idx: *idx,
            total,
            widget_id,
            ext_label: &ext_label,
            ext,
            inline: false,
            include_settings: ctx.content_width >= INLINE_SCHEMA_MIN_CONTENT_WIDTH,
            placement,
        },
        menu_layer,
    )
}

fn inline_status_banner(look: &KylverLook, message: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = kit.alpha(c.bg_accent, 0.12);
    let ink = readable_accent_ink(look, c.bg_base, fill, c.text_accent);
    row()
        .key("bar-layout-status")
        .role("status")
        .w_full()
        .min_w(0.0)
        .mt(12.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, kit.alpha(c.bg_accent, 0.45))
        .child(look.icon_el(IconName::Info, 14.0, ink))
        .child(
            text(message.to_owned())
                .font(row_desc_font(look))
                .color(ink)
                .wrap(),
        )
}

fn layout_footer(look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let hints = row()
        .gap(16.0)
        .items_center()
        .flex_wrap()
        .child(key_hint(look, "\u{2191} \u{2193}", "Select widget"))
        .child(key_hint(look, "Enter", "Edit"));

    let reset_btn = row()
        .key("bar-layout-reset")
        .role("button")
        .label("Reset widget layout")
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(7.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState| s.reset_defaults(Some("bar_layout")))
        .child(look.icon_el(IconName::RotateCcw, 14.0, c.text_base))
        .child(
            text("Reset widget layout")
                .font(small_medium_font(look))
                .color(c.text_base)
                .a11y_hidden(),
        );

    row()
        .key("bar-layout-footer")
        .w_full()
        .min_w(0.0)
        .mt(16.0)
        .pt(12.0)
        .pb(4.0)
        .gap(12.0)
        .flex_wrap()
        .justify_between()
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
        .child(hints)
        .child(reset_btn)
}

fn key_hint(look: &KylverLook, chord: &str, action: &str) -> El {
    let c = &look.kit.c;
    row()
        .gap(6.0)
        .items_center()
        .child(
            row()
                .px(6.0)
                .py(2.0)
                .center()
                .radius(look.round(4.0))
                .fill(look.fill.muted)
                .border(1.0, control_border(look))
                .child(
                    text(chord.to_owned())
                        .font(row_desc_font(look))
                        .color(c.text_base),
                ),
        )
        .child(
            text(action.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted),
        )
}

fn empty_zone_drop_row(
    look: &KylverLook,
    zone: BarZone,
    is_any_dragging: bool,
    is_drop_zone: bool,
) -> El {
    let zone_label = zone.label();
    let zone_key = zone.key();
    let kit = &look.kit;
    let c = &kit.c;

    let slot = |key: String| row().key(key).w_full().h(56.0).px(18.0).items_center();
    let prompt = || {
        row()
            .w_full()
            .h(36.0)
            .px(12.0)
            .gap(8.0)
            .items_center()
            .radius(look.round(8.0))
    };
    if is_drop_zone {
        let fill = kit.alpha(c.bg_accent, 0.14);
        let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);
        return slot(format!("bar-zone-empty-drop-{zone_key}")).child(
            prompt()
                .fill(fill)
                .border(1.5, look.border_accent)
                .child(look.icon_el(IconName::Plus, 14.0, ink))
                .child(
                    text(format!("Drop here to place in {zone_label}"))
                        .font(small_medium_font(look))
                        .color(ink),
                ),
        );
    }

    if is_any_dragging {
        return slot(format!("bar-zone-empty-ready-{zone_key}")).child(
            prompt()
                .fill(kit.alpha(c.bg_accent, 0.04))
                .border(1.0, kit.alpha(look.border_accent, 0.45))
                .child(
                    text(format!("Drop a widget here to place in {zone_label}"))
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
        );
    }

    slot(format!("bar-zone-empty-{zone_key}")).child(
        text("No widgets placed in this zone.")
            .font(row_desc_font(look))
            .color(c.text_muted),
    )
}

pub(super) fn drag_ghost_overlay(look: &KylverLook, active: &ActiveBarWidgetDrag) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let ghost_w = active.ghost_width.clamp(GHOST_MIN_WIDTH, GHOST_MAX_WIDTH);
    let ghost_x = (active.pointer_window[0] - active.grab_offset[0]).max(8.0);
    let ghost_y = (active.pointer_window[1] - active.grab_offset[1]).max(8.0);

    let (status_label, status_tone) = if active.is_effective_drop()
        && let Some(target) = active.drop_target
    {
        if target.zone == active.source_zone {
            ("Reorder".to_owned(), BadgeTone::Accent)
        } else {
            (
                format!("\u{2192} {}", target.zone.label()),
                BadgeTone::Accent,
            )
        }
    } else if active.drop_target.is_some() {
        ("Same slot".to_owned(), BadgeTone::Muted)
    } else {
        ("Cancel".to_owned(), BadgeTone::Muted)
    };

    row()
        .key("bar-widget-drag-ghost")
        .absolute(ghost_x, ghost_y)
        .w(ghost_w)
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.transparency.opaque(c.surface_raised))
        .border(1.5, look.border_accent)
        .shadow(6.0, 16.0, kit.alpha(c.bg_base, 0.65))
        .layer_opacity(0.94)
        .a11y_hidden()
        .child(look.icon_el(IconName::GripVertical, 15.0, c.icon_accent))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(active.widget_label.clone())
                        .font(body_font(look))
                        .color(c.text_base)
                        .truncate(),
                )
                .child(
                    text(active.widget_id.clone())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate(),
                ),
        )
        .child(badge_pill(look, status_label, status_tone))
}
