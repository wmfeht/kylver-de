// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_shell_core::ComponentHost;
use rune::{Color, El, TextStyle, col, el, row, text};

use super::catalog::EmojiEntry;
use super::state::{
    COMPACT_GAP, EmojiLayout, EmojiPickerAction, EmojiPickerState, GRID_GAP, SECTION_GAP,
};
use crate::picker_common::{FontSpec, bg_deep, body_font, resolve_radius, wheel_direction};

pub(super) type DispatchFn = Arc<dyn Fn(EmojiPickerAction, &mut ComponentHost) + Send + Sync>;

pub(super) struct ViewCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) output_size: (f32, f32),
    pub(super) corner_radius: f32,
    pub(super) has_emoji_font: bool,
    pub(super) dispatch: DispatchFn,
    pub(super) state_ref: &'a Arc<Mutex<EmojiPickerState>>,
}

struct Radii {
    cell: f32,
    tab: f32,
    btn: f32,
    cap: f32,
}

#[must_use]
pub(super) fn render_emoji_picker(vctx: &ViewCtx<'_>) -> El {
    let snapshot = vctx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let layout = snapshot.compute_layout(vctx.output_size, vctx.look.font_scale());
    if let Ok(mut guard) = vctx.state_ref.lock() {
        guard.page_rows = layout.rows;
    }
    let radius = resolve_radius(vctx.corner_radius, 12.0);
    let radii = Radii {
        cell: radius.min(8.0),
        tab: radius.min(6.0),
        btn: radius.min(6.0),
        cap: radius.min(3.0),
    };
    let mut root = col()
        .key("kylver-emojis-modal")
        .w(layout.width)
        .gap(if layout.compact {
            COMPACT_GAP
        } else {
            SECTION_GAP
        })
        .child(build_search_bar(&snapshot, &layout, &radii, vctx))
        .child(build_category_tabs(&snapshot, &layout, &radii, vctx))
        .child(build_grid_content(&snapshot, &layout, &radii, vctx));
    if let Some(err) = snapshot.last_error.as_deref() {
        root = root.child(build_error_banner(err, layout.width, vctx.look));
    }
    root.child(
        el().key("emoji-footer-sep")
            .w(layout.width)
            .h(1.0)
            .fill(vctx.look.border_base),
    )
    .child(build_preview_bar(&snapshot, &layout, vctx))
    .child(build_footer(&snapshot, &layout, &radii, vctx))
}

fn ui_font(look: &KylverLook, size: f32, weight: f32) -> TextStyle {
    body_font(look, FontSpec { size, weight })
}

fn build_error_banner(err: &str, width: f32, look: &KylverLook) -> El {
    row()
        .key("emoji-error-banner")
        .w(width)
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .fill(look.kit.alpha(look.text_danger, 0.14))
        .child(icon_el(IconName::Close, 12.0, look.text_danger))
        .child(
            text(err)
                .font(ui_font(look, 11.5, 500.0))
                .color(look.text_strong)
                .truncate(),
        )
}

