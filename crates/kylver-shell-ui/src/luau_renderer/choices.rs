//! Dropdown triggers and segmented choice controls.

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::panel_ui::{
    SegmentOption, resolve_panel_radius, scale_text_style, segmented_control_styled,
};
use kylver_luau::ViewNode;
use rune::{Cursor, El, col, row, spacer, text};
use serde_json::json;
use std::sync::Arc;

use super::{LuauHostTarget, NodeRenderCtx, merge_event_payload};

pub(super) fn dropdown<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Dropdown {
        label,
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

    let mut trigger = dropdown_trigger(
        render,
        &key,
        DropdownLabel {
            label,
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
    render.style_control::<S>(container, &key)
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
    current_text: &'a str,
    selected: bool,
    disabled: bool,
}

fn dropdown_trigger(render: NodeRenderCtx<'_>, key: &str, spec: DropdownLabel<'_>) -> El {
    let ctx = render.ctx;
    let look = ctx.look;
    let DropdownLabel {
        label,
        current_text,
        selected,
        disabled,
    } = spec;

    row()
        .key(key)
        .role("combobox")
        .label(label.unwrap_or(current_text))
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(resolve_panel_radius(
            look.round(6.0),
            ctx.panel_style.corner_radius,
        ))
        .fill(look.fill.muted)
        .hover_fill(look.kit.c.hover)
        .press_fill(look.kit.c.pressed)
        .border(1.0, look.border_base)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            text(current_text)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(if selected {
                    look.text_base
                } else {
                    look.text_muted
                })
                .truncate(),
        )
        .child(spacer())
        .child(icon_el(IconName::ChevronDown, 14.0, look.text_muted))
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
        .unwrap_or(0);
    let seg_opts: Vec<SegmentOption<'_>> = options
        .iter()
        .map(|o| SegmentOption {
            id: o.value.as_str(),
            label: o.label.as_str(),
        })
        .collect();
    let option_values: Vec<(String, bool)> = options
        .iter()
        .map(|o| (o.value.clone(), o.disabled))
        .collect();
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
            if disabled {
                return;
            }

            if let Some((val, false)) = option_values.get(idx)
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
        seg = seg.opacity(0.5);
    }

    render.style_control::<S>(seg, &key)
}
