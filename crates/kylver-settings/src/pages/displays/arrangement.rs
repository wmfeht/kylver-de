// SPDX-License-Identifier: MIT

use super::*;
use crate::search::SearchMeta;

/// Quick alignment action relative to the primary/reference display on the arrangement canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickAlign {
    /// Place the selected monitor immediately to the left of the reference display.
    SnapLeft,
    /// Place the selected monitor immediately to the right of the reference display.
    SnapRight,
    /// Align the selected monitor's top edge with the reference display's top edge.
    AlignTop,
    /// Vertically center the selected monitor relative to the reference display.
    CenterVertically,
}

pub(super) fn rects_overlap_logical(a: &LogicalMonitorRect, b: &LogicalMonitorRect) -> bool {
    let ax0 = i64::from(a.x);
    let ay0 = i64::from(a.y);
    let ax1 = ax0 + i64::from(a.width.max(1));
    let ay1 = ay0 + i64::from(a.height.max(1));

    let bx0 = i64::from(b.x);
    let by0 = i64::from(b.y);
    let bx1 = bx0 + i64::from(b.width.max(1));
    let by1 = by0 + i64::from(b.height.max(1));

    ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0
}

fn candidate_overlaps_peers(
    x: i32,
    y: i32,
    selected: &LogicalMonitorRect,
    peers: &[LogicalMonitorRect],
) -> bool {
    let probe = LogicalMonitorRect {
        x,
        y,
        ..selected.clone()
    };
    peers.iter().any(|peer| rects_overlap_logical(&probe, peer))
}

/// Computes a non-overlapping logical `(x, y)` coordinate for `selected_name` using a
/// [`QuickAlign`] operation relative to the primary/reference display in `outputs`.
#[must_use]
pub fn compute_quick_align(
    outputs: &[OutputSummary],
    selected_name: &str,
    align: QuickAlign,
) -> Option<(i32, i32)> {
    let selected_out = outputs.iter().find(|o| o.name == selected_name)?;
    let peers_out: Vec<&OutputSummary> =
        outputs.iter().filter(|o| o.name != selected_name).collect();
    if peers_out.is_empty() {
        return None;
    }

    let anchor_out = peers_out
        .iter()
        .copied()
        .find(|o| o.focused && is_independent_output(o))
        .or_else(|| peers_out.iter().copied().find(|o| is_independent_output(o)))
        .unwrap_or(peers_out[0]);

    let sel = LogicalMonitorRect::from_output(selected_out);
    let anchor = LogicalMonitorRect::from_output(anchor_out);
    let peers: Vec<LogicalMonitorRect> = peers_out
        .iter()
        .map(|o| LogicalMonitorRect::from_output(o))
        .collect();

    let min_peer_x = peers.iter().map(|p| p.x).min().unwrap_or(anchor.x);
    let max_peer_right = peers
        .iter()
        .map(|p| p.x.saturating_add(p.width))
        .max()
        .unwrap_or(anchor.x.saturating_add(anchor.width));

    let layout = Alignment {
        sel,
        anchor,
        peers,
        min_peer_x,
        max_peer_right,
    };
    Some(layout.position(align))
}

struct Alignment {
    sel: LogicalMonitorRect,
    anchor: LogicalMonitorRect,
    peers: Vec<LogicalMonitorRect>,
    min_peer_x: i32,
    max_peer_right: i32,
}

impl Alignment {
    fn position(&self, align: QuickAlign) -> (i32, i32) {
        let sel = &self.sel;
        let anchor = &self.anchor;
        let vertically_overlapping_anchor = i64::from(sel.y)
            < i64::from(anchor.y) + i64::from(anchor.height)
            && i64::from(sel.y) + i64::from(sel.height) > i64::from(anchor.y);

        match align {
            QuickAlign::SnapLeft | QuickAlign::SnapRight => {
                let ty = if vertically_overlapping_anchor {
                    sel.y
                } else {
                    anchor.y
                };
                self.snap_side(align, ty)
            }
            QuickAlign::AlignTop => self.align_at(anchor.y),
            QuickAlign::CenterVertically => {
                let delta = (i64::from(anchor.height) - i64::from(sel.height)) / 2;
                let ty = (i64::from(anchor.y) + delta)
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32;
                self.align_at(ty)
            }
        }
    }

    fn snap_side(&self, align: QuickAlign, ty: i32) -> (i32, i32) {
        let sel = &self.sel;
        let anchor = &self.anchor;
        let left = matches!(align, QuickAlign::SnapLeft);
        let tx = if left {
            anchor.x.saturating_sub(sel.width)
        } else {
            anchor.x.saturating_add(anchor.width)
        };
        if !candidate_overlaps_peers(tx, ty, sel, &self.peers) {
            return (tx, ty);
        }
        let outer_x = if left {
            self.min_peer_x.saturating_sub(sel.width)
        } else {
            self.max_peer_right
        };
        if !candidate_overlaps_peers(outer_x, ty, sel, &self.peers) {
            return (outer_x, ty);
        }
        self.fallback(outer_x, anchor.y)
    }

