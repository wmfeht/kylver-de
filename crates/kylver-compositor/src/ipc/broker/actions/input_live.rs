// SPDX-License-Identifier: MIT

use kylver_protocol::automation::ErrorCode;
use kylver_protocol::automation::command::{KeyAction, Modifier};
use kylver_protocol::ipc::broker::live::{LiveInputEvent, LivePointerButton};
use smithay::backend::input::{Axis, AxisSource, ButtonState};
use smithay::input::pointer::AxisFrame;
use smithay::utils::Point;

use super::input::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, HitPoint, InputCtx, deliver_key_event, deliver_text_event,
    dispatch_pointer_event, hit_test_logical_point, send_pointer_button, send_pointer_motion,
    verify_common_precondition, window_geometry,
};
use super::{ActionError, ActionReply, ActionResult};

const fn pointer_button_code(button: LivePointerButton) -> u32 {
    match button {
        LivePointerButton::Primary => BTN_LEFT,
        LivePointerButton::Secondary => BTN_RIGHT,
        LivePointerButton::Middle => BTN_MIDDLE,
    }
}

fn parse_modifiers(mods: &[String]) -> Result<Vec<Modifier>, ActionError> {
    let mut parsed = Vec::with_capacity(mods.len());
    for raw in mods {
        let modifier = match raw.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Modifier::Ctrl,
            "shift" => Modifier::Shift,
            "alt" | "mod1" => Modifier::Alt,
            "super" | "meta" | "logo" | "mod4" => Modifier::Super,
            other => {
                return Err(ActionError::new(
                    ErrorCode::InvalidArgument,
                    format!("unknown modifier `{other}`"),
                ));
            }
        };
        if !parsed.contains(&modifier) {
            parsed.push(modifier);
        }
    }
    Ok(parsed)
}

fn hit_test_live_point(ctx: &InputCtx<'_>, x: f64, y: f64) -> Result<HitPoint, ActionError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "pointer coordinates must be finite",
        ));
    }
    let geom = window_geometry(ctx.state, ctx.grant.window)?;
    hit_test_logical_point(ctx.state, ctx.grant.window, &geom, Point::from((x, y)))
}

struct PointerScroll {
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
}

struct PointerClick {
    x: f64,
    y: f64,
    button: LivePointerButton,
    count: u8,
}

fn deliver_pointer_scroll(
    ctx: &mut InputCtx<'_>,
    scroll: PointerScroll,
) -> Result<(), ActionError> {
    let PointerScroll { x, y, dx, dy } = scroll;
    if !dx.is_finite() || !dy.is_finite() {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "scroll deltas must be finite",
        ));
    }
    let hit = hit_test_live_point(ctx, x, y)?;
    send_pointer_motion(ctx, hit);
    let time_ms = ctx.state.elapsed_ms();
    let mut frame = AxisFrame::new(time_ms).source(AxisSource::Continuous);
    if dx != 0.0 {
        frame = frame.value(Axis::Horizontal, dx);
    }
    if dy != 0.0 {
        frame = frame.value(Axis::Vertical, dy);
    }
    dispatch_pointer_event(ctx.state, time_ms, |pointer, state, _, _| {
        pointer.axis(state, frame);
    });
    Ok(())
}

fn deliver_pointer_click(ctx: &mut InputCtx<'_>, click: PointerClick) -> Result<(), ActionError> {
    let PointerClick {
        x,
        y,
        button,
        count,
    } = click;
    if count == 0 || count > 3 {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "pointer click count must be between 1 and 3",
        ));
    }
    let hit = hit_test_live_point(ctx, x, y)?;
    let code = pointer_button_code(button);
    send_pointer_motion(ctx, hit);
    for _ in 0..count {
        verify_common_precondition(ctx)?;
        send_pointer_button(ctx, code, ButtonState::Pressed);
        send_pointer_button(ctx, code, ButtonState::Released);
    }
    Ok(())
}

