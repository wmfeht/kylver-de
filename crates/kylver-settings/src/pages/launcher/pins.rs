// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{assign_pin_shortcut_slots, pin_slot_shortcut};
use rune::{
    Color, Cursor, Drag, El, Key, KeyEvent, Phase, TextEdit, Tx, col, el, row, text, text_input,
};

use super::drag::{self, ActivePinnedItemDrag};
use crate::controls::{
    BadgeTone, DISABLED_OPACITY, action_button, badge_pill, body_font, compact_font,
    control_border, group_card, mono_font, row_desc_font, row_title_font, section_heading_font,
};
use crate::host::PinnedItemSummary;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

pub const PIN_FILTER_EDIT_KEY: &str = "launcher-pin-filter";

pub(super) const PINNED_ITEMS_META: SearchMeta = SearchMeta::new(
    "launcher-pinned-items",
    "Pinned items",
    "Manage pinned items in pins.toml: pin, unpin, reorder, move, drag shortcuts and apps.",
    "pinned items pins.toml pin unpin reorder move drag shortcuts apps launcher",
);

pub(super) fn pinned_item_matches(item: &PinnedItemSummary, query: &SearchQuery) -> bool {
    let status = if item.available {
        ""
    } else {
        "unavailable unresolved"
    };
    let original = item.original_label.as_deref().unwrap_or("");
    query.matches_fields(&[&item.id, &item.label, original, status])
}

#[must_use]
pub fn pin_shortcut_slots(items: &[PinnedItemSummary]) -> Vec<Option<u8>> {
    assign_pin_shortcut_slots(items.iter().map(|item| item.available))
}

#[must_use]
pub fn pinned_move_bounds(items: &[PinnedItemSummary], idx: usize) -> (bool, bool) {
    let Some(item) = items.get(idx) else {
        return (false, false);
    };
    match item.folder_id.as_deref() {
        Some(fid) => {
            let can_up = idx > 0 && items[idx - 1].folder_id.as_deref() == Some(fid);
            let can_down =
                idx + 1 < items.len() && items[idx + 1].folder_id.as_deref() == Some(fid);
            (can_up, can_down)
        }
        None => (idx > 0, idx + 1 < items.len()),
    }
}

pub fn pin_move_up_key(id: &str) -> String {
    format!("launcher-pin-move-up-{id}")
}

pub fn pin_move_down_key(id: &str) -> String {
    format!("launcher-pin-move-down-{id}")
}

fn pin_filter_text(state: &SettingsState) -> &str {
    state
        .draft_edits
        .get(PIN_FILTER_EDIT_KEY)
        .map_or("", |ed| ed.text.as_str())
        .trim()
}

fn clear_pin_filter(state: &mut SettingsState, tx: &mut Tx) {
    if let Some(ed) = state.draft_edits.get_mut(PIN_FILTER_EDIT_KEY) {
        ed.clear();
    }
    tx.focus(PIN_FILTER_EDIT_KEY, true);
}

fn pin_filter_clear_button(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .key("launcher-pin-filter-clear")
        .role("button")
        .label("Clear pin filter")
        .size(24.0, 24.0)
        .center()
        .radius(look.round(5.0))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(clear_pin_filter)
        .child(look.icon_el(IconName::Close, 12.0, c.icon_muted))
}

fn pin_filter_field(state: &SettingsState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fallback = TextEdit::new("");
    let edit = state
        .draft_edits
        .get(PIN_FILTER_EDIT_KEY)
        .unwrap_or(&fallback);
    let input = text_input(edit, compact_font(look))
        .single_line()
        .key(PIN_FILTER_EDIT_KEY)
        .label("Filter pins")
        .placeholder("Filter pins", c.text_base)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| {
            s.draft_edits
                .entry(PIN_FILTER_EDIT_KEY.to_owned())
                .or_insert_with(|| TextEdit::new(""))
        })
        .on_input_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Escape && !pin_filter_text(s).is_empty() {
                clear_pin_filter(s, tx);
                return true;
            }
            false
        });

    let mut box_el = row()
        .key("launcher-pin-filter-box")
        .w(220.0)
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(look.icon_el(IconName::ListFilter, 14.0, c.icon_muted))
        .child(input);
    if !edit.text.is_empty() {
        box_el = box_el.child(pin_filter_clear_button(look));
    }
    box_el
}

