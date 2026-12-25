// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::BarZone;
use rune::{Color, Cursor, Drag, El, Phase, Tx, col, el, row, text};

use crate::controls::{
    ChoiceOption, ChoiceSpec, body_font, choice_menu, icon_button, row_desc_font,
};
use crate::state::SettingsState;

use super::ZoneView;

impl ZoneView<'_> {
    pub(super) fn widget(&self, idx: usize, widget_id: &str, menu_layer: &mut Vec<El>) -> El {
        let state = self.state;
        let zone = self.zone;
        let total = self.layout.zone(zone).len();
        let is_any_dragging = self.dragging;
        let active_drag = state.bar_widget_drag.active.as_ref();
        let target_slot_in_zone = self.target_slot;
        let extension = state.extensions.iter().find(|e| e.id == widget_id);
        let ext_label = extension.map_or(widget_id, |e| e.name.as_str());
        let has_ext = extension.is_some();
        let is_this_dragging =
            is_any_dragging && active_drag.is_some_and(|a| a.widget_id == widget_id);

        WidgetRow {
            zone,
            idx,
            widget_id,
            ext_label,
            has_ext,
            total,
            is_this_dragging,
            is_any_dragging,
            target_slot: target_slot_in_zone,
        }
        .build(state, menu_layer)
    }
}

struct WidgetRow<'a> {
    zone: BarZone,
    idx: usize,
    widget_id: &'a str,
    ext_label: &'a str,
    has_ext: bool,
    total: usize,
    is_this_dragging: bool,
    is_any_dragging: bool,
    target_slot: Option<usize>,
}

