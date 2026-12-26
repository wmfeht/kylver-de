// SPDX-License-Identifier: MIT

use kylver_kit::icons::{self, IconName};
use kylver_kit::look::KylverLook;
use kylver_services::launcher::MenuKind;
use rune::{
    Color, Cursor, Drag, El, Phase, PointerEvent, PointerPress, TextStyle, Tx, col, el, row,
    spacer, text,
};
use rune_kit::TableStyle;

use super::{
    ItemIconQuery, RenderMode, control_surface_fill, muted_pill_fill, radius_px,
    resolve_menu_item_icon, scaled_font,
};
use crate::start_menu::state::{
    ActiveShelfDrag, ContextMenuOrigin, ContextMenuState, EDIT_PINS_BUTTON_KEY, MAX_SHELF_SLOTS,
    PinnedTile, QUERY_FIELD_KEY, SHELF_BOTTOM_INSET, SHELF_COLUMNS, SHELF_CONTAINER_KEY, SHELF_GAP,
    SHELF_HEADING_HEIGHT, SHELF_INSET_X, StartMenuState, format_pin_shortcut, monogram_for,
    pin_grip_key, pin_move_earlier_key, pin_move_later_key, pin_remove_key, pinned_tile_key,
    shelf_tile_height_for_scale,
};

pub(super) fn shelf_body(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let interactive = mode == RenderMode::Interactive;
    let body_content = if state.pinned_tiles.is_empty() {
        empty_shelf(look, interactive)
    } else {
        shelf_grid(state, look, interactive)
    };
    col()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .px(SHELF_INSET_X)
        .pb(SHELF_BOTTOM_INSET)
        .child(shelf_heading(state, look, interactive))
        .child(body_content)
}

fn shelf_heading(state: &StartMenuState, look: &KylverLook, interactive: bool) -> El {
    let kit = &look.kit;
    let count = state.pinned_tiles.len();
    let count_label = if count >= MAX_SHELF_SLOTS {
        format!("{count}/{MAX_SHELF_SLOTS} · Full")
    } else if count == 0 {
        "0 pinned".to_owned()
    } else {
        format!("{count}/{MAX_SHELF_SLOTS}")
    };

    let mut header = row()
        .key("startmenu-shelf-heading")
        .w_full()
        .h((SHELF_HEADING_HEIGHT * look.font_scale().max(1.0)).round())
        .items_center()
        .gap(8.0)
        .child(
            text("PINNED")
                .key("startmenu-pinned-heading")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(
            text(count_label.clone())
                .key("startmenu-pinned-meta")
                .label(count_label)
                .font(scaled_font(look, kit.ty.small))
                .color(if count >= MAX_SHELF_SLOTS {
                    kit.c.text_accent
                } else {
                    kit.c.text_weak
                }),
        )
        .child(spacer());

    if count > 0 {
        header = header.child(edit_pins_button(state.edit_pins, look, interactive));
    }
    header
}

fn edit_pins_button(editing: bool, look: &KylverLook, interactive: bool) -> El {
    let kit = &look.kit;
    let label = if editing { "Done" } else { "Edit pins" };
    let (fill, border, fg) = if editing {
        (
            kit.alpha(look.accent, 0.18),
            kit.alpha(look.border_accent, 0.55),
            kit.c.text_accent,
        )
    } else {
        (
            control_surface_fill(look),
            kit.c.border_muted,
            kit.c.text_muted,
        )
    };
    let mut btn = row()
        .key(EDIT_PINS_BUTTON_KEY)
        .role("button")
        .label(label)
        .help(if editing {
            "Finish editing pins (Esc)"
        } else {
            "Reorder or unpin shelf items"
        })
        .px(8.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(label)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(fg),
        );
    if interactive {
        btn = btn
            .hover(kit.c.hover)
            .press_fill(kit.c.pressed)
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.toggle_edit_pins(Some(tx));
            });
    }
    btn
}

