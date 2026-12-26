// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use rune::{Cursor, El, KeyEvent, TextStyle, Tx, row, text, text_input};

use super::{RenderMode, muted_pill_fill, radius_px, scaled_font};
use crate::start_menu::state::{
    ALL_APPS_BUTTON_KEY, QUERY_FIELD_KEY, SHELF_HEADER_HEIGHT, StartMenuState,
};

fn command_mode_pill(look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-command-mode-pill")
        .px(8.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(look.accent, 0.16))
        .border(1.0, kit.alpha(look.border_accent, 0.45))
        .child(look.icon_el(IconName::Terminal, 11.0, kit.c.icon_accent))
        .child(
            text("Run a program")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent),
        )
}

fn scope_chip(scope: &str, look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-scope-chip")
        .role("status")
        .label(format!("Search scope: {scope}"))
        .px(8.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .shrink()
        .max_w(160.0)
        .radius(radius_px(look, 4.0))
        .fill(kit.alpha(look.accent, 0.14))
        .border(1.0, kit.alpha(look.border_accent, 0.38))
        .child(
            text(scope.to_owned())
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent)
                .truncate(),
        )
}

fn clear_button(look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-clear-btn")
        .role("button")
        .label("Clear search")
        .help("Clear search (Esc)")
        .px(6.0)
        .py(3.0)
        .items_center()
        .radius(radius_px(look, 3.0))
        .hover(kit.c.hover)
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| s.clear_query(Some(tx)))
        .child(look.icon_el(IconName::Close, 13.0, kit.c.icon_muted))
}

fn home_button(look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-home-btn")
        .role("button")
        .label("Back to Home")
        .help("Back to Home (Alt+Home)")
        .px(8.0)
        .py(3.0)
        .gap(4.0)
        .items_center()
        .radius(radius_px(look, 3.0))
        .fill(muted_pill_fill(look))
        .border(1.0, kit.c.border_muted)
        .hover(kit.c.hover)
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| s.return_home(Some(tx)))
        .child(look.icon_el(IconName::ChevronLeft, 12.0, kit.c.text_muted))
        .child(
            text("Home")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_muted),
        )
}

fn all_apps_button(look: &KylverLook, interactive: bool) -> El {
    let kit = &look.kit;
    let mut btn = row()
        .key(ALL_APPS_BUTTON_KEY)
        .role("button")
        .label("All apps")
        .help("Browse all apps, windows, recent files, appearance, utilities and session")
        .px(10.0)
        .py(4.0)
        .gap(5.0)
        .items_center()
        .shrink()
        .radius(radius_px(look, 4.0))
        .fill(muted_pill_fill(look))
        .border(1.0, kit.c.border_muted)
        .child(look.icon_el(IconName::Apps, 12.0, kit.c.icon_accent))
        .child(
            text("All apps")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base),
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
                s.open_browse_root(Some(tx));
            });
    }
    btn
}

fn query_controls(state: &StartMenuState, look: &KylverLook, command_mode: bool) -> Option<El> {
    let has_query = !state.query.text.is_empty();
    let show_home = state.is_nested_view();

    match (has_query, show_home) {
        (true, _) if command_mode => Some(
            row()
                .gap(6.0)
                .items_center()
                .child(command_mode_pill(look))
                .child(clear_button(look)),
        ),
        (true, true) => Some(
            row()
                .gap(6.0)
                .items_center()
                .child(clear_button(look))
                .child(home_button(look)),
        ),
        (true, false) => Some(clear_button(look)),
        (false, true) => Some(home_button(look)),
        (false, false) => Some(all_apps_button(look, true)),
    }
}

struct QueryLabels {
    placeholder: String,
    a11y_label: String,
}

impl QueryLabels {
    fn for_state(state: &StartMenuState, scope: Option<&str>) -> Self {
        let a11y_label = match scope {
            None => "Search launcher".to_owned(),
            Some(label) => format!("Search {label}"),
        };
        Self {
            placeholder: state.search_placeholder(),
            a11y_label,
        }
    }
}

pub(super) fn header_bar(
    state: &StartMenuState,
    look: &KylverLook,
    mode: RenderMode,
    compact: bool,
) -> El {
    let kit = &look.kit;
    let command_mode = state.is_command_mode();
    let scope = state.search_scope_label();
    let labels = QueryLabels::for_state(state, scope.as_deref());

    let search_icon = look.icon_el(
        if command_mode {
            IconName::Terminal
        } else {
            IconName::Search
        },
        17.0,
        kit.c.icon_accent,
    );

    let input_font = scaled_font(
        look,
        TextStyle {
            size: 15.0,
            ..kit.ty.ui
        }
        .lh(22.0),
    );

    let (field, right_adornment) = match mode {
        RenderMode::Interactive => (
            query_input(state, look, input_font, labels),
            query_controls(state, look, command_mode),
        ),
        RenderMode::Component => (
            query_display(state, look, input_font, labels.placeholder),
            if command_mode {
                Some(command_mode_pill(look))
            } else {
                Some(all_apps_button(look, false))
            },
        ),
    };
    let chip = scope.as_deref().map(|label| scope_chip(label, look));
    header_layout(look, compact, search_icon, (chip, field, right_adornment))
}

fn query_input(
    state: &StartMenuState,
    look: &KylverLook,
    input_font: TextStyle,
    labels: QueryLabels,
) -> El {
    let kit = &look.kit;
    let mut field = text_input(&state.query, input_font)
        .single_line()
        .key(QUERY_FIELD_KEY)
        .label(labels.a11y_label)
        .description(state.query_a11y_description())
        .placeholder(labels.placeholder, kit.c.text_weak)
        .color(kit.c.text_strong)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut StartMenuState| &mut s.query)
        .on_input_change(|s: &mut StartMenuState, tx: &mut Tx| s.on_query_changed_with_tx(Some(tx)))
        .on_input_key(|s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx));
    if let Some(listbox_key) = state.active_listbox_key() {
        field = field.controls(listbox_key);
    }
    if let Some(active_key) = state.active_option_key() {
        field = field.active_descendant(active_key);
    }
    field
}

fn query_display(
    state: &StartMenuState,
    look: &KylverLook,
    input_font: TextStyle,
    placeholder: String,
) -> El {
    let kit = &look.kit;

    let (value, color) = if state.query.text.is_empty() {
        (placeholder, kit.c.text_weak)
    } else {
        (state.query.text.clone(), kit.c.text_strong)
    };
    text(value)
        .font(input_font)
        .color(color)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .truncate()
}

fn header_layout(
    look: &KylverLook,
    compact: bool,
    search_icon: El,
    (scope_chip, field, right_adornment): (Option<El>, El, Option<El>),
) -> El {
    let (pad_x, gap) = if compact { (12.0, 8.0) } else { (16.0, 10.0) };
    let header_h = (SHELF_HEADER_HEIGHT * look.font_scale().max(1.0)).round();
    let mut bar = row()
        .key("startmenu-header")
        .w_full()
        .min_w(0.0)
        .h(header_h)
        .min_h(header_h)
        .px(pad_x)
        .gap(gap)
        .items_center()
        .child(search_icon);
    if let Some(chip) = scope_chip {
        bar = bar.child(chip);
    }
    bar = bar.child(field);
    if let Some(adornment) = right_adornment {
        bar = bar.child(adornment);
    }
    bar
}
