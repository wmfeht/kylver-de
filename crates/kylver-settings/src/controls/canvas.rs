// SPDX-License-Identifier: MIT

use super::{
    BadgeTone, LogicalMonitorRect, badge_pill, body_font, card_surface, control_border,
    panel_border, row_desc_font, small_medium_font, snap_monitor_position,
};
use crate::state::SettingsState;
use kylver_kit::KylverLook;
use kylver_protocol::ipc::OutputSummary;
use rune::{Cursor, Drag, El, Key, KeyEvent, Phase, Tx, col, el, row, text};
use std::rc::Rc;

const MONITOR_CANVAS_HEIGHT: f32 = 156.0;
const MONITOR_CANVAS_PADDING: f32 = 18.0;

/// Transient layout and drag state owned by [`SettingsState`] for [`super::monitor_arrangement_canvas`].
#[derive(Clone, Debug, Default)]
pub struct MonitorCanvasState {
    /// Measured canvas width in logical pixels from `on_layout`.
    pub canvas_width: f32,
    /// Connector name of the monitor tile currently being dragged, if any.
    pub dragging_name: Option<String>,
    /// Connector name currently highlighted by the in-window Identify control.
    pub identify_target: Option<String>,
    /// Starting logical `(x, y)` of the dragged monitor when the pointer pressed down.
    pub drag_origin_logical: (i32, i32),
    /// Starting pointer `(x, y)` in canvas-local pixels when the pointer pressed down.
    pub drag_origin_px: (f32, f32),
    /// Canvas transform scale locked for the duration of an active drag.
    pub drag_scale: f32,
    /// Canvas transform origin locked for the duration of an active drag.
    pub drag_canvas_origin: (f32, f32),
    /// Live snapped logical `(x, y)` preview while dragging.
    pub drag_preview_logical: Option<(i32, i32)>,
}

#[derive(Clone, Copy)]
struct Transform {
    scale: f32,
    origin: (f32, f32),
}

impl MonitorCanvasState {
    fn transform(&self, base_rects: &[LogicalMonitorRect]) -> Transform {
        if self.dragging_name.is_some() && self.drag_scale > 0.001 {
            return Transform {
                scale: self.drag_scale,
                origin: self.drag_canvas_origin,
            };
        }
        let canvas_w = if self.canvas_width.is_finite() && self.canvas_width > 120.0 {
            self.canvas_width
        } else {
            560.0
        };

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for r in base_rects {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.x.saturating_add(r.width));
            max_y = max_y.max(r.y.saturating_add(r.height));
        }
        let span_w = (f64::from(max_x) - f64::from(min_x)).max(1.0) as f32;
        let span_h = (f64::from(max_y) - f64::from(min_y)).max(1.0) as f32;
        let avail_w = (canvas_w - 2.0 * MONITOR_CANVAS_PADDING).max(40.0);
        let avail_h = (MONITOR_CANVAS_HEIGHT - 2.0 * MONITOR_CANVAS_PADDING).max(40.0);
        let s = (avail_w / span_w).min(avail_h / span_h).clamp(0.01, 0.22);
        let ox = (canvas_w - span_w * s) * 0.5 - (min_x as f32) * s;
        let oy = (MONITOR_CANVAS_HEIGHT - span_h * s) * 0.5 - (min_y as f32) * s;
        Transform {
            scale: s,
            origin: (ox, oy),
        }
    }

    fn preview(&self, r: &LogicalMonitorRect) -> LogicalMonitorRect {
        if self.dragging_name.as_deref() == Some(r.name.as_str())
            && let Some((px, py)) = self.drag_preview_logical
        {
            LogicalMonitorRect {
                x: px,
                y: py,
                ..r.clone()
            }
        } else {
            r.clone()
        }
    }
}

fn canvas_frame(look: &KylverLook) -> El {
    let c = &look.kit.c;
    let canvas_radius = look.round(10.0);

    el().key("displays-arrangement-canvas")
        .role("region")
        .label("Display arrangement canvas")
        .w_full()
        .h(MONITOR_CANVAS_HEIGHT)
        .radius(canvas_radius)
        .clip_rounded(canvas_radius)
        .fill(c.bg_base)
        .border(1.0, panel_border(look))
        .on_layout_tx(|s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            let next_w = rect[2];
            if next_w.is_finite() && (s.display_canvas_state.canvas_width - next_w).abs() > 0.5 {
                s.display_canvas_state.canvas_width = next_w;
            } else {
                tx.live_only();
            }
        })
}

type Select = Rc<dyn Fn(&mut SettingsState, String, &mut Tx)>;
type DragEnd = Rc<dyn Fn(&mut SettingsState, String, i32, i32, &mut Tx)>;

struct Canvas<'a> {
    look: &'a KylverLook,
    transform: Transform,
    base_rects: Vec<LogicalMonitorRect>,
    on_select: Select,
    on_drag_end: DragEnd,
}