fn empty_shelf(look: &KylverLook, interactive: bool) -> El {
    let kit = &look.kit;
    let mut browse_btn = row()
        .key("startmenu-empty-all-apps-btn")
        .role("button")
        .label("Browse apps")
        .px(10.0)
        .py(5.0)
        .gap(5.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(look.accent, 0.16))
        .border(1.0, kit.alpha(look.border_accent, 0.45))
        .child(look.icon_el(IconName::Apps, 12.0, kit.c.icon_accent))
        .child(
            text("Browse apps")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent),
        );
    if interactive {
        browse_btn = browse_btn
            .hover(kit.c.hover)
            .press_fill(kit.c.pressed)
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.open_browse_root(Some(tx));
            });
    }

    let tile_h = shelf_tile_height_for_scale(look.font_scale());
    row()
        .key("startmenu-pinned-empty")
        .w_full()
        .h(tile_h)
        .px(16.0)
        .gap(12.0)
        .center()
        .radius(radius_px(look, 6.0))
        .fill(muted_pill_fill(look))
        .border(1.0, kit.c.border_muted)
        .child(look.icon_el(IconName::Pin, 16.0, kit.c.icon_muted))
        .child(
            text("Pin apps from search or All apps")
                .font(scaled_font(look, kit.ty.ui_compact))
                .color(kit.c.text_muted),
        )
        .child(browse_btn)
}

struct GridCtx<'a> {
    state: &'a StartMenuState,
    order: &'a [usize],
    interactive: bool,
    look: &'a KylverLook,
}

fn shelf_slot_el(ctx: &GridCtx<'_>, slot_idx: usize) -> El {
    let tile_h = shelf_tile_height_for_scale(ctx.look.font_scale());
    let Some(&tile_idx) = ctx.order.get(slot_idx) else {
        return empty_slot(tile_h);
    };
    let tiles = &ctx.state.pinned_tiles;
    let total = tiles.len();
    let tile = &tiles[tile_idx];
    let drag = ctx.state.shelf_drag.active.as_ref().filter(|d| d.dragging);
    let is_dragging = drag.is_some_and(|d| d.item_id == tile.item_id);
    let is_drop_slot = drag.is_some_and(|d| d.target_index == Some(slot_idx));
    let can_earlier = tile_idx > 0 && ctx.state.can_move_shelf_tile(tile_idx, -1);
    let can_later = tile_idx + 1 < total && ctx.state.can_move_shelf_tile(tile_idx, 1);
    let card = shelf_tile(
        tile,
        TileSpec {
            tile_idx,
            total,
            selected: ctx.state.is_pinned_tile_selected(tile_idx),
            editing: ctx.state.edit_pins,
            interactive: ctx.interactive,
            is_dragging,
            is_drop_slot,
            can_earlier,
            can_later,
        },
        ctx.look,
    );
    slot_frame(card, tile_h, is_drop_slot, ctx.look)
}

fn slot_frame(card: El, tile_h: f32, is_drop_slot: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut frame = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(tile_h)
        .radius(radius_px(look, 6.0));
    if is_drop_slot {
        frame = frame
            .fill(kit.alpha(look.accent, 0.10))
            .border(2.0, kit.c.border_focus);
    }
    frame = frame.child(card.w_full().h_full());
    if is_drop_slot {
        frame = frame.child(
            el().key("startmenu-shelf-drop-marker")
                .pin(Some(3.0), Some(6.0), None, Some(6.0))
                .w(3.0)
                .radius(radius_px(look, 2.0))
                .fill(kit.c.border_focus)
                .a11y_hidden(),
        );
    }
    frame
}

fn shelf_row_el(ctx: &GridCtx<'_>, row_idx: usize) -> El {
    let base = row_idx * SHELF_COLUMNS;
    let tile_h = shelf_tile_height_for_scale(ctx.look.font_scale());
    (0..SHELF_COLUMNS).fold(
        row().w_full().h(tile_h).gap(SHELF_GAP),
        |grid_row, col_idx| grid_row.child(shelf_slot_el(ctx, base + col_idx)),
    )
}

