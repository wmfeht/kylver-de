// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::BarZone;
use rune::{Color, Cursor, Drag, El, Key, KeyEvent, Phase, Tx, el, row, text};

use crate::controls::{body_font, card_surface, readable_accent_ink, row_title_font};
use crate::state::SettingsState;

use super::super::preview::widget_icon;
use super::editor::MOVE_ZONE_TOGGLE_KEY;

pub(super) struct WidgetRowSpec<'a> {
    pub zone: BarZone,
    pub idx: usize,
    pub widget_id: &'a str,
    pub ext_label: &'a str,
    pub total: usize,
    pub selected: bool,
    pub is_this_dragging: bool,
    pub is_any_dragging: bool,
    pub target_slot: Option<usize>,
}

pub(super) fn widget_row(look: &KylverLook, spec: WidgetRowSpec<'_>) -> El {
    let zone = spec.zone;
    let id_layout = spec.widget_id.to_owned();
    let fill = row_fill(look, spec.selected, spec.is_this_dragging);

    let mut item_row = row()
        .key(format!(
            "bar-zone-{}-item-{}-{}",
            zone.key(),
            spec.idx,
            spec.widget_id
        ))
        .w_full()
        .min_w(0.0)
        .pr(6.0)
        .gap(2.0)
        .items_center()
        .fill(fill)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            if !s.record_bar_widget_row_rect(zone, &id_layout, rect) {
                tx.live_only();
            }
        })
        .child(row_drag_handle(look, &spec, fill))
        .child(row_remove_button(look, &spec, fill));

    decorate_widget_row(look, &spec, &mut item_row);
    item_row
}

fn row_fill(look: &KylverLook, selected: bool, is_this_dragging: bool) -> Color {
    let kit = &look.kit;
    if is_this_dragging {
        kit.alpha(kit.c.bg_accent, 0.08)
    } else if selected {
        kit.alpha(kit.c.bg_accent, 0.16)
    } else {
        Color::TRANSPARENT
    }
}

fn decorate_widget_row(look: &KylverLook, spec: &WidgetRowSpec<'_>, item_row: &mut El) {
    let current = std::mem::replace(item_row, el());
    let mut updated = current;
    if spec.selected {
        updated = updated.child(
            el().pin(Some(0.0), Some(0.0), None, Some(0.0))
                .w(3.0)
                .fill(look.kit.c.bg_accent)
                .a11y_hidden(),
        );
    }
    if spec.is_this_dragging {
        updated = updated.layer_opacity(0.45);
    }
    if spec.target_slot == Some(spec.idx) {
        updated = updated.child(drop_insertion_indicator(look, true));
    }
    if spec.idx + 1 == spec.total && spec.target_slot == Some(spec.total) {
        updated = updated.child(drop_insertion_indicator(look, false));
    }
    *item_row = updated;
}

fn row_drag_handle(look: &KylverLook, spec: &WidgetRowSpec<'_>, bg_fill: Color) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let zone = spec.zone;
    let highlighted = spec.selected || spec.is_this_dragging;
    let ink = if highlighted {
        readable_accent_ink(look, card_surface(look), bg_fill, c.text_accent)
    } else {
        c.text_base
    };
    let grip_ink = if highlighted { ink } else { c.text_muted };
    let source = DragSource {
        zone,
        idx: spec.idx,
        id: spec.widget_id.to_owned(),
        label: spec.ext_label.to_owned(),
    };
    let id_press = spec.widget_id.to_owned();
    let label_text = format!(
        "{}{}. Press Enter to edit or drag to reorder.",
        spec.ext_label,
        if spec.selected { ", selected" } else { "" }
    );

    row()
        .key(format!("bar-widget-drag-{}", spec.widget_id))
        .role("button")
        .label(label_text)
        .checked(spec.selected)
        .grow(1.0)
        .min_w(0.0)
        .min_h(44.0)
        .pl(10.0)
        .pr(4.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(drag_cursor(spec.is_this_dragging))
        .hover(drag_hover_fill(look, spec.is_any_dragging, spec.selected))
        .on_press(move |s: &mut SettingsState| {
            let _ = s.select_bar_widget(&id_press);
        })
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_widget_row_key(s, zone, ev, tx)
        })
        .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| source.handle(s, d, tx))
        .child(row_grip(look, spec.widget_id, grip_ink))
        .child(row_icon(look, spec.widget_id, ink))
        .child(row_title(look, spec.ext_label, spec.selected, ink))
}

