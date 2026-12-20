// SPDX-License-Identifier: MIT

//! Keyboard editing and numeric step controls.

use kylver_kit::panel_ui::{resolve_panel_radius, scale_text_style};
use kylver_luau::{ActionRef, ViewNode};
use rune::{Cursor, El, Key, KeyEvent, Tx, el, row, spacer, text};
use serde_json::{Value, json};
use std::sync::Arc;

use super::{
    LuauHostTarget, NodeRenderCtx, RenderViewCtx, finite_f64_or, merge_event_payload,
    slider::format_slider_value,
};

pub(super) fn text_field<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::TextField {
        value,
        placeholder,
        secret,
        disabled,
        autofocus,
        on_change,
        on_submit,
        ..
    } = node
    else {
        unreachable!("TextField node")
    };
    let ctx = render.ctx;
    let placeholder = placeholder.as_deref();
    let secret = *secret;
    let disabled = *disabled;

    let key = render.key();
    let spec = TextField {
        value,
        placeholder,
        secret,
        disabled,
    };
    let mut field = spec.element(ctx, &key);
    let interactive = on_change.is_some() || on_submit.is_some();
    if !disabled && interactive {
        field = field
            .focusable(true)
            .focus_ring(2.0, -2.0, ctx.look.kit.c.border_focus)
            .focus_ring_always();
        if *autofocus {
            // Inline prompts can mount after the popup has already taken focus.
            let target = key.clone();
            field = field.on_mount(move |_: &mut S, tx| {
                tx.scroll_into_view(&target);
                tx.focus(&target, true);
            });
        }
        let change_ref = on_change.clone();
        let submit_ref = on_submit.clone();

        let current = value.to_owned();
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        field = field.on_key(move |_s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            let Some((action, event)) =
                text_event(&current, &ev.key, change_ref.as_ref(), submit_ref.as_ref())
            else {
                return false;
            };
            let payload = merge_event_payload(action.payload.as_ref(), event);
            sink.dispatch_action(&ext_id, &action.handler, payload);
            true
        });
    }

    if disabled {
        field = field.opacity(0.5);
    }
    render.style_control::<S>(field, &key)
}

fn text_event<'a>(
    current: &str,
    key: &Key,
    change: Option<&'a ActionRef>,
    submit: Option<&'a ActionRef>,
) -> Option<(&'a ActionRef, Value)> {
    if *key == Key::Enter {
        return Some((submit?, json!({ "value": current })));
    }
    let action = change?;
    let mut next = current.to_owned();

    if *key == Key::Backspace {
        next.pop();
    } else if let Key::Text(ch) = key
        && !ch.is_empty()
    {
        next.push_str(ch);
    } else {
        return None;
    }

    Some((action, json!({ "value": next })))
}

struct TextField<'a> {
    value: &'a str,
    placeholder: Option<&'a str>,
    secret: bool,
    disabled: bool,
}

impl TextField<'_> {
    fn element(&self, ctx: &RenderViewCtx<'_>, key: &str) -> El {
        let Self {
            value,
            placeholder,
            secret,
            disabled,
        } = *self;
        let look = ctx.look;

        let display = if value.is_empty() {
            placeholder.unwrap_or("").to_owned()
        } else if secret {
            "•".repeat(value.chars().count().min(256))
        } else {
            value.to_owned()
        };
        let is_placeholder = value.is_empty();
        row()
            .key(key)
            .role("textbox")
            .w_full()
            .h(32.0)
            .px(10.0)
            .items_center()
            .radius(resolve_panel_radius(
                look.round(6.0),
                ctx.panel_style.corner_radius,
            ))
            .fill(look.bg_raised)
            .border(1.0, look.border_base)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Text
            })
            .child(
                text(&display)
                    .font(scale_text_style(
                        look.kit.ty.ui_compact,
                        ctx.panel_style.font_scale,
                    ))
                    .color(if is_placeholder {
                        look.text_muted
                    } else {
                        look.text_strong
                    })
                    .truncate(),
            )
    }
}

pub(super) fn number_field<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::NumberField {
        label,
        value,
        min,
        max,
        step,
        unit,
        disabled,
        on_change,
        on_commit,
        ..
    } = node
    else {
        unreachable!("NumberField node")
    };
    let ctx = render.ctx;
    let label = label.as_deref();
    let unit = unit.as_deref();
    let value = *value;

    let look = ctx.look;
    let key = render.key();

    let (clamped_value, dec_val, inc_val) = step_values(value, *min, *max, *step);
    let buttons = StepButtons {
        ctx,
        key: &key,
        disabled: *disabled,
        action: on_change.as_ref().or(on_commit.as_ref()),
    };
    let display = format_slider_value(clamped_value, unit);
    let dec_btn = buttons.button::<S>("dec", "−", dec_val);
    let inc_btn = buttons.button::<S>("inc", "+", inc_val);

    let mut bar = row().key(&key).w_full().items_center().gap(6.0);
    if let Some(lbl) = label
        && !lbl.is_empty()
    {
        bar = bar
            .child(
                text(lbl)
                    .font(scale_text_style(
                        look.kit.ty.ui_compact,
                        ctx.panel_style.font_scale,
                    ))
                    .color(look.text_base),
            )
            .child(spacer());
    }
    bar = bar
        .child(dec_btn)
        .child(
            text(&display)
                .font(scale_text_style(
                    look.kit.ty.mono,
                    ctx.panel_style.font_scale,
                ))
                .color(look.text_strong),
        )
        .child(inc_btn);
    if *disabled {
        bar = bar.opacity(0.5);
    }
    render.style_control::<S>(bar, &key)
}

fn step_values(
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
) -> (f64, f64, f64) {
    let delta = step.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0);
    let safe_min = min.filter(|v| v.is_finite());
    let safe_max = max.filter(|v| v.is_finite());
    let safe_value = finite_f64_or(value, safe_min.unwrap_or(0.0));
    let clamp_bound = |v: f64| -> f64 {
        let v = safe_min.map_or(v, |lo| v.max(lo));
        safe_max.map_or(v, |hi| v.min(hi))
    };
    let clamped_value = clamp_bound(safe_value);
    let dec_val = clamp_bound(clamped_value - delta);
    let inc_val = clamp_bound(clamped_value + delta);

    (clamped_value, dec_val, inc_val)
}

struct StepButtons<'a> {
    ctx: &'a RenderViewCtx<'a>,
    key: &'a str,
    disabled: bool,
    action: Option<&'a ActionRef>,
}

impl StepButtons<'_> {
    fn button<S: LuauHostTarget>(&self, suffix: &str, label: &str, value: f64) -> El {
        let Self {
            ctx,
            key,
            disabled,
            action,
        } = *self;
        let look = ctx.look;

        let mut button = el()
            .key(format!("{key}-{suffix}"))
            .size(26.0, 26.0)
            .center()
            .radius(look.round(5.0))
            .fill(look.fill.muted)
            .hover_fill(look.kit.c.hover)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .child(
                text(label)
                    .font(look.kit.ty.ui_compact)
                    .color(look.text_base),
            );

        if !disabled && let Some(action) = action.cloned() {
            let sink = Arc::clone(&ctx.action_sink);
            let ext_id = ctx.ext_id.clone();
            button = button.on_press(move |_s: &mut S| {
                let payload = merge_event_payload(action.payload.as_ref(), json!({"value":value}));
                sink.dispatch_action(&ext_id, &action.handler, payload);
            });
        }
        button
    }
}
