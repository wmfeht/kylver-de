// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_services::launcher::{MenuKind, pin_slot_label};
use rune::{
    Color, Cursor, Drag, El, Phase, PointerEvent, PointerPress, TextStyle, Tx, col, el, row,
    spacer, text,
};
use rune_kit::TableStyle;

use super::{
    IconTileSpec, ItemIconQuery, RenderMode, attach_hide_a11y_action, control_surface_fill,
    muted_pill_fill, radius_px, render_resolved_app_icon, scaled_font,
};
use crate::start_menu::state::{
    ActiveShelfDrag, ContextMenuOrigin, ContextMenuState, PinnedTile, QUERY_FIELD_KEY,
    SHELF_BOTTOM_INSET, SHELF_COLUMNS, SHELF_CONTAINER_KEY, SHELF_GAP, SHELF_INSET_X,
    SHELF_TOP_INSET, StartMenuState, format_pin_shortcut, is_hideable_app, pin_grip_key,
    pin_move_earlier_key, pin_move_later_key, pin_remove_key, pinned_tile_key,
    shelf_tile_height_for_scale,
};

pub(super) fn shelf_body(
    state: &StartMenuState,
    look: &KylverLook,
    mode: RenderMode,
    panel_w: f32,
) -> El {
    let interactive = mode == RenderMode::Interactive;
    let container_w = (panel_w - SHELF_INSET_X * 2.0).max(0.0);
    let body_content = if state.pinned_tiles.is_empty() {
        empty_shelf(look, interactive)
    } else {
        shelf_grid(state, look, interactive, container_w)
    };
    col()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .px(SHELF_INSET_X)
        .pt(SHELF_TOP_INSET)
        .pb(SHELF_BOTTOM_INSET)
        .child(body_content)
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

fn shelf_tile_geometry(container_w: f32, tile_h: f32, slot_idx: usize) -> [f32; 4] {
    let col_idx = (slot_idx % SHELF_COLUMNS) as f32;
    let row_idx = (slot_idx / SHELF_COLUMNS) as f32;
    let tile_w =
        ((container_w - SHELF_GAP * (SHELF_COLUMNS - 1) as f32) / SHELF_COLUMNS as f32).max(0.0);
    let x = col_idx * (tile_w + SHELF_GAP);
    let y = row_idx * (tile_h + SHELF_GAP);
    [x, y, tile_w, tile_h]
}

fn live_slot_shortcut(slot_idx: usize) -> Option<&'static str> {
    u8::try_from(slot_idx + 1).ok().and_then(pin_slot_label)
}

fn lifted_tile_fill(look: &KylverLook) -> Color {
    let base = look.bg_raised;
    let tint = look.accent;
    let t = if look.kit.dark { 0.22 } else { 0.14 };
    Color {
        r: base.r + (tint.r - base.r) * t,
        g: base.g + (tint.g - base.g) * t,
        b: base.b + (tint.b - base.b) * t,
        a: 1.0,
    }
}

struct ShelfGridCtx<'a> {
    state: &'a StartMenuState,
    look: &'a KylverLook,
    interactive: bool,
    container_w: f32,
    tile_h: f32,
    drag: Option<&'a ActiveShelfDrag>,
}

fn slot_indices_for_order(order: &[usize], total: usize) -> Vec<usize> {
    let mut slot_of = vec![0usize; total];
    for (slot_idx, &tile_idx) in order.iter().enumerate() {
        if let Some(slot) = slot_of.get_mut(tile_idx) {
            *slot = slot_idx;
        }
    }
    slot_of
}

fn shelf_gap_layer(ctx: &ShelfGridCtx<'_>, slot_of: &[usize]) -> El {
    let Some(active) = ctx.drag else {
        return el()
            .key("startmenu-shelf-drop-gap-slot")
            .w(0.0)
            .h(0.0)
            .a11y_hidden();
    };
    let gap_slot = slot_of.get(active.source_index).copied().unwrap_or(0);
    let rel = shelf_tile_geometry(ctx.container_w, ctx.tile_h, gap_slot);
    let pointer_in_shelf = ctx
        .state
        .shelf_drag
        .pointer_in_bounds(active.pointer_window);
    drag_gap_overlay(rel, pointer_in_shelf, ctx.look)
}

