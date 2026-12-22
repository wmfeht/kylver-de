// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BarLayoutConfig, BarZone};
use rune::{Color, El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, action_button, badge_pill, body_font, card_surface,
    choice_menu, panel_border, readable_accent_ink, row_desc_font, row_title_font,
    small_medium_font,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

use super::{ActiveBarWidgetDrag, zone_visible_for_query};

mod widget;

const GHOST_MIN_WIDTH: f32 = 220.0;
const GHOST_MAX_WIDTH: f32 = 360.0;

struct ZoneView<'a> {
    state: &'a SettingsState,
    layout: &'a BarLayoutConfig,
    installed_widgets: &'a [(String, String)],
    zone: BarZone,
    target_slot: Option<usize>,
    dragging: bool,
}

pub(super) fn zone_builder_sections(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let layout = state.effective_bar_layout();
    let active_drag = state.bar_widget_drag.active.as_ref();
    let is_any_dragging = active_drag.is_some_and(|a| a.dragging);
    let effective_target =
        active_drag.and_then(|a| a.is_effective_drop().then_some(a.drop_target?));

    let installed_widgets: Vec<(String, String)> = state
        .extensions
        .iter()
        .filter(|ext| ext.is_bar_widget)
        .map(|ext| (ext.id.clone(), ext.name.clone()))
        .collect();

    let mut cards = Vec::new();

    for zone in BarZone::ALL {
        let entries = layout.zone(zone);
        if !zone_visible_for_query(zone, entries, query) {
            continue;
        }

        let target_slot_in_zone = effective_target.and_then(|t| (t.zone == zone).then_some(t.slot));
        let view = ZoneView {
            state,
            layout: &layout,
            installed_widgets: &installed_widgets,
            zone,
            target_slot: target_slot_in_zone,
            dragging: is_any_dragging,
        };
        cards.push(view.card(menu_layer));
    }
    if !cards.is_empty() {
        let reset_row = row()
            .key("bar-layout-reset-row")
            .w_full()
            .pt(4.0)
            .justify_end()
            .child(action_button(
                look,
                "bar-layout-reset".to_owned(),
                "Reset Widget Layout",
                Some(IconName::Refresh),
                false,
                false,
                |s, _| s.reset_defaults(Some("bar_layout")),
            ));
        cards.push(reset_row);
    }

    cards
}

impl ZoneView<'_> {
    fn card(&self, menu_layer: &mut Vec<El>) -> El {
        let look = &self.state.look;
        let zone = self.zone;
        let zone_key = zone.key();
        let entries = self.layout.zone(zone);
        let is_drop_zone = self.target_slot.is_some();
        let mut zone_rows = vec![self.header(self.add_control(menu_layer))];
        if entries.is_empty() {
            zone_rows.push(empty_zone_drop_row(look, zone, self.dragging, is_drop_zone));
        } else {
            for (idx, widget_id) in entries.iter().enumerate() {
                zone_rows.push(self.widget(idx, widget_id, menu_layer));
            }
        }
        let card = bar_zone_card(look, zone, is_drop_zone, zone_rows);
        col()
            .key(format!("bar-zone-slot-{zone_key}"))
            .w_full()
            .pb(12.0)
            .child(card)
    }

    fn add_control(&self, menu_layer: &mut Vec<El>) -> El {
        let state = self.state;
        let look = &state.look;
        let zone = self.zone;
        let layout = self.layout;
        let installed_widgets = self.installed_widgets;
        let zone_label = zone.label();
        let zone_key = zone.key();
        let add_options: Vec<ChoiceOption> = installed_widgets
            .iter()
            .filter(|(ext_id, _)| layout.contains(ext_id).is_none())
            .map(|(ext_id, ext_name)| {
                let target_id = ext_id.clone();
                ChoiceOption::new(format!("{ext_name} ({ext_id})"), false, move |s, _| {
                    let _ = s.add_widget_to_zone(zone, &target_id);
                })
            })
            .collect();

        if installed_widgets.is_empty() {
            badge_pill(look, "No bar widgets", BadgeTone::Muted)
        } else if add_options.is_empty() {
            badge_pill(look, "All placed", BadgeTone::Muted)
        } else {
            choice_menu(
                state,
                look,
                ChoiceSpec {
                    id: Cow::Owned(format!("bar-zone-add-{zone_key}")),
                    title: Cow::Owned(format!("Add widget to {zone_label}")),
                    current: "+ Add widget".to_owned(),
                    disabled: false,
                    options: add_options,
                },
                menu_layer,
            )
        }
    }

    fn header(&self, add_control: El) -> El {
        let look = &self.state.look;
        let zone = self.zone;
        let entries = self.layout.zone(zone);
        let is_drop_zone = self.target_slot.is_some();
        let kit = &look.kit;
        let c = &kit.c;
        let zone_label = zone.label();
        let zone_key = zone.key();
        let count_text = if entries.len() == 1 {
            "1 widget".to_owned()
        } else {
            format!("{} widgets", entries.len())
        };

        let header_fill = if is_drop_zone {
            kit.alpha(c.bg_accent, 0.08)
        } else {
            Color::TRANSPARENT
        };
        row()
            .key(format!("bar-zone-header-{zone_key}"))
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(look.space.md)
            .items_center()
            .fill(header_fill)
            .child(
                row()
                    .grow(1.0)
                    .gap(look.space.sm)
                    .items_center()
                    .child(
                        text(zone_label.to_owned())
                            .font(row_title_font(look))
                            .color(if is_drop_zone {
                                readable_accent_ink(
                                    look,
                                    card_surface(look),
                                    header_fill,
                                    c.text_accent,
                                )
                            } else {
                                c.text_base
                            }),
                    )
                    .child(badge_pill(
                        look,
                        count_text,
                        if is_drop_zone {
                            BadgeTone::Accent
                        } else {
                            BadgeTone::Muted
                        },
                    )),
            )
            .child(add_control)
    }
}

fn bar_zone_card(look: &KylverLook, zone: BarZone, is_drop_zone: bool, rows: Vec<El>) -> El {
    let divider = panel_border(look);
    let border_color = if is_drop_zone {
        look.border_accent
    } else {
        divider
    };
    let mut card = col()
        .key(format!("bar-zone-card-{}", zone.key()))
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border_color)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            if !s.record_bar_zone_rect(zone, rect) {
                tx.live_only();
            }
        });
    if is_drop_zone {
        card = card.outline(2.0, -2.0, look.border_accent);
    }

    for (idx, item) in rows.into_iter().enumerate() {
        card = card.child(wrap_zone_row(item, idx, divider));
    }

    card
}

fn wrap_zone_row(item: El, idx: usize, divider: Color) -> El {
    let row_key = item.key_ref().map(|k| format!("card-row-{k}"));
    if idx > 0 {
        let mut slot = col()
            .w_full()
            .min_w(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], divider);
        if let Some(key) = row_key {
            slot = slot.key(key);
        }
        slot.child(item)
    } else if let Some(key) = row_key {
        col().key(key).w_full().min_w(0.0).child(item)
    } else {
        item
    }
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

    // Keep an identical 56px height across idle, dragging, and hovered drop-target states so
    // starting or moving a drag never shifts lower zone cards underneath the pointer.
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
