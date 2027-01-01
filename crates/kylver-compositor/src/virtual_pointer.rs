// SPDX-License-Identifier: MIT

use std::{collections::HashMap, fmt};

use smithay::{
    backend::input::{Axis, AxisSource, ButtonState},
    input::{
        Seat,
        pointer::{AxisFrame, ButtonEvent},
    },
    output::Output,
    reexports::{
        wayland_protocols_wlr::virtual_pointer::v1::server::{
            zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
            zwlr_virtual_pointer_v1::{self, Error as VirtualPointerError, ZwlrVirtualPointerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::{ClientId, GlobalId},
            protocol::wl_pointer,
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};
use tracing::debug;

use crate::{security_context::can_view_privileged_desktop, state::KylverState};

const MANAGER_VERSION: u32 = 2;

pub const MAX_TRACKED_VP_PRESSED_BUTTONS: usize = 32;

const MAX_PENDING_POINTER_OPS: usize = 256;

#[derive(Debug)]
pub struct VirtualPointerManagerState {
    global: GlobalId,
}

pub struct VirtualPointerManagerGlobalData {
    filter: Box<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>,
}

impl fmt::Debug for VirtualPointerManagerGlobalData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualPointerManagerGlobalData")
            .finish_non_exhaustive()
    }
}

impl VirtualPointerManagerState {
    #[must_use]
    pub fn new<D, F>(display: &DisplayHandle, filter: F) -> Self
    where
        D: GlobalDispatch<ZwlrVirtualPointerManagerV1, VirtualPointerManagerGlobalData>
            + Dispatch<ZwlrVirtualPointerManagerV1, ()>
            + Dispatch<ZwlrVirtualPointerV1, VirtualPointerUserData>
            + 'static,
        F: for<'c> Fn(&'c Client) -> bool + Send + Sync + 'static,
    {
        let data = VirtualPointerManagerGlobalData {
            filter: Box::new(filter),
        };
        let global =
            display.create_global::<D, ZwlrVirtualPointerManagerV1, _>(MANAGER_VERSION, data);
        Self { global }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VirtualPointerId(u64);

#[derive(Debug, Clone, Copy)]
pub struct VirtualPointerUserData {
    id: VirtualPointerId,
}

#[derive(Debug, Clone, Copy)]
enum PendingPointerOp {
    Motion {
        time: u32,
        dx: f64,
        dy: f64,
    },
    MotionAbsolute {
        time: u32,
        x: u32,
        y: u32,
        x_extent: u32,
        y_extent: u32,
    },
    Button {
        time: u32,
        button: u32,
        state: ButtonState,
    },
}

#[derive(Debug, Default)]
struct PendingAxisFrame {
    has_any: bool,
    time: u32,
    source: Option<AxisSource>,
    horizontal: Option<f64>,
    vertical: Option<f64>,
    horizontal_discrete: Option<i32>,
    vertical_discrete: Option<i32>,
    horizontal_stop: bool,
    vertical_stop: bool,
}

impl PendingAxisFrame {
    fn build_frame(&self) -> Option<AxisFrame> {
        if !self.has_any {
            return None;
        }
        let mut frame = AxisFrame::new(self.time);
        if let Some(source) = self.source {
            frame = frame.source(source);
        }
        if let Some(value) = self.horizontal {
            frame = frame.value(Axis::Horizontal, value);
        }
        if let Some(value) = self.vertical {
            frame = frame.value(Axis::Vertical, value);
        }
        if let Some(steps) = self.horizontal_discrete {
            frame = frame.v120(Axis::Horizontal, steps.saturating_mul(120));
        }
        if let Some(steps) = self.vertical_discrete {
            frame = frame.v120(Axis::Vertical, steps.saturating_mul(120));
        }
        if self.horizontal_stop {
            frame = frame.stop(Axis::Horizontal);
        }
        if self.vertical_stop {
            frame = frame.stop(Axis::Vertical);
        }
        Some(frame)
    }

    fn set_value(&mut self, time: u32, axis: Axis, value: f64) {
        self.has_any = true;
        self.time = time;
        match axis {
            Axis::Horizontal => {
                self.horizontal = Some(self.horizontal.unwrap_or(0.0) + value);
            }
            Axis::Vertical => {
                self.vertical = Some(self.vertical.unwrap_or(0.0) + value);
            }
        }
    }

    fn set_discrete(&mut self, time: u32, axis: Axis, value: f64, discrete: i32) {
        self.set_value(time, axis, value);
        match axis {
            Axis::Horizontal => {
                self.horizontal_discrete = Some(
                    self.horizontal_discrete
                        .unwrap_or(0)
                        .saturating_add(discrete),
                );
            }
            Axis::Vertical => {
                self.vertical_discrete =
                    Some(self.vertical_discrete.unwrap_or(0).saturating_add(discrete));
            }
        }
    }

    fn set_stop(&mut self, time: u32, axis: Axis) {
        self.has_any = true;
        self.time = time;
        match axis {
            Axis::Horizontal => self.horizontal_stop = true,
            Axis::Vertical => self.vertical_stop = true,
        }
    }

    fn set_source(&mut self, source: AxisSource) {
        self.has_any = true;
        self.source = Some(source);
    }
}

#[derive(Debug, Default)]
struct PendingPointerFrame {
    ops: Vec<PendingPointerOp>,
    axis: PendingAxisFrame,
}

impl PendingPointerFrame {
    fn push_op(&mut self, op: PendingPointerOp) {
        let is_release = matches!(
            op,
            PendingPointerOp::Button {
                state: ButtonState::Released,
                ..
            }
        );
        if self.ops.len() < MAX_PENDING_POINTER_OPS
            || (is_release && self.ops.len() < MAX_PENDING_POINTER_OPS * 2)
        {
            self.ops.push(op);
        }
    }

    fn clear(&mut self) {
        self.ops.clear();
        self.axis = PendingAxisFrame::default();
    }
}

#[derive(Debug)]
struct VirtualPointerInstance {
    #[expect(
        dead_code,
        reason = "kept for parity and future per-client ownership checks (#777)"
    )]
    client_id: ClientId,
    valid_seat: bool,
    mapped_output: Option<String>,
    pressed_buttons: Vec<u32>,
    pending: PendingPointerFrame,
}