fn build_search_bar(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    radii: &Radii,
    vctx: &ViewCtx<'_>,
) -> El {
    let look = vctx.look;
    let has_query = !state.query.is_empty();
    let count_lbl = match_count_label(state, layout.compact_count);
    let mut bar = row()
        .key("emoji-search-bar")
        .w(layout.width)
        .fill(bg_deep(look))
        .border(1.0, look.accent)
        .radius(radii.cell)
        .py(6.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .child(el().key("emoji-search-icon").center().child(icon_el(
            IconName::Search,
            14.0,
            look.text_strong,
        )))
        .child(
            text(if has_query {
                state.query.as_str()
            } else {
                "Search emojis..."
            })
            .key("emoji-search-query")
            .grow(1.0)
            .min_w(0.0)
            .font(ui_font(look, 13.0, 400.0))
            .color(if has_query {
                look.text_strong
            } else {
                look.text_muted
            })
            .truncate(),
        )
        .child(
            text(count_lbl)
                .key("emoji-match-count")
                .font(ui_font(look, 12.0, 400.0))
                .color(look.text_base),
        );
    if has_query {
        bar = bar.child(search_clear_btn(radii.btn, vctx));
    }
    bar
}

fn match_count_label(state: &EmojiPickerState, compact_count: bool) -> String {
    let show_ratio = !state.query.is_empty() || state.active_category != "All";
    if compact_count || !show_ratio {
        return format_count(state.filtered.len());
    }
    format!(
        "{} of {}",
        format_count(state.filtered.len()),
        format_count(state.emojis.len())
    )
}

fn search_clear_btn(radius: f32, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d_clear = Arc::clone(&vctx.dispatch);
    el().key("emoji-search-clear")
        .role("button")
        .label("Clear search")
        .size(22.0, 22.0)
        .radius(radius)
        .hover_fill(look.kit.c.hover)
        .center()
        .on_press(move |host: &mut ComponentHost| {
            d_clear(EmojiPickerAction::ClearQuery, host);
        })
        .child(icon_el(IconName::Close, 13.0, look.text_strong))
}

fn build_category_tabs(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    radii: &Radii,
    vctx: &ViewCtx<'_>,
) -> El {
    let state_wheel = Arc::clone(vctx.state_ref);
    row()
        .key("emoji-category-tabs")
        .w(layout.width)
        .gap(6.0)
        .items_center()
        .on_wheel(
            move |_s: &mut ComponentHost, ev: rune::WheelEvent, _tx: &mut rune::Tx| {
                let dir = wheel_direction(&ev);
                if dir == 0 {
                    return false;
                }
                let delta = if dir > 0 { -1 } else { 1 };
                let _ = state_wheel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reduce(EmojiPickerAction::CycleCategory(delta));
                true
            },
        )
        .child(category_arrow(true, radii.btn, vctx))
        .child(build_tab_track(state, layout, radii, vctx))
        .child(category_arrow(false, radii.btn, vctx))
}

fn build_tab_track(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    radii: &Radii,
    vctx: &ViewCtx<'_>,
) -> El {
    let total = state.categories.len();
    let displayed = if state.query.is_empty() {
        state.active_category.as_str()
    } else {
        "All"
    };
    let active_idx = state
        .categories
        .iter()
        .position(|c| c == displayed)
        .unwrap_or(0);
    let count = layout.tab_count.min(total);
    let first = active_idx
        .saturating_sub(count / 2)
        .min(total.saturating_sub(count));
    let mut track = row()
        .key("emoji-category-track")
        .grow(1.0)
        .min_w(0.0)
        .fill(bg_deep(vctx.look))
        .radius(radii.tab)
        .px(3.0)
        .py(3.0)
        .clip_rounded(radii.tab)
        .gap(0.0)
        .items_stretch();
    for (i, cat) in state.categories.iter().enumerate().skip(first).take(count) {
        track = track.child(build_tab_item(
            TabSpec {
                cat,
                index_1based: i + 1,
                selected: i == active_idx,
                single_tab: count == 1,
                inner_radius: (radii.tab - 3.0).max(0.0),
            },
            vctx,
        ));
    }
    track
}

struct TabSpec<'a> {
    cat: &'a str,
    index_1based: usize,
    selected: bool,
    single_tab: bool,
    inner_radius: f32,
}

fn build_tab_item(spec: TabSpec<'_>, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let flex = if spec.single_tab {
        1.0
    } else {
        (spec.cat.len() as f32 / 8.0).clamp(0.75, 1.85)
    };
    let bg = if spec.selected {
        look.bg_elevated
    } else {
        Color::TRANSPARENT
    };
    let cat_owned = spec.cat.to_owned();
    let d_cat = Arc::clone(&vctx.dispatch);
    col()
        .key(format!("emoji-tab:{}:{}", spec.index_1based, spec.cat))
        .role("button")
        .label(spec.cat)
        .grow(flex)
        .min_w(0.0)
        .radius(spec.inner_radius)
        .clip_rounded(spec.inner_radius)
        .items_stretch()
        .justify_between()
        .fill(bg)
        .hover_fill(if spec.selected { bg } else { look.kit.c.hover })
        .on_press(move |host: &mut ComponentHost| {
            d_cat(EmojiPickerAction::SelectCategory(cat_owned.clone()), host);
        })
        .child(
            row()
                .key(format!("emoji-tab-label:{}", spec.index_1based))
                .items_center()
                .justify_center()
                .px(6.0)
                .py(6.0)
                .child(
                    text(spec.cat)
                        .font(ui_font(
                            look,
                            12.0,
                            if spec.selected { 600.0 } else { 500.0 },
                        ))
                        .color(if spec.selected {
                            look.text_accent
                        } else {
                            look.text_base
                        })
                        .truncate(),
                ),
        )
        .child(
            el().key(format!("emoji-tab-underline:{}", spec.index_1based))
                .h(2.0)
                .fill(if spec.selected {
                    look.accent
                } else {
                    Color::TRANSPARENT
                }),
        )
}

