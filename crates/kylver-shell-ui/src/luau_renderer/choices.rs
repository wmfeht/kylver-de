// SPDX-License-Identifier: MIT

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::panel_ui::{
    SegmentOption, resolve_panel_radius, scale_text_style, segmented_control_styled,
};
use kylver_luau::ViewNode;
use rune::{Cursor, El, col, row, spacer, text};
use serde_json::json;
use std::sync::Arc;

use super::{
    LuauHostTarget, NodeRenderCtx, finite_clamped, merge_event_payload, resolve_color,
    resolve_named_icon,
};

fn next_dropdown_option(
    options: &[kylver_luau::ChoiceOption],
    selected_idx: Option<usize>,
) -> Option<(String, String)> {
    let next_idx = selected_idx.map_or(0, |i| (i + 1) % options.len().max(1));
    options
        .get(next_idx)
        .map(|o| (o.value.clone(), o.label.clone()))
}

fn resolve_opt_color(
    token: Option<&str>,
    fallback: rune::Color,
    look: &kylver_kit::look::KylverLook,
) -> rune::Color {
    token.map_or(fallback, |tok| resolve_color(tok, look))
}

pub(super) fn dropdown<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Dropdown {
        label,
        icon,
        icon_color,
        selected,
        options,
        placeholder,
        disabled,
        on_change,
        ..
    } = node
    else {
        unreachable!("Dropdown node")
    };
    let ctx = render.ctx;
    let label = label.as_deref();
    let icon = icon.as_deref();
    let icon_color = icon_color.as_deref();
    let selected = selected.as_deref();
    let placeholder = placeholder.as_deref();
    let disabled = *disabled;

    let key = render.key();

    let selected_idx = selected.and_then(|sel| options.iter().position(|o| o.value == sel));
    let current_text = selected_idx
        .and_then(|idx| options.get(idx))
        .map(|o| o.label.as_str())
        .or(placeholder)
        .unwrap_or("Select…");

    let action_ref = on_change.clone();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();
    let next_option = next_dropdown_option(options, selected_idx);

    let custom_trigger_style = has_trigger_style(&render.props.style);
    let mut trigger = dropdown_trigger(
        render,
        &key,
        DropdownLabel {
            label,
            icon,
            icon_color,
            current_text,
            selected: selected_idx.is_some(),
            disabled,
        },
    );

    if !disabled && let (Some(action), Some((val, lbl))) = (action_ref, next_option) {
        trigger = trigger.on_press(move |_s: &mut S| {
            let payload = merge_event_payload(
                action.payload.as_ref(),
                json!({ "value": val, "label": lbl }),
            );
            sink.dispatch_action(&ext_id, &action.handler, payload);
        });
    }

    let mut container = labelled_dropdown(render, label).child(trigger);
    if disabled {
        container = container.opacity(0.5);
    }
    style_dropdown_container::<S>(render, container, &key, custom_trigger_style)
}

fn has_trigger_style(style: &kylver_luau::NodeStyle) -> bool {
    [
        style.bg.is_some(),
        style.border_color.is_some(),
        style.border_width.is_some(),
        style.radius.is_some(),
        style.height.is_some(),
    ]
    .into_iter()
    .any(std::convert::identity)
}

fn style_dropdown_container<S: LuauHostTarget>(
    render: NodeRenderCtx<'_>,
    container: El,
    key: &str,
    custom_trigger_style: bool,
) -> El {
    if !custom_trigger_style {
        return render.style_control::<S>(container, key);
    }
    // Trigger already painted custom fill, border, radius, and height directly.
    let mut outer_props = render.props.clone();
    outer_props.style.bg = None;
    outer_props.style.border_color = None;
    outer_props.style.border_width = None;
    outer_props.style.radius = None;
    outer_props.style.height = None;
    let outer = NodeRenderCtx {
        ctx: render.ctx,
        props: &outer_props,
        path: render.path,
    };
    outer.style_control::<S>(container, key)
}

fn labelled_dropdown(render: NodeRenderCtx<'_>, label: Option<&str>) -> El {
    let ctx = render.ctx;
    let look = ctx.look;
    let mut container = col().w_full().gap(4.0);
    if let Some(lbl) = label
        && !lbl.is_empty()
    {
        container = container.child(
            text(lbl)
                .font(scale_text_style(
                    look.kit.ty.small_medium,
                    ctx.panel_style.font_scale,
                ))
                .color(look.text_muted),
        );
    }
    container
}

struct DropdownLabel<'a> {
    label: Option<&'a str>,
    icon: Option<&'a str>,
    icon_color: Option<&'a str>,
    current_text: &'a str,
    selected: bool,
    disabled: bool,
}

struct TriggerColors {
    fill: rune::Color,
    border: rune::Color,
    border_width: f32,
    height: f32,
    radius: f32,
    value: rune::Color,
    icon: rune::Color,
}

