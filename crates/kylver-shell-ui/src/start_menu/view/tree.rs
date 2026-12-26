// SPDX-License-Identifier: MIT

use kylver_kit::icons::{self, IconName};
use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::bounded_scroll_with_bar;
use kylver_services::launcher::{LauncherActionKind, RecentFile, RecentFilesStatus};
use rune::{
    Cursor, El, LiveRegion, PointerEvent, PointerPress, TextStyle, Tx, col, el, row, spacer, text,
};

use super::{
    ItemIconQuery, PinActionButton, RenderMode, app_icon_tile, apply_row_selection,
    attach_pin_a11y_action, badge_pill, content_viewport, inline_pin_button, radius_px,
    recent_file_icon, resolve_menu_item_icon, scaled_font, short_badge_label, startmenu_bar_look,
    theme_palette_swatch_el,
};
use crate::start_menu::state::{
    ContextMenuOrigin, MENU_VIEWPORT_KEY, RECENT_FOLDER_ID, StartMenuState, TreeRow, TreeRowKind,
    recent_notice_copy, tree_row_key,
};

const OMACAST_MENU_COL_WIDTH: f32 = 391.0;

pub(super) fn menu_column(
    state: &StartMenuState,
    look: &KylverLook,
    mode: RenderMode,
    compact: bool,
) -> El {
    let list_col = menu_rows(state, look, mode);
    let scrolled = match mode {
        RenderMode::Interactive => menu_viewport(state, look, list_col),
        RenderMode::Component => content_viewport(MENU_VIEWPORT_KEY, list_col)
            .role("listbox")
            .label("Browse menu"),
    };

    let column = col().key("startmenu-menu-col").h_full();
    if compact {
        return column
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(scrolled);
    }

    let col_header = if mode == RenderMode::Interactive && state.is_in_subfolder() {
        folder_header(state, look)
    } else {
        menu_header(look)
    };
    column
        .w(OMACAST_MENU_COL_WIDTH)
        .child(col_header)
        .child(scrolled)
}

pub(super) fn folder_back_button(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let title = state.menu_folder_title();
    row()
        .key("startmenu-menu-back")
        .role("button")
        .label(format!("Back from {title}"))
        .help(format!("Back from {title} (Backspace)"))
        .px(6.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .hover(kit.c.hover)
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .shrink()
        .min_w(0.0)
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            s.leave_menu_folder(Some(tx));
        })
        .child(look.icon_el(IconName::ChevronLeft, 13.0, kit.c.icon_accent))
        .child(
            text(title.to_uppercase())
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        )
}

fn folder_header(state: &StartMenuState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let back_btn = folder_back_button(state, look);

    let count = state.tree_rows.len();
    let count_label = if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    };

    super::column_header(look)
        .pl(10.0)
        .pr(16.0)
        .gap(8.0)
        .child(back_btn)
        .child(spacer())
        .child(
            text(count_label)
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
}

fn menu_header(look: &KylverLook) -> El {
    let kit = &look.kit;
    super::column_header(look).px(16.0).child(
        text("BROWSE")
            .key("startmenu-menu-heading")
            .font(scaled_font(look, look.ty.heading))
            .color(kit.c.text_weak),
    )
}

fn root_group(item_id: &str) -> Option<u8> {
    match item_id {
        "apps" | "windows" | RECENT_FOLDER_ID | "recent" => Some(0),
        "appearance" | "utilities" | "settings" => Some(1),
        "session" => Some(2),
        _ => None,
    }
}

fn group_divider(look: &KylverLook) -> El {
    el().w_full()
        .px(10.0)
        .py(4.0)
        .a11y_hidden()
        .child(el().w_full().h(1.0).fill(look.border_subtle))
}

fn menu_rows(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let kit = &look.kit;
    let mut list_col = col()
        .key("startmenu-menu-rows")
        .role("presentation")
        .w_full()
        .px(8.0)
        .pb(12.0)
        .gap(2.0);

    if state.tree_rows.is_empty() {
        list_col = list_col.child(
            row().px(10.0).py(12.0).child(
                text("No menu items available")
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            ),
        );
    } else {
        let in_root = !state.is_in_subfolder();
        let total = state.tree_rows.len();
        let mut prev_group = None;
        for (idx, item) in state.tree_rows.iter().enumerate() {
            if in_root {
                let curr_group = root_group(&item.item_id);
                if let (Some(prev), Some(curr)) = (prev_group, curr_group)
                    && prev != curr
                {
                    list_col = list_col.child(group_divider(look));
                }
                prev_group = curr_group.or(prev_group);
            }
            let selected = state.is_tree_row_selected(idx);

            let visual = tree_row_visual(
                item,
                TreeRowMeta {
                    selected,
                    recent_expanded: state.recent_expanded,
                    position: idx + 1,
                    total,
                },
                look,
                mode,
            );
            list_col = list_col.child(match mode {
                RenderMode::Interactive => bind_tree_row(visual, item, idx, look),
                RenderMode::Component => visual,
            });
        }
    }
    list_col
}

