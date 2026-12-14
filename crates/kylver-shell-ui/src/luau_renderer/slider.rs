//! Slider display and drag-phase action dispatch.

use kylver_kit::panel_ui::{PanelSliderSpec, panel_slider_styled_with_phase};
use kylver_luau::{ActionRef, ViewNode};
use rune::{El, Phase, Tx};
use serde_json::{Value, json};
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
    let label = label.as_deref();
    let unit = unit.as_deref();
    let disabled = *disabled;

    let look = ctx.look;
    let key = render.key();

    let range = SliderRange::new(*min, *max, *step);
    let clamped_val = finite_f64_clamped(*value, range.lo, range.lo, range.hi);
    let norm = range.fraction(clamped_val);

    let show_header = label.is_some_and(|l| !l.is_empty()) || unit.is_some_and(|u| !u.is_empty());
    let val_label = format_slider_value(clamped_val, unit);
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
            value: norm,
            value_label: show_header.then_some(val_label.as_str()),
            track_width,
            ticks: ticks.len(),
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
        slider_el = slider_el.opacity(0.5);
    }

    render.style_control::<S>(slider_el, &key)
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
        let hi = if max.is_finite() && max > lo {
            max
        } else {
            lo + 1.0
        };
        let span = hi - lo;

        Self { lo, hi, span, step }
    }

    fn fraction(&self, value: f64) -> f32 {
        finite_clamped(((value - self.lo) / self.span) as f32, 0.0, 0.0, 1.0)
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

/// Snaps `value` to `[min, max]` and optional `step` increment.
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
