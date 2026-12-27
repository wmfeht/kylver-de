// SPDX-License-Identifier: MIT

use kylver_kit::panel_ui::{
    ActionTone, PanelActionSpec, PanelGlyph, has_accessible_text, panel_action_button_frame,
    panel_button_text, resolve_panel_radius, resolve_pill_radius, scale_text_style,
    toggle_switch_styled,
};
use kylver_luau::{ButtonVariant, ViewNode};
use rune::{Color, Cursor, El, col, row, text};
use serde_json::json;
use std::sync::Arc;

use super::events::ControlPress;
use super::{
    LuauHostTarget, NodeRenderCtx, RenderViewCtx, merge_event_payload, render_inline_glyph,
    resolve_color, resolve_named_icon,
};

pub(super) fn button<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Button {
        label,
        icon,
        icon_color,
        variant,
        disabled,
        active,
        ..
    } = node
    else {
        unreachable!("Button node")
    };
    let key = render.key();
    let look = render.ctx.look;
    let custom = custom_action_colors(render, *variant);
    let btn = build_button(
        render,
        &ButtonSpec {
            key: &key,
            label,
            icon: icon.as_deref(),
            icon_color: icon_color.as_deref().map(|tok| resolve_color(tok, look)),
            icon_size: render.props.style.font_size,
            variant: *variant,
            disabled: *disabled,
            active: *active,
        },
        custom,
    );
    let btn = apply_button_label(btn, label, render.props.events.tooltip.as_deref());
    let ring_offset = if custom.is_some() { 2.0 } else { -2.0 };
    let btn = apply_button_state(btn, *disabled, ring_offset, look.kit.c.border_focus);
    let btn = ControlPress::new(render).attach::<S>(btn, *disabled);
    render.style_control::<S>(btn, &key)
}

struct ButtonSpec<'a> {
    key: &'a str,
    label: &'a str,
    icon: Option<&'a str>,
    icon_color: Option<Color>,
    icon_size: Option<f32>,
    variant: ButtonVariant,
    disabled: bool,
    active: bool,
}

fn button_icon_size(requested: Option<f32>, icon_only: bool, default: f32) -> f32 {
    if !icon_only {
        return default;
    }
    match requested {
        Some(size) if size.is_finite() && size > 0.0 => size.clamp(8.0, 48.0),
        _ => default,
    }
}

fn custom_action_colors(
    render: NodeRenderCtx<'_>,
    variant: ButtonVariant,
) -> Option<(Color, Color)> {
    let is_action = matches!(
        variant,
        ButtonVariant::Default | ButtonVariant::Primary | ButtonVariant::Danger
    );
    if !is_action {
        return None;
    }
    let bg = resolve_color(render.props.style.bg.as_deref()?, render.ctx.look);
    let fg = resolve_color(render.props.style.color.as_deref()?, render.ctx.look);
    Some((bg, fg))
}

fn build_button(
    render: NodeRenderCtx<'_>,
    spec: &ButtonSpec<'_>,
    custom: Option<(Color, Color)>,
) -> El {
    let ctx = render.ctx;
    let look = ctx.look;
    match spec.variant {
        ButtonVariant::Ghost | ButtonVariant::Pill => {
            let compact = CompactButton {
                ctx,
                key: spec.key,
                label: spec.label,
                icon: spec.icon,
                icon_size: spec.icon_size,
                disabled: spec.disabled,
                active: spec.active,
            };
            compact.build(spec.variant == ButtonVariant::Pill)
        }
        ButtonVariant::Default | ButtonVariant::Primary | ButtonVariant::Danger => {
            if let Some((bg, fg)) = custom {
                return styled_action_button(ctx, spec, bg, fg);
            }
            let glyph = spec
                .icon
                .map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
            panel_action_button_frame(
                PanelActionSpec {
                    key: spec.key,
                    label: spec.label,
                    glyph,
                    tone: action_tone(spec.variant, spec.active),
                },
                look,
                ctx.panel_style,
            )
            .w_fit()
            .justify_center()
        }
    }
}

fn apply_button_label(btn: El, label: &str, tooltip: Option<&str>) -> El {
    match tooltip {
        Some(tip) if !has_accessible_text(label) && has_accessible_text(tip) => btn.label(tip),
        _ => btn,
    }
}

fn apply_button_state(btn: El, disabled: bool, ring_offset: f32, ring_color: Color) -> El {
    if disabled {
        btn.opacity(0.5).cursor(Cursor::Default)
    } else {
        btn.cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, ring_offset, ring_color)
    }
}

fn mix_rgb(base: Color, target: Color, amt: f32) -> Color {
    Color {
        r: base.r + (target.r - base.r) * amt,
        g: base.g + (target.g - base.g) * amt,
        b: base.b + (target.b - base.b) * amt,
        a: base.a,
    }
}

