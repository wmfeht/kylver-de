// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::bounded_scroll_with_bar;
use kylver_services::ThemePaletteSummary;
use kylver_services::launcher::{DisplayRow, LauncherActionKind, MenuKind};
use rune::{
    Cursor, El, Family, LiveRegion, PointerEvent, PointerPress, TextStyle, Tx, col, row, spacer,
    text,
};

use super::{
    ItemIconQuery, PinActionButton, RenderMode, app_icon_tile, apply_row_selection,
    attach_pin_a11y_action, badge_pill, content_viewport, control_surface_fill, inline_pin_button,
    muted_pill_fill, radius_px, recent_file_icon, resolve_menu_item_icon, scaled_font,
    short_badge_label, startmenu_bar_look, theme_palette_swatch_el,
};
use crate::readable_accent_ink;
use crate::start_menu::state::{
    ContextMenuOrigin, LIST_VIEWPORT_KEY, RowActionVerb, SearchRow, SearchSection, StartMenuState,
    ViewMode, is_pinnable_kind, row_element_key,
};

#[derive(Clone, Copy)]
enum ListRowTarget {
    Search,
    Browse,
}

pub(super) struct Lists<'a> {
    pub(super) state: &'a StartMenuState,
    pub(super) look: &'a KylverLook,
    pub(super) mode: RenderMode,
}

impl Lists<'_> {
    fn visible_rows<'a, T>(&self, rows: &'a [T]) -> &'a [T] {
        match self.mode {
            RenderMode::Component => &rows[..rows.len().min(12)],
            RenderMode::Interactive => rows,
        }
    }

    fn rows(key: &'static str) -> El {
        col()
            .key(key)
            .role("presentation")
            .w_full()
            .px(12.0)
            .gap(2.0)
    }

    fn browse_header(&self, breadcrumbs: &[String], trailing: El) -> El {
        let trail = breadcrumbs_trail(breadcrumbs, self.look, self.mode);
        row()
            .key("startmenu-browse-header")
            .w_full()
            .px(12.0)
            .pt(10.0)
            .pb(6.0)
            .gap(8.0)
            .items_center()
            .child(trail)
            .child(spacer())
            .child(trailing)
    }

    pub(super) fn browse(&self, breadcrumbs: &[String]) -> El {
        let state = self.state;
        let look = self.look;
        let kit = &look.kit;
        let count_el = text(format!("{} items", state.browse_rows.len()))
            .font(scaled_font(look, kit.ty.small))
            .color(kit.c.text_weak);
        let route_header = self.browse_header(breadcrumbs, count_el);

        if self.mode == RenderMode::Interactive && state.browse_rows.is_empty() {
            return col().w_full().grow(1.0).child(route_header).child(
                col().w_full().grow(1.0).center().child(
                    text("No items in this view")
                        .role("status")
                        .live_region(LiveRegion::Polite)
                        .font(scaled_font(look, kit.ty.ui))
                        .color(kit.c.text_weak),
                ),
            );
        }

        let total = state.browse_rows.len();
        let mut list_col = Self::rows("startmenu-browse-rows").pb(12.0);
        for (idx, item) in self.visible_rows(&state.browse_rows).iter().enumerate() {
            list_col = list_col.child(self.display_row(item, (idx, total), ListRowTarget::Browse));
        }
        col()
            .key("startmenu-browse-body")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .child(route_header)
            .child(self.viewport("Browse items".to_owned(), list_col))
    }

    fn scoped_search(&self) -> Option<(&str, &[String], String)> {
        if self.state.is_command_mode() {
            return None;
        }
        match &self.state.mode {
            ViewMode::Browse { route, breadcrumbs } => Some((
                route.as_str(),
                breadcrumbs.as_slice(),
                self.state.header_title(),
            )),
            ViewMode::Home => None,
        }
    }

    fn search_rows_list(&self) -> El {
        let total = self.state.search_rows.len();
        let mut list_col = Self::rows("startmenu-search-rows").py(8.0);
        let mut last_section: Option<SearchSection> = None;
        for (idx, SearchRow { section, row }) in self
            .visible_rows(&self.state.search_rows)
            .iter()
            .enumerate()
        {
            if last_section != Some(*section) {
                list_col = list_col.child(section_label(section.title(), self.look));
                last_section = Some(*section);
            }
            list_col = list_col.child(self.display_row(row, (idx, total), ListRowTarget::Search));
        }
        list_col
    }

    fn search_header_trailing(&self, count: usize) -> El {
        let count_text = match count {
            1 => "1 match".to_owned(),
            n => format!("{n} matches"),
        };
        let mut trailing = row().gap(8.0).items_center().shrink().child(
            text(count_text)
                .font(scaled_font(self.look, self.look.kit.ty.small))
                .color(self.look.kit.c.text_weak),
        );
        if count > 0 {
            trailing = trailing.child(search_everywhere_button(
                self.look, self.mode, "Ctrl+↵", false,
            ));
        }
        trailing
    }

    pub(super) fn search(&self) -> El {
        let state = self.state;
        let scoped = self.scoped_search();
        let body = if state.search_rows.is_empty() {
            let scope_empty = scoped
                .as_ref()
                .map(|(route, _, title)| (*route, title.as_str()));
            search_empty_state(state.is_command_mode(), scope_empty, self.look, self.mode)
        } else {
            let list_label = scoped.as_ref().map_or_else(
                || "Search results".to_owned(),
                |(_, _, t)| format!("Search results in {t}"),
            );
            self.viewport(list_label, self.search_rows_list())
        };

        let Some((_, breadcrumbs, _)) = scoped else {
            return body;
        };
        let trailing = self.search_header_trailing(state.search_rows.len());
        col()
            .key("startmenu-search-body")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .child(self.browse_header(breadcrumbs, trailing))
            .child(body)
    }

    fn viewport(&self, label: String, content: El) -> El {
        let key = LIST_VIEWPORT_KEY;
        let viewport = content_viewport(key, content).role("listbox").label(label);
        if self.mode == RenderMode::Component {
            return viewport;
        }
        let state = self.state;
        let look = self.look;
        let viewport = viewport
            .on_scroll_offset(state.list_bar.watch())
            .preserve_focus_on_press(true);

        bounded_scroll_with_bar::<StartMenuState>(
            viewport,
            &state.list_bar,
            "startmenu-list-scrollbar",
            key,
            startmenu_bar_look(look),
        )
        .grow(1.0)
    }

    fn display_row(
        &self,
        item: &DisplayRow,
        (idx, total): (usize, usize),
        target: ListRowTarget,
    ) -> El {
        let active = match target {
            ListRowTarget::Search => self.state.is_search_row_selected(idx),
            ListRowTarget::Browse => self.state.is_browse_row_selected(idx),
        };
        let verb = self.state.row_action_verb(item);
        let row = ListRow {
            item,
            verb: &verb,
            idx,
            total,
            active,
            look: self.look,
        };
        let theme = row_theme_preview(self.state, &item.action_kind);
        match self.mode {
            RenderMode::Interactive => row.interactive(theme, target),
            RenderMode::Component => row.visual(theme, false),
        }
    }
}

