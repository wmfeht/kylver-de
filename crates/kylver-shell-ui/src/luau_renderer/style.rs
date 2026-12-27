// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::resolve_panel_radius;
use kylver_luau::{
    Align, EdgeInsets, EffectSequencePreset, EffectSequenceSpec, Justify, LinearGradientSpec,
    NodeStyle, SpringSpec, SurfaceEffectsRole, TransitionSpec,
};
use rune::{
    Beat, Color, Easing, Effect, El, LoopSpec, Sequence, Shadow, Spring, SpringPair, Transition,
    Vec2,
};

use super::{RenderViewCtx, finite_clamped, finite_non_neg, finite_or, resolve_color};

pub(super) fn apply_style_only(mut node_el: El, style: &NodeStyle, ctx: &RenderViewCtx<'_>) -> El {
    let look = ctx.look;

    node_el = dimensions(node_el, style);
    node_el = spacing(node_el, style);
    node_el = alignment(node_el, style);
    node_el = clipping(node_el, style, ctx);
    node_el = paint(node_el, style, look);
    node_el = transform(node_el, style);
    node_el = shadows(node_el, style, look);
    node_el = surface_effects(node_el, style, look);
    if ctx.reduce_motion {
        node_el
    } else {
        motion(node_el, style, ctx.is_bar)
    }
}

fn valid_length(v: &f32) -> bool {
    v.is_finite() && *v >= 0.0
}

fn positive(v: &f32) -> bool {
    v.is_finite() && *v > 0.0
}

fn apply_length(node: El, length: Option<f32>, apply: impl FnOnce(El, f32) -> El) -> El {
    apply_optional(node, length.filter(valid_length), apply)
}

fn dimensions(mut node_el: El, style: &NodeStyle) -> El {
    node_el = apply_length(node_el, style.width, El::w);
    node_el = apply_length(node_el, style.height, El::h);
    node_el = apply_length(node_el, style.min_width, El::min_w);
    node_el = apply_length(node_el, style.max_width, El::max_w);
    node_el = apply_length(node_el, style.min_height, El::min_h);
    node_el = apply_length(node_el, style.max_height, El::max_h);
    apply_length(node_el, style.flex, El::grow)
}

fn spacing(mut node_el: El, style: &NodeStyle) -> El {
    if let Some(EdgeInsets {
        top,
        right,
        bottom,
        left,
    }) = style.padding
    {
        node_el = node_el
            .pt(finite_non_neg(top, 0.0))
            .pr(finite_non_neg(right, 0.0))
            .pb(finite_non_neg(bottom, 0.0))
            .pl(finite_non_neg(left, 0.0));
    }
    if let Some(EdgeInsets {
        top,
        right,
        bottom,
        left,
    }) = style.margin
    {
        node_el = node_el
            .mt(finite_or(top, 0.0))
            .mr(finite_or(right, 0.0))
            .mb(finite_or(bottom, 0.0))
            .ml(finite_or(left, 0.0));
    }
    if let Some(gap) = style.gap.filter(valid_length) {
        node_el = node_el.gap(gap);
    }

    node_el
}

fn alignment(node_el: El, style: &NodeStyle) -> El {
    let node_el = match style.align {
        Some(Align::Start) => node_el.items_start(),
        Some(Align::Center) => node_el.items_center(),
        Some(Align::End) => node_el.items_end(),
        Some(Align::Stretch) => node_el.items_stretch(),
        None => node_el,
    };
    match style.justify {
        Some(Justify::Start) => node_el.justify_start(),
        Some(Justify::Center) => node_el.justify_center(),
        Some(Justify::End) => node_el.justify_end(),
        Some(Justify::SpaceBetween) => node_el.justify_between(),
        Some(Justify::SpaceAround) => node_el.justify_around(),
        Some(Justify::SpaceEvenly) => node_el.justify_evenly(),
        None => node_el,
    }
}

fn apply_radii_and_clip(mut node_el: El, style: &NodeStyle, corner_radius: f32) -> El {
    if let Some(raw_corners) = style.corners {
        let resolved = raw_corners.map(|c| {
            let v = if valid_length(&c) { c } else { 0.0 };
            resolve_panel_radius(v, corner_radius)
        });
        node_el = node_el.corners(resolved);
        return if style.clip {
            node_el.clip_corners(resolved)
        } else {
            node_el
        };
    }

    let effective_r = resolve_panel_radius(style.radius.unwrap_or(0.0), corner_radius);
    if let Some(r) = style.radius.filter(valid_length) {
        node_el = node_el.radius(resolve_panel_radius(r, corner_radius));
    }
    if style.clip {
        node_el = node_el.clip_rounded(effective_r);
    }
    node_el
}