    fn align_at(&self, ty: i32) -> (i32, i32) {
        let sel = &self.sel;
        let anchor = &self.anchor;
        let peers = &self.peers;
        let min_peer_x = self.min_peer_x;
        let max_peer_right = self.max_peer_right;
        if !candidate_overlaps_peers(sel.x, ty, sel, peers) {
            return (sel.x, ty);
        }
        let right_x = anchor.x.saturating_add(anchor.width);
        let left_x = anchor.x.saturating_sub(sel.width);
        let preferred_order = if sel.x >= anchor.x {
            [
                right_x,
                left_x,
                max_peer_right,
                min_peer_x.saturating_sub(sel.width),
            ]
        } else {
            [
                left_x,
                right_x,
                min_peer_x.saturating_sub(sel.width),
                max_peer_right,
            ]
        };
        for cx in preferred_order {
            if !candidate_overlaps_peers(cx, ty, sel, peers) {
                return (cx, ty);
            }
        }
        self.fallback(sel.x, ty)
    }

    fn fallback(&self, x: i32, y: i32) -> (i32, i32) {
        let candidate = LogicalMonitorRect {
            x,
            y,
            ..self.sel.clone()
        };
        snap_monitor_position(&candidate, &self.peers)
    }
}

const CANVAS_META: SearchMeta = SearchMeta::new(
    "displays-arrangement-canvas-row",
    "Arrangement",
    "Drag monitors to arrange or use keyboard controls below.",
    "displays display monitors monitor arrangement canvas drag snap layout",
);
const EMPTY_CANVAS_DESC: &str =
    "No connected displays were reported by the compositor. Refresh Displays";
const QUICK_ALIGN_META: SearchMeta = SearchMeta::new(
    "displays-quick-align-row",
    "Quick alignment",
    "Snap the selected display beside or aligned with the primary monitor without overlap.",
    "displays arrangement quick align snap left snap right align top center vertically",
);
const POSITION_X_META: SearchMeta = SearchMeta::new(
    "displays-position-x",
    "Horizontal position (X)",
    "Logical X offset of the selected monitor in the multi-monitor desktop.",
    "displays arrangement position x horizontal coordinates keyboard",
);
const POSITION_Y_META: SearchMeta = SearchMeta::new(
    "displays-position-y",
    "Vertical position (Y)",
    "Logical Y offset of the selected monitor in the multi-monitor desktop.",
    "displays arrangement position y vertical coordinates keyboard",
);

fn canvas_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    if state.display_draft_outputs.is_empty() {
        CANVAS_META.matches_with(query, &[EMPTY_CANVAS_DESC])
    } else {
        CANVAS_META.matches(query)
    }
}

pub(super) fn matches_query(
    state: &SettingsState,
    selected: Option<&OutputSummary>,
    query: &SearchQuery,
) -> bool {
    if canvas_matches(state, query) {
        return true;
    }
    if selected.is_none() {
        return false;
    }
    if state.display_draft_outputs.len() >= 2 && QUICK_ALIGN_META.matches(query) {
        return true;
    }
    POSITION_X_META.matches(query) || POSITION_Y_META.matches(query)
}

pub(super) fn arrangement_section(ctx: &SectionContext<'_>) -> Option<El> {
    let look = &ctx.state.look;
    let mut rows = Vec::new();
    let show_canvas = ctx.output_hit || canvas_matches(ctx.state, ctx.query);
    ctx.push_if(&mut rows, show_canvas, || {
        canvas_row(ctx.state, ctx.selected)
    });
    if let Some(sel) = ctx.selected {
        let show_align =
            ctx.state.display_draft_outputs.len() >= 2 && ctx.matches(QUICK_ALIGN_META);
        ctx.push_if(&mut rows, show_align, || quick_align_toolbar(look, sel));
        ctx.push_if(&mut rows, ctx.matches(POSITION_X_META), || {
            position_row(look, sel, POSITION_X_META, true)
        });
        ctx.push_if(&mut rows, ctx.matches(POSITION_Y_META), || {
            position_row(look, sel, POSITION_Y_META, false)
        });
    }
    group_card(look, rows)
}