fn menu_viewport(state: &StartMenuState, look: &KylverLook, list_col: El) -> El {
    let viewport = content_viewport(MENU_VIEWPORT_KEY, list_col)
        .role("listbox")
        .label("Browse menu")
        .on_scroll_offset(state.menu_bar.watch())
        .preserve_focus_on_press(true);

    bounded_scroll_with_bar::<StartMenuState>(
        viewport,
        &state.menu_bar,
        "startmenu-menu-scrollbar",
        MENU_VIEWPORT_KEY,
        startmenu_bar_look(look),
    )
    .grow(1.0)
}

#[derive(Clone, Copy)]
struct TreeRowMeta {
    selected: bool,
    recent_expanded: bool,
    position: usize,
    total: usize,
}

fn tree_row_shell(item: &TreeRow, meta: TreeRowMeta, look: &KylverLook) -> El {
    let base_row_height = match &item.row_kind {
        TreeRowKind::RecentFile(_) => 42.0,
        TreeRowKind::RecentNotice(_) => 54.0,
        TreeRowKind::Menu | TreeRowKind::RecentFolder => 38.0,
    };
    let row_height = (base_row_height * look.font_scale().max(1.0)).round();
    let is_notice = matches!(item.row_kind, TreeRowKind::RecentNotice(_));
    let row_label = if is_notice {
        format!("{}. {}", item.label, item.description)
    } else {
        item.label.clone()
    };
    let row_el = row()
        .key(tree_row_key(&item.item_id))
        .role("option")
        .label(row_label)
        .position_in_set(meta.position, meta.total)
        .w_full()
        .min_h(row_height)
        .px(10.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 4.0));
    if is_notice {
        row_el.live_region(LiveRegion::Polite)
    } else {
        row_el
    }
}

fn tree_row_visual(item: &TreeRow, meta: TreeRowMeta, look: &KylverLook, mode: RenderMode) -> El {
    let TreeRowMeta {
        selected,
        recent_expanded,
        ..
    } = meta;
    let row_el = tree_row_shell(item, meta, look);

    let mut row_el = match &item.row_kind {
        TreeRowKind::RecentFolder => {
            let kit = &look.kit;
            let chevron = if recent_expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            let chevron_color = if selected || recent_expanded {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            };

            recent_folder(row_el.expanded(recent_expanded), item, look).child(look.icon_el(
                chevron,
                12.0,
                chevron_color,
            ))
        }
        TreeRowKind::RecentFile(file) => recent_file(row_el, file, selected, look),
        TreeRowKind::RecentNotice(_) => recent_notice(row_el, item, selected, look),
        TreeRowKind::Menu => menu_item(row_el, item, selected, look),
    };
    if mode == RenderMode::Interactive && matches!(item.row_kind, TreeRowKind::Menu) {
        row_el = row_el.child(inline_pin_button(
            look,
            PinActionButton {
                key: format!("startmenu-tree-pin-action-{}", item.item_id),
                item_id: &item.item_id,
                label: &item.label,
                pinned: item.pinned,
                selected,
            },
        ));
    }
    apply_row_selection(row_el, selected, look)
}

fn recent_folder(row_el: El, item: &TreeRow, look: &KylverLook) -> El {
    let kit = &look.kit;
    row_el
        .child(
            row()
                .w(26.0)
                .h(26.0)
                .center()
                .a11y_hidden()
                .child(look.icon_el(IconName::Clock, 16.0, kit.c.icon_accent)),
        )
        .child(
            text(item.label.clone())
                .font(scaled_font(
                    look,
                    TextStyle {
                        weight: kit.ty.ui_medium.weight,
                        ..kit.ty.ui_compact
                    },
                ))
                .color(kit.c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(item.child_count.to_string())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
}

fn recent_file(row_el: El, file: &RecentFile, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let icon_name = recent_file_icon(&file.name, file.is_dir);
    let file_tile = row()
        .w(24.0)
        .h(24.0)
        .center()
        .radius(radius_px(look, 4.0))
        .fill(look.fill.tile)
        .a11y_hidden()
        .child(look.icon_el(icon_name, 14.0, kit.c.icon_muted));

    let meta_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(file.name.clone())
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
                .color(kit.c.text_base)
                .truncate(),
        )
        .child(
            text(file.subtitle())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak)
                .truncate_middle(),
        );

    row_el.pl(24.0).child(file_tile).child(meta_col)
}