fn deliver_pointer_drag(
    ctx: &mut InputCtx<'_>,
    from: [f64; 2],
    to: [f64; 2],
    button: LivePointerButton,
) -> Result<(), ActionError> {
    if from == to {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "pointer drag start and end must differ",
        ));
    }
    let start_hit = hit_test_live_point(ctx, from[0], from[1])?;
    let _ = hit_test_live_point(ctx, to[0], to[1])?;
    let code = pointer_button_code(button);
    send_pointer_motion(ctx, start_hit);
    send_pointer_button(ctx, code, ButtonState::Pressed);

    let mid = [f64::midpoint(from[0], to[0]), f64::midpoint(from[1], to[1])];
    for pt in [mid, to] {
        verify_common_precondition(ctx)?;
        let hit = hit_test_live_point(ctx, pt[0], pt[1])?;
        send_pointer_motion(ctx, hit);
    }
    send_pointer_button(ctx, code, ButtonState::Released);
    Ok(())
}

fn deliver_live_key(
    ctx: &mut InputCtx<'_>,
    key: &str,
    mods: &[String],
    action: KeyAction,
) -> Result<(), ActionError> {
    let parsed_mods = parse_modifiers(mods)?;
    deliver_key_event(ctx, key, &parsed_mods, Some(action))
}

fn dispatch_live_event(ctx: &mut InputCtx<'_>, event: LiveInputEvent) -> Result<(), ActionError> {
    if matches!(event, LiveInputEvent::ReleaseAll) {
        ctx.tracker.release_all(ctx.state);
        return Ok(());
    }
    verify_common_precondition(ctx)?;
    match event {
        LiveInputEvent::Text { text } => deliver_text_event(ctx, &text),
        LiveInputEvent::Key { key, mods } => deliver_live_key(ctx, &key, &mods, KeyAction::Press),
        LiveInputEvent::KeyDown { key, mods } => {
            deliver_live_key(ctx, &key, &mods, KeyAction::Down)
        }
        LiveInputEvent::KeyUp { key, mods } => deliver_live_key(ctx, &key, &mods, KeyAction::Up),
        LiveInputEvent::PointerMove { x, y } => {
            let hit = hit_test_live_point(ctx, x, y)?;
            send_pointer_motion(ctx, hit);
            Ok(())
        }
        LiveInputEvent::PointerClick {
            x,
            y,
            button,
            count,
        } => deliver_pointer_click(
            ctx,
            PointerClick {
                x,
                y,
                button,
                count,
            },
        ),
        LiveInputEvent::PointerScroll { x, y, dx, dy } => {
            deliver_pointer_scroll(ctx, PointerScroll { x, y, dx, dy })
        }
        LiveInputEvent::PointerDrag { from, to, button } => {
            deliver_pointer_drag(ctx, from, to, button)
        }
        LiveInputEvent::PointerDown { x, y, button } => {
            let hit = hit_test_live_point(ctx, x, y)?;
            send_pointer_motion(ctx, hit);
            send_pointer_button(ctx, pointer_button_code(button), ButtonState::Pressed);
            Ok(())
        }
        LiveInputEvent::PointerUp { x, y, button } => {
            let hit = hit_test_live_point(ctx, x, y)?;
            send_pointer_motion(ctx, hit);
            send_pointer_button(ctx, pointer_button_code(button), ButtonState::Released);
            Ok(())
        }
        LiveInputEvent::ReleaseAll => Ok(()),
    }
}

pub(in crate::ipc::broker) fn execute_live_input_perform(
    ctx: &mut InputCtx<'_>,
    events: Vec<LiveInputEvent>,
) -> ActionResult {
    if events.is_empty() {
        return Err(ActionError::new(
            ErrorCode::InvalidArgument,
            "events must not be empty",
        ));
    }
    let mut delivered = 0_usize;
    for event in events {
        dispatch_live_event(ctx, event)?;
        delivered += 1;
    }
    let mut reply = ActionReply::from_state(ctx.state);
    reply.window_id = Some(ctx.grant.window.0);
    reply.delivered_events = delivered;
    Ok(reply)
}