impl TriggerColors {
    fn from_render(render: NodeRenderCtx<'_>, selected: bool, icon_color: Option<&str>) -> Self {
        let ctx = render.ctx;
        let look = ctx.look;
        let style = &render.props.style;
        let value_fallback = if selected {
            look.text_base
        } else {
            look.text_muted
        };
        Self {
            fill: resolve_opt_color(style.bg.as_deref(), look.fill.muted, look),
            border: resolve_opt_color(style.border_color.as_deref(), look.border_base, look),
            border_width: finite_clamped(style.border_width.unwrap_or(1.0), 1.0, 0.5, 64.0),
            height: style
                .height
                .filter(|h| h.is_finite() && *h > 0.0)
                .unwrap_or(30.0),
            radius: resolve_panel_radius(
                style.radius.unwrap_or_else(|| look.round(6.0)),
                ctx.panel_style.corner_radius,
            ),
            value: resolve_opt_color(style.color.as_deref(), value_fallback, look),
            icon: resolve_opt_color(icon_color, look.text_muted, look),
        }
    }
}

fn dropdown_trigger(render: NodeRenderCtx<'_>, key: &str, spec: DropdownLabel<'_>) -> El {
    let ctx = render.ctx;
    let look = ctx.look;
    let colors = TriggerColors::from_render(render, spec.selected, spec.icon_color);
    let mut trigger = row()
        .key(key)
        .role("combobox")
        .label(spec.label.unwrap_or(spec.current_text))
        .w_full()
        .h(colors.height)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .radius(colors.radius)
        .fill(colors.fill)
        .hover_fill(look.kit.c.hover)
        .press_fill(look.kit.c.pressed)
        .border(colors.border_width, colors.border)
        .cursor(if spec.disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        });
    if !spec.disabled {
        trigger = trigger
            .focusable(true)
            .focus_ring(2.0, -2.0, look.kit.c.border_focus);
    }
    if let Some(icon_name) = spec.icon.and_then(resolve_named_icon) {
        trigger = trigger.child(icon_el(icon_name, 15.0, colors.icon));
    }
    trigger
        .child(
            text(spec.current_text)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(colors.value)
                .truncate(),
        )
        .child(spacer())
        .child(icon_el(IconName::ChevronDown, 14.0, colors.icon))
}

pub(super) fn segmented<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Segmented {
        selected,
        options,
        disabled,
        on_change,
        ..
    } = node
    else {
        unreachable!("Segmented node")
    };
    let ctx = render.ctx;
    let selected = selected.as_deref();
    let disabled = *disabled;

    let look = ctx.look;
    let key = render.key();

    let selected_idx = selected
        .and_then(|sel| options.iter().position(|o| o.value == sel))
        .unwrap_or(options.len());
    let seg_opts: Vec<SegmentOption<'_>> = options
        .iter()
        .map(|o| SegmentOption {
            id: o.value.as_str(),
            label: o.label.as_str(),
            disabled: disabled || o.disabled,
        })
        .collect();
    let option_values: Vec<_> = options.iter().map(|o| o.value.clone()).collect();
    let action_ref = on_change.clone();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();

    let mut seg = segmented_control_styled::<S>(
        &key,
        &seg_opts,
        selected_idx,
        look,
        ctx.panel_style,
        move |_s: &mut S, idx: usize| {
            if let Some(val) = option_values.get(idx)
                && let Some(action) = &action_ref
            {
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({ "value": val, "index": idx }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
        },
    );
    if disabled {
        seg = seg.disabled(true).opacity(0.5);
    }

    render.style_control::<S>(seg, &key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_kit::look::KylverLook;
    use kylver_luau::{NodeProps, NodeStyle};
    use serde_json::Value;

    struct NoopSink;
    impl super::super::LuauActionSink for NoopSink {
        fn dispatch_action(&self, _ext_id: &str, _action_id: &str, _payload: Value) {}
    }

    #[test]
    fn dropdown_icon_color_does_not_leak_auth_muted() {
        let look = KylverLook {
            text_muted: rune::Color {
                r: 0.1,
                g: 0.2,
                b: 0.3,
                a: 1.0,
            },
            text_strong: rune::Color {
                r: 0.9,
                g: 0.9,
                b: 0.9,
                a: 1.0,
            },
            ..KylverLook::default()
        };
        let props = NodeProps {
            style: NodeStyle {
                color: Some("text.strong".to_owned()),
                ..NodeStyle::default()
            },
            ..NodeProps::default()
        };
        let ctx = super::super::RenderViewCtx::panel(&look, "test", Arc::new(NoopSink));
        let node_ctx = NodeRenderCtx {
            ctx: &ctx,
            props: &props,
            path: "0",
        };
        let without_icon_color = TriggerColors::from_render(node_ctx, true, None);
        assert_eq!(without_icon_color.icon, look.text_muted);

        let with_icon_color = TriggerColors::from_render(node_ctx, true, Some("auth.muted"));
        assert_eq!(with_icon_color.icon, resolve_color("auth.muted", &look));
        assert_ne!(with_icon_color.icon, look.text_muted);
    }

    #[test]
    fn trigger_style_guard_covers_all_trigger_owned_fields() {
        assert!(!has_trigger_style(&NodeStyle::default()));
        let cases = [
            NodeStyle {
                bg: Some("surface.raised".to_owned()),
                ..NodeStyle::default()
            },
            NodeStyle {
                border_color: Some("border.base".to_owned()),
                ..NodeStyle::default()
            },
            NodeStyle {
                border_width: Some(2.0),
                ..NodeStyle::default()
            },
            NodeStyle {
                radius: Some(6.0),
                ..NodeStyle::default()
            },
            NodeStyle {
                height: Some(38.0),
                ..NodeStyle::default()
            },
        ];
        for style in cases {
            assert!(has_trigger_style(&style), "missed trigger field: {style:?}");
        }
    }
}