pub(super) struct Arrangement<'a> {
    pub state: &'a MonitorCanvasState,
    pub look: &'a KylverLook,
    pub outputs: &'a [OutputSummary],
    pub all_outputs: &'a [OutputSummary],
    pub selected_name: Option<&'a str>,
    pub identify_target: Option<&'a str>,
}

fn empty_canvas(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .key("displays-arrangement-canvas-empty")
        .w_full()
        .h(MONITOR_CANVAS_HEIGHT)
        .center()
        .radius(look.round(10.0))
        .fill(c.bg_base)
        .border(1.0, panel_border(look))
        .child(
            text("No displays detected")
                .font(body_font(look))
                .color(c.text_muted),
        )
}

fn identity_list(
    all_outputs: &[OutputSummary],
    outputs: &[OutputSummary],
) -> Vec<crate::display_identity::DisplayIdentity> {
    let source = if all_outputs.is_empty() {
        outputs
    } else {
        all_outputs
    };
    crate::display_identity::display_identities(source)
}

pub(super) fn render(
    spec: Arrangement<'_>,
    on_select: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    on_drag_end: impl Fn(&mut SettingsState, String, i32, i32, &mut Tx) + 'static,
) -> El {
    let Arrangement {
        state: canvas_state,
        look,
        outputs,
        all_outputs,
        selected_name,
        identify_target,
    } = spec;

    if outputs.is_empty() {
        return empty_canvas(look);
    }

    let identities = identity_list(all_outputs, outputs);
    let base_rects: Vec<LogicalMonitorRect> = outputs
        .iter()
        .map(LogicalMonitorRect::from_output)
        .collect();
    let transform = canvas_state.transform(&base_rects);
    let any_focused = outputs.iter().any(|o| o.focused);
    let layout = Canvas {
        look,
        transform,
        base_rects,
        on_select: Rc::new(on_select),
        on_drag_end: Rc::new(on_drag_end),
    };
    let mut canvas = canvas_frame(look);
    for (idx, output) in outputs.iter().enumerate() {
        let rect = canvas_state.preview(&layout.base_rects[idx]);
        let tile = Tile {
            output,
            identity: identities.iter().find(|id| id.connector == output.name),
            rect,
            is_selected: selected_name == Some(output.name.as_str()),
            is_primary: output.focused || (!any_focused && idx == 0),
            is_dragging: canvas_state.dragging_name.as_deref() == Some(output.name.as_str()),
            is_identified: identify_target == Some(output.name.as_str()),
        };
        canvas = canvas.child(layout.tile(idx, tile));
    }
    canvas
}

struct Tile<'a> {
    output: &'a OutputSummary,
    identity: Option<&'a crate::display_identity::DisplayIdentity>,
    rect: LogicalMonitorRect,
    is_selected: bool,
    is_primary: bool,
    is_dragging: bool,
    is_identified: bool,
}

impl Tile<'_> {
    fn body(&self, look: &KylverLook, tile_h: f32) -> El {
        let c = &look.kit.c;
        let output = self.output;
        let is_selected = self.is_selected;
        let is_primary = self.is_primary;
        let heading = self
            .identity
            .map_or_else(|| output.name.clone(), |id| id.short_label.clone());
        let res_label = if output.refresh_mhz > 0 {
            format!(
                "{}×{} · {}",
                output.width,
                output.height,
                crate::pages::displays::format_refresh_label(output.refresh_mhz)
            )
        } else {
            format!("{}×{}", output.width, output.height)
        };
        let mut tile_body = col()
            .center()
            .gap(2.0)
            .px(6.0)
            .py(4.0)
            .child(
                text(heading)
                    .font(small_medium_font(look))
                    .color(if is_selected || self.is_identified {
                        c.text_accent
                    } else {
                        c.text_base
                    })
                    .truncate()
                    .a11y_hidden(),
            )
            .child(
                text(res_label)
                    .font(row_desc_font(look))
                    .color(c.text_muted)
                    .truncate()
                    .a11y_hidden(),
            );

        if self.is_identified {
            tile_body = tile_body.child(badge_pill(look, "Identified", BadgeTone::Accent));
        } else if is_primary && tile_h >= 62.0 {
            tile_body = tile_body.child(badge_pill(
                look,
                if output.focused { "Focused" } else { "Primary" },
                BadgeTone::Accent,
            ));
        }

        tile_body
    }
}

