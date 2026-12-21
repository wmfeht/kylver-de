// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use kylver_services::LauncherLayout;
use rune::{Cursor, El, KeyEvent, TextStyle, Tx, row, text, text_input};

use super::{RenderMode, control_surface_fill, muted_pill_fill, radius_px, scaled_font};
use crate::start_menu::state::{QUERY_FIELD_KEY, StartMenuState, ViewMode};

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
            text("Run Command")
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_accent),
        )
}

fn shortcut_hint(state: &StartMenuState, look: &KylverLook) -> Option<El> {
    let label = state.launcher_shortcut.as_deref()?;
    let kit = &look.kit;
    Some(
        row()
            .key("startmenu-shortcut-hint")
            .px(7.0)
            .py(3.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .fill(control_surface_fill(look))
            .border(1.0, kit.c.border_muted)
            .child(
                text(label.to_owned())
                    .font(scaled_font(look, kit.ty.small))
                    .color(kit.c.text_weak),
            ),
    )
}

fn query_controls(state: &StartMenuState, look: &KylverLook, command_mode: bool) -> Option<El> {
    let kit = &look.kit;
    if !state.query.text.is_empty() {
        let clear_btn = row()
            .key("startmenu-clear-btn")
            .role("button")
            .label("Clear search")
            .px(6.0)
            .py(3.0)
            .items_center()
            .radius(radius_px(look, 3.0))
            .hover(kit.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState, tx: &mut Tx| s.clear_query(Some(tx)))
            .child(look.icon_el(IconName::Close, 13.0, kit.c.icon_muted));
        Some(if command_mode {
            row()
                .gap(6.0)
                .items_center()
                .child(command_mode_pill(look))
                .child(clear_btn)
        } else {
            clear_btn
        })
    } else if !matches!(state.mode, ViewMode::Home) {
        Some(
            row()
                .key("startmenu-home-btn")
                .role("button")
                .label("Back to Home")
                .px(8.0)
                .py(3.0)
                .gap(4.0)
                .items_center()
                .radius(radius_px(look, 3.0))
                .fill(muted_pill_fill(look))
                .border(1.0, kit.c.border_muted)
                .hover(kit.c.hover)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut StartMenuState, tx: &mut Tx| s.return_home(Some(tx)))
                .child(look.icon_el(IconName::ChevronLeft, 12.0, kit.c.text_muted))
                .child(
                    text("Home")
                        .font(scaled_font(look, kit.ty.small_medium))
                        .color(kit.c.text_muted),
                ),
        )
    } else {
        shortcut_hint(state, look)
    }
}

pub(super) fn header_bar(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let kit = &look.kit;
    let is_omacast = state.config.layout == LauncherLayout::Omacast;
    let command_mode = state.is_command_mode();

    let placeholder = match &state.mode {
        ViewMode::Home => "Search apps, windows, files, math, or > command...".to_owned(),
        ViewMode::Browse { .. } => format!("Search {}...", state.header_title()),
    };

    let search_icon = look.icon_el(
        if command_mode {
            IconName::Terminal
        } else {
            IconName::Search
        },
        if is_omacast { 17.0 } else { 15.0 },
        kit.c.icon_accent,
    );

    let input_font = scaled_font(
        look,
        if is_omacast {
            TextStyle {
                size: 15.0,
                ..kit.ty.ui
            }
            .lh(22.0)
        } else {
            kit.ty.ui
        },
    );

    let (field, right_adornment) = match mode {
        RenderMode::Interactive => (
            query_input(state, look, input_font, placeholder),
            query_controls(state, look, command_mode),
        ),
        RenderMode::Component => (
            query_display(state, look, input_font, placeholder),
            if command_mode {
                Some(command_mode_pill(look))
            } else {
                shortcut_hint(state, look)
            },
        ),
    };
    header_layout(look, is_omacast, search_icon, (field, right_adornment))
}

fn query_input(
    state: &StartMenuState,
    look: &KylverLook,
    input_font: TextStyle,
    placeholder: String,
) -> El {
    let kit = &look.kit;
    text_input(&state.query, input_font)
        .single_line()
        .key(QUERY_FIELD_KEY)
        .label("Search launcher")
        .placeholder(placeholder, kit.c.text_weak)
        .color(kit.c.text_strong)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut StartMenuState| &mut s.query)
        .on_input_change(|s: &mut StartMenuState, _tx: &mut Tx| s.on_query_changed())
        .on_input_key(|s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx))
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
    is_omacast: bool,
    search_icon: El,
    (field, right_adornment): (El, Option<El>),
) -> El {
    let kit = &look.kit;
    if is_omacast {
        let mut bar = row()
            .key("startmenu-header")
            .w_full()
            .min_h((56.0 * look.font_scale().max(1.0)).round())
            .px(20.0)
            .gap(12.0)
            .items_center()
            .child(search_icon)
            .child(field);
        if let Some(adornment) = right_adornment {
            bar = bar.child(adornment);
        }
        return bar;
    }

    let mut search_box = row()
        .key("startmenu-search-box")
        .w_full()
        .min_h((42.0 * look.font_scale().max(1.0)).round())
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_base)
        .child(search_icon)
        .child(field);
    if let Some(adornment) = right_adornment {
        search_box = search_box.child(adornment);
    }

    row()
        .key("startmenu-header")
        .w_full()
        .px(16.0)
        .py(14.0)
        .child(search_box)
}
