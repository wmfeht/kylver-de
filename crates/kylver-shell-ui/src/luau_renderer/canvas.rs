// SPDX-License-Identifier: MIT

//! Partition canvas operations in painter order and lower vector, text and pixel layers.

use kylver_kit::look::KylverLook;
use kylver_luau::{CanvasOp, CanvasPoint};
use rune::{El, LineCap, Pixels, Shape, SurfaceFit, TextStyle, canvas, el, text};
use std::f32::consts::TAU;

use super::{finite_clamped, finite_non_neg, finite_or, resolve_color, resolve_rune_family};

/// Partitioned layer element produced from a [`kylver_luau::ViewNode::Canvas`] op list.
#[derive(Debug)]
pub enum CanvasLayer<'a> {
    /// Contiguous slice of vector drawing operations lowered into a single [`rune::Shape`].
    Vector(&'a [CanvasOp]),
    /// Positioned text overlay op.
    Text(&'a CanvasOp),
    /// Positioned RGBA8 pixel buffer op.
    Pixels(&'a CanvasOp),
}

/// Partitions a slice of [`CanvasOp`]s into contiguous vector runs, text ops, and pixel blits
/// preserving painter's order.
#[must_use]
pub fn partition_canvas_layers(ops: &[CanvasOp]) -> Vec<CanvasLayer<'_>> {
    let mut layers = Vec::new();
    let mut run_start: Option<usize> = None;

    for (idx, op) in ops.iter().enumerate() {
        let overlay = match op {
            CanvasOp::Text { .. } => CanvasLayer::Text(op),
            CanvasOp::Pixels { .. } => CanvasLayer::Pixels(op),
            _ => {
                run_start.get_or_insert(idx);
                continue;
            }
        };
        if let Some(start) = run_start.take() {
            layers.push(CanvasLayer::Vector(&ops[start..idx]));
        }
        layers.push(overlay);
    }
    if let Some(start) = run_start {
        layers.push(CanvasLayer::Vector(&ops[start..]));
    }
    layers
}

/// Builds a [`rune::Shape`] sized to `(width, height)` from a slice of vector [`CanvasOp`]s.
#[must_use]
pub fn build_canvas_shape(width: f32, height: f32, ops: &[CanvasOp], look: &KylverLook) -> Shape {
    let mut shape = Shape::new().view_box(
        finite_or(width, 1.0).max(1.0),
        finite_or(height, 1.0).max(1.0),
    );
    for op in ops {
        shape = match op {
            CanvasOp::Rect {
                x,
                y,
                width,
                height,
                fill,
                stroke,
                stroke_width,
                radius,
            } => Paint::new(look, fill.as_deref(), stroke.as_deref(), *stroke_width).rectangle(
                shape,
                [*x, *y, *width, *height],
                *radius,
            ),
            CanvasOp::Circle {
                cx,
                cy,
                radius,
                fill,
                stroke,
                stroke_width,
            } => {
                let pts = sample_arc_points([*cx, *cy], *radius, 0.0, TAU);
                Paint::new(look, fill.as_deref(), stroke.as_deref(), *stroke_width)
                    .polygon(shape, pts, 1.0)
            }
            CanvasOp::Arc {
                cx,
                cy,
                radius,
                start_angle,
                end_angle,
                fill,
                stroke,
                stroke_width,
            } => {
                let center = [*cx, *cy];
                Paint::new(look, fill.as_deref(), stroke.as_deref(), *stroke_width).arc(
                    shape,
                    center,
                    sample_arc_points(center, *radius, *start_angle, *end_angle),
                )
            }
            CanvasOp::Polygon {
                points,
                fill,
                stroke,
                stroke_width,
            } => Paint::new(look, fill.as_deref(), stroke.as_deref(), *stroke_width).polygon(
                shape,
                canvas_points_to_arr(points),
                1.5,
            ),
            CanvasOp::Line { .. } | CanvasOp::Polyline { .. } => draw_line(shape, op, look),
            CanvasOp::Text { .. } | CanvasOp::Pixels { .. } => shape,
        };
    }
    shape
}

struct Paint<'a> {
    fill: Option<&'a str>,
    stroke: Option<&'a str>,
    width: Option<f32>,
    look: &'a KylverLook,
}