fn breadcrumbs_trail(breadcrumbs: &[String], look: &KylverLook, mode: RenderMode) -> El {
    let kit = &look.kit;

    let mut home = row().key("startmenu-crumb-home");
    if mode == RenderMode::Interactive {
        home = home.role("button").label("Home");
    }
    home = home.px(6.0).py(2.0).radius(radius_px(look, 4.0));
    if mode == RenderMode::Interactive {
        home = home
            .hover(kit.c.hover)
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| s.return_home(Some(tx)));
    }
    let mut trail = row().shrink().min_w(0.0).gap(4.0).items_center().child(
        home.child(
            text("HOME")
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        ),
    );

    let last_idx = breadcrumbs.len().saturating_sub(1);
    for (idx, crumb) in breadcrumbs.iter().enumerate() {
        let is_last = idx == last_idx;
        trail = trail.child(look.icon_el(IconName::ChevronRight, 11.0, kit.c.icon_muted));
        let mut crumb_el = row()
            .key(format!("startmenu-crumb-{idx}"))
            .px(6.0)
            .py(2.0)
            .radius(radius_px(look, 4.0))
            .child(
                text(crumb.to_uppercase())
                    .font(scaled_font(look, look.ty.heading))
                    .color(if is_last {
                        kit.c.text_base
                    } else {
                        kit.c.text_weak
                    }),
            );
        if mode == RenderMode::Interactive && !is_last {
            crumb_el = crumb_el
                .role("button")
                .label(crumb.clone())
                .hover(kit.c.hover)
                .focus_ring(2.0, -2.0, kit.c.border_focus)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
                    s.jump_to_breadcrumb(idx, Some(tx));
                });
        }
        trail = trail.child(crumb_el);
    }
    trail
}

