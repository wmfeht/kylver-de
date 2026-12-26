// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::bounded_scroll_with_bar;
use kylver_services::launcher::MenuKind;
use rune::{Cursor, El, PointerEvent, PointerPress, TextStyle, Tx, col, row, spacer, text};

use super::{
    ItemIconQuery, MenuItemIcon, PinActionButton, RenderMode, app_icon_tile, apply_row_selection,
    attach_pin_a11y_action, content_viewport, inline_pin_button, muted_pill_fill, radius_px,
    resolve_menu_item_icon, scaled_font, startmenu_bar_look,
};
use crate::start_menu::state::{
    BROWSE_APPS_EMPTY_KEY, ContextMenuOrigin, PINNED_LIST_GAP, PINNED_VIEWPORT_KEY, PinnedTile,
    StartMenuState, format_pin_shortcut, pinned_tile_key,
};

pub(super) fn pinned_column(
    state: &StartMenuState,
    look: &KylverLook,
    mode: RenderMode,
    compact: bool,
) -> El {
    let body_area = if state.pinned_tiles.is_empty() {
        empty_pins(look, mode == RenderMode::Interactive)
    } else if mode == RenderMode::Component {
        content_viewport(PINNED_VIEWPORT_KEY, pinned_list(state, look, false))
            .role("listbox")
            .label("Pinned applications and shortcuts")
    } else {
        pinned_viewport(state, look, pinned_list(state, look, true))
    };
    let column = col()
        .key("startmenu-pinned-col")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full();
    if compact {
        return column.child(body_area);
    }
    column.child(pinned_header(state, look)).child(body_area)
}

pub(super) fn pinned_meta_label(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let pin_count = state.pinned_tiles.len();

    let header_meta = match state.pinned_shortcut_range() {
        Some(range) => format!("{pin_count} · {}", range.label),
        None if pin_count == 0 => "Optional".to_owned(),
        None => pin_count.to_string(),
    };

    text(header_meta)
        .key("startmenu-pinned-meta")
        .font(scaled_font(look, kit.ty.small))
        .color(kit.c.text_weak)
}

