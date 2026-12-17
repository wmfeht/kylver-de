// SPDX-License-Identifier: MIT

//! Progress track, animated fill and marker placement.

use kylver_kit::panel_ui::resolve_pill_radius;
use kylver_luau::ViewNode;
use rune::{Color, El, LoopSpec, el, row};

use super::{LuauHostTarget, NodeRenderCtx, RenderViewCtx, finite_clamped, resolve_color};

pub(super) fn progress<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Progress {
        fraction,
        tick,
        pulsing,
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
    let color = color.as_deref();
    let track_color = track_color.as_deref();
    let fraction = *fraction;
    let pulsing = *pulsing;

    let look = ctx.look;

    let clamped = finite_clamped(fraction, 0.0, 0.0, 1.0);

    let h = finite_clamped(height.or(props.style.height).unwrap_or(6.0), 6.0, 2.0, 32.0);
    let radius = resolve_pill_radius(h * 0.5, ctx.panel_style.corner_radius);
    let fill = color
        .map(|tok| resolve_color(tok, look))
        .unwrap_or(look.accent);
    let track = track_color
        .map(|tok| resolve_color(tok, look))
        .unwrap_or(look.fill.muted);

    let fill_row = progress_fill(clamped, (h, radius), fill, pulsing && !ctx.reduce_motion);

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

fn progress_fill(clamped: f32, (h, radius): (f32, f32), fill: Color, animate: bool) -> El {
    let mut fill_row = row().w_full().min_w(0.0).h(h).clip_rounded(radius);
    if clamped > 0.0 {
        let mut fill_bar = el().grow(clamped).min_w(0.0).h(h).radius(radius).fill(fill);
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