fn clipping(mut node_el: El, style: &NodeStyle, ctx: &RenderViewCtx<'_>) -> El {
    node_el = apply_radii_and_clip(node_el, style, ctx.panel_style.corner_radius);
    if style.clip
        && let Some(fade) = style.clip_fade
    {
        let [left, top, right, bottom] = fade.map(|v| finite_non_neg(v, 0.0));
        node_el = node_el.clip_fade(left, top, right, bottom);
    }
    if let Some(op) = style.opacity.filter(|v| v.is_finite()) {
        node_el = node_el.opacity(op.clamp(0.0, 1.0));
    }

    node_el
}

fn apply_optional<T>(node: El, value: Option<T>, apply: impl FnOnce(El, T) -> El) -> El {
    match value {
        Some(v) => apply(node, v),
        None => node,
    }
}

fn paint(node: El, style: &NodeStyle, look: &KylverLook) -> El {
    let node = apply_optional(node, style.bg.as_deref(), |el, bg| {
        el.fill(resolve_color(bg, look))
    });
    let node = apply_optional(node, style.gradient.as_ref(), |el, grad| {
        apply_gradient(el, grad, look)
    });
    let node = apply_optional(node, style.border_color.as_deref(), |el, bc| {
        let bw = finite_clamped(style.border_width.unwrap_or(1.0), 1.0, 0.5, 64.0);
        el.border(bw, resolve_color(bc, look))
    });
    let node = apply_optional(node, style.hover_bg.as_deref(), |el, bg| {
        el.hover_fill(resolve_color(bg, look))
    });
    let node = apply_optional(node, style.hover_border.as_deref(), |el, bc| {
        el.hover_border(resolve_color(bc, look))
    });
    apply_optional(node, style.z_index, |el, z| {
        el.paint_order(z.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16)
    })
}

fn transform(mut node_el: El, style: &NodeStyle) -> El {
    if style.translate_x.is_some() || style.translate_y.is_some() {
        node_el = node_el.offset(
            finite_or(style.translate_x.unwrap_or(0.0), 0.0),
            finite_or(style.translate_y.unwrap_or(0.0), 0.0),
        );
    }
    if let Some(sc) = style.scale.filter(positive) {
        node_el = node_el.scale(sc);
    }
    if let Some(deg) = style.rotate_deg.filter(|v| v.is_finite()) {
        node_el = node_el.rotate(deg.to_radians());
    }
    if let Some([ox, oy]) = style.origin {
        node_el = node_el.origin(finite_or(ox, 0.5), finite_or(oy, 0.5));
    }
    if let Some(ps) = style.press_scale.filter(positive) {
        node_el = node_el.press_scale(ps);
    }

    node_el
}

fn shadows(mut node_el: El, style: &NodeStyle, look: &KylverLook) -> El {
    let glass = look.transparency.enabled && look.transparency.frosted_glass;
    if glass && let Some(blur) = style.backdrop_blur.filter(positive) {
        node_el = node_el.backdrop_blur(blur);
    }
    if let Some(shadows) = style.shadow.as_ref() {
        for s in shadows {
            node_el = node_el.box_shadow(Shadow {
                x: finite_or(s.x, 0.0),
                y: finite_or(s.y, 0.0),
                blur: finite_non_neg(s.blur, 0.0),
                spread: finite_or(s.spread, 0.0),
                color: resolve_color(&s.color, look),
                inset: s.inset,
            });
        }
    }

    node_el
}

fn surface_effects(mut node_el: El, style: &NodeStyle, look: &KylverLook) -> El {
    if let Some(role) = style.surface_effects
        && matches!(role, SurfaceEffectsRole::Panel | SurfaceEffectsRole::Card)
    {
        if let Some(dec) = look.active_panel_decoration() {
            if look.effects.panel_border
                && let Some(border) = dec.border
            {
                node_el = border.apply_to(node_el);
            }
            node_el = dec.apply_effects_to(node_el);
        } else {
            node_el = look.effects.apply_to(node_el);
        }
    }

    node_el
}

fn motion(node: El, style: &NodeStyle, is_bar: bool) -> El {
    let node = apply_optional(node, style.motion.as_ref(), |el, spring| {
        let spring = resolve_spring_spec(spring, false);
        // Only explicitly sprung subtrees opt out of the bar's instant layout.
        let el = el.motion(spring);
        if is_bar && spring != Spring::NONE {
            el.animated_changes()
        } else {
            el
        }
    });
    let node = apply_optional(node, style.transition.as_ref(), apply_transition);
    let node = apply_optional(node, style.loop_opacity, |el, lo| {
        let period = finite_clamped(lo.period, 1.0, 0.1, 3600.0);
        el.looping(LoopSpec::opacity(
            f64::from(period),
            0.0,
            finite_clamped(lo.low, 0.4, 0.0, 1.0),
            finite_clamped(lo.high, 1.0, 0.0, 1.0),
        ))
    });
    let node = apply_optional(node, style.loop_rotate, |el, lr| {
        let period = finite_clamped(lr.period, 1.0, 0.1, 3600.0);
        el.looping(LoopSpec::rotation(f64::from(period)))
    });
    apply_optional(node, style.effect_sequence, apply_effect_sequence)
}