fn category_arrow(prev: bool, radius: f32, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d = Arc::clone(&vctx.dispatch);
    let delta = if prev { -1 } else { 1 };
    let (key, label, icon) = if prev {
        (
            "emoji-category-prev",
            "Previous category",
            IconName::ChevronLeft,
        )
    } else {
        (
            "emoji-category-next",
            "Next category",
            IconName::ChevronRight,
        )
    };
    el().key(key)
        .role("button")
        .label(label)
        .size(24.0, 28.0)
        .radius(radius)
        .hover_fill(look.kit.c.hover)
        .center()
        .on_press(move |host: &mut ComponentHost| {
            d(EmojiPickerAction::CycleCategory(delta), host);
        })
        .child(icon_el(icon, 14.0, look.text_strong))
}

fn build_grid_content(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    radii: &Radii,
    vctx: &ViewCtx<'_>,
) -> El {
    if state.filtered.is_empty() {
        return empty_grid(state, layout, vctx.look);
    }
    let emoji_grid = build_emoji_grid(state, layout, radii, vctx);
    let state_wheel = Arc::clone(vctx.state_ref);
    el().key("emoji-grid-scroll")
        .w(layout.width)
        .center()
        .on_wheel(
            move |_s: &mut ComponentHost, ev: rune::WheelEvent, _tx: &mut rune::Tx| {
                let dir = wheel_direction(&ev);
                if dir == 0 {
                    return false;
                }
                let _ = state_wheel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reduce(EmojiPickerAction::Wheel(dir));
                true
            },
        )
        .child(emoji_grid)
}

fn empty_grid(state: &EmojiPickerState, layout: &EmojiLayout, look: &KylverLook) -> El {
    let msg = if !state.query.is_empty() {
        format!("No matches for \"{}\"", state.query)
    } else if state.active_category == "Recent" {
        "No recent emojis yet".to_owned()
    } else {
        "No emojis available".to_owned()
    };
    let mut empty = col()
        .key("emoji-empty")
        .w(layout.width)
        .h(layout.empty_height)
        .items_center()
        .justify_center()
        .gap(8.0);
    if !layout.compact {
        empty = empty.child(el().key("emoji-empty-icon").center().child(icon_el(
            IconName::Search,
            24.0,
            look.text_muted,
        )));
    }
    empty.child(
        text(msg)
            .key("emoji-empty-label")
            .max_w(layout.width)
            .font(ui_font(look, 13.0, 400.0))
            .color(look.text_base)
            .truncate(),
    )
}

fn build_emoji_grid(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    radii: &Radii,
    vctx: &ViewCtx<'_>,
) -> El {
    let total = state.filtered.len();
    let cols = state.config.columns.clamp(4, 12) as usize;
    let sel = state.selected.min(total - 1);
    let total_rows = total.div_ceil(cols);
    let start_row = (sel / cols)
        .saturating_sub(layout.rows / 2)
        .min(total_rows.saturating_sub(layout.rows));
    let start_idx = start_row * cols;
    let end_idx = total.min((start_row + layout.rows) * cols);
    let grid_w = cols as f32 * layout.cell + (cols - 1) as f32 * GRID_GAP;
    let mut emoji_grid = col().key("emoji-grid").w(grid_w).gap(GRID_GAP);
    for (row_idx, chunk) in state.filtered[start_idx..end_idx].chunks(cols).enumerate() {
        let mut r = row().w(grid_w).gap(GRID_GAP);
        for (col_idx, item) in chunk.iter().enumerate() {
            let abs_idx = start_idx + row_idx * cols + col_idx;
            r = r.child(build_cell(
                CellSpec {
                    item,
                    abs_idx,
                    is_sel: abs_idx == sel,
                    cell_size: layout.cell,
                    glyph_size: layout.glyph_size,
                    radius: radii.cell,
                },
                vctx,
            ));
        }
        emoji_grid = emoji_grid.child(r);
    }
    emoji_grid
}

