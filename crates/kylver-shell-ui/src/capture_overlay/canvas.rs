// SPDX-License-Identifier: MIT

use super::{
    CaptureOverlayState, CaptureTargetKind, CornerHandle, HANDLE_SIZE, MIN_REGION_EXTENT_PX,
    handle_hit_half, toolbar,
};
use kylver_kit::look::KylverLook;
use kylver_protocol::ipc::CaptureOverlayMode;
use rune::{Color, Cursor, Cx, El, Family, TextStyle, el, row, text};

const BADGE_MARGIN: f32 = 8.0;
const BADGE_GAP: f32 = 6.0;
const BADGE_PAD_X: f32 = 8.0;
const BADGE_BORDER: f32 = 1.0;
const BADGE_HEIGHT_FALLBACK: f32 = 24.0;
const BADGE_EST_CHAR_WIDTH: f32 = 7.4;

#[derive(Clone, Copy, Debug, PartialEq)]
struct BadgePlacement {
    anchor_x: f32,
    anchor_w: f32,
    y: f32,
    align_end: bool,
}

fn badge_char_width(ch: char) -> f32 {
    if ch.is_ascii() {
        return BADGE_EST_CHAR_WIDTH;
    }
    if matches!(ch, '×' | '•') {
        BADGE_EST_CHAR_WIDTH
    } else {
        BADGE_EST_CHAR_WIDTH * 1.6
    }
}

fn estimate_badge_width(badge_text: &str) -> f32 {
    let text_w: f32 = badge_text.chars().map(badge_char_width).sum();
    text_w + (BADGE_PAD_X + BADGE_BORDER) * 2.0
}

fn badge_placement(
    (vw, vh): (f32, f32),
    [rx, ry, rw, rh]: [f32; 4],
    (badge_w, badge_h): (f32, f32),
) -> BadgePlacement {
    let safe_x = BADGE_MARGIN.min(vw * 0.5);
    let safe_y = BADGE_MARGIN.min(vh * 0.5);
    let max_x = (vw - safe_x).max(safe_x);
    let max_y = (vh - safe_y - badge_h).max(safe_y);

    let above_y = ry - BADGE_GAP - badge_h;
    let below_y = ry + rh + BADGE_GAP;
    let y = if above_y >= safe_y {
        above_y
    } else if below_y + badge_h <= vh - safe_y {
        below_y
    } else {
        (ry + safe_y).clamp(safe_y, max_y)
    }
    .clamp(safe_y, max_y);

    let preferred_x = (rx + 2.0).max(safe_x);
    let right_space = (max_x - preferred_x).max(0.0);
    if badge_w <= right_space {
        return BadgePlacement {
            anchor_x: preferred_x,
            anchor_w: right_space,
            y,
            align_end: false,
        };
    }

    let right_edge = (rx + rw).clamp(safe_x, max_x);
    let end_x = if right_edge - safe_x >= badge_w.min(max_x - safe_x) {
        right_edge
    } else {
        max_x
    };
    BadgePlacement {
        anchor_x: safe_x,
        anchor_w: (end_x - safe_x).max(0.0),
        y,
        align_end: true,
    }
}

struct Canvas<'a> {
    state: &'a CaptureOverlayState,
    accent: Color,
    scrim: Color,
}

pub(super) fn render_overlay(state: &CaptureOverlayState, _cx: &mut Cx<CaptureOverlayState>) -> El {
    let look = &state.look;
    let (vw, vh) = state.viewport;
    let scrim = look.kit.alpha(look.bg_scrim, 0.52);
    let accent = if state.mode == CaptureOverlayMode::Video {
        look.border_danger
    } else {
        look.accent
    };

    let root = el()
        .key("capture-overlay-root")
        .w(vw)
        .h(vh)
        .hit()
        .cursor(state.root_cursor())
        .instant_changes();

    let canvas = Canvas {
        state,
        accent,
        scrim,
    };
    let root = match state.target_kind {
        CaptureTargetKind::Region => canvas.region(root),
        CaptureTargetKind::Window => canvas.window(root),
        CaptureTargetKind::FullScreen => canvas.full_screen(root),
    };
    root.child(toolbar::render_toolbar(state, accent))
}

