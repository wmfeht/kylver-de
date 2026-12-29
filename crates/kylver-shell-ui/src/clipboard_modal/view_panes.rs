// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_shell_core::ComponentHost;
use rune::{Color, El, SurfaceFit, col, el, row, spacer, text};

use super::preview_cache::PreviewStatus;
use super::state::{
    ClipboardItem, ClipboardItemKind, ClipboardModalAction, ClipboardModalState,
    sanitize_detail_text,
};
use super::view::{
    BtnSpec, Layout, ViewCtx, action_btn, build_search_field, row_key, rule_h, ui_font,
};
use crate::picker_common::wheel_direction;

const THUMB_DECODE_PX: u32 = 64;
const MAX_THUMB_WINDOW_RADIUS: usize = 28;
const DEFAULT_SCROLLBAR_ROOM: f32 = 8.0;

pub(super) fn build_body(state: &ClipboardModalState, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    if state.filtered.is_empty() {
        return empty_body(state, layout, vctx);
    }
    let search = build_search_field(state, layout.list_row_width, layout, vctx);
    let list_pane = build_list_pane(state, layout, search, vctx);
    let active = &state.filtered[state.selected.min(state.filtered.len() - 1)];
    let preview_pane = build_preview_pane(active, layout, state, vctx);
    let split = split_container(list_pane, preview_pane, layout, vctx.look);
    el().key("clipboard-body-shell")
        .w(layout.width)
        .fill(vctx.look.bg_base)
        .clip_rounded(0.0)
        .child(split)
}

fn split_container(list_pane: El, preview_pane: El, layout: &Layout, look: &KylverLook) -> El {
    if layout.stacked {
        return col()
            .key("clipboard-split")
            .w(layout.width)
            .gap(0.0)
            .items_stretch()
            .child(list_pane)
            .child(rule_h(
                layout.width,
                look.border_base,
                "clipboard-split-divider",
            ))
            .child(preview_pane);
    }
    row()
        .key("clipboard-split")
        .w(layout.width)
        .gap(0.0)
        .items_stretch()
        .child(list_pane)
        .child(
            el().key("clipboard-split-divider")
                .w(1.0)
                .fill(look.border_base),
        )
        .child(preview_pane)
}

fn empty_body(state: &ClipboardModalState, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let search = build_search_field(state, layout.inner_width, layout, vctx);
    let msg = if state.query.is_empty() {
        "Clipboard history is empty"
    } else {
        "No matching clipboard entries"
    };
    col()
        .key("clipboard-body-shell")
        .w(layout.width)
        .fill(look.bg_base)
        .py(12.0)
        .px(layout.side_pad)
        .gap(10.0)
        .child(search)
        .child(
            col()
                .key("clipboard-empty")
                .w(layout.inner_width)
                .h((layout.pane_height - 56.0).clamp(96.0, 260.0))
                .items_center()
                .justify_center()
                .gap(8.0)
                .child(el().key("clipboard-empty-icon").center().child(icon_el(
                    IconName::Clipboard,
                    28.0,
                    look.text_muted,
                )))
                .child(
                    text(msg)
                        .key("clipboard-empty-label")
                        .font(ui_font(look, 13.0, 400.0))
                        .color(look.text_muted)
                        .max_w(layout.inner_width)
                        .truncate(),
                ),
        )
}

fn build_list_pane(
    state: &ClipboardModalState,
    layout: &Layout,
    search: El,
    vctx: &ViewCtx<'_>,
) -> El {
    let (start, end) = state.visible_window();
    let row_w = if state.filtered.len() > 4 {
        layout.list_row_width - DEFAULT_SCROLLBAR_ROOM
    } else {
        layout.list_row_width
    };
    let query_token = state
        .query
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut scroll = list_scroll_container(layout, vctx);
    for (idx, entry) in state.filtered[start..end].iter().enumerate() {
        let abs_idx = start + idx;
        scroll = scroll.child(build_row(
            RowSpec {
                entry,
                index_1based: abs_idx + 1,
                selected_0based: state.selected,
                row_width: row_w,
                item_radius: layout.item_radius,
                query_token: &query_token,
            },
            vctx,
        ));
    }
    let pad_v = if layout.pane_height < 160.0 {
        8.0
    } else {
        12.0
    };
    let gap = if layout.pane_height < 160.0 {
        6.0
    } else {
        10.0
    };
    col()
        .key("clipboard-left-pane")
        .w(layout.list_width)
        .fill(vctx.look.bg_base)
        .py(pad_v)
        .gap(gap)
        .child(
            el().key("clipboard-search-wrap")
                .w(layout.list_width)
                .pl(layout.side_pad)
                .pr(layout.side_pad)
                .child(search),
        )
        .child(scroll)
}

