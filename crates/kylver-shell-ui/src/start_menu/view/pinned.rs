// SPDX-License-Identifier: MIT

use kylver_kit::icons::{self, AppIconSpec, IconName};
use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::bounded_scroll_with_bar;
use kylver_services::PinnedLayout;
use kylver_services::launcher::{AppBadge, MenuKind};
use rune::{Color, Cursor, El, PointerEvent, PointerPress, TextStyle, Tx, col, row, spacer, text};
use rune_kit::TableStyle;

use super::{
    RenderMode, app_icon_tile, apply_row_selection, content_viewport, muted_pill_fill, radius_px,
    scaled_font, startmenu_bar_look,
};
use crate::start_menu::state::{
    ContextMenuOrigin, HomeFocus, PIN_SHORTCUT_MODIFIER, PINNED_VIEWPORT_KEY, PinnedTile,
    StartMenuState, format_pin_shortcut, monogram_for, pinned_tile_key,
};

const PIN_TILE_WIDTH: f32 = 120.0;
const PIN_TILE_HEIGHT: f32 = 118.0;
const PIN_TILE_GAP: f32 = 10.0;

pub(super) fn pinned_column(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let col_header = pinned_header(state, look);
    let body_area = if state.pinned_tiles.is_empty() {
        empty_pins(look)
    } else {
        let (role, content) = match state.config.pinned_layout {
            PinnedLayout::List => ("listbox", pinned_list(state, look, mode)),
            PinnedLayout::Tiles => ("grid", pinned_grid(state, look, mode)),
        };
        match mode {
            RenderMode::Component => content_viewport(PINNED_VIEWPORT_KEY, content).role(role),
            RenderMode::Interactive => pinned_viewport(state, look, role, content),
        }
    };
    col()
        .key("startmenu-pinned-col")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .child(col_header)
        .child(body_area)
        .child(pinned_preview_strip(state, look))
}

