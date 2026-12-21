// SPDX-License-Identifier: MIT

use rune::{GesturePhase, Mods, WheelEvent};
use wayland_client::protocol::wl_pointer::{self, AxisSource};

// Matches Rune's Linux `LINE_POINTS` and Chromium's `kWheelDelta` per discrete wheel detent.
pub const WHEEL_DETENT_POINTS: f32 = 120.0;
// Libinput / Wayland standard wheel angle per detent when neither `value120` nor `discrete` arrives.
const WHEEL_AXIS_ANGLE_DEG: f64 = 15.0;
const CLEAN_AXIS_LIMIT: f64 = 1e6;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct AxisSlot {
    absolute: f64,
    discrete: i32,
    value120: i32,
    stop: bool,
}

impl AxisSlot {
    fn has_motion(self) -> bool {
        self.value120 != 0 || self.discrete != 0 || self.absolute != 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PendingAxisFrame {
    horizontal: AxisSlot,
    vertical: AxisSlot,
    source: Option<AxisSource>,
}

impl PendingAxisFrame {
    fn slot_mut(&mut self, axis: wl_pointer::Axis) -> Option<&mut AxisSlot> {
        match axis {
            wl_pointer::Axis::HorizontalScroll => Some(&mut self.horizontal),
            wl_pointer::Axis::VerticalScroll => Some(&mut self.vertical),
            _ => None,
        }
    }
}

struct ResolvedDeltas {
    dx: f32,
    dy: f32,
    ticks_x: Option<f32>,
    ticks_y: Option<f32>,
    precise: bool,
    notch: bool,
    phased_capable: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerAxisState {
    pending: Option<PendingAxisFrame>,
    active_gesture: bool,
}

impl PointerAxisState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: None,
            active_gesture: false,
        }
    }

    pub fn reset(&mut self) {
        self.pending = None;
        self.active_gesture = false;
    }

    pub fn on_axis(&mut self, axis: wl_pointer::Axis, value: f64) {
        let clean = sanitize_wire_f64(value);
        if let Some(slot) = self.pending_mut().slot_mut(axis) {
            slot.absolute += clean;
        }
    }

    pub fn on_axis_source(&mut self, source: AxisSource) {
        self.pending_mut().source = Some(source);
    }

    pub fn on_axis_discrete(&mut self, axis: wl_pointer::Axis, discrete: i32) {
        if let Some(slot) = self.pending_mut().slot_mut(axis) {
            slot.discrete = slot.discrete.saturating_add(discrete);
        }
    }

    pub fn on_axis_value120(&mut self, axis: wl_pointer::Axis, value120: i32) {
        if let Some(slot) = self.pending_mut().slot_mut(axis) {
            slot.value120 = slot.value120.saturating_add(value120);
        }
    }

    pub fn on_axis_stop(&mut self, axis: wl_pointer::Axis) {
        if let Some(slot) = self.pending_mut().slot_mut(axis) {
            slot.stop = true;
        }
    }

    pub fn flush(&mut self, x: f32, y: f32, mods: Mods, framed: bool) -> Option<WheelEvent> {
        let frame = self.pending.take()?;
        let all_stopped = all_moving_stopped(frame);
        let resolved = resolve_frame_deltas(frame);
        let moved = resolved.dx != 0.0 || resolved.dy != 0.0;

        if !moved && (!all_stopped || !self.active_gesture) {
            if all_stopped {
                self.active_gesture = false;
            }
            return None;
        }

        let phased = framed && resolved.phased_capable;
        let phase = next_gesture_phase(&mut self.active_gesture, phased, all_stopped);
        let (dx, dy, unrouted_dy) = apply_shift_routing(resolved.dx, resolved.dy, mods, phased);

        Some(
            WheelEvent::new(dx, dy)
                .at(x, y)
                .mods(mods)
                .phase(phase)
                .precise(resolved.precise)
                .notch(resolved.notch)
                .ticks(resolved.ticks_y.map(clean_zero))
                .ticks_x(resolved.ticks_x.map(clean_zero))
                .unrouted_dy(unrouted_dy),
        )
    }

