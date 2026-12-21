// SPDX-License-Identifier: MIT

//! Input and layout event bindings and their Luau payloads.

use kylver_luau::{ActionBinding, ActionRef};
use rune::el::PointerPress;
use rune::{Cursor, Drag, El, Key, KeyEvent, Phase, Tx, WheelEvent};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::{LuauHostTarget, RenderViewCtx, finite_or, tooltip::attach_hover_and_tooltip};

/// Control press handlers own the action and dispatch target across view rebuilds.
pub(super) struct ControlPress {
    action: Option<ActionRef>,
    sink: Arc<dyn super::LuauActionSink>,
    ext_id: String,
}

impl ControlPress {
    pub(super) fn new(render: super::NodeRenderCtx<'_>) -> Self {
        Self {
            action: render.props.events.on_press.clone(),
            sink: Arc::clone(&render.ctx.action_sink),
            ext_id: render.ctx.ext_id.clone(),
        }
    }

    pub(super) fn dispatch(&self) {
        if let Some(action) = &self.action {
            self.sink.dispatch_action(
                &self.ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        }
    }

    pub(super) fn attach<S: LuauHostTarget>(self, node: El, disabled: bool) -> El {
        if disabled || self.action.is_none() {
            return node;
        }
        node.on_press(move |_s: &mut S| self.dispatch())
    }
}

/// Default pixel threshold per discrete wheel step in [`WheelAccumulator`].
///
/// A single standard Wayland mouse wheel detent delivers `15.0` logical pixels (`v120 = 120`),
/// so `12.0` ensures every single click emits one immediate step while keeping high-resolution
/// touchpads responsive without over-stepping.
pub const DEFAULT_WHEEL_STEP_PX: f32 = 12.0;

/// Accumulates smooth touchpad/wheel pixel deltas into discrete integer ticks for Luau
/// `on_wheel` handlers.
#[derive(Clone, Debug)]
pub struct WheelAccumulator {
    accum_x: f32,
    accum_y: f32,
    step_px: f32,
}

impl Default for WheelAccumulator {
    fn default() -> Self {
        Self::new(DEFAULT_WHEEL_STEP_PX)
    }
}

impl WheelAccumulator {
    /// Creates a new [`WheelAccumulator`] emitting one step per `step_px` logical pixels.
    #[must_use]
    pub fn new(step_px: f32) -> Self {
        Self {
            accum_x: 0.0,
            accum_y: 0.0,
            step_px: if step_px.is_finite() && step_px > 0.5 {
                step_px
            } else {
                DEFAULT_WHEEL_STEP_PX
            },
        }
    }

    /// Feeds `(dx, dy)` pixel deltas and returns `(steps_x, steps_y)` discrete ticks.
    pub fn accumulate(&mut self, dx: f32, dy: f32) -> (i32, i32) {
        if dx.is_finite() {
            self.accum_x += dx;
        }
        if dy.is_finite() {
            self.accum_y += dy;
        }
        let sx = (self.accum_x / self.step_px).trunc() as i32;
        let sy = (self.accum_y / self.step_px).trunc() as i32;
        self.accum_x -= sx as f32 * self.step_px;
        self.accum_y -= sy as f32 * self.step_px;
        (sx, sy)
    }

    pub fn accumulate_event(&mut self, ev: &WheelEvent) -> (i32, i32) {
        if ev.ticks.is_some() || ev.ticks_x.is_some() {
            let (tx, ty) = if ev.unrouted_dy.is_some() {
                (finite_or(ev.ticks.unwrap_or(0.0), 0.0), 0.0)
            } else {
                (
                    finite_or(ev.ticks_x.unwrap_or(0.0), 0.0),
                    finite_or(ev.ticks.unwrap_or(0.0), 0.0),
                )
            };
            return self.accumulate(tx * self.step_px, ty * self.step_px);
        }
        self.accumulate(finite_or(ev.dx, 0.0), finite_or(ev.dy, 0.0))
    }