fn shelf_grid(state: &StartMenuState, look: &KylverLook, interactive: bool) -> El {
    let rows_needed = usize::from(state.pinned_tiles.len() > SHELF_COLUMNS) + 1;
    let order = state.shelf_drag.visual_order(state.pinned_tiles.len());
    let ctx = GridCtx {
        state,
        order: &order,
        interactive,
        look,
    };
    let mut container = (0..rows_needed).fold(
        col()
            .key(SHELF_CONTAINER_KEY)
            .role("listbox")
            .label("Pinned applications shelf")
            .w_full()
            .gap(SHELF_GAP),
        |c, row_idx| c.child(shelf_row_el(&ctx, row_idx)),
    );
    if interactive {
        container =
            container.on_layout_tx(|s: &mut StartMenuState, rect: [f32; 4], tx: &mut Tx| {
                if s.shelf_drag.is_dragging() || !s.shelf_drag.record_shelf_rect(rect) {
                    tx.live_only();
                }
            });
    }
    container
}

fn empty_slot(tile_h: f32) -> El {
    el().grow(1.0).shrink().min_w(0.0).h(tile_h).a11y_hidden()
}

struct TileSpec {
    tile_idx: usize,
    total: usize,
    selected: bool,
    editing: bool,
    interactive: bool,
    is_dragging: bool,
    is_drop_slot: bool,
    can_earlier: bool,
    can_later: bool,
}

fn tile_card_colors(spec: &TileSpec, look: &KylverLook) -> (Color, Color, f32) {
    let kit = &look.kit;
    let fill = if spec.selected {
        TableStyle::from_kit(kit).selected
    } else if spec.is_drop_slot {
        kit.alpha(look.accent, 0.14)
    } else {
        control_surface_fill(look)
    };
    let highlighted = spec.selected || spec.is_drop_slot;
    let border = if highlighted {
        kit.c.border_focus
    } else {
        kit.c.border_muted
    };
    (fill, border, if highlighted { 1.5 } else { 1.0 })
}

fn attach_tile_handlers(card: El, tile: &PinnedTile, spec: &TileSpec, look: &KylverLook) -> El {
    let layout_id = tile.item_id.clone();
    let card = card.on_layout_tx(move |s: &mut StartMenuState, rect: [f32; 4], tx: &mut Tx| {
        if s.shelf_drag.is_dragging() || !s.shelf_drag.record_tile_rect(&layout_id, rect) {
            tx.live_only();
        }
    });
    if spec.editing {
        return card;
    }
    let kit = &look.kit;
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let idx = spec.tile_idx;
    let ctx_id = tile.item_id.clone();
    let ctx_label = tile.label.clone();
    card.cursor(Cursor::Pointer)
        .hover(kit.c.hover)
        .press_fill(kit.c.pressed)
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
                s.open_context_menu(ContextMenuState {
                    item_id: ctx_id.clone(),
                    label: ctx_label.clone(),
                    is_container,
                    origin: ContextMenuOrigin::PinnedTile { index: idx },
                    point,
                });
            },
        )
}

fn shelf_tile(tile: &PinnedTile, spec: TileSpec, look: &KylverLook) -> El {
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let shortcut_label = tile.shortcut.map(format_pin_shortcut);
    let a11y_label = match &shortcut_label {
        Some(sc) => format!("{} ({sc})", tile.label),
        None => tile.label.clone(),
    };
    let (fill, border_color, border_w) = tile_card_colors(&spec, look);
    let top_row = tile_top_row(tile, &spec, shortcut_label.as_deref(), look);
    let bottom = if spec.editing {
        edit_controls_row(tile, &spec, look)
    } else {
        tile_label_el(&tile.label, spec.selected, look)
    };
    let mut card = col()
        .key(pinned_tile_key(&tile.item_id))
        .role("option")
        .label(a11y_label.clone())
        .help(a11y_label)
        .a11y_selected(spec.selected)
        .position_in_set(spec.tile_idx + 1, spec.total)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(shelf_tile_height_for_scale(look.font_scale()))
        .px(8.0)
        .py(6.0)
        .gap(4.0)
        .radius(radius_px(look, 6.0))
        .fill(fill)
        .border(border_w, border_color)
        .child(top_row)
        .child(tile_icon_center(tile, is_container, spec.selected, look))
        .child(bottom);
    if spec.is_dragging {
        card = card.layer_opacity(0.45);
    }
    if spec.interactive {
        attach_tile_handlers(card, tile, &spec, look)
    } else {
        card
    }
}