fn list_scroll_container(layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let max_h = if layout.stacked {
        148.0
    } else {
        let sub = if layout.pane_height < 160.0 {
            54.0
        } else {
            62.0
        };
        (layout.pane_height - sub).max(48.0)
    };
    let state_wheel = Arc::clone(vctx.state_ref);
    col()
        .key("clipboard-list-scroll")
        .w(layout.list_width)
        .scroll(rune::el::ScrollSpec::default())
        .max_h(max_h)
        .clip_rounded(0.0)
        .pl(layout.side_pad)
        .pr(layout.side_pad)
        .pb(2.0)
        .gap(4.0)
        .on_wheel(
            move |_s: &mut ComponentHost, ev: rune::WheelEvent, _tx: &mut rune::Tx| {
                let dir = wheel_direction(&ev);
                if dir == 0 {
                    return false;
                }
                let _ = state_wheel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .reduce(ClipboardModalAction::Wheel(dir));
                true
            },
        )
}

struct RowSpec<'a> {
    entry: &'a ClipboardItem,
    index_1based: usize,
    selected_0based: usize,
    row_width: f32,
    item_radius: f32,
    query_token: &'a str,
}

fn build_row(spec: RowSpec<'_>, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let abs_idx = spec.index_1based.saturating_sub(1);
    let is_sel = abs_idx == spec.selected_0based;
    let id = spec.entry.id.clone();
    let d = Arc::clone(&vctx.dispatch);
    let bg = if is_sel {
        look.kit.alpha(look.accent, 0.16)
    } else {
        Color::TRANSPARENT
    };
    let mut row_el = row()
        .key(row_key(spec.index_1based, &spec.entry.id))
        .role("button")
        .label(format!("Paste clipboard entry {}", spec.index_1based))
        .w(spec.row_width)
        .items_center()
        .gap(8.0)
        .py(10.0)
        .px(12.0)
        .radius(spec.item_radius)
        .fill(bg)
        .hover_fill(if is_sel { bg } else { look.kit.c.hover })
        .on_press(move |host: &mut ComponentHost| {
            d(ClipboardModalAction::SelectEntry { id: id.clone() }, host);
        });
    if spec.entry.kind == ClipboardItemKind::Image {
        row_el = row_el.child(row_thumb(&spec, abs_idx, vctx));
    }
    row_el.child(row_text_block(&spec, is_sel, look))
}

fn row_thumb(spec: &RowSpec<'_>, abs_idx: usize, vctx: &ViewCtx<'_>) -> El {
    let radius = spec.item_radius.min(6.0);
    if abs_idx.abs_diff(spec.selected_0based) <= MAX_THUMB_WINDOW_RADIUS {
        return build_async_image(
            AsyncImageSpec {
                path: &spec.entry.path,
                max_px: THUMB_DECODE_PX,
                size: (44.0, 44.0),
                radius,
                fit: SurfaceFit::Fill,
                key: format!("clipboard-thumb:{}", spec.entry.id),
            },
            vctx,
        );
    }
    image_placeholder(
        PlaceholderSpec {
            key: format!("clipboard-thumb-placeholder:{}", spec.entry.id),
            size: (44.0, 44.0),
            radius,
            icon_size: 18.0,
        },
        vctx.look,
    )
}

fn row_text_block(spec: &RowSpec<'_>, is_sel: bool, look: &KylverLook) -> El {
    let entry = spec.entry;
    let preview = preview_line(entry, is_sel, spec.query_token, look);
    let secondary = if entry.kind == ClipboardItemKind::Image || entry.captured_at.is_empty() {
        entry.meta_label.as_str()
    } else {
        entry.captured_at.as_str()
    };
    let mut meta_row = row()
        .key(format!("clipboard-row-meta-row:{}", entry.id))
        .items_center()
        .justify_between()
        .gap(6.0)
        .min_w(0.0)
        .child(
            text(secondary)
                .key(format!("clipboard-row-meta:{}", entry.id))
                .grow(1.0)
                .min_w(0.0)
                .font(ui_font(look, 11.0, 400.0))
                .color(if is_sel {
                    look.text_base
                } else {
                    look.text_muted
                })
                .truncate(),
        );
    if is_sel {
        meta_row = meta_row.child(
            text("Click to paste")
                .key(format!("clipboard-row-hint:{}", entry.id))
                .font(ui_font(look, 11.0, 500.0))
                .color(look.text_accent),
        );
    }
    col()
        .key(format!("clipboard-row-text:{}", entry.id))
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .child(preview)
        .child(meta_row)
}