fn search_everywhere_button(
    look: &KylverLook,
    mode: RenderMode,
    shortcut: &'static str,
    primary: bool,
) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if primary {
        (
            kit.alpha(look.accent, 0.16),
            kit.alpha(look.border_accent, 0.45),
            kit.c.text_accent,
        )
    } else {
        (muted_pill_fill(look), kit.c.border_muted, kit.c.text_base)
    };
    let mut btn = row()
        .key("startmenu-search-everywhere-btn")
        .role("button")
        .label("Search everywhere")
        .px(if primary { 12.0 } else { 8.0 })
        .py(if primary { 6.0 } else { 3.0 })
        .gap(6.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(
            IconName::Search,
            if primary { 13.0 } else { 11.0 },
            if primary {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            },
        ))
        .child(
            text("Search everywhere")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(fg),
        )
        .child(badge_pill(shortcut, look, primary));
    if mode == RenderMode::Interactive {
        btn = btn
            .hover(kit.c.hover)
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
                s.search_everywhere(Some(tx));
            });
    }
    btn
}

fn scoped_empty_detail(route: &str, scope: &str) -> String {
    match route {
        "windows" => "Only open windows were searched.".to_owned(),
        "apps" => "Only installed apps were searched.".to_owned(),
        "recent" => "Only recent files were searched.".to_owned(),
        _ => format!("Only items in {scope} were searched."),
    }
}

fn search_empty_state(
    command_mode: bool,
    scope: Option<(&str, &str)>,
    look: &KylverLook,
    mode: RenderMode,
) -> El {
    let kit = &look.kit;
    let (icon, message) = if command_mode {
        (
            IconName::Terminal,
            "Type a command to run · Tab completes $PATH · Shift+Enter runs in terminal".to_owned(),
        )
    } else if let Some((_, scope_label)) = scope {
        (IconName::Search, format!("No matches in {scope_label}"))
    } else {
        (
            IconName::Search,
            "No matching apps, open windows, files, or actions".to_owned(),
        )
    };
    let mut empty = col()
        .key("startmenu-search-empty")
        .w_full()
        .grow(1.0)
        .px(24.0)
        .center()
        .gap(6.0)
        .child(look.icon_el(icon, 22.0, kit.c.icon_muted))
        .child(
            text(message)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(scaled_font(look, kit.ty.ui))
                .color(kit.c.text_weak),
        );
    if let Some((route, scope_label)) = scope {
        empty = empty
            .child(
                text(scoped_empty_detail(route, scope_label))
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            )
            .child(
                row()
                    .pt(6.0)
                    .child(search_everywhere_button(look, mode, "↵", true)),
            );
    }
    empty
}

fn section_label(label: &str, look: &KylverLook) -> El {
    row().w_full().px(10.0).pt(8.0).pb(4.0).child(
        text(label.to_owned())
            .font(scaled_font(look, look.ty.heading))
            .color(look.kit.c.text_weak),
    )
}

fn calculator_result_card_visual(
    item: &DisplayRow,
    (idx, total): (usize, usize),
    active: bool,
    look: &KylverLook,
) -> El {
    let copyable = matches!(item.action_kind, LauncherActionKind::CopyText { .. });
    if !copyable {
        return calculator_error_card_visual(item, (idx, total), active, look);
    }

    let kit = &look.kit;
    let c = &kit.c;

    let card_fill = if active {
        kit.alpha(c.bg_accent, 0.12)
    } else {
        control_surface_fill(look)
    };
    let card_border = if active {
        look.border_accent
    } else {
        c.border_muted
    };
    let tile_ink = readable_accent_ink(look, card_fill, c.bg_accent, c.bg_accent, c.bg_accent);

    let icon_tile = row()
        .w(40.0)
        .h(40.0)
        .center()
        .radius(radius_px(look, 8.0))
        .fill(c.bg_accent)
        .a11y_hidden()
        .child(look.icon_el(IconName::Calculator, 20.0, tile_ink));

    let center_col = calculator_text(item, look);
    let copy_pill = copy_hint(idx, active, look);
    let a11y_label = if item.detail.is_empty() {
        item.label.clone()
    } else {
        format!("{} {}", item.detail, item.label)
    };

    row()
        .key(row_element_key(idx))
        .role("option")
        .a11y_selected(active)
        .label(a11y_label)
        .position_in_set(idx + 1, total)
        .w_full()
        .min_h(72.0)
        .px(16.0)
        .py(12.0)
        .gap(14.0)
        .items_center()
        .radius(radius_px(look, 8.0))
        .fill(card_fill)
        .border(1.0, card_border)
        .child(icon_tile)
        .child(center_col)
        .child(copy_pill)
}