impl<'a> Paint<'a> {
    fn new(
        look: &'a KylverLook,
        fill: Option<&'a str>,
        stroke: Option<&'a str>,
        width: Option<f32>,
    ) -> Self {
        Self {
            look,
            fill,
            stroke,
            width,
        }
    }

    fn rectangle(&self, mut shape: Shape, rect: [f32; 4], radius: Option<f32>) -> Shape {
        let [x, y, rw, rh] = rect;
        if !rect.into_iter().all(f32::is_finite) {
            return shape;
        }
        if rw <= 0.0 || rh <= 0.0 {
            return shape;
        }
        let Self {
            fill,
            stroke,
            width: stroke_width,
            look,
        } = *self;

        let r = finite_non_neg(radius.unwrap_or(0.0), 0.0);
        if let Some(fill_tok) = fill {
            let c = resolve_color(fill_tok, look);
            shape = if r > 0.0 {
                shape.rounded_rect(rect, r, c)
            } else {
                shape.rect(rect, c)
            };
        }
        if let Some(stroke_tok) = stroke {
            let c = resolve_color(stroke_tok, look);
            let sw = finite_clamped(stroke_width.unwrap_or(1.0), 1.0, 0.5, 64.0);
            let pts = vec![[x, y], [x + rw, y], [x + rw, y + rh], [x, y + rh]];
            shape = shape.stroke_with(pts, true, sw, LineCap::Butt, c);
        }

        shape
    }

    fn polygon(&self, mut shape: Shape, pts: Vec<[f32; 2]>, default_width: f32) -> Shape {
        if pts.len() < 3 {
            return shape;
        }
        if let Some(token) = self.fill {
            shape = shape.fill(pts.clone(), resolve_color(token, self.look));
        }
        self.stroke_path(shape, pts, (true, default_width))
    }

    fn arc(&self, mut shape: Shape, center: [f32; 2], pts: Vec<[f32; 2]>) -> Shape {
        if pts.len() < 2 {
            return shape;
        }
        if let Some(token) = self.fill {
            let mut wedge = Vec::with_capacity(pts.len() + 1);
            wedge.push(center);
            wedge.extend_from_slice(&pts);
            shape = shape.fill(wedge, resolve_color(token, self.look));
        }
        self.stroke_path(shape, pts, (false, 1.0))
    }

    fn stroke_path(
        &self,
        shape: Shape,
        pts: Vec<[f32; 2]>,
        (closed, default): (bool, f32),
    ) -> Shape {
        let Some(token) = self.stroke else {
            return shape;
        };
        let sw = finite_clamped(self.width.unwrap_or(default), default, 0.5, 64.0);
        shape.stroke_with(
            pts,
            closed,
            sw,
            LineCap::Round,
            resolve_color(token, self.look),
        )
    }
}

fn draw_line(mut shape: Shape, op: &CanvasOp, look: &KylverLook) -> Shape {
    match op {
        CanvasOp::Line {
            x1,
            y1,
            x2,
            y2,
            stroke,
            stroke_width,
        } => {
            if ![*x1, *y1, *x2, *y2].into_iter().all(f32::is_finite) {
                return shape;
            }

            let sw = finite_clamped(stroke_width.unwrap_or(1.5), 1.5, 0.5, 64.0);
            shape = shape.line(
                [*x1, *y1],
                [*x2, *y2],
                sw,
                LineCap::Round,
                resolve_color(stroke, look),
            );
        }
        CanvasOp::Polyline {
            points,
            stroke,
            stroke_width,
            closed,
        } => {
            let pts = canvas_points_to_arr(points);
            if pts.len() >= 2 {
                let sw = finite_clamped(stroke_width.unwrap_or(1.5), 1.5, 0.5, 64.0);
                shape = shape.stroke_with(
                    pts,
                    *closed,
                    sw,
                    LineCap::Round,
                    resolve_color(stroke, look),
                );
            }
        }

        _ => unreachable!("line operation"),
    }
    shape
}

