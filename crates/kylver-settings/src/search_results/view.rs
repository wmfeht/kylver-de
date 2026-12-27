// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use super::{ParentDependency, SearchResult, collect_search_results};
use crate::controls::{
    control_border, readable_body_ink, row_desc_font, row_title_font, section_heading_font,
    small_medium_font,
};
use crate::search::SearchQuery;
use crate::state::{NAV_ENTRIES, SettingsPage, SettingsState};

const SELECTED_FILL_ALPHA: f32 = 0.16;
const SELECTED_HOVER_ALPHA: f32 = 0.22;
const SELECTED_BORDER_ALPHA: f32 = 0.35;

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
            .child(search_section_heading(look, heading, first))
            .child(direct_section(look, direct, selected_idx));
        first = false;
    }

    if !fallback.is_empty() {
        inner = inner
            .child(search_section_heading(look, "RELATED PAGES", first))
            .child(related_pages_card(look, fallback, selected_idx, split));
    }

    Some(
        col()
            .key("settings-search-results")
            .w_full()
            .min_w(0.0)
            .child(inner),
    )
}

fn search_section_heading(look: &KylverLook, title: &str, first: bool) -> El {
    text(title.to_owned())
        .font(section_heading_font(look))
        .color(look.kit.c.text_muted)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
}

fn search_card_surface(look: &KylverLook) -> Color {
    let raised = look.transparency.opaque(look.kit.c.layer_01);
    if look.transparency.enabled {
        Color {
            a: (look.transparency.raised_opacity * 0.85).clamp(0.55, 0.96),
            ..raised
        }
    } else {
        raised
    }
}

fn search_card_border(look: &KylverLook) -> Color {
    control_border(look)
}

fn related_pages_card(
    look: &KylverLook,
    items: &[SearchResult],
    selected_idx: Option<usize>,
    split: usize,
) -> El {
    let border = search_card_border(look);
    let radius = look.round(10.0);
    let mut card = col()
        .w_full()
        .min_w(0.0)
        .radius(radius)
        .fill(search_card_surface(look))
        .border(1.0, border);
    for (offset, item) in items.iter().enumerate() {
        let row_el = related_page_row(look, item, selected_idx == Some(split + offset));
        let slot = if offset > 0 {
            col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], border)
                .child(row_el)
        } else {
            col().w_full().min_w(0.0).child(row_el)
        };
        card = card.child(slot);
    }
    if radius > 0.0 {
        card.clip_rounded(radius)
    } else {
        card
    }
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

    col()
        .key("settings-search-footer")
        .w_full()
        .min_w(0.0)
        .px(if compact { 16.0 } else { 24.0 })
        .fill(c.bg_base)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .py(14.0)
                .gap(12.0)
                .items_center()
                .border_sides([1.0, 0.0, 0.0, 0.0], search_card_border(look))
                .child(hints.grow(1.0).shrink().min_w(0.0))
                .child(
                    text(count_label)
                        .key("settings-search-count")
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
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
    let c = &kit.c;
    row()
        .min_w(24.0)
        .h(24.0)
        .px(7.0)
        .center()
        .radius(kit.radius.xs)
        .fill(search_card_surface(look))
        .border(1.0, kit.alpha(c.border_strong, 0.85))
        .child(
            text(label.to_owned())
                .font(small_medium_font(look))
                .color(c.text_strong),
        )
}

fn direct_section(look: &KylverLook, items: &[SearchResult], selected_idx: Option<usize>) -> El {
    let mut list = col().w_full().min_w(0.0).gap(8.0);
    for (idx, item) in items.iter().enumerate() {
        list = list.child(direct_result_row(look, item, selected_idx == Some(idx)));
    }
    list
}

struct RowPalette {
    fill: Color,
    hover: Color,
    icon: Color,
    title: Color,
    secondary: Color,
    border: Color,
}

fn row_palette(
    look: &KylverLook,
    selected: bool,
    unselected_fill: Color,
    backdrop: Color,
) -> RowPalette {
    let kit = &look.kit;
    let c = &kit.c;
    if selected {
        let fill = kit.alpha(c.bg_accent, SELECTED_FILL_ALPHA);
        RowPalette {
            fill,
            hover: kit.alpha(c.bg_accent, SELECTED_HOVER_ALPHA),
            icon: c.icon_accent,
            title: readable_body_ink(look, backdrop, fill, c.text_accent),
            secondary: readable_body_ink(look, backdrop, fill, c.text_base),
            border: kit.alpha(c.bg_accent, SELECTED_BORDER_ALPHA),
        }
    } else {
        let surface = if unselected_fill.a > 0.0 {
            unselected_fill
        } else {
            backdrop
        };
        RowPalette {
            fill: unselected_fill,
            hover: c.hover,
            icon: c.icon_muted,
            title: c.text_base,
            secondary: readable_body_ink(look, backdrop, surface, c.text_muted),
            border: search_card_border(look),
        }
    }
}

struct RowShellSpec<'a> {
    palette: &'a RowPalette,
    key: String,
    label: String,
    selected: bool,
    icon: IconName,
    icon_size: f32,
    py: f32,
    target: super::SearchResultTarget,
}

fn result_row_shell(look: &KylverLook, spec: RowShellSpec<'_>, body: El, trailing: El) -> El {
    let c = &look.kit.c;
    let palette = spec.palette;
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
        .fill(palette.fill)
        .hover(palette.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_search_result(target.clone(), tx);
        })
        .child(look.icon_el(spec.icon, spec.icon_size, palette.icon))
        .child(body)
        .child(trailing)
}