fn shelf_tile_item(ctx: &ShelfGridCtx<'_>, tile_idx: usize, slot_of: &[usize]) -> El {
    let tiles = &ctx.state.pinned_tiles;
    let total = tiles.len();
    let tile = &tiles[tile_idx];
    let is_dragging = ctx.drag.is_some_and(|d| d.item_id == tile.item_id);
    let slot_idx = if is_dragging {
        tile_idx
    } else {
        slot_of[tile_idx]
    };
    let rel = shelf_tile_geometry(ctx.container_w, ctx.tile_h, slot_idx);
    let shortcut = if ctx.drag.is_some() {
        live_slot_shortcut(slot_idx)
    } else {
        tile.shortcut
    };
    let spec = TileSpec {
        tile_idx,
        total,
        selected: ctx.drag.is_none() && ctx.state.is_pinned_tile_selected(tile_idx),
        editing: ctx.state.edit_pins,
        interactive: ctx.interactive,
        is_dragging,
        can_earlier: tile_idx > 0 && ctx.state.can_move_shelf_tile(tile_idx, -1),
        can_later: tile_idx + 1 < total && ctx.state.can_move_shelf_tile(tile_idx, 1),
        shortcut,
    };
    let motion = if is_dragging {
        rune::Spring::NONE
    } else {
        super::view_motion(ctx.look)
    };
    shelf_tile(tile, spec, ctx.look)
        .motion(motion)
        .pin(Some(rel[0]), Some(rel[1]), None, None)
        .w(rel[2])
        .h(rel[3])
}

fn shelf_drag_ghost_layer(ctx: &ShelfGridCtx<'_>) -> Option<El> {
    let active = ctx.drag?;
    let dragged_tile = ctx.state.pinned_tiles.get(active.source_index)?;
    let origin = ctx
        .state
        .shelf_drag
        .shelf_rect()
        .map_or([0.0, 0.0], |r| [r[0], r[1]]);
    let tile_rect = shelf_tile_geometry(ctx.container_w, ctx.tile_h, active.source_index);
    Some(floating_drag_tile(
        FloatingDragSpec {
            tile: dragged_tile,
            drag: active,
            tile_rect,
            shelf_origin: origin,
            drag_state: &ctx.state.shelf_drag,
        },
        ctx.look,
    ))
}

fn shelf_grid(
    state: &StartMenuState,
    look: &KylverLook,
    interactive: bool,
    container_w: f32,
) -> El {
    let total = state.pinned_tiles.len();
    let rows_needed = usize::from(total > SHELF_COLUMNS) + 1;
    let tile_h = shelf_tile_height_for_scale(look.font_scale());
    let grid_h = rows_needed as f32 * tile_h + rows_needed.saturating_sub(1) as f32 * SHELF_GAP;
    let order = state.shelf_drag.visual_order(total);
    let slot_of = slot_indices_for_order(&order, total);
    let drag = interactive
        .then(|| state.shelf_drag.active.as_ref().filter(|d| d.dragging))
        .flatten();
    let ctx = ShelfGridCtx {
        state,
        look,
        interactive,
        container_w,
        tile_h,
        drag,
    };

    let mut container = (0..total).fold(
        col()
            .key(SHELF_CONTAINER_KEY)
            .role("listbox")
            .label("Pinned applications shelf")
            .w_full()
            .h(grid_h)
            .child(shelf_gap_layer(&ctx, &slot_of)),
        |c, tile_idx| c.child(shelf_tile_item(&ctx, tile_idx, &slot_of)),
    );
    if let Some(ghost) = shelf_drag_ghost_layer(&ctx) {
        container = container.child(ghost);
    }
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

fn drag_gap_overlay(rel: [f32; 4], pointer_in_shelf: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let (border_w, border_color) = if pointer_in_shelf {
        (1.5, kit.c.border_focus)
    } else {
        (1.0, kit.c.border_muted)
    };
    let mut gap = col()
        .key("startmenu-shelf-drop-gap")
        .motion(super::view_motion(look))
        .pin(Some(rel[0]), Some(rel[1]), None, None)
        .w(rel[2])
        .h(rel[3])
        .radius(radius_px(look, 6.0))
        .fill(kit.alpha(look.bg_base, 0.72))
        .border(border_w, border_color)
        .border_dash(4.0, 3.0)
        .inert()
        .a11y_hidden();
    if pointer_in_shelf {
        gap = gap.child(
            el().key("startmenu-shelf-drop-marker")
                .pin(Some(-5.5), Some(4.0), None, Some(4.0))
                .w(3.0)
                .radius(radius_px(look, 2.0))
                .fill(kit.c.border_focus)
                .a11y_hidden(),
        );
    }
    gap
}

struct FloatingDragSpec<'a> {
    tile: &'a PinnedTile,
    drag: &'a ActiveShelfDrag,
    tile_rect: [f32; 4],
    shelf_origin: [f32; 2],
    drag_state: &'a crate::start_menu::state::PinShelfDragState,
}