impl WidgetRow<'_> {
    fn build(self, state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
        let look = &state.look;
        let kit = &look.kit;
        let c = &kit.c;
        let zone = self.zone;
        let zone_key = zone.key();
        let idx = self.idx;
        let widget_id = self.widget_id;
        let is_this_dragging = self.is_this_dragging;
        let move_picker = self.move_picker(state, menu_layer);
        let [up_btn, down_btn, settings_btn, remove_btn] = self.buttons(look);
        let drag_handle = self.drag_handle(look);
        let id_layout = widget_id.to_owned();
        let mut item_row = row()
            .key(format!("bar-zone-{zone_key}-item-{idx}-{widget_id}"))
            .w_full()
            .pl(12.0)
            .pr(18.0)
            .py(2.0)
            .gap(8.0)
            .items_center()
            .fill(if is_this_dragging {
                kit.alpha(c.bg_accent, 0.08)
            } else {
                Color::TRANSPARENT
            })
            .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
                if !s.record_bar_widget_row_rect(zone, &id_layout, rect) {
                    tx.live_only();
                }
            })
            .child(drag_handle)
            .child(move_picker)
            .child(up_btn)
            .child(down_btn)
            .child(settings_btn)
            .child(remove_btn);

        if is_this_dragging {
            item_row = item_row.layer_opacity(0.45);
        }
        if self.target_slot == Some(idx) {
            item_row = item_row.child(drop_insertion_indicator(look, true));
        }
        if idx + 1 == self.total && self.target_slot == Some(self.total) {
            item_row = item_row.child(drop_insertion_indicator(look, false));
        }

        item_row
    }

    fn move_picker(&self, state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
        let look = &state.look;
        let zone = self.zone;
        let zone_key = zone.key();
        let idx = self.idx;
        let widget_id = self.widget_id;
        let ext_label = self.ext_label;
        let move_options: Vec<ChoiceOption> = BarZone::ALL
            .into_iter()
            .filter(|&dest| dest != zone)
            .map(|dest| {
                let id_move = widget_id.to_owned();
                ChoiceOption::new(dest.label(), false, move |s, _| {
                    let _ = s.move_widget_to_zone(&id_move, dest);
                })
            })
            .collect();

        choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Owned(format!("bar-zone-move-{zone_key}-{idx}")),
                title: Cow::Owned(format!("Move {ext_label} to zone")),
                current: "Move\u{2026}".to_owned(),
                disabled: false,
                options: move_options,
            },
            menu_layer,
        )
    }

    fn buttons(&self, look: &KylverLook) -> [El; 4] {
        let zone = self.zone;
        let zone_key = zone.key();
        let idx = self.idx;
        let widget_id = self.widget_id;
        let ext_label = self.ext_label;
        let total = self.total;
        let has_ext = self.has_ext;
        let id_up = widget_id.to_owned();
        let up_btn = icon_button(
            look,
            format!("bar-zone-{zone_key}-{idx}-up"),
            format!("Move {ext_label} up"),
            IconName::ChevronUp,
            idx == 0,
            move |s, _| {
                let _ = s.move_widget_in_zone(zone, &id_up, -1);
            },
        );
        let id_down = widget_id.to_owned();
        let down_btn = icon_button(
            look,
            format!("bar-zone-{zone_key}-{idx}-down"),
            format!("Move {ext_label} down"),
            IconName::ChevronDown,
            idx + 1 >= total,
            move |s, _| {
                let _ = s.move_widget_in_zone(zone, &id_down, 1);
            },
        );
        let id_settings = widget_id.to_owned();
        let is_workspaces = widget_id == "kylver.workspaces";
        let settings_btn = icon_button(
            look,
            format!("bar-zone-{zone_key}-{idx}-settings"),
            if is_workspaces {
                "Configure Workspaces behavior".to_owned()
            } else {
                format!("Configure {ext_label}")
            },
            IconName::Settings,
            !is_workspaces && !has_ext,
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
        let remove_btn = icon_button(
            look,
            format!("bar-zone-{zone_key}-{idx}-remove"),
            format!("Remove {ext_label}"),
            IconName::Trash,
            false,
            move |s, _| {
                let _ = s.remove_widget_from_zone(zone, &id_remove);
            },
        );
        [up_btn, down_btn, settings_btn, remove_btn]
    }

    fn drag_handle(&self, look: &KylverLook) -> El {
        let c = &look.kit.c;
        let widget_id = self.widget_id;
        let ext_label = self.ext_label;
        let is_this_dragging = self.is_this_dragging;
        let is_any_dragging = self.is_any_dragging;
        let source = DragSource {
            zone: self.zone,
            idx: self.idx,
            id: widget_id.to_owned(),
            label: ext_label.to_owned(),
        };
        row()
            .key(format!("bar-widget-drag-{widget_id}"))
            .role("button")
            .label(format!(
                "Drag {ext_label} to reorder or move between bar zones"
            ))
            .grow(1.0)
            .min_w(0.0)
            .px(6.0)
            .py(10.0)
            .gap(10.0)
            .items_center()
            .radius(look.round(6.0))
            .cursor(if is_this_dragging {
                Cursor::Grabbing
            } else {
                Cursor::Grab
            })
            .hover(if is_any_dragging {
                Color::TRANSPARENT
            } else {
                c.hover
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                source.handle(s, d, tx)
            })
            .child(
                el().key(format!("bar-widget-grip-{widget_id}"))
                    .size(18.0, 22.0)
                    .center()
                    .a11y_hidden()
                    .child(look.icon_el(
                        IconName::GripVertical,
                        15.0,
                        if is_this_dragging {
                            c.icon_accent
                        } else {
                            c.text_muted
                        },
                    )),
            )
            .child(self.caption(look))
    }

    fn caption(&self, look: &KylverLook) -> El {
        let c = &look.kit.c;
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(2.0)
            .child(
                text(self.ext_label.to_owned())
                    .font(body_font(look))
                    .color(c.text_base)
                    .truncate(),
            )
            .child(
                text(self.widget_id.to_owned())
                    .font(row_desc_font(look))
                    .color(c.text_muted)
                    .truncate(),
            )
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
                let grab_offset = [d.start_x.clamp(12.0, 120.0), d.start_y.clamp(8.0, 28.0)];
                let row_w = s
                    .bar_widget_drag
                    .row_rect(self.zone, &self.id)
                    .map_or(d.w + 48.0, |r| r[2] * 0.55);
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
    .radius(1.5)
    .fill(accent)
    .a11y_hidden()
    .child(
        el().pin(Some(-3.0), Some(-2.0), None, None)
            .size(7.0, 7.0)
            .radius(3.5)
            .fill(accent)
            .a11y_hidden(),
    )
}