fn calculator_error_card_visual(
    item: &DisplayRow,
    (idx, total): (usize, usize),
    active: bool,
    look: &KylverLook,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;

    let fill_alpha = match (active, kit.dark) {
        (true, true) => 0.14,
        (true, false) => 0.10,
        (false, _) => 0.06,
    };
    let card_border = if active {
        look.border_danger
    } else {
        c.border_muted
    };
    let icon_tile = row()
        .w(40.0)
        .h(40.0)
        .center()
        .radius(radius_px(look, 8.0))
        .fill(kit.alpha(c.danger.fg, if kit.dark { 0.22 } else { 0.16 }))
        .a11y_hidden()
        .child(look.icon_el(IconName::Error, 20.0, c.danger.icon));

    let a11y_label = if item.detail.is_empty() {
        item.label.clone()
    } else {
        format!("{} {}", item.label, item.detail)
    };

    row()
        .key(row_element_key(idx))
        .role("option")
        .a11y_selected(active)
        .label(a11y_label)
        .position_in_set(idx + 1, total)
        .w_full()
        .min_h(72.0)
        .px(16.0)
        .py(12.0)
        .gap(14.0)
        .items_center()
        .radius(radius_px(look, 8.0))
        .fill(kit.alpha(c.danger.fg, fill_alpha))
        .border(1.0, card_border)
        .child(icon_tile)
        .child(calculator_error_text(item, look))
}

fn calculator_error_text(item: &DisplayRow, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut center_col = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(item.label.clone())
            .font(scaled_font(look, kit.ty.ui_medium))
            .color(c.danger.fg)
            .truncate(),
    );
    if !item.detail.is_empty() {
        center_col = center_col.child(
            text(item.detail.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(c.text_muted)
                .truncate(),
        );
    }
    if !item.path.is_empty() {
        center_col = center_col.child(
            text(item.path.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(c.text_weak)
                .truncate(),
        );
    }
    center_col
}

fn calculator_text(item: &DisplayRow, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut center_col = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(item.label.clone())
            .font(scaled_font(
                look,
                TextStyle {
                    size: 20.0,
                    weight: 700.0,
                    ..kit.ty.ui
                }
                .lh(26.0),
            ))
            .color(c.text_strong)
            .truncate(),
    );

    if !item.detail.is_empty() {
        center_col = center_col.child(
            text(item.detail.clone())
                .font(scaled_font(look, kit.ty.small))
                .color(c.text_muted)
                .truncate(),
        );
    }

    if !item.path.is_empty() {
        center_col = center_col.child(
            text(item.path.clone())
                .font(scaled_font(
                    look,
                    TextStyle {
                        size: 11.0,
                        ..kit.ty.small
                    }
                    .family(Family::Mono),
                ))
                .color(c.text_weak)
                .truncate(),
        );
    }
    center_col
}