fn apply_gradient(node_el: El, spec: &LinearGradientSpec, look: &KylverLook) -> El {
    let stops: Vec<(f32, Color)> = spec
        .stops
        .iter()
        .map(|s| {
            (
                finite_clamped(s.pos, 0.0, 0.0, 1.0),
                resolve_color(&s.color, look),
            )
        })
        .collect();
    if stops.len() < 2 {
        return node_el;
    }
    node_el.linear_gradient(finite_or(spec.angle_deg, 0.0).to_radians(), &stops)
}

fn apply_transition(node_el: El, spec: &TransitionSpec) -> El {
    let mut eff = Effect::IDENTITY;
    if let Some(op) = spec.opacity.filter(|v| v.is_finite()) {
        eff.opacity = op.clamp(0.0, 1.0);
    }
    if let Some(sc) = spec.scale.filter(|v| v.is_finite()) {
        eff.scale = sc.clamp(0.01, 10.0);
    }
    if spec.offset_x.is_some() || spec.offset_y.is_some() {
        eff.offset = Vec2::new(
            finite_or(spec.offset_x.unwrap_or(0.0), 0.0),
            finite_or(spec.offset_y.unwrap_or(0.0), 0.0),
        );
    }
    if let Some(blur) = spec.blur.filter(|v| v.is_finite()) {
        eff.blur = blur.max(0.0);
    }
    let enter = spec
        .enter_spring
        .as_ref()
        .map(|s| resolve_spring_spec(s, false))
        .unwrap_or_else(|| Spring::new(0.3, 0.0));
    let exit = spec
        .exit_spring
        .as_ref()
        .map(|s| resolve_spring_spec(s, false))
        .unwrap_or_else(|| Spring::new(0.24, 0.0));
    let tr = Transition {
        insertion: eff,
        removal: eff,
        pop_layout: true,
        springs: SpringPair::new(enter, exit),
    };
    node_el.transition(tr)
}

const SHAKE_BEATS: [Beat; 4] = [
    Beat::new(0.0).translate(-6.0, 0.0),
    Beat::new(0.05).translate(6.0, 0.0).easing(Easing::LINEAR),
    Beat::new(0.10).translate(-3.6, 0.0).easing(Easing::LINEAR),
    Beat::new(0.15).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const JITTER_BEATS: [Beat; 3] = [
    Beat::new(0.0).translate(-2.4, -1.8),
    Beat::new(0.04).translate(2.4, 1.8).easing(Easing::LINEAR),
    Beat::new(0.08).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const POPUP_BEATS: [Beat; 2] = [
    Beat::new(0.0).scale(1.06),
    Beat::new(0.12).scale(1.0).easing(Easing::EASE_OUT),
];

fn apply_effect_sequence(node_el: El, spec: EffectSequenceSpec) -> El {
    let seq = match spec.preset {
        EffectSequencePreset::None => return node_el,
        EffectSequencePreset::Shake => Sequence::new(&SHAKE_BEATS),
        EffectSequencePreset::Jitter => Sequence::new(&JITTER_BEATS),
        EffectSequencePreset::PopUp => Sequence::new(&POPUP_BEATS),
    };
    node_el.sequence(seq)
}

#[must_use]
pub fn resolve_spring_spec(spec: &SpringSpec, reduce_motion: bool) -> Spring {
    if reduce_motion {
        return Spring::NONE;
    }
    match spec {
        SpringSpec::Preset(name) => match name.trim().to_ascii_lowercase().as_str() {
            "none" => Spring::NONE,
            "instant" => Spring::new(0.1, 0.0),
            "snap" => Spring::new(0.25, 0.0),
            "settle" => Spring::new(0.3, 0.0),
            "reflow" => Spring::new(0.4, 0.0),
            "glide" => Spring::new(0.32, 0.0),
            "morph" => Spring::new(0.3, 0.16),
            "pop" => Spring::new(0.25, 0.15),
            "drift" => Spring::new(0.85, 0.0),
            _ => Spring::new(0.3, 0.0),
        },
        SpringSpec::Custom { duration, bounce } => {
            if !duration.is_finite() || *duration <= 0.0 {
                return Spring::NONE;
            }
            let safe_bounce = if bounce.is_finite() {
                bounce.clamp(-0.999, 0.999)
            } else {
                0.0
            };
            Spring::new(duration.clamp(0.01, 5.0), safe_bounce)
        }
    }
}
