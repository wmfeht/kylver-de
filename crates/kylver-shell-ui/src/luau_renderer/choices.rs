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

pub(super) fn dropdown<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Dropdown {
        label,
        icon,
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
    let next_option = if options.is_empty() {
        None
    } else {
        let next_idx = selected_idx.map_or(0, |i| (i + 1) % options.len());
        options
            .get(next_idx)
            .map(|o| (o.value.clone(), o.label.clone()))
    };

    let custom_trigger_style =
        render.props.style.bg.is_some() || render.props.style.border_color.is_some();
    let mut trigger = dropdown_trigger(
        render,
        &key,
        DropdownLabel {
            label,
            icon,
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
    fn from_render(render: NodeRenderCtx<'_>, selected: bool) -> Self {
        let ctx = render.ctx;
        let look = ctx.look;
        let style = &render.props.style;
        Self {
            fill: style
                .bg
                .as_deref()
                .map_or(look.fill.muted, |tok| resolve_color(tok, look)),
            border: style
                .border_color
                .as_deref()
                .map_or(look.border_base, |tok| resolve_color(tok, look)),
            border_width: finite_clamped(style.border_width.unwrap_or(1.0), 1.0, 0.5, 64.0),
            height: style
                .height
                .filter(|h| h.is_finite() && *h > 0.0)
                .unwrap_or(30.0),
            radius: resolve_panel_radius(
                style.radius.unwrap_or_else(|| look.round(6.0)),
                ctx.panel_style.corner_radius,
            ),
            value: style.color.as_deref().map_or(
                if selected {
                    look.text_base
                } else {
                    look.text_muted
                },
                |tok| resolve_color(tok, look),
            ),
            icon: if style.color.is_some() {
                resolve_color("auth.muted", look)
            } else {
                look.text_muted
            },
        }
    }
}

fn dropdown_trigger(render: NodeRenderCtx<'_>, key: &str, spec: DropdownLabel<'_>) -> El {
    let ctx = render.ctx;
    let look = ctx.look;
    let colors = TriggerColors::from_render(render, spec.selected);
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