impl Canvas<'_> {
    fn tile(&self, idx: usize, tile: Tile<'_>) -> El {
        let look = self.look;
        let kit = &look.kit;
        let c = &kit.c;
        let Tile {
            output,
            identity,
            ref rect,
            is_selected,
            is_dragging,
            is_identified,
            ..
        } = tile;
        let Transform {
            scale,
            origin: (origin_x, origin_y),
        } = self.transform;
        let tile_w = (rect.width as f32 * scale).max(60.0);
        let tile_h = (rect.height as f32 * scale).max(42.0);
        let tile_x = origin_x + rect.x as f32 * scale;
        let tile_y = origin_y + rect.y as f32 * scale;

        let (fill, border_w, border_color) = if is_identified {
            (kit.alpha(c.bg_accent, 0.32), 2.5, c.border_focus)
        } else if is_selected || is_dragging {
            (kit.alpha(c.bg_accent, 0.22), 2.0, look.border_accent)
        } else {
            (card_surface(look), 1.0, control_border(look))
        };

        let tile_name = identity.map_or(output.name.as_str(), |id| id.full_label.as_str());
        let tile_body = tile.body(look, tile_h);
        let tile = el()
            .key(format!("display-tile-{}", output.name))
            .role("button")
            .label(format!(
                "Display {tile_name} ({}x{} at {}, {})",
                output.width, output.height, rect.x, rect.y
            ))
            .checked(is_selected)
            .absolute(tile_x, tile_y)
            .size(tile_w, tile_h)
            .center()
            .radius(look.round(8.0))
            .fill(fill)
            .border(border_w, border_color)
            .hover(if is_selected {
                kit.alpha(c.bg_accent, 0.28)
            } else {
                c.hover
            })
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, -2.0, c.border_focus)
            .drag_threshold(4.0);
        self.bind_tile(tile, idx, (tile_x, tile_y)).child(tile_body)
    }

    fn bind_tile(&self, tile: El, idx: usize, (tile_x, tile_y): (f32, f32)) -> El {
        let base_rects = &self.base_rects;
        let output = &base_rects[idx];
        let transform = self.transform;
        let name_drag = output.name.clone();
        let name_click = output.name.clone();
        let name_key = output.name.clone();
        let base_rect = base_rects[idx].clone();
        let peers: Vec<LogicalMonitorRect> = base_rects
            .iter()
            .filter(|other| other.name != output.name)
            .cloned()
            .collect();
        let on_select_drag = Rc::clone(&self.on_select);
        let on_select_click = Rc::clone(&self.on_select);
        let on_select_key = Rc::clone(&self.on_select);
        let on_drag_end_cb = Rc::clone(&self.on_drag_end);

        tile.on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            on_select_click(s, name_click.clone(), tx);
        })
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter || ev.key == Key::Text(" ".to_owned()) {
                on_select_key(s, name_key.clone(), tx);
                return true;
            }
            false
        })
        .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
            let pointer_x = tile_x + d.x;
            let pointer_y = tile_y + d.y;
            match d.phase {
                Phase::Down => {
                    on_select_drag(s, name_drag.clone(), tx);
                    let st = &mut s.display_canvas_state;
                    st.dragging_name = Some(name_drag.clone());
                    st.drag_origin_logical = (base_rect.x, base_rect.y);
                    st.drag_origin_px = (pointer_x, pointer_y);
                    st.drag_scale = transform.scale;
                    st.drag_canvas_origin = transform.origin;
                    st.drag_preview_logical = Some((base_rect.x, base_rect.y));
                }
                Phase::Move => {
                    s.display_canvas_state
                        .move_tile(&base_rect, &peers, (pointer_x, pointer_y))
                }
                Phase::Up => {
                    if let Some((fx, fy)) = s.display_canvas_state.finish_drag(&name_drag, d) {
                        on_drag_end_cb(s, name_drag.clone(), fx, fy, tx);
                    }
                }
            }
        })
    }
}

impl MonitorCanvasState {
    fn move_tile(
        &mut self,
        base_rect: &LogicalMonitorRect,
        peers: &[LogicalMonitorRect],
        (pointer_x, pointer_y): (f32, f32),
    ) {
        if self.dragging_name.as_deref() != Some(base_rect.name.as_str()) {
            return;
        }
        let active_scale = self.drag_scale.max(0.01);
        let ldx = ((pointer_x - self.drag_origin_px.0) / active_scale).round() as i32;
        let ldy = ((pointer_y - self.drag_origin_px.1) / active_scale).round() as i32;
        let candidate = LogicalMonitorRect {
            x: self.drag_origin_logical.0.saturating_add(ldx),
            y: self.drag_origin_logical.1.saturating_add(ldy),
            ..base_rect.clone()
        };
        let snapped = snap_monitor_position(&candidate, peers);
        self.drag_preview_logical = Some(snapped);
    }

    fn finish_drag(&mut self, name: &str, d: &Drag) -> Option<(i32, i32)> {
        if self.dragging_name.as_deref() != Some(name) {
            return None;
        }
        let origin = self.drag_origin_logical;
        let preview = self.drag_preview_logical.take();
        self.dragging_name = None;
        if d.cancelled() {
            return None;
        }
        preview.filter(|&position| position != origin)
    }
}