impl Canvas<'_> {
    fn region(&self, root: El) -> El {
        let Some(rect @ [_, _, rw, rh]) = self
            .state
            .selection
            .filter(|&[_, _, w, h]| w >= 2.0 && h >= 2.0)
        else {
            let hint = if self.state.region_too_small {
                "Select at least 8 × 8  •  Esc to cancel"
            } else {
                "Drag to select region  •  Enter for full screen  •  Esc to cancel"
            };
            return self.empty(root, "capture-scrim-full", hint);
        };
        let root = push_cutout_scrim(root, self.state.viewport, rect, self.scrim);
        self.selection_frame(
            root,
            rect,
            &format!("{} × {}", rw.round() as u32, rh.round() as u32),
        )
    }

    fn window(&self, root: El) -> El {
        let Some(win) = self.state.hovered_window() else {
            return self.empty(
                root,
                "capture-scrim-window-empty",
                "No windows on active workspace  •  Click or press Enter for full screen",
            );
        };
        let [wx, wy, ww, wh] = win.geometry;
        let rx = wx as f32;
        let ry = wy as f32;
        let rw = ww as f32;
        let rh = wh as f32;
        let label = if win.title.is_empty() {
            format!("{}  ({ww} × {wh})", win.app_id)
        } else {
            format!("{}  •  {}  ({ww} × {wh})", win.app_id, win.title)
        };
        let rect = [rx, ry, rw, rh];
        let root = push_cutout_scrim(root, self.state.viewport, rect, self.scrim);
        self.selection_frame(root, rect, &label)
    }

    fn empty(&self, root: El, key: &'static str, hint: &str) -> El {
        let (vw, vh) = self.state.viewport;
        root.child(
            el().key(key)
                .absolute(0.0, 0.0)
                .w(vw)
                .h(vh)
                .fill(self.scrim)
                .instant_changes(),
        )
        .child(render_hint_pill(
            self.state.viewport,
            hint,
            &self.state.look,
        ))
    }

    fn full_screen(&self, root: El) -> El {
        let (vw, vh) = self.state.viewport;
        let accent = self.accent;
        let look = &self.state.look;
        root.child(
            el().key("capture-fullscreen-frame")
                .absolute(0.0, 0.0)
                .w(vw)
                .h(vh)
                .border(3.0, accent)
                .instant_changes(),
        )
        .child(render_hint_pill(
            self.state.viewport,
            &format!(
                "Full Screen ({} × {})  •  Click anywhere or press Enter",
                vw.round() as u32,
                vh.round() as u32
            ),
            look,
        ))
    }

    fn selection_frame(&self, root: El, rect @ [rx, ry, rw, rh]: [f32; 4], badge_text: &str) -> El {
        let look = &self.state.look;
        let accent = self.accent;
        let resizable = self.state.target_kind == CaptureTargetKind::Region
            && rw >= MIN_REGION_EXTENT_PX
            && rh >= MIN_REGION_EXTENT_PX;
        let show_hover_cursors = resizable && !self.state.is_dragging();

        let badge = self.render_badge(rect, badge_text);
        let border = el()
            .key("capture-selection-border")
            .absolute(rx, ry)
            .w(rw)
            .h(rh)
            .border(2.0, accent)
            .instant_changes();
        let border = if show_hover_cursors {
            border.hit().cursor(Cursor::Move)
        } else {
            border
        };

        let mut out = root.child(border).child(badge);
        let (hw, hh) = handle_hit_half(rect);
        for corner in CornerHandle::ALL {
            let (cx, cy) = corner.point(rect);
            let visual = el()
                .key(format!("capture-handle-{}", corner.tag()))
                .size(HANDLE_SIZE, HANDLE_SIZE)
                .radius(2.0)
                .fill(accent)
                .border(1.0, look.bg_base)
                .instant_changes();
            let handle = if resizable {
                let mut hit = el()
                    .key(format!("capture-handle-hit-{}", corner.tag()))
                    .absolute(cx - hw, cy - hh)
                    .size(hw * 2.0, hh * 2.0)
                    .items_center()
                    .justify_center()
                    .instant_changes();
                if show_hover_cursors {
                    hit = hit.hit().cursor(corner.cursor());
                }
                hit.child(visual)
            } else {
                visual.absolute(cx - HANDLE_SIZE * 0.5, cy - HANDLE_SIZE * 0.5)
            };
            out = out.child(handle);
        }
        out
    }

    fn render_badge(&self, rect: [f32; 4], badge_text: &str) -> El {
        let look = &self.state.look;
        let badge_w = estimate_badge_width(badge_text);
        let badge_h = self
            .state
            .badge_height
            .unwrap_or(BADGE_HEIGHT_FALLBACK)
            .max(1.0);
        let placement = badge_placement(self.state.viewport, rect, (badge_w, badge_h));

        let badge = el()
            .key("capture-dim-badge")
            .max_w(placement.anchor_w)
            .px(BADGE_PAD_X)
            .py(3.0)
            .radius(6.0)
            .fill(look.bg_overlay)
            .border(BADGE_BORDER, self.accent)
            .on_layout(|s: &mut CaptureOverlayState, measured: [f32; 4]| {
                if measured[3] > 1.0
                    && s.badge_height
                        .is_none_or(|prev| (prev - measured[3]).abs() > 0.5)
                {
                    s.badge_height = Some(measured[3]);
                }
            })
            .instant_changes()
            .child(
                text(badge_text)
                    .font(TextStyle::new(11.5, 600.0).family(Family::Mono))
                    .color(look.text_strong)
                    .truncate_middle(),
            );

        let anchor = row()
            .key("capture-dim-badge-anchor")
            .absolute(placement.anchor_x, placement.y)
            .w(placement.anchor_w)
            .instant_changes();
        let anchor = if placement.align_end {
            anchor.justify_end()
        } else {
            anchor.justify_start()
        };
        anchor.child(badge)
    }
}