fn empty_canvas_row(state: &SettingsState) -> El {
    let look = &state.look;
    let outputs = &state.display_draft_outputs;
    let empty_canvas =
        monitor_arrangement_canvas(state, look, outputs, None, |_, _, _| {}, |_, _, _, _, _| {});
    col()
        .key("displays-arrangement-empty-wrapper")
        .w_full()
        .px(18.0)
        .py(16.0)
        .gap(12.0)
        .child(empty_canvas)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .child(
                    text("No connected displays were reported by the compositor.")
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted)
                        .grow(1.0)
                        .wrap(),
                )
                .child(action_button(
                    look,
                    "displays-refresh-empty".to_owned(),
                    "Refresh Displays",
                    Some(IconName::Refresh),
                    false,
                    false,
                    |s, _| s.refresh_displays(),
                )),
        )
}

fn canvas_row(state: &SettingsState, selected: Option<&OutputSummary>) -> El {
    let look = &state.look;
    let outputs = &state.display_draft_outputs;
    if outputs.is_empty() {
        return empty_canvas_row(state);
    }
    let selected_name = selected.map(|o| o.name.as_str());
    let canvas = monitor_arrangement_canvas(
        state,
        look,
        outputs,
        selected_name,
        |s, connector, _| {
            s.select_display(&connector);
        },
        |s, connector, target_x, target_y, _| {
            let snapped = {
                let Some(target) = s.display_draft_outputs.iter().find(|o| o.name == connector)
                else {
                    return;
                };
                let mut dragged = LogicalMonitorRect::from_output(target);
                dragged.x = target_x;
                dragged.y = target_y;
                let peers: Vec<LogicalMonitorRect> = s
                    .display_draft_outputs
                    .iter()
                    .filter(|o| o.name != connector)
                    .map(LogicalMonitorRect::from_output)
                    .collect();
                snap_monitor_position(&dragged, &peers)
            };
            s.update_display_draft(&connector, |out| {
                out.x = snapped.0;
                out.y = snapped.1;
            });
        },
    );

    let caption = selected.map_or_else(
                || "Select a monitor tile to edit its geometry and display mode.".to_owned(),
                |sel| {
                    let rect = LogicalMonitorRect::from_output(sel);
                    format!(
                        "{} \u{00B7} {}\u{00D7}{} logical at ({}, {}) \u{00B7} Drag monitors to arrange or use keyboard controls below.",
                        sel.name, rect.width, rect.height, rect.x, rect.y
                    )
                },
            );

    col()
        .key("displays-arrangement-canvas-row")
        .w_full()
        .px(18.0)
        .py(16.0)
        .gap(10.0)
        .child(canvas)
        .child(
            text(caption)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .wrap(),
        )
}

fn align_button(look: &KylverLook, conn: &str, spec: (&str, &str, QuickAlign)) -> El {
    let (key, label, align) = spec;
    let target_conn = conn.to_owned();
    action_button(
        look,
        format!("displays-align-{key}"),
        label,
        None,
        false,
        false,
        move |s, _| {
            if let Some((nx, ny)) =
                compute_quick_align(&s.display_draft_outputs, &target_conn, align)
            {
                s.update_display_draft(&target_conn, |out| {
                    out.x = nx;
                    out.y = ny;
                });
            }
        },
    )
}

fn quick_align_toolbar(look: &KylverLook, sel: &OutputSummary) -> El {
    let buttons = [
        ("snap-left", "Snap Left", QuickAlign::SnapLeft),
        ("snap-right", "Snap Right", QuickAlign::SnapRight),
        ("align-top", "Align Top", QuickAlign::AlignTop),
        (
            "center-vertically",
            "Center Vertically",
            QuickAlign::CenterVertically,
        ),
    ];
    let header = col()
        .gap(2.0)
        .child(
            text(QUICK_ALIGN_META.label)
                .font(row_title_font(look))
                .color(look.kit.c.text_base),
        )
        .child(
            text(QUICK_ALIGN_META.description)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .wrap(),
        );
    let strip = row().gap(8.0).items_center().children(
        buttons
            .into_iter()
            .map(|b| align_button(look, &sel.name, b)),
    );

    col()
        .key("displays-quick-align-row")
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(10.0)
        .child(header)
        .child(strip)
}

fn position_row(look: &KylverLook, sel: &OutputSummary, meta: SearchMeta, is_x: bool) -> El {
    let conn = sel.name.clone();
    let (axis, value) = if is_x { ("x", sel.x) } else { ("y", sel.y) };
    let label = format!("{} {} position", sel.name, axis.to_ascii_uppercase());
    let stepper = keyed_number_stepper(
        look,
        format!("displays-pos-{axis}-{}", sel.name),
        label,
        f64::from(value),
        Range::new(-16_384.0, 16_384.0, 10.0).page(100.0),
        "px",
        false,
        move |s, val, _| {
            let next = val.round() as i32;
            s.update_display_draft(&conn, |out| {
                if is_x {
                    out.x = next;
                } else {
                    out.y = next;
                }
            });
        },
    );
    option_row(look, meta.row_spec(), stepper)
}
