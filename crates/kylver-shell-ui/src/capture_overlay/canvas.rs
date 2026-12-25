// SPDX-License-Identifier: MIT

use super::{CaptureOverlayState, CaptureTargetKind, toolbar};
use kylver_kit::look::KylverLook;
use kylver_protocol::ipc::CaptureOverlayMode;
use rune::{Color, Cursor, Cx, El, Family, TextStyle, el, text};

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
        .cursor(match state.target_kind {
            CaptureTargetKind::Region => Cursor::Crosshair,
            CaptureTargetKind::Window | CaptureTargetKind::FullScreen => Cursor::Pointer,
        })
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

    fn selection_frame(&self, root: El, [rx, ry, rw, rh]: [f32; 4], badge_text: &str) -> El {
        let look = &self.state.look;
        let accent = self.accent;
        let handle_sz = 8.0;
        let half = handle_sz * 0.5;
        let badge_y = if ry >= 32.0 { ry - 28.0 } else { ry + 8.0 };
        let badge_x = (rx + 2.0).max(8.0);

        let badge = el()
            .key("capture-dim-badge")
            .absolute(badge_x, badge_y)
            .px(8.0)
            .py(3.0)
            .radius(6.0)
            .fill(look.bg_overlay)
            .border(1.0, accent)
            .instant_changes()
            .child(
                text(badge_text)
                    .font(TextStyle::new(11.5, 600.0).family(Family::Mono))
                    .color(look.text_strong),
            );

        let corners = [
            ("tl", rx - half, ry - half),
            ("tr", rx + rw - half, ry - half),
            ("bl", rx - half, ry + rh - half),
            ("br", rx + rw - half, ry + rh - half),
        ];

        let mut out = root
            .child(
                el().key("capture-selection-border")
                    .absolute(rx, ry)
                    .w(rw)
                    .h(rh)
                    .border(2.0, accent)
                    .instant_changes(),
            )
            .child(badge);

        for (tag, cx, cy) in corners {
            out = out.child(
                el().key(format!("capture-handle-{tag}"))
                    .absolute(cx, cy)
                    .size(handle_sz, handle_sz)
                    .radius(2.0)
                    .fill(accent)
                    .border(1.0, look.bg_base)
                    .instant_changes(),
            );
        }
        out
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
