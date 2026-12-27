// SPDX-License-Identifier: MIT

use kylver_kit::fonts::active_nerd_font_family;
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::clamp_font_scale;
use kylver_luau::{FontWeight, IconSource, NodeStyle, TextAlign, ViewNode};
use rune::{Color, Easing, El, Family, LoopSpec, TextStyle, el, row, text};

use super::{
    LuauHostTarget, NodeRenderCtx, RenderViewCtx, finite_clamped, finite_non_neg, resolve_color,
    resolve_named_icon, resolve_rune_family,
};

fn text_wrapper(align: TextAlign, label: El, style: &NodeStyle, shrink_ellipsize: bool) -> El {
    let wrapper = match align {
        TextAlign::Left => el(),
        TextAlign::Center => row().justify_center(),
        TextAlign::Right => row().justify_end(),
    }
    .child(label);
    if shrink_ellipsize {
        wrapper.min_w(0.0).shrink()
    } else if style.flex.is_some() {
        wrapper.min_w(0.0)
    } else {
        wrapper
    }
}

fn render_text<S: LuauHostTarget>(
    render: NodeRenderCtx<'_>,
    style: &NodeStyle,
    text: &str,
    align: TextAlign,
) -> El {
    // Shrinkable leaves must opt out of intrinsic sizing so Rune can wrap or ellipsize them.
    let mut label = build_styled_text(text, style, render.ctx);
    let shrink_ellipsize = style.ellipsize && style.min_width == Some(0.0);
    if style.wrap && !style.ellipsize {
        label = label.min_w(0.0).shrink().wrap_anywhere();
    } else if shrink_ellipsize {
        label = label.min_w(0.0).shrink();
    }
    render.apply::<S>(text_wrapper(align, label, style, shrink_ellipsize))
}

pub(super) fn render_content<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let look = render.ctx.look;
    match node {
        ViewNode::Text {
            props,
            text: s,
            align,
        } => render_text::<S>(render, &props.style, s, *align),
        ViewNode::Icon {
            props,
            source,
            size,
            font_family,
            color,
        } => {
            let icon_size = finite_clamped(
                size.or(props.style.font_size).unwrap_or(16.0),
                16.0,
                6.0,
                256.0,
            );
            let tint = color
                .as_deref()
                .or(props.style.color.as_deref())
                .map_or(look.text_base, |tok| resolve_color(tok, look));
            let inner = render_icon_source(
                source,
                icon_size,
                tint,
                font_family.as_deref().map(|f| (f, look)),
            );
            render.apply::<S>(inner)
        }

        ViewNode::Marquee { .. } => marquee::<S>(render, node),
        ViewNode::Dot { .. } => dot::<S>(render, node),
        _ => unreachable!("content node"),
    }
}

fn marquee_viewport(style: &NodeStyle) -> El {
    // Rounded clips follow the styled corners. A plain rectangular clip lets Rune
    // translate glyphs in place without creating a layer for the media widget.
    if style.radius.is_some_and(|r| r.is_finite() && r > 0.0) {
        el().clip_rounded(0.0)
    } else {
        el().clip_soft(0.0)
    }
}

fn marquee<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ctx = render.ctx;
    let ViewNode::Marquee {
        props,
        text: content,
        max_width,
        speed_px_per_sec,
        paused,
        gap,
    } = node
    else {
        unreachable!("marquee")
    };

    let key = render.key();
    let text_key = format!("{key}:text");
    let label = || build_styled_text(content, &props.style, ctx);
    let mut strip = row().child(label().key(&text_key));
    let mut container = marquee_viewport(&props.style).shrink();
    if let Some(mw) = max_width.filter(|v| v.is_finite() && *v > 0.0) {
        container = container.max_w(mw);
    }

    // Rune resolves layout reads in the same commit. Measure the unshrunk label
    // against the allocated viewport, which may be narrower than max_width.
    let animate = !*paused && !ctx.reduce_motion;
    if animate && let Some(width) = overflowing_width(&key, &text_key) {
        let speed = speed_px_per_sec
            .filter(|v| v.is_finite() && *v > 1.0)
            .unwrap_or(32.0);
        let gap = finite_non_neg(gap.unwrap_or(24.0), 24.0);
        // Keep the same flex basis when motion pauses. Two equal spans make
        // Rune's half-strip slide wrap seamlessly without announcing it twice.
        container = container.w(width);
        strip = strip
            .gap(gap)
            .pr(gap)
            .child(label().a11y_hidden())
            .looping(build_marquee_loop_spec(width + gap, speed));
    }
    render.apply::<S>(container.child(strip))
}