fn recent_notice(row_el: El, item: &TreeRow, selected: bool, look: &KylverLook) -> El {
    let status = match item.row_kind {
        TreeRowKind::RecentNotice(status) => status,
        _ => RecentFilesStatus::Empty,
    };
    let kit = &look.kit;
    let opens_settings = recent_notice_copy(status).opens_settings;
    let (icon_name, icon_color) = if status == RecentFilesStatus::Unavailable {
        (IconName::Warning, kit.c.danger.icon)
    } else {
        (IconName::Clock, kit.c.icon_muted)
    };
    let tile = row()
        .w(24.0)
        .h(24.0)
        .center()
        .radius(radius_px(look, 4.0))
        .fill(look.fill.tile)
        .a11y_hidden()
        .child(look.icon_el(icon_name, 14.0, icon_color));
    let meta_col = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(item.label.clone())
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
                .color(kit.c.text_base)
                .truncate(),
        )
        .child(
            text(item.description.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );
    let mut out = row_el.pl(24.0).py(6.0).child(tile).child(meta_col);
    if opens_settings {
        out = out.child(badge_pill("Settings", look, selected));
    }
    out
}

fn menu_item(row_el: El, item: &TreeRow, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let icon = resolve_menu_item_icon(ItemIconQuery {
        kind: item.kind,
        icon_id: &item.icon,
        item_id: &item.item_id,
        app_id: &item.app_id,
        label: &item.label,
        is_container: item.is_folder,
        badge: item.badge,
    });

    if !item.is_folder {
        let icon_tile = app_icon_tile(look, icon, &item.label, selected || item.active_theme);
        return app_row(row_el.child(icon_tile), item, selected, look);
    }
    let folder_icon = if item.parent_id == "root" || icon.explicit {
        icons::render_icon(icon.spec.art, 16.0, kit.c.icon_accent)
    } else {
        look.icon_el(IconName::Folder, 15.0, kit.c.icon_accent)
    };
    let chevron_color = if selected {
        kit.c.icon_accent
    } else {
        kit.c.icon_muted
    };

    let mut row_el = row_el
        .child(
            row()
                .w(26.0)
                .h(26.0)
                .center()
                .a11y_hidden()
                .child(folder_icon),
        )
        .child(
            text(item.label.clone())
                .font(scaled_font(
                    look,
                    TextStyle {
                        weight: kit.ty.ui_medium.weight,
                        ..kit.ty.ui_compact
                    },
                ))
                .color(kit.c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if item.pinned {
        row_el = row_el.child(badge_pill("PIN", look, true));
    }
    row_el
        .child(
            text(item.child_count.to_string())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        )
        .child(look.icon_el(IconName::ChevronRight, 12.0, chevron_color))
}

fn app_row(row_el: El, item: &TreeRow, selected: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut row_el = row_el.child(
        text(item.label.clone())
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
            .color(kit.c.text_base)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if let (LauncherActionKind::SwitchTheme { preset }, Some(palette)) =
        (&item.action_kind, item.theme_palette.as_ref())
    {
        row_el = row_el.child(theme_palette_swatch_el(
            preset,
            palette,
            item.active_theme,
            look,
        ));
    }

    if item.active_theme {
        row_el = row_el.child(look.icon_el(IconName::Check, 13.0, kit.c.icon_accent));
    }
    if item.pinned {
        row_el = row_el.child(badge_pill("PIN", look, true));
    }
    if let Some(badge) = short_badge_label(item.badge) {
        row_el = row_el.child(badge_pill(badge, look, false));
    }
    row_el
}

fn bind_tree_row(mut row_el: El, item: &TreeRow, idx: usize, look: &KylverLook) -> El {
    let kit = &look.kit;
    let interactive_cursor = !matches!(item.action_kind, LauncherActionKind::None);
    if interactive_cursor {
        row_el = row_el.cursor(Cursor::Pointer).press_fill(kit.c.pressed);
    }
    row_el = row_el
        .on_pointer_move_local(
            move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                if !s.hover_tree_row(idx, ev.window()) {
                    tx.live_only();
                }
            },
        )
        .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
            let shift_held = tx.mods().shift;
            s.select_tree_row(idx);
            s.activate_tree_row_with_shift(idx, shift_held, Some(tx));
        });

    if matches!(item.row_kind, TreeRowKind::Menu) {
        let ctx_id = item.item_id.clone();
        let ctx_label = item.label.clone();
        let is_container = item.is_folder;
        row_el = attach_pin_a11y_action(
            row_el.hover_group(),
            &item.item_id,
            &item.label,
            item.pinned,
        )
        .on_secondary_press(
            move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                s.select_tree_row(idx);
                s.open_context_menu(
                    ctx_id.clone(),
                    ctx_label.clone(),
                    is_container,
                    ContextMenuOrigin::MenuItem,
                    point,
                );
            },
        );
    }

    row_el
}