fn copy_hint(idx: usize, active: bool, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    row()
        .key(format!("startmenu-calc-copy-pill-{idx}"))
        .px(8.0)
        .py(4.0)
        .gap(5.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(if active {
            kit.alpha(c.bg_accent, 0.16)
        } else {
            muted_pill_fill(look)
        })
        .border(
            1.0,
            if active {
                kit.alpha(look.border_accent, 0.45)
            } else {
                c.border_muted
            },
        )
        .a11y_hidden()
        .child(look.icon_el(
            IconName::Copy,
            12.0,
            if active { c.icon_accent } else { c.icon_muted },
        ))
        .child(
            text("Enter to copy")
                .font(scaled_font(look, kit.ty.small))
                .color(if active { c.text_accent } else { c.text_weak }),
        )
}

type ThemePreview<'a> = (bool, Option<(&'a str, &'a ThemePaletteSummary)>);

fn row_theme_preview<'a>(
    state: &'a StartMenuState,
    action_kind: &'a LauncherActionKind,
) -> ThemePreview<'a> {
    match action_kind {
        LauncherActionKind::SwitchTheme { preset } => (
            state.is_active_theme(preset),
            state
                .theme_palette_for(preset)
                .map(|palette| (preset.as_str(), palette)),
        ),
        _ => (false, None),
    }
}

struct RowTrailing<'a> {
    theme_preview: Option<(&'a str, &'a ThemePaletteSummary)>,
    active_theme: bool,
    show_pin_button: bool,
    is_container: bool,
}

struct ListRow<'a> {
    item: &'a DisplayRow,
    verb: &'a RowActionVerb,
    idx: usize,
    total: usize,
    active: bool,
    look: &'a KylverLook,
}

