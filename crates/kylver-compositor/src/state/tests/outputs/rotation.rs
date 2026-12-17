// SPDX-License-Identifier: MIT

use super::*;
use smithay::backend::input::{
    DeviceCapability, PointerMotionAbsoluteEvent, TabletToolAxisEvent, TouchDownEvent,
    TouchMotionEvent, UnusedEvent,
};

#[test]
fn map_normalized_point_to_output_handles_all_eight_transforms_and_non_origin_offset() {
    // Asymmetric physical 1920x1080 panel with non-origin logical offset `(1920, -300)`.
    // On 90/270/Flipped90/Flipped270, logical size is swapped to `1080x1920`.
    let origin_x = 1920.0_f32;
    let origin_y = -300.0_f32;
    let samples = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (0.25, 0.75)];

    let cases: &[(Transform, f32, f32)] = &[
        (Transform::Normal, 1920.0, 1080.0),
        (Transform::_90, 1080.0, 1920.0),
        (Transform::_180, 1920.0, 1080.0),
        (Transform::_270, 1080.0, 1920.0),
        (Transform::Flipped, 1920.0, 1080.0),
        (Transform::Flipped90, 1080.0, 1920.0),
        (Transform::Flipped180, 1920.0, 1080.0),
        (Transform::Flipped270, 1080.0, 1920.0),
    ];

    for &(transform, lw, lh) in cases {
        let rect = Rect::new(origin_x, origin_y, lw, lh);
        let lw_f = f64::from(lw);
        let lh_f = f64::from(lh);

        for &(u, v) in &samples {
            let got = KylverState::map_normalized_point_to_output(u, v, rect, transform);
            let local_x = got.x - f64::from(origin_x);
            let local_y = got.y - f64::from(origin_y);

            // Expected local logical coordinates for each Wayland wl_output::Transform:
            let (exp_x, exp_y) = match transform {
                Transform::Normal => (u * lw_f, v * lh_f),
                Transform::_90 => ((1.0 - v) * lw_f, u * lh_f),
                Transform::_180 => ((1.0 - u) * lw_f, (1.0 - v) * lh_f),
                Transform::_270 => (v * lw_f, (1.0 - u) * lh_f),
                Transform::Flipped => ((1.0 - u) * lw_f, v * lh_f),
                Transform::Flipped90 => (v * lw_f, u * lh_f),
                Transform::Flipped180 => (u * lw_f, (1.0 - v) * lh_f),
                Transform::Flipped270 => ((1.0 - v) * lw_f, (1.0 - u) * lh_f),
            };

            assert!(
                (local_x - exp_x).abs() < 1e-9 && (local_y - exp_y).abs() < 1e-9,
                "transform {transform:?} at ({u}, {v}): got local ({local_x}, {local_y}), expected ({exp_x}, {exp_y})"
            );

            // Round-trip verification against the forward Logical -> Physical mapping used by
            // DRM/GPU/image-capture (`sx = local_x / lw`, `sy = local_y / lh`):
            let sx = local_x / lw_f;
            let sy = local_y / lh_f;
            let (rt_u, rt_v) = match transform {
                Transform::Normal => (sx, sy),
                Transform::_90 => (sy, 1.0 - sx),
                Transform::_180 => (1.0 - sx, 1.0 - sy),
                Transform::_270 => (1.0 - sy, sx),
                Transform::Flipped => (1.0 - sx, sy),
                Transform::Flipped90 => (sy, sx),
                Transform::Flipped180 => (sx, 1.0 - sy),
                Transform::Flipped270 => (1.0 - sy, 1.0 - sx),
            };
            assert!(
                (rt_u - u).abs() < 1e-9 && (rt_v - v).abs() < 1e-9,
                "forward round-trip mismatch for {transform:?}: ({u}, {v}) -> ({rt_u}, {rt_v})"
            );
        }
    }
}