impl VirtualPointerInstance {
    fn holds_button(&self, button: u32) -> bool {
        self.pressed_buttons.contains(&button)
    }

    fn record_press(&mut self, button: u32) -> bool {
        if self.pressed_buttons.contains(&button)
            || self.pressed_buttons.len() >= MAX_TRACKED_VP_PRESSED_BUTTONS
        {
            return false;
        }
        self.pressed_buttons.push(button);
        true
    }

    fn record_release(&mut self, button: u32) -> bool {
        let before = self.pressed_buttons.len();
        self.pressed_buttons.retain(|&b| b != button);
        self.pressed_buttons.len() != before
    }
}

#[derive(Debug, Default)]
pub struct VirtualPointerRegistry {
    next_id: u64,
    manager: Option<VirtualPointerManagerState>,
    instances: HashMap<VirtualPointerId, VirtualPointerInstance>,
}

impl VirtualPointerRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_global(display: &DisplayHandle) -> Self {
        let manager =
            VirtualPointerManagerState::new::<KylverState, _>(display, can_view_privileged_desktop);
        Self {
            next_id: 0,
            manager: Some(manager),
            instances: HashMap::new(),
        }
    }

    #[must_use]
    pub fn manager(&self) -> Option<&VirtualPointerManagerState> {
        self.manager.as_ref()
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.instances.len()
    }

    #[must_use]
    pub fn any_holds_button(&self, button: u32) -> bool {
        self.instances
            .values()
            .any(|inst| inst.holds_button(button))
    }

    fn allocate_instance(
        &mut self,
        client_id: ClientId,
        valid_seat: bool,
        mapped_output: Option<String>,
    ) -> VirtualPointerId {
        self.next_id = self.next_id.wrapping_add(1);
        let id = VirtualPointerId(self.next_id);
        self.instances.insert(
            id,
            VirtualPointerInstance {
                client_id,
                valid_seat,
                mapped_output,
                pressed_buttons: Vec::new(),
                pending: PendingPointerFrame::default(),
            },
        );
        id
    }
}

fn parse_axis(raw: WEnum<wl_pointer::Axis>) -> Option<Axis> {
    match raw {
        WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(Axis::Vertical),
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(Axis::Horizontal),
        _ => None,
    }
}

fn parse_axis_source(raw: WEnum<wl_pointer::AxisSource>) -> Option<AxisSource> {
    match raw {
        WEnum::Value(wl_pointer::AxisSource::Wheel) => Some(AxisSource::Wheel),
        WEnum::Value(wl_pointer::AxisSource::Finger) => Some(AxisSource::Finger),
        WEnum::Value(wl_pointer::AxisSource::Continuous) => Some(AxisSource::Continuous),
        WEnum::Value(wl_pointer::AxisSource::WheelTilt) => Some(AxisSource::WheelTilt),
        _ => None,
    }
}