impl ListRow<'_> {
    fn visual(&self, (active_theme, theme_preview): ThemePreview<'_>, show_pin_button: bool) -> El {
        let Self {
            item,
            verb,
            idx,
            total,
            active,
            look,
        } = *self;
        if item.kind == MenuKind::Calculator {
            return calculator_result_card_visual(item, (idx, total), active, look);
        }

        let has_detail = !verb.row_detail.is_empty();
        let base_height = if has_detail { 46.0 } else { 38.0 };
        let height = (base_height * look.font_scale().max(1.0)).round();
        let is_container = matches!(item.kind, MenuKind::Menu | MenuKind::Link);
        let a11y_label = row_a11y_label(item, verb);

        let tile = self.icon(is_container, active_theme);
        let text_col = self.text(has_detail);
        let row_el = row()
            .key(row_element_key(idx))
            .role("option")
            .label(a11y_label.to_owned())
            .position_in_set(idx + 1, total)
            .w_full()
            .min_h(height)
            .px(10.0)
            .gap(10.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .child(tile)
            .child(text_col);

        let row_el = self.append_row_trailing(
            row_el,
            RowTrailing {
                theme_preview,
                active_theme,
                show_pin_button,
                is_container,
            },
        );
        apply_row_selection(row_el, active, look)
    }

    fn append_row_trailing(&self, mut row_el: El, trailing: RowTrailing<'_>) -> El {
        let Self {
            item, active, look, ..
        } = *self;
        let kit = &look.kit;

        if let Some((preset, palette)) = trailing.theme_preview {
            row_el = row_el.child(theme_palette_swatch_el(
                preset,
                palette,
                trailing.active_theme,
                look,
            ));
        }
        if trailing.active_theme {
            row_el = row_el.child(look.icon_el(IconName::Check, 13.0, kit.c.icon_accent));
        }
        if item.pinned {
            row_el = row_el.child(badge_pill("PIN", look, true));
        }
        row_el = with_badge(row_el, item, look);
        if trailing.show_pin_button {
            row_el = row_el.child(inline_pin_button(
                look,
                PinActionButton {
                    key: format!("startmenu-row-pin-action-{}", item.item_id),
                    item_id: &item.item_id,
                    label: &item.label,
                    pinned: item.pinned,
                    selected: active,
                },
            ));
        }
        if trailing.is_container {
            let chevron_color = if active {
                kit.c.icon_accent
            } else {
                kit.c.icon_muted
            };
            row_el = row_el.child(look.icon_el(IconName::ChevronRight, 13.0, chevron_color));
        }
        row_el
    }

    fn icon(&self, is_container: bool, active_theme: bool) -> El {
        let Self {
            item, active, look, ..
        } = *self;
        let kit = &look.kit;
        let icon_name = match item.kind {
            MenuKind::Command => IconName::Terminal,
            MenuKind::RecentFile => recent_file_icon(&item.label, item.icon == "folder"),
            _ => {
                let icon = resolve_menu_item_icon(ItemIconQuery {
                    kind: item.kind,
                    icon_id: &item.icon,
                    item_id: &item.item_id,
                    app_id: &item.app_id,
                    label: &item.label,
                    is_container,
                    badge: item.badge,
                });
                return app_icon_tile(look, icon, &item.label, active || active_theme);
            }
        };
        let mut tile = row()
            .w(26.0)
            .h(26.0)
            .center()
            .radius(radius_px(look, 4.0))
            .fill(look.fill.tile)
            .a11y_hidden()
            .child(look.icon_el(
                icon_name,
                15.0,
                if active {
                    kit.c.icon_accent
                } else {
                    kit.c.icon_base
                },
            ));

        if item.kind == MenuKind::Command && active {
            tile = tile.border(1.0, kit.c.border_focus);
        }
        tile
    }

    fn text(&self, has_detail: bool) -> El {
        let Self {
            item,
            verb,
            active,
            look,
            ..
        } = *self;
        let kit = &look.kit;
        let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
            text(item.label.clone())
                .font(scaled_font(
                    look,
                    TextStyle {
                        weight: if active {
                            kit.ty.ui_medium.weight
                        } else {
                            kit.ty.ui.weight
                        },
                        ..kit.ty.ui_compact
                    },
                ))
                .color(kit.c.text_base)
                .truncate(),
        );

        if has_detail {
            text_col = text_col.child(
                text(verb.row_detail.clone())
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak)
                    .truncate(),
            );
        }

        text_col
    }

    fn interactive(&self, theme: ThemePreview<'_>, target: ListRowTarget) -> El {
        let Self {
            item, idx, look, ..
        } = *self;
        let kit = &look.kit;
        let is_container = matches!(item.kind, MenuKind::Menu | MenuKind::Link);
        let pinnable = is_pinnable_kind(item.kind);

        let mut row_el = self.visual(theme, pinnable);
        if !matches!(item.action_kind, LauncherActionKind::None) {
            row_el = row_el.cursor(Cursor::Pointer).press_fill(kit.c.pressed);
        }
        row_el = row_el
            .on_pointer_move_local(
                move |s: &mut StartMenuState, ev: PointerEvent, tx: &mut Tx| {
                    let changed = match target {
                        ListRowTarget::Search => s.hover_search_row(idx, ev.window()),
                        ListRowTarget::Browse => s.hover_browse_row(idx, ev.window()),
                    };
                    if !changed {
                        tx.live_only();
                    }
                },
            )
            .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
                let shift_held = tx.mods().shift;
                match target {
                    ListRowTarget::Search => {
                        s.select_search_row(idx);
                        s.activate_search_index_with_shift(idx, shift_held, Some(tx));
                    }
                    ListRowTarget::Browse => {
                        s.select_browse_row(idx);
                        s.activate_browse_index_with_shift(idx, shift_held, Some(tx));
                    }
                }
            });

        if pinnable {
            let ctx_id = item.item_id.clone();
            let ctx_label = item.label.clone();
            row_el = attach_pin_a11y_action(
                row_el.hover_group(),
                &item.item_id,
                &item.label,
                item.pinned,
            )
            .on_secondary_press(
                move |s: &mut StartMenuState, point: PointerPress, _tx: &mut Tx| {
                    match target {
                        ListRowTarget::Search => s.select_search_row(idx),
                        ListRowTarget::Browse => s.select_browse_row(idx),
                    }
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
}

fn row_a11y_label<'a>(item: &'a DisplayRow, verb: &'a RowActionVerb) -> &'a str {
    if verb.action_label.is_empty() {
        &item.label
    } else {
        &verb.action_label
    }
}

fn with_badge(mut row_el: El, item: &DisplayRow, look: &KylverLook) -> El {
    if item.kind == MenuKind::Window {
        row_el = row_el.child(badge_pill("WIN", look, true));
    } else if item.kind == MenuKind::Command {
        if matches!(
            item.action_kind,
            LauncherActionKind::RunCommand { terminal: true, .. }
        ) {
            row_el = row_el.child(badge_pill("TUI", look, true));
        } else if item.item_id == "cmd.run" {
            row_el = row_el.child(badge_pill("RUN", look, true));
        } else if item.item_id.starts_with("cmd.path.") {
            row_el = row_el.child(badge_pill("TAB", look, false));
        }
    } else if let Some(badge_text) = short_badge_label(item.badge) {
        row_el = row_el.child(badge_pill(badge_text, look, false));
    }
    row_el
}