pub(super) fn pinned_items_heading(state: &SettingsState, look: &KylverLook, first: bool) -> El {
    let c = &look.kit.c;
    row()
        .key("launcher-pins-header")
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
        .flex_wrap()
        .gaps(8.0, look.space.md)
        .items_center()
        .justify_between()
        .child(
            row()
                .gap(look.space.md)
                .items_center()
                .child(
                    text("PINNED ITEMS")
                        .font(section_heading_font(look))
                        .color(c.text_muted),
                )
                .child(
                    text("pins.toml")
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
        )
        .child(pin_filter_field(state, look))
}

pub(super) fn pinned_items_footer(look: &KylverLook) -> El {
    text("Shortcut numbers follow the full pin order, even when filtered.")
        .key("launcher-pins-footer")
        .font(row_desc_font(look))
        .color(look.kit.c.text_muted)
        .px(4.0)
        .pt(10.0)
        .wrap()
}

type MatchingPin<'a> = (usize, &'a PinnedItemSummary, Option<u8>);

fn matches_pin_filters(
    item: &PinnedItemSummary,
    global_generic: bool,
    global_query: &SearchQuery,
    pin_filter: &SearchQuery,
) -> bool {
    let matches_global = global_generic || pinned_item_matches(item, global_query);
    let matches_local = pin_filter.is_empty() || pinned_item_matches(item, pin_filter);
    matches_global && matches_local
}

fn filter_matching_pins<'a>(
    items: &'a [PinnedItemSummary],
    global_generic: bool,
    global_query: &SearchQuery,
    pin_filter: &SearchQuery,
) -> Vec<MatchingPin<'a>> {
    let slots = pin_shortcut_slots(items);
    items
        .iter()
        .zip(slots)
        .enumerate()
        .filter(|(_, (item, _))| {
            matches_pin_filters(item, global_generic, global_query, pin_filter)
        })
        .map(|(idx, (item, slot))| (idx, item, slot))
        .collect()
}

struct PinCardSpec<'a> {
    matching: &'a [MatchingPin<'a>],
    pin_filter_raw: &'a str,
    drag_enabled: bool,
}

fn build_pin_card_rows(
    state: &SettingsState,
    look: &KylverLook,
    spec: PinCardSpec<'_>,
) -> Vec<Option<El>> {
    if state.pinned_items.is_empty() {
        return vec![Some(empty_pins_row(look))];
    }
    if spec.matching.is_empty() {
        return vec![Some(empty_filtered_pins_row(look, spec.pin_filter_raw))];
    }
    pinned_item_rows(state, look, spec.matching, spec.drag_enabled)
}

pub(super) fn pinned_items_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let generic_match = PINNED_ITEMS_META.matches(query);
    let global_any = state
        .pinned_items
        .iter()
        .any(|item| pinned_item_matches(item, query));
    if !generic_match && !global_any {
        return None;
    }

    let pin_filter_raw = pin_filter_text(state);
    let pin_filter = SearchQuery::parse(pin_filter_raw);
    let drag_enabled = generic_match && pin_filter.is_empty();
    let matching = filter_matching_pins(&state.pinned_items, generic_match, query, &pin_filter);
    let rows = build_pin_card_rows(
        state,
        look,
        PinCardSpec {
            matching: &matching,
            pin_filter_raw,
            drag_enabled,
        },
    );

    if let Some(active) = state.launcher_ui.pinned_item_drag.active.as_ref()
        && active.dragging
    {
        menu_layer.push(drag::drag_ghost_overlay(look, active));
    }

    group_card(look, rows)
}

fn empty_pins_row(look: &KylverLook) -> El {
    row()
        .key("launcher-pins-empty")
        .w_full()
        .px(18.0)
        .py(14.0)
        .child(
            text("No pinned items yet. Use Pin, right-click, or Menu / Shift+F10 in Start Menu to pin an app.")
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .wrap(),
        )
}

