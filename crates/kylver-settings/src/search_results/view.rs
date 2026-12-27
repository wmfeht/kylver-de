// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, Tx, col, row, text};

use super::{ParentDependency, SearchResult, collect_search_results};
use crate::controls::{
    card_surface, control_border, group_card, panel_border, row_desc_font, row_title_font,
    section_heading, small_medium_font,
};
use crate::search::SearchQuery;
use crate::state::{NAV_ENTRIES, SettingsPage, SettingsState};

#[must_use]
pub fn results_panel(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let results = collect_search_results(state, query);
    results_panel_for(state, look, query, &results)
}

pub(crate) fn results_panel_for(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    results: &[SearchResult],
) -> Option<El> {
    if query.is_empty() || results.is_empty() {
        return None;
    }
    let selected_idx = state.active_search_index(results.len());
    let split = results
        .iter()
        .position(|r| r.is_fallback)
        .unwrap_or(results.len());
    let direct = &results[..split];
    let fallback = &results[split..];

    let mut inner = col()
        .key(format!(
            "settings-search-query-{}",
            query.tokens().join("\u{1f}")
        ))
        .w_full()
        .min_w(0.0);

    let mut first = true;
    if !direct.is_empty() {
        let heading = if direct.len() == 1 {
            "BEST MATCH"
        } else {
            "BEST MATCHES"
        };
        inner = inner
            .child(section_heading(look, heading, first))
            .child(direct_section(look, direct, selected_idx));
        first = false;
    }

    if !fallback.is_empty() {
        inner = inner.child(section_heading(look, "RELATED PAGES", first));
        let rows: Vec<Option<El>> = fallback
            .iter()
            .enumerate()
            .map(|(offset, item)| {
                Some(related_page_row(
                    look,
                    item,
                    selected_idx == Some(split + offset),
                ))
            })
            .collect();
        if let Some(card) = group_card(look, rows) {
            inner = inner.child(card);
        }
    }

    Some(
        col()
            .key("settings-search-results")
            .w_full()
            .min_w(0.0)
            .child(inner),
    )
}

pub(crate) fn results_footer(look: &KylverLook, count: usize, compact: bool) -> El {
    let c = &look.kit.c;
    let count_label = if count == 1 {
        "1 result".to_owned()
    } else {
        format!("{count} results")
    };
    let hints = row()
        .gap(16.0)
        .flex_wrap()
        .items_center()
        .child(hint_pair(look, &["\u{2191}", "\u{2193}"], "Select"))
        .child(hint_pair(look, &["Enter"], "Open"))
        .child(hint_pair(look, &["Esc"], "Back"));

    row()
        .key("settings-search-footer")
        .w_full()
        .min_w(0.0)
        .px(if compact { 16.0 } else { 24.0 })
        .py(12.0)
        .gap(12.0)
        .items_center()
        .fill(c.bg_base)
        .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
        .child(hints.grow(1.0).shrink().min_w(0.0))
        .child(
            text(count_label)
                .key("settings-search-count")
                .font(row_desc_font(look))
                .color(c.text_muted),
        )
}

fn hint_pair(look: &KylverLook, keys: &[&str], label: &str) -> El {
    let mut group = row().gap(6.0).items_center();
    for key in keys {
        group = group.child(keycap(look, key));
    }
    group.child(
        text(label)
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted),
    )
}

fn keycap(look: &KylverLook, label: &str) -> El {
    let kit = &look.kit;
    row()
        .min_w(22.0)
        .h(22.0)
        .px(6.0)
        .center()
        .radius(kit.radius.xs)
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(
            text(label.to_owned())
                .font(small_medium_font(look))
                .color(kit.c.text_base),
        )
}

fn direct_section(look: &KylverLook, items: &[SearchResult], selected_idx: Option<usize>) -> El {
    let mut list = col().w_full().min_w(0.0).gap(8.0);
    for (idx, item) in items.iter().enumerate() {
        list = list.child(direct_result_row(look, item, selected_idx == Some(idx)));
    }
    list
}

fn row_palette(
    look: &KylverLook,
    selected: bool,
    unselected_fill: Color,
) -> (Color, Color, Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    if selected {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.22),
            c.icon_accent,
            c.text_accent,
            kit.alpha(c.bg_accent, 0.35),
        )
    } else {
        (
            unselected_fill,
            c.hover,
            c.icon_muted,
            c.text_base,
            panel_border(look),
        )
    }
}

struct RowShellSpec {
    key: String,
    label: String,
    selected: bool,
    icon: IconName,
    py: f32,
    unselected_fill: Color,
    target: super::SearchResultTarget,
}

fn result_row_shell(look: &KylverLook, spec: RowShellSpec, body: El, trailing: El) -> El {
    let c = &look.kit.c;
    let (fill, hover, icon_color, _, _) = row_palette(look, spec.selected, spec.unselected_fill);
    let target = spec.target;
    row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .a11y_selected(spec.selected)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(spec.py)
        .gap(14.0)
        .items_center()
        .fill(fill)
        .hover(hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_search_result(target.clone(), tx);
        })
        .child(look.icon_el(spec.icon, 18.0, icon_color))
        .child(body)
        .child(trailing)
}