fn preview_line(entry: &ClipboardItem, is_sel: bool, query_token: &str, look: &KylverLook) -> El {
    let node = build_highlighted_preview(
        HighlightSpec {
            entry,
            is_sel,
            query_token,
            flex_mode: entry.pinned,
        },
        look,
    );
    if !entry.pinned {
        return node;
    }
    row()
        .key(format!("clipboard-row-title-row:{}", entry.id))
        .items_center()
        .gap(5.0)
        .min_w(0.0)
        .child(icon_el(IconName::Pin, 11.0, look.accent))
        .child(node)
}

struct HighlightSpec<'a> {
    entry: &'a ClipboardItem,
    is_sel: bool,
    query_token: &'a str,
    flex_mode: bool,
}

fn build_highlighted_preview(spec: HighlightSpec<'_>, look: &KylverLook) -> El {
    let weight = if spec.is_sel { 600.0 } else { 400.0 };
    let preview = &spec.entry.preview;
    if let Some((before, matched, after)) = split_highlight(preview, spec.query_token) {
        return highlighted_row(&spec, (before, matched, after), weight, look);
    }
    let mut t = text(preview)
        .key(format!("clipboard-row-preview:{}", spec.entry.id))
        .font(ui_font(look, 13.0, weight))
        .color(look.text_strong)
        .truncate();
    if spec.flex_mode {
        t = t.grow(1.0).min_w(0.0);
    }
    t
}

fn split_highlight<'a>(preview: &'a str, token: &str) -> Option<(&'a str, &'a str, &'a str)> {
    if token.is_empty() {
        return None;
    }
    let lower = preview.to_lowercase();
    if lower.len() != preview.len() {
        return None;
    }
    let start = lower.find(token)?;
    let end = start + token.len();
    Some((&preview[..start], &preview[start..end], &preview[end..]))
}

fn highlighted_row(
    spec: &HighlightSpec<'_>,
    parts: (&str, &str, &str),
    weight: f32,
    look: &KylverLook,
) -> El {
    let (before, matched, after) = parts;
    let mut r = row()
        .key(format!("clipboard-row-preview:{}", spec.entry.id))
        .min_w(0.0)
        .gap(0.0)
        .items_center()
        .clip_rounded(0.0);
    if spec.flex_mode {
        r = r.grow(1.0);
    }
    if !before.is_empty() {
        r = r.child(
            text(before)
                .font(ui_font(look, 13.0, weight))
                .color(look.text_strong),
        );
    }
    r = r.child(
        text(matched)
            .key(format!("clipboard-row-match:{}", spec.entry.id))
            .font(ui_font(look, 13.0, 600.0))
            .color(look.text_accent),
    );
    if !after.is_empty() {
        r = r.child(
            text(after)
                .grow(1.0)
                .min_w(0.0)
                .font(ui_font(look, 13.0, weight))
                .color(look.text_strong)
                .truncate(),
        );
    }
    r
}

fn build_preview_pane(
    active: &ClipboardItem,
    layout: &Layout,
    state: &ClipboardModalState,
    vctx: &ViewCtx<'_>,
) -> El {
    let pad_h = if layout.stacked || layout.preview_width < 290.0 {
        10.0
    } else {
        16.0
    };
    let (pad_v, gap) = preview_spacing(layout.pane_height);
    let content_w = (layout.preview_width - pad_h * 2.0).max(120.0);
    let mut pane = col()
        .key("clipboard-preview-pane")
        .w(layout.preview_width)
        .max_h(layout.pane_height)
        .fill(vctx.look.bg_bar)
        .py(pad_v)
        .px(pad_h)
        .gap(gap)
        .child(preview_header(active, content_w, vctx.look));
    pane = if active.kind == ClipboardItemKind::Image {
        let img_h = (layout.pane_height - 150.0).clamp(32.0, 180.0);
        let decode_px = state.config.decode_max_px.clamp(128, 512);
        pane.child(build_async_image(
            AsyncImageSpec {
                path: &active.path,
                max_px: decode_px,
                size: (content_w, img_h),
                radius: layout.item_radius,
                fit: SurfaceFit::Fit,
                key: format!("clipboard-preview-image:{}", active.id),
            },
            vctx,
        ))
        .child(
            text(&active.preview)
                .key("clipboard-preview-img-title")
                .font(ui_font(vctx.look, 12.0, 500.0))
                .color(vctx.look.text_strong)
                .truncate(),
        )
    } else {
        pane.child(preview_text_scroll(
            active,
            content_w,
            layout.pane_height,
            vctx.look,
        ))
    };
    pane.child(spacer())
        .child(build_preview_actions(active, content_w, layout, vctx))
}