struct RotatedInputBackend;
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RotatedDevice(&'static str);
impl Device for RotatedDevice {
    fn id(&self) -> String {
        self.0.to_owned()
    }
    fn name(&self) -> String {
        self.0.to_owned()
    }
    fn has_capability(&self, _: DeviceCapability) -> bool {
        true
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

#[derive(Clone, Debug)]
struct RotatedAbsEvent {
    dev: &'static str,
    x: f64,
    y: f64,
    time_us: u64,
}
impl Event<RotatedInputBackend> for RotatedAbsEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> RotatedDevice {
        RotatedDevice(self.dev)
    }
}
impl AbsolutePositionEvent<RotatedInputBackend> for RotatedAbsEvent {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
    fn x_transformed(&self, width: i32) -> f64 {
        self.x * f64::from(width)
    }
    fn y_transformed(&self, height: i32) -> f64 {
        self.y * f64::from(height)
    }
}
impl PointerMotionAbsoluteEvent<RotatedInputBackend> for RotatedAbsEvent {}
impl TouchEvent<RotatedInputBackend> for RotatedAbsEvent {
    fn slot(&self) -> TouchSlot {
        TouchSlot::from(Some(0))
    }
}
impl TouchDownEvent<RotatedInputBackend> for RotatedAbsEvent {}
impl TouchMotionEvent<RotatedInputBackend> for RotatedAbsEvent {}
impl TabletToolEvent<RotatedInputBackend> for RotatedAbsEvent {
    fn delta_x(&self) -> f64 {
        0.0
    }
    fn delta_y(&self) -> f64 {
        0.0
    }
    fn distance(&self) -> f64 {
        0.0
    }
    fn distance_has_changed(&self) -> bool {
        false
    }
    fn pressure(&self) -> f64 {
        0.0
    }
    fn pressure_has_changed(&self) -> bool {
        false
    }
    fn slider_position(&self) -> f64 {
        0.0
    }
    fn slider_has_changed(&self) -> bool {
        false
    }
    fn tilt_x(&self) -> f64 {
        0.0
    }
    fn tilt_x_has_changed(&self) -> bool {
        false
    }
    fn tilt_y(&self) -> f64 {
        0.0
    }
    fn tilt_y_has_changed(&self) -> bool {
        false
    }
    fn rotation(&self) -> f64 {
        0.0
    }
    fn rotation_has_changed(&self) -> bool {
        false
    }
    fn wheel_delta(&self) -> f64 {
        0.0
    }
    fn wheel_delta_discrete(&self) -> i32 {
        0
    }
    fn wheel_has_changed(&self) -> bool {
        false
    }
    fn tool(&self) -> TabletToolDescriptor {
        TabletToolDescriptor {
            tool_type: smithay::backend::input::TabletToolType::Pen,
            hardware_serial: 7,
            hardware_id_wacom: 0,
            capabilities: TabletToolCapabilities::empty(),
        }
    }
}
impl TabletToolAxisEvent<RotatedInputBackend> for RotatedAbsEvent {}
impl TabletToolProximityEvent<RotatedInputBackend> for RotatedAbsEvent {
    fn state(&self) -> ProximityState {
        ProximityState::In
    }
}
impl TabletToolTipEvent<RotatedInputBackend> for RotatedAbsEvent {
    fn tip_state(&self) -> TabletToolTipState {
        TabletToolTipState::Down
    }
}
impl InputBackend for RotatedInputBackend {
    type Device = RotatedDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = RotatedAbsEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = RotatedAbsEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = RotatedAbsEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = RotatedAbsEvent;
    type TabletToolProximityEvent = RotatedAbsEvent;
    type TabletToolTipEvent = RotatedAbsEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

fn add_rotated_outputs(state: &mut KylverState) -> OutputId {
    let _dp1_id = state.add_output(OutputSummary {
        name: "ROT-DP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 0,
        y: 0,
        transform: 0,
        ..OutputSummary::default()
    });
    // Secondary portrait output rotated 90° CCW (`transform = 1`) at non-origin `(1920, 100)`:
    // physical 1920x1080 -> logical 1080x1920.
    state.add_output(OutputSummary {
        name: "ROT-DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 100,
        transform: 1,
        ..OutputSummary::default()
    })
}

#[test]
fn touch_tablet_and_absolute_pointer_follow_rotated_mapped_output() {
    let (_display, mut state) = test_state("kylver-rotated-abs-input-test", Size::new(1920, 1080));
    let dp2_id = add_rotated_outputs(&mut state);
    let mapped_ctx = InputDeviceContext {
        mapped_output: Some("ROT-DP-2".to_owned()),
        ..InputDeviceContext::default()
    };
    let ev = RotatedAbsEvent {
        dev: "abs-dev",
        x: 0.25,
        y: 0.75,
        time_us: 10_000,
    };
    // For Rotate90 on 1080x1920 at (1920, 100):
    // local_x = (1 - 0.75) * 1080 = 270.0 -> global_x = 1920 + 270 = 2190.0
    // local_y = 0.25 * 1920 = 480.0       -> global_y = 100 + 480 = 580.0
    let mapped = state.map_absolute_event_to_logical(&ev, Some("ROT-DP-2"));
    assert!((mapped.x - 2190.0).abs() < 1e-6);
    assert!((mapped.y - 580.0).abs() < 1e-6);

    // TabletToolAxis routes through map_absolute_event_to_logical and updates pointer_location.
    state.handle_input_event_with_device_context::<RotatedInputBackend>(
        InputEvent::TabletToolAxis { event: ev.clone() },
        Some(&mapped_ctx),
    );
    assert!(
        (state.pointer_location.x - 2190.0).abs() < 1e-6
            && (state.pointer_location.y - 580.0).abs() < 1e-6,
        "TabletToolAxis on rotated ROT-DP-2 must land at (2190, 580), got {:?}",
        state.pointer_location
    );

    // PointerMotionAbsolute with mapped_output routes through map_absolute_event_to_logical.
    let ev_abs = RotatedAbsEvent {
        dev: "abs-ptr",
        x: 0.5,
        y: 0.25,
        time_us: 20_000,
    };
    // local_x = (1 - 0.25) * 1080 = 810.0 -> global_x = 1920 + 810 = 2730.0
    // local_y = 0.5 * 1920 = 960.0        -> global_y = 100 + 960 = 1060.0
    state.handle_input_event_with_device_context::<RotatedInputBackend>(
        InputEvent::PointerMotionAbsolute { event: ev_abs },
        Some(&mapped_ctx),
    );
    assert!(
        (state.pointer_location.x - 2730.0).abs() < 1e-6
            && (state.pointer_location.y - 1060.0).abs() < 1e-6,
        "PointerMotionAbsolute on rotated ROT-DP-2 must land at (2730, 1060), got {:?}",
        state.pointer_location
    );

    // Reconfigure ROT-DP-2 to 270° CCW (`transform = 3`) and verify map + TouchDown dispatch.
    let mut dp2_rot270 = state.outputs.get(dp2_id).expect("dp2").info.clone();
    dp2_rot270.transform = 3; // Transform::_270
    state
        .reconfigure_output(dp2_id, dp2_rot270)
        .expect("rotate ROT-DP-2 to 270");
    let mapped_270 = state.map_absolute_event_to_logical(&ev, Some("ROT-DP-2"));
    // For Rotate270 on 1080x1920 at (1920, 100):
    // local_x = 0.75 * 1080 = 810.0       -> global_x = 1920 + 810 = 2730.0
    // local_y = (1 - 0.25) * 1920 = 1440  -> global_y = 100 + 1440 = 1540.0
    assert!(
        (mapped_270.x - 2730.0).abs() < 1e-6 && (mapped_270.y - 1540.0).abs() < 1e-6,
        "Transform::_270 on ROT-DP-2 must land at (2730, 1540), got {mapped_270:?}"
    );
    state.handle_input_event_with_device_context::<RotatedInputBackend>(
        InputEvent::TouchDown { event: ev },
        Some(&mapped_ctx),
    );
}
