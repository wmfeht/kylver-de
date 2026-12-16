//! Panel action buttons and labelled toggle switches.

use kylver_kit::panel_ui::{
    ActionTone, PanelGlyph, panel_action_button_styled, resolve_panel_radius, resolve_pill_radius,
    scale_text_style, toggle_switch_styled,
};
use kylver_luau::{ButtonVariant, ViewNode};
use rune::{Color, Cursor, El, col, row, text};
use serde_json::json;
use std::sync::Arc;

use super::events::ControlPress;
use super::{
    LuauHostTarget, NodeRenderCtx, RenderViewCtx, merge_event_payload, render_inline_glyph,
    resolve_named_icon,
};

pub(super) fn button<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Button {
        label,
        icon,
        variant,
        disabled,
        active,
        ..
    } = node
    else {
        unreachable!("Button node")
    };
    let ctx = render.ctx;
    let icon = icon.as_deref();
    let variant = *variant;
    let disabled = *disabled;
    let active = *active;

    let look = ctx.look;
    let key = render.key();

    let glyph =
        icon.map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
    let press = ControlPress::new(render);

    let mut btn = match variant {
        ButtonVariant::Ghost | ButtonVariant::Pill => {
            let spec = CompactButton {
                ctx,
                key: &key,
                label,
                icon,
                disabled,
                active,
            };
            let compact = if variant == ButtonVariant::Ghost {
                spec.ghost()
            } else {
                spec.pill()
            };

            press.attach::<S>(compact, disabled)
        }

        ButtonVariant::Default | ButtonVariant::Primary | ButtonVariant::Danger => {
            // The kit's native panel row fills its container. Luau actions share rows
            // with other controls; explicit widths and flex still apply in style_control.
            panel_action_button_styled::<S>(
                &key,
                label,
                glyph,
                action_tone(variant, active),
                look,
                ctx.panel_style,
                move |_s: &mut S| {
                    if !disabled {
                        press.dispatch();
                    }
                },
            )
            .w_fit()
            .justify_center()
        }
    };

    if disabled {
        btn = btn.opacity(0.5);
    }
    render.style_control::<S>(btn, &key)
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

    fn ghost(&self) -> El {
        let Self {
            ctx,
            key,
            label,
            icon,
            disabled,
            active,
        } = *self;
        let look = ctx.look;
        let fg = self.foreground();

        let mut ghost = row()
            .key(key)
            .role("button")
            .label(label)
            .h(30.0)
            .px(8.0)
            .gap(6.0)
            .items_center()
            .justify_center()
            .radius(resolve_panel_radius(
                look.round(6.0),
                ctx.panel_style.corner_radius,
            ))
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            });
        if active {
            ghost = ghost.fill(look.fill.highlight);
        }
        if let Some(g) = icon {
            ghost = ghost.child(render_inline_glyph(g, 14.0, fg));
        }
        if !label.is_empty() {
            ghost = ghost.child(
                text(label)
                    .font(scale_text_style(
                        look.kit.ty.ui_compact,
                        ctx.panel_style.font_scale,
                    ))
                    .color(fg),
            );
        }

        ghost
    }

    fn pill(&self) -> El {
        let Self {
            ctx,
            key,
            label,
            icon,
            disabled,
            active,
        } = *self;
        let look = ctx.look;
        let fg = self.foreground();

        let bg = if active {
            look.fill.highlight
        } else {
            look.fill.muted
        };
        let mut pill = row()
            .key(key)
            .role("button")
            .label(label)
            .h(26.0)
            .px(10.0)
            .gap(6.0)
            .items_center()
            .justify_center()
            .radius(resolve_pill_radius(13.0, ctx.panel_style.corner_radius))
            .fill(bg)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .border(1.0, look.border_subtle)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            });
        if let Some(g) = icon {
            pill = pill.child(render_inline_glyph(g, 13.0, fg));
        }
        if !label.is_empty() {
            pill = pill.child(
                text(label)
                    .font(scale_text_style(
                        look.kit.ty.small_medium,
                        ctx.panel_style.font_scale,
                    ))
                    .color(fg),
            );
        }

        pill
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