    fn pending_mut(&mut self) -> &mut PendingAxisFrame {
        self.pending.get_or_insert_with(PendingAxisFrame::default)
    }
}

fn sanitize_wire_f64(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(-CLEAN_AXIS_LIMIT, CLEAN_AXIS_LIMIT)
    } else {
        0.0
    }
}

fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn value120_to_ticks(value120: i32) -> f32 {
    if value120 == 0 {
        0.0
    } else if value120 % 120 == 0 {
        -(i64::from(value120) / 120) as f32
    } else {
        -(f64::from(value120) / 120.0) as f32
    }
}

fn all_moving_stopped(frame: PendingAxisFrame) -> bool {
    let (h, v) = (frame.horizontal, frame.vertical);
    let any_stop = h.stop || v.stop;
    any_stop && (!h.has_motion() || h.stop) && (!v.has_motion() || v.stop)
}

fn resolve_frame_deltas(frame: PendingAxisFrame) -> ResolvedDeltas {
    let (h, v) = (frame.horizontal, frame.vertical);
    // Prefer `axis_value120` (v8+), then `axis_discrete` (v5..=v7), never double-counting `axis`.
    if h.value120 != 0 || v.value120 != 0 {
        let tx = value120_to_ticks(h.value120);
        let ty = value120_to_ticks(v.value120);
        return ResolvedDeltas {
            dx: tx * WHEEL_DETENT_POINTS,
            dy: ty * WHEEL_DETENT_POINTS,
            ticks_x: Some(tx),
            ticks_y: Some(ty),
            precise: false,
            notch: h.value120 % 120 == 0 && v.value120 % 120 == 0,
            phased_capable: false,
        };
    }

    if h.discrete != 0 || v.discrete != 0 {
        let tx = -i64::from(h.discrete) as f32;
        let ty = -i64::from(v.discrete) as f32;
        return ResolvedDeltas {
            dx: tx * WHEEL_DETENT_POINTS,
            dy: ty * WHEEL_DETENT_POINTS,
            ticks_x: Some(tx),
            ticks_y: Some(ty),
            precise: false,
            notch: true,
            phased_capable: false,
        };
    }

    if matches!(
        frame.source,
        Some(AxisSource::Wheel | AxisSource::WheelTilt)
    ) {
        let tx = -(h.absolute / WHEEL_AXIS_ANGLE_DEG) as f32;
        let ty = -(v.absolute / WHEEL_AXIS_ANGLE_DEG) as f32;
        let whole_x = h.absolute == 0.0 || tx.fract() == 0.0;
        let whole_y = v.absolute == 0.0 || ty.fract() == 0.0;
        return ResolvedDeltas {
            dx: tx * WHEEL_DETENT_POINTS,
            dy: ty * WHEEL_DETENT_POINTS,
            ticks_x: Some(tx),
            ticks_y: Some(ty),
            precise: false,
            notch: whole_x && whole_y,
            phased_capable: false,
        };
    }

    ResolvedDeltas {
        dx: -h.absolute as f32,
        dy: -v.absolute as f32,
        ticks_x: None,
        ticks_y: None,
        precise: true,
        notch: false,
        phased_capable: true,
    }
}

fn next_gesture_phase(active: &mut bool, phased: bool, all_stopped: bool) -> GesturePhase {
    if all_stopped {
        *active = false;
        GesturePhase::Ended
    } else if !phased {
        *active = false;
        GesturePhase::Moved
    } else if *active {
        GesturePhase::Moved
    } else {
        *active = true;
        GesturePhase::Began
    }
}

fn apply_shift_routing(
    raw_dx: f32,
    raw_dy: f32,
    mods: Mods,
    phased: bool,
) -> (f32, f32, Option<f32>) {
    let shift_turn = mods.shift && !mods.ctrl && raw_dx == 0.0 && !phased;
    if shift_turn {
        let d = clean_zero(raw_dy);
        (d, 0.0, (d != 0.0).then_some(d))
    } else {
        (clean_zero(raw_dx), clean_zero(raw_dy), None)
    }
}