fn floating_drag_tile(spec: FloatingDragSpec<'_>, look: &KylverLook) -> El {
    let kit = &look.kit;
    let tile = spec.tile;
    let drag = spec.drag;
    let grab = spec.drag_state.grab_offset(drag);
    let rel_x = (drag.pointer_window[0] - grab[0]) - spec.shelf_origin[0];
    let rel_y = (drag.pointer_window[1] - grab[1]) - spec.shelf_origin[1];
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let target_slot = drag.target_index.unwrap_or(drag.source_index);
    let shortcut = live_slot_shortcut(target_slot);
    let shadow_color = kit.alpha(Color::BLACK, if kit.dark { 0.50 } else { 0.25 });
    let top_h = (16.0 * look.font_scale().max(1.0)).round();
    let mut top = row().w_full().h(top_h).items_center().child(spacer());
    if let Some(sc) = shortcut {
        top = top.child(shortcut_badge_text(sc, true, look));
    }
    col()
        .key("startmenu-shelf-drag-ghost")
        .motion(rune::Spring::NONE)
        .pin(Some(rel_x), Some(rel_y), None, None)
        .w(spec.tile_rect[2])
        .h(spec.tile_rect[3])
        .px(8.0)
        .py(6.0)
        .gap(4.0)
        .radius(radius_px(look, 6.0))
        .fill(lifted_tile_fill(look))
        .border(1.5, kit.c.border_focus)
        .shadow(8.0, 20.0, shadow_color)
        .inert()
        .a11y_hidden()
        .child(top)
        .child(tile_icon_center(tile, is_container, true, look))
        .child(tile_label_el(&tile.label, true, look))
}

struct TileSpec {
    tile_idx: usize,
    total: usize,
    selected: bool,
    editing: bool,
    interactive: bool,
    is_dragging: bool,
    can_earlier: bool,
    can_later: bool,
    shortcut: Option<&'static str>,
}

fn tile_card_colors(spec: &TileSpec, look: &KylverLook) -> (Color, Color, f32) {
    let kit = &look.kit;
    if spec.is_dragging {
        return (Color::TRANSPARENT, Color::TRANSPARENT, 0.0);
    }
    let fill = if spec.selected {
        TableStyle::from_kit(kit).selected
    } else {
        control_surface_fill(look)
    };
    let border = if spec.selected {
        kit.c.border_focus
    } else {
        kit.c.border_muted
    };
    (fill, border, if spec.selected { 1.5 } else { 1.0 })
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
    let mut card = card
        .cursor(Cursor::Pointer)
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
        );
    if is_hideable_app(tile.kind, &tile.app_id) {
        card = attach_hide_a11y_action(card, &tile.item_id, &tile.label);
    }
    card
}

fn shelf_tile(tile: &PinnedTile, spec: TileSpec, look: &KylverLook) -> El {
    let is_container = matches!(tile.kind, MenuKind::Menu | MenuKind::Link);
    let shortcut_label = spec.shortcut.map(format_pin_shortcut);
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
        card = card.layer_opacity(0.0);
    }
    if spec.interactive {
        attach_tile_handlers(card, tile, &spec, look)
    } else {
        card
    }
}

struct GripSpec<'a> {
    tile: &'a PinnedTile,
    source_index: usize,
    interactive: bool,
    is_dragging: bool,
}

fn drag_grip_handle(spec: GripSpec<'_>, look: &KylverLook) -> El {
    let kit = &look.kit;
    let tile = spec.tile;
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
        let source_index = spec.source_index;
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
    grip
}

fn shortcut_badge_text(sc: &str, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    text(sc.to_owned())
        .font(scaled_font(
            look,
            TextStyle {
                size: 9.5,
                weight: 600.0,
                ..kit.ty.small_medium
            },
        ))
        .color(if selected {
            kit.c.text_accent
        } else {
            kit.c.text_weak
        })
        .a11y_hidden()
}

fn tile_top_row(
    tile: &PinnedTile,
    spec: &TileSpec,
    shortcut_label: Option<&str>,
    look: &KylverLook,
) -> El {
    let grip = drag_grip_handle(
        GripSpec {
            tile,
            source_index: spec.tile_idx,
            interactive: spec.interactive,
            is_dragging: spec.is_dragging,
        },
        look,
    );
    let top_h = (16.0 * look.font_scale().max(1.0)).round();
    let mut top = row()
        .w_full()
        .h(top_h)
        .items_center()
        .child(grip)
        .child(spacer());
    if let Some(sc) = shortcut_label {
        top = top.child(shortcut_badge_text(sc, spec.selected, look));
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

fn tile_icon_center(
    tile: &PinnedTile,
    is_container: bool,
    selected: bool,
    look: &KylverLook,
) -> El {
    let inner = render_resolved_app_icon(
        look,
        ItemIconQuery {
            kind: tile.kind,
            icon_id: &tile.icon,
            item_id: &tile.item_id,
            app_id: &tile.app_id,
            label: &tile.label,
            is_container,
            badge: tile.badge,
            icon_override: tile.icon_override.as_deref(),
            color_override: tile.color_override.as_deref(),
        },
        IconTileSpec::new(30.0, 24.0, selected).unboxed(),
    );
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