fn pinned_header(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let pin_count = state.pinned_tiles.len();

    let header_meta = match state.pinned_shortcut_range() {
        Some(range) => format!("{pin_count} · {}", range.label),
        None if pin_count == 0 => "Optional".to_owned(),
        None => pin_count.to_string(),
    };

    super::column_header(look)
        .px(16.0)
        .child(
            text("PINNED")
                .key("startmenu-pinned-heading")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(spacer())
        .child(
            text(header_meta)
                .key("startmenu-pinned-meta")
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
}

fn empty_pins(look: &KylverLook) -> El {
    let kit = &look.kit;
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
            text("No pinned shortcuts yet")
                .font(scaled_font(look, kit.ty.ui_medium))
                .color(kit.c.text_muted),
        )
        .child(
            text(format!(
                "Right-click any app or menu item to pin it here. First 9 pins get {PIN_SHORTCUT_MODIFIER} shortcuts."
            ))
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
}

fn pinned_list(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let mut list_col = col()
        .key("startmenu-pinned-list")
        .w_full()
        .px(12.0)
        .pb(8.0)
        .gap(3.0);

    for (idx, tile) in state.pinned_tiles.iter().enumerate() {
        let selected = state.home_focus == HomeFocus::Pinned && idx == state.pinned_selected;
        list_col = list_col.child(pinned_list_row(tile, idx, selected, look, mode));
    }
    list_col
}

fn pinned_viewport(
    state: &StartMenuState,
    look: &KylverLook,
    role: &'static str,
    content: El,
) -> El {
    let viewport = content_viewport(PINNED_VIEWPORT_KEY, content)
        .role(role)
        .label("Pinned applications and shortcuts")
        .on_scroll_offset(state.pinned_bar.watch())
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

fn pinned_grid(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let mut grid_col = col()
        .key("startmenu-pinned-rows")
        .w_full()
        .px(16.0)
        .pb(8.0)
        .gap(PIN_TILE_GAP);

    let cols = state.pinned_cols();
    for (row_idx, chunk) in state.pinned_tiles.chunks(cols).enumerate() {
        let mut tile_row = row()
            .key(format!("startmenu-pinned-row-{row_idx}"))
            .w_full()
            .justify_center()
            .gap(PIN_TILE_GAP);

        for (col_idx, tile) in chunk.iter().enumerate() {
            let idx = row_idx * cols + col_idx;
            let selected = state.home_focus == HomeFocus::Pinned && idx == state.pinned_selected;

            tile_row = tile_row.child(match mode {
                RenderMode::Interactive => pinned_tile(tile, idx, selected, look),
                RenderMode::Component => pinned_tile_visual(tile, selected, look),
            });
        }
        grid_col = grid_col.child(tile_row);
    }
    grid_col
}

fn tile_content(tile: &PinnedTile, is_container: bool) -> (AppIconSpec, String) {
    let icon_spec = icons::resolve_app_icon(
        &tile.item_id,
        &tile.app_id,
        &tile.label,
        is_container,
        tile.badge == AppBadge::Tui,
        tile.badge == AppBadge::WebApp,
    );

    let tooltip = match tile.shortcut {
        Some(key) => format!("{} ({})", tile.label, format_pin_shortcut(key)),
        None => tile.label.clone(),
    };
    (icon_spec, tooltip)
}

fn pinned_list_row(
    tile: &PinnedTile,
    idx: usize,
    selected: bool,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);

    let (icon_spec, tooltip) = tile_content(tile, is_container);
    let icon_tile = app_icon_tile(look, icon_spec, &tile.label, selected);
    let text_col = pinned_text(tile, selected, look);
    let mut row_el = row()
        .key(pinned_tile_key(&tile.item_id))
        .role("option")
        .label(tooltip.clone())
        .help(tooltip)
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
    row_el = apply_row_selection(row_el, selected, look);

    if mode == RenderMode::Component {
        return row_el;
    }
    let row_el = row_el.cursor(Cursor::Pointer).press_fill(kit.c.pressed);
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
            let skip_confirm = tx.mods().shift;
            s.home_focus = HomeFocus::Pinned;
            s.pinned_selected = idx;
            s.activate_pinned_tile_with_confirm(idx, skip_confirm, Some(tx));
        })
        .on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                s.home_focus = HomeFocus::Pinned;
                s.pinned_selected = idx;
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

fn pinned_tile_visual(tile: &PinnedTile, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let (icon_spec, tooltip) = tile_content(tile, is_container);
    let (tile_fill, shortcut_color) = if selected {
        (TableStyle::from_kit(kit).selected, kit.c.text_accent)
    } else {
        (look.fill.tile, kit.c.text_weak)
    };

    let label_slot_h = (16.0 * look.font_scale().max(1.0)).ceil();

    let top_label = tile_title(tile, selected, look, label_slot_h);
    let center_icon = tile_icon(tile, icon_spec, selected, look);
    let icon_slot = row()
        .w_full()
        .grow(1.0)
        .center()
        .a11y_hidden()
        .child(center_icon);

    let bottom_hint = tile_hint(tile, look, label_slot_h, shortcut_color);
    let mut cell = col()
        .key(pinned_tile_key(&tile.item_id))
        .role("gridcell")
        .a11y_selected(selected)
        .label(tooltip.clone())
        .help(tooltip)
        .w(PIN_TILE_WIDTH)
        .h(PIN_TILE_HEIGHT)
        .px(10.0)
        .py(9.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(tile_fill)
        .child(top_label)
        .child(icon_slot)
        .child(bottom_hint);

    if selected {
        cell = cell.outline(1.0, -1.0, kit.c.border_focus);
    } else {
        cell = cell.border(1.0, kit.c.border_muted);
    }

    cell
}

fn tile_title(tile: &PinnedTile, selected: bool, look: &KylverLook, label_slot_h: f32) -> El {
    let kit = &look.kit;
    let title_color = if selected {
        kit.c.text_strong
    } else {
        kit.c.text_base
    };
    row().w_full().min_h(label_slot_h).center().child(
        text(tile.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    size: 11.5,
                    weight: if selected {
                        kit.ty.ui_medium.weight
                    } else {
                        kit.ty.small_medium.weight
                    },
                    ..kit.ty.small_medium
                },
            ))
            .color(title_color)
            .truncate()
            .min_w(0.0),
    )
}