fn parse_button_state(raw: WEnum<wl_pointer::ButtonState>) -> Option<ButtonState> {
    match raw {
        WEnum::Value(wl_pointer::ButtonState::Pressed) => Some(ButtonState::Pressed),
        WEnum::Value(wl_pointer::ButtonState::Released) => Some(ButtonState::Released),
        _ => None,
    }
}

fn map_absolute_point(
    state: &KylverState,
    mapped_output: Option<&str>,
    x: u32,
    y: u32,
    x_extent: u32,
    y_extent: u32,
) -> Option<Point<f64, Logical>> {
    if x_extent == 0 || y_extent == 0 {
        return None;
    }
    let bounds = mapped_output
        .and_then(|name| state.outputs.iter().find(|out| out.info.name == name))
        .map(|out| out.logical_rect)
        .or_else(|| state.outputs.independent_bounding_rect())
        .or_else(|| state.outputs.primary_output().map(|out| out.logical_rect))?;
    let nx = (f64::from(x.min(x_extent)) / f64::from(x_extent)).clamp(0.0, 1.0);
    let ny = (f64::from(y.min(y_extent)) / f64::from(y_extent)).clamp(0.0, 1.0);
    let width = f64::from(bounds.width.max(1.0));
    let height = f64::from(bounds.height.max(1.0));
    let px = f64::from(bounds.x) + nx * width;
    let py = f64::from(bounds.y) + ny * height;
    Some(Point::from((px, py)))
}

fn flush_virtual_pointer_frame(state: &mut KylverState, id: VirtualPointerId) {
    let (valid_seat, mapped_output, pending) = {
        let Some(inst) = state.virtual_pointers.instances.get_mut(&id) else {
            return;
        };
        (
            inst.valid_seat,
            inst.mapped_output.clone(),
            std::mem::take(&mut inst.pending),
        )
    };
    if !valid_seat || state.core.is_locked() {
        return;
    }

    for op in pending.ops {
        if state.core.is_locked() {
            return;
        }
        match op {
            PendingPointerOp::Motion { time, dx, dy } => {
                let delta = Point::from((dx, dy));
                let _ = state.apply_relative_pointer_motion(
                    delta,
                    delta,
                    time,
                    u64::from(time).saturating_mul(1_000),
                );
            }
            PendingPointerOp::MotionAbsolute {
                time,
                x,
                y,
                x_extent,
                y_extent,
            } => {
                if let Some(pos) =
                    map_absolute_point(state, mapped_output.as_deref(), x, y, x_extent, y_extent)
                {
                    state.apply_pointer_motion(pos, time);
                }
            }
            PendingPointerOp::Button {
                time,
                button,
                state: btn_state,
            } => {
                let any_held_before = state.virtual_pointers.any_holds_button(button);
                let changed =
                    state.virtual_pointers.instances.get_mut(&id).is_some_and(
                        |inst| match btn_state {
                            ButtonState::Pressed => inst.record_press(button),
                            ButtonState::Released => inst.record_release(button),
                        },
                    );
                let should_emit = match btn_state {
                    ButtonState::Pressed => changed && !any_held_before,
                    ButtonState::Released => {
                        changed && !state.virtual_pointers.any_holds_button(button)
                    }
                };
                if should_emit {
                    state.apply_pointer_button(button, btn_state, time);
                }
            }
        }
    }

    if let Some(axis_frame) = pending.axis.build_frame() {
        state.apply_virtual_pointer_axis(axis_frame);
    }
}

fn release_button_on_seat(state: &mut KylverState, button: u32, silent_locked: bool) {
    if silent_locked || state.core.is_locked() {
        state.clear_suppressed_pointer_button(button);
        let pointer = state.pointer.clone();
        pointer.button(
            state,
            &ButtonEvent {
                button,
                state: ButtonState::Released,
                serial: SERIAL_COUNTER.next_serial(),
                time: state.elapsed_ms(),
            },
        );
        pointer.frame(state);
    } else {
        let time = state.elapsed_ms();
        state.apply_pointer_button(button, ButtonState::Released, time);
    }
}