fn preview_spacing(pane_height: f32) -> (f32, f32) {
    if pane_height < 120.0 {
        (8.0, 6.0)
    } else if pane_height < 160.0 {
        (10.0, 8.0)
    } else {
        (12.0, 10.0)
    }
}

fn preview_header(active: &ClipboardItem, content_w: f32, look: &KylverLook) -> El {
    let meta_key = if active.kind == ClipboardItemKind::Image {
        "clipboard-preview-img-meta"
    } else {
        "clipboard-preview-text-meta"
    };
    let mut meta_group = row()
        .key("clipboard-preview-meta-group")
        .items_center()
        .gap(5.0)
        .min_w(0.0);
    if active.pinned {
        meta_group = meta_group.child(icon_el(IconName::Pin, 12.0, look.accent));
    }
    meta_group = meta_group.child(
        text(build_detail_meta(active))
            .key(meta_key)
            .font(ui_font(look, 11.0, 400.0))
            .color(look.text_muted)
            .truncate(),
    );
    row()
        .key("clipboard-preview-header")
        .w(content_w)
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text("Preview")
                .key("clipboard-preview-heading")
                .font(ui_font(look, 13.0, 600.0))
                .color(look.text_strong),
        )
        .child(meta_group)
}

fn preview_text_scroll(
    active: &ClipboardItem,
    content_w: f32,
    pane_height: f32,
    look: &KylverLook,
) -> El {
    let reserve = if pane_height < 120.0 {
        78.0
    } else if pane_height < 160.0 {
        92.0
    } else {
        116.0
    };
    let scroll_key = format!("clipboard-preview-text-scroll:{}", active.id);
    let viewport = col()
        .key(scroll_key.clone())
        .w(content_w)
        .min_h(0.0)
        .min_w(0.0)
        .scroll(rune::el::ScrollSpec::default())
        .max_h((pane_height - reserve).max(16.0))
        .clip_rounded(0.0)
        .pr(12.0)
        .pb(4.0)
        .child(
            text(sanitize_detail_text(&active.text))
                .key("clipboard-preview-text-body")
                .w(content_w - 12.0)
                .max_w(content_w - 12.0)
                .font(ui_font(look, 12.0, 400.0))
                .color(look.text_strong)
                .wrap_anywhere(),
        );
    crate::luau_scroll::wrap_vertical_scroll::<ComponentHost>(
        viewport,
        &scroll_key,
        look,
        crate::luau_scroll::ScrollBarPlacement::INSIDE,
    )
    .key(format!("clipboard-preview-text-slot:{}", active.id))
}

fn build_preview_actions(
    active: &ClipboardItem,
    content_w: f32,
    layout: &Layout,
    vctx: &ViewCtx<'_>,
) -> El {
    let action_gap = if layout.stacked || content_w < 272.0 {
        4.0
    } else {
        8.0
    };
    let left = row()
        .key("clipboard-preview-actions-left")
        .items_center()
        .gap(action_gap)
        .child(copy_action_btn(layout, vctx))
        .child(pin_action_btn(active, layout, vctx));
    let remove_btn = delete_action_btn(active, layout, vctx);
    if layout.stacked || content_w < 252.0 {
        return col()
            .key("clipboard-preview-actions")
            .w(content_w)
            .items_start()
            .gap(6.0)
            .child(left)
            .child(remove_btn);
    }
    row()
        .key("clipboard-preview-actions")
        .w(content_w)
        .items_center()
        .justify_between()
        .clip_rounded(0.0)
        .gap(action_gap)
        .child(left)
        .child(remove_btn)
}

fn copy_action_btn(layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let d_copy = Arc::clone(&vctx.dispatch);
    action_btn(
        BtnSpec {
            key: "clipboard-preview-copy-btn",
            label: "Copy",
            icon: Some((IconName::Copy, look.kit.c.text_inverse)),
            bg: look.accent,
            fg: look.kit.c.text_inverse,
            border: None,
            radius: layout.item_radius,
            pad: (6.0, if layout.stacked { 10.0 } else { 16.0 }),
            font_size: 12.0,
            weight: 600.0,
            a11y_label: "Copy to clipboard",
        },
        look,
        move |host| d_copy(ClipboardModalAction::CopySelected, host),
    )
}