fn pinned_header(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    super::column_header(look)
        .px(16.0)
        .child(
            text("PINNED")
                .key("startmenu-pinned-heading")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(spacer())
        .child(pinned_meta_label(state, look))
}

fn empty_pins(look: &KylverLook, interactive: bool) -> El {
    let kit = &look.kit;
    let mut browse_btn = row()
        .key(BROWSE_APPS_EMPTY_KEY)
        .role("button")
        .label("Browse apps")
        .px(12.0)
        .py(6.0)
        .gap(6.0)
        .items_center()
        .radius(radius_px(look, 5.0))
        .fill(kit.alpha(look.accent, 0.16))
        .border(1.0, kit.alpha(look.border_accent, 0.45))
        .child(look.icon_el(IconName::Apps, 13.0, kit.c.icon_accent))
        .child(
            text("Browse apps")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent),
        );
    if interactive {
        browse_btn = browse_btn
            .hover(kit.c.hover)
            .press_fill(kit.c.pressed)
            .focus_fill(kit.c.hover)
            .focus_border(kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| s.open_all_apps(Some(tx)));
    }
    col()
        .key("startmenu-pinned-empty")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(24.0)
        .gap(8.0)
        .center()
        .child(
            row()
                .w(40.0)
                .h(40.0)
                .center()
                .radius(radius_px(look, 6.0))
                .fill(look.fill.tile)
                .child(look.icon_el(IconName::Pin, 18.0, kit.c.icon_muted)),
        )
        .child(
            text("No pinned items yet")
                .font(scaled_font(look, kit.ty.ui_medium))
                .color(kit.c.text_muted),
        )
        .child(
            text("Select any app or menu item and choose Pin (or press Menu / Shift+F10) to add it to this list.")
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
        .child(browse_btn)
}

fn pinned_list(state: &StartMenuState, look: &KylverLook, interactive: bool) -> El {
    let mut list_col = col()
        .key("startmenu-pinned-list")
        .role("presentation")
        .w_full()
        .px(12.0)
        .pb(8.0)
        .gap(PINNED_LIST_GAP);

    let total = state.pinned_tiles.len();
    for (idx, tile) in state.pinned_tiles.iter().enumerate() {
        let selected = state.is_pinned_tile_selected(idx);
        let row_el = pinned_list_row(tile, (idx, total, selected), look, interactive);
        let row_el = if interactive {
            let metrics = state.pinned_metrics.clone();
            let id = tile.item_id.clone();
            row_el.on_layout_any(move |[_, _, _, h], tx: &mut Tx| {
                metrics.set_row_height(&id, h);
                tx.live_only();
            })
        } else {
            row_el
        };
        list_col = list_col.child(row_el);
    }
    list_col
}

fn pinned_viewport(state: &StartMenuState, look: &KylverLook, content: El) -> El {
    let metrics = state.pinned_metrics.clone();
    let viewport = content_viewport(PINNED_VIEWPORT_KEY, content)
        .role("listbox")
        .label("Pinned applications and shortcuts")
        .on_scroll_offset(state.pinned_bar.watch())
        .on_layout_any(move |[_, _, _, h], tx: &mut Tx| {
            metrics.set_viewport_height(h);
            tx.live_only();
        })
        .preserve_focus_on_press(true);

    bounded_scroll_with_bar::<StartMenuState>(
        viewport,
        &state.pinned_bar,
        "startmenu-pinned-scrollbar",
        PINNED_VIEWPORT_KEY,
        startmenu_bar_look(look),
    )
    .grow(1.0)
}

fn tile_content(tile: &PinnedTile, is_container: bool) -> (MenuItemIcon, String) {
    let icon = resolve_menu_item_icon(ItemIconQuery {
        kind: tile.kind,
        icon_id: &tile.icon,
        item_id: &tile.item_id,
        app_id: &tile.app_id,
        label: &tile.label,
        is_container,
        badge: tile.badge,
    });

    let tooltip = match tile.shortcut {
        Some(key) => format!("{} ({})", tile.label, format_pin_shortcut(key)),
        None => tile.label.clone(),
    };
    (icon, tooltip)
}

fn pinned_list_row(
    tile: &PinnedTile,
    (idx, total, selected): (usize, usize, bool),
    look: &KylverLook,
    interactive: bool,
) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);

    let (icon, tooltip) = tile_content(tile, is_container);
    let icon_tile = app_icon_tile(look, icon, &tile.label, selected);
    let text_col = pinned_text(tile, selected, look);
    let mut row_el = row()
        .key(pinned_tile_key(&tile.item_id))
        .role("option")
        .label(tooltip.clone())
        .help(tooltip)
        .position_in_set(idx + 1, total)
        .w_full()
        .min_h((40.0 * look.font_scale().max(1.0)).round())
        .px(10.0)
        .py(6.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .child(icon_tile)
        .child(text_col);

    row_el = with_shortcut(row_el, tile, selected, look);
    if interactive {
        row_el = row_el.child(inline_pin_button(
            look,
            PinActionButton {
                key: format!("startmenu-pin-action-{}", tile.item_id),
                item_id: &tile.item_id,
                label: &tile.label,
                pinned: true,
                selected,
            },
        ));
    }
    row_el = apply_row_selection(row_el, selected, look);

    if !interactive {
        return row_el;
    }
    let row_el = row_el
        .hover_group()
        .cursor(Cursor::Pointer)
        .press_fill(kit.c.pressed);
    let row_el = attach_pin_a11y_action(row_el, &tile.item_id, &tile.label, true);
    bind_pin(row_el, tile, idx, is_container)
}

fn pinned_text(tile: &PinnedTile, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
        text(tile.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    weight: if selected {
                        kit.ty.ui_medium.weight
                    } else {
                        kit.ty.ui.weight
                    },
                    ..kit.ty.ui_compact
                },
            ))
            .color(if selected {
                kit.c.text_strong
            } else {
                kit.c.text_base
            })
            .truncate(),
    );
    if !tile.detail.is_empty() {
        text_col = text_col.child(
            text(tile.detail.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak)
                .truncate(),
        );
    }
    text_col
}

fn with_shortcut(mut row_el: El, tile: &PinnedTile, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    if let Some(digit) = tile.shortcut {
        row_el = row_el.child(
            row()
                .px(6.0)
                .py(2.0)
                .radius(radius_px(look, 4.0))
                .fill(if selected {
                    kit.alpha(look.accent, 0.20)
                } else {
                    muted_pill_fill(look)
                })
                .child(
                    text(format_pin_shortcut(digit))
                        .font(scaled_font(look, kit.ty.small))
                        .color(if selected {
                            kit.c.text_accent
                        } else {
                            kit.c.text_weak
                        }),
                ),
        );
    }
    row_el
}

fn bind_pin(row_el: El, tile: &PinnedTile, idx: usize, is_container: bool) -> El {
    let ctx_id = tile.item_id.clone();
    let ctx_label = tile.label.clone();

    row_el
        .on_pointer_move_local(
            move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_pinned_tile(idx, ev.window()) {
                    tx.live_only();
                }
            },
        )
        .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
            let shift_held = tx.mods().shift;
            s.select_pinned_tile(idx);
            s.activate_pinned_tile_with_shift(idx, shift_held, Some(tx));
        })
        .on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                s.select_pinned_tile(idx);
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    ContextMenuOrigin::PinnedTile { index: idx },
                    point,
                );
            },
        )
}
