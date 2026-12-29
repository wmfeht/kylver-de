// SPDX-License-Identifier: MIT

use kylver_kit::panel_ui::{PanelSliderSpec, panel_slider_styled_with_phase};
use kylver_kit::slider_snap::SliderSnapPoint;
use kylver_luau::{ActionBinding, ActionRef, SliderTick, ViewNode};
use rune::{El, Phase, Tx};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::sync::Arc;

use super::{
    LuauHostTarget, NodeRenderCtx, finite_clamped, finite_f64_clamped, finite_f64_or,
    merge_event_payload,
};

pub(super) fn slider<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::Slider {
        label,
        min,
        max,
        step,
        value,
        unit,
        ticks,
        muted,
        disabled,
        on_change,
        on_commit,
        ..
    } = node
    else {
        unreachable!("Slider node")
    };
    let ctx = render.ctx;
    let props = render.props;
    let label = label.as_deref().filter(|s| !s.trim().is_empty());
    let name = slider_name(label, &props.events);
    let unit = unit.as_deref();
    let disabled = *disabled || (on_change.is_none() && on_commit.is_none());

    let look = ctx.look;
    let key = render.key();

    let range = SliderRange::new(*min, *max, *step);
    let clamped_val = finite_f64_clamped(*value, range.lo, range.lo, range.hi);
    let raw_ticks = ticks;
    let ticks = range.ticks(raw_ticks);
    let snap_points = range.snap_points(raw_ticks);

    let show_header = label.is_some() || unit.is_some_and(|u| !u.is_empty());
    let val_label = show_header.then(|| format_slider_value(clamped_val, unit));
    let track_width = finite_clamped(props.style.width.unwrap_or(220.0), 220.0, 80.0, 2000.0);

    let actions = SliderActions {
        change: on_change.clone(),
        commit: on_commit.clone(),
        sink: Arc::clone(&ctx.action_sink),
        ext_id: ctx.ext_id.clone(),
    };

    let mut slider_el = panel_slider_styled_with_phase::<S>(
        PanelSliderSpec {
            key: &key,
            label: label.unwrap_or(""),
            a11y_label: &name,
            value: clamped_val,
            min: range.lo,
            max: range.hi,
            step: range.step,
            value_label: val_label.as_deref(),
            track_width,
            ticks: &ticks,
            snap_points: &snap_points,
            muted: *muted,
        },
        look,
        ctx.panel_style,
        move |_s: &mut S, frac: f32, phase: Phase, _tx: &mut Tx| {
            if disabled {
                return;
            }

            actions.dispatch(range.event(frac, phase), phase);
        },
    );
    if disabled {
        slider_el = slider_el.disabled(true).opacity(0.5);
    }

    render.style_control::<S>(slider_el, &key)
}

fn slider_name<'a>(label: Option<&'a str>, events: &'a ActionBinding) -> Cow<'a, str> {
    let tooltip = events.tooltip.as_deref().filter(|s| !s.trim().is_empty());
    if let Some(name) = events
        .a11y_label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(label)
        .or(tooltip)
    {
        return Cow::Borrowed(name);
    }
    let key = events.key.as_deref().unwrap_or_default();
    let name = key.replace(['-', '_', ':'], " ").replace(" slider", "");
    if name.trim().is_empty() {
        Cow::Borrowed("Slider")
    } else {
        Cow::Owned(name)
    }
}

struct SliderRange {
    lo: f64,
    hi: f64,
    span: f64,
    step: Option<f64>,
}

impl SliderRange {
    fn new(min: f64, max: f64, step: Option<f64>) -> Self {
        let lo = if min.is_finite() { min } else { 0.0 };
        let hi = if max.is_finite() && max >= lo {
            max
        } else {
            lo + 1.0
        };
        let span = hi - lo;
        let step = step.filter(|s| s.is_finite() && *s > 0.0);

        Self { lo, hi, span, step }
    }

    fn ticks<'a>(&self, ticks: &'a [SliderTick]) -> Vec<(f64, Option<&'a str>)> {
        let mut positions: Vec<_> = ticks
            .iter()
            .filter(|tick| (self.lo..=self.hi).contains(&tick.value))
            .map(|tick| (tick.value, tick.label.as_deref()))
            .collect();
        positions.sort_by(|a, b| a.0.total_cmp(&b.0));
        positions
    }

    fn snap_points(&self, ticks: &[SliderTick]) -> Vec<SliderSnapPoint> {
        ticks
            .iter()
            .filter(|tick| {
                tick.snap && tick.value.is_finite() && (self.lo..=self.hi).contains(&tick.value)
            })
            .map(|tick| SliderSnapPoint {
                value: tick.value,
                threshold: tick.snap_threshold,
            })
            .collect()
    }

    fn event(&self, frac: f32, phase: Phase) -> Value {
        let Self { lo, hi, span, step } = *self;

        let safe_frac = finite_clamped(frac, 0.0, 0.0, 1.0);
        let raw = lo + f64::from(safe_frac) * span;
        let snapped = snap_slider_value(raw, lo, hi, step);
        json!({
            "value": snapped,
            "fraction": safe_frac,
            "phase": match phase {
                Phase::Down => "down",
                Phase::Move => "move",
                Phase::Up => "up",
            },
        })
    }
}

struct SliderActions {
    change: Option<ActionRef>,
    commit: Option<ActionRef>,
    sink: Arc<dyn super::LuauActionSink>,
    ext_id: String,
}

impl SliderActions {
    fn dispatch(&self, event_val: Value, phase: Phase) {
        if let Some(action) = &self.change {
            let payload = merge_event_payload(action.payload.as_ref(), event_val.clone());
            self.sink
                .dispatch_action(&self.ext_id, &action.handler, payload);
        }
        if phase == Phase::Up
            && let Some(action) = &self.commit
        {
            let payload = merge_event_payload(action.payload.as_ref(), event_val);
            self.sink
                .dispatch_action(&self.ext_id, &action.handler, payload);
        }
    }
}

pub(super) fn format_slider_value(value: f64, unit: Option<&str>) -> String {
    let num = if (value - value.round()).abs() < 0.005 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.1}")
    };
    match unit {
        Some(u) if !u.is_empty() => format!("{num}{u}"),
        _ => num,
    }
}

#[must_use]
pub fn snap_slider_value(value: f64, min: f64, max: f64, step: Option<f64>) -> f64 {
    let lo = finite_f64_or(min, 0.0);
    let hi = if max.is_finite() && max >= lo {
        max
    } else {
        lo
    };
    let clamped = finite_f64_clamped(value, lo, lo, hi);
    if let Some(st) = step.filter(|s| s.is_finite() && *s > 0.0) {
        let steps = ((clamped - lo) / st).round();
        (lo + steps * st).clamp(lo, hi)
    } else {
        clamped
    }
}