fn pin_action_btn(active: &ClipboardItem, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let pin_id = active.id.clone();
    let d_pin = Arc::clone(&vctx.dispatch);
    let label = if active.pinned { "Unpin" } else { "Pin" };
    let icon = if active.pinned {
        IconName::PinOff
    } else {
        IconName::Pin
    };
    let fg = if active.pinned {
        look.text_accent
    } else {
        look.text_strong
    };
    let bg = if active.pinned {
        look.kit.alpha(look.accent, 0.16)
    } else {
        look.bg_bar
    };
    let border = if active.pinned {
        look.accent
    } else {
        look.text_muted
    };
    action_btn(
        BtnSpec {
            key: "clipboard-preview-pin-btn",
            label,
            icon: Some((icon, fg)),
            bg,
            fg,
            border: Some(border),
            radius: layout.item_radius,
            pad: (6.0, if layout.stacked { 8.0 } else { 14.0 }),
            font_size: 12.0,
            weight: 500.0,
            a11y_label: label,
        },
        look,
        move |host| {
            d_pin(
                ClipboardModalAction::TogglePin {
                    id: Some(pin_id.clone()),
                },
                host,
            );
        },
    )
}

fn delete_action_btn(active: &ClipboardItem, layout: &Layout, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let del_id = active.id.clone();
    let d_del = Arc::clone(&vctx.dispatch);
    action_btn(
        BtnSpec {
            key: "clipboard-preview-delete-btn",
            label: "Remove",
            icon: Some((IconName::Trash, look.text_danger)),
            bg: look.bg_bar,
            fg: look.text_strong,
            border: Some(look.kit.alpha(look.text_danger, 0.45)),
            radius: layout.item_radius,
            pad: (6.0, 6.0),
            font_size: 12.0,
            weight: 500.0,
            a11y_label: "Remove clipboard entry",
        },
        look,
        move |host| {
            d_del(
                ClipboardModalAction::DeleteEntry {
                    id: Some(del_id.clone()),
                },
                host,
            );
        },
    )
}

struct AsyncImageSpec<'a> {
    path: &'a str,
    max_px: u32,
    size: (f32, f32),
    radius: f32,
    fit: SurfaceFit,
    key: String,
}

fn build_async_image(spec: AsyncImageSpec<'_>, vctx: &ViewCtx<'_>) -> El {
    match vctx
        .preview_cache
        .get_or_request(spec.path, spec.max_px, vctx.dispatcher)
    {
        PreviewStatus::Ready(pixels) => el()
            .key(spec.key)
            .size(spec.size.0, spec.size.1)
            .radius(spec.radius)
            .clip_rounded(spec.radius)
            .pixels_fit(&pixels.to_rune_pixels(), spec.fit),
        PreviewStatus::Pending | PreviewStatus::Failed => image_placeholder(
            PlaceholderSpec {
                key: spec.key,
                size: spec.size,
                radius: spec.radius,
                icon_size: (spec.size.1 * 0.4).clamp(14.0, 32.0),
            },
            vctx.look,
        ),
    }
}

struct PlaceholderSpec {
    key: String,
    size: (f32, f32),
    radius: f32,
    icon_size: f32,
}

fn image_placeholder(spec: PlaceholderSpec, look: &KylverLook) -> El {
    el().key(spec.key)
        .size(spec.size.0, spec.size.1)
        .radius(spec.radius)
        .fill(look.bg_raised)
        .center()
        .child(icon_el(IconName::Image, spec.icon_size, look.text_muted))
}

fn build_detail_meta(entry: &ClipboardItem) -> String {
    let mut parts = Vec::with_capacity(3);
    if entry.kind == ClipboardItemKind::Image {
        if let (Some(w), Some(h)) = (entry.width, entry.height) {
            parts.push(format!("{w}\u{00d7}{h}"));
        }
        if let Some(sz) = entry.size_bytes {
            parts.push(super::state::format_bytes(sz));
        }
        if !entry.mime.is_empty() {
            parts.push(entry.mime.clone());
        }
        return parts.join(" \u{00b7} ");
    }
    if !entry.mime.is_empty() {
        parts.push(entry.mime.clone());
    }
    let count_lbl = if entry.char_count == 1 {
        "1 char".to_owned()
    } else {
        format!("{} chars", entry.char_count)
    };
    parts.push(count_lbl);
    parts.join(" \u{00b7} ")
}
