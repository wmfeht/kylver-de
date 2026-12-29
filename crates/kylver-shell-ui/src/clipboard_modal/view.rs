// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_shell_core::{ComponentHost, ShellDispatcher};
use rune::{Color, El, TextStyle, col, el, row, text};

use super::preview_cache::PreviewCache;
use super::state::{ClipboardModalAction, ClipboardModalState};
use super::view_panes::build_body;
use crate::picker_common::{FontSpec, body_font, resolve_radius};

pub(super) type DispatchFn = Arc<dyn Fn(ClipboardModalAction, &mut ComponentHost) + Send + Sync>;

pub(super) struct ViewCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) preview_cache: &'a PreviewCache,
    pub(super) dispatcher: &'a ShellDispatcher,
    pub(super) output_size: (f32, f32),
    pub(super) corner_radius: f32,
    pub(super) dispatch: DispatchFn,
    pub(super) state_ref: &'a Arc<Mutex<ClipboardModalState>>,
}

pub(super) struct Layout {
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) stacked: bool,
    pub(super) side_pad: f32,
    pub(super) inner_width: f32,
    pub(super) list_width: f32,
    pub(super) list_row_width: f32,
    pub(super) preview_width: f32,
    pub(super) pane_height: f32,
    pub(super) item_radius: f32,
    pub(super) cap_radius: f32,
}

pub(super) fn row_key(index_1based: usize, id: &str) -> String {
    format!("clipboard-row:{index_1based}:{id}")
}

#[must_use]
pub(super) fn render_clipboard_modal(vctx: &ViewCtx<'_>) -> El {
    let snapshot = vctx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let layout = compute_layout(vctx.output_size, vctx.corner_radius, &snapshot);
    let show_confirm = snapshot.clear_confirm && !snapshot.entries.is_empty();
    let mut root = root_container(&layout, show_confirm)
        .key("kylver-clipboard-modal")
        .w(layout.width)
        .fill(vctx.look.bg_base)
        .clip_rounded(0.0)
        .child(build_header(&snapshot, &layout, vctx))
        .child(rule_h(
            layout.width,
            vctx.look.border_base,
            "clipboard-header-sep",
        ));
    if show_confirm {
        root = root.child(confirm_wrap(&snapshot, &layout, vctx));
    }
    if let Some(err) = snapshot.last_error.as_deref() {
        root = root.child(build_error_banner(err, &layout, vctx.look));
    }
    root.child(build_body(&snapshot, &layout, vctx))
        .child(rule_h(
            layout.width,
            vctx.look.border_base,
            "clipboard-footer-sep",
        ))
        .child(build_footer(&snapshot, &layout, vctx.look, show_confirm))
}

fn root_container(layout: &Layout, show_confirm: bool) -> El {
    let needs_scroll =
        layout.stacked || layout.height < 260.0 || (show_confirm && layout.height < 320.0);
    if needs_scroll {
        col()
            .scroll(rune::el::ScrollSpec::default())
            .max_h(layout.height)
    } else {
        col().max_h(layout.height)
    }
}

fn confirm_wrap(state: &ClipboardModalState, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    el().key("clipboard-clear-confirm-wrap")
        .w(layout.width)
        .fill(vctx.look.bg_base)
        .pt(8.0)
        .pl(layout.side_pad)
        .pr(layout.side_pad)
        .child(build_clear_confirm_bar(state, layout, vctx))
}

fn compute_layout(
    output_size: (f32, f32),
    corner_radius: f32,
    state: &ClipboardModalState,
) -> Layout {
    let width = (output_size.0.max(320.0) * 0.90).clamp(240.0, 760.0);
    let height = output_size.1.max(240.0) * 0.85;
    let stacked = width < 490.0;
    let confirm_reserve = confirm_height_reserve(state, stacked);
    let pane_height = (height - 150.0 - confirm_reserve).clamp(96.0, 360.0);
    let side_pad = if stacked { 10.0 } else { 16.0 };
    let list_width = if stacked {
        width
    } else {
        ((width - 1.0) * 0.5).floor()
    };
    let radius = resolve_radius(corner_radius, 12.0);
    Layout {
        width,
        height,
        stacked,
        side_pad,
        inner_width: width - side_pad * 2.0,
        list_width,
        list_row_width: list_width - side_pad * 2.0,
        preview_width: if stacked {
            width
        } else {
            width - list_width - 1.0
        },
        pane_height,
        item_radius: radius.min(8.0),
        cap_radius: radius.min(3.0),
    }
}