fn with_leading_accent_bar(look: &KylverLook, row_el: El, bar: Option<(f32, f32)>) -> El {
    let mut wrap = el().w_full().min_w(0.0).child(row_el);
    if let Some((radius, bar_width)) = bar {
        wrap = wrap.child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(radius)
                .border_sides([0.0, 0.0, 0.0, bar_width], look.kit.c.bg_accent)
                .a11y_hidden(),
        );
    }
    wrap
}

fn direct_result_row(look: &KylverLook, item: &SearchResult, selected: bool) -> El {
    let radius = look.round(10.0);
    let palette = row_palette(
        look,
        selected,
        search_card_surface(look),
        look.kit.c.bg_base,
    );
    let breadcrumb = format_breadcrumb(&item.destination);
    let note = direct_trailing_note(item);
    let label = accessible_label(item, &breadcrumb, note.as_deref());
    let spec = RowShellSpec {
        palette: &palette,
        key: format!("settings-search-result-{}", item.id),
        label,
        selected,
        icon: result_icon(item),
        icon_size: 20.0,
        py: 15.0,
        target: item.target(),
    };
    let frame = result_row_shell(
        look,
        spec,
        direct_row_body(look, item, &breadcrumb, &palette),
        direct_row_trailing(look, note, selected, &palette),
    )
    .radius(radius)
    .border(1.0, palette.border);

    // Keep the keyed row at constant tree depth so focus survives selection changes.
    with_leading_accent_bar(look, frame, selected.then_some((radius, 4.0)))
}

fn text_pair(look: &KylverLook, title: String, subtitle: String, palette: &RowPalette) -> El {
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(title)
                .font(row_title_font(look))
                .color(palette.title)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(row_desc_font(look))
                .color(palette.secondary)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
}

fn direct_row_body(
    look: &KylverLook,
    item: &SearchResult,
    breadcrumb: &str,
    palette: &RowPalette,
) -> El {
    let mut body = text_pair(look, item.title.clone(), breadcrumb.to_owned(), palette).min_w(140.0);
    if let Some(guidance) = &item.unavailable {
        body = body.child(
            text(guidance.clone().into_owned())
                .font(row_desc_font(look))
                .color(palette.secondary)
                .wrap(),
        );
    }
    body
}

fn row_trailing_glyph(look: &KylverLook, selected: bool, palette: &RowPalette) -> El {
    if selected {
        text("\u{21B5}")
            .font(row_title_font(look))
            .color(palette.title)
            .a11y_hidden()
    } else {
        look.icon_el(IconName::ChevronRight, 14.0, palette.icon)
    }
}

fn direct_row_trailing(
    look: &KylverLook,
    note: Option<String>,
    selected: bool,
    palette: &RowPalette,
) -> El {
    let mut trailing = row().gap(8.0).items_center().shrink();
    if let Some(note_text) = note {
        trailing = trailing.child(
            text(note_text)
                .font(row_desc_font(look))
                .color(palette.secondary)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    trailing.child(row_trailing_glyph(look, selected, palette))
}

fn related_page_row(look: &KylverLook, item: &SearchResult, selected: bool) -> El {
    let palette = row_palette(
        look,
        selected,
        Color::TRANSPARENT,
        search_card_surface(look),
    );
    let section_label = item.page.section().display_name();
    let title = item.page.title().to_owned();
    let spec = RowShellSpec {
        palette: &palette,
        key: format!("settings-search-result-{}", item.id),
        label: format!("{title}, {section_label}"),
        selected,
        icon: page_icon(item.page),
        icon_size: 18.0,
        py: 14.0,
        target: item.target(),
    };
    let row_el = result_row_shell(
        look,
        spec,
        text_pair(look, title, section_label.to_owned(), &palette),
        row_trailing_glyph(look, selected, &palette),
    );
    with_leading_accent_bar(look, row_el, selected.then_some((0.0, 3.0)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_tokens::bundled_presets;

    fn composite(fg: Color, bg: Color) -> Color {
        let a = fg.a.clamp(0.0, 1.0);
        let blend = |f: f32, b: f32| {
            let s = rune::color::srgb_encode(f.clamp(0.0, 1.0)) * a
                + rune::color::srgb_encode(b.clamp(0.0, 1.0)) * (1.0 - a);
            rune::color::srgb_decode(s)
        };
        Color {
            r: blend(fg.r, bg.r),
            g: blend(fg.g, bg.g),
            b: blend(fg.b, bg.b),
            a: 1.0,
        }
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        let (hi, lo) = if lum(a) >= lum(b) {
            (lum(a), lum(b))
        } else {
            (lum(b), lum(a))
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn selected_row_palette_meets_wcag_aa_across_bundled_presets() {
        for preset in bundled_presets() {
            let name = preset.name.clone();
            let look = KylverLook::from_tokens(&preset);
            for (kind, unselected, backdrop) in [
                ("direct", search_card_surface(&look), look.kit.c.bg_base),
                ("related", Color::TRANSPARENT, search_card_surface(&look)),
            ] {
                let palette = row_palette(&look, true, unselected, backdrop);
                let base_bg = look.transparency.opaque(look.kit.c.bg_base);
                let opaque_backdrop = composite(backdrop, base_bg);
                let surface = composite(palette.fill, opaque_backdrop);
                let title_ratio = contrast(composite(palette.title, surface), surface);
                let secondary_ratio = contrast(composite(palette.secondary, surface), surface);
                assert!(
                    title_ratio >= 4.5,
                    "{name}/{kind}: selected title contrast {title_ratio:.2} < 4.5"
                );
                assert!(
                    secondary_ratio >= 4.5,
                    "{name}/{kind}: selected secondary contrast {secondary_ratio:.2} < 4.5"
                );
            }
        }
    }
}