fn overflowing_width(viewport: &str, text: &str) -> Option<f32> {
    let [available, _] = rune::memo::layout_size(viewport)?;
    let [width, _] = rune::memo::layout_size(text)?;
    (available > 0.0 && width > available).then_some(width)
}

fn dot<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let look = render.ctx.look;
    let ViewNode::Dot {
        props,
        diameter,
        fill,
        border_color,
        border_width,
    } = node
    else {
        unreachable!("dot")
    };

    let d = if diameter.is_finite() && *diameter > 0.0 {
        *diameter
    } else {
        8.0
    };
    let fill_color = fill
        .as_deref()
        .or(props.style.bg.as_deref())
        .map_or(look.accent, |tok| resolve_color(tok, look));
    let mut dot = el().size(d, d).radius(d * 0.5).fill(fill_color);
    if let Some(bc) = border_color.as_deref() {
        dot = dot.border(
            finite_clamped(border_width.unwrap_or(1.0), 1.0, 0.5, 64.0),
            resolve_color(bc, look),
        );
    }
    render.apply::<S>(dot)
}

fn build_styled_text(content: &str, style: &NodeStyle, ctx: &RenderViewCtx<'_>) -> El {
    let look = ctx.look;
    let font_scale = clamp_font_scale(ctx.panel_style.font_scale);

    let base_size = style
        .font_size
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(12.0)
        * font_scale;
    let family = resolve_rune_family(style.font_family.as_deref(), look);
    let weight = style.font_weight.map_or(400.0, map_font_weight);
    let mut ts = TextStyle::new(base_size.clamp(6.0, 200.0), weight).family(family);
    if style.italic {
        ts.italic = true;
    }
    let color = style
        .color
        .as_deref()
        .map_or(look.text_base, |tok| resolve_color(tok, look));

    let mut t = text(content).font(ts).color(color);
    if style.ellipsize {
        t = t.truncate();
    } else if style.wrap {
        t = t.wrap();
    }
    t
}

fn render_icon_source(
    source: &IconSource,
    size: f32,
    color: Color,
    font: Option<(&str, &KylverLook)>,
) -> El {
    match source {
        IconSource::Named(name) | IconSource::Svg(name) => icon_el(
            resolve_named_icon(name).unwrap_or(IconName::Info),
            size,
            color,
        ),
        IconSource::Glyph(glyph) => {
            if let Some(icon_name) = resolve_named_icon(glyph) {
                icon_el(icon_name, size, color)
            } else {
                let family = font.map_or_else(
                    || Family::Named(active_nerd_font_family()),
                    |(f, look)| resolve_rune_family(Some(f), look),
                );
                text(glyph)
                    .font(TextStyle::new(size, 400.0).family(family))
                    .color(color)
            }
        }
    }
}

pub(super) fn render_inline_glyph(raw: &str, size: f32, color: Color) -> El {
    if let Some(name) = resolve_named_icon(raw) {
        icon_el(name, size, color)
    } else {
        text(raw)
            .font(TextStyle::new(size, 400.0).family(Family::Named(active_nerd_font_family())))
            .color(color)
    }
    .a11y_hidden()
}

pub(super) const fn map_font_weight(weight: FontWeight) -> f32 {
    match weight {
        FontWeight::Thin => 100.0,
        FontWeight::Light => 300.0,
        FontWeight::Normal => 400.0,
        FontWeight::Medium => 500.0,
        FontWeight::SemiBold => 600.0,
        FontWeight::Bold => 700.0,
        FontWeight::ExtraBold => 800.0,
    }
}

#[must_use]
pub fn build_marquee_loop_spec(distance_px: f32, speed_px_per_sec: f32) -> LoopSpec {
    let dist = finite_non_neg(distance_px, 16.0).max(16.0);
    let speed = finite_non_neg(speed_px_per_sec, 32.0).max(4.0);
    let period = f64::from((dist / speed).clamp(1.0, 60.0));
    LoopSpec::slide(period, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR)
}