struct CellSpec<'a> {
    item: &'a EmojiEntry,
    abs_idx: usize,
    is_sel: bool,
    cell_size: f32,
    glyph_size: f32,
    radius: f32,
}

fn build_cell(spec: CellSpec<'_>, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d = Arc::clone(&vctx.dispatch);
    let idx = spec.abs_idx;
    let bg = if spec.is_sel {
        look.kit.alpha(look.accent, 0.16)
    } else {
        Color::TRANSPARENT
    };
    let mut cell = el()
        .key(format!("emoji-cell:{}", idx + 1))
        .role("button")
        .label(&spec.item.name)
        .size(spec.cell_size, spec.cell_size)
        .radius(spec.radius)
        .center()
        .fill(bg)
        .hover_fill(if spec.is_sel { bg } else { look.kit.c.hover })
        .on_press(move |host: &mut ComponentHost| {
            d(EmojiPickerAction::SelectEmoji { index: idx }, host);
        });
    if spec.is_sel {
        cell = cell.border(2.0, look.accent);
    }
    let content = if vctx.has_emoji_font {
        text(&spec.item.glyph)
            .key(format!("emoji-glyph:{}", idx + 1))
            .font(TextStyle::new(spec.glyph_size * look.font_scale(), 400.0))
    } else {
        fallback_glyph_node(idx + 1, &spec.item.name, spec.cell_size, look)
    };
    cell.child(content)
}

fn fallback_glyph_node(idx_1based: usize, name: &str, cell_size: f32, look: &KylverLook) -> El {
    let short: String = name
        .split_whitespace()
        .find(|w| {
            !matches!(
                *w,
                "a" | "an" | "and" | "face" | "in" | "of" | "on" | "the" | "to" | "with"
            )
        })
        .or_else(|| name.split_whitespace().next())
        .unwrap_or("?")
        .chars()
        .take(if cell_size < 32.0 { 2 } else { 8 })
        .collect();
    text(short)
        .key(format!("emoji-glyph:{idx_1based}"))
        .max_w((cell_size - 6.0).max(8.0))
        .font(ui_font(look, 9.0, 600.0))
        .color(look.text_strong)
        .truncate()
}

fn build_preview_bar(state: &EmojiPickerState, layout: &EmojiLayout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let cur = state.selected_entry();
    let (name, keywords) = preview_copy(cur, !state.query.is_empty());
    let mut preview = row()
        .key("emoji-footer-preview")
        .w(layout.width)
        .items_center()
        .gap(12.0);
    if vctx.has_emoji_font
        && let Some(entry) = cur
    {
        let size = if layout.compact { 14.0 } else { 32.0 };
        preview = preview.child(
            text(&entry.glyph)
                .key("emoji-footer-glyph")
                .font(TextStyle::new(size * look.font_scale(), 400.0)),
        );
    }
    let mut meta = col()
        .key("emoji-footer-meta")
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(name)
                .key("emoji-footer-name")
                .font(ui_font(
                    look,
                    if layout.compact { 12.0 } else { 14.0 },
                    600.0,
                ))
                .color(look.text_strong)
                .truncate(),
        );
    if !layout.compact {
        meta = meta.child(
            text(keywords)
                .key("emoji-footer-keywords")
                .font(ui_font(look, 11.5, 400.0))
                .color(look.text_muted)
                .truncate(),
        );
    }
    preview.child(meta)
}

fn preview_copy(cur: Option<&EmojiEntry>, has_query: bool) -> (String, &str) {
    let Some(entry) = cur else {
        let hint = if has_query {
            "Try a different keyword or clear the filter"
        } else {
            "Type to search across all categories"
        };
        return ("No emoji selected".to_owned(), hint);
    };
    let sub = if entry.keywords_display.is_empty() {
        entry.category.as_str()
    } else {
        entry.keywords_display.as_str()
    };
    (sentence_case(&entry.name), sub)
}

