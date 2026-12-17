// SPDX-License-Identifier: MIT

//! Named icons, decoded images and placeholders.

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::panel_ui::resolve_panel_radius;
use kylver_luau::{ImageFit, ViewNode};
use rune::{El, SurfaceFit, el};

use super::{
    LuauHostTarget, NodeRenderCtx, ScaledImageStatus, finite_clamped, resolve_color,
    resolve_named_icon,
};

pub(super) fn render_image<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ctx = render.ctx;
    let ViewNode::Image {
        props,
        source,
        width,
        height,
        symbolic_tint,
        fit,
        decode_width,
        decode_height,
        placeholder_bg,
        anchor: _,
    } = node
    else {
        unreachable!("image")
    };
    let fit = *fit;
    let symbolic_tint = *symbolic_tint;

    let look = ctx.look;
    let w = finite_clamped(
        width.or(props.style.width).unwrap_or(32.0),
        32.0,
        1.0,
        4096.0,
    );
    let h = finite_clamped(height.or(props.style.height).unwrap_or(w), w, 1.0, 4096.0);

    if let Some(named) = resolve_named_icon(source) {
        let tint = if symbolic_tint {
            props
                .style
                .color
                .as_deref()
                .map_or(look.text_base, |tok| resolve_color(tok, look))
        } else {
            look.text_base
        };
        let node = el()
            .size(w, h)
            .center()
            .child(icon_el(named, w.min(h), tint));
        return render.apply::<S>(node);
    }

    let pool_status = ctx.image_pool.as_ref().map(|pool| {
        pool.get_or_load(
            source,
            decode_width.or(Some(w * 2.0)),
            decode_height.or(Some(h * 2.0)),
        )
    });

    if let Some(ScaledImageStatus::Ready(cached)) = pool_status {
        return render.apply::<S>(cached_image(
            render,
            cached,
            (w, h),
            ImageStyle { symbolic_tint, fit },
        ));
    }
    render.apply::<S>(placeholder(render, (w, h), fit, placeholder_bg.as_deref()))
}

struct ImageStyle {
    symbolic_tint: bool,
    fit: ImageFit,
}

fn cached_image(
    render: NodeRenderCtx<'_>,
    cached: super::CachedPixels,
    (w, h): (f32, f32),
    style: ImageStyle,
) -> El {
    let NodeRenderCtx { ctx, props, .. } = render;
    let look = ctx.look;
    let ImageStyle { symbolic_tint, fit } = style;
    let surface_fit = match fit {
        ImageFit::Cover | ImageFit::Fill => SurfaceFit::Fill,
        ImageFit::Contain | ImageFit::None => SurfaceFit::Fit,
    };

    let px = cached.to_rune_pixels();
    let mut img_el = el().size(w, h).pixels_fit(&px, surface_fit);
    if symbolic_tint {
        let tint = props
            .style
            .color
            .as_deref()
            .map_or(look.text_base, |tok| resolve_color(tok, look));
        img_el = img_el.pixels_tint(tint);
    }
    if fit == ImageFit::Cover {
        let r = resolve_panel_radius(
            props.style.radius.unwrap_or(0.0),
            ctx.panel_style.corner_radius,
        );
        img_el = img_el.clip_rounded(r);
    }

    img_el
}

fn placeholder(
    render: NodeRenderCtx<'_>,
    (w, h): (f32, f32),
    fit: ImageFit,
    placeholder_bg: Option<&str>,
) -> El {
    let look = render.ctx.look;
    let props = render.props;
    let small = w <= 32.0 && h <= 32.0;
    let icon_slot = placeholder_bg.is_none() && fit == ImageFit::Contain;
    if small && icon_slot {
        let tint = props
            .style
            .color
            .as_deref()
            .map_or(look.text_muted, |tok| resolve_color(tok, look));
        return el().size(w, h).center().child(icon_el(
            IconName::Info,
            (w.min(h) * 0.85).max(10.0),
            tint,
        ));
    }

    let fallback_bg = placeholder_bg
        .map(|tok| resolve_color(tok, look))
        .unwrap_or(look.fill.muted);
    el().size(w, h).fill(fallback_bg).radius(look.round(6.0))
}
