// SPDX-License-Identifier: MIT

use kylver_kit::panel_ui::resolve_pill_radius;
use kylver_luau::ViewNode;
use rune::{Color, El, LoopSpec, Shape, canvas_with, el, row};

use super::{LuauHostTarget, NodeRenderCtx, RenderViewCtx, finite_clamped, resolve_color};

const STRIPE_PITCH: f32 = 8.0;
const STRIPE_WIDTH: f32 = 4.0;

pub(super) fn progress<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Progress {
        fraction,
        tick,
        pulsing,
        striped,
        height,
        color,
        track_color,
        ..
    } = node
    else {
        unreachable!("Progress node")
    };
    let ctx = render.ctx;
    let props = render.props;
    let clamped = finite_clamped(*fraction, 0.0, 0.0, 1.0);
    let h = finite_clamped(height.or(props.style.height).unwrap_or(6.0), 6.0, 2.0, 32.0);
    let radius = resolve_pill_radius(h * 0.5, ctx.panel_style.corner_radius);
    let look = ctx.look;
    let fill = color
        .as_deref()
        .map_or(look.accent, |tok| resolve_color(tok, look));
    let track = track_color
        .as_deref()
        .map_or(look.fill.muted, |tok| resolve_color(tok, look));

    let fill_row = progress_fill(
        clamped,
        (h, radius),
        (fill, track),
        (*striped, *pulsing && !ctx.reduce_motion),
    );

    let mut container = el()
        .role("progressbar")
        .range_value(f64::from(clamped), 0.0, 1.0)
        .w_full()
        .min_w(0.0)
        .h(h)
        .radius(radius)
        .fill(track)
        .child(fill_row);

    if let Some(t) = tick.filter(|v| v.is_finite()) {
        container = container.child(tick_overlay(ctx, h, t));
    }
    render.apply::<S>(container)
}

fn progress_fill(
    clamped: f32,
    (h, radius): (f32, f32),
    (fill, track): (Color, Color),
    (striped, animate): (bool, bool),
) -> El {
    let mut fill_row = row().w_full().min_w(0.0).h(h).clip_rounded(radius);
    if clamped > 0.0 {
        let mut fill_bar = if striped {
            striped_bar(clamped, h, fill, track)
        } else {
            el().grow(clamped).min_w(0.0).h(h).radius(radius).fill(fill)
        };
        if animate {
            fill_bar = fill_bar.looping(LoopSpec::opacity(1.2, 0.0, 0.45, 1.0));
        }
        fill_row = fill_row.child(fill_bar);
    }
    if clamped < 1.0 {
        fill_row = fill_row.child(el().grow(1.0 - clamped).min_w(0.0).h(h));
    }

    fill_row
}

fn striped_bar(clamped: f32, h: f32, fill: Color, track: Color) -> El {
    let stripe_base = mix_color(fill, track, 0.5);
    canvas_with(move |[w, bar_h], _scale| stripe_shape(w, bar_h, fill))
        .grow(clamped)
        .min_w(0.0)
        .h(h)
        .clip_rounded(0.0)
        .fill(stripe_base)
}

fn is_drawable_extent(v: f32) -> bool {
    v.is_finite() && v > 0.0
}

pub(super) fn stripe_shape(w: f32, h: f32, fill: Color) -> Shape {
    if !is_drawable_extent(w) || !is_drawable_extent(h) {
        return Shape::new();
    }
    let mut shape = Shape::new().view_box(w.max(1.0), h.max(1.0));
    let slant = h * 0.5;
    let mut x = -h;
    while x < w + h {
        shape = shape.fill(
            vec![
                [x, h],
                [x + STRIPE_WIDTH, h],
                [x + STRIPE_WIDTH + slant, 0.0],
                [x + slant, 0.0],
            ],
            fill,
        );
        x += STRIPE_PITCH;
    }
    shape
}

fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let u = 1.0 - t;
    Color {
        r: a.r * u + b.r * t,
        g: a.g * u + b.g * t,
        b: a.b * u + b.b * t,
        a: a.a * u + b.a * t,
    }
}

fn tick_overlay(ctx: &RenderViewCtx<'_>, h: f32, t: f32) -> El {
    let look = ctx.look;

    let pos = t.clamp(0.0, 1.0);
    let mut tick_overlay = row().absolute(0.0, -2.0).w_full().h(h + 4.0).items_center();
    if pos > 0.0 {
        tick_overlay = tick_overlay.child(el().grow(pos));
    }
    tick_overlay = tick_overlay.child(
        el().w(2.0)
            .h(h + 4.0)
            .radius(resolve_pill_radius(1.0, ctx.panel_style.corner_radius))
            .fill(look.text_strong),
    );
    if pos < 1.0 {
        tick_overlay = tick_overlay.child(el().grow(1.0 - pos));
    }

    tick_overlay
}