fn styled_action_button(
    ctx: &RenderViewCtx<'_>,
    spec: &ButtonSpec<'_>,
    bg: Color,
    fg: Color,
) -> El {
    let look = ctx.look;
    let icon_only = spec.label.is_empty() && spec.icon.is_some();
    let mut btn = row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .w_fit()
        .h(32.0)
        .px(if icon_only { 0.0 } else { 10.0 })
        .gap(if icon_only { 0.0 } else { 8.0 })
        .items_center()
        .justify_center()
        .radius(resolve_panel_radius(
            look.round(6.0),
            ctx.panel_style.corner_radius,
        ))
        .fill(bg)
        .hover_fill(mix_rgb(bg, look.text_strong, 0.14))
        .press_fill(mix_rgb(bg, look.bg_base, 0.18))
        .press_scale(0.98);
    if let Some(g) = spec.icon {
        let size = button_icon_size(spec.icon_size, icon_only, 15.0);
        btn = btn.child(render_inline_glyph(g, size, spec.icon_color.unwrap_or(fg)));
    }
    if !icon_only {
        btn = btn.child(
            panel_button_text(spec.label)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(fg)
                .truncate(),
        );
    }
    btn
}

fn action_tone(variant: ButtonVariant, active: bool) -> ActionTone {
    match variant {
        ButtonVariant::Primary => ActionTone::Accent,
        ButtonVariant::Danger => ActionTone::Danger,
        _ if active => ActionTone::Accent,
        _ => ActionTone::Neutral,
    }
}

struct CompactButton<'a> {
    ctx: &'a RenderViewCtx<'a>,
    key: &'a str,
    label: &'a str,
    icon: Option<&'a str>,
    icon_size: Option<f32>,
    disabled: bool,
    active: bool,
}

impl CompactButton<'_> {
    fn foreground(&self) -> Color {
        let Self {
            ctx,
            disabled,
            active,
            ..
        } = *self;
        let look = ctx.look;

        if disabled {
            look.kit.c.text_faint
        } else if active {
            look.text_accent
        } else {
            look.text_base
        }
    }

    fn build(&self, is_pill: bool) -> El {
        let look = self.ctx.look;
        let fg = self.foreground();
        let (h, px, radius, icon_size, style) = if is_pill {
            (
                26.0,
                10.0,
                resolve_pill_radius(13.0, self.ctx.panel_style.corner_radius),
                13.0,
                look.kit.ty.small_medium,
            )
        } else {
            (
                30.0,
                8.0,
                resolve_panel_radius(look.round(6.0), self.ctx.panel_style.corner_radius),
                14.0,
                look.kit.ty.ui_compact,
            )
        };
        let mut el = row()
            .key(self.key)
            .role("button")
            .label(self.label)
            .h(h)
            .px(px)
            .gap(6.0)
            .items_center()
            .justify_center()
            .radius(radius)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed);
        if is_pill {
            let bg = if self.active {
                look.fill.highlight
            } else {
                look.fill.muted
            };
            el = el.fill(bg).border(1.0, look.border_subtle);
        } else if self.active {
            el = el.fill(look.fill.highlight);
        }
        if let Some(g) = self.icon {
            let icon_only = self.label.is_empty();
            let size = button_icon_size(self.icon_size, icon_only, icon_size);
            el = el.child(render_inline_glyph(g, size, fg));
        }
        if !self.label.is_empty() {
            el = el.child(
                panel_button_text(self.label)
                    .font(scale_text_style(style, self.ctx.panel_style.font_scale))
                    .color(fg),
            );
        }
        el
    }
}

pub(super) fn toggle<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Toggle {
        label,
        description,
        checked,
        disabled,
        on_change,
        ..
    } = node
    else {
        unreachable!("Toggle node")
    };
    let ctx = render.ctx;
    let props = render.props;
    let description = description.as_deref();
    let checked = *checked;
    let disabled = *disabled;

    let look = ctx.look;
    let key = render.key();

    let action_ref = on_change
        .as_ref()
        .or(props.events.on_press.as_ref())
        .cloned();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();
    let next_val = !checked;

    let mut sw = toggle_switch_styled::<S>(
        &key,
        label,
        checked,
        look,
        ctx.panel_style,
        move |_s: &mut S| {
            if !disabled && let Some(action) = &action_ref {
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({ "checked": next_val, "value": next_val }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
        },
    );
    if disabled {
        sw = sw.disabled(true).opacity(0.5);
    }

    let wrapped = if let Some(desc) = description
        && !desc.is_empty()
    {
        col().w_full().gap(2.0).child(sw).child(
            text(desc)
                .w_full()
                .wrap()
                .font(scale_text_style(
                    look.kit.ty.small,
                    ctx.panel_style.font_scale,
                ))
                .color(look.text_muted)
                .px(8.0),
        )
    } else {
        sw
    };

    render.style_control::<S>(wrapped, &key)
}