fn tile_icon(tile: &PinnedTile, icon_spec: AppIconSpec, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    if icon_spec.branded_tile {
        row()
            .w(38.0)
            .h(38.0)
            .center()
            .radius(radius_px(look, 6.0))
            .fill(kit.c.text_base)
            .a11y_hidden()
            .child(icons::render_icon(
                icon_spec.art,
                22.0,
                look.transparency.opaque(look.bg_base),
            ))
    } else if icon_spec.name == IconName::AppWindow {
        // Monogram badge for apps without a dedicated Lucide icon.
        row()
            .w(38.0)
            .h(38.0)
            .center()
            .radius(radius_px(look, 6.0))
            .fill(kit.alpha(look.accent, if selected { 0.24 } else { 0.14 }))
            .border(
                1.0,
                kit.alpha(look.accent, if selected { 0.55 } else { 0.28 }),
            )
            .a11y_hidden()
            .child(
                text(monogram_for(&tile.label))
                    .font(scaled_font(
                        look,
                        TextStyle {
                            size: 13.0,
                            weight: 700.0,
                            ..kit.ty.ui
                        },
                    ))
                    .color(if selected {
                        look.text_accent
                    } else {
                        look.text_strong
                    }),
            )
    } else {
        icons::render_icon(
            icon_spec.art,
            26.0,
            if selected {
                kit.c.icon_accent
            } else {
                kit.c.icon_base
            },
        )
    }
}

fn tile_hint(tile: &PinnedTile, look: &KylverLook, label_slot_h: f32, shortcut_color: Color) -> El {
    let kit = &look.kit;
    if let Some(digit) = tile.shortcut {
        row()
            .w_full()
            .min_h(label_slot_h)
            .center()
            .a11y_hidden()
            .child(
                text(format_pin_shortcut(digit))
                    .font(scaled_font(
                        look,
                        TextStyle {
                            size: 10.5,
                            weight: 600.0,
                            ..kit.ty.small
                        },
                    ))
                    .color(shortcut_color),
            )
    } else {
        row().w_full().min_h(label_slot_h).a11y_hidden()
    }
}

fn pinned_tile(tile: &PinnedTile, idx: usize, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let cell = pinned_tile_visual(tile, selected, look);
    let cell = cell
        .cursor(Cursor::Pointer)
        .press_fill(kit.c.pressed)
        .press_scale(0.97);
    bind_pin(cell, tile, idx, is_container)
}

fn pinned_preview_strip(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;

    let mut strip = row()
        .key("startmenu-pinned-preview")
        .w_full()
        .h(32.0)
        .px(16.0)
        .pb(6.0)
        .gap(6.0)
        .items_center();

    if let Some(tile) = state.previewed_pin() {
        strip = strip.child(
            text(tile.label.clone())
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base)
                .truncate(),
        );
        if !tile.detail.is_empty() {
            strip = strip.child(
                text(format!("· {}", tile.detail))
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        } else {
            strip = strip.child(spacer());
        }
        if let Some(digit) = tile.shortcut {
            strip = strip.child(
                text(format_pin_shortcut(digit))
                    .font(scaled_font(look, kit.ty.small_medium))
                    .color(kit.c.text_accent),
            );
        }
    } else if !state.pinned_tiles.is_empty() {
        strip = strip.child(
            text("Right-click tiles to unpin · Tab switches columns")
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );
    }

    strip
}