fn tile_top_row(
    tile: &PinnedTile,
    spec: &TileSpec,
    shortcut_label: Option<&str>,
    look: &KylverLook,
) -> El {
    let kit = &look.kit;
    let mut grip = row()
        .key(pin_grip_key(&tile.item_id))
        .w(16.0)
        .h(16.0)
        .center()
        .radius(radius_px(look, 3.0))
        .child(look.icon_el(IconName::GripVertical, 12.0, kit.c.text_weak));

    if spec.interactive {
        let id = tile.item_id.clone();
        let label = tile.label.clone();
        let source_index = spec.tile_idx;
        grip = grip
            .role("button")
            .label(format!("Reorder {}", tile.label))
            .cursor(if spec.is_dragging {
                Cursor::Grabbing
            } else {
                Cursor::Grab
            })
            .on_drag(move |s: &mut StartMenuState, d: &mut Drag, tx: &mut Tx| {
                handle_shelf_drag(
                    DragEventInfo {
                        id: &id,
                        label: &label,
                        source_index,
                    },
                    s,
                    d,
                    tx,
                );
            });
    } else {
        grip = grip.a11y_hidden();
    }

    let top_h = (16.0 * look.font_scale().max(1.0)).round();
    let mut top = row()
        .w_full()
        .h(top_h)
        .items_center()
        .child(grip)
        .child(spacer());
    if let Some(sc) = shortcut_label {
        top = top.child(
            text(sc.to_owned())
                .font(scaled_font(
                    look,
                    TextStyle {
                        size: 9.5,
                        weight: 600.0,
                        ..kit.ty.small_medium
                    },
                ))
                .color(if spec.selected {
                    kit.c.text_accent
                } else {
                    kit.c.text_weak
                })
                .a11y_hidden(),
        );
    }
    top
}

struct DragEventInfo<'a> {
    id: &'a str,
    label: &'a str,
    source_index: usize,
}

fn handle_shelf_drag(info: DragEventInfo<'_>, s: &mut StartMenuState, d: &mut Drag, tx: &mut Tx) {
    match d.phase {
        Phase::Down => {
            let start = d.window_point();
            s.begin_shelf_drag(ActiveShelfDrag {
                item_id: info.id.to_owned(),
                label: info.label.to_owned(),
                source_index: info.source_index,
                start_window: start,
                pointer_window: start,
                dragging: false,
                target_index: None,
            });
        }
        Phase::Move => {
            if !s.update_shelf_drag(info.id, d.window_point()) {
                tx.live_only();
            }
        }
        Phase::Up => {
            s.finish_shelf_drag(
                crate::start_menu::state::ShelfDragFinish {
                    item_id: info.id,
                    pointer: d.window_point(),
                    cancelled: d.cancelled(),
                },
                Some(tx),
            );
        }
    }
}

fn icon_badge_box(look: &KylverLook, fill: Color, child: El) -> El {
    row()
        .w(28.0)
        .h(28.0)
        .center()
        .radius(radius_px(look, 6.0))
        .fill(fill)
        .child(child)
}

fn tile_icon_center(
    tile: &PinnedTile,
    is_container: bool,
    selected: bool,
    look: &KylverLook,
) -> El {
    let kit = &look.kit;
    let icon = resolve_menu_item_icon(ItemIconQuery {
        kind: tile.kind,
        icon_id: &tile.icon,
        item_id: &tile.item_id,
        app_id: &tile.app_id,
        label: &tile.label,
        is_container,
        badge: tile.badge,
    });
    let inner = if icon.spec.branded_tile {
        icon_badge_box(
            look,
            kit.c.text_base,
            icons::render_icon(icon.spec.art, 18.0, look.transparency.opaque(look.bg_base)),
        )
    } else if icon.spec.name == IconName::AppWindow && !icon.explicit {
        let fg = if selected {
            look.text_accent
        } else {
            look.text_strong
        };
        let label = text(monogram_for(&tile.label))
            .font(scaled_font(
                look,
                TextStyle {
                    size: 11.0,
                    weight: 700.0,
                    ..kit.ty.small_medium
                },
            ))
            .color(fg);
        icon_badge_box(
            look,
            kit.alpha(look.accent, if selected { 0.24 } else { 0.14 }),
            label,
        )
    } else {
        let fg = if selected {
            kit.c.icon_accent
        } else {
            kit.c.icon_base
        };
        icon_badge_box(
            look,
            look.fill.tile,
            icons::render_icon(icon.spec.art, 18.0, fg),
        )
    };
    row().w_full().grow(1.0).center().a11y_hidden().child(inner)
}