    /// Resets any fractional remainder back to zero.
    pub const fn reset(&mut self) {
        self.accum_x = 0.0;
        self.accum_y = 0.0;
    }
}

/// Fractional wheel motion for one surface, keyed by the rendered element identity.
#[derive(Default)]
pub struct WheelState {
    slots: Mutex<HashMap<String, WheelSlot>>,
}

#[derive(Default)]
struct WheelSlot {
    accumulator: Arc<Mutex<WheelAccumulator>>,
    mounted: bool,
}

impl WheelState {
    /// Forget motion from a dismissed modal even if the next one reuses the same keys.
    pub(crate) fn clear(&self) {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn bind(&self, key: &str) -> Arc<Mutex<WheelAccumulator>> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = slots.entry(key.to_owned()).or_default();
        slot.mounted = true;
        Arc::clone(&slot.accumulator)
    }

    /// Drop remainders for handlers that disappeared, including previous modal generations.
    pub fn finish_frame(&self) {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, slot| std::mem::take(&mut slot.mounted));
    }
}

pub(super) fn apply_events<S: LuauHostTarget>(
    mut node_el: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
    node_owner_key: &str,
) -> El {
    node_el = pointer_target(node_el, events);
    node_el = attach_presses::<S>(node_el, events, ctx);
    node_el = attach_wheel::<S>(node_el, events, ctx, node_owner_key);

    node_el = attach_hover_and_tooltip::<S>(node_el, events, ctx, node_owner_key);

    node_el = attach_collapsed::<S>(node_el, events, ctx);

    if let Some(action) = events.on_drag.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_drag(move |_s: &mut S, drag: &mut Drag, _tx: &mut Tx| {
            let phase = match drag.phase {
                Phase::Down => "down",
                Phase::Move => "move",
                Phase::Up => "up",
            };
            let payload = merge_event_payload(
                action.payload.as_ref(),
                json!({
                    "x": finite_or(drag.x, 0.0),
                    "y": finite_or(drag.y, 0.0),
                    "w": finite_or(drag.w, 0.0),
                    "h": finite_or(drag.h, 0.0),
                    "dx": finite_or(drag.dx, 0.0),
                    "dy": finite_or(drag.dy, 0.0),
                    "phase": phase,
                    "cancelled": drag.cancelled(),
                }),
            );
            sink.dispatch_action(&ext_id, &action.handler, payload);
        });
    }

    if let Some(action) = events.on_key.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_key(move |_s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            let payload = merge_event_payload(action.payload.as_ref(), key_event_to_json(ev));
            sink.dispatch_action(&ext_id, &action.handler, payload);
            true
        });
    }

    node_el
}

pub(super) fn attach_collapsed<S: LuauHostTarget>(
    node: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
) -> El {
    let Some(action) = events.on_collapsed.as_deref().cloned() else {
        return node;
    };
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();
    // Unlike on_layout, this reports after the geometry spring has come to rest.
    node.on_drawn_layout_tx(move |_: &mut S, [_, _, w, h], tx| {
        if w == 0.0 || h == 0.0 {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        } else {
            tx.live_only();
        }
    })
}

pub(super) fn has_press_action(events: &ActionBinding) -> bool {
    events.on_press.is_some()
        || events.on_secondary_press.is_some()
        || events.on_middle_press.is_some()
        || events.on_double_press.is_some()
}

fn pointer_target(mut node_el: El, events: &ActionBinding) -> El {
    if events.hit_region {
        node_el = node_el.hit();
    }
    if has_press_action(events) {
        node_el = node_el.cursor(Cursor::Pointer);
    }

    node_el
}