fn direct_result_row(look: &KylverLook, item: &SearchResult, selected: bool) -> El {
    let c = &look.kit.c;
    let (_, _, _, title_color, border) = row_palette(look, selected, card_surface(look));
    let breadcrumb = format_breadcrumb(&item.destination);
    let note = direct_trailing_note(item);
    let label = accessible_label(item, &breadcrumb, note.as_deref());
    let spec = RowShellSpec {
        key: format!("settings-search-result-{}", item.id),
        label,
        selected,
        icon: result_icon(item),
        py: 14.0,
        unselected_fill: card_surface(look),
        target: item.target(),
    };
    let frame = result_row_shell(
        look,
        spec,
        direct_row_body(look, item, &breadcrumb, title_color),
        direct_row_trailing(look, note, selected),
    )
    .radius(look.round(10.0));

    if selected {
        frame.border_sides([0.0, 0.0, 0.0, 4.0], c.bg_accent)
    } else {
        frame.border(1.0, border)
    }
}

fn text_pair(look: &KylverLook, title: String, subtitle: String, title_color: Color) -> El {
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(title)
                .font(row_title_font(look))
                .color(title_color)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
}

fn direct_row_body(
    look: &KylverLook,
    item: &SearchResult,
    breadcrumb: &str,
    title_color: Color,
) -> El {
    let mut body =
        text_pair(look, item.title.clone(), breadcrumb.to_owned(), title_color).min_w(140.0);
    if let Some(guidance) = &item.unavailable {
        body = body.child(
            text(guidance.clone().into_owned())
                .font(row_desc_font(look))
                .color(look.kit.c.text_base)
                .wrap(),
        );
    }
    body
}

fn row_trailing_glyph(look: &KylverLook, selected: bool) -> El {
    let c = &look.kit.c;
    if selected {
        text("\u{21B5}")
            .font(row_title_font(look))
            .color(c.text_accent)
            .a11y_hidden()
    } else {
        look.icon_el(IconName::ChevronRight, 14.0, c.icon_muted)
    }
}

fn direct_row_trailing(look: &KylverLook, note: Option<String>, selected: bool) -> El {
    let mut trailing = row().gap(8.0).items_center().shrink();
    if let Some(note_text) = note {
        trailing = trailing.child(
            text(note_text)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    trailing.child(row_trailing_glyph(look, selected))
}

fn related_page_row(look: &KylverLook, item: &SearchResult, selected: bool) -> El {
    let c = &look.kit.c;
    let (_, _, _, title_color, _) = row_palette(look, selected, Color::TRANSPARENT);
    let section_label = item.page.section().display_name();
    let title = item.page.title().to_owned();
    let spec = RowShellSpec {
        key: format!("settings-search-result-{}", item.id),
        label: format!("{title}, {section_label}"),
        selected,
        icon: page_icon(item.page),
        py: 13.0,
        unselected_fill: Color::TRANSPARENT,
        target: item.target(),
    };
    let row_el = result_row_shell(
        look,
        spec,
        text_pair(look, title, section_label.to_owned(), title_color),
        row_trailing_glyph(look, selected),
    );

    if selected {
        row_el.border_sides([0.0, 0.0, 0.0, 3.0], c.bg_accent)
    } else {
        row_el
    }
}

fn direct_trailing_note(item: &SearchResult) -> Option<String> {
    if let Some(parent) = item.blocked_parent() {
        let prereq = prerequisite_note(parent);
        if item.current_value.contains("hdr.toml") {
            return Some(format!("{prereq} \u{00B7} hdr.toml"));
        }
        return Some(prereq);
    }
    (!item.current_value.is_empty()).then(|| item.current_value.clone())
}

fn prerequisite_note(parent: &ParentDependency) -> String {
    let state = parent.state_label.as_ref();
    if state == "On" || state == "Off" {
        format!("Requires {}", parent.label)
    } else {
        format!("Requires {} ({state})", parent.label)
    }
}

fn accessible_label(item: &SearchResult, breadcrumb: &str, note: Option<&str>) -> String {
    match note {
        Some(n) => format!("{}, {breadcrumb}, {n}", item.title),
        None => format!("{}, {breadcrumb}", item.title),
    }
}

fn format_breadcrumb(destination: &str) -> String {
    destination.replace(" \u{00B7} ", " \u{203A} ")
}

fn result_icon(item: &SearchResult) -> IconName {
    if item.id.contains("touchpad") {
        return IconName::Touchpad;
    }
    page_icon(item.page)
}

fn page_icon(page: SettingsPage) -> IconName {
    NAV_ENTRIES
        .iter()
        .find(|entry| entry.page == page)
        .map_or(IconName::Settings, |entry| entry.icon)
}