fn cleanup_virtual_pointer(state: &mut KylverState, vp_id: VirtualPointerId) {
    let Some(removed) = state.virtual_pointers.instances.remove(&vp_id) else {
        return;
    };
    if !removed.valid_seat {
        return;
    }
    let silent_locked = state.core.is_locked();
    for button in removed.pressed_buttons {
        if !state.virtual_pointers.any_holds_button(button) {
            release_button_on_seat(state, button, silent_locked);
        }
    }
}

pub(crate) fn abort_virtual_input_for_lock(state: &mut KylverState) {
    let mut buttons_to_release = Vec::new();
    for inst in state.virtual_pointers.instances.values_mut() {
        inst.pending.clear();
        if inst.valid_seat {
            for button in inst.pressed_buttons.drain(..) {
                if !buttons_to_release.contains(&button) {
                    buttons_to_release.push(button);
                }
            }
        } else {
            inst.pressed_buttons.clear();
        }
    }
    for button in buttons_to_release {
        release_button_on_seat(state, button, true);
    }
    crate::virtual_keyboard::abort_held_keys_for_lock(state);
}

fn resolve_seat_valid(
    state: &KylverState,
    seat: Option<&smithay::reexports::wayland_server::protocol::wl_seat::WlSeat>,
) -> bool {
    match seat {
        None => true,
        Some(wl_seat) => Seat::<KylverState>::from_resource(wl_seat)
            .is_some_and(|resolved| resolved == state.seat),
    }
}

fn resolve_mapped_output_name(
    output: Option<&smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
) -> Option<String> {
    let wl_output = output?;
    Output::from_resource(wl_output).map(|out| out.name())
}

impl GlobalDispatch<ZwlrVirtualPointerManagerV1, VirtualPointerManagerGlobalData> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _global_data: &VirtualPointerManagerGlobalData,
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, global_data: &VirtualPointerManagerGlobalData) -> bool {
        (global_data.filter)(&client)
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointer { seat, id } => {
                let valid_seat = resolve_seat_valid(state, seat.as_ref());
                let vp_id = state
                    .virtual_pointers
                    .allocate_instance(client.id(), valid_seat, None);
                data_init.init(id, VirtualPointerUserData { id: vp_id });
            }
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointerWithOutput {
                seat,
                output,
                id,
            } => {
                let valid_seat = resolve_seat_valid(state, seat.as_ref());
                let mapped_output = resolve_mapped_output_name(output.as_ref());
                let vp_id = state.virtual_pointers.allocate_instance(
                    client.id(),
                    valid_seat,
                    mapped_output,
                );
                data_init.init(id, VirtualPointerUserData { id: vp_id });
            }
            zwlr_virtual_pointer_manager_v1::Request::Destroy => {}
            _ => {
                debug!("ignoring unknown zwlr_virtual_pointer_manager_v1 request");
            }
        }
    }
}