fn confirm_height_reserve(state: &ClipboardModalState, stacked: bool) -> f32 {
    if !state.clear_confirm || state.entries.is_empty() {
        return 0.0;
    }
    if stacked && state.pinned_count() > 0 {
        86.0
    } else {
        52.0
    }
}

pub(super) fn ui_font(look: &KylverLook, size: f32, weight: f32) -> TextStyle {
    body_font(look, FontSpec { size, weight })
}

pub(super) fn rule_h(width: f32, color: Color, key: &'static str) -> El {
    el().key(key).w(width).h(1.0).fill(color)
}

fn build_error_banner(err: &str, layout: &Layout, look: &KylverLook) -> El {
    row()
        .key("clipboard-error-banner")
        .w(layout.width)
        .px(layout.side_pad)
        .py(6.0)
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

fn build_header(state: &ClipboardModalState, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let total = state.entries.len();
    let pinned = state.pinned_count();
    let left = header_left(total, pinned, layout.stacked, look);
    let right = header_right(total, state.clear_confirm, layout, vctx);
    row()
        .key("clipboard-header")
        .w(layout.width)
        .fill(look.bg_base)
        .py(10.0)
        .px(layout.side_pad)
        .clip_rounded(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(left)
        .child(right)
}

fn header_left(total: usize, pinned: usize, stacked: bool, look: &KylverLook) -> El {
    let mut left = row()
        .key("clipboard-header-left")
        .grow(1.0)
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(el().key("clipboard-title-icon").center().child(icon_el(
            IconName::Clipboard,
            18.0,
            look.accent,
        )))
        .child(
            text("Clipboard")
                .key("clipboard-title")
                .font(ui_font(look, 15.0, 700.0))
                .color(look.text_strong),
        );
    if !stacked {
        left = left.child(
            text(item_summary(total, pinned))
                .key("clipboard-header-summary")
                .font(ui_font(look, 12.0, 400.0))
                .color(look.text_muted)
                .truncate(),
        );
    }
    left
}

fn header_right(total: usize, confirm_open: bool, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let mut right = row().key("clipboard-header-right").items_center().gap(4.0);
    if total > 0 && !confirm_open {
        let label = if layout.stacked {
            "Clear"
        } else {
            "Clear history"
        };
        let d = Arc::clone(&vctx.dispatch);
        right = right.child(action_btn(
            BtnSpec {
                key: "clipboard-clear-btn",
                label,
                icon: Some((IconName::Trash, look.text_danger)),
                bg: look.bg_base,
                fg: look.text_strong,
                border: Some(look.kit.alpha(look.text_danger, 0.45)),
                radius: layout.item_radius,
                pad: (4.0, 10.0),
                font_size: 12.0,
                weight: 500.0,
                a11y_label: label,
            },
            look,
            move |host| {
                d(
                    ClipboardModalAction::TriggerClear {
                        include_pinned: false,
                    },
                    host,
                );
            },
        ));
    }
    let d_close = Arc::clone(&vctx.dispatch);
    right.child(close_icon_btn(layout.item_radius, look, move |host| {
        d_close(ClipboardModalAction::Close { reason: "escape" }, host);
    }))
}

fn close_icon_btn(
    radius: f32,
    look: &KylverLook,
    on_press: impl Fn(&mut ComponentHost) + Send + Sync + 'static,
) -> El {
    el().key("clipboard-close-btn")
        .role("button")
        .label("Close")
        .py(4.0)
        .px(6.0)
        .radius(radius)
        .hover_fill(look.kit.c.hover)
        .center()
        .on_press(on_press)
        .child(icon_el(IconName::Close, 14.0, look.text_strong))
}

fn build_clear_confirm_bar(state: &ClipboardModalState, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let pinned = state.pinned_count();
    let wipe_mode = state.clear_include_pinned || pinned == 0;
    let mut actions = confirm_actions(state, layout, vctx, wipe_mode);
    let border_color = if wipe_mode {
        look.border_danger
    } else {
        look.border_base
    };
    if layout.stacked && pinned > 0 {
        return stacked_confirm_bar(&mut actions, layout, border_color, look);
    }
    let mut bar = row()
        .key("clipboard-clear-confirm-bar")
        .w(layout.inner_width)
        .py(5.0)
        .px(8.0)
        .radius(layout.item_radius)
        .fill(look.bg_raised)
        .border(1.0, border_color)
        .items_center()
        .justify_end()
        .gap(8.0);
    for btn in actions {
        bar = bar.child(btn);
    }
    bar
}

fn confirm_actions(
    state: &ClipboardModalState,
    layout: &Layout,
    vctx: &ViewCtx<'_>,
    wipe_mode: bool,
) -> Vec<El> {
    let look = vctx.look;
    let total = state.entries.len();
    let pinned = state.pinned_count();
    let unpinned = total.saturating_sub(pinned);
    let mut actions = vec![cancel_clear_btn(layout, vctx)];
    if wipe_mode {
        let lbl = delete_all_label(total, pinned);
        actions.push(confirm_btn(
            "clipboard-clear-btn",
            &lbl,
            state.clear_include_pinned,
            (true, layout, vctx),
        ));
        return actions;
    }
    if unpinned > 0 {
        let lbl = format!("Clear {unpinned} unpinned");
        actions.push(confirm_btn(
            "clipboard-clear-btn",
            &lbl,
            false,
            (false, layout, vctx),
        ));
    }
    let all_lbl = delete_all_label(total, pinned);
    actions.push(confirm_btn(
        "clipboard-clear-all-btn",
        &all_lbl,
        true,
        (true, layout, vctx),
    ));
    let _ = look;
    actions
}

fn cancel_clear_btn(layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d_cancel = Arc::clone(&vctx.dispatch);
    action_btn(
        BtnSpec {
            key: "clipboard-clear-cancel-btn",
            label: "Cancel",
            icon: None,
            bg: Color::TRANSPARENT,
            fg: look.text_strong,
            border: None,
            radius: layout.item_radius,
            pad: (6.0, if layout.stacked { 8.0 } else { 10.0 }),
            font_size: 12.0,
            weight: 500.0,
            a11y_label: "Cancel clear",
        },
        look,
        move |host| d_cancel(ClipboardModalAction::CancelClear, host),
    )
}

fn confirm_btn(
    key: &'static str,
    lbl: &str,
    include_pinned: bool,
    style: (bool, &Layout, &ViewCtx<'_>),
) -> El {
    let (danger, layout, vctx) = style;
    let look = vctx.look;
    let d = Arc::clone(&vctx.dispatch);
    let spec = BtnSpec {
        key,
        label: lbl,
        icon: None,
        bg: if danger {
            look.text_danger
        } else {
            look.bg_elevated
        },
        fg: if danger {
            look.kit.c.text_inverse
        } else {
            look.text_strong
        },
        border: (!danger).then_some(look.border_base),
        radius: layout.item_radius,
        pad: (6.0, 12.0),
        font_size: 12.0,
        weight: if danger { 600.0 } else { 500.0 },
        a11y_label: lbl,
    };
    action_btn(spec, look, move |host| {
        d(ClipboardModalAction::TriggerClear { include_pinned }, host);
    })
}

fn stacked_confirm_bar(
    actions: &mut Vec<El>,
    layout: &Layout,
    border_color: Color,
    look: &KylverLook,
) -> El {
    let last = actions.pop();
    let mut top = row()
        .key("clipboard-clear-confirm-actions")
        .w(layout.inner_width - 16.0)
        .items_center()
        .justify_end()
        .gap(8.0);
    for btn in actions.drain(..) {
        top = top.child(btn);
    }
    let mut wrap = col()
        .key("clipboard-clear-confirm-bar")
        .w(layout.inner_width)
        .py(5.0)
        .px(8.0)
        .radius(layout.item_radius)
        .fill(look.bg_raised)
        .border(1.0, border_color)
        .gap(6.0)
        .items_end()
        .child(top);
    if let Some(btn) = last {
        wrap = wrap.child(btn);
    }
    wrap
}

pub(super) fn build_search_field(
    state: &ClipboardModalState,
    field_width: f32,
    layout: &Layout,
    vctx: &ViewCtx<'_>,
) -> El {
    let look = vctx.look;
    let has_query = !state.query.is_empty();
    let query_text = search_display_text(&state.query, field_width);
    let count_lbl = match_count_label(has_query, state.filtered.len(), state.entries.len());
    let mut inner = row()
        .key("clipboard-search-bar")
        .w((field_width - 12.0).max(80.0))
        .h(36.0)
        .fill(look.bg_bar)
        .border(1.0, look.text_muted)
        .radius(layout.item_radius)
        .py(3.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .child(el().key("clipboard-search-icon").center().child(icon_el(
            IconName::Search,
            14.0,
            if has_query {
                look.text_strong
            } else {
                look.text_muted
            },
        )))
        .child(
            text(query_text)
                .key("clipboard-search-query")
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
                .key("clipboard-match-count")
                .font(ui_font(look, 11.0, 400.0))
                .color(look.text_muted),
        );
    if has_query {
        inner = inner.child(clear_query_btn(layout.item_radius, vctx));
    }
    let focus_radius = if layout.item_radius <= 0.0 {
        0.0
    } else {
        layout.item_radius + 2.0
    };
    el().key("clipboard-search-focus")
        .w(field_width)
        .px(2.0)
        .py(2.0)
        .radius(focus_radius)
        .border(2.0, look.kit.c.border_focus)
        .center()
        .child(inner)
}

fn search_display_text(query: &str, field_width: f32) -> &str {
    if !query.is_empty() {
        query
    } else if field_width < 240.0 {
        "Search..."
    } else {
        "Search clipboard..."
    }
}

fn clear_query_btn(radius: f32, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d_clear = Arc::clone(&vctx.dispatch);
    el().key("clipboard-search-clear")
        .role("button")
        .h(24.0)
        .px(4.0)
        .py(2.0)
        .radius(radius)
        .label("Clear search")
        .hover_fill(look.kit.c.hover)
        .center()
        .on_press(move |host: &mut ComponentHost| {
            d_clear(ClipboardModalAction::ClearQuery, host);
        })
        .child(icon_el(IconName::Close, 12.0, look.text_base))
}

fn build_footer(
    state: &ClipboardModalState,
    layout: &Layout,
    look: &KylverLook,
    show_confirm: bool,
) -> El {
    if show_confirm {
        return confirm_footer(state, layout, look);
    }
    let esc_label = if state.query.is_empty() {
        "Close"
    } else {
        "Clear search"
    };
    let pairs: &[(&str, &str, &str)] = if layout.stacked {
        &[("enter", "Enter", "Paste"), ("esc", "Esc", esc_label)]
    } else {
        &[
            ("move", "\u{2191}\u{2193}", "Move"),
            ("enter", "Enter", "Paste"),
            ("pin", "Ctrl+P", "Pin"),
            ("delete", "Delete", "Remove"),
            ("esc", "Esc", esc_label),
        ]
    };
    let mut footer = row()
        .key("clipboard-footer")
        .w(layout.width)
        .fill(look.bg_base)
        .items_center()
        .justify_between()
        .py(10.0)
        .px(layout.side_pad)
        .gap(8.0)
        .clip_rounded(0.0);
    for &(id, key_lbl, action_lbl) in pairs {
        footer = footer.child(keycap_pair(
            KeycapSpec {
                id,
                key_lbl,
                action_lbl,
                radius: layout.cap_radius,
            },
            look,
        ));
    }
    footer
}

fn confirm_footer(state: &ClipboardModalState, layout: &Layout, look: &KylverLook) -> El {
    let total = state.entries.len();
    let pinned = state.pinned_count();
    let hint = clear_confirm_footer_hint(total, pinned, state.clear_include_pinned);
    let hint_color = if state.clear_include_pinned || pinned == 0 {
        look.text_danger
    } else {
        look.text_strong
    };
    row()
        .key("clipboard-footer")
        .w(layout.width)
        .fill(look.bg_base)
        .items_center()
        .justify_between()
        .py(10.0)
        .px(layout.side_pad)
        .gap(8.0)
        .child(
            text(hint)
                .key("clipboard-footer-hint")
                .grow(1.0)
                .min_w(0.0)
                .font(ui_font(look, 11.0, 400.0))
                .color(hint_color)
                .truncate(),
        )
        .child(
            text(item_summary(total, pinned))
                .key("clipboard-footer-total")
                .font(ui_font(look, 11.0, 400.0))
                .color(look.text_muted),
        )
}

struct KeycapSpec<'a> {
    id: &'a str,
    key_lbl: &'a str,
    action_lbl: &'a str,
    radius: f32,
}

fn keycap_pair(spec: KeycapSpec<'_>, look: &KylverLook) -> El {
    row()
        .key(format!("clipboard-keycap-pair-{}", spec.id))
        .items_center()
        .gap(7.0)
        .child(
            el().key(format!("clipboard-keycap-{}", spec.id))
                .fill(look.bg_bar)
                .border(1.0, look.text_muted)
                .radius(spec.radius)
                .py(3.0)
                .px(7.0)
                .center()
                .child(
                    text(spec.key_lbl)
                        .font(ui_font(look, 11.0, 500.0))
                        .color(look.text_strong),
                ),
        )
        .child(
            text(spec.action_lbl)
                .font(ui_font(look, 11.0, 400.0))
                .color(look.text_base),
        )
}

pub(super) struct BtnSpec<'a> {
    pub(super) key: &'static str,
    pub(super) label: &'a str,
    pub(super) icon: Option<(IconName, Color)>,
    pub(super) bg: Color,
    pub(super) fg: Color,
    pub(super) border: Option<Color>,
    pub(super) radius: f32,
    pub(super) pad: (f32, f32),
    pub(super) font_size: f32,
    pub(super) weight: f32,
    pub(super) a11y_label: &'a str,
}

pub(super) fn action_btn(
    spec: BtnSpec<'_>,
    look: &KylverLook,
    on_press: impl Fn(&mut ComponentHost) + Send + Sync + 'static,
) -> El {
    let mut r = row()
        .key(spec.key)
        .role("button")
        .label(spec.a11y_label)
        .py(spec.pad.0)
        .px(spec.pad.1)
        .radius(spec.radius)
        .fill(spec.bg)
        .hover_fill(look.kit.c.hover)
        .items_center()
        .justify_center()
        .gap(5.0)
        .on_press(on_press);
    if let Some(border) = spec.border {
        r = r.border(1.0, border);
    }
    if let Some((icon_name, icon_color)) = spec.icon {
        r = r.child(icon_el(icon_name, spec.font_size + 1.0, icon_color));
    }
    r.child(
        text(spec.label)
            .font(ui_font(look, spec.font_size, spec.weight))
            .color(spec.fg),
    )
}

fn item_summary(total: usize, pinned: usize) -> String {
    let base = if total == 1 {
        "1 item".to_owned()
    } else {
        format!("{total} items")
    };
    if pinned > 0 {
        format!("{base} \u{00b7} {pinned} pinned")
    } else {
        base
    }
}

fn match_count_label(has_query: bool, filtered: usize, total: usize) -> String {
    if has_query {
        if filtered == 1 {
            "1 match".to_owned()
        } else {
            format!("{filtered} matches")
        }
    } else {
        item_summary(total, 0)
    }
}

fn pin_noun(count: usize) -> &'static str {
    if count == 1 { "pin" } else { "pins" }
}

fn delete_all_label(total: usize, pinned: usize) -> String {
    if total == 1 {
        let qualifier = if pinned > 0 { " pinned" } else { "" };
        return format!("Delete 1{qualifier} entry");
    }
    if pinned > 0 {
        format!(
            "Delete all {total}, including {pinned} {}",
            pin_noun(pinned)
        )
    } else {
        format!("Delete all {total}")
    }
}

fn clear_confirm_footer_hint(total: usize, pinned: usize, include_pinned: bool) -> String {
    if include_pinned || pinned == 0 {
        return format!(
            "Enter: {} \u{00b7} Esc: Cancel",
            delete_all_label(total, pinned)
        );
    }
    let unpinned = total.saturating_sub(pinned);
    if unpinned == 0 {
        return if total == 1 {
            "No unpinned items \u{00b7} Red deletes 1 pinned entry \u{00b7} Esc: Cancel".to_owned()
        } else {
            format!(
                "No unpinned items \u{00b7} Red deletes all {total} ({pinned} {}) \u{00b7} Esc: Cancel",
                pin_noun(pinned)
            )
        };
    }
    format!(
        "Enter: Clear {unpinned} unpinned \u{00b7} Red deletes all {total} ({pinned} {}) \u{00b7} Esc: Cancel",
        pin_noun(pinned)
    )
}