fn empty_filtered_pins_row(look: &KylverLook, filter: &str) -> El {
    row()
        .key("launcher-pins-filter-empty")
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(look.space.md)
        .flex_wrap()
        .items_center()
        .justify_between()
        .child(
            text(format!("No pinned items match \u{201C}{filter}\u{201D}."))
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .wrap(),
        )
        .child(action_button(
            look,
            "launcher-pin-filter-empty-clear".to_owned(),
            "Clear filter",
            None,
            false,
            false,
            clear_pin_filter,
        ))
}

fn pinned_item_rows(
    state: &SettingsState,
    look: &KylverLook,
    matching: &[MatchingPin<'_>],
    drag_enabled: bool,
) -> Vec<Option<El>> {
    let active_drag = state.launcher_ui.pinned_item_drag.active.as_ref();
    let is_any_dragging = active_drag.is_some_and(|a| a.dragging);
    let effective_target =
        active_drag.and_then(|a| a.is_effective_drop().then_some(a.drop_target.as_ref()?));

    matching
        .iter()
        .map(|&(idx, item, shortcut_slot)| {
            let (can_up, can_down) = pinned_move_bounds(&state.pinned_items, idx);
            let is_this_dragging =
                is_any_dragging && active_drag.is_some_and(|a| a.item_id == item.id);
            let drop_after =
                effective_target.and_then(|t| (t.target_id == item.id).then_some(t.after));
            Some(pinned_item_row(
                look,
                PinRowSpec {
                    item,
                    shortcut_slot,
                    can_up,
                    can_down,
                    drag_enabled,
                    is_this_dragging,
                    is_any_dragging,
                    drop_after,
                },
            ))
        })
        .collect()
}

struct PinRowSpec<'a> {
    item: &'a PinnedItemSummary,
    shortcut_slot: Option<u8>,
    can_up: bool,
    can_down: bool,
    drag_enabled: bool,
    is_this_dragging: bool,
    is_any_dragging: bool,
    drop_after: Option<bool>,
}

fn pinned_item_row(look: &KylverLook, spec: PinRowSpec<'_>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let id = spec.item.id.clone();

    let mut item_row = row()
        .key(format!("launcher-pin-{id}"))
        .w_full()
        .pl(12.0)
        .pr(18.0)
        .py(4.0)
        .gap(8.0)
        .items_center()
        .fill(if spec.is_this_dragging {
            kit.alpha(c.bg_accent, 0.08)
        } else {
            Color::TRANSPARENT
        });

    if spec.drag_enabled {
        item_row =
            item_row.on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
                if !s.record_pinned_item_row_rect(&id, rect) {
                    tx.live_only();
                }
            });
    }

    item_row = item_row.child(pin_drag_handle(look, &spec));
    item_row = append_pin_badges(item_row, look, &spec);
    item_row = append_pin_actions(item_row, look, &spec);

    if spec.is_this_dragging {
        item_row = item_row.layer_opacity(0.45);
    }
    if let Some(after) = spec.drop_after {
        item_row = item_row.child(drag::drop_insertion_indicator(look, !after));
    }
    item_row
}