fn tile_label_el(label: &str, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let label_h = (18.0 * look.font_scale().max(1.0)).round();
    row().w_full().h(label_h).center().child(
        text(label.to_owned())
            .font(scaled_font(
                look,
                TextStyle {
                    size: 11.5,
                    weight: if selected { 600.0 } else { 500.0 },
                    ..kit.ty.small
                },
            ))
            .color(if selected {
                kit.c.text_strong
            } else {
                kit.c.text_base
            })
            .truncate()
            .min_w(0.0),
    )
}

fn edit_controls_row(tile: &PinnedTile, spec: &TileSpec, look: &KylverLook) -> El {
    let kit = &look.kit;
    let id_prev = tile.item_id.clone();
    let id_next = tile.item_id.clone();
    let id_rm = tile.item_id.clone();
    let rm_label = tile.label.clone();

    let prev_btn = mini_icon_btn(
        look,
        MiniBtnSpec {
            key: pin_move_earlier_key(&tile.item_id),
            label: format!("Move {} earlier", tile.label),
            icon: IconName::ChevronLeft,
            disabled: !spec.can_earlier,
            danger: false,
            interactive: spec.interactive,
        },
        move |s, tx| {
            s.move_shelf_pin_by_id(&id_prev, -1, Some(tx));
        },
    );
    let next_btn = mini_icon_btn(
        look,
        MiniBtnSpec {
            key: pin_move_later_key(&tile.item_id),
            label: format!("Move {} later", tile.label),
            icon: IconName::ChevronRight,
            disabled: !spec.can_later,
            danger: false,
            interactive: spec.interactive,
        },
        move |s, tx| {
            s.move_shelf_pin_by_id(&id_next, 1, Some(tx));
        },
    );
    let rm_btn = mini_icon_btn(
        look,
        MiniBtnSpec {
            key: pin_remove_key(&tile.item_id),
            label: format!("Unpin {}", tile.label),
            icon: IconName::Trash,
            disabled: false,
            danger: true,
            interactive: spec.interactive,
        },
        move |s, tx| {
            s.unpin_item_with_feedback(&id_rm, &rm_label);
            tx.focus(QUERY_FIELD_KEY, true);
        },
    );

    let row_h = (20.0 * look.font_scale().max(1.0)).round();
    row()
        .w_full()
        .h(row_h)
        .center()
        .gap(4.0)
        .fill(Color::TRANSPARENT)
        .child(prev_btn)
        .child(rm_btn)
        .child(next_btn)
        .border(0.0, kit.c.border_muted)
}

struct MiniBtnSpec {
    key: String,
    label: String,
    icon: IconName,
    disabled: bool,
    danger: bool,
    interactive: bool,
}

fn mini_icon_btn(
    look: &KylverLook,
    spec: MiniBtnSpec,
    on_press: impl Fn(&mut StartMenuState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let fg = if spec.disabled {
        kit.c.text_weak
    } else if spec.danger {
        kit.c.danger.icon
    } else {
        kit.c.icon_base
    };
    let mut btn = row()
        .key(spec.key)
        .role("button")
        .label(spec.label.clone())
        .help(spec.label)
        .disabled(spec.disabled)
        .w(22.0)
        .h(18.0)
        .center()
        .radius(radius_px(look, 3.0))
        .fill(muted_pill_fill(look))
        .child(look.icon_el(spec.icon, 11.0, fg));
    if spec.interactive && !spec.disabled {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover(kit.c.hover)
            .press_fill(kit.c.pressed)
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, -1.0, kit.c.border_focus)
            .on_press(on_press);
    }
    btn
}