fn attach_presses<S: LuauHostTarget>(
    mut node_el: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
) -> El {
    if let Some(action) = events.on_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_press(move |_s: &mut S| {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        });
    }

    if let Some(action) = events.on_secondary_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el =
            node_el.on_secondary_press(move |_s: &mut S, press: PointerPress, _tx: &mut Tx| {
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({ "x": press.x, "y": press.y }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            });
    }

    if let Some(action) = events.on_middle_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_middle_press(move |_s: &mut S, _tx: &mut Tx| {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        });
    }

    if let Some(action) = events.on_double_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_double_press(move |_s: &mut S| {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        });
    }

    node_el
}

fn attach_wheel<S: LuauHostTarget>(
    mut node_el: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
    key: &str,
) -> El {
    if let Some(action) = events.on_wheel.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        let acc = ctx
            .wheel_state
            .map(|state| state.bind(key))
            .unwrap_or_default();
        node_el = node_el.on_wheel(move |_s: &mut S, ev: WheelEvent, _tx: &mut Tx| -> bool {
            let dx = finite_or(ev.dx, 0.0);
            let dy = finite_or(ev.dy, 0.0);
            let (sx, sy) = acc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .accumulate_event(&ev);
            if sx != 0 || sy != 0 {
                let direction = wheel_direction(sx, sy);

                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({
                        "dx": dx,
                        "dy": dy,
                        "delta_x": dx,
                        "delta_y": dy,
                        "steps_x": sx,
                        "steps_y": sy,
                        "step_x": sx,
                        "step_y": sy,
                        "direction": direction,
                    }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
            true
        });
    }

    node_el
}

fn wheel_direction(sx: i32, sy: i32) -> &'static str {
    if sy > 0 {
        "up"
    } else if sy < 0 {
        "down"
    } else if sx > 0 {
        "right"
    } else {
        "left"
    }
}

/// Merges a static [`kylver_luau::ActionRef::payload`] with dynamic runtime event fields (runtime keys override
/// colliding keys when both are JSON objects).
#[must_use]
pub fn merge_event_payload(base: Option<&Value>, event: Value) -> Value {
    match (base, event) {
        (Some(Value::Object(base_map)), Value::Object(ev_map)) => {
            let mut merged = base_map.clone();
            for (k, v) in ev_map {
                merged.insert(k, v);
            }
            Value::Object(merged)
        }
        (_, ev) => ev,
    }
}

/// Converts a [`rune::KeyEvent`] into a human-readable key name string for Luau key handlers.
#[must_use]
pub fn describe_key(ev: &KeyEvent) -> String {
    match &ev.key {
        Key::Escape => "Escape".to_owned(),
        Key::Enter => "Enter".to_owned(),
        Key::Tab => "Tab".to_owned(),
        Key::Backspace => "Backspace".to_owned(),
        Key::Delete => "Delete".to_owned(),
        Key::Up => "ArrowUp".to_owned(),
        Key::Down => "ArrowDown".to_owned(),
        Key::Left => "ArrowLeft".to_owned(),
        Key::Right => "ArrowRight".to_owned(),
        Key::Home => "Home".to_owned(),
        Key::End => "End".to_owned(),
        Key::PageUp => "PageUp".to_owned(),
        Key::PageDown => "PageDown".to_owned(),
        Key::Text(s) if s == " " => "Space".to_owned(),
        Key::Text(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

/// Serializes a [`rune::KeyEvent`] into the JSON payload expected by Luau `on_key` / `on_modal_key`.
#[must_use]
pub fn key_event_to_json(ev: &KeyEvent) -> Value {
    key_event_to_json_with_repeat(ev, false)
}

/// Serializes a [`rune::KeyEvent`] plus explicit `repeat` flag into JSON.
#[must_use]
pub fn key_event_to_json_with_repeat(ev: &KeyEvent, repeat: bool) -> Value {
    let text_val = match &ev.key {
        Key::Text(s) => Some(s.as_str()),
        _ => None,
    };
    json!({
        "key": describe_key(ev),
        "text": text_val,
        "shift": ev.mods.shift,
        "ctrl": ev.mods.ctrl,
        "alt": ev.mods.alt,
        "super": ev.mods.cmd,
        "repeat": repeat,
    })
}