fn pin_shortcut_keycap(look: &KylverLook, item_id: &str, shortcut: &str) -> El {
    let c = &look.kit.c;
    row()
        .key(format!("launcher-pin-keycap-{item_id}"))
        .px(7.0)
        .py(2.0)
        .mr(4.0)
        .items_center()
        .radius(look.round(3.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(
            text(shortcut.to_owned())
                .font(mono_font(look))
                .color(c.text_base),
        )
}

struct PinActionSpec {
    key: String,
    label: String,
    icon_name: IconName,
    disabled: bool,
}

fn pin_row_icon_button(
    look: &KylverLook,
    spec: PinActionSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let ink = if spec.disabled {
        c.text_weak
    } else {
        c.text_muted
    };
    let btn = el()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .size(26.0, 26.0)
        .center()
        .radius(look.round(6.0))
        .fill(Color::TRANSPARENT)
        .border(1.0, Color::TRANSPARENT)
        .focusable(!spec.disabled)
        .disabled(spec.disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(spec.icon_name, 14.0, ink));

    if spec.disabled {
        btn.layer_opacity(DISABLED_OPACITY)
    } else {
        btn.cursor(Cursor::Pointer)
            .hover(c.hover)
            .press(c.pressed)
            .press_on_return()
            .on_press(on_press)
    }
}

fn append_pin_badges(mut item_row: El, look: &KylverLook, spec: &PinRowSpec<'_>) -> El {
    if let Some(folder_name) = &spec.item.folder_name {
        item_row = item_row.child(badge_pill(look, folder_name.clone(), BadgeTone::Muted));
    }
    if !spec.item.available {
        item_row = item_row.child(badge_pill(look, "Unavailable", BadgeTone::Warning));
    } else if let Some(shortcut) = spec.shortcut_slot.and_then(pin_slot_shortcut) {
        item_row = item_row.child(pin_shortcut_keycap(look, &spec.item.id, &shortcut));
    } else {
        item_row = item_row.child(badge_pill(look, "Off-shelf", BadgeTone::Warning));
    }
    item_row
}

fn append_pin_actions(item_row: El, look: &KylverLook, spec: &PinRowSpec<'_>) -> El {
    let label = &spec.item.label;
    let id_up = spec.item.id.clone();
    let id_down = spec.item.id.clone();
    let id_unpin = spec.item.id.clone();
    item_row
        .child(pin_row_icon_button(
            look,
            PinActionSpec {
                key: pin_move_up_key(&id_up),
                label: format!("Move {label} up"),
                icon_name: IconName::ChevronUp,
                disabled: !spec.can_up,
            },
            move |s, tx| s.move_pinned_item(&id_up, -1, Some(tx)),
        ))
        .child(pin_row_icon_button(
            look,
            PinActionSpec {
                key: pin_move_down_key(&id_down),
                label: format!("Move {label} down"),
                icon_name: IconName::ChevronDown,
                disabled: !spec.can_down,
            },
            move |s, tx| s.move_pinned_item(&id_down, 1, Some(tx)),
        ))
        .child(pin_row_icon_button(
            look,
            PinActionSpec {
                key: format!("launcher-unpin-{id_unpin}"),
                label: format!("Unpin {label}"),
                icon_name: IconName::Close,
                disabled: false,
            },
            move |s, _| s.unpin_launcher_item(&id_unpin),
        ))
}

struct PinDragSource {
    id: String,
    label: String,
    folder_id: Option<String>,
}

impl PinDragSource {
    fn handle(&self, s: &mut SettingsState, d: &mut Drag, tx: &mut Tx) {
        match d.phase {
            Phase::Down => {
                let grab_offset = [d.start_x.clamp(12.0, 120.0), d.start_y.clamp(8.0, 28.0)];
                let ghost_width = s
                    .launcher_ui
                    .pinned_item_drag
                    .row_rect(&self.id)
                    .map_or(d.w + 48.0, |r| r[2] * 0.65);
                let start_window = d.window_point();
                s.begin_pinned_item_drag(ActivePinnedItemDrag {
                    item_id: self.id.clone(),
                    label: self.label.clone(),
                    folder_id: self.folder_id.clone(),
                    start_window,
                    pointer_window: start_window,
                    grab_offset,
                    ghost_width,
                    dragging: false,
                    drop_target: None,
                });
            }
            Phase::Move => {
                if s.launcher_ui.pinned_item_drag.active_item_id() != Some(&self.id) {
                    tx.live_only();
                    return;
                }
                if !s.update_pinned_item_drag(d.window_point()) {
                    tx.live_only();
                }
            }
            Phase::Up => {
                if s.launcher_ui.pinned_item_drag.active_item_id() != Some(&self.id) {
                    tx.live_only();
                    return;
                }
                let _ = s.finish_pinned_item_drag(d.window_point(), d.cancelled());
            }
        }
    }
}

pub(super) enum PinGlyphTarget {
    Emoji(String),
    Icon(kylver_kit::icons::AppIconSpec),
}

pub(super) fn pin_glyph_target(item: &PinnedItemSummary) -> PinGlyphTarget {
    let override_icon = item
        .icon_override
        .as_deref()
        .and_then(kylver_services::AppIconOverride::parse);
    if let Some(kylver_services::AppIconOverride::Emoji(emoji)) = override_icon {
        return PinGlyphTarget::Emoji(emoji);
    }
    if let Some(kylver_services::AppIconOverride::Glyph(id)) = override_icon
        && let Some(name) = IconName::from_id(&id)
    {
        return PinGlyphTarget::Icon(kylver_kit::icons::AppIconSpec::new(name));
    }
    let app_id = item.id.strip_prefix("apps.").unwrap_or(&item.id);
    let label = item.original_label.as_deref().unwrap_or(&item.label);
    PinGlyphTarget::Icon(kylver_kit::icons::resolve_app_icon(
        &item.id, app_id, label, false, false, false,
    ))
}

fn resolved_pin_glyph(look: &KylverLook, item: &PinnedItemSummary, size: f32, tint: Color) -> El {
    match pin_glyph_target(item) {
        PinGlyphTarget::Emoji(emoji) => text(emoji).font(body_font(look)),
        PinGlyphTarget::Icon(spec) => kylver_kit::icons::render_icon(spec.art, size, tint),
    }
}

fn pin_handle_icon(look: &KylverLook, item: &PinnedItemSummary) -> El {
    let override_icon = item
        .icon_override
        .as_deref()
        .and_then(kylver_services::AppIconOverride::parse);
    let override_color = item
        .color_override
        .as_deref()
        .and_then(kylver_services::AppColorValue::parse)
        .map(|value| {
            let [r, g, b] = value.to_rgb();
            kylver_kit::to_rune_color(kylver_tokens::Rgba::from_rgb8(r, g, b))
        });
    let kit = &look.kit;
    if override_icon.is_none() && override_color.is_none() {
        let tint = if item.available {
            kit.c.text_base
        } else {
            kit.c.text_muted
        };
        return el()
            .size(22.0, 22.0)
            .center()
            .a11y_hidden()
            .child(resolved_pin_glyph(look, item, 18.0, tint));
    }
    let tint = override_color.unwrap_or(kit.c.icon_accent);
    let bg = kit.alpha(tint, 0.18);
    el().size(24.0, 24.0)
        .center()
        .radius(look.round(5.0))
        .fill(bg)
        .a11y_hidden()
        .child(resolved_pin_glyph(look, item, 14.0, tint))
}

fn pin_drag_handle(look: &KylverLook, spec: &PinRowSpec<'_>) -> El {
    let c = &look.kit.c;
    let item = spec.item;
    let icon = if spec.drag_enabled {
        IconName::GripVertical
    } else {
        IconName::Pin
    };
    let icon_color = if spec.is_this_dragging {
        c.icon_accent
    } else {
        c.text_muted
    };
    let mut handle = row()
        .key(format!("launcher-pin-drag-{}", item.id))
        .grow(1.0)
        .min_w(0.0)
        .px(6.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(6.0))
        .child(
            el().size(18.0, 22.0)
                .center()
                .a11y_hidden()
                .child(look.icon_el(icon, 15.0, icon_color)),
        )
        .child(pin_handle_icon(look, item))
        .child(pin_handle_caption(look, item));

    if spec.drag_enabled {
        let source = PinDragSource {
            id: item.id.clone(),
            label: item.label.clone(),
            folder_id: item.folder_id.clone(),
        };
        handle = handle
            .role("button")
            .label(format!("Drag {} to reorder pinned items", item.label))
            .cursor(if spec.is_this_dragging {
                Cursor::Grabbing
            } else {
                Cursor::Grab
            })
            .hover(if spec.is_any_dragging {
                Color::TRANSPARENT
            } else {
                c.hover
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                source.handle(s, d, tx);
            });
    }
    handle
}

fn pin_handle_caption(look: &KylverLook, item: &PinnedItemSummary) -> El {
    let c = &look.kit.c;
    let label_color = if item.available {
        c.text_strong
    } else {
        c.text_muted
    };
    let subtitle = match (item.available, item.original_label.as_deref()) {
        (true, Some(orig)) if !orig.is_empty() && orig != item.label => {
            format!("{orig} · {}", item.id)
        }
        (true, _) => item.id.clone(),
        (false, _) => format!("{} · Unavailable", item.id),
    };
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(item.label.clone())
                .font(row_title_font(look))
                .color(label_color)
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(row_desc_font(look))
                .color(c.text_muted)
                .truncate(),
        )
}