fn push_cutout_scrim(
    root: El,
    (vw, vh): (f32, f32),
    [rx, ry, rw, rh]: [f32; 4],
    scrim: Color,
) -> El {
    let x0 = rx.clamp(0.0, vw);
    let y0 = ry.clamp(0.0, vh);
    let x1 = (rx + rw).clamp(x0, vw);
    let y1 = (ry + rh).clamp(y0, vh);
    let mid_h = (y1 - y0).max(0.0);

    let mut out = root;
    if y0 > 0.0 {
        out = out.child(
            el().key("capture-scrim-top")
                .absolute(0.0, 0.0)
                .w(vw)
                .h(y0)
                .fill(scrim)
                .instant_changes(),
        );
    }
    if y1 < vh {
        out = out.child(
            el().key("capture-scrim-bottom")
                .absolute(0.0, y1)
                .w(vw)
                .h((vh - y1).max(0.0))
                .fill(scrim)
                .instant_changes(),
        );
    }
    if x0 > 0.0 && mid_h > 0.0 {
        out = out.child(
            el().key("capture-scrim-left")
                .absolute(0.0, y0)
                .w(x0)
                .h(mid_h)
                .fill(scrim)
                .instant_changes(),
        );
    }
    if x1 < vw && mid_h > 0.0 {
        out = out.child(
            el().key("capture-scrim-right")
                .absolute(x1, y0)
                .w((vw - x1).max(0.0))
                .h(mid_h)
                .fill(scrim)
                .instant_changes(),
        );
    }
    out
}

fn render_hint_pill((vw, vh): (f32, f32), message: &str, look: &KylverLook) -> El {
    el().key("capture-hint-container")
        .absolute(0.0, (vh * 0.44).max(48.0))
        .w(vw)
        .items_center()
        .justify_center()
        .instant_changes()
        .child(
            el().px(14.0)
                .py(7.0)
                .radius(999.0)
                .fill(look.bg_overlay)
                .border(1.0, look.border_base)
                .child(
                    text(message)
                        .font(TextStyle::new(12.5, 500.0))
                        .color(look.text_base),
                ),
        )
}