fn sample_arc_points([cx, cy]: [f32; 2], r: f32, start: f32, end: f32) -> Vec<[f32; 2]> {
    if r <= 0.0 || ![cx, cy, r, start, end].into_iter().all(f32::is_finite) {
        return Vec::new();
    }
    let sweep = end - start;
    let segments = ((sweep.abs() / std::f32::consts::FRAC_PI_4).ceil() as usize).clamp(4, 64);
    let mut pts = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let angle = start + sweep * t;
        pts.push([cx + r * angle.cos(), cy + r * angle.sin()]);
    }
    pts
}

fn canvas_points_to_arr(points: &[CanvasPoint]) -> Vec<[f32; 2]> {
    points
        .iter()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .map(|p| [p.x, p.y])
        .collect()
}

pub(super) fn render(width: f32, height: f32, ops: &[CanvasOp], look: &KylverLook) -> El {
    let w = finite_clamped(width, 1.0, 1.0, 4096.0);
    let h = finite_clamped(height, 1.0, 1.0, 4096.0);
    let mut root = el().size(w, h).clip_rounded(0.0);

    for layer in partition_canvas_layers(ops) {
        match layer {
            CanvasLayer::Vector(vec_ops) => {
                let shape = build_canvas_shape(w, h, vec_ops, look);
                root = root.child(canvas(shape).absolute(0.0, 0.0).size(w, h));
            }

            CanvasLayer::Text(op) => root = text_overlay(root, op, look),
            CanvasLayer::Pixels(op) => root = pixel_overlay(root, op),
        }
    }
    root
}

fn text_overlay(root: El, op: &CanvasOp, look: &KylverLook) -> El {
    let CanvasOp::Text {
        x,
        y,
        text: content,
        color,
        font_size,
        font_family,
        align: _,
    } = op
    else {
        return root;
    };
    if !x.is_finite() || !y.is_finite() {
        return root;
    }
    let fg = color
        .as_deref()
        .map_or(look.text_base, |tok| resolve_color(tok, look));
    let size = finite_clamped(font_size.unwrap_or(12.0), 12.0, 6.0, 128.0);
    let mut style = TextStyle::new(size, 400.0);
    if let Some(fam) = font_family.as_deref() {
        style = style.family(resolve_rune_family(Some(fam), look));
    }
    root.child(
        el().absolute(*x, *y)
            .child(text(content).font(style).color(fg)),
    )
}

fn pixel_overlay(root: El, op: &CanvasOp) -> El {
    let CanvasOp::Pixels {
        x,
        y,
        width: pw,
        height: ph,
        draw_width,
        draw_height,
        rgba,
    } = op
    else {
        return root;
    };
    if !x.is_finite() || !y.is_finite() {
        return root;
    }
    let expected = (*pw as usize)
        .saturating_mul(*ph as usize)
        .saturating_mul(4);

    if *pw == 0 || *ph == 0 {
        return root;
    }
    if rgba.len() != expected {
        return root;
    }
    let pixels = Pixels::new();
    pixels.set(*pw, *ph, rgba.clone());
    let dw = finite_clamped(draw_width.unwrap_or(*pw as f32), *pw as f32, 1.0, 4096.0);
    let dh = finite_clamped(draw_height.unwrap_or(*ph as f32), *ph as f32, 1.0, 4096.0);
    root.child(
        el().absolute(*x, *y)
            .size(dw, dh)
            .pixels_fit(&pixels, SurfaceFit::Fill),
    )
}