fn row_remove_button(look: &KylverLook, spec: &WidgetRowSpec<'_>, bg_fill: Color) -> El {
    let c = &look.kit.c;
    let zone = spec.zone;
    let widget_id = spec.widget_id.to_owned();
    let icon_ink = if spec.selected || spec.is_this_dragging {
        readable_accent_ink(look, card_surface(look), bg_fill, c.text_accent)
    } else {
        c.text_muted
    };
    row()
        .key(format!("bar-widget-remove-{}", spec.widget_id))
        .role("button")
        .label(format!("Remove {} from bar", spec.ext_label))
        .size(26.0, 26.0)
        .shrink()
        .center()
        .radius(look.round(6.0))
        .hover(c.danger.bg)
        .press(look.kit.alpha(c.danger.border, 0.35))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            let _ = s.remove_widget_from_zone_with_focus(zone, &widget_id, tx);
        })
        .child(look.icon_el(IconName::Trash, 13.0, icon_ink))
}

const fn drag_cursor(is_this_dragging: bool) -> Cursor {
    if is_this_dragging {
        Cursor::Grabbing
    } else {
        Cursor::Grab
    }
}

fn drag_hover_fill(look: &KylverLook, is_any_dragging: bool, selected: bool) -> Color {
    if is_any_dragging {
        Color::TRANSPARENT
    } else if selected {
        look.kit.alpha(look.kit.c.bg_accent, 0.22)
    } else {
        look.kit.c.hover
    }
}

fn row_grip(look: &KylverLook, widget_id: &str, ink: Color) -> El {
    el().key(format!("bar-widget-grip-{widget_id}"))
        .size(16.0, 20.0)
        .center()
        .a11y_hidden()
        .child(look.icon_el(IconName::GripVertical, 14.0, ink))
}

fn row_icon(look: &KylverLook, widget_id: &str, ink: Color) -> El {
    el().size(18.0, 18.0)
        .center()
        .a11y_hidden()
        .child(look.icon_el(widget_icon(widget_id), 15.0, ink))
}

fn row_title(look: &KylverLook, ext_label: &str, selected: bool, ink: Color) -> El {
    text(ext_label.to_owned())
        .font(if selected {
            row_title_font(look)
        } else {
            body_font(look)
        })
        .color(ink)
        .grow(1.0)
        .min_w(0.0)
        .truncate()
        .a11y_hidden()
}

fn handle_widget_row_key(s: &mut SettingsState, zone: BarZone, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Up => {
            if let Some(next_id) = s.step_selected_bar_widget(zone, -1) {
                tx.focus(format!("bar-widget-drag-{next_id}"), true);
            }
            true
        }
        Key::Down => {
            if let Some(next_id) = s.step_selected_bar_widget(zone, 1) {
                tx.focus(format!("bar-widget-drag-{next_id}"), true);
            }
            true
        }
        Key::Left => {
            tx.focus(format!("bar-zone-card-{}", zone.key()), true);
            true
        }
        Key::Enter | Key::Right => {
            tx.focus(MOVE_ZONE_TOGGLE_KEY, true);
            true
        }
        _ => false,
    }
}

struct DragSource {
    zone: BarZone,
    idx: usize,
    id: String,
    label: String,
}

impl DragSource {
    fn handle(&self, s: &mut SettingsState, d: &mut Drag, tx: &mut Tx) {
        match d.phase {
            Phase::Down => {
                let _ = s.select_bar_widget(&self.id);
                let grab_offset = [d.start_x.clamp(12.0, 120.0), d.start_y.clamp(8.0, 28.0)];
                let row_w = s
                    .bar_widget_drag
                    .row_rect(self.zone, &self.id)
                    .map_or(d.w + 48.0, |r| r[2] * 0.65);
                s.begin_bar_widget_drag(
                    self.zone,
                    self.idx,
                    self.id.clone(),
                    self.label.clone(),
                    d.window_point(),
                    grab_offset,
                    row_w,
                );
            }
            Phase::Move => {
                if s.bar_widget_drag.active_widget_id() != Some(self.id.as_str()) {
                    tx.live_only();
                    return;
                }
                if !s.update_bar_widget_drag(d.window_point()) {
                    tx.live_only();
                }
            }
            Phase::Up => {
                if s.bar_widget_drag.active_widget_id() != Some(self.id.as_str()) {
                    tx.live_only();
                    return;
                }
                let _ = s.finish_bar_widget_drag(d.window_point(), d.cancelled());
            }
        }
    }
}

fn drop_insertion_indicator(look: &KylverLook, at_top: bool) -> El {
    let accent = look.kit.c.bg_accent;
    el().key(if at_top {
        "bar-drop-indicator-top"
    } else {
        "bar-drop-indicator-bottom"
    })
    .pin(
        Some(14.0),
        at_top.then_some(0.0),
        Some(14.0),
        (!at_top).then_some(0.0),
    )
    .h(3.0)
    .radius(look.round(1.5))
    .fill(accent)
    .a11y_hidden()
    .child(
        el().pin(Some(-3.0), Some(-2.0), None, None)
            .size(7.0, 7.0)
            .radius(look.round(3.5))
            .fill(accent)
            .a11y_hidden(),
    )
}