impl Dispatch<ZwlrVirtualPointerV1, VirtualPointerUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        data: &VirtualPointerUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwlr_virtual_pointer_v1::Request::Destroy) {
            cleanup_virtual_pointer(state, data.id);
            return;
        }
        if state.core.is_locked() {
            if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                inst.pending.clear();
            }
            debug!("dropping zwlr_virtual_pointer_v1 request while session is locked");
            return;
        }
        match request {
            zwlr_virtual_pointer_v1::Request::Motion { time, dx, dy } => {
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending
                        .push_op(PendingPointerOp::Motion { time, dx, dy });
                }
            }
            zwlr_virtual_pointer_v1::Request::MotionAbsolute {
                time,
                x,
                y,
                x_extent,
                y_extent,
            } => {
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending.push_op(PendingPointerOp::MotionAbsolute {
                        time,
                        x,
                        y,
                        x_extent,
                        y_extent,
                    });
                }
            }
            zwlr_virtual_pointer_v1::Request::Button {
                time,
                button,
                state: raw_state,
            } => {
                let Some(btn_state) = parse_button_state(raw_state) else {
                    return;
                };
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending.push_op(PendingPointerOp::Button {
                        time,
                        button,
                        state: btn_state,
                    });
                }
            }
            zwlr_virtual_pointer_v1::Request::Axis { time, axis, value } => {
                let Some(parsed_axis) = parse_axis(axis) else {
                    resource.post_error(
                        VirtualPointerError::InvalidAxis,
                        "invalid wl_pointer.axis enum value",
                    );
                    return;
                };
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending.axis.set_value(time, parsed_axis, value);
                }
            }
            zwlr_virtual_pointer_v1::Request::AxisSource { axis_source } => {
                let Some(source) = parse_axis_source(axis_source) else {
                    resource.post_error(
                        VirtualPointerError::InvalidAxisSource,
                        "invalid wl_pointer.axis_source enum value",
                    );
                    return;
                };
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending.axis.set_source(source);
                }
            }
            zwlr_virtual_pointer_v1::Request::AxisStop { time, axis } => {
                let Some(parsed_axis) = parse_axis(axis) else {
                    resource.post_error(
                        VirtualPointerError::InvalidAxis,
                        "invalid wl_pointer.axis enum value",
                    );
                    return;
                };
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending.axis.set_stop(time, parsed_axis);
                }
            }
            zwlr_virtual_pointer_v1::Request::AxisDiscrete {
                time,
                axis,
                value,
                discrete,
            } => {
                let Some(parsed_axis) = parse_axis(axis) else {
                    resource.post_error(
                        VirtualPointerError::InvalidAxis,
                        "invalid wl_pointer.axis enum value",
                    );
                    return;
                };
                if let Some(inst) = state.virtual_pointers.instances.get_mut(&data.id) {
                    inst.pending
                        .axis
                        .set_discrete(time, parsed_axis, value, discrete);
                }
            }
            zwlr_virtual_pointer_v1::Request::Frame => {
                flush_virtual_pointer_frame(state, data.id);
            }
            zwlr_virtual_pointer_v1::Request::Destroy => {}
            _ => {
                debug!("ignoring unknown zwlr_virtual_pointer_v1 request");
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwlrVirtualPointerV1,
        data: &VirtualPointerUserData,
    ) {
        cleanup_virtual_pointer(state, data.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_axis_frame_combines_values_discrete_source_and_stop() {
        let mut pending = PendingAxisFrame::default();
        assert!(pending.build_frame().is_none());

        pending.set_source(AxisSource::Wheel);
        pending.set_discrete(42, Axis::Vertical, 15.0, 1);
        pending.set_value(43, Axis::Horizontal, -5.0);
        pending.set_stop(44, Axis::Horizontal);

        let frame = pending.build_frame().expect("axis frame");
        assert_eq!(frame.time, 44);
        assert_eq!(frame.source, Some(AxisSource::Wheel));
        assert_eq!(frame.axis, (-5.0, 15.0));
        assert_eq!(frame.v120, Some((0, 120)));
        assert_eq!(frame.stop, (true, false));
    }

    #[test]
    fn parse_helpers_reject_unknown_protocol_enums() {
        assert_eq!(
            parse_axis(WEnum::Value(wl_pointer::Axis::VerticalScroll)),
            Some(Axis::Vertical)
        );
        assert_eq!(parse_axis(WEnum::Unknown(99)), None);
        assert_eq!(
            parse_axis_source(WEnum::Value(wl_pointer::AxisSource::Continuous)),
            Some(AxisSource::Continuous)
        );
        assert_eq!(parse_axis_source(WEnum::Unknown(77)), None);
        assert_eq!(
            parse_button_state(WEnum::Value(wl_pointer::ButtonState::Pressed)),
            Some(ButtonState::Pressed)
        );
        assert_eq!(parse_button_state(WEnum::Unknown(5)), None);
    }

    #[test]
    fn record_press_enforces_cap_and_release_tracking() {
        #[derive(Default)]
        struct TestState;
        struct DummyClientData;
        impl smithay::reexports::wayland_server::backend::ClientData for DummyClientData {}

        let display: smithay::reexports::wayland_server::Display<TestState> =
            smithay::reexports::wayland_server::Display::new().expect("display");
        let (srv, _cli) = std::os::unix::net::UnixStream::pair().expect("pair");
        let client = display
            .handle()
            .insert_client(srv, std::sync::Arc::new(DummyClientData))
            .expect("client");
        let mut inst = VirtualPointerInstance {
            client_id: client.id(),
            valid_seat: true,
            mapped_output: None,
            pressed_buttons: Vec::new(),
            pending: PendingPointerFrame::default(),
        };
        let cap = u32::try_from(MAX_TRACKED_VP_PRESSED_BUTTONS).expect("small cap");
        for i in 0..cap {
            assert!(inst.record_press(0x110 + i));
        }
        assert!(!inst.record_press(0x110));
        assert!(!inst.record_press(0x110 + cap));
        assert!(!inst.record_release(0x110 + cap));
        assert!(inst.record_release(0x110));
        assert!(inst.record_press(0x110 + cap));
    }
}