fn build_footer(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    radii: &Radii,
    vctx: &ViewCtx<'_>,
) -> El {
    let hint = footer_hints(state, layout, radii.cap, vctx.look);
    let mut footer = if layout.stack_footer {
        col().items_start().gap(6.0)
    } else {
        row().items_center().justify_between().gap(10.0)
    };
    footer = footer.key("emoji-footer").w(layout.width).child(hint);
    if state.selected_entry().is_some() {
        footer = footer.child(footer_copy_button(state.selected, layout, radii, vctx));
    }
    footer
}

fn footer_hints(
    state: &EmojiPickerState,
    layout: &EmojiLayout,
    cap_radius: f32,
    look: &KylverLook,
) -> El {
    let esc_label = if state.query.is_empty() {
        "Close"
    } else {
        "Clear"
    };
    let mut hint = row()
        .key("emoji-footer-hint")
        .items_center()
        .gap(if layout.stack_footer { 8.0 } else { 12.0 })
        .min_w(0.0);
    if !layout.short_hint {
        if state.selected_entry().is_some() {
            hint = hint.child(hint_group(
                HintSpec {
                    key: "emoji-hint-move",
                    cap: "\u{2190} \u{2192} \u{2191} \u{2193}",
                    label: "Move",
                    radius: cap_radius,
                },
                look,
            ));
        }
        hint = hint.child(hint_group(
            HintSpec {
                key: "emoji-hint-tab",
                cap: "Tab",
                label: "Category",
                radius: cap_radius,
            },
            look,
        ));
    }
    hint.child(hint_group(
        HintSpec {
            key: "emoji-hint-esc",
            cap: "Esc",
            label: esc_label,
            radius: cap_radius,
        },
        look,
    ))
}

fn footer_copy_button(idx: usize, layout: &EmojiLayout, radii: &Radii, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d_copy = Arc::clone(&vctx.dispatch);
    row()
        .key("emoji-footer-copy")
        .role("button")
        .label("Copy selected emoji")
        .fill(look.accent)
        .radius(radii.btn)
        .h(layout.copy_height)
        .px(10.0)
        .gap(7.0)
        .items_center()
        .justify_center()
        .on_press(move |host: &mut ComponentHost| {
            d_copy(EmojiPickerAction::SelectEmoji { index: idx }, host);
        })
        .child(
            text("Copy")
                .font(ui_font(look, 12.0, 600.0))
                .color(look.kit.c.text_inverse),
        )
        .child(keycap(
            KeycapSpec {
                key: "emoji-footer-copy-cap".to_owned(),
                label: "Enter",
                radius: radii.cap,
                border: look.kit.c.text_inverse,
                fg: look.kit.c.text_inverse,
                bg: None,
            },
            look,
        ))
}

struct HintSpec<'a> {
    key: &'static str,
    cap: &'static str,
    label: &'a str,
    radius: f32,
}

fn hint_group(spec: HintSpec<'_>, look: &KylverLook) -> El {
    row()
        .key(spec.key)
        .items_center()
        .gap(5.0)
        .child(keycap(
            KeycapSpec {
                key: format!("{}:cap", spec.key),
                label: spec.cap,
                radius: spec.radius,
                border: look.text_base,
                fg: look.text_strong,
                bg: Some(bg_deep(look)),
            },
            look,
        ))
        .child(
            text(spec.label)
                .font(ui_font(look, 11.0, 400.0))
                .color(look.text_base),
        )
}

struct KeycapSpec<'a> {
    key: String,
    label: &'a str,
    radius: f32,
    border: Color,
    fg: Color,
    bg: Option<Color>,
}

fn keycap(spec: KeycapSpec<'_>, look: &KylverLook) -> El {
    let mut cap = row().key(spec.key);
    if let Some(fill) = spec.bg {
        cap = cap.fill(fill);
    }
    cap.border(1.0, spec.border)
        .radius(spec.radius)
        .py(1.0)
        .px(5.0)
        .items_center()
        .justify_center()
        .child(
            text(spec.label)
                .font(ui_font(look, 10.5, 500.0))
                .color(spec.fg),
        )
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn sentence_case(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().to_string();
    out.push_str(chars.as_str());
    out
}
